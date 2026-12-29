package proxy

import (
	"bufio"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"sync/atomic"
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
	raw := ": keep-alive\r\n\r\n" +
		"event: message\r\nid: 7\r\nretry: 1000\r\n" +
		"data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\r\n\r\n" +
		"data: {\"jsonrpc\":\"2.0\",\r\n" +
		"data: \"id\":1,\"result\":{\"msg\":\"hi 🚀\"}}\r\n\r\n"

	env, fail := readSSEResponse(context.Background(), strings.NewReader(raw))
	if fail != nil {
		t.Fatalf("readSSEResponse failed: %v", fail)
	}
	res, ok := env["result"].(map[string]any)
	if !ok || res["msg"] != "hi 🚀" {
		t.Fatalf("unexpected SSE result: %#v", env)
	}

	// Trailing event without final blank line flushes on EOF.
	eofRaw := "data: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"eof\":true}}"
	env2, fail2 := readSSEResponse(context.Background(), strings.NewReader(eofRaw))
	if fail2 != nil {
		t.Fatalf("EOF flush failed: %v", fail2)
	}
	if env2["result"].(map[string]any)["eof"] != true {
		t.Fatalf("unexpected EOF result: %#v", env2)
	}

	// Malformed SSE line produces protocol failure.
	_, fail3 := readSSEResponse(context.Background(), strings.NewReader("not-valid-sse\n\n"))
	if fail3 == nil || fail3.Kind != FailureProtocol {
		t.Fatalf("expected FailureProtocol for malformed SSE, got %v", fail3)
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
				}
				mu.Unlock()
				payload := map[string]any{
					"session": map[string]any{
						"session_id": "peer-alpha",
						"vendor":     "claude-code",
						"workspace":  "/tmp/ws",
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
				"session_id": "peer-alpha",
				"vendor":     "claude-code",
				"workspace":  "/tmp/ws",
				"mode":       "listen",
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
	mu.Unlock()
	if !gotRebind || !gotHeader {
		t.Fatalf("expected X-Agentelegraph-Internal-Rebind register with cached credentials (observed=%v headerOK=%v)", gotRebind, gotHeader)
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

var _ = client.AppStateDir
