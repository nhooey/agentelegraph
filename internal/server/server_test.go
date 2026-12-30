package server_test

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"

	"github.com/nhooey/agentelegraph/internal/broker"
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
