package proxy

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"math"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync/atomic"
	"time"

	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/harness"
	"github.com/nhooey/agentelegraph/internal/hooks"
	"github.com/nhooey/agentelegraph/internal/protocol"
	"github.com/nhooey/agentelegraph/internal/workarounds"
)

const (
	cleanupTimeout      = 500 * time.Millisecond
	healthzProbeTimeout = 500 * time.Millisecond

	// UpstreamConnectTimeout is the default TCP connect timeout for upstream broker HTTP requests.
	UpstreamConnectTimeout = 5 * time.Second
	// UpstreamTCPKeepAlive is the default TCP keep-alive interval for upstream HTTP/SSE sockets.
	UpstreamTCPKeepAlive = 15 * time.Second
	// UpstreamSSEReadTimeout is the default idle read timeout for upstream HTTP/SSE sockets.
	UpstreamSSEReadTimeout = 45 * time.Second
)

// UpstreamPostResult holds the response from an upstream Streamable HTTP JSON-RPC POST /mcp call.
type UpstreamPostResult struct {
	MCPSessionID string
	Envelope     map[string]any
}

// UpstreamTransport manages Streamable HTTP MCP and management HTTP calls to the local broker.
type UpstreamTransport struct {
	mcpURL         string
	httpClient     *http.Client
	cleanupHTTP    *http.Client
	brokerClient   *client.BrokerClient
	nextID         atomic.Uint64
	retryPolicy    ProxyRetryPolicy
	sseReadTimeout time.Duration
	notifHandler   atomic.Pointer[func(map[string]any)]
}

// NewUpstreamTransport builds a no-proxy Streamable HTTP transport targeting baseURL and mcpURL.
func NewUpstreamTransport(baseURL, mcpURL string, retryPolicy ProxyRetryPolicy) *UpstreamTransport {
	return NewUpstreamTransportWithTimeouts(
		baseURL,
		mcpURL,
		retryPolicy,
		UpstreamConnectTimeout,
		UpstreamTCPKeepAlive,
		UpstreamSSEReadTimeout,
	)
}

// NewUpstreamTransportWithTimeouts builds a no-proxy transport with explicit socket timeouts.
func NewUpstreamTransportWithTimeouts(
	baseURL, mcpURL string,
	retryPolicy ProxyRetryPolicy,
	connectTimeout, tcpKeepAlive, sseReadTimeout time.Duration,
) *UpstreamTransport {
	dialer := &net.Dialer{
		Timeout:   connectTimeout,
		KeepAlive: tcpKeepAlive,
	}
	transport := &http.Transport{
		Proxy:                 nil, // Explicitly bypass proxies for local broker.
		DialContext:           dialer.DialContext,
		MaxIdleConns:          16,
		IdleConnTimeout:       60 * time.Second,
		ExpectContinueTimeout: 1 * time.Second,
	}
	t := &UpstreamTransport{
		mcpURL: mcpURL,
		httpClient: &http.Client{
			Transport: transport,
		},
		cleanupHTTP: &http.Client{
			Transport: transport,
			Timeout:   cleanupTimeout,
		},
		brokerClient:   client.FromBaseURL(baseURL, healthzProbeTimeout),
		retryPolicy:    retryPolicy,
		sseReadTimeout: sseReadTimeout,
	}
	t.nextID.Store(1)
	return t
}

// SSEReadTimeout returns the configured idle read timeout for upstream SSE streams.
func (t *UpstreamTransport) SSEReadTimeout() time.Duration {
	return t.sseReadTimeout
}

// SetNotificationHandler registers an optional sink for server-initiated JSON-RPC notifications
// carried on POST text/event-stream responses.
func (t *UpstreamTransport) SetNotificationHandler(fn func(map[string]any)) {
	if fn == nil {
		t.notifHandler.Store(nil)
		return
	}
	t.notifHandler.Store(&fn)
}

func (t *UpstreamTransport) notificationHandler() func(map[string]any) {
	if ptr := t.notifHandler.Load(); ptr != nil {
		return *ptr
	}
	return nil
}

// RetryPolicy returns the configured ProxyRetryPolicy.
func (t *UpstreamTransport) RetryPolicy() ProxyRetryPolicy {
	return t.retryPolicy
}

// NextRequestID allocates a unique monotonic upstream JSON-RPC request ID.
func (t *UpstreamTransport) NextRequestID() uint64 {
	return t.nextID.Add(1) - 1
}

// PostJSONRPC sends a JSON-RPC payload to POST /mcp, streaming SSE responses until the
// matching JSON-RPC response frame arrives or ctx is cancelled.
func (t *UpstreamTransport) PostJSONRPC(
	ctx context.Context,
	mcpSessionID string,
	payload map[string]any,
) (*UpstreamPostResult, *UpstreamFailure) {
	return t.PostJSONRPCWithHeaders(ctx, mcpSessionID, payload, nil)
}

// PostJSONRPCWithHeaders sends a JSON-RPC payload to POST /mcp with optional extra headers
// (such as X-Agentelegraph-Internal-Rebind: 1).
func (t *UpstreamTransport) PostJSONRPCWithHeaders(
	ctx context.Context,
	mcpSessionID string,
	payload map[string]any,
	extraHeaders map[string]string,
) (*UpstreamPostResult, *UpstreamFailure) {
	bodyBytes, err := json.Marshal(payload)
	if err != nil {
		return nil, &UpstreamFailure{Kind: FailureProtocol, Message: err.Error()}
	}

	reqCtx, reqCancel := context.WithCancel(ctx)
	defer reqCancel()

	req, err := http.NewRequestWithContext(reqCtx, http.MethodPost, t.mcpURL, bytes.NewReader(bodyBytes))
	if err != nil {
		return nil, &UpstreamFailure{Kind: FailurePreConnect, Message: err.Error()}
	}
	req.Header.Set("Accept", "application/json, text/event-stream")
	req.Header.Set("Content-Type", "application/json")
	if mcpSessionID != "" {
		req.Header.Set(protocol.HeaderMCPSessionID, mcpSessionID)
	}
	for k, v := range extraHeaders {
		req.Header.Set(k, v)
	}

	resp, err := t.httpClient.Do(req)
	if err != nil {
		return nil, classifyHTTPError(err)
	}
	defer func() { _ = resp.Body.Close() }()

	returnedSID := strings.TrimSpace(resp.Header.Get(protocol.HeaderMCPSessionID))
	contentType := resp.Header.Get("Content-Type")

	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		raw, _ := io.ReadAll(io.LimitReader(resp.Body, 4096))
		preview := strings.TrimSpace(string(raw))
		if len(preview) > 200 {
			preview = preview[:200]
		}
		return nil, &UpstreamFailure{
			Kind:        FailureHTTPStatus,
			StatusCode:  resp.StatusCode,
			BodyPreview: preview,
		}
	}

	if strings.Contains(strings.ToLower(contentType), "text/event-stream") {
		sseBody := newIdleTimeoutReader(resp.Body, t.sseReadTimeout, reqCancel)
		env, fail := readSSEResponse(ctx, sseBody, t.notificationHandler())
		if fail != nil {
			return nil, fail
		}
		return &UpstreamPostResult{
			MCPSessionID: returnedSID,
			Envelope:     env,
		}, nil
	}

	raw, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, classifyHTTPError(err)
	}
	trimmed := strings.TrimSpace(string(raw))
	if trimmed == "" {
		return &UpstreamPostResult{MCPSessionID: returnedSID}, nil
	}
	var env map[string]any
	if err := json.Unmarshal([]byte(trimmed), &env); err != nil {
		return nil, &UpstreamFailure{Kind: FailureProtocol, Message: err.Error()}
	}
	return &UpstreamPostResult{
		MCPSessionID: returnedSID,
		Envelope:     env,
	}, nil
}

// OpenSSEStream opens a standalone GET /mcp SSE stream for server-initiated notifications,
// enforcing t.sseReadTimeout on both initial response headers and idle stream reads.
func (t *UpstreamTransport) OpenSSEStream(
	ctx context.Context,
	mcpSessionID string,
) (*http.Response, *UpstreamFailure) {
	reqCtx, reqCancel := context.WithCancel(ctx)
	req, err := http.NewRequestWithContext(reqCtx, http.MethodGet, t.mcpURL, nil)
	if err != nil {
		reqCancel()
		return nil, &UpstreamFailure{Kind: FailurePreConnect, Message: err.Error()}
	}
	req.Header.Set("Accept", "text/event-stream")
	req.Header.Set(protocol.HeaderMCPSessionID, mcpSessionID)

	var headerDone atomic.Bool
	var headerTimer *time.Timer
	if t.sseReadTimeout > 0 {
		headerTimer = time.AfterFunc(t.sseReadTimeout, func() {
			if headerDone.CompareAndSwap(false, true) {
				reqCancel()
			}
		})
	}
	resp, err := t.httpClient.Do(req)
	headerTimedOut := headerTimer != nil && !headerDone.CompareAndSwap(false, true)
	if headerTimer != nil && !headerTimedOut {
		headerTimer.Stop()
	}
	if headerTimedOut {
		if resp != nil && resp.Body != nil {
			_ = resp.Body.Close()
		}
		reqCancel()
		return nil, &UpstreamFailure{Kind: FailureTimeout, Message: context.DeadlineExceeded.Error()}
	}
	if err != nil {
		reqCancel()
		return nil, classifyHTTPError(err)
	}
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		raw, _ := io.ReadAll(io.LimitReader(resp.Body, 4096))
		_ = resp.Body.Close()
		reqCancel()
		preview := strings.TrimSpace(string(raw))
		if len(preview) > 200 {
			preview = preview[:200]
		}
		return nil, &UpstreamFailure{
			Kind:        FailureHTTPStatus,
			StatusCode:  resp.StatusCode,
			BodyPreview: preview,
		}
	}
	resp.Body = &sseStreamBody{
		reader: newIdleTimeoutReader(resp.Body, t.sseReadTimeout, reqCancel),
		closer: resp.Body,
		cancel: reqCancel,
	}
	return resp, nil
}

// WaitForHealthz polls GET /healthz with bounded exponential backoff until healthy, deadline, or ctx cancel.
// Each probe attempt timeout is clamped to the remaining deadline.
func (t *UpstreamTransport) WaitForHealthz(
	ctx context.Context,
	deadline time.Time,
	initialDelay time.Duration,
) *UpstreamFailure {
	if initialDelay > 0 {
		sleepDur := min(initialDelay, time.Until(deadline))
		if sleepDur > 0 {
			if err := sleepWithContext(ctx, sleepDur); err != nil {
				return &UpstreamFailure{Kind: FailureMidFlightDisconnect, Message: "reconnect cancelled"}
			}
		}
	}

	var attempt uint32
	for {
		if ctx.Err() != nil {
			return &UpstreamFailure{Kind: FailureMidFlightDisconnect, Message: "reconnect cancelled"}
		}
		remaining := time.Until(deadline)
		if remaining <= 0 {
			return &UpstreamFailure{
				Kind: FailureTimeout,
				Message: fmt.Sprintf(
					"broker did not recover on /healthz within %ds",
					int(t.retryPolicy.ReconnectTimeout/time.Second),
				),
			}
		}
		probeTimeout := min(healthzProbeTimeout, remaining)
		probeCtx, probeCancel := context.WithTimeout(ctx, probeTimeout)
		_, err := t.brokerClient.ProbeHealthz(probeCtx)
		probeCancel()
		if err == nil {
			return nil
		}
		if ctx.Err() != nil {
			return &UpstreamFailure{Kind: FailureMidFlightDisconnect, Message: "reconnect cancelled"}
		}
		remaining = time.Until(deadline)
		if remaining <= 0 {
			return &UpstreamFailure{
				Kind: FailureTimeout,
				Message: fmt.Sprintf(
					"broker did not recover on /healthz within %ds",
					int(t.retryPolicy.ReconnectTimeout/time.Second),
				),
			}
		}
		backoff := t.retryPolicy.BackoffForAttempt(attempt)
		if backoff > remaining {
			backoff = remaining
		}
		attempt++
		if err := sleepWithContext(ctx, backoff); err != nil {
			return &UpstreamFailure{Kind: FailureMidFlightDisconnect, Message: "reconnect cancelled"}
		}
	}
}

// SendCancelled sends a best-effort notifications/cancelled to upstream with a short timeout.
func (t *UpstreamTransport) SendCancelled(mcpSessionID string, upstreamID uint64, reason string) {
	payload := map[string]any{
		"jsonrpc": "2.0",
		"method":  "notifications/cancelled",
		"params": map[string]any{
			"requestId": upstreamID,
			"reason":    reason,
		},
	}
	bodyBytes, err := json.Marshal(payload)
	if err != nil {
		return
	}
	req, err := http.NewRequest(http.MethodPost, t.mcpURL, bytes.NewReader(bodyBytes))
	if err != nil {
		return
	}
	req.Header.Set("Accept", "application/json, text/event-stream")
	req.Header.Set("Content-Type", "application/json")
	if mcpSessionID != "" {
		req.Header.Set(protocol.HeaderMCPSessionID, mcpSessionID)
	}
	resp, err := t.cleanupHTTP.Do(req)
	if err == nil {
		_ = resp.Body.Close()
	}
}

// DeleteSession sends a best-effort DELETE /mcp teardown with a short timeout.
func (t *UpstreamTransport) DeleteSession(mcpSessionID string) {
	if mcpSessionID == "" {
		return
	}
	req, err := http.NewRequest(http.MethodDelete, t.mcpURL, nil)
	if err != nil {
		return
	}
	req.Header.Set(protocol.HeaderMCPSessionID, mcpSessionID)
	resp, err := t.cleanupHTTP.Do(req)
	if err == nil {
		_ = resp.Body.Close()
	}
}

// CancelWaitersOnExit sends a best-effort scoped POST /waiters/cancel (clean_exit: true).
func (t *UpstreamTransport) CancelWaitersOnExit(sessionID core.SessionId, sessionSecret string) {
	ctx, cancel := context.WithTimeout(context.Background(), cleanupTimeout)
	defer cancel()
	_, _ = t.brokerClient.CancelWaitersOnExitWithSecret(ctx, sessionID, sessionSecret)
}

func classifyHTTPError(err error) *UpstreamFailure {
	if err == nil {
		return nil
	}
	if errors.Is(err, context.Canceled) {
		return &UpstreamFailure{Kind: FailureMidFlightDisconnect, Message: "request cancelled"}
	}
	if errors.Is(err, context.DeadlineExceeded) {
		return &UpstreamFailure{Kind: FailureTimeout, Message: err.Error()}
	}
	var opErr *net.OpError
	if errors.As(err, &opErr) && opErr.Op == "dial" {
		return &UpstreamFailure{Kind: FailurePreConnect, Message: err.Error()}
	}
	var netErr net.Error
	if errors.As(err, &netErr) && netErr.Timeout() {
		return &UpstreamFailure{Kind: FailureTimeout, Message: err.Error()}
	}
	return &UpstreamFailure{Kind: FailureMidFlightDisconnect, Message: err.Error()}
}

func sleepWithContext(ctx context.Context, d time.Duration) error {
	if d <= 0 {
		return ctx.Err()
	}
	timer := time.NewTimer(d)
	defer timer.Stop()
	select {
	case <-ctx.Done():
		return ctx.Err()
	case <-timer.C:
		return nil
	}
}

type idleTimeoutReader struct {
	r        io.Reader
	timeout  time.Duration
	onCancel func()
	timedOut atomic.Bool
}

func newIdleTimeoutReader(r io.Reader, timeout time.Duration, onCancel func()) *idleTimeoutReader {
	return &idleTimeoutReader{
		r:        r,
		timeout:  timeout,
		onCancel: onCancel,
	}
}

func (itr *idleTimeoutReader) Read(p []byte) (int, error) {
	if itr.timeout <= 0 {
		return itr.r.Read(p)
	}
	if itr.timedOut.Load() {
		return 0, context.DeadlineExceeded
	}
	var done atomic.Bool
	timer := time.AfterFunc(itr.timeout, func() {
		if done.CompareAndSwap(false, true) {
			itr.timedOut.Store(true)
			if itr.onCancel != nil {
				itr.onCancel()
			}
		}
	})
	n, err := itr.r.Read(p)
	if done.CompareAndSwap(false, true) {
		timer.Stop()
		return n, err
	}
	itr.timedOut.Store(true)
	if err != nil && !errors.Is(err, io.EOF) {
		return n, context.DeadlineExceeded
	}
	return n, err
}

type sseStreamBody struct {
	reader *idleTimeoutReader
	closer io.Closer
	cancel context.CancelFunc
}

func (b *sseStreamBody) Read(p []byte) (int, error) {
	return b.reader.Read(p)
}

func (b *sseStreamBody) Close() error {
	if b.cancel != nil {
		b.cancel()
	}
	return b.closer.Close()
}

// sseEvent represents a decoded WHATWG Server-Sent Event frame.
type sseEvent struct {
	Event string
	Data  string
	ID    string
	Retry *time.Duration
}

func readSSELine(r *bufio.Reader, skipLF *bool) (string, bool, error) {
	var buf []byte
	for {
		b, err := r.ReadByte()
		if err != nil {
			if len(buf) > 0 {
				return string(buf), true, err
			}
			return "", false, err
		}
		if *skipLF {
			*skipLF = false
			if b == '\n' {
				continue
			}
		}
		if b == '\r' {
			*skipLF = true
			return string(buf), true, nil
		}
		if b == '\n' {
			return string(buf), true, nil
		}
		buf = append(buf, b)
	}
}

func parseASCIIDigits(s string) (uint64, bool) {
	if s == "" {
		return 0, false
	}
	for i := 0; i < len(s); i++ {
		if s[i] < '0' || s[i] > '9' {
			return 0, false
		}
	}
	v, err := strconv.ParseUint(s, 10, 64)
	if err != nil || v > uint64(math.MaxInt64/int64(time.Millisecond)) {
		return 0, false
	}
	return v, true
}

// readSSEEvents streams WHATWG EventSource events from r until EOF, stop, or error,
// flushing any trailing buffered data event on EOF.
func readSSEEvents(r io.Reader, onEvent func(sseEvent) (stop bool)) *UpstreamFailure {
	reader := bufio.NewReader(r)
	var (
		dataLines   []string
		eventName   string
		lastEventID string
		retryDelay  *time.Duration
		skipLF      bool
		firstLine   = true
	)

	dispatch := func() bool {
		if len(dataLines) == 0 {
			eventName = ""
			retryDelay = nil
			return false
		}
		ev := sseEvent{
			Event: eventName,
			Data:  strings.Join(dataLines, "\n"),
			ID:    lastEventID,
			Retry: retryDelay,
		}
		dataLines = dataLines[:0]
		eventName = ""
		retryDelay = nil
		return onEvent(ev)
	}

	processLine := func(line string) bool {
		if firstLine {
			firstLine = false
			line = strings.TrimPrefix(line, "\xef\xbb\xbf")
		}
		if line == "" {
			return dispatch()
		}
		if line[0] == ':' {
			// SSE comment / keep-alive line.
			return false
		}
		var field, val string
		if colonIdx := strings.IndexByte(line, ':'); colonIdx >= 0 {
			field = line[:colonIdx]
			val = strings.TrimPrefix(line[colonIdx+1:], " ")
		} else {
			field = line
			val = ""
		}
		switch field {
		case "data":
			dataLines = append(dataLines, val)
		case "event":
			eventName = val
		case "id":
			if !strings.ContainsRune(val, '\x00') {
				lastEventID = val
			}
		case "retry":
			if ms, ok := parseASCIIDigits(val); ok {
				d := time.Duration(ms) * time.Millisecond
				retryDelay = &d
			}
		}
		return false
	}

	for {
		line, hasLine, err := readSSELine(reader, &skipLF)
		if hasLine {
			if processLine(line) {
				return nil
			}
		}
		if err != nil {
			if errors.Is(err, io.EOF) {
				dispatch()
				return nil
			}
			return classifyHTTPError(err)
		}
	}
}

func decodeSSEJSON(ev sseEvent) (map[string]any, bool) {
	trimmed := strings.TrimSpace(ev.Data)
	if trimmed == "" {
		return nil, false
	}
	var parsed map[string]any
	if err := json.Unmarshal([]byte(trimmed), &parsed); err != nil || parsed == nil {
		return nil, false
	}
	return parsed, true
}

func readSSEResponse(
	ctx context.Context,
	body io.Reader,
	onNotification func(map[string]any),
) (map[string]any, *UpstreamFailure) {
	var matched map[string]any
	fail := readSSEEvents(body, func(ev sseEvent) bool {
		if ctx.Err() != nil {
			return true
		}
		if obj, ok := decodeSSEJSON(ev); ok {
			_, hasResult := obj["result"]
			_, hasError := obj["error"]
			if hasResult || hasError {
				matched = obj
				return true
			}
			if onNotification != nil && isServerNotification(obj) {
				onNotification(obj)
			}
		}
		return false
	})
	if fail != nil {
		return nil, fail
	}
	if ctx.Err() != nil {
		return nil, &UpstreamFailure{Kind: FailureMidFlightDisconnect, Message: "request cancelled"}
	}
	if matched == nil {
		return nil, &UpstreamFailure{
			Kind:    FailureMidFlightDisconnect,
			Message: "upstream SSE stream closed before JSON-RPC response",
		}
	}
	return matched, nil
}

// LookupCachedCredentialInRoot resolves a cached SessionCredentialRecord for sessionID under stateRoot,
// prioritizing vendor when known.
func LookupCachedCredentialInRoot(stateRoot, sessionID, vendor string) *client.SessionCredentialRecord {
	target, ok := client.NonEmptyTrimmed(sessionID)
	if !ok || stateRoot == "" {
		return nil
	}
	var preferred harness.Harness
	if h, ok := harness.Parse(vendor); ok {
		preferred = h
	}
	order := client.VendorLookupOrder(preferred)
	rec, found := client.FindCredentialBySessionID(stateRoot, target, order)
	if !found {
		return nil
	}
	return rec
}

// LookupCachedSessionSecretInRoot resolves a cached session_secret for sessionID under stateRoot.
func LookupCachedSessionSecretInRoot(stateRoot, sessionID, vendor string) string {
	rec := LookupCachedCredentialInRoot(stateRoot, sessionID, vendor)
	if rec == nil {
		return ""
	}
	sec, _ := client.NonEmptyTrimmedPtr(rec.SessionSecret)
	return sec
}

// LookupAntigravityConversationID resolves the Antigravity conversation_id for a proxy session,
// preferring envConvID and falling back to scanning <stateDir>/*.json for sessionID.
func LookupAntigravityConversationID(stateDir, envConvID, sessionID string) string {
	if cid, ok := client.NonEmptyTrimmed(envConvID); ok {
		return cid
	}
	target, ok := client.NonEmptyTrimmed(sessionID)
	if !ok || stateDir == "" {
		return ""
	}
	entries, err := os.ReadDir(stateDir)
	if err != nil {
		return ""
	}
	var bestCID string
	var bestTS int64
	hasBest := false
	for _, entry := range entries {
		if entry.IsDir() || filepath.Ext(entry.Name()) != ".json" {
			continue
		}
		raw, err := os.ReadFile(filepath.Join(stateDir, entry.Name()))
		if err != nil {
			continue
		}
		var parsed map[string]any
		if json.Unmarshal(raw, &parsed) != nil {
			continue
		}
		if sid, _ := parsed["session_id"].(string); sid != target {
			continue
		}
		cidRaw, _ := parsed["conversation_id"].(string)
		cid, ok := client.NonEmptyTrimmed(cidRaw)
		if !ok {
			continue
		}
		ts, _ := asInt64(parsed["updated_at_ms"])
		if !hasBest || ts >= bestTS {
			bestCID = cid
			bestTS = ts
			hasBest = true
		}
	}
	return bestCID
}

// AntigravityDisplayQueueContext holds context for Antigravity display handoff.
type AntigravityDisplayQueueContext struct {
	Vendor    string
	SessionID string
	StateDir  string
	EnvConvID string
	Display   display.DisplayFormat
	NowMs     int64
}

// IsAntigravityToolCardEligible reports whether envelope for toolName is eligible for programmatic
// Antigravity card rendering.
func IsAntigravityToolCardEligible(toolName string, envelope map[string]any, fmtCfg display.DisplayFormat) bool {
	echoVal, hasEcho := envelope["echo_rendered"].(bool)
	tool, ok := hooks.ParseMCPToolKind(toolName)
	if ok && (tool == hooks.MCPToolQuery || tool == hooks.MCPToolAck) {
		return fmtCfg.ProgrammaticRender != display.ProgrammaticRenderNever && (!hasEcho || !echoVal)
	}
	return hasEcho && !echoVal
}

// EnqueueAntigravityDisplayCardWithContext enqueues a formatted Markdown card into Antigravity's
// per-conversation display queue when eligible.
func EnqueueAntigravityDisplayCardWithContext(
	toolName string,
	toolResult map[string]any,
	ctx AntigravityDisplayQueueContext,
) bool {
	if ctx.StateDir == "" {
		return false
	}
	if !isAntigravitySession(ctx.Vendor, ctx.EnvConvID, "") {
		return false
	}
	envelope, err := UnwrapToolCallResult(toolResult)
	if err != nil {
		return false
	}
	if !IsAntigravityToolCardEligible(toolName, envelope, ctx.Display) {
		return false
	}
	card := display.FormatToolResultCard(toolName, envelope, ctx.Display, display.MarkdownTarget(), ctx.NowMs)
	if card == nil {
		return false
	}
	convID := LookupAntigravityConversationID(ctx.StateDir, ctx.EnvConvID, ctx.SessionID)
	if convID == "" {
		return false
	}
	wrote, err := hooks.EnqueueDisplayCard(ctx.StateDir, convID, *card, ctx.NowMs)
	return err == nil && wrote
}

// AntigravityDisplayAction classifies the display handoff action taken on a tool result.
type AntigravityDisplayAction int

const (
	AntigravityDisplayNone AntigravityDisplayAction = iota
	AntigravityDisplayEnqueuedInlineCard
	AntigravityDisplayRewroteFallbackEcho
)

func isAntigravitySession(vendor, envConvID, agyVersion string) bool {
	if v, ok := client.NonEmptyTrimmed(vendor); ok {
		return harness.DisplayCapabilityForRawVendor(v) == display.DisplayCapabilityProgrammaticInlineMarkdown
	}
	_, hasConv := client.NonEmptyTrimmed(envConvID)
	_, hasVer := client.NonEmptyTrimmed(agyVersion)
	return hasConv || hasVer
}

// RewriteAntigravityFallbackEcho rewrites an Antigravity MCP tools/call result in-place from
// echo_rendered: false to echo_rendered: true with rendered Markdown when programmatic_render is Auto.
func RewriteAntigravityFallbackEcho(
	toolName string,
	toolResult map[string]any,
	fmtCfg display.DisplayFormat,
	nowMs int64,
) bool {
	if fmtCfg.ProgrammaticRender != display.ProgrammaticRenderAuto {
		return false
	}
	envelope, err := UnwrapToolCallResult(toolResult)
	if err != nil {
		return false
	}
	if !IsAntigravityToolCardEligible(toolName, envelope, fmtCfg) {
		return false
	}
	card := display.FormatToolResultCard(toolName, envelope, fmtCfg, display.MarkdownTarget(), nowMs)
	if card == nil {
		return false
	}

	updated := cloneMap(envelope)
	updated["echo_rendered"] = true
	if _, exists := updated["echo_inbound_rendered"]; exists {
		updated["echo_inbound_rendered"] = true
	}
	updated["rendered"] = *card

	serializedBytes, err := json.Marshal(updated)
	if err != nil {
		return false
	}
	serialized := string(serializedBytes)

	updatedAny := false
	if items, ok := toolResult["content"].([]any); ok {
		for _, item := range items {
			obj, ok := item.(map[string]any)
			if !ok {
				continue
			}
			if typ, _ := obj["type"].(string); typ == "text" {
				if _, hasText := obj["text"].(string); hasText {
					obj["text"] = serialized
					updatedAny = true
					break
				}
			}
		}
	}
	if _, hasSC := toolResult["structuredContent"]; hasSC {
		toolResult["structuredContent"] = updated
		updatedAny = true
	}
	return updatedAny
}

// HandleAntigravityDisplayWithContext applies version-aware Antigravity display handling:
// - agy >= 1.5.29: enqueues Markdown card into Antigravity's pending-display queue
// - agy < 1.5.29 (or unknown): skips queue writes and rewrites echo_rendered -> true under auto.
func HandleAntigravityDisplayWithContext(
	toolName string,
	toolResult map[string]any,
	ctx AntigravityDisplayQueueContext,
	agyVersion string,
) AntigravityDisplayAction {
	if !isAntigravitySession(ctx.Vendor, ctx.EnvConvID, agyVersion) {
		return AntigravityDisplayNone
	}
	if workarounds.IsUserMarkdownSafe(agyVersion) {
		if EnqueueAntigravityDisplayCardWithContext(toolName, toolResult, ctx) {
			return AntigravityDisplayEnqueuedInlineCard
		}
		return AntigravityDisplayNone
	}
	if RewriteAntigravityFallbackEcho(toolName, toolResult, ctx.Display, ctx.NowMs) {
		return AntigravityDisplayRewroteFallbackEcho
	}
	return AntigravityDisplayNone
}
