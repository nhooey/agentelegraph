package conformance

import (
	"bytes"
	"encoding/json"
	"os"
	"path/filepath"
	"reflect"
	"testing"
)

const maxMCPToolCatalogBytes = 4900

func TestMCPInitializeAndToolsListCatalog(t *testing.T) {
	bp := startBroker(t, startBrokerOptions{})
	client := newMCPClient(bp.baseURL)

	initResp := client.initialize(t)
	result, ok := initResp["result"].(map[string]any)
	if !ok {
		t.Fatalf("initialize missing result: %v", initResp)
	}
	if _, ok := result["serverInfo"].(map[string]any); !ok {
		t.Fatalf("initialize missing serverInfo: %v", result)
	}

	listResp := client.call(t, "tools/list", map[string]any{})
	listResult, ok := listResp["result"].(map[string]any)
	if !ok {
		t.Fatalf("tools/list missing result: %v", listResp)
	}
	var wireBuf bytes.Buffer
	enc := json.NewEncoder(&wireBuf)
	enc.SetEscapeHTML(false)
	if err := enc.Encode(listResult["tools"]); err != nil {
		t.Fatalf("marshal tools/list tools: %v", err)
	}
	gotToolsRaw := bytes.TrimSpace(wireBuf.Bytes())

	if len(gotToolsRaw) > maxMCPToolCatalogBytes {
		t.Fatalf("MCP tools/list catalog size %d exceeds budget %d bytes", len(gotToolsRaw), maxMCPToolCatalogBytes)
	}

	goldenPath := filepath.Join("..", "..", "internal", "protocol", "testdata", "mcp_tool_catalog.json")
	wantBytes, err := os.ReadFile(goldenPath)
	if err != nil {
		t.Fatalf("read golden MCP catalog %s: %v", goldenPath, err)
	}

	var gotTools, wantTools []map[string]any
	if err := json.Unmarshal(gotToolsRaw, &gotTools); err != nil {
		t.Fatalf("unmarshal got tools: %v", err)
	}
	if err := json.Unmarshal(wantBytes, &wantTools); err != nil {
		t.Fatalf("unmarshal golden tools: %v", err)
	}

	// Compare exact schema parity per tool name (SDKs may sort tools alphabetically vs registration order).
	if len(gotTools) != len(wantTools) {
		t.Fatalf("MCP tools/list count mismatch: got %d, want %d", len(gotTools), len(wantTools))
	}
	gotByName := make(map[string]map[string]any, len(gotTools))
	for _, tool := range gotTools {
		name, _ := tool["name"].(string)
		gotByName[name] = tool
	}
	wantByName := make(map[string]map[string]any, len(wantTools))
	for _, tool := range wantTools {
		name, _ := tool["name"].(string)
		wantByName[name] = tool
	}
	if !reflect.DeepEqual(gotByName, wantByName) {
		gotPretty, _ := json.MarshalIndent(gotByName, "", "  ")
		wantPretty, _ := json.MarshalIndent(wantByName, "", "  ")
		t.Fatalf("MCP tools/list mismatch against %s:\n--- GOT ---\n%s\n--- WANT ---\n%s",
			goldenPath, string(gotPretty), string(wantPretty))
	}
}

func TestMCPAllSixToolsLifecycle(t *testing.T) {
	bp := startBroker(t, startBrokerOptions{})

	alice := newMCPClient(bp.baseURL)
	alice.initialize(t)
	bob := newMCPClient(bp.baseURL)
	bob.initialize(t)

	// 1. register
	aliceReg := alice.callTool(t, "register", map[string]any{
		"vendor":     "claude-code",
		"workspace":  "/tmp/ws-alice",
		"session_id": "mcp-alice",
		"mode":       "on-demand",
	})
	if sess, _ := aliceReg["session"].(map[string]any); sess["session_id"] != "mcp-alice" {
		t.Fatalf("unexpected alice register response: %v", aliceReg)
	}
	bobReg := bob.callTool(t, "register", map[string]any{
		"vendor":     "antigravity",
		"workspace":  "/tmp/ws-bob",
		"session_id": "mcp-bob",
		"mode":       "listen",
	})
	if sess, _ := bobReg["session"].(map[string]any); sess["session_id"] != "mcp-bob" {
		t.Fatalf("unexpected bob register response: %v", bobReg)
	}

	// 2. query (sessions, summary)
	sessQuery := alice.callTool(t, "query", map[string]any{"view": "sessions"})
	if sessQuery["view"] != "sessions" {
		t.Fatalf("unexpected query sessions response: %v", sessQuery)
	}
	sumQuery := alice.callTool(t, "query", map[string]any{"view": "summary"})
	if sumQuery["view"] != "summary" {
		t.Fatalf("unexpected query summary response: %v", sumQuery)
	}

	// 3. send (message 1: require_ack=true, delivered + acked; message 2: revoked before delivery)
	send1 := alice.callTool(t, "send", map[string]any{
		"to_session":  "mcp-bob",
		"body":        "hello bob via mcp",
		"thread_id":   "mcp-thread",
		"require_ack": true,
	})
	msg1ID := extractSentMessageID(t, send1)

	send2 := alice.callTool(t, "send", map[string]any{
		"to_session": "mcp-bob",
		"body":       "revoke me before bob reads",
		"thread_id":  "mcp-revoke-thread",
	})
	msg2ID := extractSentMessageID(t, send2)

	// 4. revoke message 2
	revResp := alice.callTool(t, "revoke", map[string]any{
		"message_id": msg2ID,
	})
	if revMsg := extractMessageObj(t, revResp); revMsg["state"] != "revoked" {
		t.Fatalf("expected message.state=revoked, got: %v", revResp)
	}

	// 5. wait (timeout_seconds: 0 drain) — should receive only message 1
	waitResp := bob.callTool(t, "wait", map[string]any{
		"timeout_seconds": 0,
	})
	msgs, ok := waitResp["messages"].([]any)
	if !ok || len(msgs) != 1 {
		t.Fatalf("expected 1 drained message for bob, got: %v", waitResp)
	}
	firstMsg, _ := msgs[0].(map[string]any)
	if int64(firstMsg["id"].(float64)) != msg1ID {
		t.Fatalf("expected drained message id=%d, got: %v", msg1ID, firstMsg)
	}

	// 6. ack (accepted -> started -> finished)
	for _, st := range []string{"accepted", "started", "finished"} {
		ackResp := bob.callTool(t, "ack", map[string]any{
			"message_id": msg1ID,
			"status":     st,
			"note":       "step " + st,
		})
		if ackMsg := extractMessageObj(t, ackResp); ackMsg["ack_state"] != st {
			t.Fatalf("expected message.ack_state=%q, got %v", st, ackResp)
		}
	}

	// Verify query messages + threads views
	msgQuery := alice.callTool(t, "query", map[string]any{
		"view":         "messages",
		"include_body": true,
		"thread_id":    "mcp-thread",
	})
	if msgQuery["view"] != "messages" {
		t.Fatalf("unexpected query messages response: %v", msgQuery)
	}
	threadQuery := alice.callTool(t, "query", map[string]any{"view": "threads"})
	if threadQuery["view"] != "threads" {
		t.Fatalf("unexpected query threads response: %v", threadQuery)
	}
}
