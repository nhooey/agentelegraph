package server_test

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/channels"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/protocol"
	"github.com/nhooey/agentelegraph/internal/server"
	"github.com/nhooey/agentelegraph/internal/storage"
	"github.com/nhooey/agentelegraph/internal/storage/bbolt"
)

func mcpPOST(t *testing.T, baseURL, sessionID string, payload any) (*http.Response, string) {
	t.Helper()
	raw, err := json.Marshal(payload)
	if err != nil {
		t.Fatalf("marshal MCP payload: %v", err)
	}
	req, err := http.NewRequest(http.MethodPost, baseURL+"/mcp", bytes.NewReader(raw))
	if err != nil {
		t.Fatalf("NewRequest: %v", err)
	}
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Accept", "application/json, text/event-stream")
	if sessionID != "" {
		req.Header.Set(protocol.HeaderMCPSessionID, sessionID)
	}
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatalf("POST /mcp: %v", err)
	}
	defer func() { _ = resp.Body.Close() }()
	bodyBytes, err := io.ReadAll(resp.Body)
	if err != nil {
		t.Fatalf("read POST /mcp body: %v", err)
	}
	return resp, string(bodyBytes)
}

func TestMCPSessionRestartRestorationAndDelete(t *testing.T) {
	dir := t.TempDir()
	bboltPath := filepath.Join(dir, "broker.bbolt")

	// Start broker instance #1.
	store1, err := bbolt.Open(bboltPath, nil)
	if err != nil {
		t.Fatalf("bbolt.Open #1: %v", err)
	}
	cfg := testAppConfig(t)
	svc1 := broker.NewBrokerService(store1, broker.DefaultBrokerOptions())
	router1 := server.NewRouter(svc1, cfg, server.RouterOptions{})
	ts1 := httptest.NewServer(router1)

	// 1. Initialize MCP session on instance #1.
	initResp, initBody := mcpPOST(t, ts1.URL, "", map[string]any{
		"jsonrpc": "2.0",
		"id":      1,
		"method":  "initialize",
		"params": map[string]any{
			"protocolVersion": "2025-03-26",
			"capabilities":    map[string]any{},
			"clientInfo": map[string]any{
				"name":    "restart-test-client",
				"version": "1.0.0",
			},
		},
	})
	if initResp.StatusCode != http.StatusOK {
		t.Fatalf("initialize status = %d, body = %s", initResp.StatusCode, initBody)
	}
	mcpSessionID := initResp.Header.Get(protocol.HeaderMCPSessionID)
	if mcpSessionID == "" {
		t.Fatalf("missing Mcp-Session-Id header on initialize")
	}

	// Send notifications/initialized.
	notifResp, notifBody := mcpPOST(t, ts1.URL, mcpSessionID, map[string]any{
		"jsonrpc": "2.0",
		"method":  "notifications/initialized",
		"params":  map[string]any{},
	})
	if notifResp.StatusCode < 200 || notifResp.StatusCode >= 300 {
		t.Fatalf("notifications/initialized = %d: %s", notifResp.StatusCode, notifBody)
	}

	// Call tools/call `register` to bind session "worker-1".
	regResp, regBody := mcpPOST(t, ts1.URL, mcpSessionID, map[string]any{
		"jsonrpc": "2.0",
		"id":      2,
		"method":  "tools/call",
		"params": map[string]any{
			"name": "register",
			"arguments": map[string]any{
				"session_id": "worker-1",
				"vendor":     "codex",
				"workspace":  "/repo",
			},
		},
	})
	if regResp.StatusCode != http.StatusOK || !strings.Contains(regBody, "worker-1") {
		t.Fatalf("register tool = %d: %s", regResp.StatusCode, regBody)
	}

	// Tear down instance #1 completely (simulating broker restart).
	router1.Close()
	ts1.Close()
	_ = svc1.Shutdown(context.Background())
	if err := store1.Close(); err != nil {
		t.Fatalf("store1.Close: %v", err)
	}

	// Start brand-new broker instance #2 on the SAME bbolt file.
	store2, err := bbolt.Open(bboltPath, nil)
	if err != nil {
		t.Fatalf("bbolt.Open #2: %v", err)
	}
	defer func() { _ = store2.Close() }()
	svc2 := broker.NewBrokerService(store2, broker.DefaultBrokerOptions())
	defer func() { _ = svc2.Shutdown(context.Background()) }()
	router2 := server.NewRouter(svc2, cfg, server.RouterOptions{})
	defer router2.Close()
	ts2 := httptest.NewServer(router2)
	defer ts2.Close()

	// 2. Post-restart client calls `query` directly with old Mcp-Session-Id (no re-initialize, no 404!).
	queryResp, queryBody := mcpPOST(t, ts2.URL, mcpSessionID, map[string]any{
		"jsonrpc": "2.0",
		"id":      3,
		"method":  "tools/call",
		"params": map[string]any{
			"name":      "query",
			"arguments": map[string]any{"view": "sessions"},
		},
	})
	if queryResp.StatusCode != http.StatusOK {
		t.Fatalf("post-restart query status = %d (want 200, NOT 404): %s", queryResp.StatusCode, queryBody)
	}
	if !strings.Contains(queryBody, "worker-1") {
		t.Fatalf("post-restart query body missing worker-1: %s", queryBody)
	}

	// 3. DELETE /mcp terminates session and removes persisted row.
	delReq, _ := http.NewRequest(http.MethodDelete, ts2.URL+"/mcp", nil)
	delReq.Header.Set(protocol.HeaderMCPSessionID, mcpSessionID)
	delResp, err := http.DefaultClient.Do(delReq)
	if err != nil {
		t.Fatalf("DELETE /mcp: %v", err)
	}
	_ = delResp.Body.Close()
	if delResp.StatusCode != http.StatusNoContent {
		t.Fatalf("DELETE /mcp status = %d, want 204", delResp.StatusCode)
	}

	// Subsequent POST with deleted Mcp-Session-Id returns 404 Not Found.
	afterDelResp, _ := mcpPOST(t, ts2.URL, mcpSessionID, map[string]any{
		"jsonrpc": "2.0",
		"id":      4,
		"method":  "tools/list",
		"params":  map[string]any{},
	})
	if afterDelResp.StatusCode != http.StatusNotFound {
		t.Fatalf("POST after DELETE status = %d, want 404", afterDelResp.StatusCode)
	}
}

func TestClaudeMcpChannelSSEPushAndDropGraceWindow(t *testing.T) {
	cfg := testAppConfig(t)
	keepAlive := 40 * time.Millisecond
	graceWindow := 80 * time.Millisecond
	router, svc := newTestRouter(t, storage.NewInMemoryStore(), cfg, server.RouterOptions{
		SSEKeepAlive:       &keepAlive,
		SSEDropGraceWindow: &graceWindow,
	})
	ts := httptest.NewServer(router)
	defer ts.Close()

	// 1. Initialize MCP session for Claude peer.
	initResp, _ := mcpPOST(t, ts.URL, "", map[string]any{
		"jsonrpc": "2.0",
		"id":      1,
		"method":  "initialize",
		"params": map[string]any{
			"protocolVersion": "2025-03-26",
			"capabilities":    map[string]any{},
			"clientInfo":      map[string]any{"name": "claude-code", "version": "1.0.0"},
		},
	})
	mcpSessionID := initResp.Header.Get(protocol.HeaderMCPSessionID)
	mcpPOST(t, ts.URL, mcpSessionID, map[string]any{
		"jsonrpc": "2.0",
		"method":  "notifications/initialized",
		"params":  map[string]any{},
	})

	// 2. Register Claude session with supports_claude_channel=true.
	regResp, regBody := mcpPOST(t, ts.URL, mcpSessionID, map[string]any{
		"jsonrpc": "2.0",
		"id":      2,
		"method":  "tools/call",
		"params": map[string]any{
			"name": "register",
			"arguments": map[string]any{
				"session_id":              "claude-peer",
				"vendor":                  "claude-code",
				"workspace":               "/repo",
				"supports_claude_channel": true,
			},
		},
	})
	if regResp.StatusCode != http.StatusOK || !strings.Contains(regBody, "claude-peer") {
		t.Fatalf("register claude-peer = %d: %s", regResp.StatusCode, regBody)
	}

	// 3. Open standalone GET /mcp SSE stream.
	sseCtx, sseCancel := context.WithCancel(context.Background())
	defer sseCancel()
	getReq, _ := http.NewRequestWithContext(sseCtx, http.MethodGet, ts.URL+"/mcp", nil)
	getReq.Header.Set("Accept", "text/event-stream")
	getReq.Header.Set(protocol.HeaderMCPSessionID, mcpSessionID)

	sseResp, err := http.DefaultClient.Do(getReq)
	if err != nil {
		t.Fatalf("GET /mcp: %v", err)
	}
	if sseResp.StatusCode != http.StatusOK {
		t.Fatalf("GET /mcp status = %d, want 200", sseResp.StatusCode)
	}

	linesCh := make(chan string, 64)
	go func() {
		defer close(linesCh)
		scanner := bufio.NewScanner(sseResp.Body)
		for scanner.Scan() {
			linesCh <- scanner.Text()
		}
	}()

	// 4. Register sender and send a message to claude-peer.
	senderID := "sender-1"
	senderReg, err := svc.Register(context.Background(), broker.RegisterParams{
		SessionID: &senderID,
		Vendor:    "codex",
		Workspace: "/repo",
	}, nil, nil)
	if err != nil {
		t.Fatalf("register sender: %v", err)
	}
	claudeTarget := "claude-peer"
	senderSec := senderReg.Data.SessionSecret
	sendRes, err := svc.Send(context.Background(), broker.SendMessageParams{
		FromSession:   &senderID,
		SessionSecret: &senderSec,
		ToSession:     &claudeTarget,
		Body:          "push delivery test",
	}, nil)
	if err != nil {
		t.Fatalf("send to claude-peer: %v", err)
	}
	if sendRes.Data.PushedViaClaudeChannel == nil || !*sendRes.Data.PushedViaClaudeChannel {
		t.Fatalf("expected pushed_via_claude_channel=true, got %+v", sendRes.Data.PushedViaClaudeChannel)
	}

	// 5. Verify both the notifications/claude/channel event and a keep-alive comment arrive on SSE.
	var sawPush, sawKeepAlive bool
	deadline := time.After(2 * time.Second)
	for !sawPush || !sawKeepAlive {
		select {
		case line, ok := <-linesCh:
			if !ok {
				t.Fatalf("SSE stream closed early (sawPush=%v, sawKeepAlive=%v)", sawPush, sawKeepAlive)
			}
			if line == ":" {
				sawKeepAlive = true
			}
			if strings.Contains(line, channels.ClaudeChannelMethod) && strings.Contains(line, "push delivery test") {
				sawPush = true
			}
		case <-deadline:
			t.Fatalf("timed out waiting for SSE push & keepalive (sawPush=%v, sawKeepAlive=%v)", sawPush, sawKeepAlive)
		}
	}

	// 6. Close GET /mcp SSE stream and verify ClaudeMcpChannel is retired after graceWindow.
	sseCancel()
	_ = sseResp.Body.Close()

	claudeSID, _ := core.ParseSessionId("claude-peer")
	retireDeadline := time.Now().Add(1 * time.Second)
	for svc.PushChannels().HasSubscriber(claudeSID) && time.Now().Before(retireDeadline) {
		time.Sleep(15 * time.Millisecond)
	}
	if svc.PushChannels().HasSubscriber(claudeSID) {
		t.Fatalf("expected ClaudeMcpChannel subscriber to be retired after SSE drop grace window")
	}
}

func TestMCPPostWaitFlushesSSEHeadersAndKeepAlives(t *testing.T) {
	cfg := testAppConfig(t)
	keepAlive := 50 * time.Millisecond
	router, svc := newTestRouter(t, storage.NewInMemoryStore(), cfg, server.RouterOptions{
		SSEKeepAlive: &keepAlive,
	})
	ts := httptest.NewServer(router)
	defer ts.Close()

	// 1. Verify initialize returns 200 OK with Mcp-Session-Id.
	initResp, initBody := mcpPOST(t, ts.URL, "", map[string]any{
		"jsonrpc": "2.0",
		"id":      1,
		"method":  "initialize",
		"params": map[string]any{
			"protocolVersion": "2025-03-26",
			"capabilities":    map[string]any{},
			"clientInfo":      map[string]any{"name": "wait-keepalive-test", "version": "1.0.0"},
		},
	})
	if initResp.StatusCode != http.StatusOK {
		t.Fatalf("initialize status = %d, want 200 (body=%s)", initResp.StatusCode, initBody)
	}
	mcpSessionID := initResp.Header.Get(protocol.HeaderMCPSessionID)
	if mcpSessionID == "" {
		t.Fatalf("initialize missing Mcp-Session-Id header")
	}

	// 2. Verify notifications/initialized remains spec-compliant 202 Accepted with empty body.
	notifResp, notifBody := mcpPOST(t, ts.URL, mcpSessionID, map[string]any{
		"jsonrpc": "2.0",
		"method":  "notifications/initialized",
		"params":  map[string]any{},
	})
	if notifResp.StatusCode != http.StatusAccepted {
		t.Fatalf("notifications/initialized status = %d, want 202 (body=%s)", notifResp.StatusCode, notifBody)
	}
	if strings.TrimSpace(notifBody) != "" {
		t.Fatalf("notifications/initialized body = %q, want empty", notifBody)
	}

	// 3. Verify error responses remain spec-compliant (malformed JSON -> 400, unknown session -> 404).
	badReq, err := http.NewRequest(http.MethodPost, ts.URL+"/mcp", strings.NewReader("{not-json"))
	if err != nil {
		t.Fatalf("NewRequest malformed: %v", err)
	}
	badReq.Header.Set("Content-Type", "application/json")
	badReq.Header.Set("Accept", "application/json, text/event-stream")
	badReq.Header.Set(protocol.HeaderMCPSessionID, mcpSessionID)
	badResp, err := http.DefaultClient.Do(badReq)
	if err != nil {
		t.Fatalf("POST malformed: %v", err)
	}
	_ = badResp.Body.Close()
	if badResp.StatusCode != http.StatusBadRequest {
		t.Fatalf("malformed POST status = %d, want 400", badResp.StatusCode)
	}

	unknownResp, _ := mcpPOST(t, ts.URL, "nonexistent-mcp-session", map[string]any{
		"jsonrpc": "2.0",
		"id":      99,
		"method":  "tools/list",
		"params":  map[string]any{},
	})
	if unknownResp.StatusCode != http.StatusNotFound {
		t.Fatalf("unknown session POST status = %d, want 404", unknownResp.StatusCode)
	}

	// 4. Register waiter session over MCP.
	regResp, regBody := mcpPOST(t, ts.URL, mcpSessionID, map[string]any{
		"jsonrpc": "2.0",
		"id":      2,
		"method":  "tools/call",
		"params": map[string]any{
			"name": "register",
			"arguments": map[string]any{
				"session_id": "waiter-1",
				"vendor":     "codex",
				"workspace":  "/repo",
			},
		},
	})
	if regResp.StatusCode != http.StatusOK || !strings.Contains(regBody, "waiter-1") {
		t.Fatalf("register waiter-1 = %d: %s", regResp.StatusCode, regBody)
	}

	// 5. Invoke POST /mcp tools/call wait(timeout_seconds: -1) and verify headers arrive
	// promptly while wait is still blocked.
	waitPayload, err := json.Marshal(map[string]any{
		"jsonrpc": "2.0",
		"id":      3,
		"method":  "tools/call",
		"params": map[string]any{
			"name": "wait",
			"arguments": map[string]any{
				"timeout_seconds": -1,
			},
		},
	})
	if err != nil {
		t.Fatalf("marshal wait payload: %v", err)
	}

	waitCtx, waitCancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer waitCancel()
	waitReq, err := http.NewRequestWithContext(waitCtx, http.MethodPost, ts.URL+"/mcp", bytes.NewReader(waitPayload))
	if err != nil {
		t.Fatalf("NewRequest wait: %v", err)
	}
	waitReq.Header.Set("Content-Type", "application/json")
	waitReq.Header.Set("Accept", "application/json, text/event-stream")
	waitReq.Header.Set(protocol.HeaderMCPSessionID, mcpSessionID)

	type doResult struct {
		resp *http.Response
		err  error
	}
	headerCh := make(chan doResult, 1)
	go func() {
		resp, err := http.DefaultClient.Do(waitReq)
		headerCh <- doResult{resp: resp, err: err}
	}()

	var waitResp *http.Response
	select {
	case res := <-headerCh:
		if res.err != nil {
			t.Fatalf("POST /mcp wait failed: %v", res.err)
		}
		waitResp = res.resp
	case <-time.After(1 * time.Second):
		t.Fatalf("timed out waiting for POST /mcp wait HTTP 200 SSE headers while wait is blocked")
	}
	defer func() { _ = waitResp.Body.Close() }()

	if waitResp.StatusCode != http.StatusOK {
		t.Fatalf("POST /mcp wait status = %d, want 200", waitResp.StatusCode)
	}
	if ct := waitResp.Header.Get("Content-Type"); !strings.HasPrefix(strings.ToLower(ct), "text/event-stream") {
		t.Fatalf("POST /mcp wait Content-Type = %q, want text/event-stream", ct)
	}

	// 6. Read SSE lines while wait is still blocked and assert at least one `:\n\n` keep-alive arrives.
	linesCh := make(chan string, 64)
	readErrCh := make(chan error, 1)
	go func() {
		defer close(linesCh)
		reader := bufio.NewReader(waitResp.Body)
		for {
			line, err := reader.ReadString('\n')
			if len(line) > 0 {
				linesCh <- line
			}
			if err != nil {
				if err != io.EOF {
					readErrCh <- err
				}
				return
			}
		}
	}()

	var sawColon, sawKeepAliveFrame bool
	kaDeadline := time.After(2 * time.Second)
	for !sawKeepAliveFrame {
		select {
		case line, ok := <-linesCh:
			if !ok {
				t.Fatalf("POST /mcp wait SSE stream closed before keep-alive arrived")
			}
			if line == ":\n" {
				sawColon = true
			} else if sawColon && line == "\n" {
				sawKeepAliveFrame = true
			} else {
				sawColon = false
			}
		case err := <-readErrCh:
			t.Fatalf("error reading POST /mcp wait SSE stream: %v", err)
		case <-kaDeadline:
			t.Fatalf("timed out waiting for `:\\n\\n` SSE keep-alive frame while wait is blocked")
		}
	}

	// 7. Send a message to waiter-1 and verify the JSON-RPC wait result arrives cleanly
	// without corrupting the SSE stream.
	senderID := "sender-1"
	senderReg, err := svc.Register(context.Background(), broker.RegisterParams{
		SessionID: &senderID,
		Vendor:    "codex",
		Workspace: "/repo",
	}, nil, nil)
	if err != nil {
		t.Fatalf("register sender: %v", err)
	}
	targetID := "waiter-1"
	senderSec := senderReg.Data.SessionSecret
	if _, err := svc.Send(context.Background(), broker.SendMessageParams{
		FromSession:   &senderID,
		SessionSecret: &senderSec,
		ToSession:     &targetID,
		Body:          "hello after keepalive",
	}, nil); err != nil {
		t.Fatalf("send to waiter-1: %v", err)
	}

	var dataPayload string
	resultDeadline := time.After(2 * time.Second)
	for {
		select {
		case line, ok := <-linesCh:
			if !ok {
				goto doneReading
			}
			if strings.HasPrefix(line, "data: ") {
				dataPayload = strings.TrimSpace(strings.TrimPrefix(line, "data: "))
			}
		case err := <-readErrCh:
			t.Fatalf("error reading POST /mcp wait result: %v", err)
		case <-resultDeadline:
			t.Fatalf("timed out waiting for JSON-RPC wait result on POST /mcp SSE stream")
		}
	}

doneReading:
	if dataPayload == "" {
		t.Fatalf("missing SSE data line with JSON-RPC wait result")
	}
	var rpcResp struct {
		JSONRPC string         `json:"jsonrpc"`
		ID      int            `json:"id"`
		Result  map[string]any `json:"result"`
		Error   any            `json:"error"`
	}
	if err := json.Unmarshal([]byte(dataPayload), &rpcResp); err != nil {
		t.Fatalf("JSON-RPC wait result corrupted on SSE stream: %v (raw=%q)", err, dataPayload)
	}
	if rpcResp.JSONRPC != "2.0" || rpcResp.ID != 3 || rpcResp.Error != nil || rpcResp.Result == nil {
		t.Fatalf("unexpected JSON-RPC wait response: %+v", rpcResp)
	}
	if !strings.Contains(dataPayload, "hello after keepalive") {
		t.Fatalf("JSON-RPC wait result missing delivered message body: %s", dataPayload)
	}
}

func TestMCPSessionManagerEvictsIdleDisconnectedSessionsOnly(t *testing.T) {
	store := storage.NewInMemoryStore()
	svc := broker.NewBrokerService(store, broker.DefaultBrokerOptions())
	t.Cleanup(func() { _ = svc.Shutdown(context.Background()) })

	mgr := server.NewMcpSessionManager(svc, server.McpSessionManagerOptions{
		SSEKeepAlive:   25 * time.Millisecond,
		SessionIdleTTL: 80 * time.Millisecond,
		EvictInterval:  15 * time.Millisecond,
	})
	t.Cleanup(mgr.CloseAll)

	ts := httptest.NewServer(mgr)
	defer ts.Close()

	initAndRegister := func(name, vendor string, claudeChannel bool) string {
		t.Helper()
		initResp, initBody := mcpPOST(t, ts.URL, "", map[string]any{
			"jsonrpc": "2.0",
			"id":      1,
			"method":  "initialize",
			"params": map[string]any{
				"protocolVersion": "2025-03-26",
				"capabilities":    map[string]any{},
				"clientInfo":      map[string]any{"name": name, "version": "1.0.0"},
			},
		})
		if initResp.StatusCode != http.StatusOK {
			t.Fatalf("initialize %s = %d: %s", name, initResp.StatusCode, initBody)
		}
		mcpID := initResp.Header.Get(protocol.HeaderMCPSessionID)
		mcpPOST(t, ts.URL, mcpID, map[string]any{
			"jsonrpc": "2.0",
			"method":  "notifications/initialized",
			"params":  map[string]any{},
		})
		args := map[string]any{
			"session_id": name,
			"vendor":     vendor,
			"workspace":  "/repo",
		}
		if claudeChannel {
			args["supports_claude_channel"] = true
		}
		regResp, regBody := mcpPOST(t, ts.URL, mcpID, map[string]any{
			"jsonrpc": "2.0",
			"id":      2,
			"method":  "tools/call",
			"params": map[string]any{
				"name":      "register",
				"arguments": args,
			},
		})
		if regResp.StatusCode != http.StatusOK || !strings.Contains(regBody, name) {
			t.Fatalf("register %s = %d: %s", name, regResp.StatusCode, regBody)
		}
		return mcpID
	}

	idleMcpID := initAndRegister("idle-peer", "codex", false)
	waiterMcpID := initAndRegister("active-waiter-peer", "codex", false)
	sseMcpID := initAndRegister("active-sse-peer", "claude-code", true)

	// Open a standalone GET /mcp SSE stream on active-sse-peer so it stays active.
	sseCtx, sseCancel := context.WithCancel(context.Background())
	defer sseCancel()
	getReq, _ := http.NewRequestWithContext(sseCtx, http.MethodGet, ts.URL+"/mcp", nil)
	getReq.Header.Set("Accept", "text/event-stream")
	getReq.Header.Set(protocol.HeaderMCPSessionID, sseMcpID)
	sseResp, err := http.DefaultClient.Do(getReq)
	if err != nil {
		t.Fatalf("GET /mcp for active-sse-peer: %v", err)
	}
	if sseResp.StatusCode != http.StatusOK {
		_ = sseResp.Body.Close()
		t.Fatalf("GET /mcp for active-sse-peer status = %d, want 200", sseResp.StatusCode)
	}
	sseLinesCh := make(chan string, 64)
	go func() {
		defer close(sseLinesCh)
		defer func() { _ = sseResp.Body.Close() }()
		scanner := bufio.NewScanner(sseResp.Body)
		for scanner.Scan() {
			sseLinesCh <- scanner.Text()
		}
	}()

	// Park a long-lived POST /mcp wait on active-waiter-peer.
	waitPayload, _ := json.Marshal(map[string]any{
		"jsonrpc": "2.0",
		"id":      3,
		"method":  "tools/call",
		"params": map[string]any{
			"name":      "wait",
			"arguments": map[string]any{"timeout_seconds": -1},
		},
	})
	waitCtx, waitCancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer waitCancel()
	waitReq, _ := http.NewRequestWithContext(waitCtx, http.MethodPost, ts.URL+"/mcp", bytes.NewReader(waitPayload))
	waitReq.Header.Set("Content-Type", "application/json")
	waitReq.Header.Set("Accept", "application/json, text/event-stream")
	waitReq.Header.Set(protocol.HeaderMCPSessionID, waiterMcpID)

	waitDoneCh := make(chan string, 1)
	waitErrCh := make(chan error, 1)
	go func() {
		resp, err := http.DefaultClient.Do(waitReq)
		if err != nil {
			waitErrCh <- err
			return
		}
		defer func() { _ = resp.Body.Close() }()
		raw, err := io.ReadAll(resp.Body)
		if err != nil {
			waitErrCh <- err
			return
		}
		waitDoneCh <- string(raw)
	}()

	// Wait until idle-peer is evicted while active-waiter-peer and active-sse-peer remain retained.
	deadline := time.Now().Add(3 * time.Second)
	for mgr.ActiveSessionCount() != 2 && time.Now().Before(deadline) {
		time.Sleep(15 * time.Millisecond)
	}
	if got := mgr.ActiveSessionCount(); got != 2 {
		t.Fatalf("ActiveSessionCount() after idle TTL = %d, want 2 (idle evicted, parked waiter + GET SSE kept)", got)
	}

	// Verify parked waiter and active GET SSE session are both still live after eviction.
	senderID := "evict-sender"
	senderReg, err := svc.Register(context.Background(), broker.RegisterParams{
		SessionID: &senderID,
		Vendor:    "codex",
		Workspace: "/repo",
	}, nil, nil)
	if err != nil {
		t.Fatalf("register sender: %v", err)
	}
	senderSec := senderReg.Data.SessionSecret

	sseTarget := "active-sse-peer"
	sseSendRes, err := svc.Send(context.Background(), broker.SendMessageParams{
		FromSession:   &senderID,
		SessionSecret: &senderSec,
		ToSession:     &sseTarget,
		Body:          "sse push after idle eviction",
	}, nil)
	if err != nil {
		t.Fatalf("send to active-sse-peer: %v", err)
	}
	if sseSendRes.Data.PushedViaClaudeChannel == nil || !*sseSendRes.Data.PushedViaClaudeChannel {
		t.Fatalf("expected active-sse-peer Claude push channel to stay live after idle eviction")
	}
	sawSSEPush := false
	ssePushDeadline := time.After(2 * time.Second)
	for !sawSSEPush {
		select {
		case line, ok := <-sseLinesCh:
			if !ok {
				t.Fatalf("active-sse-peer GET /mcp stream closed unexpectedly during idle eviction")
			}
			if strings.Contains(line, "sse push after idle eviction") {
				sawSSEPush = true
			}
		case <-ssePushDeadline:
			t.Fatalf("timed out waiting for SSE push on retained active-sse-peer")
		}
	}
	sseCancel()

	target := "active-waiter-peer"
	if _, err := svc.Send(context.Background(), broker.SendMessageParams{
		FromSession:   &senderID,
		SessionSecret: &senderSec,
		ToSession:     &target,
		Body:          "still parked after idle eviction",
	}, nil); err != nil {
		t.Fatalf("send to active-waiter-peer: %v", err)
	}

	select {
	case err := <-waitErrCh:
		t.Fatalf("parked wait failed: %v", err)
	case body := <-waitDoneCh:
		if !strings.Contains(body, "still parked after idle eviction") {
			t.Fatalf("parked wait missing message body: %s", body)
		}
	case <-time.After(3 * time.Second):
		t.Fatalf("timed out waiting for parked wait response")
	}

	// Verify idle-peer transparently re-hydrates from BrokerStore if the client later returns.
	qResp, qBody := mcpPOST(t, ts.URL, idleMcpID, map[string]any{
		"jsonrpc": "2.0",
		"id":      4,
		"method":  "tools/call",
		"params": map[string]any{
			"name":      "query",
			"arguments": map[string]any{"view": "sessions"},
		},
	})
	if qResp.StatusCode != http.StatusOK || !strings.Contains(qBody, "idle-peer") {
		t.Fatalf("re-hydrated idle session query = %d: %s", qResp.StatusCode, qBody)
	}
}

func TestMCPSessionManagerConcurrentEvictVsRehydrate(t *testing.T) {
	store := storage.NewInMemoryStore()
	svc := broker.NewBrokerService(store, broker.DefaultBrokerOptions())
	t.Cleanup(func() { _ = svc.Shutdown(context.Background()) })

	mgr := server.NewMcpSessionManager(svc, server.McpSessionManagerOptions{
		SSEKeepAlive:       25 * time.Millisecond,
		SSEDropGraceWindow: 50 * time.Millisecond,
		SessionIdleTTL:     time.Millisecond,
		EvictInterval:      5 * time.Millisecond,
	})
	t.Cleanup(mgr.CloseAll)

	ts := httptest.NewServer(mgr)
	defer ts.Close()

	for iter := range 20 {
		sessName := fmt.Sprintf("rehydrate-claude-%d", iter)
		initResp, initBody := mcpPOST(t, ts.URL, "", map[string]any{
			"jsonrpc": "2.0",
			"id":      1,
			"method":  "initialize",
			"params": map[string]any{
				"protocolVersion": "2025-03-26",
				"capabilities":    map[string]any{},
				"clientInfo":      map[string]any{"name": sessName, "version": "1.0.0"},
			},
		})
		if initResp.StatusCode != http.StatusOK {
			t.Fatalf("iter %d initialize = %d: %s", iter, initResp.StatusCode, initBody)
		}
		mcpID := initResp.Header.Get(protocol.HeaderMCPSessionID)
		mcpPOST(t, ts.URL, mcpID, map[string]any{
			"jsonrpc": "2.0",
			"method":  "notifications/initialized",
			"params":  map[string]any{},
		})
		regResp, regBody := mcpPOST(t, ts.URL, mcpID, map[string]any{
			"jsonrpc": "2.0",
			"id":      2,
			"method":  "tools/call",
			"params": map[string]any{
				"name": "register",
				"arguments": map[string]any{
					"session_id":              sessName,
					"vendor":                  "claude-code",
					"workspace":               "/repo",
					"supports_claude_channel": true,
				},
			},
		})
		if regResp.StatusCode != http.StatusOK || !strings.Contains(regBody, sessName) {
			t.Fatalf("iter %d register = %d: %s", iter, regResp.StatusCode, regBody)
		}

		// Wait past SessionIdleTTL so explicit eviction and returning client traffic race directly.
		time.Sleep(3 * time.Millisecond)

		startCh := make(chan struct{})
		var wg sync.WaitGroup

		wg.Add(1)
		go func() {
			defer wg.Done()
			<-startCh
			mgr.EvictIdleSessions()
		}()

		wg.Add(1)
		go func() {
			defer wg.Done()
			<-startCh
			resp, body := mcpPOST(t, ts.URL, mcpID, map[string]any{
				"jsonrpc": "2.0",
				"id":      3,
				"method":  "tools/call",
				"params": map[string]any{
					"name":      "query",
					"arguments": map[string]any{"view": "sessions"},
				},
			})
			if resp.StatusCode != http.StatusOK || !strings.Contains(body, sessName) {
				t.Errorf("iter %d concurrent re-hydrate POST = %d: %s", iter, resp.StatusCode, body)
			}
		}()

		wg.Add(1)
		go func() {
			defer wg.Done()
			<-startCh
			sseCtx, sseCancel := context.WithCancel(context.Background())
			defer sseCancel()
			req, _ := http.NewRequestWithContext(sseCtx, http.MethodGet, ts.URL+"/mcp", nil)
			req.Header.Set("Accept", "text/event-stream")
			req.Header.Set(protocol.HeaderMCPSessionID, mcpID)
			resp, err := http.DefaultClient.Do(req)
			if err != nil {
				t.Errorf("iter %d concurrent GET /mcp: %v", iter, err)
				return
			}
			if resp.StatusCode != http.StatusOK {
				_ = resp.Body.Close()
				t.Errorf("iter %d concurrent GET /mcp status = %d, want 200", iter, resp.StatusCode)
				return
			}
			// Keep GET open briefly while concurrent evictIdle runs; eviction must never
			// strip the Claude push channel of the live re-hydrated session.
			time.Sleep(5 * time.Millisecond)
			sid, _ := core.ParseSessionId(sessName)
			if !svc.PushChannels().HasSubscriberForMCPSession(sid, mcpID) {
				t.Errorf("iter %d Claude push channel missing while GET /mcp is active after concurrent eviction", iter)
			}
			sseCancel()
			_, _ = io.Copy(io.Discard, resp.Body)
			_ = resp.Body.Close()
		}()

		close(startCh)
		wg.Wait()
	}
}

func TestMCPSessionConcurrentDeleteVsRestoreNoResurrection(t *testing.T) {
	store := storage.NewInMemoryStore()
	svc := broker.NewBrokerService(store, broker.DefaultBrokerOptions())
	t.Cleanup(func() { _ = svc.Shutdown(context.Background()) })

	mgr := server.NewMcpSessionManager(svc, server.McpSessionManagerOptions{
		SessionIdleTTL: -1,
	})
	t.Cleanup(mgr.CloseAll)

	ts := httptest.NewServer(mgr)
	defer ts.Close()

	initParams := `{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"race-client","version":"1.0.0"}}`

	for iter := range 20 {
		mcpID := fmt.Sprintf("persisted-race-session-%d", iter)
		sessName := fmt.Sprintf("race-peer-%d", iter)
		reg, err := svc.Register(context.Background(), broker.RegisterParams{
			SessionID: &sessName,
			Vendor:    "codex",
			Workspace: "/repo",
		}, nil, nil)
		if err != nil {
			t.Fatalf("iter %d register: %v", iter, err)
		}
		now, err := svc.Clock().NowMs()
		if err != nil {
			t.Fatalf("Clock.NowMs: %v", err)
		}
		boundID := reg.Data.Session.SessionID
		if err := svc.SaveMCPSession(storage.StoredMcpSession{
			McpSessionID:         mcpID,
			InitializeParamsJSON: initParams,
			BoundSessionID:       &boundID,
			SessionEpoch:         reg.Data.Session.SessionEpoch,
			UpdatedAtMs:          now,
		}); err != nil {
			t.Fatalf("iter %d SaveMCPSession: %v", iter, err)
		}

		// On odd iterations, pre-warm into memory so we exercise BOTH in-memory DELETE
		// racing restore AND persisted-only DELETE racing restore.
		if iter%2 == 1 {
			warmResp, warmBody := mcpPOST(t, ts.URL, mcpID, map[string]any{
				"jsonrpc": "2.0",
				"id":      1,
				"method":  "tools/list",
				"params":  map[string]any{},
			})
			if warmResp.StatusCode != http.StatusOK {
				t.Fatalf("iter %d warm POST = %d: %s", iter, warmResp.StatusCode, warmBody)
			}
		}

		startCh := make(chan struct{})
		var wg sync.WaitGroup
		var deleteStatus atomic.Int32

		// Concurrent DELETE /mcp.
		wg.Add(1)
		go func() {
			defer wg.Done()
			<-startCh
			req, _ := http.NewRequest(http.MethodDelete, ts.URL+"/mcp", nil)
			req.Header.Set(protocol.HeaderMCPSessionID, mcpID)
			resp, reqErr := http.DefaultClient.Do(req)
			if reqErr != nil {
				t.Errorf("iter %d DELETE /mcp: %v", iter, reqErr)
				return
			}
			_ = resp.Body.Close()
			deleteStatus.Store(int32(resp.StatusCode))
		}()

		// Concurrent POST /mcp callers attempting to restore or use the same session.
		for worker := range 3 {
			wg.Add(1)
			go func(w int) {
				defer wg.Done()
				<-startCh
				resp, _ := mcpPOST(t, ts.URL, mcpID, map[string]any{
					"jsonrpc": "2.0",
					"id":      w + 10,
					"method":  "tools/list",
					"params":  map[string]any{},
				})
				if resp.StatusCode != http.StatusOK && resp.StatusCode != http.StatusNotFound {
					t.Errorf("iter %d concurrent POST status = %d, want 200 or 404", iter, resp.StatusCode)
				}
			}(worker)
		}

		close(startCh)
		wg.Wait()

		if got := deleteStatus.Load(); got != http.StatusNoContent {
			t.Fatalf("iter %d DELETE /mcp status = %d, want 204", iter, got)
		}

		// After DELETE completes, the session must never be resurrected in memory or storage.
		stored, err := svc.LoadMCPSession(mcpID)
		if err != nil {
			t.Fatalf("iter %d LoadMCPSession: %v", iter, err)
		}
		if stored != nil {
			t.Fatalf("iter %d persisted MCP session still present after DELETE", iter)
		}
		if got := mgr.ActiveSessionCount(); got != 0 {
			t.Fatalf("iter %d ActiveSessionCount() = %d after DELETE, want 0 (session resurrected)", iter, got)
		}
		afterResp, afterBody := mcpPOST(t, ts.URL, mcpID, map[string]any{
			"jsonrpc": "2.0",
			"id":      99,
			"method":  "tools/list",
			"params":  map[string]any{},
		})
		if afterResp.StatusCode != http.StatusNotFound {
			t.Fatalf("iter %d POST after DELETE status = %d (want 404, body=%s)", iter, afterResp.StatusCode, afterBody)
		}
	}
}

func TestMCPPostCloseAllGetAndPostTimerHygiene(t *testing.T) {
	store := storage.NewInMemoryStore()
	svc := broker.NewBrokerService(store, broker.DefaultBrokerOptions())
	t.Cleanup(func() { _ = svc.Shutdown(context.Background()) })

	// Use a long grace window so any leaked timer armed on or after CloseAll remains observable.
	mgr := server.NewMcpSessionManager(svc, server.McpSessionManagerOptions{
		SSEKeepAlive:       25 * time.Millisecond,
		SSEDropGraceWindow: 5 * time.Second,
		SessionIdleTTL:     -1,
	})

	ts := httptest.NewServer(mgr)
	defer ts.Close()

	initResp, initBody := mcpPOST(t, ts.URL, "", map[string]any{
		"jsonrpc": "2.0",
		"id":      1,
		"method":  "initialize",
		"params": map[string]any{
			"protocolVersion": "2025-03-26",
			"capabilities":    map[string]any{},
			"clientInfo":      map[string]any{"name": "claude-hygiene", "version": "1.0.0"},
		},
	})
	if initResp.StatusCode != http.StatusOK {
		t.Fatalf("initialize status = %d: %s", initResp.StatusCode, initBody)
	}
	mcpSessionID := initResp.Header.Get(protocol.HeaderMCPSessionID)
	mcpPOST(t, ts.URL, mcpSessionID, map[string]any{
		"jsonrpc": "2.0",
		"method":  "notifications/initialized",
		"params":  map[string]any{},
	})
	mcpPOST(t, ts.URL, mcpSessionID, map[string]any{
		"jsonrpc": "2.0",
		"id":      2,
		"method":  "tools/call",
		"params": map[string]any{
			"name": "register",
			"arguments": map[string]any{
				"session_id":              "claude-closeall",
				"vendor":                  "claude-code",
				"workspace":               "/repo",
				"supports_claude_channel": true,
			},
		},
	})

	// Open an active GET /mcp SSE stream before calling CloseAll.
	getReq, _ := http.NewRequest(http.MethodGet, ts.URL+"/mcp", nil)
	getReq.Header.Set("Accept", "text/event-stream")
	getReq.Header.Set(protocol.HeaderMCPSessionID, mcpSessionID)
	sseResp, err := http.DefaultClient.Do(getReq)
	if err != nil {
		t.Fatalf("GET /mcp: %v", err)
	}
	if sseResp.StatusCode != http.StatusOK {
		_ = sseResp.Body.Close()
		t.Fatalf("GET /mcp status = %d, want 200", sseResp.StatusCode)
	}
	sseDoneCh := make(chan struct{})
	go func() {
		defer close(sseDoneCh)
		defer func() { _ = sseResp.Body.Close() }()
		_, _ = io.Copy(io.Discard, sseResp.Body)
	}()

	// CloseAll must terminate active GET /mcp streams without arming grace cleanup timers.
	mgr.CloseAll()

	select {
	case <-sseDoneCh:
	case <-time.After(3 * time.Second):
		t.Fatalf("timed out waiting for GET /mcp to exit after CloseAll")
	}

	// Post-CloseAll GET, POST (existing & new), and DELETE requests must fail with 503 and arm zero timers.
	postCloseGetReq, _ := http.NewRequest(http.MethodGet, ts.URL+"/mcp", nil)
	postCloseGetReq.Header.Set("Accept", "text/event-stream")
	postCloseGetReq.Header.Set(protocol.HeaderMCPSessionID, mcpSessionID)
	postCloseGetResp, err := http.DefaultClient.Do(postCloseGetReq)
	if err != nil {
		t.Fatalf("post-CloseAll GET /mcp: %v", err)
	}
	_ = postCloseGetResp.Body.Close()
	if postCloseGetResp.StatusCode != http.StatusServiceUnavailable {
		t.Fatalf("post-CloseAll GET /mcp status = %d, want 503", postCloseGetResp.StatusCode)
	}

	postExistingResp, _ := mcpPOST(t, ts.URL, mcpSessionID, map[string]any{
		"jsonrpc": "2.0",
		"id":      3,
		"method":  "tools/list",
		"params":  map[string]any{},
	})
	if postExistingResp.StatusCode != http.StatusServiceUnavailable {
		t.Fatalf("post-CloseAll POST (existing session) status = %d, want 503", postExistingResp.StatusCode)
	}

	postNewResp, _ := mcpPOST(t, ts.URL, "", map[string]any{
		"jsonrpc": "2.0",
		"id":      4,
		"method":  "initialize",
		"params": map[string]any{
			"protocolVersion": "2025-03-26",
			"capabilities":    map[string]any{},
			"clientInfo":      map[string]any{"name": "post-close", "version": "1.0.0"},
		},
	})
	if postNewResp.StatusCode != http.StatusServiceUnavailable {
		t.Fatalf("post-CloseAll POST (new session) status = %d, want 503", postNewResp.StatusCode)
	}

	delReq, _ := http.NewRequest(http.MethodDelete, ts.URL+"/mcp", nil)
	delReq.Header.Set(protocol.HeaderMCPSessionID, mcpSessionID)
	delResp, err := http.DefaultClient.Do(delReq)
	if err != nil {
		t.Fatalf("post-CloseAll DELETE /mcp: %v", err)
	}
	_ = delResp.Body.Close()
	if delResp.StatusCode != http.StatusServiceUnavailable {
		t.Fatalf("post-CloseAll DELETE /mcp status = %d, want 503", delResp.StatusCode)
	}

	if got := mgr.PendingStreamCleanupCount(); got != 0 {
		t.Fatalf("PendingStreamCleanupCount() after CloseAll = %d, want 0 (leaked grace timer)", got)
	}
	if got := mgr.ActiveSessionCount(); got != 0 {
		t.Fatalf("ActiveSessionCount() after CloseAll = %d, want 0", got)
	}
}

func TestMCPHeaderSyncWithProtocolOverrideStatus(t *testing.T) {
	store := storage.NewInMemoryStore()
	svc := broker.NewBrokerService(store, broker.DefaultBrokerOptions())
	t.Cleanup(func() { _ = svc.Shutdown(context.Background()) })

	mgr := server.NewMcpSessionManager(svc, server.McpSessionManagerOptions{
		SSEKeepAlive:   10 * time.Millisecond,
		SessionIdleTTL: -1,
	})
	t.Cleanup(mgr.CloseAll)

	ts := httptest.NewServer(mgr)
	defer ts.Close()

	// 1. Stateful initialize with SEP-2575 Mcp-Protocol-Version: 2026-07-28 triggers
	// protocol-level error overrideStatus (400 application/json).
	badInitRaw, _ := json.Marshal(map[string]any{
		"jsonrpc": "2.0",
		"id":      1,
		"method":  "initialize",
		"params": map[string]any{
			"protocolVersion": "2026-07-28",
			"capabilities":    map[string]any{},
			"clientInfo":      map[string]any{"name": "sep2575-client", "version": "1.0.0"},
		},
	})
	badInitReq, _ := http.NewRequest(http.MethodPost, ts.URL+"/mcp", bytes.NewReader(badInitRaw))
	badInitReq.Header.Set("Content-Type", "application/json")
	badInitReq.Header.Set("Accept", "application/json, text/event-stream")
	badInitReq.Header.Set("Mcp-Protocol-Version", "2026-07-28")
	badInitResp, err := http.DefaultClient.Do(badInitReq)
	if err != nil {
		t.Fatalf("POST unsupported protocol initialize: %v", err)
	}
	badInitBytes, _ := io.ReadAll(badInitResp.Body)
	_ = badInitResp.Body.Close()
	if badInitResp.StatusCode != http.StatusBadRequest {
		t.Fatalf("unsupported protocol initialize status = %d, want 400 (body=%s)", badInitResp.StatusCode, string(badInitBytes))
	}
	if ct := badInitResp.Header.Get("Content-Type"); !strings.Contains(ct, "application/json") {
		t.Fatalf("unsupported protocol initialize Content-Type = %q, want application/json", ct)
	}

	// 2. Valid session followed by concurrent POST requests (including SEP-2575 header/error paths)
	// must complete cleanly under -race without mutating committed SSE response headers.
	initResp, initBody := mcpPOST(t, ts.URL, "", map[string]any{
		"jsonrpc": "2.0",
		"id":      2,
		"method":  "initialize",
		"params": map[string]any{
			"protocolVersion": "2025-03-26",
			"capabilities":    map[string]any{},
			"clientInfo":      map[string]any{"name": "sync-client", "version": "1.0.0"},
		},
	})
	if initResp.StatusCode != http.StatusOK {
		t.Fatalf("initialize status = %d: %s", initResp.StatusCode, initBody)
	}
	mcpSessionID := initResp.Header.Get(protocol.HeaderMCPSessionID)
	mcpPOST(t, ts.URL, mcpSessionID, map[string]any{
		"jsonrpc": "2.0",
		"method":  "notifications/initialized",
		"params":  map[string]any{},
	})

	var wg sync.WaitGroup
	for i := range 8 {
		wg.Add(1)
		go func(id int) {
			defer wg.Done()
			payload, _ := json.Marshal(map[string]any{
				"jsonrpc": "2.0",
				"id":      id + 100,
				"method":  "tools/list",
				"params":  map[string]any{},
			})
			req, _ := http.NewRequest(http.MethodPost, ts.URL+"/mcp", bytes.NewReader(payload))
			req.Header.Set("Content-Type", "application/json")
			req.Header.Set("Accept", "application/json, text/event-stream")
			req.Header.Set(protocol.HeaderMCPSessionID, mcpSessionID)
			if id%2 == 0 {
				req.Header.Set("Mcp-Protocol-Version", "2026-07-28")
			}
			resp, err := http.DefaultClient.Do(req)
			if err != nil {
				t.Errorf("concurrent POST %d failed: %v", id, err)
				return
			}
			_, _ = io.ReadAll(resp.Body)
			_ = resp.Body.Close()
		}(i)
	}
	wg.Wait()
}
