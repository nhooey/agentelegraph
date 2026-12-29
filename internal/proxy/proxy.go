package proxy

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/harness"
	"github.com/nhooey/agentelegraph/internal/protocol"
)

const (
	jsonrpcServerError    = -32000
	jsonrpcMethodNotFound = -32601
	jsonrpcParseError     = -32700
	stdoutChannelCapacity = 256
)

// ProxyEndpoint holds the target broker HTTP base URL and Streamable HTTP MCP URL.
type ProxyEndpoint struct {
	BaseURL string
	MCPURL  string
}

// EndpointFromHostPort builds a ProxyEndpoint from host, port, and mcpPath.
func EndpointFromHostPort(host string, port uint16, mcpPath string) ProxyEndpoint {
	baseURL := "http://" + net.JoinHostPort(host, strconv.Itoa(int(port)))
	return ProxyEndpoint{
		BaseURL: baseURL,
		MCPURL:  baseURL + mcpPath,
	}
}

// ProxyRuntimeConfig holds startup-resolved display, version, and local state paths
// hoisted once at startup so hot-path tool calls perform zero YAML reloads or subprocess probes.
type ProxyRuntimeConfig struct {
	Display                   display.DisplayFormat
	AgyVersion                string
	StateRoot                 string
	AntigravityStateDir       string
	AntigravityConversationID string
}

// RuntimeConfigFromStartup builds ProxyRuntimeConfig from pre-loaded DisplayFormat and agyVersion.
func RuntimeConfigFromStartup(fmtCfg display.DisplayFormat, agyVersion string) ProxyRuntimeConfig {
	stateRoot := client.AppStateDir()
	var agyDir string
	if stateRoot != "" {
		agyDir = client.HarnessStateDir(stateRoot, harness.HarnessAntigravity)
	}
	return ProxyRuntimeConfig{
		Display:                   fmtCfg,
		AgyVersion:                agyVersion,
		StateRoot:                 stateRoot,
		AntigravityStateDir:       agyDir,
		AntigravityConversationID: client.ReadNonEmptyEnv(harness.EnvAntigravityConversationID),
	}
}

// RuntimeConfigFromShippedDefaults builds a hermetic ProxyRuntimeConfig backed by shipped defaults.
func RuntimeConfigFromShippedDefaults() (ProxyRuntimeConfig, error) {
	effective, err := config.LoadShippedDefaults()
	if err != nil {
		return ProxyRuntimeConfig{}, fmt.Errorf("failed to load display defaults: %w", err)
	}
	return ProxyRuntimeConfig{
		Display: broker.DisplayFormatFromConfig(effective.Config.Display),
	}, nil
}

// RunStdioProxy runs the reconnect proxy over os.Stdin and os.Stdout until stdin reaches EOF.
func RunStdioProxy(
	ctx context.Context,
	endpoint ProxyEndpoint,
	retryPolicy ProxyRetryPolicy,
	cfg ProxyRuntimeConfig,
) error {
	return RunProxyIOWithConfig(ctx, os.Stdin, os.Stdout, endpoint, retryPolicy, cfg)
}

// RunProxyIO runs the reconnect proxy over arbitrary reader/writer streams with shipped defaults.
func RunProxyIO(
	ctx context.Context,
	reader io.Reader,
	writer io.Writer,
	endpoint ProxyEndpoint,
	retryPolicy ProxyRetryPolicy,
) error {
	cfg, err := RuntimeConfigFromShippedDefaults()
	if err != nil {
		return err
	}
	return RunProxyIOWithConfig(ctx, reader, writer, endpoint, retryPolicy, cfg)
}

// RunProxyIOWithConfig runs the reconnect proxy over arbitrary reader/writer streams.
func RunProxyIOWithConfig(
	parentCtx context.Context,
	reader io.Reader,
	writer io.Writer,
	endpoint ProxyEndpoint,
	retryPolicy ProxyRetryPolicy,
	cfg ProxyRuntimeConfig,
) error {
	if parentCtx == nil {
		parentCtx = context.Background()
	}
	ctx, cancel := context.WithCancel(parentCtx)
	defer cancel()

	transport := NewUpstreamTransport(endpoint.BaseURL, endpoint.MCPURL, retryPolicy)
	stdoutCh := make(chan map[string]any, stdoutChannelCapacity)

	writerDone := make(chan struct{})
	go func() {
		defer close(writerDone)
		for msg := range stdoutCh {
			raw, err := json.Marshal(msg)
			if err != nil {
				continue
			}
			raw = append(raw, '\n')
			if _, err := writer.Write(raw); err != nil {
				return
			}
		}
	}()

	rt := &proxyRuntime{
		transport:       transport,
		cfg:             cfg,
		state:           NewProxyState(),
		inFlightCancels: make(map[InFlightKey]context.CancelFunc),
		stdoutCh:        stdoutCh,
		sseWake:         make(chan struct{}, 1),
		ctx:             ctx,
		cancel:          cancel,
	}

	lineCh := make(chan lineReadResult, 16)
	go func() {
		defer close(lineCh)
		scanner := bufio.NewScanner(reader)
		// Support large JSON-RPC payloads (up to 16 MiB).
		scanner.Buffer(make([]byte, 64*1024), 16*1024*1024)
		for scanner.Scan() {
			lineCh <- lineReadResult{line: scanner.Text()}
		}
		if err := scanner.Err(); err != nil {
			lineCh <- lineReadResult{err: err}
		}
	}()

	var readErr error
readLoop:
	for {
		select {
		case <-ctx.Done():
			break readLoop
		case res, ok := <-lineCh:
			if !ok {
				break readLoop
			}
			if res.err != nil {
				readErr = res.err
				break readLoop
			}
			trimmed := strings.TrimSpace(res.line)
			if trimmed == "" {
				continue
			}
			var parsed map[string]any
			if err := json.Unmarshal([]byte(trimmed), &parsed); err != nil || parsed == nil {
				rt.sendStdout(jsonrpcErrorEnvelope(nil, jsonrpcParseError, fmt.Sprintf("invalid JSON-RPC frame: %v", err)))
				continue
			}
			rt.handleDownstreamMessage(parsed)
		}
	}

	rt.cleanShutdown()
	rt.wg.Wait()
	close(stdoutCh)
	<-writerDone

	return readErr
}

type lineReadResult struct {
	line string
	err  error
}

type proxyRuntime struct {
	transport       *UpstreamTransport
	cfg             ProxyRuntimeConfig
	stateMu         sync.Mutex
	state           ProxyState
	generation      atomic.Uint64
	reconnectMu     sync.Mutex
	inFlightMu      sync.Mutex
	inFlightCancels map[InFlightKey]context.CancelFunc
	stdoutCh        chan map[string]any
	sseStarted      atomic.Bool
	sseWake         chan struct{}
	ctx             context.Context
	cancel          context.CancelFunc
	wg              sync.WaitGroup
}

func (rt *proxyRuntime) sendStdout(msg map[string]any) {
	select {
	case rt.stdoutCh <- msg:
	case <-rt.ctx.Done():
	}
}

func (rt *proxyRuntime) notifySSEWake() {
	select {
	case rt.sseWake <- struct{}{}:
	default:
	}
}

func (rt *proxyRuntime) handleDownstreamMessage(msg map[string]any) {
	methodRaw, hasMethod := msg["method"]
	method, methodIsStr := methodRaw.(string)
	id, hasID := msg["id"]

	// Downstream client JSON-RPC response replying to a server-initiated request.
	if !hasMethod || !methodIsStr {
		_, hasResult := msg["result"]
		_, hasError := msg["error"]
		if hasID && (hasResult || hasError) {
			rt.wg.Add(1)
			go func() {
				defer rt.wg.Done()
				rt.stateMu.Lock()
				mcpSID := rt.state.UpstreamMCPSessionID
				rt.stateMu.Unlock()
				_, _ = rt.transport.PostJSONRPC(rt.ctx, mcpSID, msg)
			}()
		}
		return
	}

	params, _ := msg["params"].(map[string]any)

	if !hasID {
		if method != "" {
			rt.handleDownstreamNotification(method, params)
		}
		return
	}

	if method == "initialize" {
		rt.handleInitialize(id, params)
		return
	}

	if method == "server/discover" {
		rt.stateMu.Lock()
		noSID := rt.state.UpstreamMCPSessionID == ""
		rt.stateMu.Unlock()
		if noSID {
			rt.sendStdout(jsonrpcErrorEnvelope(id, jsonrpcMethodNotFound, "method not found: server/discover"))
			return
		}
	}

	rt.wg.Add(1)
	go func() {
		defer rt.wg.Done()
		rt.handleDownstreamRequest(id, method, params)
	}()
}

func (rt *proxyRuntime) handleDownstreamNotification(method string, params map[string]any) {
	switch method {
	case "notifications/cancelled":
		if params == nil {
			return
		}
		reqID, hasReqID := params["requestId"]
		if !hasReqID {
			return
		}
		reason, _ := params["reason"].(string)
		if reason == "" {
			reason = "cancelled by client"
		}
		rt.cancelInFlightRequest(reqID, reason)
	case "notifications/initialized":
		rt.stateMu.Lock()
		mcpSID := rt.state.UpstreamMCPSessionID
		shouldSSE := rt.state.ShouldRunSSE()
		rt.stateMu.Unlock()
		payload := map[string]any{
			"jsonrpc": "2.0",
			"method":  "notifications/initialized",
		}
		_, _ = rt.transport.PostJSONRPC(rt.ctx, mcpSID, payload)
		if shouldSSE {
			rt.ensureSSERelayStarted()
		}
	default:
		rt.stateMu.Lock()
		mcpSID := rt.state.UpstreamMCPSessionID
		rt.stateMu.Unlock()
		payload := map[string]any{
			"jsonrpc": "2.0",
			"method":  method,
		}
		if params != nil {
			payload["params"] = params
		}
		_, _ = rt.transport.PostJSONRPC(rt.ctx, mcpSID, payload)
	}
}

func (rt *proxyRuntime) handleInitialize(downstreamID any, params map[string]any) {
	rt.stateMu.Lock()
	rt.state.ObserveInitialize(params)
	initState := *rt.state.Init
	rt.stateMu.Unlock()

	deadline := time.Now().Add(rt.transport.RetryPolicy().ReconnectTimeout)
	var attempt uint32

	for {
		upstreamID := rt.transport.NextRequestID()
		payload := map[string]any{
			"jsonrpc": "2.0",
			"id":      upstreamID,
			"method":  "initialize",
			"params":  initState.ToInitializeParams(),
		}
		res, fail := rt.transport.PostJSONRPC(rt.ctx, "", payload)
		if fail == nil {
			if res.MCPSessionID != "" {
				rt.stateMu.Lock()
				rt.state.UpstreamMCPSessionID = res.MCPSessionID
				rt.stateMu.Unlock()
			}
			if res.Envelope != nil {
				env := cloneMap(res.Envelope)
				env["id"] = downstreamID
				rt.sendStdout(env)
			} else {
				rt.sendStdout(jsonrpcErrorEnvelope(downstreamID, jsonrpcServerError, "empty initialize response from broker"))
			}
			return
		}
		if rt.ctx.Err() != nil {
			return
		}
		if fail.IsRetryable(ToolRetryAlways) && attempt < MaxReconnectAttempts && time.Now().Before(deadline) {
			var initialDelay time.Duration
			if attempt > 0 {
				initialDelay = rt.transport.RetryPolicy().BackoffForAttempt(attempt - 1)
			}
			attempt++
			if rt.transport.WaitForHealthz(rt.ctx, deadline, initialDelay) == nil {
				continue
			}
		}
		rt.sendStdout(jsonrpcErrorEnvelope(downstreamID, jsonrpcServerError, fail.DisplayMessage()))
		return
	}
}

func (rt *proxyRuntime) handleDownstreamRequest(downstreamID any, method string, params map[string]any) {
	reqCtx, reqCancel := context.WithCancel(rt.ctx)
	defer reqCancel()

	var toolName string
	if method == "tools/call" && params != nil {
		toolName, _ = params["name"].(string)
	}
	policy := ClassifyMethodRetryPolicy(method, params)
	isWait := toolName != "" && IsWaitTool(toolName)

	var originalToolArgs map[string]any
	if params != nil {
		originalToolArgs, _ = params["arguments"].(map[string]any)
	}
	if originalToolArgs == nil {
		originalToolArgs = map[string]any{}
	}

	initialUpstreamID := rt.transport.NextRequestID()

	rt.stateMu.Lock()
	key := rt.state.TrackInFlight(downstreamID, initialUpstreamID, method, toolName)
	boundSID := rt.state.Identity.SessionID
	boundSecret := rt.state.Identity.SessionSecret
	preferredVendor, _ := originalToolArgs["vendor"].(string)
	if preferredVendor == "" {
		preferredVendor = rt.state.Identity.Vendor
	}
	if preferredVendor == "" && rt.state.Init != nil {
		preferredVendor, _ = rt.state.Init.ClientInfo["name"].(string)
	}
	rt.stateMu.Unlock()

	rt.inFlightMu.Lock()
	rt.inFlightCancels[key] = reqCancel
	rt.inFlightMu.Unlock()

	defer func() {
		rt.stateMu.Lock()
		rt.state.RemoveInFlight(key)
		rt.stateMu.Unlock()
		rt.inFlightMu.Lock()
		delete(rt.inFlightCancels, key)
		rt.inFlightMu.Unlock()
	}()

	// Resolve cached credentials from state_store strictly OUTSIDE rt.stateMu.
	var fallbackRecord *client.SessionCredentialRecord
	if toolName != "" {
		fallbackRecord = rt.resolveCachedCredentialForTool(
			toolName,
			originalToolArgs,
			boundSID,
			boundSecret,
			preferredVendor,
		)
	}

	started := time.Now()
	var reconnectDeadline time.Time
	hasDeadline := false
	var attempt uint32

	var response map[string]any

requestLoop:
	for {
		gen := rt.generation.Load()
		upstreamID := initialUpstreamID
		if attempt > 0 {
			upstreamID = rt.transport.NextRequestID()
			rt.stateMu.Lock()
			rt.state.UpdateUpstreamID(key, upstreamID)
			rt.stateMu.Unlock()
		}

		rt.stateMu.Lock()
		mcpSID := rt.state.UpstreamMCPSessionID
		var reqParams map[string]any
		var effectiveToolArgs map[string]any
		if toolName != "" {
			var elapsedForWait *time.Duration
			if isWait && attempt > 0 {
				el := time.Since(started)
				elapsedForWait = &el
			}
			patchedArgs := rt.state.Identity.ApplyToolCredentials(
				toolName,
				originalToolArgs,
				fallbackRecord,
				elapsedForWait,
			)
			effective := cloneMap(params)
			effective["name"] = toolName
			effective["arguments"] = patchedArgs
			reqParams = effective
			effectiveToolArgs = patchedArgs
		} else {
			reqParams = params
		}
		rt.stateMu.Unlock()

		payload := map[string]any{
			"jsonrpc": "2.0",
			"id":      upstreamID,
			"method":  method,
		}
		if reqParams != nil {
			payload["params"] = reqParams
		}

		res, fail := rt.transport.PostJSONRPC(reqCtx, mcpSID, payload)
		if fail == nil {
			if res.MCPSessionID != "" {
				rt.stateMu.Lock()
				rt.state.UpstreamMCPSessionID = res.MCPSessionID
				rt.stateMu.Unlock()
			}
			if res.Envelope == nil {
				response = jsonrpcErrorEnvelope(downstreamID, jsonrpcServerError, "empty response from broker")
				break requestLoop
			}
			env := cloneMap(res.Envelope)

			if isWait {
				if toolRes, ok := env["result"].(map[string]any); ok {
					if ClassifyWaitToolResult(toolRes) == WaitBrokerRestarting {
						if !hasDeadline {
							reconnectDeadline = time.Now().Add(rt.transport.RetryPolicy().ReconnectTimeout)
							hasDeadline = true
						}
						if attempt >= MaxReconnectAttempts || !time.Now().Before(reconnectDeadline) {
							response = jsonrpcErrorEnvelope(
								downstreamID,
								jsonrpcServerError,
								"broker remained in restarting state past reconnect budget",
							)
							break requestLoop
						}
						backoff := rt.transport.RetryPolicy().BackoffForAttempt(attempt)
						reconnectedFreshly, recErr := rt.ensureReconnected(reqCtx, gen, reconnectDeadline, backoff)
						if recErr != nil {
							if reqCtx.Err() != nil {
								break requestLoop
							}
							response = jsonrpcErrorEnvelope(downstreamID, jsonrpcServerError, recErr.DisplayMessage())
							break requestLoop
						}
						if !reconnectedFreshly {
							_ = sleepBackoffCancellable(reqCtx, backoff, reconnectDeadline)
						}
						attempt++
						continue requestLoop
					}
				}
			}

			if toolName != "" {
				if toolRes, ok := env["result"].(map[string]any); ok {
					if isErr, _ := toolRes["isError"].(bool); !isErr {
						committedArgs := originalToolArgs
						if effectiveToolArgs != nil {
							committedArgs = effectiveToolArgs
						}
						rt.stateMu.Lock()
						rt.state.ObserveToolCallRequest(toolName, committedArgs)
						rt.state.ObserveToolCallResponse(toolName, toolRes)
						if fallbackRecord != nil {
							if recSID, ok := client.NonEmptyTrimmedPtr(fallbackRecord.SessionID); ok && recSID == rt.state.Identity.SessionID {
								rt.state.Identity.MergeCredentialRecord(fallbackRecord)
							}
						}
						shouldSSE := rt.state.ShouldRunSSE()
						observedVendor := rt.state.Identity.Vendor
						observedSID := rt.state.Identity.SessionID
						rt.stateMu.Unlock()

						dispCtx := AntigravityDisplayQueueContext{
							Vendor:    observedVendor,
							SessionID: observedSID,
							StateDir:  rt.cfg.AntigravityStateDir,
							EnvConvID: rt.cfg.AntigravityConversationID,
							Display:   rt.cfg.Display,
							NowMs:     time.Now().UnixMilli(),
						}
						HandleAntigravityDisplayWithContext(toolName, toolRes, dispCtx, rt.cfg.AgyVersion)
						if shouldSSE {
							rt.ensureSSERelayStarted()
						}
					}
				}
			}

			env["id"] = downstreamID
			response = env
			break requestLoop
		}

		// Failure path.
		if reqCtx.Err() != nil {
			break requestLoop
		}
		if fail.IsRetryable(policy) {
			if !hasDeadline {
				reconnectDeadline = time.Now().Add(rt.transport.RetryPolicy().ReconnectTimeout)
				hasDeadline = true
			}
			if attempt >= MaxReconnectAttempts || !time.Now().Before(reconnectDeadline) {
				response = jsonrpcErrorEnvelope(downstreamID, jsonrpcServerError, fail.DisplayMessage())
				break requestLoop
			}
			backoff := rt.transport.RetryPolicy().BackoffForAttempt(attempt)
			var initialDelay time.Duration
			if attempt > 0 {
				initialDelay = backoff
			}
			reconnectedFreshly, recErr := rt.ensureReconnected(reqCtx, gen, reconnectDeadline, initialDelay)
			if recErr != nil {
				if reqCtx.Err() != nil {
					break requestLoop
				}
				response = jsonrpcErrorEnvelope(downstreamID, jsonrpcServerError, recErr.DisplayMessage())
				break requestLoop
			}
			if attempt > 0 && !reconnectedFreshly {
				_ = sleepBackoffCancellable(reqCtx, backoff, reconnectDeadline)
			}
			attempt++
			continue requestLoop
		}

		response = jsonrpcErrorEnvelope(downstreamID, jsonrpcServerError, fail.DisplayMessage())
		break requestLoop
	}

	if response != nil {
		rt.sendStdout(response)
	}
}

func (rt *proxyRuntime) resolveCachedCredentialForTool(
	toolName string,
	originalArgs map[string]any,
	boundSID, boundSecret, preferredVendor string,
) *client.SessionCredentialRecord {
	if rt.cfg.StateRoot == "" {
		return nil
	}
	if ToolArgsHaveSessionSecret(originalArgs) {
		return nil
	}
	explicitTarget := ExtractExplicitToolSession(toolName, originalArgs)
	switch {
	case boundSID == "":
		if explicitTarget != "" {
			return LookupCachedCredentialInRoot(rt.cfg.StateRoot, explicitTarget, preferredVendor)
		}
		if rt.cfg.AntigravityConversationID != "" {
			rec, _ := client.LoadCredential(rt.cfg.StateRoot, harness.HarnessAntigravity, rt.cfg.AntigravityConversationID)
			return rec
		}
		return nil
	case boundSecret == "":
		if explicitTarget == "" || explicitTarget == boundSID {
			return LookupCachedCredentialInRoot(rt.cfg.StateRoot, boundSID, preferredVendor)
		}
		return nil
	default:
		return nil
	}
}

// ensureReconnected performs single-flight broker reconnect: waits for /healthz,
// probes any persisted Mcp-Session-Id with ping before re-initializing, and
// rebinds/re-registers the cached session identity with X-Agentelegraph-Internal-Rebind: 1.
func (rt *proxyRuntime) ensureReconnected(
	ctx context.Context,
	failedGeneration uint64,
	deadline time.Time,
	initialDelay time.Duration,
) (bool, *UpstreamFailure) {
	rt.reconnectMu.Lock()
	defer rt.reconnectMu.Unlock()

	if ctx.Err() != nil {
		return false, &UpstreamFailure{Kind: FailureMidFlightDisconnect, Message: "reconnect cancelled"}
	}
	if rt.generation.Load() > failedGeneration {
		return false, nil
	}

	if fail := rt.transport.WaitForHealthz(ctx, deadline, initialDelay); fail != nil {
		return false, fail
	}

	rt.stateMu.Lock()
	existingSID := rt.state.UpstreamMCPSessionID
	var initState DownstreamInitState
	if rt.state.Init != nil {
		initState = *rt.state.Init
	} else {
		initState = DownstreamInitStateFromParams(nil)
	}
	shouldSSE := rt.state.ShouldRunSSE()
	rebindArgs := rt.state.Identity.RebindRegisterArguments()
	identitySID := rt.state.Identity.SessionID
	identitySecret := rt.state.Identity.SessionSecret
	rt.stateMu.Unlock()

	// Probe persisted Mcp-Session-Id before falling back to full initialize.
	if existingSID != "" && rt.probeMCPSession(ctx, existingSID) {
		if shouldSSE {
			if fail := rt.rebindSessionOnMCP(ctx, existingSID, rebindArgs, identitySID, identitySecret); fail != nil {
				return false, fail
			}
		}
		rt.generation.Add(1)
		rt.notifySSEWake()
		return true, nil
	}

	initID := rt.transport.NextRequestID()
	initPayload := map[string]any{
		"jsonrpc": "2.0",
		"id":      initID,
		"method":  "initialize",
		"params":  initState.ToInitializeParams(),
	}
	initRes, fail := rt.transport.PostJSONRPC(ctx, "", initPayload)
	if fail != nil {
		return false, fail
	}
	newSID := initRes.MCPSessionID

	notifPayload := map[string]any{
		"jsonrpc": "2.0",
		"method":  "notifications/initialized",
	}
	if _, fail := rt.transport.PostJSONRPC(ctx, newSID, notifPayload); fail != nil {
		return false, fail
	}

	rt.stateMu.Lock()
	rt.state.UpstreamMCPSessionID = newSID
	rt.stateMu.Unlock()

	if fail := rt.rebindSessionOnMCP(ctx, newSID, rebindArgs, identitySID, identitySecret); fail != nil {
		return false, fail
	}

	rt.generation.Add(1)
	rt.notifySSEWake()
	return true, nil
}

func (rt *proxyRuntime) probeMCPSession(ctx context.Context, mcpSessionID string) bool {
	pingID := rt.transport.NextRequestID()
	pingPayload := map[string]any{
		"jsonrpc": "2.0",
		"id":      pingID,
		"method":  "ping",
	}
	res, fail := rt.transport.PostJSONRPC(ctx, mcpSessionID, pingPayload)
	if fail != nil || res.Envelope == nil {
		return false
	}
	_, hasErr := res.Envelope["error"]
	_, hasRes := res.Envelope["result"]
	return !hasErr && hasRes
}

func (rt *proxyRuntime) rebindSessionOnMCP(
	ctx context.Context,
	mcpSessionID string,
	rebindArgs map[string]any,
	identitySID, identitySecret string,
) *UpstreamFailure {
	internalRebindHeaders := map[string]string{
		protocol.HeaderInternalRebind: "1",
	}

	registerArgs := rebindArgs
	if registerArgs == nil && identitySID != "" && identitySecret != "" {
		// HTTP-pre-registered session without observed vendor/workspace: query broker to bind and recover metadata.
		queryID := rt.transport.NextRequestID()
		queryPayload := map[string]any{
			"jsonrpc": "2.0",
			"id":      queryID,
			"method":  "tools/call",
			"params": map[string]any{
				"name": "query",
				"arguments": map[string]any{
					"view":           "sessions",
					"session_id":     identitySID,
					"caller_session": identitySID,
					"session_secret": identitySecret,
				},
			},
		}
		queryRes, fail := rt.transport.PostJSONRPCWithHeaders(ctx, mcpSessionID, queryPayload, internalRebindHeaders)
		if fail != nil {
			return fail
		}
		toolRes, fail := extractSuccessfulToolResult(queryRes.Envelope, "query")
		if fail != nil {
			return fail
		}
		rt.stateMu.Lock()
		rt.state.Identity.ObserveQuerySessionResponse(toolRes)
		registerArgs = rt.state.Identity.RebindRegisterArguments()
		rt.stateMu.Unlock()
	}

	if registerArgs != nil {
		regID := rt.transport.NextRequestID()
		regPayload := map[string]any{
			"jsonrpc": "2.0",
			"id":      regID,
			"method":  "tools/call",
			"params": map[string]any{
				"name":      "register",
				"arguments": registerArgs,
			},
		}
		regRes, fail := rt.transport.PostJSONRPCWithHeaders(ctx, mcpSessionID, regPayload, internalRebindHeaders)
		if fail != nil {
			return fail
		}
		toolRes, fail := extractSuccessfulToolResult(regRes.Envelope, "register")
		if fail != nil {
			return fail
		}
		rt.stateMu.Lock()
		rt.state.ObserveToolCallResponse("register", toolRes)
		rt.stateMu.Unlock()
	}

	return nil
}

func (rt *proxyRuntime) ensureSSERelayStarted() {
	if rt.sseStarted.Swap(true) {
		rt.notifySSEWake()
		return
	}
	rt.wg.Add(1)
	go func() {
		defer rt.wg.Done()
		rt.runSSERelay()
	}()
}

func (rt *proxyRuntime) runSSERelay() {
	var consecutiveFailures uint32
	var reconnectDeadline time.Time
	hasDeadline := false

	for rt.ctx.Err() == nil {
		gen := rt.generation.Load()
		rt.stateMu.Lock()
		mcpSID := rt.state.UpstreamMCPSessionID
		rt.stateMu.Unlock()

		if mcpSID == "" {
			select {
			case <-rt.ctx.Done():
				return
			case <-rt.sseWake:
				continue
			}
		}

		streamCtx, streamCancel := context.WithCancel(rt.ctx)
		resp, fail := rt.transport.OpenSSEStream(streamCtx, mcpSID)
		if fail == nil {
			consecutiveFailures = 0
			hasDeadline = false

			// Watch for generation bumps or shutdown to close the SSE body promptly.
			watchDone := make(chan struct{})
			go func() {
				defer close(watchDone)
				for {
					select {
					case <-streamCtx.Done():
						return
					case <-rt.sseWake:
						if rt.generation.Load() != gen {
							streamCancel()
							_ = resp.Body.Close()
							return
						}
					}
				}
			}()

			_ = readSSEEvents(resp.Body, func(ev sseEvent) bool {
				if streamCtx.Err() != nil {
					return true
				}
				if eventObj, ok := decodeSSEJSON(ev); ok && isServerNotification(eventObj) {
					rt.sendStdout(eventObj)
				}
				return false
			})
			_ = resp.Body.Close()
			streamCancel()
			<-watchDone
		} else {
			streamCancel()
			if rt.ctx.Err() != nil {
				return
			}
			if fail.IsPermanentClientError() {
				return
			}
		}

		if rt.ctx.Err() != nil {
			return
		}
		if rt.generation.Load() != gen {
			continue
		}

		if !hasDeadline {
			reconnectDeadline = time.Now().Add(rt.transport.RetryPolicy().ReconnectTimeout)
			hasDeadline = true
		}
		if consecutiveFailures >= MaxReconnectAttempts || !time.Now().Before(reconnectDeadline) {
			return
		}
		backoff := rt.transport.RetryPolicy().BackoffForAttempt(consecutiveFailures)
		consecutiveFailures++

		reconnectedFreshly, recErr := rt.ensureReconnected(rt.ctx, gen, reconnectDeadline, backoff)
		if recErr != nil {
			if rt.ctx.Err() != nil || recErr.IsPermanentClientError() || recErr.Kind == FailureProtocol {
				return
			}
		} else if !reconnectedFreshly {
			_ = sleepBackoffCancellable(rt.ctx, backoff, reconnectDeadline)
		}
	}
}

func (rt *proxyRuntime) cancelInFlightRequest(downstreamID any, reason string) {
	targetKey := CanonicalRequestKey(downstreamID)

	rt.inFlightMu.Lock()
	var cancels []context.CancelFunc
	for k, fn := range rt.inFlightCancels {
		if k.DownstreamKey == targetKey {
			cancels = append(cancels, fn)
		}
	}
	rt.inFlightMu.Unlock()

	rt.stateMu.Lock()
	mcpSID := rt.state.UpstreamMCPSessionID
	upstreamIDs := rt.state.LookupInFlightUpstreamIDs(downstreamID)
	rt.stateMu.Unlock()

	for _, fn := range cancels {
		fn()
	}
	for _, uid := range upstreamIDs {
		uidCopy := uid
		go rt.transport.SendCancelled(mcpSID, uidCopy, reason)
	}
}

func (rt *proxyRuntime) cleanShutdown() {
	rt.cancel()

	rt.stateMu.Lock()
	mcpSID := rt.state.UpstreamMCPSessionID
	upstreamIDs := rt.state.InFlightUpstreamIDs()
	sessionID := rt.state.Identity.SessionID
	sessionSecret := rt.state.Identity.SessionSecret
	vendor := rt.state.Identity.Vendor
	rt.stateMu.Unlock()

	for _, uid := range upstreamIDs {
		rt.transport.SendCancelled(mcpSID, uid, "client stdin EOF")
	}
	if mcpSID != "" {
		rt.transport.DeleteSession(mcpSID)
	}
	if sessionID != "" {
		if parsed, err := core.ParseSessionId(sessionID); err == nil {
			effSecret := sessionSecret
			if effSecret == "" {
				effSecret = LookupCachedSessionSecretInRoot(rt.cfg.StateRoot, sessionID, vendor)
			}
			rt.transport.CancelWaitersOnExit(parsed, effSecret)
		}
	}
}

func sleepBackoffCancellable(ctx context.Context, backoff time.Duration, deadline time.Time) error {
	rem := time.Until(deadline)
	if rem <= 0 {
		return nil
	}
	delay := min(backoff, rem)
	if delay <= 0 {
		return nil
	}
	return sleepWithContext(ctx, delay)
}

func extractSuccessfulToolResult(envelope map[string]any, toolName string) (map[string]any, *UpstreamFailure) {
	if envelope == nil {
		return nil, &UpstreamFailure{
			Kind:    FailureProtocol,
			Message: fmt.Sprintf("empty %s response during reconnect", toolName),
		}
	}
	if errVal, exists := envelope["error"]; exists && errVal != nil {
		return nil, &UpstreamFailure{
			Kind:    FailureProtocol,
			Message: fmt.Sprintf("reconnect %s JSON-RPC error: %v", toolName, errVal),
		}
	}
	toolRes, ok := envelope["result"].(map[string]any)
	if !ok || toolRes == nil {
		return nil, &UpstreamFailure{
			Kind:    FailureProtocol,
			Message: fmt.Sprintf("missing result in reconnect %s response", toolName),
		}
	}
	if isErr, _ := toolRes["isError"].(bool); isErr {
		detail := fmt.Sprintf("reconnect %s returned isError=true", toolName)
		if _, err := UnwrapToolCallResult(toolRes); err != nil {
			detail = err.Error()
		}
		return nil, &UpstreamFailure{Kind: FailureProtocol, Message: detail}
	}
	return toolRes, nil
}

func isServerNotification(event map[string]any) bool {
	if event == nil {
		return false
	}
	_, hasID := event["id"]
	method, hasMethod := event["method"].(string)
	return !hasID && hasMethod && method != ""
}

func jsonrpcErrorEnvelope(id any, code int, message string) map[string]any {
	return map[string]any{
		"jsonrpc": "2.0",
		"id":      id,
		"error": map[string]any{
			"code":    code,
			"message": message,
		},
	}
}

var _ = errors.Is
