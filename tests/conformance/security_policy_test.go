package conformance

import (
	"bytes"
	"context"
	"io"
	"net/http"
	"strings"
	"testing"
	"time"
)

func TestSecurityHostOriginAndBodyLimit(t *testing.T) {
	bp := startBroker(t, startBrokerOptions{})
	client := &http.Client{Timeout: 5 * time.Second}

	// 1. Disallowed Host header -> 403
	req, err := http.NewRequestWithContext(context.Background(), http.MethodGet, bp.baseURL+"/healthz", nil)
	if err != nil {
		t.Fatal(err)
	}
	req.Host = "evil.example:7337"
	resp, err := client.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	_ = resp.Body.Close()
	if resp.StatusCode != http.StatusForbidden {
		t.Fatalf("disallowed Host: want 403, got %d", resp.StatusCode)
	}

	// 2. Disallowed Origin header -> 403
	req, err = http.NewRequestWithContext(context.Background(), http.MethodGet, bp.baseURL+"/healthz", nil)
	if err != nil {
		t.Fatal(err)
	}
	req.Header.Set("Origin", "https://evil.example")
	resp, err = client.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	_ = resp.Body.Close()
	if resp.StatusCode != http.StatusForbidden {
		t.Fatalf("disallowed Origin: want 403, got %d", resp.StatusCode)
	}

	// 3. Body > 512 KiB -> 413
	oversized := bytes.Repeat([]byte("a"), 512*1024+1024)
	payload := append([]byte(`{"vendor":"x","workspace":"`), oversized...)
	payload = append(payload, []byte(`"}`)...)
	req, err = http.NewRequestWithContext(context.Background(), http.MethodPost, bp.baseURL+"/sessions/register", bytes.NewReader(payload))
	if err != nil {
		t.Fatal(err)
	}
	req.Header.Set("Content-Type", "application/json")
	resp, err = client.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	_, _ = io.ReadAll(resp.Body)
	_ = resp.Body.Close()
	if resp.StatusCode != http.StatusRequestEntityTooLarge {
		t.Fatalf("oversized body (>512 KiB): want 413, got %d", resp.StatusCode)
	}

	// 4. session_secret in query string -> 400
	aliceID, aliceSec := registerSessionREST(t, bp.baseURL, "sec-alice", "on-demand", "")
	status, _, _ := doJSON(t, http.MethodGet, bp.baseURL+"/messages/1?session_secret="+aliceSec, nil, map[string]string{
		"X-Agentelegraph-Session-Id":     aliceID,
		"X-Agentelegraph-Session-Secret": aliceSec,
	})
	if status != http.StatusBadRequest {
		t.Fatalf("query param session_secret: want 400, got %d", status)
	}
}

func TestPolicyGrantsNonDisclosure(t *testing.T) {
	bp := startBroker(t, startBrokerOptions{
		Fixture: "policy.yaml",
	})

	// Register static identity bot-alpha (has role:ops -> granted to send to target-*)
	botID, botSec := registerSessionREST(t, bp.baseURL, "bot-alpha", "on-demand", testStaticSecVal)
	targetID, _ := registerSessionREST(t, bp.baseURL, "target-1", "listen", "")
	outsiderID, outsiderSec := registerSessionREST(t, bp.baseURL, "outsider", "on-demand", "")

	// Authorized send succeeds
	status, body, _ := doJSON(t, http.MethodPost, bp.baseURL+"/messages/send", map[string]any{
		"from_session":   botID,
		"session_secret": botSec,
		"to_session":     targetID,
		"body":           "authorized ops message",
	}, nil)
	if status != http.StatusOK {
		t.Fatalf("authorized policy send failed: status=%d body=%s", status, string(body))
	}

	// Unauthorized send to existing target -> 403 and non-disclosure
	statusExisting, bodyExisting, _ := doJSON(t, http.MethodPost, bp.baseURL+"/messages/send", map[string]any{
		"from_session":   outsiderID,
		"session_secret": outsiderSec,
		"to_session":     targetID,
		"body":           "blocked",
	}, nil)
	if statusExisting != http.StatusForbidden {
		t.Fatalf("unauthorized send to existing target: want 403, got %d body=%s", statusExisting, string(bodyExisting))
	}

	// Unauthorized send to nonexistent target -> also 403 (non-disclosure of target existence)
	statusMissing, bodyMissing, _ := doJSON(t, http.MethodPost, bp.baseURL+"/messages/send", map[string]any{
		"from_session":   outsiderID,
		"session_secret": outsiderSec,
		"to_session":     "nonexistent-target-999",
		"body":           "blocked",
	}, nil)
	if statusMissing != http.StatusForbidden {
		t.Fatalf("unauthorized send to nonexistent target: want 403, got %d body=%s", statusMissing, string(bodyMissing))
	}

	// Ensure neither error discloses policy grant details, role names, or secret values
	for _, b := range []string{string(bodyExisting), string(bodyMissing)} {
		lower := strings.ToLower(b)
		for _, forbidden := range []string{"role:ops", "target-*", testStaticSecVal} {
			if strings.Contains(lower, strings.ToLower(forbidden)) {
				t.Fatalf("policy denied error leaked %q: %s", forbidden, b)
			}
		}
	}
}
