package server_test

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/channels"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/protocol"
	"github.com/nhooey/agentelegraph/internal/server"
	"github.com/nhooey/agentelegraph/internal/storage"
	"github.com/nhooey/agentelegraph/internal/storage/archive"
	"github.com/nhooey/agentelegraph/internal/storage/bbolt"
	"github.com/nhooey/agentelegraph/internal/storage/tiered"
)

func testAppConfig(t *testing.T) config.AppConfig {
	t.Helper()
	eff, err := config.LoadShippedDefaults()
	if err != nil {
		t.Fatalf("LoadShippedDefaults: %v", err)
	}
	cfg := eff.Config
	cfg.Server.Host = "127.0.0.1"
	cfg.Server.Port = 0
	cfg.Server.MCPPath = "/mcp"
	return cfg
}

func newTestRouter(t *testing.T, store storage.BrokerStore, cfg config.AppConfig, opts server.RouterOptions) (*server.Router, *broker.BrokerService) {
	t.Helper()
	svc := broker.NewBrokerService(store, broker.DefaultBrokerOptions())
	r := server.NewRouter(svc, cfg, opts)
	t.Cleanup(func() {
		r.Close()
		_ = svc.Shutdown(context.Background())
	})
	return r, svc
}

func doJSONReq(t *testing.T, handler http.Handler, method, path string, body any, headers map[string]string) *httptest.ResponseRecorder {
	t.Helper()
	var bodyReader io.Reader
	if body != nil {
		raw, err := json.Marshal(body)
		if err != nil {
			t.Fatalf("marshal request body: %v", err)
		}
		bodyReader = bytes.NewReader(raw)
	}
	req := httptest.NewRequest(method, "http://127.0.0.1:7337"+path, bodyReader)
	req.Host = "127.0.0.1:7337"
	if body != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	for k, v := range headers {
		req.Header.Set(k, v)
	}
	rec := httptest.NewRecorder()
	handler.ServeHTTP(rec, req)
	return rec
}

func assertAPIError(t *testing.T, rec *httptest.ResponseRecorder, wantStatus int, wantSubstr string) {
	t.Helper()
	if rec.Code != wantStatus {
		t.Fatalf("status = %d, want %d; body = %s", rec.Code, wantStatus, rec.Body.String())
	}
	var errResp protocol.ApiErrorResponse
	if err := json.Unmarshal(rec.Body.Bytes(), &errResp); err != nil {
		t.Fatalf("decode ApiErrorResponse: %v (body=%s)", err, rec.Body.String())
	}
	if wantSubstr != "" && !strings.Contains(errResp.Error, wantSubstr) {
		t.Fatalf("error = %q, want substring %q", errResp.Error, wantSubstr)
	}
}

func TestSecurityMiddlewareHostOriginAndBodyLimit(t *testing.T) {
	cfg := testAppConfig(t)
	cfg.Server.AllowedHosts = []string{"custom.local", "fe80::1"}
	cfg.Server.AllowedOrigins = []string{"https://allowed.example"}

	router, _ := newTestRouter(t, storage.NewInMemoryStore(), cfg, server.RouterOptions{})

	// 1. Loopback + IPv6 bracketed hosts allowed.
	for _, host := range []string{"localhost", "127.0.0.1:7337", "[::1]:7337", "[::1]", "custom.local:8080", "[fe80::1]:7337"} {
		req := httptest.NewRequest(http.MethodGet, "http://"+host+"/healthz", nil)
		req.Host = host
		rec := httptest.NewRecorder()
		router.ServeHTTP(rec, req)
		if rec.Code != http.StatusOK {
			t.Fatalf("host %q: status = %d, want 200 (body=%s)", host, rec.Code, rec.Body.String())
		}
	}

	// 2. Disallowed Host rejected fail-closed with 403 ApiErrorResponse.
	badHostReq := httptest.NewRequest(http.MethodGet, "http://evil.example/healthz", nil)
	badHostReq.Host = "evil.example"
	rec := httptest.NewRecorder()
	router.ServeHTTP(rec, badHostReq)
	assertAPIError(t, rec, http.StatusForbidden, "disallowed Host")

	// 3. Disallowed Origin rejected fail-closed with 403 ApiErrorResponse.
	badOriginReq := httptest.NewRequest(http.MethodGet, "http://127.0.0.1:7337/healthz", nil)
	badOriginReq.Host = "127.0.0.1:7337"
	badOriginReq.Header.Set("Origin", "https://evil.example")
	rec = httptest.NewRecorder()
	router.ServeHTTP(rec, badOriginReq)
	assertAPIError(t, rec, http.StatusForbidden, "disallowed Origin")

	// 4. Allowed Origin accepted.
	okOriginReq := httptest.NewRequest(http.MethodGet, "http://127.0.0.1:7337/healthz", nil)
	okOriginReq.Host = "127.0.0.1:7337"
	okOriginReq.Header.Set("Origin", "https://allowed.example")
	rec = httptest.NewRecorder()
	router.ServeHTTP(rec, okOriginReq)
	if rec.Code != http.StatusOK {
		t.Fatalf("allowed origin status = %d, want 200", rec.Code)
	}

	// 5. Missing/invalid Content-Type returns 415 Unsupported Media Type.
	ctReq := httptest.NewRequest(http.MethodPost, "http://127.0.0.1:7337/sessions/register", strings.NewReader(`{"vendor":"codex","workspace":"/repo"}`))
	ctReq.Host = "127.0.0.1:7337"
	ctReq.Header.Set("Content-Type", "text/plain")
	rec = httptest.NewRecorder()
	router.ServeHTTP(rec, ctReq)
	assertAPIError(t, rec, http.StatusUnsupportedMediaType, "application/json")

	// 6. Body > 512 KiB rejected with 413 Request Entity Too Large.
	oversized := `{"vendor":"codex","workspace":"/repo","description":"` + strings.Repeat("a", int(server.MaxHTTPBodyBytes)+128) + `"}`
	bigReq := httptest.NewRequest(http.MethodPost, "http://127.0.0.1:7337/sessions/register", strings.NewReader(oversized))
	bigReq.Host = "127.0.0.1:7337"
	bigReq.Header.Set("Content-Type", "application/json")
	rec = httptest.NewRecorder()
	router.ServeHTTP(rec, bigReq)
	assertAPIError(t, rec, http.StatusRequestEntityTooLarge, "exceeds")
}

func TestRESTEndpointsAndStatusCodes(t *testing.T) {
	cfg := testAppConfig(t)
	adminSec, err := core.ParseSessionSecret("super-secret-admin-token")
	if err != nil {
		t.Fatalf("ParseSessionSecret: %v", err)
	}
	router, svc := newTestRouter(t, storage.NewInMemoryStore(), cfg, server.RouterOptions{
		AdminToken: &adminSec,
	})

	// GET /healthz
	rec := doJSONReq(t, router, http.MethodGet, "/healthz", nil, nil)
	if rec.Code != http.StatusOK {
		t.Fatalf("GET /healthz = %d, want 200", rec.Code)
	}
	var health protocol.HealthResponse
	if err := json.Unmarshal(rec.Body.Bytes(), &health); err != nil {
		t.Fatalf("decode healthz: %v", err)
	}
	if !health.IsOK() {
		t.Fatalf("healthz not ok: %+v", health)
	}

	// POST /sessions/register (alice & bob)
	aliceID := "alice"
	bobID := "bob"
	rec = doJSONReq(t, router, http.MethodPost, "/sessions/register", protocol.RegisterSessionRequest{
		SessionID: &aliceID,
		Vendor:    "codex",
		Workspace: "/repo",
	}, nil)
	if rec.Code != http.StatusOK {
		t.Fatalf("register alice = %d: %s", rec.Code, rec.Body.String())
	}
	var aliceEnv query.CommandEnvelope[protocol.RegisterSessionResponse]
	if err := json.Unmarshal(rec.Body.Bytes(), &aliceEnv); err != nil {
		t.Fatalf("decode alice register: %v", err)
	}
	aliceSecret := aliceEnv.Data.SessionSecret

	// Re-register alice without secret -> 409 Conflict; with wrong secret -> 403 Forbidden.
	rec = doJSONReq(t, router, http.MethodPost, "/sessions/register", protocol.RegisterSessionRequest{
		SessionID: &aliceID,
		Vendor:    "codex",
		Workspace: "/repo",
	}, nil)
	assertAPIError(t, rec, http.StatusConflict, "")

	wrongSec := "wrong-secret"
	rec = doJSONReq(t, router, http.MethodPost, "/sessions/register", protocol.RegisterSessionRequest{
		SessionID:     &aliceID,
		Vendor:        "codex",
		Workspace:     "/repo",
		SessionSecret: &wrongSec,
	}, nil)
	assertAPIError(t, rec, http.StatusForbidden, "")

	rec = doJSONReq(t, router, http.MethodPost, "/sessions/register", protocol.RegisterSessionRequest{
		SessionID: &bobID,
		Vendor:    "claude-code",
		Workspace: "/repo",
	}, nil)
	if rec.Code != http.StatusOK {
		t.Fatalf("register bob = %d: %s", rec.Code, rec.Body.String())
	}
	var bobEnv query.CommandEnvelope[protocol.RegisterSessionResponse]
	if err := json.Unmarshal(rec.Body.Bytes(), &bobEnv); err != nil {
		t.Fatalf("decode bob register: %v", err)
	}
	bobSecret := bobEnv.Data.SessionSecret

	// POST /messages/send (alice -> bob)
	rec = doJSONReq(t, router, http.MethodPost, "/messages/send", protocol.SendMessageRequest{
		FromSession:   &aliceID,
		SessionSecret: &aliceSecret,
		ToSession:     &bobID,
		Body:          "hello bob",
	}, nil)
	if rec.Code != http.StatusOK {
		t.Fatalf("send = %d: %s", rec.Code, rec.Body.String())
	}
	var sendEnv query.CommandEnvelope[protocol.SendMessageResponse]
	if err := json.Unmarshal(rec.Body.Bytes(), &sendEnv); err != nil {
		t.Fatalf("decode send: %v", err)
	}
	msgID := sendEnv.Data.Message.ID.Int64()

	// GET /messages/{id} without auth -> 401; with secret in query param -> 400; with valid auth -> 200.
	rec = doJSONReq(t, router, http.MethodGet, fmt.Sprintf("/messages/%d", msgID), nil, nil)
	assertAPIError(t, rec, http.StatusUnauthorized, "")

	rec = doJSONReq(t, router, http.MethodGet, fmt.Sprintf("/messages/%d?session_secret=leak", msgID), nil, map[string]string{
		protocol.HeaderSessionID:     aliceID,
		protocol.HeaderSessionSecret: aliceSecret,
	})
	assertAPIError(t, rec, http.StatusBadRequest, "never in query parameters")

	rec = doJSONReq(t, router, http.MethodGet, fmt.Sprintf("/messages/%d", msgID), nil, map[string]string{
		protocol.HeaderSessionID:     aliceID,
		protocol.HeaderSessionSecret: aliceSecret,
	})
	if rec.Code != http.StatusOK {
		t.Fatalf("GET /messages/%d = %d: %s", msgID, rec.Code, rec.Body.String())
	}

	// POST /query (sessions view without auth -> 200; messages view with include_body=true without auth -> 401)
	rec = doJSONReq(t, router, http.MethodPost, "/query", query.Query{View: query.QueryViewSessions}, nil)
	if rec.Code != http.StatusOK {
		t.Fatalf("POST /query sessions = %d: %s", rec.Code, rec.Body.String())
	}
	rec = doJSONReq(t, router, http.MethodPost, "/query", query.Query{View: query.QueryViewMessages}, nil)
	assertAPIError(t, rec, http.StatusUnauthorized, "")

	// POST /messages/{id}/status (bob acks message -> 200; alice cannot ack -> 403)
	rec = doJSONReq(t, router, http.MethodPost, fmt.Sprintf("/messages/%d/status", msgID), protocol.UpdateMessageStatusRequest{
		Status:        core.AckStatusAccepted,
		SessionID:     &aliceID,
		SessionSecret: &aliceSecret,
	}, nil)
	assertAPIError(t, rec, http.StatusForbidden, "")

	rec = doJSONReq(t, router, http.MethodPost, fmt.Sprintf("/messages/%d/status", msgID), protocol.UpdateMessageStatusRequest{
		Status: core.AckStatusAccepted,
	}, map[string]string{
		protocol.HeaderSessionID:     bobID,
		protocol.HeaderSessionSecret: bobSecret,
	})
	if rec.Code != http.StatusOK {
		t.Fatalf("POST /messages/%d/status = %d: %s", msgID, rec.Code, rec.Body.String())
	}

	// POST /messages/revoke on already delivered message -> 409 Conflict; on pending message -> 200 OK.
	rec = doJSONReq(t, router, http.MethodPost, "/messages/revoke", protocol.RevokeMessageRequest{
		FromSession:   &aliceID,
		SessionSecret: &aliceSecret,
		MessageID:     msgID,
	}, nil)
	assertAPIError(t, rec, http.StatusConflict, "")

	rec = doJSONReq(t, router, http.MethodPost, "/messages/send", protocol.SendMessageRequest{
		FromSession:   &aliceID,
		SessionSecret: &aliceSecret,
		ToSession:     &bobID,
		Body:          "revocable",
	}, nil)
	var send2Env query.CommandEnvelope[protocol.SendMessageResponse]
	_ = json.Unmarshal(rec.Body.Bytes(), &send2Env)
	rec = doJSONReq(t, router, http.MethodPost, "/messages/revoke", protocol.RevokeMessageRequest{
		FromSession:   &aliceID,
		SessionSecret: &aliceSecret,
		MessageID:     send2Env.Data.Message.ID.Int64(),
	}, nil)
	if rec.Code != http.StatusOK {
		t.Fatalf("revoke pending = %d: %s", rec.Code, rec.Body.String())
	}

	// POST /messages/wait (0 drain -> 200 timed_out)
	zero := int64(0)
	rec = doJSONReq(t, router, http.MethodPost, "/messages/wait", protocol.WaitForMessageRequest{
		SessionID:      &bobID,
		SessionSecret:  &bobSecret,
		TimeoutSeconds: &zero,
	}, nil)
	if rec.Code != http.StatusOK {
		t.Fatalf("wait drain = %d: %s", rec.Code, rec.Body.String())
	}

	// POST /waiters/cancel (all: true) admin token checks: missing -> 401, wrong -> 403, valid -> 200.
	trueVal := true
	rec = doJSONReq(t, router, http.MethodPost, "/waiters/cancel", protocol.CancelWaitersRequest{All: &trueVal}, nil)
	assertAPIError(t, rec, http.StatusUnauthorized, "missing required admin token")

	rec = doJSONReq(t, router, http.MethodPost, "/waiters/cancel", protocol.CancelWaitersRequest{All: &trueVal}, map[string]string{
		protocol.HeaderAdminToken: "wrong-admin-token",
	})
	assertAPIError(t, rec, http.StatusForbidden, "invalid admin token")

	rec = doJSONReq(t, router, http.MethodPost, "/waiters/cancel", protocol.CancelWaitersRequest{All: &trueVal}, map[string]string{
		"Authorization": "Bearer super-secret-admin-token",
	})
	if rec.Code != http.StatusOK {
		t.Fatalf("cancel all with valid admin token = %d: %s", rec.Code, rec.Body.String())
	}

	// Shutdown transitions /healthz to 503 Service Unavailable.
	svc.BeginShutdown()
	rec = doJSONReq(t, router, http.MethodGet, "/healthz", nil, nil)
	if rec.Code != http.StatusServiceUnavailable {
		t.Fatalf("GET /healthz during shutdown = %d, want 503", rec.Code)
	}
}

func TestIncludeArchivePassthroughOnQueryAndGetMessage(t *testing.T) {
	dir := t.TempDir()
	bboltPath := filepath.Join(dir, "broker.bbolt")
	archiveDir := filepath.Join(dir, "archive")

	active, err := bbolt.Open(bboltPath, nil)
	if err != nil {
		t.Fatalf("bbolt.Open: %v", err)
	}
	defer func() { _ = active.Close() }()

	// Seed an archived terminal message (ID 500) directly in the archive partition.
	alice, _ := core.ParseSessionId("alice")
	bob, _ := core.ParseSessionId("bob")
	createdAt, _ := core.NewTimestampMs(1_700_000_000_000)
	deliveredAt, _ := core.NewTimestampMs(1_700_000_001_000)
	archivedID, _ := core.NewMessageId(500)
	status, _ := core.DeliveryStatusFromParts(core.DeliveryStateDelivered, &deliveredAt, nil)
	archivedMsg := core.MessageRecord{
		ID:               archivedID,
		FromSession:      alice,
		ToSession:        bob,
		Body:             "from the archive",
		Metadata:         map[string]string{},
		Status:           status,
		CreatedAt:        createdAt,
		AckState:         core.AckStateFinished,
		DeliveryAttempts: 1,
	}
	writer := archive.NewWriter(archiveDir)
	if _, err := writer.SealMessages([]core.MessageRecord{archivedMsg}); err != nil {
		t.Fatalf("SealMessages: %v", err)
	}

	tieredStore, err := tiered.New(tiered.Options{
		Active:           active,
		ArchiveDir:       archiveDir,
		IncludeInQueries: false, // default false so explicit include_archive=true is tested!
	})
	if err != nil {
		t.Fatalf("tiered.New: %v", err)
	}

	cfg := testAppConfig(t)
	router, _ := newTestRouter(t, tieredStore, cfg, server.RouterOptions{})

	aliceID := "alice"
	rec := doJSONReq(t, router, http.MethodPost, "/sessions/register", protocol.RegisterSessionRequest{
		SessionID: &aliceID,
		Vendor:    "codex",
		Workspace: "/repo",
	}, nil)
	var regEnv query.CommandEnvelope[protocol.RegisterSessionResponse]
	if err := json.Unmarshal(rec.Body.Bytes(), &regEnv); err != nil {
		t.Fatalf("decode register: %v", err)
	}
	headers := map[string]string{
		protocol.HeaderSessionID:     aliceID,
		protocol.HeaderSessionSecret: regEnv.Data.SessionSecret,
	}

	// GET /messages/500 without include_archive -> 404 (IncludeInQueries=false).
	rec = doJSONReq(t, router, http.MethodGet, "/messages/500", nil, headers)
	assertAPIError(t, rec, http.StatusNotFound, "")

	// GET /messages/500?include_archive=true -> 200 OK with archived body!
	rec = doJSONReq(t, router, http.MethodGet, "/messages/500?include_archive=true", nil, headers)
	if rec.Code != http.StatusOK {
		t.Fatalf("GET /messages/500?include_archive=true = %d: %s", rec.Code, rec.Body.String())
	}
	var msgResp protocol.MessageStatusResponse
	if err := json.Unmarshal(rec.Body.Bytes(), &msgResp); err != nil {
		t.Fatalf("decode archived message: %v", err)
	}
	if msgResp.Message.Body != "from the archive" {
		t.Fatalf("archived message body = %q, want %q", msgResp.Message.Body, "from the archive")
	}

	// POST /query without include_archive -> 0 messages.
	rec = doJSONReq(t, router, http.MethodPost, "/query", query.Query{
		View: query.QueryViewMessages,
	}, headers)
	if rec.Code != http.StatusOK {
		t.Fatalf("POST /query = %d: %s", rec.Code, rec.Body.String())
	}
	if strings.Contains(rec.Body.String(), "from the archive") {
		t.Fatalf("expected archive excluded by default, got: %s", rec.Body.String())
	}

	// POST /query with include_archive=true -> returns archived message!
	incArchive := true
	rec = doJSONReq(t, router, http.MethodPost, "/query", query.Query{
		View:           query.QueryViewMessages,
		IncludeArchive: &incArchive,
	}, headers)
	if rec.Code != http.StatusOK {
		t.Fatalf("POST /query include_archive=true = %d: %s", rec.Code, rec.Body.String())
	}
	if !strings.Contains(rec.Body.String(), "from the archive") {
		t.Fatalf("expected archived message in query result, got: %s", rec.Body.String())
	}
}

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

func TestRunDaemonStartupAndGracefulShutdown(t *testing.T) {
	dir := t.TempDir()
	cfg := testAppConfig(t)
	cfg.Storage.BboltPath = filepath.Join(dir, "broker.bbolt")
	cfg.Storage.Archive.Enabled = true
	cfg.Storage.Archive.Dir = filepath.Join(dir, "archive")
	cfg.Storage.Archive.SweepInterval = "1h"

	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("net.Listen: %v", err)
	}

	ctx, cancel := context.WithCancel(context.Background())
	readyCh := make(chan net.Addr, 1)
	errCh := make(chan error, 1)
	go func() {
		errCh <- server.RunDaemonWithOptions(ctx, cfg, server.DaemonOptions{
			Listener: ln,
			OnReady: func(addr net.Addr) {
				readyCh <- addr
			},
		})
	}()

	var addr net.Addr
	select {
	case addr = <-readyCh:
	case err := <-errCh:
		t.Fatalf("RunDaemon exited early: %v", err)
	case <-time.After(5 * time.Second):
		t.Fatalf("timed out waiting for RunDaemon OnReady")
	}

	resp, err := http.Get("http://" + addr.String() + "/healthz")
	if err != nil {
		t.Fatalf("GET /healthz: %v", err)
	}
	_ = resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("GET /healthz status = %d, want 200", resp.StatusCode)
	}

	cancel()
	select {
	case err := <-errCh:
		if err != nil {
			t.Fatalf("RunDaemon returned error on graceful shutdown: %v", err)
		}
	case <-time.After(5 * time.Second):
		t.Fatalf("timed out waiting for RunDaemon shutdown")
	}
}

func TestRunDaemonArchiveSweeper(t *testing.T) {
	dir := t.TempDir()
	bboltPath := filepath.Join(dir, "broker.bbolt")
	archiveDir := filepath.Join(dir, "archive")

	// Seed a bbolt broker database with two sessions and one old terminal message.
	t0, _ := core.NewTimestampMs(1_700_000_000_000)
	t1, _ := core.NewTimestampMs(1_700_000_001_000)
	vendor, _ := core.ParseClientVendor("codex")
	aliceID, _ := core.ParseSessionId("alice")
	bobID, _ := core.ParseSessionId("bob")
	const aliceRawSecret = "alice-secret-value-123456"
	const bobRawSecret = "bob-secret-value-123456"
	aliceSecret, _ := core.ParseSessionSecret(aliceRawSecret)
	bobSecret, _ := core.ParseSessionSecret(bobRawSecret)

	seedStore, err := bbolt.Open(bboltPath, nil)
	if err != nil {
		t.Fatalf("bbolt.Open: %v", err)
	}
	if _, err := seedStore.Register(core.RegisterInput{
		SessionID:       aliceID,
		Vendor:          vendor,
		Workspace:       "/repo",
		Mode:            core.RegisterModeListen,
		GeneratedSecret: aliceSecret,
		Now:             t0,
	}); err != nil {
		t.Fatalf("Register alice: %v", err)
	}
	if _, err := seedStore.Register(core.RegisterInput{
		SessionID:       bobID,
		Vendor:          vendor,
		Workspace:       "/repo",
		Mode:            core.RegisterModeListen,
		GeneratedSecret: bobSecret,
		Now:             t0,
	}); err != nil {
		t.Fatalf("Register bob: %v", err)
	}
	sent, err := seedStore.SendMessage(core.SendMessageInput{
		FromSession: aliceID,
		ToSession:   bobID,
		Body:        "seeded and archived payload",
		Now:         t0,
	})
	if err != nil {
		t.Fatalf("SendMessage: %v", err)
	}
	if _, err := seedStore.DrainUnread(bobID, t1, core.RedeliveryPolicy{}); err != nil {
		t.Fatalf("DrainUnread: %v", err)
	}
	if err := seedStore.Close(); err != nil {
		t.Fatalf("seedStore.Close: %v", err)
	}
	msgID := sent.Message.ID

	// Start daemon 10 days after the message was created so the archive sweeper seals it.
	clk, err := broker.NewManualClockMillis(t0.Int64() + int64(10*24*time.Hour/time.Millisecond))
	if err != nil {
		t.Fatalf("NewManualClockMillis: %v", err)
	}

	cfg := testAppConfig(t)
	cfg.Storage.BboltPath = bboltPath
	cfg.Storage.Archive.Enabled = true
	cfg.Storage.Archive.Dir = archiveDir
	cfg.Storage.Archive.IncludeInQueries = true
	cfg.Storage.Archive.MinAge = "1h"
	cfg.Storage.Archive.MaxAge = "24h"
	cfg.Storage.Archive.SweepInterval = "20ms"
	cfg.Storage.Archive.CompactAfterArchive = true
	cfg.Storage.Archive.CompactMinReclaimRatio = 0.0

	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("net.Listen: %v", err)
	}

	ctx, cancel := context.WithCancel(context.Background())
	readyCh := make(chan net.Addr, 1)
	errCh := make(chan error, 1)
	go func() {
		errCh <- server.RunDaemonWithOptions(ctx, cfg, server.DaemonOptions{
			Listener: ln,
			Clock:    clk,
			OnReady: func(addr net.Addr) {
				readyCh <- addr
			},
		})
	}()

	var addr net.Addr
	select {
	case addr = <-readyCh:
	case err := <-errCh:
		t.Fatalf("RunDaemon exited early: %v", err)
	case <-time.After(5 * time.Second):
		cancel()
		t.Fatalf("timed out waiting for RunDaemon OnReady")
	}
	stopped := false
	defer func() {
		if !stopped {
			cancel()
			if err := <-errCh; err != nil {
				t.Errorf("RunDaemon shutdown: %v", err)
			}
		}
	}()

	// Wait for the background archive-sweeper to seal the terminal message.
	deadline := time.Now().Add(5 * time.Second)
	var archived bool
	for time.Now().Before(deadline) {
		status, inspectErr := archive.InspectStatus(nil, archiveDir)
		if inspectErr == nil && status.ArchivedMessages >= 1 {
			archived = true
			break
		}
		time.Sleep(20 * time.Millisecond)
	}
	if !archived {
		t.Fatalf("timed out waiting for background archive sweeper to seal message")
	}

	// Verify GET /messages/{id} serves the sealed message transparently via TieredStore.
	req, err := http.NewRequest(http.MethodGet, fmt.Sprintf("http://%s/messages/%d", addr.String(), msgID.Int64()), nil)
	if err != nil {
		t.Fatalf("NewRequest: %v", err)
	}
	req.Header.Set(protocol.HeaderSessionID, aliceID.String())
	req.Header.Set(protocol.HeaderSessionSecret, aliceRawSecret)
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatalf("GET /messages/%d: %v", msgID.Int64(), err)
	}
	bodyBytes, _ := io.ReadAll(resp.Body)
	_ = resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("GET /messages/%d status = %d, want 200 (body=%s)", msgID.Int64(), resp.StatusCode, string(bodyBytes))
	}
	if !strings.Contains(string(bodyBytes), "seeded and archived payload") {
		t.Fatalf("expected archived message payload in response, got: %s", string(bodyBytes))
	}

	// Shut down cleanly and verify the archived message was removed from active bbolt.
	cancel()
	select {
	case err := <-errCh:
		stopped = true
		if err != nil {
			t.Fatalf("RunDaemon returned error on graceful shutdown: %v", err)
		}
	case <-time.After(5 * time.Second):
		t.Fatalf("timed out waiting for RunDaemon shutdown")
	}

	reopened, err := bbolt.Open(bboltPath, nil)
	if err != nil {
		t.Fatalf("reopen broker.bbolt: %v", err)
	}
	defer func() { _ = reopened.Close() }()
	if len(reopened.State().Messages) != 0 {
		t.Fatalf("expected 0 active messages in bbolt after sweep, got %d", len(reopened.State().Messages))
	}
}
