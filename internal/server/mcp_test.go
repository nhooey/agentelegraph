package server_test

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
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
