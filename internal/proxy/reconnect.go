package proxy

import (
	"context"
	"fmt"
	"time"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/protocol"
)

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
		rt.stateMu.Lock()
		shouldSSE = rt.state.ShouldRunSSE()
		rt.stateMu.Unlock()
		rt.generation.Add(1)
		if shouldSSE {
			rt.ensureSSERelayStarted()
		} else {
			rt.notifySSEWake()
		}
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

	rt.stateMu.Lock()
	shouldSSE = rt.state.ShouldRunSSE()
	rt.stateMu.Unlock()
	rt.generation.Add(1)
	if shouldSSE {
		rt.ensureSSERelayStarted()
	} else {
		rt.notifySSEWake()
	}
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
	rt.sseMu.Lock()
	if rt.ctx.Err() != nil {
		rt.sseMu.Unlock()
		return
	}
	rt.sseStartSeq++
	if rt.sseStarted {
		rt.sseMu.Unlock()
		rt.notifySSEWake()
		return
	}
	rt.sseStarted = true
	rt.wg.Add(1)
	rt.sseMu.Unlock()

	go func() {
		defer rt.wg.Done()
		rt.runSSERelay()
	}()
}

func (rt *proxyRuntime) runSSERelay() {
	var (
		lastGen    uint64
		hasLastGen bool
		lastSeq    uint64
	)
	rt.sseMu.Lock()
	lastSeq = rt.sseStartSeq
	rt.sseMu.Unlock()
	defer func() {
		restart := false
		rt.sseMu.Lock()
		if rt.ctx.Err() == nil && ((hasLastGen && rt.generation.Load() != lastGen) || rt.sseStartSeq != lastSeq) {
			restart = true
			rt.wg.Add(1)
		} else {
			rt.sseStarted = false
		}
		rt.sseMu.Unlock()
		if restart {
			go func() {
				defer rt.wg.Done()
				rt.runSSERelay()
			}()
		}
	}()

	var consecutiveFailures uint32
	var reconnectDeadline time.Time
	hasDeadline := false

	for rt.ctx.Err() == nil {
		gen := rt.generation.Load()
		lastGen = gen
		hasLastGen = true
		rt.sseMu.Lock()
		lastSeq = rt.sseStartSeq
		rt.sseMu.Unlock()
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

			// Watch for generation bumps or shutdown to cancel the SSE stream promptly.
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
