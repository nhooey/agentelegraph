package conformance

import (
	"fmt"
	"net/http"
	"sync"
	"testing"
	"time"
)

func TestRESTAllNineEndpoints(t *testing.T) {
	bp := startBroker(t, startBrokerOptions{})

	// 1. GET /healthz
	status, body, _ := doJSON(t, http.MethodGet, bp.baseURL+"/healthz", nil, nil)
	if status != http.StatusOK {
		t.Fatalf("GET /healthz status=%d body=%s", status, string(body))
	}
	hz := decodeJSONMap(t, body)
	if hz["status"] != "ok" {
		t.Fatalf("GET /healthz unexpected status field: %v", hz)
	}

	// 2. POST /sessions/register
	aliceID, aliceSec := registerSessionREST(t, bp.baseURL, "rest-alice", "on-demand", "")
	bobID, bobSec := registerSessionREST(t, bp.baseURL, "rest-bob", "listen", "")

	// 3. POST /messages/send (msg1 for wait+ack, msg2 for revoke)
	status, body, _ = doJSON(t, http.MethodPost, bp.baseURL+"/messages/send", map[string]any{
		"from_session":   aliceID,
		"session_secret": aliceSec,
		"to_session":     bobID,
		"body":           "rest payload 1",
		"thread_id":      "rest-thread",
		"require_ack":    true,
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("POST /messages/send (1) status=%d body=%s", status, string(body))
	}
	msg1ID := extractSentMessageID(t, decodeJSONMap(t, body))

	status, body, _ = doJSON(t, http.MethodPost, bp.baseURL+"/messages/send", map[string]any{
		"from_session":   aliceID,
		"session_secret": aliceSec,
		"to_session":     bobID,
		"body":           "rest payload 2 to revoke",
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("POST /messages/send (2) status=%d body=%s", status, string(body))
	}
	msg2ID := extractSentMessageID(t, decodeJSONMap(t, body))

	// 4. POST /messages/revoke
	status, body, _ = doJSON(t, http.MethodPost, bp.baseURL+"/messages/revoke", map[string]any{
		"from_session":   aliceID,
		"session_secret": aliceSec,
		"message_id":     msg2ID,
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("POST /messages/revoke status=%d body=%s", status, string(body))
	}
	if revMsg := extractMessageObj(t, decodeJSONMap(t, body)); revMsg["state"] != "revoked" {
		t.Fatalf("expected message.state=revoked, got %s", string(body))
	}

	// 5. GET /messages/{id}
	status, body, _ = doJSON(t, http.MethodGet, fmt.Sprintf("%s/messages/%d", bp.baseURL, msg1ID), nil, map[string]string{
		"X-Agentelegraph-Session-Id":     aliceID,
		"X-Agentelegraph-Session-Secret": aliceSec,
	})
	if status != http.StatusOK {
		t.Fatalf("GET /messages/%d status=%d body=%s", msg1ID, status, string(body))
	}
	if getMsg := extractMessageObj(t, decodeJSONMap(t, body)); getMsg["body"] != "rest payload 1" {
		t.Fatalf("GET /messages/%d unexpected body: %s", msg1ID, string(body))
	}

	// 6. POST /messages/wait (drain)
	status, body, _ = doJSON(t, http.MethodPost, bp.baseURL+"/messages/wait", map[string]any{
		"session_id":      bobID,
		"session_secret":  bobSec,
		"timeout_seconds": 0,
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("POST /messages/wait status=%d body=%s", status, string(body))
	}
	waitResp := decodeJSONMap(t, body)
	msgs, _ := waitResp["messages"].([]any)
	if len(msgs) != 1 {
		t.Fatalf("expected 1 message from /messages/wait, got %s", string(body))
	}

	// 7. POST /messages/{id}/status
	status, body, _ = doJSON(t, http.MethodPost, fmt.Sprintf("%s/messages/%d/status", bp.baseURL, msg1ID), map[string]any{
		"session_id":     bobID,
		"session_secret": bobSec,
		"status":         "finished",
		"note":           "done via REST",
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("POST /messages/%d/status status=%d body=%s", msg1ID, status, string(body))
	}
	if ackMsg := extractMessageObj(t, decodeJSONMap(t, body)); ackMsg["ack_state"] != "finished" {
		t.Fatalf("expected message.ack_state=finished, got %s", string(body))
	}

	// 8. POST /query (unauthenticated metadata + authenticated include_body)
	status, body, _ = doJSON(t, http.MethodPost, bp.baseURL+"/query", map[string]any{
		"view": "sessions",
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("POST /query sessions status=%d body=%s", status, string(body))
	}

	status, body, _ = doJSON(t, http.MethodPost, bp.baseURL+"/query", map[string]any{
		"view":         "messages",
		"include_body": true,
	}, map[string]string{
		"X-Agentelegraph-Session-Id":     aliceID,
		"X-Agentelegraph-Session-Secret": aliceSec,
	})
	if status != http.StatusOK {
		t.Fatalf("POST /query messages include_body status=%d body=%s", status, string(body))
	}

	// 9. POST /waiters/cancel (park bob, cancel via session auth; then park again and cancel via admin token)
	var wg sync.WaitGroup
	waitDone := make(chan int, 1)
	wg.Add(1)
	go func() {
		defer wg.Done()
		st, _, _ := doJSON(t, http.MethodPost, bp.baseURL+"/messages/wait", map[string]any{
			"session_id":      bobID,
			"session_secret":  bobSec,
			"timeout_seconds": 10,
		}, nil)
		waitDone <- st
	}()
	time.Sleep(150 * time.Millisecond)

	status, body, _ = doJSON(t, http.MethodPost, bp.baseURL+"/waiters/cancel", map[string]any{
		"session_id":     bobID,
		"session_secret": bobSec,
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("POST /waiters/cancel session status=%d body=%s", status, string(body))
	}
	if cancelled, _ := decodeJSONMap(t, body)["cancelled"].(float64); cancelled != 1 {
		t.Fatalf("expected cancelled=1, got %s", string(body))
	}
	wg.Wait()
	if st := <-waitDone; st != http.StatusOK {
		t.Fatalf("cancelled waiter returned status=%d", st)
	}

	// Admin token enforcement on all: true
	status, _, _ = doJSON(t, http.MethodPost, bp.baseURL+"/waiters/cancel", map[string]any{
		"all": true,
	}, nil)
	if status != http.StatusUnauthorized {
		t.Fatalf("POST /waiters/cancel all=true without admin token: want 401, got %d", status)
	}

	status, body, _ = doJSON(t, http.MethodPost, bp.baseURL+"/waiters/cancel", map[string]any{
		"all": true,
	}, map[string]string{
		"X-Agentelegraph-Admin-Token": testAdminTokenVal,
	})
	if status != http.StatusOK {
		t.Fatalf("POST /waiters/cancel all=true with admin token: status=%d body=%s", status, string(body))
	}
}
