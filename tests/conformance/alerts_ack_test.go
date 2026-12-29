package conformance

import (
	"net/http"
	"testing"
	"time"
)

func TestAckLeasesRedeliveryUnreadAlertsAndClosedLoop(t *testing.T) {
	bp := startBroker(t, startBrokerOptions{
		Fixture: "alerts.yaml",
	})

	senderID, senderSec := registerSessionREST(t, bp.baseURL, "alert-sender", "on-demand", "")
	receiverID, receiverSec := registerSessionREST(t, bp.baseURL, "alert-receiver", "on-demand", "")
	idleID, idleSec := registerSessionREST(t, bp.baseURL, "alert-idle", "on-demand", "")

	// 1. Ack lease expiry + automatic redelivery
	status, body, _ := doJSON(t, http.MethodPost, bp.baseURL+"/messages/send", map[string]any{
		"from_session":        senderID,
		"session_secret":      senderSec,
		"to_session":          receiverID,
		"body":                "needs ack within 1s",
		"thread_id":           "ack-lease-thread",
		"require_ack":         true,
		"ack_timeout_seconds": 1,
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("send require_ack failed: status=%d body=%s", status, string(body))
	}
	ackMsgID := extractSentMessageID(t, decodeJSONMap(t, body))

	// First drain: delivery_count == 1
	status, body, _ = doJSON(t, http.MethodPost, bp.baseURL+"/messages/wait", map[string]any{
		"session_id":      receiverID,
		"session_secret":  receiverSec,
		"timeout_seconds": 0,
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("first drain failed: status=%d body=%s", status, string(body))
	}
	msgs, _ := decodeJSONMap(t, body)["messages"].([]any)
	if len(msgs) != 1 {
		t.Fatalf("expected 1 message on first drain, got %s", string(body))
	}

	// Wait for 1s ack lease to expire
	time.Sleep(1350 * time.Millisecond)

	// Query with ack_expired: true should find the expired message
	status, body, _ = doJSON(t, http.MethodPost, bp.baseURL+"/query", map[string]any{
		"view":         "messages",
		"include_body": false,
		"messages": map[string]any{
			"ack_expired": true,
		},
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("query ack_expired failed: status=%d body=%s", status, string(body))
	}
	qRows, _ := decodeJSONMap(t, body)["items"].([]any)
	if len(qRows) == 0 {
		t.Fatalf("expected ack_expired query to return expired message, got %s", string(body))
	}

	// Second drain triggers redeliver_on_ack_timeout -> receiver gets the message again
	status, body, _ = doJSON(t, http.MethodPost, bp.baseURL+"/messages/wait", map[string]any{
		"session_id":      receiverID,
		"session_secret":  receiverSec,
		"timeout_seconds": 0,
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("redelivery drain failed: status=%d body=%s", status, string(body))
	}
	redelivered, _ := decodeJSONMap(t, body)["messages"].([]any)
	if len(redelivered) != 1 {
		t.Fatalf("expected 1 redelivered message after ack timeout, got %s", string(body))
	}
	firstRedelivered, _ := redelivered[0].(map[string]any)
	if int64(firstRedelivered["id"].(float64)) != ackMsgID {
		t.Fatalf("expected redelivered id=%d, got %v", ackMsgID, firstRedelivered)
	}

	// 2. Unread timeout alert + closed-loop unread resolution
	status, body, _ = doJSON(t, http.MethodPost, bp.baseURL+"/messages/send", map[string]any{
		"from_session":                   senderID,
		"session_secret":                 senderSec,
		"to_session":                     idleID,
		"body":                           "wake up idle peer",
		"thread_id":                      "unread-alert-thread",
		"notify_if_unread_after_seconds": 1,
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("send unread-alert message failed: status=%d body=%s", status, string(body))
	}
	unreadMsgID := extractSentMessageID(t, decodeJSONMap(t, body))

	// Wait for unread alert sweeper (1s deadline + 100ms poll interval)
	deadline := time.Now().Add(4 * time.Second)
	gotUnreadAlert := false
	for time.Now().Before(deadline) {
		st, b, _ := doJSON(t, http.MethodPost, bp.baseURL+"/messages/wait", map[string]any{
			"session_id":      senderID,
			"session_secret":  senderSec,
			"timeout_seconds": 0,
		}, nil)
		if st == http.StatusOK {
			resp := decodeJSONMap(t, b)
			if alerts, ok := resp["unread_alerts"].([]any); ok && len(alerts) > 0 {
				gotUnreadAlert = true
				break
			}
			if pendingMsgs, ok := resp["messages"].([]any); ok && len(pendingMsgs) > 0 {
				gotUnreadAlert = true
				break
			}
		}
		time.Sleep(150 * time.Millisecond)
	}
	if !gotUnreadAlert {
		t.Fatalf("expected unread timeout alert for sender within 4s")
	}

	// Closed-loop resolution: idle peer drains the message
	status, body, _ = doJSON(t, http.MethodPost, bp.baseURL+"/messages/wait", map[string]any{
		"session_id":      idleID,
		"session_secret":  idleSec,
		"timeout_seconds": 0,
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("idle drain failed: status=%d body=%s", status, string(body))
	}
	idleMsgs, _ := decodeJSONMap(t, body)["messages"].([]any)
	if len(idleMsgs) != 1 || int64(idleMsgs[0].(map[string]any)["id"].(float64)) != unreadMsgID {
		t.Fatalf("expected idle peer to drain msg %d, got %s", unreadMsgID, string(body))
	}

	// Verify sender's pending outbound count is now 0
	status, body, _ = doJSON(t, http.MethodPost, bp.baseURL+"/query", map[string]any{
		"view":         "messages",
		"include_body": false,
		"messages": map[string]any{
			"from_session": senderID,
			"to_session":   idleID,
			"state":        []string{"pending"},
		},
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("query pending after closed-loop drain failed: status=%d body=%s", status, string(body))
	}
	stillPending, _ := decodeJSONMap(t, body)["items"].([]any)
	if len(stillPending) != 0 {
		t.Fatalf("expected 0 pending messages to %s after drain, got %s", idleID, string(body))
	}
}
