package server

import (
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"mime"
	"net/http"
	"os"
	"strconv"
	"strings"
	"time"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/protocol"
	"github.com/nhooey/agentelegraph/internal/storage"
	"github.com/nhooey/agentelegraph/internal/version"
)

// DefaultVersion is the version reported by /healthz and MCP ServerInfo when unset.
var DefaultVersion = version.Version

const (
	// DefaultSSEKeepAlive is the interval between SSE comment keep-alive frames (`:\n\n`)
	// on both GET /mcp and long-running POST /mcp streams.
	DefaultSSEKeepAlive = 15 * time.Second

	// DefaultSSEDropGraceWindow is the grace window after the last GET /mcp SSE stream
	// for an Mcp-Session-Id drops before retiring its ClaudeMcpChannel push subscriber.
	DefaultSSEDropGraceWindow = 500 * time.Millisecond

	// ShutdownWaiterDrainTimeout is the maximum time graceful shutdown waits for drained
	// wait responses to flush before closing remaining MCP SSE streams.
	ShutdownWaiterDrainTimeout = 200 * time.Millisecond
)

// RouterOptions configures optional overrides for NewRouter.
type RouterOptions struct {
	Version            string
	SSEKeepAlive       *time.Duration
	SSEDropGraceWindow *time.Duration
	AdminToken         *core.SessionSecret
	ResolveAdminToken  bool
	ExtraAllowedHosts  []string
	Logger             *slog.Logger
}

// Router wraps the stdlib net/http handler and McpSessionManager lifecycle.
type Router struct {
	handler    http.Handler
	mcpManager *McpSessionManager
}

// ServeHTTP implements http.Handler.
func (r *Router) ServeHTTP(w http.ResponseWriter, req *http.Request) {
	r.handler.ServeHTTP(w, req)
}

// MCPManager returns the underlying McpSessionManager.
func (r *Router) MCPManager() *McpSessionManager {
	return r.mcpManager
}

// Close terminates all active MCP sessions and cleans up background timers.
func (r *Router) Close() {
	if r.mcpManager != nil {
		r.mcpManager.CloseAll()
	}
}

// NewRouter mounts all nine local REST endpoints and Streamable HTTP MCP at cfg.Server.MCPPath
// on Go stdlib net/http.ServeMux with 512 KiB body limits and fail-closed Host/Origin security.
func NewRouter(svc *broker.BrokerService, cfg config.AppConfig, opts RouterOptions) *Router {
	ver := opts.Version
	if ver == "" {
		ver = DefaultVersion
	}
	sseKeepAlive := DefaultSSEKeepAlive
	if opts.SSEKeepAlive != nil {
		sseKeepAlive = *opts.SSEKeepAlive
	}
	sseGrace := DefaultSSEDropGraceWindow
	if opts.SSEDropGraceWindow != nil {
		sseGrace = *opts.SSEDropGraceWindow
	}
	logger := opts.Logger
	if logger == nil {
		logger = slog.Default()
	}

	adminToken := opts.AdminToken
	if adminToken == nil && opts.ResolveAdminToken {
		homeDir, _ := os.UserHomeDir()
		resolved, err := ResolveAdminToken(cfg.Server, homeDir)
		if err != nil {
			logger.Warn(
				"failed to resolve server admin token; POST /waiters/cancel with all: true remains disabled",
				"error", err,
			)
		} else {
			adminToken = resolved
		}
	}

	mcpManager := NewMcpSessionManager(svc, McpSessionManagerOptions{
		Version:            ver,
		SSEKeepAlive:       sseKeepAlive,
		SSEDropGraceWindow: sseGrace,
		Logger:             logger,
	})

	h := &httpHandlers{
		broker:     svc,
		adminToken: adminToken,
		version:    ver,
	}

	mux := http.NewServeMux()
	mux.HandleFunc("GET /healthz", h.handleHealthz)
	mux.HandleFunc("GET /federation/status", h.handleFederationStatus)
	mux.HandleFunc("POST /query", h.handleQuery)
	mux.HandleFunc("POST /sessions/register", h.handleRegisterSession)
	mux.HandleFunc("GET /messages/{id}", h.handleGetMessage)
	mux.HandleFunc("POST /messages/{id}/status", h.handleUpdateMessageStatus)
	mux.HandleFunc("POST /messages/send", h.handleSendMessage)
	mux.HandleFunc("POST /messages/wait", h.handleWaitForMessage)
	mux.HandleFunc("POST /messages/revoke", h.handleRevokeMessage)
	mux.HandleFunc("POST /waiters/cancel", h.handleCancelWaiters)

	mcpPath := strings.TrimSpace(cfg.Server.MCPPath)
	if mcpPath == "" {
		mcpPath = "/mcp"
	}
	if !strings.HasPrefix(mcpPath, "/") {
		mcpPath = "/" + mcpPath
	}
	mux.Handle(mcpPath, mcpManager)
	if !strings.HasSuffix(mcpPath, "/") {
		mux.Handle(mcpPath+"/", mcpManager)
	}

	allowedHosts := BuildAllowedHosts(cfg.Server)
	for _, extra := range opts.ExtraAllowedHosts {
		allowedHosts = appendUniqueHost(allowedHosts, extra)
	}
	wrapped := SecurityMiddleware(
		allowedHosts,
		cfg.Server.AllowedOrigins,
		BodyLimitMiddleware(MaxHTTPBodyBytes, mux),
	)

	return &Router{
		handler:    wrapped,
		mcpManager: mcpManager,
	}
}

type httpHandlers struct {
	broker     *broker.BrokerService
	adminToken *core.SessionSecret
	version    string
}

func (h *httpHandlers) handleHealthz(w http.ResponseWriter, _ *http.Request) {
	if h.broker.IsShuttingDown() {
		writeJSON(w, http.StatusServiceUnavailable, protocol.NewHealthResponseDegraded("broker shutting down"))
		return
	}
	metrics, err := h.broker.HealthMetrics()
	if err != nil {
		writeJSON(w, http.StatusServiceUnavailable, protocol.NewHealthResponseDegraded(err.Error()))
		return
	}
	writeJSON(w, http.StatusOK, protocol.NewHealthResponseOK(
		h.version,
		metrics.ActiveSessions,
		metrics.PendingMessages,
		metrics.ChannelSubscribers,
		metrics.MCPToolsListedCount,
	))
}

func (h *httpHandlers) handleFederationStatus(w http.ResponseWriter, _ *http.Request) {
	writeJSON(w, http.StatusOK, h.broker.FederationStatus())
}

func decodeJSONBody(w http.ResponseWriter, r *http.Request, dst any) bool {
	ct := r.Header.Get("Content-Type")
	mediaType, _, err := mime.ParseMediaType(ct)
	if err != nil || !strings.EqualFold(mediaType, "application/json") {
		writeAPIError(w, http.StatusUnsupportedMediaType, "missing or invalid Content-Type header; expected application/json")
		return false
	}

	body, err := io.ReadAll(r.Body)
	if err != nil {
		var mbe *http.MaxBytesError
		if errors.As(err, &mbe) {
			writeAPIError(w, http.StatusRequestEntityTooLarge, fmt.Sprintf("request body exceeds %d bytes", mbe.Limit))
			return false
		}
		writeAPIError(w, http.StatusBadRequest, fmt.Sprintf("failed to read request body: %v", err))
		return false
	}
	if err := json.Unmarshal(body, dst); err != nil {
		writeAPIError(w, http.StatusBadRequest, fmt.Sprintf("invalid request body: %v", err))
		return false
	}
	return true
}

func hasNonEmptySecret(secret *string) bool {
	return secret != nil && strings.TrimSpace(*secret) != ""
}

func queryContainsForbiddenSecretParam(rawQuery string) bool {
	if rawQuery == "" {
		return false
	}
	for _, pair := range strings.Split(rawQuery, "&") {
		key, _, _ := strings.Cut(pair, "=")
		if strings.EqualFold(key, "session_secret") || strings.EqualFold(key, "secret") {
			return true
		}
	}
	return false
}

func extractAuthHeader(headers http.Header, name string) (string, bool) {
	val := strings.TrimSpace(headers.Get(name))
	if val == "" {
		return "", false
	}
	return val, true
}

func extractHeaderAuth(w http.ResponseWriter, r *http.Request, required bool) (sessionID string, sessionSecret string, hasAuth bool, ok bool) {
	sid, hasID := extractAuthHeader(r.Header, protocol.HeaderSessionID)
	sec, hasSec := extractAuthHeader(r.Header, protocol.HeaderSessionSecret)

	switch {
	case hasID && hasSec:
		hasAuth = true
		sessionID = sid
		sessionSecret = sec
	case hasID && !hasSec:
		writeAPIError(w, http.StatusUnauthorized, "missing required X-Agentelegraph-Session-Secret header")
		return "", "", false, false
	case !hasID && hasSec:
		writeAPIError(w, http.StatusUnauthorized, "missing required X-Agentelegraph-Session-Id header")
		return "", "", false, false
	case !hasID && !hasSec && required:
		writeAPIError(w, http.StatusUnauthorized, "missing required X-Agentelegraph-Session-Id header")
		return "", "", false, false
	}

	if queryContainsForbiddenSecretParam(r.URL.RawQuery) {
		writeAPIError(w, http.StatusBadRequest, "session secrets must be passed via the X-Agentelegraph-Session-Secret header, never in query parameters")
		return "", "", false, false
	}
	return sessionID, sessionSecret, hasAuth, true
}

func parseIncludeArchiveQueryParam(r *http.Request) (*bool, error) {
	vals, present := r.URL.Query()["include_archive"]
	if !present || len(vals) == 0 {
		return nil, nil
	}
	raw := strings.TrimSpace(vals[0])
	if raw == "" {
		return nil, nil
	}
	parsed, err := strconv.ParseBool(raw)
	if err != nil {
		return nil, fmt.Errorf("invalid include_archive query parameter %q: expected true or false", vals[0])
	}
	return &parsed, nil
}

func parseMessageIDPath(rawID string) (int64, error) {
	id, err := strconv.ParseInt(strings.TrimSpace(rawID), 10, 64)
	if err != nil {
		return 0, fmt.Errorf("invalid message_id path segment: %q", rawID)
	}
	return id, nil
}

func (h *httpHandlers) handleRegisterSession(w http.ResponseWriter, r *http.Request) {
	var params protocol.RegisterSessionRequest
	if !decodeJSONBody(w, r, &params) {
		return
	}
	providedSecret := hasNonEmptySecret(params.SessionSecret)
	resp, err := h.broker.RegisterWithAwarenessMode(r.Context(), params, nil, nil, nil, false)
	if err != nil {
		writeAPIError(w, registerErrorStatus(err, providedSecret), err.Error())
		return
	}
	writeJSON(w, http.StatusOK, resp)
}

func (h *httpHandlers) handleQuery(w http.ResponseWriter, r *http.Request) {
	var q query.Query
	if !decodeJSONBody(w, r, &q) {
		return
	}
	requiresAuth := q.EffectiveIncludeBody()
	sessionID, sessionSecret, hasAuth, ok := extractHeaderAuth(w, r, requiresAuth)
	if !ok {
		return
	}

	var caller *core.SessionId
	if hasAuth {
		resolved, err := h.broker.ResolveAuthorizedSession(nil, &sessionID, &sessionSecret)
		if err != nil {
			writeAPIError(w, messageErrorStatus(err, true), err.Error())
			return
		}
		caller = &resolved
	}

	envelope, err := h.broker.Query(r.Context(), q, caller)
	if err != nil {
		writeAPIError(w, messageErrorStatus(err, hasAuth), err.Error())
		return
	}
	writeJSON(w, http.StatusOK, envelope)
}

func (h *httpHandlers) handleGetMessage(w http.ResponseWriter, r *http.Request) {
	sessionID, sessionSecret, _, ok := extractHeaderAuth(w, r, true)
	if !ok {
		return
	}
	messageID, err := parseMessageIDPath(r.PathValue("id"))
	if err != nil {
		writeAPIError(w, http.StatusBadRequest, err.Error())
		return
	}
	includeArchive, err := parseIncludeArchiveQueryParam(r)
	if err != nil {
		writeAPIError(w, http.StatusBadRequest, err.Error())
		return
	}

	resp, err := h.broker.GetMessageWithArchive(&sessionID, &sessionSecret, messageID, nil, includeArchive)
	if err != nil {
		writeAPIError(w, messageErrorStatus(err, true), err.Error())
		return
	}
	writeJSON(w, http.StatusOK, resp)
}

func (h *httpHandlers) handleUpdateMessageStatus(w http.ResponseWriter, r *http.Request) {
	messageID, err := parseMessageIDPath(r.PathValue("id"))
	if err != nil {
		writeAPIError(w, http.StatusBadRequest, err.Error())
		return
	}
	var req protocol.UpdateMessageStatusRequest
	if !decodeJSONBody(w, r, &req) {
		return
	}

	sessionID := req.SessionID
	if sessionID == nil {
		if hdrID, ok := extractAuthHeader(r.Header, protocol.HeaderSessionID); ok {
			sessionID = &hdrID
		}
	}
	sessionSecret := req.SessionSecret
	if sessionSecret == nil {
		if hdrSec, ok := extractAuthHeader(r.Header, protocol.HeaderSessionSecret); ok {
			sessionSecret = &hdrSec
		}
	}
	providedSecret := hasNonEmptySecret(sessionSecret)

	params := broker.AckMessageParams{
		MessageID:     messageID,
		Status:        req.Status,
		Note:          req.Note,
		SessionID:     sessionID,
		SessionSecret: sessionSecret,
	}
	resp, err := h.broker.Ack(r.Context(), params, nil)
	if err != nil {
		writeAPIError(w, messageErrorStatus(err, providedSecret), err.Error())
		return
	}
	writeJSON(w, http.StatusOK, resp)
}

func (h *httpHandlers) handleSendMessage(w http.ResponseWriter, r *http.Request) {
	var params protocol.SendMessageRequest
	if !decodeJSONBody(w, r, &params) {
		return
	}
	providedSecret := hasNonEmptySecret(params.SessionSecret)
	resp, err := h.broker.SendHTTP(r.Context(), params)
	if err != nil {
		writeAPIError(w, messageErrorStatus(err, providedSecret), err.Error())
		return
	}
	writeJSON(w, http.StatusOK, resp)
}

func (h *httpHandlers) handleWaitForMessage(w http.ResponseWriter, r *http.Request) {
	var params protocol.WaitForMessageRequest
	if !decodeJSONBody(w, r, &params) {
		return
	}
	providedSecret := hasNonEmptySecret(params.SessionSecret)
	_, resp, err := h.broker.WaitHTTP(r.Context(), params)
	if err != nil {
		writeAPIError(w, messageErrorStatus(err, providedSecret), err.Error())
		return
	}
	writeJSON(w, http.StatusOK, resp)
}

func (h *httpHandlers) handleRevokeMessage(w http.ResponseWriter, r *http.Request) {
	var params protocol.RevokeMessageRequest
	if !decodeJSONBody(w, r, &params) {
		return
	}
	providedSecret := hasNonEmptySecret(params.SessionSecret)
	resp, err := h.broker.Revoke(r.Context(), params, nil)
	if err != nil {
		writeAPIError(w, messageErrorStatus(err, providedSecret), err.Error())
		return
	}
	writeJSON(w, http.StatusOK, resp)
}

func extractAdminTokenHeader(headers http.Header) (string, bool) {
	if token, ok := extractAuthHeader(headers, protocol.HeaderAdminToken); ok {
		return token, true
	}
	rawAuth := strings.TrimSpace(headers.Get("Authorization"))
	if rawAuth == "" {
		return "", false
	}
	scheme, rest, ok := strings.Cut(rawAuth, " ")
	if !ok || !strings.EqualFold(scheme, "bearer") {
		return "", false
	}
	token := strings.TrimSpace(rest)
	if token == "" {
		return "", false
	}
	return token, true
}

func (h *httpHandlers) handleCancelWaiters(w http.ResponseWriter, r *http.Request) {
	var req protocol.CancelWaitersRequest
	if !decodeJSONBody(w, r, &req) {
		return
	}

	hdrID, hasHdrID := extractAuthHeader(r.Header, protocol.HeaderSessionID)
	hdrSec, hasHdrSec := extractAuthHeader(r.Header, protocol.HeaderSessionSecret)

	if req.SessionID != nil && hasHdrID && strings.TrimSpace(*req.SessionID) != hdrID {
		writeAPIError(w, http.StatusBadRequest, "conflicting session_id between request body and X-Agentelegraph-Session-Id header")
		return
	}
	if req.SessionID == nil && (req.All == nil || !*req.All) && hasHdrID {
		req.SessionID = &hdrID
	}

	sessionSecret := req.SessionSecret
	if sessionSecret == nil && hasHdrSec {
		sessionSecret = &hdrSec
	}
	providedSecret := hasNonEmptySecret(sessionSecret)
	cleanExit := req.CleanExit

	target, err := req.IntoTarget()
	if err != nil {
		writeAPIError(w, http.StatusBadRequest, err.Error())
		return
	}

	var cancelled int
	switch target.Kind {
	case protocol.CancelTargetSession:
		wasCancelled, err := h.broker.CancelWaiterAuthorized(r.Context(), target.SessionID, sessionSecret, cleanExit)
		if err != nil {
			writeAPIError(w, messageErrorStatus(err, providedSecret), err.Error())
			return
		}
		if wasCancelled {
			cancelled = 1
		}
	case protocol.CancelTargetAll:
		if h.adminToken == nil {
			writeAPIError(w, http.StatusForbidden, "cancelling all waiters is disabled; configure server.admin_token_env or server.admin_token_file to enable it")
			return
		}
		rawToken, ok := extractAdminTokenHeader(r.Header)
		if !ok {
			writeAPIError(w, http.StatusUnauthorized, "missing required admin token (X-Agentelegraph-Admin-Token header) for all: true")
			return
		}
		parsedToken, parseErr := core.ParseSessionSecret(rawToken)
		if parseErr != nil || !parsedToken.ConstantTimeEqual(*h.adminToken) {
			writeAPIError(w, http.StatusForbidden, "invalid admin token")
			return
		}
		cancelled = h.broker.CancelAllWaiters()
	}

	writeJSON(w, http.StatusOK, protocol.CancelWaitersResponse{Cancelled: cancelled})
}

func messageDomainErrorStatus(de *core.DomainError, providedSecret bool) int {
	switch de.Code {
	case core.ErrCodeUnauthorizedSession:
		if providedSecret {
			return http.StatusForbidden
		}
		return http.StatusUnauthorized
	case core.ErrCodePolicyDenied, core.ErrCodeUnauthorizedAck:
		return http.StatusForbidden
	case core.ErrCodeUnknownTargetSession, core.ErrCodeUnknownMessage:
		return http.StatusNotFound
	case core.ErrCodeMessageNotRevocable,
		core.ErrCodeIdempotencyConflict,
		core.ErrCodeInvalidAckTransition,
		core.ErrCodeArchivedReadOnly:
		return http.StatusConflict
	default:
		return http.StatusBadRequest
	}
}

func messageErrorStatus(err error, providedSecret bool) int {
	var be *broker.BrokerError
	if errors.As(err, &be) {
		switch be.Kind {
		case broker.ErrKindSessionNotBound:
			return http.StatusUnauthorized
		case broker.ErrKindForbiddenBodyScope:
			return http.StatusForbidden
		case broker.ErrKindUnknownTargetSession:
			return http.StatusNotFound
		case broker.ErrKindInvalidTimeout,
			broker.ErrKindInvalidSendTarget,
			broker.ErrKindRecipientCountGuard,
			broker.ErrKindInvalidWaitReply,
			broker.ErrKindFederationDisabled,
			broker.ErrKindQuery:
			return http.StatusBadRequest
		}
	}

	var de *core.DomainError
	if errors.As(err, &de) {
		return messageDomainErrorStatus(de, providedSecret)
	}

	var qe *query.QueryError
	if errors.As(err, &qe) {
		switch qe.Code {
		case query.ErrCodeSessionNotBound:
			return http.StatusUnauthorized
		case query.ErrCodeUnauthorizedMessageScope:
			return http.StatusForbidden
		default:
			return http.StatusBadRequest
		}
	}

	var se *storage.StorageError
	if errors.As(err, &se) {
		if se.Kind == storage.ErrKindUnsupported {
			return http.StatusNotImplemented
		}
		return http.StatusServiceUnavailable
	}

	return http.StatusServiceUnavailable
}

func registerErrorStatus(err error, providedSecret bool) int {
	var de *core.DomainError
	if errors.As(err, &de) {
		if de.Code == core.ErrCodeUnauthorizedSession {
			if providedSecret {
				return http.StatusForbidden
			}
			return http.StatusConflict
		}
		return http.StatusBadRequest
	}
	return messageErrorStatus(err, providedSecret)
}
