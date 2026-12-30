package server

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"mime"
	"net/http"
	"net/http/httptest"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/google/uuid"
	"github.com/modelcontextprotocol/go-sdk/jsonrpc"
	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/channels"
	"github.com/nhooey/agentelegraph/internal/protocol"
)

// McpSessionManagerOptions configures McpSessionManager.
type McpSessionManagerOptions struct {
	Version            string
	SSEKeepAlive       time.Duration
	SSEDropGraceWindow time.Duration
	Logger             *slog.Logger
}

// internalPostStreamTokenHeader correlates an in-flight POST /mcp request with its
// sseKeepAliveResponseWriter when go-sdk dispatches the decoded JSON-RPC call over conn.Read.
const internalPostStreamTokenHeader = "X-Agentelegraph-Internal-Post-Token"

// notifyingTransport wraps mcp.StreamableServerTransport to retain the connected
// mcp.Connection so custom server-to-client notifications (e.g. notifications/claude/channel)
// can be delivered over the session's standalone GET /mcp SSE stream, and to flush
// POST /mcp SSE headers and start keep-alives as soon as go-sdk dispatches a JSON-RPC call.
type notifyingTransport struct {
	*mcp.StreamableServerTransport

	mu   sync.RWMutex
	conn mcp.Connection

	postMu      sync.Mutex
	nextPostID  atomic.Uint64
	postWriters map[string]*sseKeepAliveResponseWriter
}

type postSSECommitConn struct {
	mcp.Connection
	transport *notifyingTransport
}

func (c *postSSECommitConn) Read(ctx context.Context) (jsonrpc.Message, error) {
	msg, err := c.Connection.Read(ctx)
	if err != nil {
		return nil, err
	}
	// StreamableServerTransport.servePOST sets all response headers (Content-Type,
	// Connection, X-Accel-Buffering) and completes request/duplicate-ID validation before
	// publishing to c.incoming, so Read observes a strict happens-before point where it
	// is safe to commit HTTP 200 OK and start SSE keep-alives for potentially long-lived
	// calls (such as wait or send with wait_reply_seconds). Skip initialize so any
	// protocol-version error override from the SDK can still set its own HTTP status.
	if jreq, ok := msg.(*jsonrpc.Request); ok && jreq.IsCall() && jreq.Method != "initialize" {
		if extra, ok := jreq.Extra.(*mcp.RequestExtra); ok && extra != nil && extra.Header != nil {
			if token := extra.Header.Get(internalPostStreamTokenHeader); token != "" {
				c.transport.commitPostSSE(token)
			}
		}
	}
	return msg, nil
}

func (t *notifyingTransport) Connect(ctx context.Context) (mcp.Connection, error) {
	conn, err := t.StreamableServerTransport.Connect(ctx)
	if err != nil {
		return nil, err
	}
	wrapped := &postSSECommitConn{
		Connection: conn,
		transport:  t,
	}
	t.mu.Lock()
	t.conn = wrapped
	t.mu.Unlock()
	return wrapped, nil
}

func (t *notifyingTransport) servePOSTWithKeepAlive(w http.ResponseWriter, r *http.Request, interval time.Duration) {
	kw := newSSEKeepAliveResponseWriter(w, interval)
	defer kw.stop()

	token := strconv.FormatUint(t.nextPostID.Add(1), 10)
	t.postMu.Lock()
	if t.postWriters == nil {
		t.postWriters = make(map[string]*sseKeepAliveResponseWriter)
	}
	t.postWriters[token] = kw
	t.postMu.Unlock()
	defer func() {
		t.postMu.Lock()
		delete(t.postWriters, token)
		t.postMu.Unlock()
	}()

	cloned := r.Clone(r.Context())
	cloned.Header.Set(internalPostStreamTokenHeader, token)
	t.ServeHTTP(kw, cloned)
}

func (t *notifyingTransport) commitPostSSE(token string) {
	t.postMu.Lock()
	kw := t.postWriters[token]
	t.postMu.Unlock()
	if kw != nil {
		kw.commitSSE()
	}
}

func (t *notifyingTransport) SendNotification(_ context.Context, notification channels.MCPNotification) error {
	t.mu.RLock()
	conn := t.conn
	t.mu.RUnlock()
	if conn == nil {
		return errors.New("MCP transport connection is not established")
	}
	paramsBytes, err := json.Marshal(notification.Params)
	if err != nil {
		return fmt.Errorf("marshal MCP notification params: %w", err)
	}
	msg := &jsonrpc.Request{
		Method: notification.Method,
		Params: json.RawMessage(paramsBytes),
	}
	// Detached context routes custom notifications directly to the standalone GET /mcp SSE stream.
	return conn.Write(context.Background(), msg)
}

type managedMCPSession struct {
	id        string
	server    *mcp.Server
	session   *mcp.ServerSession
	transport *notifyingTransport
	handler   *brokerMCPHandler
}

// mcpStreamTracker tracks active GET /mcp SSE streams per Mcp-Session-Id and delays
// ClaudeMcpChannel retirement by graceWindow to absorb transient reconnects.
type mcpStreamTracker struct {
	mu          sync.Mutex
	entries     map[string]*mcpStreamEntry
	graceWindow time.Duration
	logger      *slog.Logger
}

type mcpStreamEntry struct {
	activeStreams  int
	nextCleanupID  uint64
	pendingCleanup *time.Timer
	pendingID      uint64
}

func newMCPStreamTracker(graceWindow time.Duration, logger *slog.Logger) *mcpStreamTracker {
	if logger == nil {
		logger = slog.Default()
	}
	return &mcpStreamTracker{
		entries:     make(map[string]*mcpStreamEntry),
		graceWindow: graceWindow,
		logger:      logger,
	}
}

func (t *mcpStreamTracker) onGetOpen(mcpSessionID string) {
	t.mu.Lock()
	defer t.mu.Unlock()
	entry, ok := t.entries[mcpSessionID]
	if !ok {
		entry = &mcpStreamEntry{}
		t.entries[mcpSessionID] = entry
	}
	entry.activeStreams++
	if entry.pendingCleanup != nil {
		entry.pendingCleanup.Stop()
		entry.pendingCleanup = nil
	}
}

func (t *mcpStreamTracker) onGetDrop(mcpSessionID string, svc *broker.BrokerService) {
	t.mu.Lock()
	entry, ok := t.entries[mcpSessionID]
	if !ok {
		t.mu.Unlock()
		return
	}
	if entry.activeStreams > 0 {
		entry.activeStreams--
	}
	if entry.activeStreams > 0 {
		t.mu.Unlock()
		return
	}
	if entry.pendingCleanup != nil {
		entry.pendingCleanup.Stop()
	}
	entry.nextCleanupID++
	cleanupID := entry.nextCleanupID
	entry.pendingID = cleanupID
	entry.pendingCleanup = time.AfterFunc(t.graceWindow, func() {
		if t.takeIfIdle(mcpSessionID, cleanupID) {
			removed := svc.UnregisterClaudeChannelByMCPSession(mcpSessionID)
			if len(removed) > 0 {
				t.logger.Debug(
					"retired disconnected Claude MCP push channel after grace window",
					"mcp_session_id", mcpSessionID,
					"sessions_count", len(removed),
				)
			}
		}
	})
	t.mu.Unlock()
}

func (t *mcpStreamTracker) takeIfIdle(mcpSessionID string, cleanupID uint64) bool {
	t.mu.Lock()
	defer t.mu.Unlock()
	entry, ok := t.entries[mcpSessionID]
	if !ok || entry.activeStreams > 0 || entry.pendingID != cleanupID {
		return false
	}
	delete(t.entries, mcpSessionID)
	return true
}

func (t *mcpStreamTracker) cancelCleanup(mcpSessionID string) {
	t.mu.Lock()
	defer t.mu.Unlock()
	if entry, ok := t.entries[mcpSessionID]; ok {
		if entry.pendingCleanup != nil {
			entry.pendingCleanup.Stop()
		}
		delete(t.entries, mcpSessionID)
	}
}

func (t *mcpStreamTracker) stopAll() {
	t.mu.Lock()
	defer t.mu.Unlock()
	for id, entry := range t.entries {
		if entry.pendingCleanup != nil {
			entry.pendingCleanup.Stop()
		}
		delete(t.entries, id)
	}
}

// sseKeepAliveResponseWriter wraps an http.ResponseWriter to emit SSE comment keep-alive
// frames (`:\n\n`) whenever a text/event-stream response is idle for interval.
type sseKeepAliveResponseWriter struct {
	w        http.ResponseWriter
	interval time.Duration

	mu          sync.Mutex
	wroteHeader bool
	isSSE       bool
	lastWrite   time.Time
	stopCh      chan struct{}
	doneCh      chan struct{}
	stopped     bool
}

func newSSEKeepAliveResponseWriter(w http.ResponseWriter, interval time.Duration) *sseKeepAliveResponseWriter {
	return &sseKeepAliveResponseWriter{
		w:        w,
		interval: interval,
	}
}

func (k *sseKeepAliveResponseWriter) Header() http.Header {
	return k.w.Header()
}

func (k *sseKeepAliveResponseWriter) WriteHeader(statusCode int) {
	k.mu.Lock()
	defer k.mu.Unlock()
	if k.wroteHeader {
		return
	}
	k.writeHeaderLocked(statusCode)
}

func (k *sseKeepAliveResponseWriter) commitSSE() {
	k.mu.Lock()
	defer k.mu.Unlock()
	if k.stopped || k.wroteHeader {
		return
	}
	if !isEventStreamContentType(k.w.Header().Get("Content-Type")) {
		return
	}
	k.writeHeaderLocked(http.StatusOK)
}

func (k *sseKeepAliveResponseWriter) writeHeaderLocked(statusCode int) {
	k.wroteHeader = true
	k.lastWrite = time.Now()
	k.w.WriteHeader(statusCode)
	if isEventStreamContentType(k.w.Header().Get("Content-Type")) && statusCode >= 200 && statusCode < 300 {
		k.isSSE = true
		if flusher, ok := k.w.(http.Flusher); ok {
			flusher.Flush()
		}
		if k.interval > 0 {
			k.startKeepAliveLocked()
		}
	}
}

func (k *sseKeepAliveResponseWriter) Write(p []byte) (int, error) {
	k.mu.Lock()
	defer k.mu.Unlock()
	if !k.wroteHeader {
		k.wroteHeader = true
		if k.interval > 0 && isEventStreamContentType(k.w.Header().Get("Content-Type")) {
			k.isSSE = true
			k.startKeepAliveLocked()
		}
	}
	n, err := k.w.Write(p)
	k.lastWrite = time.Now()
	return n, err
}

func (k *sseKeepAliveResponseWriter) Flush() {
	k.mu.Lock()
	defer k.mu.Unlock()
	if flusher, ok := k.w.(http.Flusher); ok {
		flusher.Flush()
	}
}

func (k *sseKeepAliveResponseWriter) startKeepAliveLocked() {
	if k.stopped || k.stopCh != nil {
		return
	}
	stopCh := make(chan struct{})
	doneCh := make(chan struct{})
	k.stopCh = stopCh
	k.doneCh = doneCh

	go func() {
		defer close(doneCh)
		ticker := time.NewTicker(k.interval)
		defer ticker.Stop()
		for {
			select {
			case <-stopCh:
				return
			case <-ticker.C:
				k.mu.Lock()
				if k.stopped {
					k.mu.Unlock()
					return
				}
				if time.Since(k.lastWrite) >= k.interval {
					_, err := k.w.Write([]byte(":\n\n"))
					if err != nil {
						k.mu.Unlock()
						return
					}
					if flusher, ok := k.w.(http.Flusher); ok {
						flusher.Flush()
					}
					k.lastWrite = time.Now()
				}
				k.mu.Unlock()
			}
		}
	}()
}

func (k *sseKeepAliveResponseWriter) stop() {
	k.mu.Lock()
	k.stopped = true
	stopCh := k.stopCh
	doneCh := k.doneCh
	k.stopCh = nil
	k.doneCh = nil
	k.mu.Unlock()

	if stopCh != nil {
		close(stopCh)
	}
	if doneCh != nil {
		<-doneCh
	}
}

func isEventStreamContentType(raw string) bool {
	if raw == "" {
		return false
	}
	mediaType, _, err := mime.ParseMediaType(raw)
	if err != nil {
		return strings.HasPrefix(strings.ToLower(strings.TrimSpace(raw)), "text/event-stream")
	}
	return strings.EqualFold(mediaType, "text/event-stream")
}

// McpSessionManager wraps github.com/modelcontextprotocol/go-sdk's StreamableServerTransport
// and (*mcp.Server).Connect with a thin BrokerStore-backed persistence layer over mcp_sessions.
//
// Post-restart sessions are transparently re-hydrated by synthetically replaying persisted
// initialize_params_json through initialize + notifications/initialized before forwarding
// client traffic, preserving session_epoch ownership and zero idle eviction for parked waiters.
type McpSessionManager struct {
	broker        *broker.BrokerService
	version       string
	sseKeepAlive  time.Duration
	logger        *slog.Logger
	cancellations *mcpSessionCancellations
	streams       *mcpStreamTracker

	ctx    context.Context
	cancel context.CancelFunc

	mu        sync.Mutex
	sessions  map[string]*managedMCPSession
	restoring map[string]chan struct{}
	closed    bool
}

// NewMcpSessionManager creates a stateful Streamable HTTP MCP session manager backed by svc.
func NewMcpSessionManager(svc *broker.BrokerService, opts McpSessionManagerOptions) *McpSessionManager {
	version := opts.Version
	if version == "" {
		version = DefaultVersion
	}
	grace := opts.SSEDropGraceWindow
	if grace == 0 {
		grace = DefaultSSEDropGraceWindow
	}
	logger := opts.Logger
	if logger == nil {
		logger = slog.Default()
	}
	ctx, cancel := context.WithCancel(context.Background())
	return &McpSessionManager{
		broker:        svc,
		version:       version,
		sseKeepAlive:  opts.SSEKeepAlive,
		logger:        logger,
		cancellations: newMCPSessionCancellations(),
		streams:       newMCPStreamTracker(grace, logger),
		ctx:           ctx,
		cancel:        cancel,
		sessions:      make(map[string]*managedMCPSession),
		restoring:     make(map[string]chan struct{}),
	}
}

// CloseAll closes all active MCP server sessions and cancels pending cleanup timers.
func (m *McpSessionManager) CloseAll() {
	m.mu.Lock()
	if m.closed {
		m.mu.Unlock()
		return
	}
	m.closed = true
	active := make([]*managedMCPSession, 0, len(m.sessions))
	for id, sess := range m.sessions {
		active = append(active, sess)
		delete(m.sessions, id)
	}
	m.mu.Unlock()

	m.streams.stopAll()
	m.cancel()
	for _, sess := range active {
		m.cancellations.cancelSession(sess.id)
		_ = sess.session.Close()
	}
}

// ServeHTTP dispatches Streamable HTTP MCP GET, POST, and DELETE requests.
func (m *McpSessionManager) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	switch r.Method {
	case http.MethodGet:
		m.serveGET(w, r)
	case http.MethodPost:
		m.servePOST(w, r)
	case http.MethodDelete:
		m.serveDELETE(w, r)
	default:
		w.Header().Set("Allow", "GET, POST, DELETE")
		http.Error(w, "Method Not Allowed", http.StatusMethodNotAllowed)
	}
}

func acceptsMediaTypes(values []string) (jsonOK, streamOK bool) {
	for _, val := range values {
		for _, part := range strings.Split(val, ",") {
			base, _, _ := strings.Cut(strings.TrimSpace(part), ";")
			switch strings.ToLower(strings.TrimSpace(base)) {
			case "application/json", "application/*":
				jsonOK = true
			case "text/event-stream", "text/*":
				streamOK = true
			case "*/*":
				jsonOK = true
				streamOK = true
			}
		}
	}
	return jsonOK, streamOK
}

func parseInternalRebindHeader(headers http.Header) bool {
	raw := strings.TrimSpace(headers.Get(protocol.HeaderInternalRebind))
	return raw == "1" || strings.EqualFold(raw, "true")
}

func (m *McpSessionManager) createSession(sessionID string, persistOnInit bool) (*managedMCPSession, error) {
	transport := &notifyingTransport{
		StreamableServerTransport: &mcp.StreamableServerTransport{
			SessionID: sessionID,
		},
	}
	srv, handler := newBrokerMCPServer(
		m.broker,
		sessionID,
		m.version,
		transport,
		m.cancellations,
		persistOnInit,
		m.logger,
	)
	session, err := srv.Connect(m.ctx, transport, nil)
	if err != nil {
		return nil, fmt.Errorf("connect MCP session %q: %w", sessionID, err)
	}
	return &managedMCPSession{
		id:        sessionID,
		server:    srv,
		session:   session,
		transport: transport,
		handler:   handler,
	}, nil
}

// lookupOrRestore returns the active in-memory session for sessionID, or transparently
// re-hydrates a persisted post-restart session from BrokerStore by synthetically replaying
// persisted initialize_params_json through initialize + notifications/initialized.
func (m *McpSessionManager) lookupOrRestore(sessionID string) (*managedMCPSession, bool, error) {
	for {
		m.mu.Lock()
		if m.closed {
			m.mu.Unlock()
			return nil, false, errors.New("MCP session manager is closed")
		}
		if sess, ok := m.sessions[sessionID]; ok {
			m.mu.Unlock()
			return sess, true, nil
		}
		if waitCh, inFlight := m.restoring[sessionID]; inFlight {
			m.mu.Unlock()
			<-waitCh
			continue
		}
		waitCh := make(chan struct{})
		m.restoring[sessionID] = waitCh
		m.mu.Unlock()

		sess, found, err := m.restoreFromStore(sessionID)

		m.mu.Lock()
		closed := m.closed
		if err == nil && found && sess != nil && !closed {
			m.sessions[sessionID] = sess
		}
		delete(m.restoring, sessionID)
		close(waitCh)
		m.mu.Unlock()

		if err != nil || !found {
			if sess != nil {
				_ = sess.session.Close()
			}
			return nil, found, err
		}
		if closed {
			_ = sess.session.Close()
			return nil, false, errors.New("MCP session manager is closed")
		}
		return sess, true, nil
	}
}

func (m *McpSessionManager) restoreFromStore(sessionID string) (*managedMCPSession, bool, error) {
	stored, err := m.broker.LoadMCPSession(sessionID)
	if err != nil {
		return nil, false, err
	}
	if stored == nil {
		return nil, false, nil
	}

	managed, err := m.createSession(sessionID, false)
	if err != nil {
		return nil, false, err
	}

	if err := replayMCPHandshake(managed.transport, sessionID, stored.InitializeParamsJSON); err != nil {
		_ = managed.session.Close()
		return nil, false, fmt.Errorf("replay persisted MCP handshake for %q: %w", sessionID, err)
	}

	if stored.BoundSessionID != nil {
		managed.handler.setBoundSession(*stored.BoundSessionID, stored.SessionEpoch)
		if _, err := m.broker.ReregisterClaudeChannelIfSupported(
			*stored.BoundSessionID,
			stored.SessionEpoch,
			sessionID,
			managed.transport,
		); err != nil {
			m.logger.Warn(
				"failed to re-register Claude MCP push channel during session restore",
				"mcp_session_id", sessionID,
				"session_id", stored.BoundSessionID.String(),
				"error", err,
			)
		}
	}

	return managed, true, nil
}

// replayMCPHandshake synthetically drives initialize + notifications/initialized through
// transport.ServeHTTP using persisted initialize_params_json so the SDK ServerSession
// completes its official handshake before forwarding post-restart client traffic.
func replayMCPHandshake(transport *notifyingTransport, sessionID, initializeParamsJSON string) error {
	paramsRaw := strings.TrimSpace(initializeParamsJSON)
	if paramsRaw == "" {
		paramsRaw = `{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"restored-client","version":"0.0.0"}}`
	}

	initBody := fmt.Sprintf(`{"jsonrpc":"2.0","id":"__restore_init__","method":"initialize","params":%s}`, paramsRaw)
	initReq := httptest.NewRequest(http.MethodPost, "/mcp", bytes.NewBufferString(initBody))
	initReq.Header.Set("Content-Type", "application/json")
	initReq.Header.Set("Accept", "application/json, text/event-stream")
	initReq.Header.Set(protocol.HeaderMCPSessionID, sessionID)

	initRec := httptest.NewRecorder()
	transport.ServeHTTP(initRec, initReq)
	if initRec.Code < 200 || initRec.Code >= 300 {
		return fmt.Errorf("synthetic initialize returned HTTP %d: %s", initRec.Code, strings.TrimSpace(initRec.Body.String()))
	}

	notifBody := `{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}`
	notifReq := httptest.NewRequest(http.MethodPost, "/mcp", bytes.NewBufferString(notifBody))
	notifReq.Header.Set("Content-Type", "application/json")
	notifReq.Header.Set("Accept", "application/json, text/event-stream")
	notifReq.Header.Set(protocol.HeaderMCPSessionID, sessionID)

	notifRec := httptest.NewRecorder()
	transport.ServeHTTP(notifRec, notifReq)
	if notifRec.Code < 200 || notifRec.Code >= 300 {
		return fmt.Errorf("synthetic notifications/initialized returned HTTP %d: %s", notifRec.Code, strings.TrimSpace(notifRec.Body.String()))
	}
	return nil
}

func (m *McpSessionManager) serveGET(w http.ResponseWriter, r *http.Request) {
	if _, streamOK := acceptsMediaTypes(r.Header.Values("Accept")); !streamOK {
		http.Error(w, "Accept must contain 'text/event-stream' for GET requests", http.StatusBadRequest)
		return
	}
	sessionID := strings.TrimSpace(r.Header.Get(protocol.HeaderMCPSessionID))
	if sessionID == "" {
		http.Error(w, "Bad Request: GET requires an Mcp-Session-Id header", http.StatusBadRequest)
		return
	}
	managed, found, err := m.lookupOrRestore(sessionID)
	if err != nil {
		m.logger.Warn("failed to restore MCP session on GET", "mcp_session_id", sessionID, "error", err)
		http.Error(w, "failed to restore session", http.StatusInternalServerError)
		return
	}
	if !found {
		http.Error(w, "session not found", http.StatusNotFound)
		return
	}

	// Ensure Claude push channel is registered when GET /mcp opens (including after grace-window drop).
	managed.handler.resolveBoundSession(true)

	m.streams.onGetOpen(sessionID)
	defer m.streams.onGetDrop(sessionID, m.broker)

	kw := newSSEKeepAliveResponseWriter(w, m.sseKeepAlive)
	defer kw.stop()
	managed.transport.ServeHTTP(kw, r)
}

func (m *McpSessionManager) servePOST(w http.ResponseWriter, r *http.Request) {
	mediaType, _, err := mime.ParseMediaType(r.Header.Get("Content-Type"))
	if err != nil || !strings.EqualFold(mediaType, "application/json") {
		http.Error(w, "Content-Type must be 'application/json'", http.StatusUnsupportedMediaType)
		return
	}
	jsonOK, streamOK := acceptsMediaTypes(r.Header.Values("Accept"))
	if !jsonOK || !streamOK {
		http.Error(w, "Accept must contain both 'application/json' and 'text/event-stream'", http.StatusBadRequest)
		return
	}

	req := r.WithContext(withInternalRebind(r.Context(), parseInternalRebindHeader(r.Header)))
	sessionID := strings.TrimSpace(req.Header.Get(protocol.HeaderMCPSessionID))

	if sessionID != "" {
		managed, found, lookupErr := m.lookupOrRestore(sessionID)
		if lookupErr != nil {
			m.logger.Warn("failed to restore MCP session on POST", "mcp_session_id", sessionID, "error", lookupErr)
			http.Error(w, "failed to restore session", http.StatusInternalServerError)
			return
		}
		if !found {
			http.Error(w, "session not found", http.StatusNotFound)
			return
		}
		managed.transport.servePOSTWithKeepAlive(w, req, m.sseKeepAlive)
		return
	}

	// New session initialization (no Mcp-Session-Id header).
	newID := uuid.NewString()
	managed, err := m.createSession(newID, true)
	if err != nil {
		m.logger.Error("failed to create MCP session", "error", err)
		http.Error(w, "failed connection", http.StatusInternalServerError)
		return
	}

	m.mu.Lock()
	if m.closed {
		m.mu.Unlock()
		_ = managed.session.Close()
		http.Error(w, "server shutting down", http.StatusServiceUnavailable)
		return
	}
	m.sessions[newID] = managed
	m.mu.Unlock()

	managed.transport.servePOSTWithKeepAlive(w, req, m.sseKeepAlive)

	if managed.session.InitializeParams() == nil {
		m.mu.Lock()
		delete(m.sessions, newID)
		m.mu.Unlock()
		_ = managed.session.Close()
	}
}

func (m *McpSessionManager) serveDELETE(w http.ResponseWriter, r *http.Request) {
	sessionID := strings.TrimSpace(r.Header.Get(protocol.HeaderMCPSessionID))
	if sessionID == "" {
		http.Error(w, "Bad Request: DELETE requires an Mcp-Session-Id header", http.StatusBadRequest)
		return
	}

	m.cancellations.cancelSession(sessionID)
	m.streams.cancelCleanup(sessionID)

	m.mu.Lock()
	managed, inMem := m.sessions[sessionID]
	delete(m.sessions, sessionID)
	m.mu.Unlock()

	if inMem {
		_ = managed.session.Close()
	}

	stored, loadErr := m.broker.LoadMCPSession(sessionID)
	if loadErr != nil {
		m.logger.Warn("failed to check persisted MCP session on DELETE", "mcp_session_id", sessionID, "error", loadErr)
	}
	if !inMem && stored == nil {
		http.Error(w, "session not found", http.StatusNotFound)
		return
	}

	if err := m.broker.DeleteMCPSession(r.Context(), sessionID); err != nil {
		m.logger.Warn("failed to delete persisted MCP session", "mcp_session_id", sessionID, "error", err)
	}
	w.WriteHeader(http.StatusNoContent)
}
