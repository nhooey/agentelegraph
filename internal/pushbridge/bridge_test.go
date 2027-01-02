package pushbridge

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/server"
	"github.com/nhooey/agentelegraph/internal/storage"
)

type fakeRunner struct {
	mu           sync.Mutex
	exe          string
	ownedByConv  map[string]bool
	defaultOwned bool
	verifyErr    error
	failSend     bool
	verifyCalls  map[string]int
	sent         []string
	onSend       func(convID, msg string)
}

func newFakeRunner(exe string, defaultOwned bool) *fakeRunner {
	return &fakeRunner{
		exe:          exe,
		ownedByConv:  make(map[string]bool),
		defaultOwned: defaultOwned,
		verifyCalls:  make(map[string]int),
	}
}

func (f *fakeRunner) ResolveExecutable() (string, bool) {
	f.mu.Lock()
	defer f.mu.Unlock()
	if f.exe == "" {
		return "", false
	}
	return f.exe, true
}

func (f *fakeRunner) VerifyConversation(_ context.Context, _, conversationID string, _ time.Duration) (bool, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.verifyCalls[conversationID]++
	if f.verifyErr != nil {
		return false, f.verifyErr
	}
	if owned, ok := f.ownedByConv[conversationID]; ok {
		return owned, nil
	}
	return f.defaultOwned, nil
}

func (f *fakeRunner) SendMessage(_ context.Context, _, conversationID, message string, _ time.Duration) error {
	f.mu.Lock()
	fail := f.failSend
	hook := f.onSend
	if !fail {
		f.sent = append(f.sent, conversationID+":"+message)
	}
	f.mu.Unlock()
	if fail {
		return os.ErrDeadlineExceeded
	}
	if hook != nil {
		hook(conversationID, message)
	}
	return nil
}

func (f *fakeRunner) sentSnapshot() []string {
	f.mu.Lock()
	defer f.mu.Unlock()
	out := make([]string, len(f.sent))
	copy(out, f.sent)
	return out
}

func (f *fakeRunner) verifyCount(convID string) int {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.verifyCalls[convID]
}

func TestStatelessHTTPWaitDeliveryAndZeroMCPTraffic(t *testing.T) {
	stateDir := t.TempDir()
	if _, err := client.RecordRegistrationCredentials(stateDir, "conv-app-1", "agy-app-peer", "sec-app-1", 1000); err != nil {
		t.Fatal(err)
	}

	var (
		drained   atomic.Bool
		waitCalls atomic.Int32
		mcpCalls  atomic.Int32
		gotReqMu  sync.Mutex
		gotReq    broker.WaitForMessageParams
	)
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		switch r.URL.Path {
		case "/query":
			unread := 1
			if drained.Load() {
				unread = 0
			}
			_ = json.NewEncoder(w).Encode(map[string]any{
				"view": "sessions",
				"items": []any{
					map[string]any{
						"session_id":   "agy-app-peer",
						"vendor":       "antigravity",
						"workspace":    "/tmp/ws",
						"mode":         "listen",
						"status":       "idle",
						"unread_count": unread,
					},
				},
			})
		case "/messages/wait":
			waitCalls.Add(1)
			var req broker.WaitForMessageParams
			if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
				http.Error(w, err.Error(), http.StatusBadRequest)
				return
			}
			gotReqMu.Lock()
			gotReq = req
			gotReqMu.Unlock()

			drained.Store(true)
			_ = json.NewEncoder(w).Encode(map[string]any{
				"messages": []any{
					map[string]any{
						"id":           42,
						"from_session": "peer-sender",
						"to_session":   "agy-app-peer",
						"thread_id":    "Sync",
						"body":         "hello over http wait",
						"state":        "delivered",
						"created_at":   1000,
					},
				},
				"timed_out":         false,
				"cancelled":         false,
				"broker_restarting": false,
				"echo_rendered":     false,
			})
		default:
			if strings.HasPrefix(r.URL.Path, "/mcp") {
				mcpCalls.Add(1)
			}
			http.NotFound(w, r)
		}
	}))
	defer srv.Close()

	runner := newFakeRunner("/bin/agentapi", true)
	var stderr bytes.Buffer
	cfg := Config{
		Harness:         HarnessAntigravityApp,
		BaseURL:         srv.URL,
		StateDir:        stateDir,
		Display:         display.DefaultDisplayFormat(),
		PollInterval:    20 * time.Millisecond,
		AgentAPITimeout: time.Second,
		Once:            true,
	}
	if err := Run(context.Background(), cfg, runner, &stderr); err != nil {
		t.Fatalf("Run failed: %v (stderr=%q)", err, stderr.String())
	}

	if mcpCalls.Load() != 0 {
		t.Fatalf("expected 0 /mcp calls, got %d", mcpCalls.Load())
	}
	if waitCalls.Load() != 1 {
		t.Fatalf("expected 1 POST /messages/wait call, got %d", waitCalls.Load())
	}
	gotReqMu.Lock()
	if gotReq.SessionID == nil || *gotReq.SessionID != "agy-app-peer" {
		t.Fatalf("unexpected wait session_id: %+v", gotReq.SessionID)
	}
	if gotReq.SessionSecret == nil || *gotReq.SessionSecret != "sec-app-1" {
		t.Fatalf("unexpected wait session_secret: %+v", gotReq.SessionSecret)
	}
	if gotReq.TimeoutSeconds == nil || *gotReq.TimeoutSeconds != 0 {
		t.Fatalf("expected timeout_seconds=0 drain, got %+v", gotReq.TimeoutSeconds)
	}
	gotReqMu.Unlock()

	sent := runner.sentSnapshot()
	if len(sent) != 1 || !strings.Contains(sent[0], "hello over http wait") || !strings.Contains(sent[0], "peer-sender") || !strings.Contains(sent[0], `"Sync"`) {
		t.Fatalf("unexpected delivered messages: %v", sent)
	}
	pending, err := LoadPendingOutboxEntries(stateDir)
	if err != nil {
		t.Fatalf("LoadPendingOutboxEntries failed: %v", err)
	}
	if len(pending) != 0 {
		t.Fatalf("expected empty outbox after delivery, got %+v", pending)
	}
}

func TestRealBrokerHTTPWaitDelivery(t *testing.T) {
	store := storage.NewInMemoryStore()
	svc := broker.NewBrokerService(store, broker.DefaultBrokerOptions())
	defer func() { _ = svc.Shutdown(context.Background()) }()

	eff, err := config.LoadShippedDefaults()
	if err != nil {
		t.Fatalf("LoadShippedDefaults: %v", err)
	}
	appCfg := eff.Config
	appCfg.Server.Host = "127.0.0.1"
	appCfg.Server.Port = 0
	appCfg.Server.MCPPath = "/mcp"

	router := server.NewRouter(svc, appCfg, server.RouterOptions{})
	defer router.Close()

	srv := httptest.NewServer(router)
	defer srv.Close()

	ctx := context.Background()
	appSID := "agy-desktop"
	modeListen := core.RegisterModeListen
	appReg, err := svc.Register(ctx, broker.RegisterParams{
		SessionID: &appSID,
		Vendor:    "antigravity",
		Workspace: "/tmp/ws",
		Mode:      &modeListen,
	}, nil, nil)
	if err != nil {
		t.Fatalf("register antigravity session: %v", err)
	}

	senderSID := "claude-peer"
	senderReg, err := svc.Register(ctx, broker.RegisterParams{
		SessionID: &senderSID,
		Vendor:    "claude-code",
		Workspace: "/tmp/ws",
	}, nil, nil)
	if err != nil {
		t.Fatalf("register sender session: %v", err)
	}

	thread := "Release"
	if _, err := svc.SendHTTP(ctx, broker.SendMessageParams{
		FromSession:   &senderSID,
		SessionSecret: &senderReg.Data.SessionSecret,
		ToSession:     &appSID,
		ThreadID:      &thread,
		Body:          "real broker delivery check",
	}); err != nil {
		t.Fatalf("send message: %v", err)
	}

	stateDir := t.TempDir()
	if _, err := client.RecordRegistrationCredentials(stateDir, "conv-real-1", appSID, appReg.Data.SessionSecret, 2000); err != nil {
		t.Fatal(err)
	}

	runner := newFakeRunner("/bin/agentapi", true)
	var stderr bytes.Buffer
	cfg := Config{
		Harness:         HarnessAntigravityApp,
		BaseURL:         srv.URL,
		StateDir:        stateDir,
		Display:         display.DefaultDisplayFormat(),
		PollInterval:    20 * time.Millisecond,
		AgentAPITimeout: time.Second,
		Once:            true,
	}
	if err := Run(ctx, cfg, runner, &stderr); err != nil {
		t.Fatalf("Run against real broker failed: %v (stderr=%q)", err, stderr.String())
	}

	sent := runner.sentSnapshot()
	if len(sent) != 1 || !strings.Contains(sent[0], "real broker delivery check") || !strings.Contains(sent[0], "claude-peer") {
		t.Fatalf("unexpected delivered payload: %v", sent)
	}

	// Broker should now have zero unread messages for agy-desktop.
	qEnv, err := svc.Query(ctx, query.Query{
		View:     query.QueryViewSessions,
		Sessions: &query.SessionSelector{SessionID: &appSID},
	}, nil)
	if err != nil {
		t.Fatalf("query post-drain sessions: %v", err)
	}
	if len(qEnv.Data.Sessions) != 1 || qEnv.Data.Sessions[0].UnreadCount != 0 {
		t.Fatalf("expected 0 unread post-drain, got %+v", qEnv.Data.Sessions)
	}
}

func TestGracefulBrokerRestartingRetry(t *testing.T) {
	stateDir := t.TempDir()
	if _, err := client.RecordRegistrationCredentials(stateDir, "conv-restart-1", "agy-restart", "sec-restart-1", 1000); err != nil {
		t.Fatal(err)
	}

	var (
		waitAttempt atomic.Int32
		delivered   atomic.Bool
	)
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		switch r.URL.Path {
		case "/query":
			unread := 1
			if delivered.Load() {
				unread = 0
			}
			_ = json.NewEncoder(w).Encode(map[string]any{
				"view": "sessions",
				"items": []any{
					map[string]any{
						"session_id":   "agy-restart",
						"vendor":       "antigravity",
						"workspace":    "/tmp/ws",
						"mode":         "listen",
						"status":       "idle",
						"unread_count": unread,
					},
				},
			})
		case "/messages/wait":
			attempt := waitAttempt.Add(1)
			if attempt == 1 {
				// First attempt sees graceful broker shutdown/restart envelope.
				_ = json.NewEncoder(w).Encode(map[string]any{
					"messages":          []any{},
					"timed_out":         false,
					"cancelled":         true,
					"broker_restarting": true,
					"echo_rendered":     false,
				})
				return
			}
			delivered.Store(true)
			_ = json.NewEncoder(w).Encode(map[string]any{
				"messages": []any{
					map[string]any{
						"id":           77,
						"from_session": "peer-after-restart",
						"to_session":   "agy-restart",
						"body":         "recovered after restart",
						"state":        "delivered",
						"created_at":   2000,
					},
				},
				"timed_out":         false,
				"cancelled":         false,
				"broker_restarting": false,
				"echo_rendered":     false,
			})
		default:
			http.NotFound(w, r)
		}
	}))
	defer srv.Close()

	// 1. In continuous mode, attempt 1 sees broker_restarting, logs it, backs off, and attempt 2 delivers cleanly.
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()

	runner := newFakeRunner("/bin/agentapi", true)
	runner.onSend = func(_, _ string) {
		cancel()
	}

	var stderr bytes.Buffer
	cfg := Config{
		Harness:         HarnessAntigravityApp,
		BaseURL:         srv.URL,
		StateDir:        stateDir,
		Display:         display.DefaultDisplayFormat(),
		PollInterval:    15 * time.Millisecond,
		AgentAPITimeout: time.Second,
		Once:            false,
	}
	if err := Run(ctx, cfg, runner, &stderr); err != nil {
		t.Fatalf("continuous Run should exit nil on ctx cancel, got %v", err)
	}
	if waitAttempt.Load() < 2 {
		t.Fatalf("expected at least 2 wait attempts across restart retry, got %d", waitAttempt.Load())
	}
	if !strings.Contains(stderr.String(), "broker is restarting") {
		t.Fatalf("expected broker restarting log on stderr, got %q", stderr.String())
	}
	sent := runner.sentSnapshot()
	if len(sent) != 1 || !strings.Contains(sent[0], "recovered after restart") {
		t.Fatalf("unexpected delivered messages after restart retry: %v", sent)
	}

	// 2. In --once mode, broker_restarting surfaces an error rather than falsely succeeding.
	waitAttempt.Store(0)
	delivered.Store(false)
	var onceStderr bytes.Buffer
	onceCfg := cfg
	onceCfg.Once = true
	if err := Run(context.Background(), onceCfg, newFakeRunner("/bin/agentapi", true), &onceStderr); err == nil || !strings.Contains(err.Error(), "broker is restarting") {
		t.Fatalf("expected --once error on broker_restarting, got %v", err)
	}
}

func TestWaitCancelledWithoutRestartSkipsCleanly(t *testing.T) {
	stateDir := t.TempDir()
	if _, err := client.RecordRegistrationCredentials(stateDir, "conv-cancel-1", "agy-cancel", "sec-cancel-1", 1000); err != nil {
		t.Fatal(err)
	}

	var waitCalls atomic.Int32
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		switch r.URL.Path {
		case "/query":
			_ = json.NewEncoder(w).Encode(map[string]any{
				"view": "sessions",
				"items": []any{
					map[string]any{
						"session_id":   "agy-cancel",
						"vendor":       "antigravity",
						"workspace":    "/tmp/ws",
						"mode":         "listen",
						"status":       "idle",
						"unread_count": 1,
					},
				},
			})
		case "/messages/wait":
			waitCalls.Add(1)
			_ = json.NewEncoder(w).Encode(map[string]any{
				"messages":          []any{},
				"timed_out":         false,
				"cancelled":         true,
				"broker_restarting": false,
				"echo_rendered":     false,
			})
		default:
			http.NotFound(w, r)
		}
	}))
	defer srv.Close()

	runner := newFakeRunner("/bin/agentapi", true)
	var stderr bytes.Buffer
	bridge := New(Config{
		Harness:  HarnessAntigravityApp,
		BaseURL:  srv.URL,
		StateDir: stateDir,
		Display:  display.DefaultDisplayFormat(),
	}, runner, &stderr)

	rep := bridge.RunCycle(context.Background(), "/bin/agentapi")
	if waitCalls.Load() != 1 {
		t.Fatalf("expected 1 POST /messages/wait call, got %d", waitCalls.Load())
	}
	if rep.Failed != 0 || rep.Delivered != 0 || rep.Restarting {
		t.Fatalf("standalone cancelled wait report = %+v, want {Delivered:0 Failed:0 Restarting:false}", rep)
	}
	if len(runner.sentSnapshot()) != 0 {
		t.Fatalf("expected no agentapi sends on cancelled wait, got %v", runner.sentSnapshot())
	}
	if stderr.Len() != 0 {
		t.Fatalf("expected no error logs on standalone cancelled wait, got %q", stderr.String())
	}
}

func TestOutboxWriteErrorPropagationWithoutDroppingPreDrain(t *testing.T) {
	stateDir := t.TempDir()
	if _, err := client.RecordRegistrationCredentials(stateDir, "conv-ro-1", "agy-ro", "sec-ro-1", 1000); err != nil {
		t.Fatal(err)
	}

	// Place a regular file at <stateDir>/outbox so outbox creation/listing fails.
	outboxBlocker := filepath.Join(stateDir, OutboxDirName)
	if err := os.WriteFile(outboxBlocker, []byte("not-a-directory"), 0o600); err != nil {
		t.Fatal(err)
	}

	var (
		waitCalls atomic.Int32
		drained   atomic.Bool
	)
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		switch r.URL.Path {
		case "/query":
			unread := 1
			if drained.Load() {
				unread = 0
			}
			_ = json.NewEncoder(w).Encode(map[string]any{
				"view": "sessions",
				"items": []any{
					map[string]any{
						"session_id":   "agy-ro",
						"vendor":       "antigravity",
						"workspace":    "/tmp/ws",
						"mode":         "listen",
						"status":       "idle",
						"unread_count": unread,
					},
				},
			})
		case "/messages/wait":
			waitCalls.Add(1)
			drained.Store(true)
			_ = json.NewEncoder(w).Encode(map[string]any{
				"messages": []any{
					map[string]any{
						"id":           55,
						"from_session": "peer-sender",
						"to_session":   "agy-ro",
						"body":         "must not be dropped",
						"state":        "delivered",
						"created_at":   1000,
					},
				},
			})
		default:
			http.NotFound(w, r)
		}
	}))
	defer srv.Close()

	runner := newFakeRunner("/bin/agentapi", true)
	var stderr bytes.Buffer
	cfg := Config{
		Harness:         HarnessAntigravityApp,
		BaseURL:         srv.URL,
		StateDir:        stateDir,
		Display:         display.DefaultDisplayFormat(),
		PollInterval:    20 * time.Millisecond,
		AgentAPITimeout: time.Second,
		Once:            true,
	}

	// Cycle 1: obstructed outbox fails, logs error, and never drains from broker.
	if err := Run(context.Background(), cfg, runner, &stderr); err == nil {
		t.Fatal("expected error when outbox root is obstructed")
	}
	if waitCalls.Load() != 0 {
		t.Fatalf("expected 0 /messages/wait calls while outbox is broken, got %d", waitCalls.Load())
	}
	if !strings.Contains(stderr.String(), "outbox") {
		t.Fatalf("expected outbox error logged to stderr, got %q", stderr.String())
	}

	// Also test a readable-but-read-only (0o500) outbox directory: LoadPendingOutboxEntries succeeds,
	// PrepareOutboxConversationDir rejects it before draining from /messages/wait!
	if err := os.Remove(outboxBlocker); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(outboxBlocker, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(outboxBlocker, 0o500); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.Chmod(outboxBlocker, 0o700) })

	stderr.Reset()
	if err := Run(context.Background(), cfg, runner, &stderr); err == nil {
		t.Fatal("expected error when outbox directory is read-only (0o500)")
	}
	if waitCalls.Load() != 0 {
		t.Fatalf("expected 0 /messages/wait calls while outbox dir is read-only, got %d", waitCalls.Load())
	}
	if !strings.Contains(stderr.String(), "not writable") {
		t.Fatalf("expected not-writable outbox log on stderr, got %q", stderr.String())
	}

	// Restore writable outbox -> next cycle drains and delivers cleanly!
	if err := os.Chmod(outboxBlocker, 0o700); err != nil {
		t.Fatal(err)
	}
	stderr.Reset()
	if err := Run(context.Background(), cfg, runner, &stderr); err != nil {
		t.Fatalf("expected clean delivery after restoring outbox permissions, got %v (stderr=%q)", err, stderr.String())
	}
	if waitCalls.Load() != 1 {
		t.Fatalf("expected 1 /messages/wait call after recovery, got %d", waitCalls.Load())
	}
	sent := runner.sentSnapshot()
	if len(sent) != 1 || !strings.Contains(sent[0], "must not be dropped") {
		t.Fatalf("unexpected delivered messages: %v", sent)
	}
}

func TestOutboxPersistErrorAfterWaitRetainsAndRetriesWithoutDropping(t *testing.T) {
	stateDir := t.TempDir()
	if _, err := client.RecordRegistrationCredentials(stateDir, "conv-post-1", "agy-post", "sec-post-1", 1000); err != nil {
		t.Fatal(err)
	}

	var (
		brokerMsgSeq atomic.Int32
		waitCalls    atomic.Int32
	)
	brokerMsgSeq.Store(1) // 1 unread initially; drained on cycle 1; then a 2nd arrives on cycle 2.

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		switch r.URL.Path {
		case "/query":
			unread := 0
			if brokerMsgSeq.Load() > 0 {
				unread = 1
			}
			_ = json.NewEncoder(w).Encode(map[string]any{
				"view": "sessions",
				"items": []any{
					map[string]any{
						"session_id":   "agy-post",
						"vendor":       "antigravity",
						"workspace":    "/tmp/ws",
						"mode":         "listen",
						"status":       "idle",
						"unread_count": unread,
					},
				},
			})
		case "/messages/wait":
			waitCalls.Add(1)
			seq := brokerMsgSeq.Swap(0)
			if seq == 0 {
				_ = json.NewEncoder(w).Encode(map[string]any{
					"messages":  []any{},
					"timed_out": true,
				})
				return
			}
			_ = json.NewEncoder(w).Encode(map[string]any{
				"messages": []any{
					map[string]any{
						"id":           seq,
						"from_session": "peer-sender",
						"to_session":   "agy-post",
						"body":         fmt.Sprintf("payload-%d", seq),
						"state":        "delivered",
						"created_at":   1000,
					},
				},
			})
		default:
			http.NotFound(w, r)
		}
	}))
	defer srv.Close()

	runner := newFakeRunner("/bin/agentapi", true)
	var stderr bytes.Buffer
	bridge := New(Config{
		Harness:         HarnessAntigravityApp,
		BaseURL:         srv.URL,
		StateDir:        stateDir,
		Display:         display.DefaultDisplayFormat(),
		PollInterval:    20 * time.Millisecond,
		AgentAPITimeout: time.Second,
	}, runner, &stderr)

	// Simulate transient disk-full error during PersistOutboxEntry after POST /messages/wait already drained payload-1.
	bridge.persistFn = func(_, _, _, _ string) (string, error) {
		return "", errors.New("no space left on device")
	}

	// Cycle 1: drains payload-1, fails persist -> logs error, counts Failed=1, Delivered=0, retains in memory!
	rep1 := bridge.RunCycle(context.Background(), "/bin/agentapi")
	if rep1.Failed != 1 || rep1.Delivered != 0 {
		t.Fatalf("cycle 1 report = %+v, want Failed=1 Delivered=0", rep1)
	}
	if bridge.UnpersistedCount() != 1 {
		t.Fatalf("expected 1 retained unpersisted entry, got %d", bridge.UnpersistedCount())
	}
	if len(runner.sentSnapshot()) != 0 {
		t.Fatalf("must not deliver/mark handled before outbox persist succeeds, got %v", runner.sentSnapshot())
	}
	if !strings.Contains(stderr.String(), "no space left on device") {
		t.Fatalf("expected persist error logged on stderr, got %q", stderr.String())
	}

	// Cycle 2: a newer message (payload-2) is queued in broker while disk is still full ->
	// retry persist fails again, payload-1 stays retained, AND payload-2 is NOT drained out of order!
	brokerMsgSeq.Store(2)
	rep2 := bridge.RunCycle(context.Background(), "/bin/agentapi")
	if rep2.Failed != 1 || rep2.Delivered != 0 {
		t.Fatalf("cycle 2 report = %+v, want Failed=1 Delivered=0", rep2)
	}
	if waitCalls.Load() != 1 {
		t.Fatalf("expected payload-2 not to be drained while payload-1 is blocked, waitCalls=%d", waitCalls.Load())
	}
	if bridge.UnpersistedCount() != 1 {
		t.Fatalf("expected payload-1 still retained, got %d", bridge.UnpersistedCount())
	}

	// Cycle 3: disk recovers, but agentapi send-message transiently fails ->
	// payload-1 is persisted durably to disk outbox (UnpersistedCount -> 0) and payload-2 stays blocked in broker!
	bridge.persistFn = PersistOutboxEntry
	runner.failSend = true
	rep3 := bridge.RunCycle(context.Background(), "/bin/agentapi")
	if rep3.Failed != 1 || rep3.Delivered != 0 {
		t.Fatalf("cycle 3 report = %+v, want Failed=1 Delivered=0", rep3)
	}
	if bridge.UnpersistedCount() != 0 {
		t.Fatalf("expected unpersisted entry flushed to disk outbox, got %d", bridge.UnpersistedCount())
	}
	diskPending, err := LoadPendingOutboxEntries(stateDir)
	if err != nil {
		t.Fatal(err)
	}
	if len(diskPending["conv-post-1"]) != 1 || !strings.Contains(diskPending["conv-post-1"][0].Entry.Payload, "payload-1") {
		t.Fatalf("expected payload-1 durably on disk outbox, got %+v", diskPending)
	}

	// Cycle 4: agentapi recovers -> replays payload-1 from disk AND drains+delivers payload-2 in FIFO order!
	runner.failSend = false
	rep4 := bridge.RunCycle(context.Background(), "/bin/agentapi")
	if rep4.Failed != 0 || rep4.Delivered != 2 {
		t.Fatalf("cycle 4 report = %+v, want Failed=0 Delivered=2", rep4)
	}
	sent := runner.sentSnapshot()
	if len(sent) != 2 || !strings.Contains(sent[0], "payload-1") || !strings.Contains(sent[1], "payload-2") {
		t.Fatalf("expected FIFO delivery [payload-1, payload-2], got %v", sent)
	}
	rem, err := LoadPendingOutboxEntries(stateDir)
	if err != nil {
		t.Fatal(err)
	}
	if len(rem) != 0 {
		t.Fatalf("expected empty outbox after full recovery, got %+v", rem)
	}
}

func TestOwnershipCacheTTLEvictionAndCapacityCap(t *testing.T) {
	t0 := time.Date(2026, 6, 1, 12, 0, 0, 0, time.UTC)
	cache := NewOwnershipCache(10*time.Second, 2)

	// 1. Store + hit within TTL.
	cache.Set("conv-a", 100, true, t0)
	owned, hit := cache.Get("conv-a", 100, t0.Add(5*time.Second))
	if !hit || !owned {
		t.Fatalf("expected cache hit (true, true), got (%v, %v)", owned, hit)
	}

	// 2. Same conversation with new updatedAtMs misses and overwrites without growing Len().
	if _, hit := cache.Get("conv-a", 200, t0.Add(6*time.Second)); hit {
		t.Fatal("expected cache miss when updatedAtMs changes")
	}
	cache.Set("conv-a", 200, true, t0.Add(6*time.Second))
	if cache.Len() != 1 {
		t.Fatalf("expected overwrite to keep Len=1, got %d", cache.Len())
	}

	// 3. Fill to capacity (max=2), touch conv-a so conv-b becomes LRU, then insert conv-c -> conv-b evicted!
	cache.Set("conv-b", 100, false, t0.Add(7*time.Second))
	if cache.Len() != 2 {
		t.Fatalf("expected Len=2, got %d", cache.Len())
	}
	if _, hit := cache.Get("conv-a", 200, t0.Add(8*time.Second)); !hit {
		t.Fatal("expected conv-a hit refreshing LRU")
	}
	cache.Set("conv-c", 100, true, t0.Add(9*time.Second))
	if cache.Len() != 2 {
		t.Fatalf("expected bounded Len=2 after cap eviction, got %d", cache.Len())
	}
	if _, hit := cache.Get("conv-b", 100, t0.Add(9*time.Second)); hit {
		t.Fatal("expected LRU entry conv-b to be evicted")
	}
	if owned, hit := cache.Get("conv-a", 200, t0.Add(9*time.Second)); !hit || !owned {
		t.Fatalf("expected recently used conv-a to remain cached, got (%v, %v)", owned, hit)
	}

	// 4. Advance past TTL -> entries expire and get evicted.
	if _, hit := cache.Get("conv-a", 200, t0.Add(20*time.Second)); hit {
		t.Fatal("expected expired conv-a to miss")
	}
	if evicted := cache.EvictExpired(t0.Add(20 * time.Second)); evicted != 1 {
		t.Fatalf("expected EvictExpired to evict remaining conv-c (1), got %d", evicted)
	}
	if cache.Len() != 0 {
		t.Fatalf("expected empty cache after TTL expiration, got %d", cache.Len())
	}

	// 5. Same-timestamp accesses break LRU ties monotonically via accessSeq (not lexicographically).
	sameTimeCache := NewOwnershipCache(10*time.Second, 2)
	sameTimeCache.Set("conv-z", 1, true, t0)
	sameTimeCache.Set("conv-a", 1, true, t0)
	if owned, hit := sameTimeCache.Get("conv-a", 1, t0); !hit || !owned {
		t.Fatalf("expected same-timestamp hit on conv-a, got (%v, %v)", owned, hit)
	}
	sameTimeCache.Set("conv-m", 1, true, t0)
	if sameTimeCache.Len() != 2 {
		t.Fatalf("expected Len=2 after same-timestamp eviction, got %d", sameTimeCache.Len())
	}
	if _, hit := sameTimeCache.Get("conv-z", 1, t0); hit {
		t.Fatal("expected conv-z (least recently used at equal timestamp) to be evicted")
	}
	if owned, hit := sameTimeCache.Get("conv-a", 1, t0); !hit || !owned {
		t.Fatalf("expected conv-a (refreshed at equal timestamp) to remain cached, got (%v, %v)", owned, hit)
	}
	if owned, hit := sameTimeCache.Get("conv-m", 1, t0); !hit || !owned {
		t.Fatalf("expected newly inserted conv-m to be cached, got (%v, %v)", owned, hit)
	}
}

func TestBridgeOwnershipCacheBoundedAcrossCycles(t *testing.T) {
	stateDir := t.TempDir()
	for _, item := range []struct {
		conv string
		sid  string
	}{
		{"conv-1", "agy-1"},
		{"conv-2", "agy-2"},
		{"conv-3", "agy-3"},
	} {
		if _, err := client.RecordRegistrationCredentials(stateDir, item.conv, item.sid, "sec-"+item.sid, 1000); err != nil {
			t.Fatal(err)
		}
	}

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		switch r.URL.Path {
		case "/query":
			_ = json.NewEncoder(w).Encode(map[string]any{
				"view": "sessions",
				"items": []any{
					map[string]any{"session_id": "agy-1", "vendor": "antigravity", "workspace": "/tmp", "mode": "listen", "status": "idle", "unread_count": 1},
					map[string]any{"session_id": "agy-2", "vendor": "antigravity", "workspace": "/tmp", "mode": "listen", "status": "idle", "unread_count": 1},
					map[string]any{"session_id": "agy-3", "vendor": "antigravity", "workspace": "/tmp", "mode": "listen", "status": "idle", "unread_count": 1},
				},
			})
		case "/messages/wait":
			_ = json.NewEncoder(w).Encode(map[string]any{
				"messages":  []any{},
				"timed_out": true,
			})
		default:
			http.NotFound(w, r)
		}
	}))
	defer srv.Close()

	now := time.Date(2026, 6, 1, 12, 0, 0, 0, time.UTC)
	runner := newFakeRunner("/bin/agentapi", true)
	bridge := New(Config{
		Harness:                  HarnessAntigravityApp,
		BaseURL:                  srv.URL,
		StateDir:                 stateDir,
		Display:                  display.DefaultDisplayFormat(),
		OwnershipCacheTTL:        30 * time.Second,
		OwnershipCacheMaxEntries: 2,
		Now:                      func() time.Time { return now },
	}, runner, &bytes.Buffer{})

	// Cycle 1 verifies all 3 conversations, capping cache size at 2 (conv-1 evicted by LRU).
	rep1 := bridge.RunCycle(context.Background(), "/bin/agentapi")
	if rep1.Failed != 0 {
		t.Fatalf("unexpected failures: %+v", rep1)
	}
	if bridge.OwnershipCacheLen() != 2 {
		t.Fatalf("expected ownership cache bounded at 2, got %d", bridge.OwnershipCacheLen())
	}
	if runner.verifyCount("conv-1") != 1 || runner.verifyCount("conv-2") != 1 || runner.verifyCount("conv-3") != 1 {
		t.Fatalf("expected 1 verify per conv on cycle 1, got %v", runner.verifyCalls)
	}

	// Cycle 2 at t+5s: conv-2 and conv-3 were still cached, conv-1 had been evicted -> conv-1 re-verified once.
	now = now.Add(5 * time.Second)
	bridge.RunCycle(context.Background(), "/bin/agentapi")
	if bridge.OwnershipCacheLen() != 2 {
		t.Fatalf("expected ownership cache bounded at 2 on cycle 2, got %d", bridge.OwnershipCacheLen())
	}
	if runner.verifyCount("conv-1") != 2 {
		t.Fatalf("expected evicted conv-1 to re-verify on cycle 2, got %d", runner.verifyCount("conv-1"))
	}

	// Advance past TTL -> all entries expire and re-verify on next cycle.
	now = now.Add(1 * time.Minute)
	before3 := runner.verifyCount("conv-3")
	bridge.RunCycle(context.Background(), "/bin/agentapi")
	if runner.verifyCount("conv-3") != before3+1 {
		t.Fatalf("expected TTL-expired conv-3 to re-verify, before=%d after=%d", before3, runner.verifyCount("conv-3"))
	}
}

func TestLivenessRecheckSkipsNewlyListeningSession(t *testing.T) {
	stateDir := t.TempDir()
	if _, err := client.RecordRegistrationCredentials(stateDir, "conv-live-1", "agy-live", "sec-live-1", 1000); err != nil {
		t.Fatal(err)
	}

	var waitCalls atomic.Int32
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		switch r.URL.Path {
		case "/query":
			var q query.Query
			_ = json.NewDecoder(r.Body).Decode(&q)
			status := "idle"
			if q.Sessions != nil && q.Sessions.SessionID != nil {
				// Per-session recheck sees session transitioned to listening.
				status = "listening"
			}
			_ = json.NewEncoder(w).Encode(map[string]any{
				"view": "sessions",
				"items": []any{
					map[string]any{
						"session_id":   "agy-live",
						"vendor":       "antigravity",
						"workspace":    "/tmp/ws",
						"mode":         "listen",
						"status":       status,
						"unread_count": 1,
					},
				},
			})
		case "/messages/wait":
			waitCalls.Add(1)
			_ = json.NewEncoder(w).Encode(map[string]any{"messages": []any{}})
		default:
			http.NotFound(w, r)
		}
	}))
	defer srv.Close()

	runner := newFakeRunner("/bin/agentapi", true)
	bridge := New(Config{
		Harness:  HarnessAntigravityApp,
		BaseURL:  srv.URL,
		StateDir: stateDir,
		Display:  display.DefaultDisplayFormat(),
	}, runner, &bytes.Buffer{})

	rep := bridge.RunCycle(context.Background(), "/bin/agentapi")
	if rep.Failed != 0 || rep.Delivered != 0 {
		t.Fatalf("unexpected report: %+v", rep)
	}
	if waitCalls.Load() != 0 {
		t.Fatalf("expected 0 /messages/wait calls when liveness recheck reports listening, got %d", waitCalls.Load())
	}
}

func TestFormatPayloadRenderedZeroEchoAlertAndAwareness(t *testing.T) {
	fmtCfg := display.DefaultDisplayFormat()

	// 1. Non-empty Rendered takes precedence.
	rendered := "  pre-rendered card  "
	got, ok := FormatPayload(query.NewCommandEnvelope(broker.WaitForMessageResponse{
		Rendered: &rendered,
	}), fmtCfg)
	if !ok || got != "pre-rendered card" {
		t.Fatalf("rendered precedence = (%q, %v)", got, ok)
	}

	// 2. Zero-echo regular message + broker alert + caller_awareness resolved_outbound footer.
	id1, _ := core.NewMessageId(10)
	id2, _ := core.NewMessageId(11)
	fromPeer, _ := core.ParseSessionId("alice")
	fromBroker, _ := core.ParseSessionId(core.BrokerSystemSessionID)
	toPeer, _ := core.ParseSessionId("agy-app")
	thread := "Review"
	body1 := "Please inspect PR"
	body2 := "Message #5 to bob is still unread"
	waited := uint64(45)
	msg5, _ := core.NewMessageId(5)
	bob, _ := core.ParseSessionId("bob")

	idleStatus := core.RecipientStatusIdle
	alertMeta := alerts.UnreadTimeoutAlertMeta{
		OriginalMessageID: msg5,
		OriginalToSession: bob,
		DeliveryState:     core.DeliveryStatePending,
		RecipientStatus:   &idleStatus,
		WaitedSeconds:     300,
	}.ToMetadata()

	env := query.NewCommandEnvelopeWithAwareness(broker.WaitForMessageResponse{
		Messages: []broker.WaitMessageItem{
			{
				ID:          id1,
				FromSession: fromPeer,
				ToSession:   toPeer,
				ThreadID:    &thread,
				Body:        &body1,
			},
			{
				ID:          id2,
				FromSession: fromBroker,
				ToSession:   toPeer,
				Body:        &body2,
				Metadata:    alertMeta,
			},
		},
	}, &query.CallerAwareness{
		ResolvedOutbound: []query.ResolvedOutboundSummary{
			{
				MessageID:     msg5,
				ToSession:     bob,
				State:         query.ResolvedOutboundDelivered,
				WaitedSeconds: &waited,
			},
		},
	})

	out, ok := FormatPayload(env, fmtCfg)
	if !ok {
		t.Fatal("expected non-empty formatted payload")
	}
	for _, want := range []string{"alice", `"Review"`, "Please inspect PR", "⏳ ❯", "bob", "✅ Read: #5 → bob"} {
		if !strings.Contains(out, want) {
			t.Errorf("formatted payload missing %q:\n%s", want, out)
		}
	}
}

func TestParseAgentAPIConversationOwnershipAndHelpers(t *testing.T) {
	owned, err := ParseAgentAPIConversationOwnership(true, `{"response":{"conversationMetadata":{"metadata":{"projectId":"my-app-proj"}}}}`, "")
	if err != nil || !owned {
		t.Fatalf("desktop project = (%v, %v), want (true, nil)", owned, err)
	}

	owned, err = ParseAgentAPIConversationOwnership(true, `{"response":{"conversationMetadata":{"metadata":{"projectId":"default-cli-project"}}}}`, "")
	if err != nil || owned {
		t.Fatalf("cli project = (%v, %v), want (false, nil)", owned, err)
	}

	owned, err = ParseAgentAPIConversationOwnership(false, `{"error":"trajectory not found"}`, "")
	if err != nil || owned {
		t.Fatalf("not found json = (%v, %v), want (false, nil)", owned, err)
	}

	owned, err = ParseAgentAPIConversationOwnership(false, "", "connection refused")
	if err == nil || owned {
		t.Fatalf("unexpected error case = (%v, %v), want (false, err)", owned, err)
	}

	// DetectAntigravityHostRuntime
	if got := DetectAntigravityHostRuntime(func(k string) (string, bool) {
		if k == client.EnvAntigravityAppDataDir {
			return "/home/u/.gemini/antigravity-cli", true
		}
		return "", false
	}); got != "cli" {
		t.Fatalf("expected cli host runtime, got %q", got)
	}
	if got := DetectAntigravityHostRuntime(func(string) (string, bool) { return "", false }); got != "" {
		t.Fatalf("expected empty host runtime, got %q", got)
	}

	// EncodeConversationOutboxDir
	if got := EncodeConversationOutboxDir(""); got != "_empty" {
		t.Fatalf("empty encode = %q", got)
	}
	if got := EncodeConversationOutboxDir("a/b:c"); got != "a%2Fb%3Ac" {
		t.Fatalf("encoded = %q, want a%%2Fb%%3Ac", got)
	}

	// Backoff progression and reset
	bo := newBackoff(100*time.Millisecond, 350*time.Millisecond)
	if d := bo.nextDelay(true); d != 100*time.Millisecond {
		t.Fatalf("d1 = %v", d)
	}
	if d := bo.nextDelay(true); d != 200*time.Millisecond {
		t.Fatalf("d2 = %v", d)
	}
	if d := bo.nextDelay(true); d != 350*time.Millisecond {
		t.Fatalf("d3 = %v", d)
	}
	if d := bo.nextDelay(false); d != 100*time.Millisecond {
		t.Fatalf("reset = %v", d)
	}
}

func TestRunEarlyExitsAndUnownedConversationSkip(t *testing.T) {
	// 1. Non-App host runtime exits cleanly without calling broker.
	var stderr bytes.Buffer
	if err := Run(context.Background(), Config{
		Harness:           HarnessAntigravityApp,
		BridgeHostRuntime: "cli",
		Once:              true,
	}, newFakeRunner("/bin/agentapi", true), &stderr); err != nil {
		t.Fatalf("non-App runtime should exit cleanly, got %v", err)
	}
	if !strings.Contains(stderr.String(), "non-App Antigravity runtime") {
		t.Fatalf("expected non-App runtime message, got %q", stderr.String())
	}

	// 2. Missing agentapi executable exits cleanly without calling broker.
	stderr.Reset()
	if err := Run(context.Background(), Config{
		Harness: HarnessAntigravityApp,
		Once:    true,
	}, newFakeRunner("", true), &stderr); err != nil {
		t.Fatalf("missing agentapi should exit cleanly, got %v", err)
	}
	if !strings.Contains(stderr.String(), "not found on PATH") {
		t.Fatalf("expected missing agentapi message, got %q", stderr.String())
	}

	// 3. Unowned conversation skips draining POST /messages/wait.
	stateDir := t.TempDir()
	if _, err := client.RecordRegistrationCredentials(stateDir, "conv-cli-owned", "agy-cli-peer", "sec-cli-1", 1000); err != nil {
		t.Fatal(err)
	}
	var waitCalls atomic.Int32
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		switch r.URL.Path {
		case "/query":
			_ = json.NewEncoder(w).Encode(map[string]any{
				"view": "sessions",
				"items": []any{
					map[string]any{
						"session_id":   "agy-cli-peer",
						"vendor":       "antigravity",
						"workspace":    "/tmp/ws",
						"mode":         "listen",
						"status":       "idle",
						"unread_count": 1,
					},
				},
			})
		case "/messages/wait":
			waitCalls.Add(1)
			_ = json.NewEncoder(w).Encode(map[string]any{"messages": []any{}})
		default:
			http.NotFound(w, r)
		}
	}))
	defer srv.Close()

	runner := newFakeRunner("/bin/agentapi", false)
	if err := Run(context.Background(), Config{
		Harness:  HarnessAntigravityApp,
		BaseURL:  srv.URL,
		StateDir: stateDir,
		Display:  display.DefaultDisplayFormat(),
		Once:     true,
	}, runner, &bytes.Buffer{}); err != nil {
		t.Fatalf("unowned conversation cycle failed: %v", err)
	}
	if waitCalls.Load() != 0 {
		t.Fatalf("expected 0 /messages/wait calls for unowned conversation, got %d", waitCalls.Load())
	}
}
