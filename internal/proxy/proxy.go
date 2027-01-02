package proxy

import (
	"bufio"
	"context"
	"encoding/json"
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
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/harness"
)

const (
	jsonrpcServerError        = -32000
	jsonrpcMethodNotFound     = -32601
	jsonrpcParseError         = -32700
	stdoutChannelCapacity     = 256
	notificationQueueCapacity = 64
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
	SSEReadTimeout            time.Duration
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

	sseReadTimeout := cfg.SSEReadTimeout
	if sseReadTimeout <= 0 {
		sseReadTimeout = UpstreamSSEReadTimeout
	}
	transport := NewUpstreamTransportWithTimeouts(
		endpoint.BaseURL,
		endpoint.MCPURL,
		retryPolicy,
		UpstreamConnectTimeout,
		UpstreamTCPKeepAlive,
		sseReadTimeout,
	)
	stdoutCh := make(chan map[string]any, stdoutChannelCapacity)
	notifCh := make(chan downstreamNotification, notificationQueueCapacity)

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
				cancel()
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
		notifCh:         notifCh,
		sseWake:         make(chan struct{}, 1),
		ctx:             ctx,
		cancel:          cancel,
	}
	transport.SetNotificationHandler(rt.sendStdout)

	rt.wg.Add(1)
	go func() {
		defer rt.wg.Done()
		rt.runNotificationWorker()
	}()

	lineCh := make(chan lineReadResult, 16)
	go func() {
		defer close(lineCh)
		scanner := bufio.NewScanner(reader)
		// Support large JSON-RPC payloads (up to 16 MiB).
		scanner.Buffer(make([]byte, 64*1024), 16*1024*1024)
		for scanner.Scan() {
			select {
			case lineCh <- lineReadResult{line: scanner.Text()}:
			case <-ctx.Done():
				return
			}
		}
		if err := scanner.Err(); err != nil {
			select {
			case lineCh <- lineReadResult{err: err}:
			case <-ctx.Done():
			}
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

	close(notifCh)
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

type downstreamNotification struct {
	method string
	params map[string]any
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
	notifCh         chan downstreamNotification
	sseMu           sync.Mutex
	sseStarted      bool
	sseStartSeq     uint64
	sseWake         chan struct{}
	ctx             context.Context
	cancel          context.CancelFunc
	wg              sync.WaitGroup
}

func (rt *proxyRuntime) sendStdout(msg map[string]any) {
	select {
	case <-rt.ctx.Done():
		return
	default:
	}
	select {
	case rt.stdoutCh <- msg:
	case <-rt.ctx.Done():
	}
}

func (rt *proxyRuntime) enqueueNotification(method string, params map[string]any) {
	select {
	case rt.notifCh <- downstreamNotification{method: method, params: params}:
	case <-rt.ctx.Done():
	default:
		// Bounded queue saturated: drop instead of stalling stdin readLoop.
	}
}

func (rt *proxyRuntime) runNotificationWorker() {
	for {
		select {
		case <-rt.ctx.Done():
			return
		case notif, ok := <-rt.notifCh:
			if !ok {
				return
			}
			rt.handleDownstreamNotification(notif.method, notif.params)
		}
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
		if method == "notifications/cancelled" {
			rt.handleDownstreamNotification(method, params)
		} else if method != "" {
			rt.enqueueNotification(method, params)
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
