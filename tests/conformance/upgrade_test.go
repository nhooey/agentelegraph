package conformance

import (
	"fmt"
	"net/http"
	"os"
	"path/filepath"
	"testing"
)

func TestRustToGoCrossUpgrade(t *testing.T) {
	goBin := binaryPath(t)
	if !isGoBinary(t, goBin) {
		t.Skip("AGENTELEGRAPH_BIN is not the Go binary; Rust->Go upgrade test runs under the Go binary pass")
	}
	rustBin := oracleBinaryPath(t)
	if rustBin == "" {
		t.Skip("AGENTELEGRAPH_ORACLE_BIN is not set")
	}

	root := t.TempDir()
	dbPath := filepath.Join(root, "state", "broker.sqlite3")
	bboltPath := filepath.Join(root, "state", "broker.bbolt")

	// 1. Boot Rust oracle and populate sessions, messages, session_secret, and Mcp-Session-Id.
	rustBroker := startBroker(t, startBrokerOptions{
		Bin:     rustBin,
		Fixture: "basic.yaml",
		RootDir: root,
		DBPath:  dbPath,
	})

	aliceID, aliceSec := registerSessionREST(t, rustBroker.baseURL, "upgrade-alice", "on-demand", "")
	bobID, bobSec := registerSessionREST(t, rustBroker.baseURL, "upgrade-bob", "listen", "")

	// Populate an MCP session bound to mcp-peer
	rustMCP := newMCPClient(rustBroker.baseURL)
	rustMCP.initialize(t)
	savedMCPSessionID := rustMCP.sessionID
	rustMCP.callTool(t, "register", map[string]any{
		"vendor":     "claude-code",
		"workspace":  "/tmp/upgrade-ws",
		"session_id": "upgrade-mcp-peer",
		"mode":       "on-demand",
	})

	// Send msg1 (delivered + acked) and msg2 (still pending)
	status, body, _ := doJSON(t, http.MethodPost, rustBroker.baseURL+"/messages/send", map[string]any{
		"from_session":   aliceID,
		"session_secret": aliceSec,
		"to_session":     bobID,
		"body":           "upgrade delivered body",
		"thread_id":      "upgrade-thread",
		"require_ack":    true,
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("rust send msg1 failed: status=%d body=%s", status, string(body))
	}
	msg1ID := extractSentMessageID(t, decodeJSONMap(t, body))

	status, body, _ = doJSON(t, http.MethodPost, rustBroker.baseURL+"/messages/wait", map[string]any{
		"session_id":      bobID,
		"session_secret":  bobSec,
		"timeout_seconds": 0,
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("rust bob drain failed: status=%d body=%s", status, string(body))
	}

	status, body, _ = doJSON(t, http.MethodPost, fmt.Sprintf("%s/messages/%d/status", rustBroker.baseURL, msg1ID), map[string]any{
		"session_id":     bobID,
		"session_secret": bobSec,
		"status":         "finished",
		"note":           "acked on rust",
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("rust ack msg1 failed: status=%d body=%s", status, string(body))
	}

	status, body, _ = doJSON(t, http.MethodPost, rustBroker.baseURL+"/messages/send", map[string]any{
		"from_session":   aliceID,
		"session_secret": aliceSec,
		"to_session":     bobID,
		"body":           "upgrade pending body",
		"thread_id":      "upgrade-thread",
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("rust send msg2 failed: status=%d body=%s", status, string(body))
	}
	msg2ID := extractSentMessageID(t, decodeJSONMap(t, body))

	// Snapshot Rust /query before stopping
	status, rustSessBody, _ := doJSON(t, http.MethodPost, rustBroker.baseURL+"/query", map[string]any{
		"view": "sessions",
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("rust query sessions failed: status=%d body=%s", status, string(rustSessBody))
	}
	rustSessions, _ := decodeJSONMap(t, rustSessBody)["items"].([]any)
	if len(rustSessions) == 0 {
		t.Fatalf("expected non-empty rust sessions query, got %s", string(rustSessBody))
	}

	// Stop Rust cleanly
	rustBroker.Stop(t)

	if _, err := os.Stat(dbPath); err != nil {
		t.Fatalf("expected Rust SQLite DB at %s: %v", dbPath, err)
	}

	// 2. Boot Go binary against the same SQLite DB with storage.auto_migrate_sqlite: true.
	goBroker := startBroker(t, startBrokerOptions{
		Bin:       goBin,
		Fixture:   "go_auto_migrate.yaml",
		RootDir:   root,
		DBPath:    dbPath,
		BboltPath: bboltPath,
	})

	// Verify broker.bbolt was created and broker.sqlite3 was preserved
	if _, err := os.Stat(bboltPath); err != nil {
		t.Fatalf("expected Go auto-migrated bbolt DB at %s: %v", bboltPath, err)
	}
	if _, err := os.Stat(dbPath); err != nil {
		t.Fatalf("expected legacy SQLite DB to remain untouched at %s: %v", dbPath, err)
	}

	// 3. Verify /query sessions count matches Rust snapshot
	status, goSessBody, _ := doJSON(t, http.MethodPost, goBroker.baseURL+"/query", map[string]any{
		"view": "sessions",
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("go query sessions failed: status=%d body=%s", status, string(goSessBody))
	}
	goSessions, _ := decodeJSONMap(t, goSessBody)["items"].([]any)
	if len(goSessions) != len(rustSessions) {
		t.Fatalf("session count mismatch after Rust->Go upgrade: rust=%d go=%d\nrust=%s\ngo=%s",
			len(rustSessions), len(goSessions), string(rustSessBody), string(goSessBody))
	}

	// 4. Verify GET /messages/{id} with original session_secret and wrong secret rejection
	status, body, _ = doJSON(t, http.MethodGet, fmt.Sprintf("%s/messages/%d", goBroker.baseURL, msg1ID), nil, map[string]string{
		"X-Agentelegraph-Session-Id":     aliceID,
		"X-Agentelegraph-Session-Secret": aliceSec,
	})
	if status != http.StatusOK {
		t.Fatalf("go GET /messages/%d with migrated secret failed: status=%d body=%s", msg1ID, status, string(body))
	}
	m1 := extractMessageObj(t, decodeJSONMap(t, body))
	if m1["body"] != "upgrade delivered body" || m1["ack_state"] != "finished" {
		t.Fatalf("migrated msg1 mismatch: %s", string(body))
	}

	status, _, _ = doJSON(t, http.MethodGet, fmt.Sprintf("%s/messages/%d", goBroker.baseURL, msg1ID), nil, map[string]string{
		"X-Agentelegraph-Session-Id":     aliceID,
		"X-Agentelegraph-Session-Secret": "wrong-secret-after-upgrade",
	})
	if status != http.StatusForbidden {
		t.Fatalf("go GET /messages/%d with wrong secret: want 403, got %d", msg1ID, status)
	}

	// 5. Verify pending msg2 is still deliverable to bob after upgrade
	status, body, _ = doJSON(t, http.MethodPost, goBroker.baseURL+"/messages/wait", map[string]any{
		"session_id":      bobID,
		"session_secret":  bobSec,
		"timeout_seconds": 0,
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("go bob drain pending msg2 failed: status=%d body=%s", status, string(body))
	}
	bobMsgs, _ := decodeJSONMap(t, body)["messages"].([]any)
	if len(bobMsgs) != 1 || int64(bobMsgs[0].(map[string]any)["id"].(float64)) != msg2ID {
		t.Fatalf("expected bob to drain migrated pending msg %d, got %s", msg2ID, string(body))
	}

	// 6. Verify migrated Mcp-Session-Id works seamlessly after upgrade
	goMCP := newMCPClient(goBroker.baseURL)
	goMCP.sessionID = savedMCPSessionID
	qRes := goMCP.callTool(t, "query", map[string]any{"view": "summary"})
	if qRes["view"] != "summary" {
		t.Fatalf("migrated Mcp-Session-Id query failed: %v", qRes)
	}
}
