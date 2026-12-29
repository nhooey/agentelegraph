package hooks

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"strings"
	"time"

	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core/harness"
)

const (
	// ConversationServiceConnectTimeout bounds TCP connect for local ConversationService.
	ConversationServiceConnectTimeout = 500 * time.Millisecond

	// ConversationServiceRequestTimeout bounds total request time for local ConversationService.
	ConversationServiceRequestTimeout = 2 * time.Second
)

// ConversationServiceEnv holds connection credentials for Antigravity's local ConversationService.
type ConversationServiceEnv struct {
	LSAddress      string
	CSRFToken      string
	ConversationID string
}

// ConversationServiceEnvFromParts builds ConversationServiceEnv if all three parts are non-empty.
func ConversationServiceEnvFromParts(lsAddress, csrfToken, conversationID string) (*ConversationServiceEnv, bool) {
	addr, ok1 := client.NonEmptyTrimmed(lsAddress)
	csrf, ok2 := client.NonEmptyTrimmed(csrfToken)
	cid, ok3 := client.NonEmptyTrimmed(conversationID)
	if !ok1 || !ok2 || !ok3 {
		return nil, false
	}
	return &ConversationServiceEnv{
		LSAddress:      addr,
		CSRFToken:      csrf,
		ConversationID: cid,
	}, true
}

// ConversationServiceEnvFromEnv reads ANTIGRAVITY_* env vars, preferring stdinConvID over ANTIGRAVITY_CONVERSATION_ID.
func ConversationServiceEnvFromEnv(stdinConvID string) (*ConversationServiceEnv, bool) {
	return ConversationServiceEnvFromLookup(stdinConvID, os.LookupEnv)
}

// ConversationServiceEnvFromLookup resolves ConversationServiceEnv via an injectable env lookup.
func ConversationServiceEnvFromLookup(stdinConvID string, lookup func(string) (string, bool)) (*ConversationServiceEnv, bool) {
	get := func(k string) string {
		v, ok := lookup(k)
		if !ok {
			return ""
		}
		return strings.TrimSpace(v)
	}
	cid := strings.TrimSpace(stdinConvID)
	if cid == "" {
		cid = get(harness.EnvAntigravityConversationID)
	}
	return ConversationServiceEnvFromParts(get(harness.EnvAntigravityLSAddress), get("ANTIGRAVITY_CSRF_TOKEN"), cid)
}

// NormalizeLoopbackAddress rewrites localhost:<port> to 127.0.0.1:<port> to avoid IPv6 stalls.
func NormalizeLoopbackAddress(lsAddress string) string {
	trimmed := strings.TrimRight(strings.TrimSpace(lsAddress), "/")
	if idx := strings.LastIndexByte(trimmed, ':'); idx >= 0 {
		host := trimmed[:idx]
		port := trimmed[idx+1:]
		if strings.EqualFold(host, "localhost") {
			return "127.0.0.1:" + port
		}
		return trimmed
	}
	if strings.EqualFold(trimmed, "localhost") {
		return "127.0.0.1"
	}
	return trimmed
}

// ExtractConversationTitle extracts the conversation title from a GetConversation JSON response.
func ExtractConversationTitle(body map[string]any) string {
	if ann, ok := body["annotations"].(map[string]any); ok {
		if t, ok := nonEmptyStringField(ann, "title"); ok {
			return t
		}
	}
	if conv, ok := body["conversation"].(map[string]any); ok {
		if ann, ok := conv["annotations"].(map[string]any); ok {
			if t, ok := nonEmptyStringField(ann, "title"); ok {
				return t
			}
		}
		if t, ok := nonEmptyStringField(conv, "title"); ok {
			return t
		}
	}
	if t, ok := nonEmptyStringField(body, "title"); ok {
		return t
	}
	return ""
}

// NewConversationServiceClient builds a loopback HTTP/1.1 client with bounded timeouts and no proxy.
func NewConversationServiceClient() *http.Client {
	dialer := &net.Dialer{Timeout: ConversationServiceConnectTimeout}
	return &http.Client{
		Timeout: ConversationServiceRequestTimeout,
		Transport: &http.Transport{
			Proxy:       nil,
			DialContext: dialer.DialContext,
		},
	}
}

// GetConversationTitle reads the current conversation title from Antigravity's local ConversationService.
func GetConversationTitle(ctx context.Context, httpClient *http.Client, env ConversationServiceEnv) (string, error) {
	address := NormalizeLoopbackAddress(env.LSAddress)
	url := fmt.Sprintf("http://%s/product.v1.ConversationService/GetConversation", address)
	payload, err := json.Marshal(map[string]any{"conversationId": env.ConversationID})
	if err != nil {
		return "", err
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, url, bytes.NewReader(payload))
	if err != nil {
		return "", err
	}
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Connect-Protocol-Version", "1")
	req.Header.Set("x-antigravity-csrf-token", env.CSRFToken)

	resp, err := httpClient.Do(req)
	if err != nil {
		return "", err
	}
	defer func() { _ = resp.Body.Close() }()
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return "", fmt.Errorf("ConversationService GetConversation HTTP %d", resp.StatusCode)
	}
	raw, err := io.ReadAll(resp.Body)
	if err != nil {
		return "", err
	}
	var body map[string]any
	if err := json.Unmarshal(raw, &body); err != nil {
		return "", err
	}
	return ExtractConversationTitle(body), nil
}

// UpdateConversationTitle updates annotations.title via Antigravity's local ConversationService.
func UpdateConversationTitle(ctx context.Context, httpClient *http.Client, env ConversationServiceEnv, title string) error {
	address := NormalizeLoopbackAddress(env.LSAddress)
	url := fmt.Sprintf("http://%s/product.v1.ConversationService/UpdateConversation", address)
	payload, err := json.Marshal(map[string]any{
		"conversationId": env.ConversationID,
		"annotations": map[string]any{
			"title": title,
		},
	})
	if err != nil {
		return err
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, url, bytes.NewReader(payload))
	if err != nil {
		return err
	}
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Connect-Protocol-Version", "1")
	req.Header.Set("x-antigravity-csrf-token", env.CSRFToken)

	resp, err := httpClient.Do(req)
	if err != nil {
		return err
	}
	defer func() { _ = resp.Body.Close() }()
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		return fmt.Errorf("ConversationService UpdateConversation HTTP %d", resp.StatusCode)
	}
	return nil
}
