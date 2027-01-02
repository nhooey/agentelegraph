package server_test

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/eventlog"
	"github.com/nhooey/agentelegraph/internal/protocol"
	"github.com/nhooey/agentelegraph/internal/server"
	"github.com/nhooey/agentelegraph/internal/storage/archive"
	"github.com/nhooey/agentelegraph/internal/storage/bbolt"
	"github.com/nhooey/agentelegraph/internal/tailnet"
)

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

type daemonTestEventSink struct {
	mu      sync.Mutex
	events  []eventlog.Envelope
	onClose func(ctx context.Context) error
	closed  atomic.Bool
}

func (*daemonTestEventSink) Name() string { return "daemon-test-sink" }

func (s *daemonTestEventSink) Write(_ context.Context, env eventlog.Envelope) error {
	s.mu.Lock()
	s.events = append(s.events, env)
	s.mu.Unlock()
	return nil
}

func (s *daemonTestEventSink) Close(ctx context.Context) error {
	s.closed.Store(true)
	if s.onClose != nil {
		return s.onClose(ctx)
	}
	return nil
}

func (s *daemonTestEventSink) hasEventType(eventType eventlog.EventType) bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	want := eventlog.TypePrefix + string(eventType)
	for _, env := range s.events {
		if env.Type == want {
			return true
		}
	}
	return false
}

type failingAcceptListener struct {
	addr    net.Addr
	failCh  chan error
	closeCh chan struct{}
	once    sync.Once
}

func newFailingAcceptListener() *failingAcceptListener {
	return &failingAcceptListener{
		addr:    &net.TCPAddr{IP: net.IPv4(127, 0, 0, 1), Port: 80},
		failCh:  make(chan error, 1),
		closeCh: make(chan struct{}),
	}
}

func (l *failingAcceptListener) Accept() (net.Conn, error) {
	select {
	case err := <-l.failCh:
		return nil, err
	case <-l.closeCh:
		return nil, net.ErrClosed
	}
}

func (l *failingAcceptListener) Close() error {
	l.once.Do(func() { close(l.closeCh) })
	return nil
}

func (l *failingAcceptListener) Addr() net.Addr { return l.addr }

type daemonMockTailnetProvider struct {
	mu        sync.Mutex
	listeners []net.Listener
	listenFn  func(network, addr string) (net.Listener, error)
}

func (*daemonMockTailnetProvider) Up(context.Context) error { return nil }

func (m *daemonMockTailnetProvider) Listen(network, addr string) (net.Listener, error) {
	if m.listenFn != nil {
		ln, err := m.listenFn(network, addr)
		if err != nil {
			return nil, err
		}
		m.mu.Lock()
		m.listeners = append(m.listeners, ln)
		m.mu.Unlock()
		return ln, nil
	}
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return nil, err
	}
	m.mu.Lock()
	m.listeners = append(m.listeners, ln)
	m.mu.Unlock()
	return ln, nil
}

func (m *daemonMockTailnetProvider) ListenTLS(network, addr string) (net.Listener, error) {
	return m.Listen(network, "tls:"+addr)
}

func (*daemonMockTailnetProvider) Dial(context.Context, string, string) (net.Conn, error) {
	return nil, errors.New("dial not implemented in daemon mock")
}

func (*daemonMockTailnetProvider) WhoIs(context.Context, string) (*tailnet.PeerIdentity, error) {
	return nil, errors.New("whois not implemented in daemon mock")
}

func (*daemonMockTailnetProvider) CertDomains() []string { return nil }

func (m *daemonMockTailnetProvider) Close() error {
	m.mu.Lock()
	defer m.mu.Unlock()
	for _, ln := range m.listeners {
		_ = ln.Close()
	}
	return nil
}

func TestRunDaemonPeriodicExpiredSessionPruning(t *testing.T) {
	dir := t.TempDir()
	clk, err := broker.NewManualClockMillis(1_700_000_000_000)
	if err != nil {
		t.Fatalf("NewManualClockMillis: %v", err)
	}
	sink := &daemonTestEventSink{}

	cfg := testAppConfig(t)
	cfg.Storage.BboltPath = filepath.Join(dir, "broker.bbolt")
	cfg.Storage.Archive.Enabled = false
	cfg.Sessions.TTLSeconds = 60
	cfg.EventLog.Enabled = true
	cfg.EventLog.Durability = config.EventLogDurabilitySyncFile

	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("net.Listen: %v", err)
	}

	pruneInterval := 25 * time.Millisecond
	ctx, cancel := context.WithCancel(context.Background())
	readyCh := make(chan net.Addr, 1)
	errCh := make(chan error, 1)
	go func() {
		errCh <- server.RunDaemonWithOptions(ctx, cfg, server.DaemonOptions{
			Listener:             ln,
			Clock:                clk,
			SessionPruneInterval: &pruneInterval,
			ExtraEventSinks:      []eventlog.Sink{sink},
			OnReady: func(addr net.Addr) {
				readyCh <- addr
			},
		})
	}()

	var addr net.Addr
	select {
	case addr = <-readyCh:
	case runErr := <-errCh:
		t.Fatalf("RunDaemon exited early: %v", runErr)
	case <-time.After(5 * time.Second):
		cancel()
		t.Fatalf("timed out waiting for RunDaemon OnReady")
	}
	stopped := false
	defer func() {
		if !stopped {
			cancel()
			if runErr := <-errCh; runErr != nil {
				t.Errorf("RunDaemon shutdown: %v", runErr)
			}
		}
	}()

	baseURL := "http://" + addr.String()
	regBody := `{"session_id":"ephemeral-prune","vendor":"codex","workspace":"/repo","mode":"listen"}`
	regResp, err := http.Post(baseURL+"/sessions/register", "application/json", strings.NewReader(regBody))
	if err != nil {
		t.Fatalf("POST /sessions/register: %v", err)
	}
	_ = regResp.Body.Close()
	if regResp.StatusCode != http.StatusOK {
		t.Fatalf("POST /sessions/register status = %d, want 200", regResp.StatusCode)
	}

	// Advance clock past TTL and wait for the periodic session-pruner background task.
	clk.AdvanceSecs(61)

	deadline := time.Now().Add(5 * time.Second)
	pruned := false
	for time.Now().Before(deadline) {
		qResp, qErr := http.Post(baseURL+"/query", "application/json", strings.NewReader(`{"view":"sessions"}`))
		if qErr == nil {
			raw, _ := io.ReadAll(qResp.Body)
			_ = qResp.Body.Close()
			if !strings.Contains(string(raw), "ephemeral-prune") && sink.hasEventType(eventlog.TypeSessionPruned) {
				pruned = true
				break
			}
		}
		time.Sleep(25 * time.Millisecond)
	}
	if !pruned {
		t.Fatalf("timed out waiting for periodic session-pruner to remove expired session and emit session.pruned.v1")
	}

	cancel()
	select {
	case runErr := <-errCh:
		stopped = true
		if runErr != nil {
			t.Fatalf("RunDaemon returned error on shutdown: %v", runErr)
		}
	case <-time.After(5 * time.Second):
		t.Fatalf("timed out waiting for RunDaemon shutdown")
	}
}

func TestRunDaemonServeErrChGracefulDrain(t *testing.T) {
	dir := t.TempDir()
	failLn := newFailingAcceptListener()
	mockTS := &daemonMockTailnetProvider{
		listenFn: func(_, addr string) (net.Listener, error) {
			if addr == ":80" {
				return failLn, nil
			}
			return net.Listen("tcp", "127.0.0.1:0")
		},
	}

	cfg := testAppConfig(t)
	cfg.Storage.BboltPath = filepath.Join(dir, "broker.bbolt")
	cfg.Storage.Archive.Enabled = false
	cfg.Tailscale.Enabled = true
	cfg.Tailscale.Hostname = "drain-test"
	cfg.Tailscale.StateDir = filepath.Join(dir, "tsnet")
	cfg.Tailscale.ServeHTTP = true

	loopLn, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("net.Listen: %v", err)
	}

	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	readyCh := make(chan net.Addr, 1)
	errCh := make(chan error, 1)
	go func() {
		errCh <- server.RunDaemonWithOptions(ctx, cfg, server.DaemonOptions{
			Listener:        loopLn,
			TailnetProvider: mockTS,
			OnReady: func(addr net.Addr) {
				readyCh <- addr
			},
		})
	}()

	var addr net.Addr
	select {
	case addr = <-readyCh:
	case runErr := <-errCh:
		t.Fatalf("RunDaemon exited early: %v", runErr)
	case <-time.After(5 * time.Second):
		t.Fatalf("timed out waiting for RunDaemon OnReady")
	}

	baseURL := "http://" + addr.String()

	// 1. Register a waiter session and park a blocking POST /messages/wait on loopback HTTP.
	regResp, err := http.Post(
		baseURL+"/sessions/register",
		"application/json",
		strings.NewReader(`{"session_id":"drain-waiter","vendor":"codex","workspace":"/repo","mode":"listen"}`),
	)
	if err != nil {
		t.Fatalf("POST /sessions/register: %v", err)
	}
	var regPayload query.CommandEnvelope[protocol.RegisterSessionResponse]
	if err := json.NewDecoder(regResp.Body).Decode(&regPayload); err != nil {
		_ = regResp.Body.Close()
		t.Fatalf("decode register response: %v", err)
	}
	_ = regResp.Body.Close()
	if regResp.StatusCode != http.StatusOK || regPayload.Data.SessionSecret == "" {
		t.Fatalf("POST /sessions/register status=%d secret=%q", regResp.StatusCode, regPayload.Data.SessionSecret)
	}

	waitPayload, _ := json.Marshal(map[string]any{
		"session_id":      "drain-waiter",
		"session_secret":  regPayload.Data.SessionSecret,
		"timeout_seconds": -1,
	})
	type waitResult struct {
		status int
		body   string
		err    error
	}
	waitCh := make(chan waitResult, 1)
	go func() {
		resp, reqErr := http.Post(baseURL+"/messages/wait", "application/json", bytes.NewReader(waitPayload))
		if reqErr != nil {
			waitCh <- waitResult{err: reqErr}
			return
		}
		defer func() { _ = resp.Body.Close() }()
		raw, readErr := io.ReadAll(resp.Body)
		waitCh <- waitResult{status: resp.StatusCode, body: string(raw), err: readErr}
	}()

	// Wait until the broker observes drain-waiter in listening status.
	parkDeadline := time.Now().Add(5 * time.Second)
	parked := false
	for time.Now().Before(parkDeadline) {
		qResp, qErr := http.Post(baseURL+"/query", "application/json", strings.NewReader(`{"view":"sessions"}`))
		if qErr == nil {
			raw, _ := io.ReadAll(qResp.Body)
			_ = qResp.Body.Close()
			if strings.Contains(string(raw), `"status":"listening"`) {
				parked = true
				break
			}
		}
		time.Sleep(15 * time.Millisecond)
	}
	if !parked {
		t.Fatalf("timed out waiting for drain-waiter to park on POST /messages/wait")
	}

	// 2. Also open a standalone GET /mcp SSE stream to confirm router.Close() runs on serveErrCh.
	initResp, initBody := mcpPOST(t, baseURL, "", map[string]any{
		"jsonrpc": "2.0",
		"id":      1,
		"method":  "initialize",
		"params": map[string]any{
			"protocolVersion": "2025-03-26",
			"capabilities":    map[string]any{},
			"clientInfo":      map[string]any{"name": "drain-test", "version": "1.0.0"},
		},
	})
	if initResp.StatusCode != http.StatusOK {
		t.Fatalf("initialize status = %d: %s", initResp.StatusCode, initBody)
	}
	mcpSessionID := initResp.Header.Get(protocol.HeaderMCPSessionID)
	mcpPOST(t, baseURL, mcpSessionID, map[string]any{
		"jsonrpc": "2.0",
		"method":  "notifications/initialized",
		"params":  map[string]any{},
	})

	getReq, _ := http.NewRequest(http.MethodGet, baseURL+"/mcp", nil)
	getReq.Header.Set("Accept", "text/event-stream")
	getReq.Header.Set(protocol.HeaderMCPSessionID, mcpSessionID)
	sseResp, err := http.DefaultClient.Do(getReq)
	if err != nil {
		t.Fatalf("GET /mcp: %v", err)
	}
	if sseResp.StatusCode != http.StatusOK {
		_ = sseResp.Body.Close()
		t.Fatalf("GET /mcp status = %d, want 200", sseResp.StatusCode)
	}
	sseClosedCh := make(chan struct{})
	go func() {
		defer close(sseClosedCh)
		defer func() { _ = sseResp.Body.Close() }()
		scanner := bufio.NewScanner(sseResp.Body)
		for scanner.Scan() {
		}
	}()

	// 3. Inject fatal listener error on tailnet-http to trigger the serveErrCh path.
	sentinelErr := errors.New("simulated tailnet listener crash")
	start := time.Now()
	failLn.failCh <- sentinelErr

	select {
	case wRes := <-waitCh:
		if wRes.err != nil {
			t.Fatalf("parked POST /messages/wait failed: %v", wRes.err)
		}
		if wRes.status != http.StatusOK || !strings.Contains(wRes.body, `"broker_restarting":true`) {
			t.Fatalf("parked waiter did not receive broker_restarting=true on serveErrCh: status=%d body=%s", wRes.status, wRes.body)
		}
	case <-time.After(3 * time.Second):
		t.Fatalf("timed out waiting for parked waiter to drain on serveErrCh")
	}

	select {
	case <-sseClosedCh:
	case <-time.After(3 * time.Second):
		t.Fatalf("timed out waiting for GET /mcp SSE stream to close via router.Close on serveErrCh")
	}

	select {
	case runErr := <-errCh:
		if runErr == nil || !strings.Contains(runErr.Error(), sentinelErr.Error()) {
			t.Fatalf("RunDaemon error = %v, want substring %q", runErr, sentinelErr.Error())
		}
		if elapsed := time.Since(start); elapsed >= 4*time.Second {
			t.Fatalf("serveErrCh graceful drain took %v (expected prompt close via router.Close, not 5s HTTP shutdown timeout)", elapsed)
		}
	case <-time.After(5 * time.Second):
		t.Fatalf("timed out waiting for RunDaemon to exit after serveErrCh")
	}
}

func TestRunDaemonFedEngineShutsDownBeforeBrokerShutdown(t *testing.T) {
	dir := t.TempDir()
	nodeID := "node-order-check"

	var leafPort atomic.Int32
	var fedStoppedBeforeBrokerShutdown atomic.Bool
	spySink := &daemonTestEventSink{
		onClose: func(_ context.Context) error {
			port := leafPort.Load()
			if port <= 0 {
				return nil
			}
			// At the moment svc.Shutdown closes the EventDispatcher, fedEngine must
			// already have stopped its goroutines and shut down the embedded NATS server.
			conn, dialErr := net.DialTimeout("tcp", fmt.Sprintf("127.0.0.1:%d", port), 200*time.Millisecond)
			if conn != nil {
				_ = conn.Close()
				fedStoppedBeforeBrokerShutdown.Store(false)
				return nil
			}
			fedStoppedBeforeBrokerShutdown.Store(dialErr != nil)
			return nil
		},
	}

	cfg := testAppConfig(t)
	cfg.Node.ID = &nodeID
	cfg.Storage.BboltPath = filepath.Join(dir, "broker.bbolt")
	cfg.Storage.Archive.Enabled = false
	cfg.Federation.Mode = config.FederationModePeer
	cfg.Federation.NATS.StoreDir = filepath.Join(dir, "nats")
	cfg.Tailscale.Enabled = true
	cfg.Tailscale.Hostname = nodeID
	cfg.Tailscale.StateDir = filepath.Join(dir, "tsnet")
	cfg.EventLog.Enabled = true

	mockTS := &daemonMockTailnetProvider{}
	loopLn, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("net.Listen: %v", err)
	}

	ctx, cancel := context.WithCancel(context.Background())
	readyCh := make(chan net.Addr, 1)
	errCh := make(chan error, 1)
	go func() {
		errCh <- server.RunDaemonWithOptions(ctx, cfg, server.DaemonOptions{
			Listener:        loopLn,
			TailnetProvider: mockTS,
			ExtraEventSinks: []eventlog.Sink{spySink},
			OnReady: func(addr net.Addr) {
				readyCh <- addr
			},
		})
	}()

	var addr net.Addr
	select {
	case addr = <-readyCh:
	case runErr := <-errCh:
		t.Fatalf("RunDaemon exited early: %v", runErr)
	case <-time.After(10 * time.Second):
		cancel()
		t.Fatalf("timed out waiting for RunDaemon OnReady")
	}

	// Discover the ephemeral NATS leaf port bound by fedEngine and verify it is live.
	resp, err := http.Get("http://" + addr.String() + "/federation/status")
	if err != nil {
		cancel()
		t.Fatalf("GET /federation/status: %v", err)
	}
	var fedStatus struct {
		NATS struct {
			Running  bool `json:"running"`
			LeafPort int  `json:"leaf_port"`
		} `json:"nats"`
	}
	if err := json.NewDecoder(resp.Body).Decode(&fedStatus); err != nil {
		_ = resp.Body.Close()
		cancel()
		t.Fatalf("decode /federation/status: %v", err)
	}
	_ = resp.Body.Close()
	if !fedStatus.NATS.Running || fedStatus.NATS.LeafPort <= 0 {
		cancel()
		t.Fatalf("expected running NATS leaf port in /federation/status, got %+v", fedStatus.NATS)
	}
	leafPort.Store(int32(fedStatus.NATS.LeafPort))

	liveConn, err := net.DialTimeout("tcp", fmt.Sprintf("127.0.0.1:%d", fedStatus.NATS.LeafPort), time.Second)
	if err != nil {
		cancel()
		t.Fatalf("expected embedded NATS leaf port %d to be reachable before shutdown: %v", fedStatus.NATS.LeafPort, err)
	}
	_ = liveConn.Close()

	cancel()
	select {
	case runErr := <-errCh:
		if runErr != nil {
			t.Fatalf("RunDaemon returned error on shutdown: %v", runErr)
		}
	case <-time.After(10 * time.Second):
		t.Fatalf("timed out waiting for RunDaemon shutdown")
	}

	if !spySink.closed.Load() {
		t.Fatalf("expected spy event sink Close to be invoked during svc.Shutdown")
	}
	if !fedStoppedBeforeBrokerShutdown.Load() {
		t.Fatalf("expected fedEngine to be fully stopped before svc.Shutdown closed the event dispatcher")
	}
}
