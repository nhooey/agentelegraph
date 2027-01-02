package proxy

import (
	"bufio"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"reflect"
	"strings"
	"sync"
	"sync/atomic"
	"syscall"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/hooks"
	"github.com/nhooey/agentelegraph/internal/protocol"
)

func TestClassifyRetryPolicyAndWaitTimeout(t *testing.T) {
	if got := ClassifyToolRetryPolicy("wait"); got != ToolRetryAlways {
		t.Fatalf("wait policy = %v, want Always", got)
	}
	if got := ClassifyToolRetryPolicy("send"); got != ToolRetryPreSendOnly {
		t.Fatalf("send policy = %v, want PreSendOnly", got)
	}
	if got := ClassifyToolCallRetryPolicy("send", map[string]any{
		"to_session":      "peer-b",
		"idempotency_key": "req-1234",
	}); got != ToolRetryAlways {
		t.Fatalf("idempotent single-recipient send policy = %v, want Always", got)
	}
	if got := ClassifyToolCallRetryPolicy("send", map[string]any{
		"to_session":      "peer-b",
		"to_filter":       map[string]any{"vendor": []string{"claude"}},
		"idempotency_key": "req-1234",
	}); got != ToolRetryPreSendOnly {
		t.Fatalf("filtered send must stay PreSendOnly, got %v", got)
	}

	orig := int64(30)
	if rem := RemainingWaitTimeoutSeconds(&orig, 12*time.Second); rem == nil || *rem != 18 {
		t.Fatalf("RemainingWaitTimeoutSeconds(30, 12s) = %v, want 18", rem)
	}
	if rem := RemainingWaitTimeoutSeconds(&orig, 45*time.Second); rem == nil || *rem != 0 {
		t.Fatalf("RemainingWaitTimeoutSeconds(30, 45s) = %v, want 0", rem)
	}
	inf := int64(-1)
	if rem := RemainingWaitTimeoutSeconds(&inf, 100*time.Second); rem == nil || *rem != -1 {
		t.Fatalf("RemainingWaitTimeoutSeconds(-1, 100s) = %v, want -1", rem)
	}
}

func TestSessionIdentityOwnershipGuard(t *testing.T) {
	id := SessionIdentity{
		SessionID:     "peer-a",
		SessionSecret: "sec-a",
		Vendor:        "claude-code",
		Workspace:     "/tmp/ws",
	}

	// Same session: secret injected.
	same := id.ApplyToolCredentials("send", map[string]any{
		"from_session": "peer-a",
		"to_session":   "peer-b",
		"body":         "hi",
	}, nil, nil)
	if same["session_secret"] != "sec-a" {
		t.Fatalf("expected session_secret injected for matching session, got %v", same)
	}

	// Different session: secret MUST NOT be injected.
	other := id.ApplyToolCredentials("send", map[string]any{
		"from_session": "peer-other",
		"to_session":   "peer-b",
		"body":         "hi",
	}, nil, nil)
	if _, exists := other["session_secret"]; exists {
		t.Fatalf("session_secret leaked to foreign session: %v", other)
	}
}

func TestReadSSEResponseChunkedMultilineAndEOFFlush(t *testing.T) {
	raw := "\xef\xbb\xbf: keep-alive\r\n\r\n" +
		"event: ignored\r\nevent: message\r\nid: 7\r\nid: 8\r\nretry: nope\r\nretry: 1000\r\nunknown-no-colon\r\n" +
		"data:{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{\"step\":1}}\r\n\r\n" +
		"data: {\"jsonrpc\":\"2.0\",\r" +
		"data: \"id\":1,\"result\":{\"msg\":\"hi 🚀\"}}\r\r"

	var notifs []map[string]any
	env, fail := readSSEResponse(context.Background(), strings.NewReader(raw), func(n map[string]any) {
		notifs = append(notifs, n)
	})
	if fail != nil {
		t.Fatalf("readSSEResponse failed: %v", fail)
	}
	if len(notifs) != 1 || notifs[0]["method"] != "notifications/progress" {
		t.Fatalf("expected 1 forwarded POST-SSE notification, got %#v", notifs)
	}
	res, ok := env["result"].(map[string]any)
	if !ok || res["msg"] != "hi 🚀" {
		t.Fatalf("unexpected SSE result: %#v", env)
	}

	// Trailing event without final blank line flushes on EOF.
	eofRaw := "data: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"eof\":true}}"
	env2, fail2 := readSSEResponse(context.Background(), strings.NewReader(eofRaw), nil)
	if fail2 != nil {
		t.Fatalf("EOF flush failed: %v", fail2)
	}
	if env2["result"].(map[string]any)["eof"] != true {
		t.Fatalf("unexpected EOF result: %#v", env2)
	}

	// WHATWG ignores unknown fields without colons; stream ending without JSON-RPC response
	// reports mid-flight disconnect rather than protocol error.
	_, fail3 := readSSEResponse(context.Background(), strings.NewReader("not-valid-sse\n\n"), nil)
	if fail3 == nil || fail3.Kind != FailureMidFlightDisconnect {
		t.Fatalf("expected FailureMidFlightDisconnect for stream without response, got %v", fail3)
	}
}

func TestReadSSEEventsWHATWGCompliance(t *testing.T) {
	raw := "\xef\xbb\xbf" +
		": leading comment\r\n" +
		"event: custom\r\n" +
		"event: final\r\n" +
		"id: 42\r\n" +
		"id: bad\x00nul\r\n" +
		"retry: abc\r\n" +
		"retry: 250\r\n" +
		"ignoredfield\r\n" +
		"data:line1\r\n" +
		"data: line2\r\n" +
		"data:  two-leading-spaces\r\n" +
		"data:\r\n" +
		"data: line5\r\n\r\n" +
		// Standalone CR delimiters; id persists across events while event resets.
		"data: second\r\r" +
		// Empty event with only comments and event name must not dispatch.
		": comment-only\nevent: orphan\n\n" +
		// Clear id using bare field name without colon.
		"id\ndata: third\n\n"

	var events []sseEvent
	if fail := readSSEEvents(strings.NewReader(raw), func(ev sseEvent) bool {
		events = append(events, ev)
		return false
	}); fail != nil {
		t.Fatalf("readSSEEvents failed: %v", fail)
	}
	if len(events) != 3 {
		t.Fatalf("got %d events, want 3: %#v", len(events), events)
	}
	if events[0].Event != "final" || events[0].ID != "42" {
		t.Fatalf("event[0] meta = %+v, want Event=final ID=42", events[0])
	}
	if events[0].Retry == nil || *events[0].Retry != 250*time.Millisecond {
		t.Fatalf("event[0] retry = %v, want 250ms", events[0].Retry)
	}
	wantData0 := "line1\nline2\n two-leading-spaces\n\nline5"
	if events[0].Data != wantData0 {
		t.Fatalf("event[0].Data = %q, want %q", events[0].Data, wantData0)
	}
	if events[1].Event != "" || events[1].ID != "42" || events[1].Data != "second" {
		t.Fatalf("event[1] = %+v, want Event='' ID=42 Data='second'", events[1])
	}
	if events[2].ID != "" || events[2].Data != "third" {
		t.Fatalf("event[2] = %+v, want ID='' Data='third'", events[2])
	}
}

func TestProxyReconnectAcrossBrokerRestartAndSilentWaitRecovery(t *testing.T) {
	var (
		mu             sync.Mutex
		healthy        = true
		activeSession  = "mcp-sess-1"
		waitAttempts   int
		rebindObserved bool
		rebindHeaderOK bool
		rebindConvID   string
		rebindMetadata map[string]any
	)

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/healthz" {
			mu.Lock()
			ok := healthy
			mu.Unlock()
			w.Header().Set("Content-Type", "application/json")
			if !ok {
				w.WriteHeader(http.StatusServiceUnavailable)
				_, _ = w.Write([]byte(`{"status":"degraded"}`))
				return
			}
			_, _ = w.Write([]byte(`{"status":"ok"}`))
			return
		}
		if r.URL.Path == "/waiters/cancel" {
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"cancelled":0}`))
			return
		}
		if r.Method == http.MethodDelete && r.URL.Path == "/mcp" {
			w.WriteHeader(http.StatusOK)
			return
		}
		if r.URL.Path != "/mcp" {
			http.NotFound(w, r)
			return
		}

		var req map[string]any
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
			http.Error(w, err.Error(), http.StatusBadRequest)
			return
		}
		method, _ := req["method"].(string)
		id := req["id"]

		switch method {
		case "initialize":
			mu.Lock()
			if activeSession == "mcp-sess-1" && waitAttempts > 0 {
				activeSession = "mcp-sess-2"
			}
			sid := activeSession
			mu.Unlock()
			w.Header().Set("Content-Type", "application/json")
			w.Header().Set(protocol.HeaderMCPSessionID, sid)
			_ = json.NewEncoder(w).Encode(map[string]any{
				"jsonrpc": "2.0",
				"id":      id,
				"result": map[string]any{
					"protocolVersion": DefaultProtocolVersion,
					"capabilities":    map[string]any{},
					"serverInfo":      map[string]any{"name": "mock-broker", "version": "1.0"},
				},
			})
		case "notifications/initialized":
			w.WriteHeader(http.StatusAccepted)
		case "ping":
			mu.Lock()
			cur := activeSession
			mu.Unlock()
			if r.Header.Get(protocol.HeaderMCPSessionID) != cur {
				w.WriteHeader(http.StatusNotFound)
				return
			}
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(map[string]any{
				"jsonrpc": "2.0",
				"id":      id,
				"result":  map[string]any{},
			})
		case "tools/call":
			params, _ := req["params"].(map[string]any)
			name, _ := params["name"].(string)
			args, _ := params["arguments"].(map[string]any)
			switch name {
			case "register":
				mu.Lock()
				if r.Header.Get(protocol.HeaderInternalRebind) == "1" {
					rebindObserved = true
					rebindHeaderOK = args["session_id"] == "peer-alpha" && args["session_secret"] == "sec-alpha"
					rebindConvID, _ = args["conversation_id"].(string)
					if meta, ok := args["metadata"].(map[string]any); ok {
						rebindMetadata = cloneMap(meta)
					}
				}
				mu.Unlock()
				payload := map[string]any{
					"session": map[string]any{
						"session_id":      "peer-alpha",
						"vendor":          "claude-code",
						"workspace":       "/tmp/ws",
						"conversation_id": "conv-alpha-99",
						"metadata": map[string]any{
							"mux":  "tmux",
							"pane": "%7",
						},
					},
					"mode":           "listen",
					"session_secret": "sec-alpha",
				}
				w.Header().Set("Content-Type", "application/json")
				_ = json.NewEncoder(w).Encode(map[string]any{
					"jsonrpc": "2.0",
					"id":      id,
					"result": map[string]any{
						"structuredContent": payload,
					},
				})
			case "wait":
				mu.Lock()
				waitAttempts++
				attempt := waitAttempts
				if attempt == 1 {
					// First attempt: return broker_restarting: true and simulate broker restart.
					healthy = false
					activeSession = "mcp-sess-2"
					go func() {
						time.Sleep(40 * time.Millisecond)
						mu.Lock()
						healthy = true
						mu.Unlock()
					}()
					mu.Unlock()
					w.Header().Set("Content-Type", "application/json")
					_ = json.NewEncoder(w).Encode(map[string]any{
						"jsonrpc": "2.0",
						"id":      id,
						"result": map[string]any{
							"structuredContent": map[string]any{
								"broker_restarting": true,
								"messages":          []any{},
							},
						},
					})
					return
				}
				mu.Unlock()
				// Second attempt after silent reconnect: deliver message.
				w.Header().Set("Content-Type", "application/json")
				_ = json.NewEncoder(w).Encode(map[string]any{
					"jsonrpc": "2.0",
					"id":      id,
					"result": map[string]any{
						"structuredContent": map[string]any{
							"messages": []any{
								map[string]any{
									"id":           42,
									"from_session": "peer-beta",
									"body":         "survived restart",
								},
							},
						},
					},
				})
			}
		}
	}))
	defer srv.Close()

	inR, inW := io.Pipe()
	outR, outW := io.Pipe()

	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()

	policy := ProxyRetryPolicy{
		ReconnectTimeout: 3 * time.Second,
		InitialBackoff:   20 * time.Millisecond,
		MaxBackoff:       100 * time.Millisecond,
	}
	errCh := make(chan error, 1)
	go func() {
		errCh <- RunProxyIO(ctx, inR, outW, ProxyEndpoint{
			BaseURL: srv.URL,
			MCPURL:  srv.URL + "/mcp",
		}, policy)
		_ = outW.Close()
	}()

	reader := bufio.NewReader(outR)
	sendFrame := func(v any) {
		t.Helper()
		b, err := json.Marshal(v)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := inW.Write(append(b, '\n')); err != nil {
			t.Fatal(err)
		}
	}
	readFrame := func() map[string]any {
		t.Helper()
		line, err := reader.ReadString('\n')
		if err != nil {
			t.Fatalf("readFrame: %v", err)
		}
		var m map[string]any
		if err := json.Unmarshal([]byte(line), &m); err != nil {
			t.Fatalf("unmarshal frame %q: %v", line, err)
		}
		return m
	}

	// 1. Initialize
	sendFrame(map[string]any{
		"jsonrpc": "2.0",
		"id":      1,
		"method":  "initialize",
		"params": map[string]any{
			"protocolVersion": DefaultProtocolVersion,
			"capabilities":    map[string]any{},
			"clientInfo":      map[string]any{"name": "claude-code", "version": "1.0"},
		},
	})
	initResp := readFrame()
	if initResp["error"] != nil {
		t.Fatalf("initialize error: %v", initResp["error"])
	}

	sendFrame(map[string]any{
		"jsonrpc": "2.0",
		"method":  "notifications/initialized",
	})

	// 2. Register
	sendFrame(map[string]any{
		"jsonrpc": "2.0",
		"id":      2,
		"method":  "tools/call",
		"params": map[string]any{
			"name": "register",
			"arguments": map[string]any{
				"session_id":      "peer-alpha",
				"vendor":          "claude-code",
				"workspace":       "/tmp/ws",
				"mode":            "listen",
				"conversation_id": "conv-alpha-99",
				"metadata": map[string]any{
					"mux":  "tmux",
					"pane": "%7",
				},
			},
		},
	})
	regResp := readFrame()
	if regResp["error"] != nil {
		t.Fatalf("register error: %v", regResp["error"])
	}

	// 3. Wait -> receives broker_restarting: true -> reconnects silently -> delivers message 42.
	sendFrame(map[string]any{
		"jsonrpc": "2.0",
		"id":      3,
		"method":  "tools/call",
		"params": map[string]any{
			"name": "wait",
			"arguments": map[string]any{
				"session_id":      "peer-alpha",
				"timeout_seconds": -1,
			},
		},
	})
	waitResp := readFrame()
	if waitResp["error"] != nil {
		t.Fatalf("wait error: %v", waitResp["error"])
	}
	resMap := waitResp["result"].(map[string]any)
	sc := resMap["structuredContent"].(map[string]any)
	msgs := sc["messages"].([]any)
	if len(msgs) != 1 || msgs[0].(map[string]any)["body"] != "survived restart" {
		t.Fatalf("unexpected wait result: %#v", sc)
	}

	mu.Lock()
	gotRebind := rebindObserved
	gotHeader := rebindHeaderOK
	gotAttempts := waitAttempts
	gotConvID := rebindConvID
	gotMeta := rebindMetadata
	mu.Unlock()
	if !gotRebind || !gotHeader {
		t.Fatalf("expected X-Agentelegraph-Internal-Rebind register with cached credentials (observed=%v headerOK=%v)", gotRebind, gotHeader)
	}
	if gotConvID != "conv-alpha-99" {
		t.Fatalf("rebind conversation_id = %q, want %q", gotConvID, "conv-alpha-99")
	}
	wantMeta := map[string]any{"mux": "tmux", "pane": "%7"}
	if !reflect.DeepEqual(gotMeta, wantMeta) {
		t.Fatalf("rebind metadata = %#v, want %#v", gotMeta, wantMeta)
	}
	if gotAttempts != 2 {
		t.Fatalf("expected 2 wait attempts, got %d", gotAttempts)
	}

	// Close stdin -> clean shutdown.
	_ = inW.Close()
	if err := <-errCh; err != nil {
		t.Fatalf("RunProxyIO returned error: %v", err)
	}
}

func TestProxyClaudeSSENotificationRelay(t *testing.T) {
	var sseSent atomic.Bool
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method == http.MethodGet && r.URL.Path == "/mcp" {
			w.Header().Set("Content-Type", "text/event-stream")
			flusher, _ := w.(http.Flusher)
			_, _ = fmt.Fprint(w, "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/claude/channel\",\"params\":{\"text\":\"hello-channel\"}}\n\n")
			if flusher != nil {
				flusher.Flush()
			}
			sseSent.Store(true)
			<-r.Context().Done()
			return
		}
		if r.Method == http.MethodDelete && r.URL.Path == "/mcp" {
			w.WriteHeader(http.StatusOK)
			return
		}
		var req map[string]any
		_ = json.NewDecoder(r.Body).Decode(&req)
		method, _ := req["method"].(string)
		switch method {
		case "initialize":
			w.Header().Set("Content-Type", "application/json")
			w.Header().Set(protocol.HeaderMCPSessionID, "sse-sess-1")
			_ = json.NewEncoder(w).Encode(map[string]any{
				"jsonrpc": "2.0",
				"id":      req["id"],
				"result":  map[string]any{"protocolVersion": DefaultProtocolVersion},
			})
		case "notifications/initialized":
			w.WriteHeader(http.StatusAccepted)
		}
	}))
	defer srv.Close()

	inR, inW := io.Pipe()
	outR, outW := io.Pipe()
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()

	errCh := make(chan error, 1)
	go func() {
		errCh <- RunProxyIO(ctx, inR, outW, ProxyEndpoint{
			BaseURL: srv.URL,
			MCPURL:  srv.URL + "/mcp",
		}, ProxyRetryPolicy{
			ReconnectTimeout: 2 * time.Second,
			InitialBackoff:   20 * time.Millisecond,
			MaxBackoff:       100 * time.Millisecond,
		})
		_ = outW.Close()
	}()

	reader := bufio.NewReader(outR)
	writeJSON := func(v any) {
		b, _ := json.Marshal(v)
		_, _ = inW.Write(append(b, '\n'))
	}
	readJSON := func() map[string]any {
		line, err := reader.ReadString('\n')
		if err != nil {
			t.Fatalf("readJSON: %v", err)
		}
		var m map[string]any
		_ = json.Unmarshal([]byte(line), &m)
		return m
	}

	writeJSON(map[string]any{
		"jsonrpc": "2.0",
		"id":      1,
		"method":  "initialize",
		"params": map[string]any{
			"protocolVersion": DefaultProtocolVersion,
			"capabilities": map[string]any{
				"experimental": map[string]any{"claude/channel": map[string]any{}},
			},
			"clientInfo": map[string]any{"name": "claude-code", "version": "1.0"},
		},
	})
	_ = readJSON()

	writeJSON(map[string]any{
		"jsonrpc": "2.0",
		"method":  "notifications/initialized",
	})

	notif := readJSON()
	if notif["method"] != "notifications/claude/channel" {
		t.Fatalf("expected claude/channel notification, got %#v", notif)
	}

	_ = inW.Close()
	if err := <-errCh; err != nil {
		t.Fatalf("RunProxyIO error: %v", err)
	}
}

func TestAntigravityDisplayQueueHandoffAndFallbackEcho(t *testing.T) {
	stateDir := t.TempDir()
	fmtCfg := display.DefaultDisplayFormat()
	fmtCfg.ProgrammaticRender = display.ProgrammaticRenderAuto

	makeSendResult := func() map[string]any {
		envelope := map[string]any{
			"echo_rendered": false,
			"message": map[string]any{
				"id":         7,
				"to_session": "peer-b",
				"state":      "pending",
			},
		}
		b, _ := json.Marshal(envelope)
		return map[string]any{
			"structuredContent": envelope,
			"content": []any{
				map[string]any{"type": "text", "text": string(b)},
			},
		}
	}

	ctx := AntigravityDisplayQueueContext{
		Vendor:    "antigravity",
		SessionID: "agy-peer",
		StateDir:  stateDir,
		EnvConvID: "conv-agy-1",
		Display:   fmtCfg,
		NowMs:     1_700_000_000_000,
	}

	// agy >= 1.5.29 -> enqueues inline card into display queue.
	resModern := makeSendResult()
	action := HandleAntigravityDisplayWithContext("send", resModern, ctx, "1.5.29")
	if action != AntigravityDisplayEnqueuedInlineCard {
		t.Fatalf("agy 1.5.29 action = %v, want EnqueuedInlineCard", action)
	}
	cards, ok := hooks.DrainDisplayCards(stateDir, "conv-agy-1")
	if !ok || !strings.Contains(cards, "peer-b") {
		t.Fatalf("expected drained display card containing peer-b, got ok=%v cards=%q", ok, cards)
	}

	// agy < 1.5.29 -> rewrites echo_rendered -> true with rendered Markdown.
	resLegacy := makeSendResult()
	actionLegacy := HandleAntigravityDisplayWithContext("send", resLegacy, ctx, "1.5.28")
	if actionLegacy != AntigravityDisplayRewroteFallbackEcho {
		t.Fatalf("agy 1.5.28 action = %v, want RewroteFallbackEcho", actionLegacy)
	}
	sc := resLegacy["structuredContent"].(map[string]any)
	if sc["echo_rendered"] != true {
		t.Fatalf("expected echo_rendered=true, got %#v", sc["echo_rendered"])
	}
	if rendered, _ := sc["rendered"].(string); !strings.Contains(rendered, "peer-b") {
		t.Fatalf("expected rendered markdown containing peer-b, got %q", rendered)
	}
	// Ensure no card was enqueued for legacy version.
	if _, queued := hooks.DrainDisplayCards(stateDir, "conv-agy-1"); queued {
		t.Fatalf("legacy agy must not enqueue display cards")
	}
}

func TestSSEReadTimeoutCancellationAndKeepAliveReset(t *testing.T) {
	defaultTransport := NewUpstreamTransport("http://127.0.0.1:1", "http://127.0.0.1:1/mcp", ProxyRetryPolicy{})
	if defaultTransport.SSEReadTimeout() != UpstreamSSEReadTimeout {
		t.Fatalf("default SSEReadTimeout = %v, want %v", defaultTransport.SSEReadTimeout(), UpstreamSSEReadTimeout)
	}

	const idleTimeout = 120 * time.Millisecond

	t.Run("post_sse_idle_timeout", func(t *testing.T) {
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			w.Header().Set("Content-Type", "text/event-stream")
			w.WriteHeader(http.StatusOK)
			_, _ = fmt.Fprint(w, ": initial\n\n")
			if f, ok := w.(http.Flusher); ok {
				f.Flush()
			}
			<-r.Context().Done()
		}))
		defer srv.Close()

		tr := NewUpstreamTransportWithTimeouts(
			srv.URL, srv.URL+"/mcp", ProxyRetryPolicy{},
			UpstreamConnectTimeout, UpstreamTCPKeepAlive, idleTimeout,
		)
		start := time.Now()
		_, fail := tr.PostJSONRPC(context.Background(), "sid-1", map[string]any{
			"jsonrpc": "2.0", "id": 1, "method": "ping",
		})
		elapsed := time.Since(start)
		if fail == nil || fail.Kind != FailureTimeout {
			t.Fatalf("expected FailureTimeout on silent POST-SSE, got %v (elapsed=%v)", fail, elapsed)
		}
		if elapsed > 2*time.Second {
			t.Fatalf("silent POST-SSE took too long to cancel: %v", elapsed)
		}
	})

	t.Run("get_sse_idle_timeout", func(t *testing.T) {
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			w.Header().Set("Content-Type", "text/event-stream")
			w.WriteHeader(http.StatusOK)
			_, _ = fmt.Fprint(w, ": connected\n\n")
			if f, ok := w.(http.Flusher); ok {
				f.Flush()
			}
			<-r.Context().Done()
		}))
		defer srv.Close()

		tr := NewUpstreamTransportWithTimeouts(
			srv.URL, srv.URL+"/mcp", ProxyRetryPolicy{},
			UpstreamConnectTimeout, UpstreamTCPKeepAlive, idleTimeout,
		)
		resp, fail := tr.OpenSSEStream(context.Background(), "sid-1")
		if fail != nil {
			t.Fatalf("OpenSSEStream failed: %v", fail)
		}
		defer func() { _ = resp.Body.Close() }()

		start := time.Now()
		readFail := readSSEEvents(resp.Body, func(sseEvent) bool { return false })
		elapsed := time.Since(start)
		if readFail == nil || readFail.Kind != FailureTimeout {
			t.Fatalf("expected FailureTimeout on silent GET SSE, got %v (elapsed=%v)", readFail, elapsed)
		}
		if elapsed > 2*time.Second {
			t.Fatalf("silent GET SSE took too long to cancel: %v", elapsed)
		}
	})

	t.Run("keepalive_resets_idle_timeout", func(t *testing.T) {
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			w.Header().Set("Content-Type", "text/event-stream")
			w.WriteHeader(http.StatusOK)
			f, _ := w.(http.Flusher)
			// Emit keep-alives every 40ms across 200ms (> 120ms idleTimeout) before replying.
			for range 5 {
				_, _ = fmt.Fprint(w, ": keep-alive\n\n")
				if f != nil {
					f.Flush()
				}
				select {
				case <-r.Context().Done():
					return
				case <-time.After(40 * time.Millisecond):
				}
			}
			_, _ = fmt.Fprint(w, "data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"alive\":true}}\n\n")
			if f != nil {
				f.Flush()
			}
		}))
		defer srv.Close()

		tr := NewUpstreamTransportWithTimeouts(
			srv.URL, srv.URL+"/mcp", ProxyRetryPolicy{},
			UpstreamConnectTimeout, UpstreamTCPKeepAlive, idleTimeout,
		)
		res, fail := tr.PostJSONRPC(context.Background(), "sid-1", map[string]any{
			"jsonrpc": "2.0", "id": 1, "method": "ping",
		})
		if fail != nil {
			t.Fatalf("keep-alive POST-SSE unexpectedly failed: %v", fail)
		}
		if res.Envelope["result"].(map[string]any)["alive"] != true {
			t.Fatalf("unexpected envelope: %#v", res.Envelope)
		}
	})

	t.Run("caller_cancel_classifies_as_midflight_disconnect", func(t *testing.T) {
		headersFlushed := make(chan struct{})
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			w.Header().Set("Content-Type", "text/event-stream")
			w.WriteHeader(http.StatusOK)
			_, _ = fmt.Fprint(w, ": connected\n\n")
			if f, ok := w.(http.Flusher); ok {
				f.Flush()
			}
			close(headersFlushed)
			<-r.Context().Done()
		}))
		defer srv.Close()

		tr := NewUpstreamTransportWithTimeouts(
			srv.URL, srv.URL+"/mcp", ProxyRetryPolicy{},
			UpstreamConnectTimeout, UpstreamTCPKeepAlive, 5*time.Second,
		)
		reqCtx, reqCancel := context.WithCancel(context.Background())
		go func() {
			<-headersFlushed
			reqCancel()
		}()
		_, fail := tr.PostJSONRPC(reqCtx, "sid-1", map[string]any{
			"jsonrpc": "2.0", "id": 1, "method": "ping",
		})
		if fail == nil || fail.Kind != FailureMidFlightDisconnect {
			t.Fatalf("expected FailureMidFlightDisconnect on caller ctx cancel, got %v", fail)
		}
	})

	t.Run("get_sse_header_stall_timeout", func(t *testing.T) {
		srv := httptest.NewServer(http.HandlerFunc(func(_ http.ResponseWriter, r *http.Request) {
			// Hold request without writing HTTP response headers until client cancels.
			<-r.Context().Done()
		}))
		defer srv.Close()

		tr := NewUpstreamTransportWithTimeouts(
			srv.URL, srv.URL+"/mcp", ProxyRetryPolicy{},
			UpstreamConnectTimeout, UpstreamTCPKeepAlive, idleTimeout,
		)
		start := time.Now()
		resp, fail := tr.OpenSSEStream(context.Background(), "sid-1")
		elapsed := time.Since(start)
		if resp != nil {
			_ = resp.Body.Close()
		}
		if fail == nil || fail.Kind != FailureTimeout {
			t.Fatalf("expected FailureTimeout on stalled GET /mcp headers, got %v (elapsed=%v)", fail, elapsed)
		}
		if elapsed > 2*time.Second {
			t.Fatalf("stalled GET /mcp headers took too long to cancel: %v", elapsed)
		}
	})
}

func TestPostSSENotificationForwardingEndToEnd(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method == http.MethodDelete && r.URL.Path == "/mcp" {
			w.WriteHeader(http.StatusOK)
			return
		}
		var req map[string]any
		_ = json.NewDecoder(r.Body).Decode(&req)
		method, _ := req["method"].(string)
		switch method {
		case "initialize":
			w.Header().Set("Content-Type", "application/json")
			w.Header().Set(protocol.HeaderMCPSessionID, "post-sse-sess")
			_ = json.NewEncoder(w).Encode(map[string]any{
				"jsonrpc": "2.0",
				"id":      req["id"],
				"result":  map[string]any{"protocolVersion": DefaultProtocolVersion},
			})
		case "notifications/initialized":
			w.WriteHeader(http.StatusAccepted)
		case "tools/call":
			w.Header().Set("Content-Type", "text/event-stream")
			w.WriteHeader(http.StatusOK)
			f, _ := w.(http.Flusher)
			_, _ = fmt.Fprint(w, ": heartbeat\r\n\r\n")
			_, _ = fmt.Fprint(w, "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{\"progress\":50}}\r\n\r\n")
			if f != nil {
				f.Flush()
			}
			_, _ = fmt.Fprintf(w, "data: {\"jsonrpc\":\"2.0\",\"id\":%v,\"result\":{\"structuredContent\":{\"ok\":true}}}\r\n\r\n", req["id"])
			if f != nil {
				f.Flush()
			}
		}
	}))
	defer srv.Close()

	inR, inW := io.Pipe()
	outR, outW := io.Pipe()
	errCh := make(chan error, 1)
	go func() {
		errCh <- RunProxyIO(context.Background(), inR, outW, ProxyEndpoint{
			BaseURL: srv.URL,
			MCPURL:  srv.URL + "/mcp",
		}, ProxyRetryPolicy{
			ReconnectTimeout: 2 * time.Second,
			InitialBackoff:   20 * time.Millisecond,
			MaxBackoff:       100 * time.Millisecond,
		})
		_ = outW.Close()
	}()

	reader := bufio.NewReader(outR)
	writeJSON := func(v any) {
		b, _ := json.Marshal(v)
		_, _ = inW.Write(append(b, '\n'))
	}
	readJSON := func() map[string]any {
		t.Helper()
		line, err := reader.ReadString('\n')
		if err != nil {
			t.Fatalf("readJSON: %v", err)
		}
		var m map[string]any
		if err := json.Unmarshal([]byte(line), &m); err != nil {
			t.Fatalf("unmarshal %q: %v", line, err)
		}
		return m
	}

	writeJSON(map[string]any{
		"jsonrpc": "2.0", "id": 1, "method": "initialize",
		"params": map[string]any{"protocolVersion": DefaultProtocolVersion},
	})
	_ = readJSON()

	writeJSON(map[string]any{
		"jsonrpc": "2.0", "id": 2, "method": "tools/call",
		"params": map[string]any{"name": "query", "arguments": map[string]any{"view": "summary"}},
	})

	frame1 := readJSON()
	frame2 := readJSON()
	if frame1["method"] != "notifications/progress" {
		t.Fatalf("expected POST-SSE server notification first, got %#v", frame1)
	}
	if frame2["id"] != float64(2) || frame2["result"] == nil {
		t.Fatalf("expected JSON-RPC response for id=2 second, got %#v", frame2)
	}

	_ = inW.Close()
	if err := <-errCh; err != nil {
		t.Fatalf("RunProxyIO error: %v", err)
	}
}

func TestProxySSERelayRestartsAfterRelayExit(t *testing.T) {
	var (
		mu             sync.Mutex
		activeSession  = "sse-sess-1"
		sseAttempt     int
		rejectSecond   = true
		secondRejected = make(chan struct{})
	)

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/healthz" {
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"status":"ok"}`))
			return
		}
		if r.Method == http.MethodDelete && r.URL.Path == "/mcp" {
			w.WriteHeader(http.StatusOK)
			return
		}
		if r.Method == http.MethodGet && r.URL.Path == "/mcp" {
			mu.Lock()
			sseAttempt++
			attempt := sseAttempt
			shouldReject := attempt == 2 && rejectSecond
			mu.Unlock()

			if attempt == 1 {
				// Deliver first push notification, then close stream abruptly to trigger reconnect.
				w.Header().Set("Content-Type", "text/event-stream")
				w.WriteHeader(http.StatusOK)
				_, _ = fmt.Fprint(w, "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/claude/channel\",\"params\":{\"text\":\"push-1\"}}\n\n")
				if f, ok := w.(http.Flusher); ok {
					f.Flush()
				}
				return
			}
			if shouldReject {
				// Permanent 4xx forces runSSERelay to exit completely (testing rt.sseStarted reset).
				w.WriteHeader(http.StatusForbidden)
				_, _ = w.Write([]byte("session revoked"))
				close(secondRejected)
				return
			}
			// Subsequent reconnect after relay exit opens a fresh GET /mcp stream and pushes push-2.
			w.Header().Set("Content-Type", "text/event-stream")
			w.WriteHeader(http.StatusOK)
			_, _ = fmt.Fprint(w, "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/claude/channel\",\"params\":{\"text\":\"push-2\"}}\n\n")
			if f, ok := w.(http.Flusher); ok {
				f.Flush()
			}
			<-r.Context().Done()
			return
		}

		var req map[string]any
		_ = json.NewDecoder(r.Body).Decode(&req)
		method, _ := req["method"].(string)
		switch method {
		case "initialize":
			mu.Lock()
			sid := activeSession
			mu.Unlock()
			w.Header().Set("Content-Type", "application/json")
			w.Header().Set(protocol.HeaderMCPSessionID, sid)
			_ = json.NewEncoder(w).Encode(map[string]any{
				"jsonrpc": "2.0",
				"id":      req["id"],
				"result":  map[string]any{"protocolVersion": DefaultProtocolVersion},
			})
		case "notifications/initialized":
			w.WriteHeader(http.StatusAccepted)
		case "ping":
			mu.Lock()
			cur := activeSession
			mu.Unlock()
			if r.Header.Get(protocol.HeaderMCPSessionID) != cur {
				w.WriteHeader(http.StatusNotFound)
				return
			}
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(map[string]any{
				"jsonrpc": "2.0",
				"id":      req["id"],
				"result":  map[string]any{},
			})
		}
	}))
	defer srv.Close()

	inR, inW := io.Pipe()
	outR, outW := io.Pipe()
	errCh := make(chan error, 1)
	go func() {
		errCh <- RunProxyIO(context.Background(), inR, outW, ProxyEndpoint{
			BaseURL: srv.URL,
			MCPURL:  srv.URL + "/mcp",
		}, ProxyRetryPolicy{
			ReconnectTimeout: 2 * time.Second,
			InitialBackoff:   20 * time.Millisecond,
			MaxBackoff:       100 * time.Millisecond,
		})
		_ = outW.Close()
	}()

	reader := bufio.NewReader(outR)
	writeJSON := func(v any) {
		b, _ := json.Marshal(v)
		_, _ = inW.Write(append(b, '\n'))
	}
	readJSON := func() map[string]any {
		t.Helper()
		line, err := reader.ReadString('\n')
		if err != nil {
			t.Fatalf("readJSON: %v", err)
		}
		var m map[string]any
		if err := json.Unmarshal([]byte(line), &m); err != nil {
			t.Fatalf("unmarshal %q: %v", line, err)
		}
		return m
	}

	writeJSON(map[string]any{
		"jsonrpc": "2.0",
		"id":      1,
		"method":  "initialize",
		"params": map[string]any{
			"protocolVersion": DefaultProtocolVersion,
			"capabilities": map[string]any{
				"experimental": map[string]any{"claude/channel": map[string]any{}},
			},
		},
	})
	_ = readJSON()

	writeJSON(map[string]any{
		"jsonrpc": "2.0",
		"method":  "notifications/initialized",
	})

	// Receive push-1 from initial SSE stream.
	notif1 := readJSON()
	if params, _ := notif1["params"].(map[string]any); params["text"] != "push-1" {
		t.Fatalf("expected push-1, got %#v", notif1)
	}

	// Wait until second SSE open received HTTP 403 and exited runSSERelay.
	select {
	case <-secondRejected:
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for second SSE attempt to hit 403")
	}

	// Rotate broker session so a ping triggers reconnect + SSE relay restart.
	mu.Lock()
	activeSession = "sse-sess-2"
	rejectSecond = false
	mu.Unlock()

	writeJSON(map[string]any{
		"jsonrpc": "2.0",
		"id":      2,
		"method":  "ping",
	})

	// Expect both the ping response (id=2) and push-2 notification from restarted GET /mcp SSE.
	var gotPingResp, gotPush2 bool
	for !gotPingResp || !gotPush2 {
		frame := readJSON()
		if frame["id"] == float64(2) && frame["result"] != nil {
			gotPingResp = true
		}
		if params, _ := frame["params"].(map[string]any); frame["method"] == "notifications/claude/channel" && params["text"] == "push-2" {
			gotPush2 = true
		}
	}

	_ = inW.Close()
	if err := <-errCh; err != nil {
		t.Fatalf("RunProxyIO error: %v", err)
	}
}

func TestWaitForHealthzClampsProbeTimeoutToDeadline(t *testing.T) {
	probeCancelled := make(chan struct{}, 1)
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/healthz" {
			<-r.Context().Done()
			select {
			case probeCancelled <- struct{}{}:
			default:
			}
			return
		}
		http.NotFound(w, r)
	}))
	defer srv.Close()

	tr := NewUpstreamTransport(srv.URL, srv.URL+"/mcp", ProxyRetryPolicy{
		ReconnectTimeout: 1 * time.Second,
		InitialBackoff:   50 * time.Millisecond,
		MaxBackoff:       100 * time.Millisecond,
	})

	// Deadline (90ms) is much shorter than healthzProbeTimeout (500ms).
	start := time.Now()
	fail := tr.WaitForHealthz(context.Background(), start.Add(90*time.Millisecond), 0)
	elapsed := time.Since(start)
	if fail == nil || fail.Kind != FailureTimeout {
		t.Fatalf("WaitForHealthz = %v, want FailureTimeout", fail)
	}
	if elapsed >= healthzProbeTimeout {
		t.Fatalf("WaitForHealthz overshot clamped deadline: elapsed=%v >= healthzProbeTimeout=%v", elapsed, healthzProbeTimeout)
	}
	select {
	case <-probeCancelled:
	case <-time.After(1 * time.Second):
		t.Fatal("expected hung /healthz probe request context to be cancelled at deadline")
	}
}

func TestProxySlowDownstreamNotificationDoesNotBlockStdin(t *testing.T) {
	notifStarted := make(chan struct{})
	releaseNotif := make(chan struct{})
	var notifStartedOnce sync.Once

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method == http.MethodDelete && r.URL.Path == "/mcp" {
			w.WriteHeader(http.StatusOK)
			return
		}
		var req map[string]any
		_ = json.NewDecoder(r.Body).Decode(&req)
		method, _ := req["method"].(string)
		switch method {
		case "initialize":
			w.Header().Set("Content-Type", "application/json")
			w.Header().Set(protocol.HeaderMCPSessionID, "slow-notif-sess")
			_ = json.NewEncoder(w).Encode(map[string]any{
				"jsonrpc": "2.0",
				"id":      req["id"],
				"result":  map[string]any{"protocolVersion": DefaultProtocolVersion},
			})
		case "notifications/slow_custom":
			notifStartedOnce.Do(func() { close(notifStarted) })
			select {
			case <-releaseNotif:
			case <-r.Context().Done():
			}
			w.WriteHeader(http.StatusAccepted)
		case "ping":
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(map[string]any{
				"jsonrpc": "2.0",
				"id":      req["id"],
				"result":  map[string]any{"pong": true},
			})
		}
	}))
	defer srv.Close()

	inR, inW := io.Pipe()
	outR, outW := io.Pipe()
	errCh := make(chan error, 1)
	go func() {
		errCh <- RunProxyIO(context.Background(), inR, outW, ProxyEndpoint{
			BaseURL: srv.URL,
			MCPURL:  srv.URL + "/mcp",
		}, ProxyRetryPolicy{
			ReconnectTimeout: 2 * time.Second,
			InitialBackoff:   20 * time.Millisecond,
			MaxBackoff:       100 * time.Millisecond,
		})
		_ = outW.Close()
	}()

	reader := bufio.NewReader(outR)
	writeJSON := func(v any) {
		b, _ := json.Marshal(v)
		_, _ = inW.Write(append(b, '\n'))
	}
	readJSON := func() map[string]any {
		t.Helper()
		line, err := reader.ReadString('\n')
		if err != nil {
			t.Fatalf("readJSON: %v", err)
		}
		var m map[string]any
		if err := json.Unmarshal([]byte(line), &m); err != nil {
			t.Fatalf("unmarshal %q: %v", line, err)
		}
		return m
	}

	writeJSON(map[string]any{
		"jsonrpc": "2.0", "id": 1, "method": "initialize",
		"params": map[string]any{"protocolVersion": DefaultProtocolVersion},
	})
	_ = readJSON()

	// Send a notification that stalls on the upstream broker.
	writeJSON(map[string]any{
		"jsonrpc": "2.0",
		"method":  "notifications/slow_custom",
		"params":  map[string]any{"k": "v"},
	})
	select {
	case <-notifStarted:
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for slow notification to reach server")
	}

	// While the slow notification is STILL blocked, send a ping on stdin and verify immediate response.
	writeJSON(map[string]any{
		"jsonrpc": "2.0", "id": 2, "method": "ping",
	})
	pingDone := make(chan map[string]any, 1)
	go func() {
		pingDone <- readJSON()
	}()
	select {
	case resp := <-pingDone:
		if resp["id"] != float64(2) {
			t.Fatalf("unexpected ping response: %#v", resp)
		}
	case <-time.After(2 * time.Second):
		close(releaseNotif)
		t.Fatal("stdin readLoop blocked behind slow downstream notification")
	}

	close(releaseNotif)
	_ = inW.Close()
	if err := <-errCh; err != nil {
		t.Fatalf("RunProxyIO error: %v", err)
	}
}

type failingAfterNWriter struct {
	mu        sync.Mutex
	remaining int
	err       error
}

func (w *failingAfterNWriter) Write(p []byte) (int, error) {
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.remaining > 0 {
		w.remaining--
		return len(p), nil
	}
	return 0, w.err
}

func TestProxyBrokenStdoutPipeCancelsWithoutDeadlock(t *testing.T) {
	var deleteCalled atomic.Bool
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method == http.MethodDelete && r.URL.Path == "/mcp" {
			deleteCalled.Store(true)
			w.WriteHeader(http.StatusOK)
			return
		}
		if r.Method == http.MethodGet && r.URL.Path == "/mcp" {
			// Flood more notifications than stdoutChannelCapacity (256) to prove
			// broken stdout cancels ctx instead of deadlocking on stdoutCh.
			w.Header().Set("Content-Type", "text/event-stream")
			w.WriteHeader(http.StatusOK)
			f, _ := w.(http.Flusher)
			for i := range stdoutChannelCapacity + 64 {
				if r.Context().Err() != nil {
					return
				}
				_, _ = fmt.Fprintf(w, "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/claude/channel\",\"params\":{\"seq\":%d}}\n\n", i)
				if f != nil {
					f.Flush()
				}
			}
			<-r.Context().Done()
			return
		}
		var req map[string]any
		_ = json.NewDecoder(r.Body).Decode(&req)
		method, _ := req["method"].(string)
		switch method {
		case "initialize":
			w.Header().Set("Content-Type", "application/json")
			w.Header().Set(protocol.HeaderMCPSessionID, "broken-pipe-sess")
			_ = json.NewEncoder(w).Encode(map[string]any{
				"jsonrpc": "2.0",
				"id":      req["id"],
				"result":  map[string]any{"protocolVersion": DefaultProtocolVersion},
			})
		case "notifications/initialized":
			w.WriteHeader(http.StatusAccepted)
		default:
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(map[string]any{
				"jsonrpc": "2.0",
				"id":      req["id"],
				"result":  map[string]any{},
			})
		}
	}))
	defer srv.Close()

	inR, inW := io.Pipe()
	defer func() { _ = inW.Close() }()

	// Allow the initialize response (write #1), then fail with EPIPE on all subsequent writes.
	writer := &failingAfterNWriter{remaining: 1, err: syscall.EPIPE}
	errCh := make(chan error, 1)
	go func() {
		errCh <- RunProxyIO(
			context.Background(),
			inR,
			writer,
			ProxyEndpoint{BaseURL: srv.URL, MCPURL: srv.URL + "/mcp"},
			ProxyRetryPolicy{
				ReconnectTimeout: 2 * time.Second,
				InitialBackoff:   20 * time.Millisecond,
				MaxBackoff:       100 * time.Millisecond,
			},
		)
	}()

	writeLine := func(v any) {
		b, _ := json.Marshal(v)
		_, _ = inW.Write(append(b, '\n'))
	}
	// Keep stdin OPEN; SSE flood triggers EPIPE on write #2 and must tear down without deadlocking stdoutCh.
	writeLine(map[string]any{
		"jsonrpc": "2.0",
		"id":      1,
		"method":  "initialize",
		"params": map[string]any{
			"protocolVersion": DefaultProtocolVersion,
			"capabilities": map[string]any{
				"experimental": map[string]any{"claude/channel": map[string]any{}},
			},
		},
	})
	writeLine(map[string]any{
		"jsonrpc": "2.0",
		"method":  "notifications/initialized",
	})

	select {
	case err := <-errCh:
		if err != nil {
			t.Fatalf("RunProxyIO returned unexpected error: %v", err)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("RunProxyIO deadlocked after stdout EPIPE while stdin remained open")
	}
	if !deleteCalled.Load() {
		t.Fatal("expected cleanShutdown to send DELETE /mcp after broken stdout pipe")
	}
}

func TestProxySSERelayRecoversFromIdleReadTimeout(t *testing.T) {
	var sseCount atomic.Int32
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/healthz" {
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"status":"ok"}`))
			return
		}
		if r.Method == http.MethodDelete && r.URL.Path == "/mcp" {
			w.WriteHeader(http.StatusOK)
			return
		}
		if r.Method == http.MethodGet && r.URL.Path == "/mcp" {
			n := sseCount.Add(1)
			w.Header().Set("Content-Type", "text/event-stream")
			w.WriteHeader(http.StatusOK)
			f, _ := w.(http.Flusher)
			if n == 1 {
				// First stream goes completely silent (half-open); idle timeout must cancel and reconnect.
				_, _ = fmt.Fprint(w, ": silent-start\n\n")
				if f != nil {
					f.Flush()
				}
				<-r.Context().Done()
				return
			}
			_, _ = fmt.Fprint(w, "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/claude/channel\",\"params\":{\"text\":\"after-idle-timeout\"}}\n\n")
			if f != nil {
				f.Flush()
			}
			<-r.Context().Done()
			return
		}
		var req map[string]any
		_ = json.NewDecoder(r.Body).Decode(&req)
		method, _ := req["method"].(string)
		switch method {
		case "initialize":
			w.Header().Set("Content-Type", "application/json")
			w.Header().Set(protocol.HeaderMCPSessionID, "idle-sse-sess")
			_ = json.NewEncoder(w).Encode(map[string]any{
				"jsonrpc": "2.0",
				"id":      req["id"],
				"result":  map[string]any{"protocolVersion": DefaultProtocolVersion},
			})
		case "notifications/initialized":
			w.WriteHeader(http.StatusAccepted)
		case "ping":
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(map[string]any{
				"jsonrpc": "2.0",
				"id":      req["id"],
				"result":  map[string]any{},
			})
		}
	}))
	defer srv.Close()

	cfg, err := RuntimeConfigFromShippedDefaults()
	if err != nil {
		t.Fatal(err)
	}
	cfg.SSEReadTimeout = 100 * time.Millisecond

	inR, inW := io.Pipe()
	outR, outW := io.Pipe()
	errCh := make(chan error, 1)
	go func() {
		errCh <- RunProxyIOWithConfig(
			context.Background(),
			inR,
			outW,
			ProxyEndpoint{BaseURL: srv.URL, MCPURL: srv.URL + "/mcp"},
			ProxyRetryPolicy{
				ReconnectTimeout: 2 * time.Second,
				InitialBackoff:   20 * time.Millisecond,
				MaxBackoff:       100 * time.Millisecond,
			},
			cfg,
		)
		_ = outW.Close()
	}()

	reader := bufio.NewReader(outR)
	writeJSON := func(v any) {
		b, _ := json.Marshal(v)
		_, _ = inW.Write(append(b, '\n'))
	}
	readJSON := func() map[string]any {
		t.Helper()
		line, err := reader.ReadString('\n')
		if err != nil {
			t.Fatalf("readJSON: %v", err)
		}
		var m map[string]any
		if err := json.Unmarshal([]byte(line), &m); err != nil {
			t.Fatalf("unmarshal %q: %v", line, err)
		}
		return m
	}

	writeJSON(map[string]any{
		"jsonrpc": "2.0",
		"id":      1,
		"method":  "initialize",
		"params": map[string]any{
			"protocolVersion": DefaultProtocolVersion,
			"capabilities": map[string]any{
				"experimental": map[string]any{"claude/channel": map[string]any{}},
			},
		},
	})
	_ = readJSON()

	writeJSON(map[string]any{
		"jsonrpc": "2.0",
		"method":  "notifications/initialized",
	})

	notif := readJSON()
	if params, _ := notif["params"].(map[string]any); params["text"] != "after-idle-timeout" {
		t.Fatalf("expected after-idle-timeout notification after SSE recovery, got %#v", notif)
	}
	if sseCount.Load() < 2 {
		t.Fatalf("expected >= 2 GET /mcp SSE attempts, got %d", sseCount.Load())
	}

	_ = inW.Close()
	if err := <-errCh; err != nil {
		t.Fatalf("RunProxyIOWithConfig error: %v", err)
	}
}

func TestSessionIdentityRebindPreservesConversationIDAndMetadata(t *testing.T) {
	var id SessionIdentity
	id.ObserveRegisterRequest(map[string]any{
		"session_id":      "peer-1",
		"vendor":          "antigravity",
		"workspace":       "/tmp/repo",
		"conversation_id": "conv-req-1",
		"metadata": map[string]any{
			"mux":  "cmux",
			"pane": "surface:1",
		},
	})

	rebind := id.RebindRegisterArguments()
	if rebind["conversation_id"] != "conv-req-1" {
		t.Fatalf("rebind conversation_id = %v, want conv-req-1", rebind["conversation_id"])
	}
	meta, ok := rebind["metadata"].(map[string]string)
	if !ok || meta["mux"] != "cmux" || meta["pane"] != "surface:1" {
		t.Fatalf("rebind metadata = %#v, want mux=cmux pane=surface:1", rebind["metadata"])
	}
	// Mutating returned metadata must not alias internal SessionIdentity state.
	meta["mux"] = "mutated"
	if id.Metadata["mux"] != "cmux" {
		t.Fatalf("RebindRegisterArguments aliased internal metadata map")
	}

	// ObserveQuerySessionResponse backfills conversation_id and metadata when recovered from broker.
	recovered := SessionIdentity{SessionID: "peer-2", SessionSecret: "sec-2"}
	recovered.ObserveQuerySessionResponse(map[string]any{
		"structuredContent": map[string]any{
			"items": []any{
				map[string]any{
					"session_id":      "peer-2",
					"vendor":          "claude-code",
					"workspace":       "/tmp/ws2",
					"mode":            "listen",
					"conversation_id": "conv-query-2",
					"metadata": map[string]any{
						"window": "w2",
					},
				},
			},
		},
	})
	recArgs := recovered.RebindRegisterArguments()
	if recArgs["conversation_id"] != "conv-query-2" {
		t.Fatalf("recovered conversation_id = %v, want conv-query-2", recArgs["conversation_id"])
	}
	recMeta, _ := recArgs["metadata"].(map[string]string)
	if recMeta["window"] != "w2" {
		t.Fatalf("recovered metadata = %#v, want window=w2", recArgs["metadata"])
	}
}

var _ = client.AppStateDir
