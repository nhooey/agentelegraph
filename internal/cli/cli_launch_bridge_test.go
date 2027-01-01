package cli

import (
	"bytes"
	"context"
	"encoding/json"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/hooks"
	"github.com/nhooey/agentelegraph/internal/protocol"
	"github.com/nhooey/agentelegraph/internal/pushbridge"
)

func TestLaunchDryRunAndCheckBroker(t *testing.T) {
	t.Setenv("XDG_CONFIG_HOME", t.TempDir())
	t.Setenv("AGENTELEGRAPH_DISABLE", "")

	// 1. Healthy broker + --check-broker + --dry-run -> exit 0
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/healthz" {
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(protocol.NewHealthResponseOK("0.7.0", 0, 0, 0, 0))
			return
		}
		http.NotFound(w, r)
	}))
	defer srv.Close()

	host, portStr, err := net.SplitHostPort(strings.TrimPrefix(srv.URL, "http://"))
	if err != nil {
		t.Fatal(err)
	}

	stdout, err := execCmd(t, []string{
		"launch", "agy",
		"--host", host,
		"--port", portStr,
		"--bin", "/opt/my wrappers/agy-env",
		"--name", "my-agy",
		"--check-broker",
		"--dry-run",
	}, "")
	if err != nil {
		t.Fatalf("launch --check-broker --dry-run failed: %v", err)
	}
	if !strings.Contains(stdout, "AGENTELEGRAPH_LAUNCH_NAME=my-agy") || !strings.Contains(stdout, "'/opt/my wrappers/agy-env'") {
		t.Fatalf("unexpected dry-run output: %q", stdout)
	}

	// 2. --no-agentelegraph bypass sets AGENTELEGRAPH_DISABLE=1
	bypassOut, err := execCmd(t, []string{
		"launch", "agy",
		"--no-agentelegraph",
		"--dry-run",
		"--", "--model", "fast",
	}, "")
	if err != nil {
		t.Fatalf("launch --no-agentelegraph --dry-run failed: %v", err)
	}
	if !strings.Contains(bypassOut, "AGENTELEGRAPH_DISABLE=1 agy --model fast") {
		t.Fatalf("unexpected bypass output: %q", bypassOut)
	}

	// 3. Closed port + --check-broker -> ExitBrokerUnavailable (69)
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	closedAddr := ln.Addr().String()
	_ = ln.Close()
	closedHost, closedPort, _ := net.SplitHostPort(closedAddr)

	_, err = execCmd(t, []string{
		"launch", "agy",
		"--host", closedHost,
		"--port", closedPort,
		"--name", "test-session",
		"--check-broker",
		"--healthz-timeout-ms", "200",
		"--dry-run",
	}, "")
	if ExitCode(err) != client.ExitBrokerUnavailable {
		t.Fatalf("expected exit code %d, got %d (err=%v)", client.ExitBrokerUnavailable, ExitCode(err), err)
	}
}

func TestSessionTitleGetEnsureAndSetRoundTrip(t *testing.T) {
	var (
		mu          sync.Mutex
		storedTitle *string
	)
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		switch r.URL.Path {
		case "/product.v1.ConversationService/GetConversation":
			mu.Lock()
			title := storedTitle
			mu.Unlock()
			_ = json.NewEncoder(w).Encode(map[string]any{
				"id":          "conv-1",
				"annotations": map[string]any{"title": title},
			})
		case "/product.v1.ConversationService/UpdateConversation":
			var body struct {
				Annotations struct {
					Title string `json:"title"`
				} `json:"annotations"`
			}
			_ = json.NewDecoder(r.Body).Decode(&body)
			mu.Lock()
			v := body.Annotations.Title
			storedTitle = &v
			mu.Unlock()
			_, _ = w.Write([]byte(`{}`))
		default:
			http.NotFound(w, r)
		}
	}))
	defer srv.Close()

	stateHome := t.TempDir()
	t.Setenv("XDG_STATE_HOME", stateHome)
	t.Setenv("XDG_CONFIG_HOME", t.TempDir())
	t.Setenv("ANTIGRAVITY_LS_ADDRESS", strings.TrimPrefix(srv.URL, "http://"))
	t.Setenv("ANTIGRAVITY_CSRF_TOKEN", "test-csrf")
	t.Setenv("ANTIGRAVITY_CONVERSATION_ID", "conv-1")
	t.Setenv("TMUX", "")

	// 1. Initial get -> null title, updated=false
	out, err := execCmd(t, []string{"session-title", "--json"}, "")
	if err != nil {
		t.Fatalf("session-title --json failed: %v", err)
	}
	var res sessionTitleOutput
	if err := json.Unmarshal([]byte(out), &res); err != nil {
		t.Fatal(err)
	}
	if res.Title != nil || res.Updated {
		t.Fatalf("initial get = %+v, want nil/false", res)
	}

	// 2. --ensure sets title when unset
	out, err = execCmd(t, []string{"session-title", "--ensure", "agentelegraph", "--json"}, "")
	if err != nil {
		t.Fatalf("session-title --ensure failed: %v", err)
	}
	if err := json.Unmarshal([]byte(out), &res); err != nil {
		t.Fatal(err)
	}
	if res.Title == nil || *res.Title != "agentelegraph" || !res.Updated {
		t.Fatalf("ensure first = %+v, want agentelegraph/true", res)
	}

	// 3. --ensure again is a no-op
	out, err = execCmd(t, []string{"session-title", "--ensure", "other-name", "--json"}, "")
	if err != nil {
		t.Fatalf("session-title --ensure second failed: %v", err)
	}
	if err := json.Unmarshal([]byte(out), &res); err != nil {
		t.Fatal(err)
	}
	if res.Title == nil || *res.Title != "agentelegraph" || res.Updated {
		t.Fatalf("ensure second = %+v, want agentelegraph/false", res)
	}

	// 4. --set updates title unconditionally and preserves cached credentials
	agyDir := hooks.DefaultAntigravityStateDir()
	if _, err := hooks.RecordRegistrationCredentials(agyDir, "conv-1", "agentelegraph", "sec-keep", 2500); err != nil {
		t.Fatal(err)
	}
	out, err = execCmd(t, []string{"session-title", "--set", "renamed-agy"}, "")
	if err != nil {
		t.Fatalf("session-title --set failed: %v", err)
	}
	if strings.TrimSpace(out) != "renamed-agy" {
		t.Fatalf("set stdout = %q, want renamed-agy", out)
	}
	cached, ok := hooks.LoadConversationState(agyDir, "conv-1")
	if !ok || cached.Title == nil || *cached.Title != "renamed-agy" || cached.SessionSecret == nil || *cached.SessionSecret != "sec-keep" {
		t.Fatalf("cached state did not preserve secret: %+v", cached)
	}
}

type fakeAgentAPIRunner struct {
	exe      string
	owned    bool
	failSend bool
	sent     []string
}

func (f *fakeAgentAPIRunner) ResolveExecutable() (string, bool) {
	if f.exe == "" {
		return "", false
	}
	return f.exe, true
}

func (f *fakeAgentAPIRunner) VerifyConversation(_ context.Context, _, _ string, _ time.Duration) (bool, error) {
	return f.owned, nil
}

func (f *fakeAgentAPIRunner) SendMessage(_ context.Context, _, convID, msg string, _ time.Duration) error {
	if f.failSend {
		return os.ErrDeadlineExceeded
	}
	f.sent = append(f.sent, convID+":"+msg)
	return nil
}

func TestPushBridgeOnceDeliveryAndOutboxRetry(t *testing.T) {
	stateDir := t.TempDir()
	if _, err := hooks.RecordRegistrationCredentials(stateDir, "conv-app-1", "agy-app-peer", "sec-app-1", 1000); err != nil {
		t.Fatal(err)
	}

	var drained atomicBool
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		switch r.URL.Path {
		case "/query":
			unread := 1
			if drained.load() {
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
			drained.store(true)
			_ = json.NewEncoder(w).Encode(map[string]any{
				"messages": []any{
					map[string]any{
						"id":           9,
						"from_session": "peer-sender",
						"to_session":   "agy-app-peer",
						"body":         "hello desktop app",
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
				t.Errorf("unexpected legacy MCP request to %s", r.URL.Path)
			}
			http.NotFound(w, r)
		}
	}))
	defer srv.Close()

	cfg := pushbridge.Config{
		Harness:         pushbridge.HarnessAntigravityApp,
		BaseURL:         srv.URL,
		StateDir:        stateDir,
		Display:         display.DefaultDisplayFormat(),
		PollInterval:    50 * time.Millisecond,
		AgentAPITimeout: time.Second,
		Once:            true,
	}

	// 1. Missing agentapi executable -> clean exit 0.
	var stderr bytes.Buffer
	if err := pushbridge.Run(context.Background(), cfg, &fakeAgentAPIRunner{exe: ""}, &stderr); err != nil {
		t.Fatalf("missing agentapi should exit 0, got %v", err)
	}

	// 2. Failing send persists to outbox and returns non-zero on --once.
	failingRunner := &fakeAgentAPIRunner{exe: "/bin/agentapi", owned: true, failSend: true}
	if err := pushbridge.Run(context.Background(), cfg, failingRunner, &stderr); ExitCode(err) == 0 {
		t.Fatalf("expected non-zero exit when agentapi fails, got nil")
	}
	pending, err := pushbridge.LoadPendingOutboxEntries(stateDir)
	if err != nil {
		t.Fatalf("LoadPendingOutboxEntries failed: %v", err)
	}
	if len(pending["conv-app-1"]) != 1 {
		t.Fatalf("expected 1 pending outbox entry, got %+v", pending)
	}

	// 3. Subsequent cycle replays outbox and delivers cleanly.
	okRunner := &fakeAgentAPIRunner{exe: "/bin/agentapi", owned: true, failSend: false}
	if err := pushbridge.Run(context.Background(), cfg, okRunner, &stderr); err != nil {
		t.Fatalf("replay cycle failed: %v", err)
	}
	if len(okRunner.sent) != 1 || !strings.Contains(okRunner.sent[0], "hello desktop app") {
		t.Fatalf("unexpected delivered messages: %v", okRunner.sent)
	}
	rem, err := pushbridge.LoadPendingOutboxEntries(stateDir)
	if err != nil {
		t.Fatalf("LoadPendingOutboxEntries after replay failed: %v", err)
	}
	if len(rem) != 0 {
		t.Fatalf("outbox should be empty after replay, got %+v", rem)
	}
}

func TestPushBridgeCLIValidationAndNonAppExit(t *testing.T) {
	t.Setenv("XDG_CONFIG_HOME", t.TempDir())

	// 1. Unsupported harness fails cleanly.
	if _, err := execCmd(t, []string{"push-bridge", "--harness", "unknown-app", "--once"}, ""); err == nil || !strings.Contains(err.Error(), "unsupported push-bridge harness") {
		t.Fatalf("expected unsupported harness error, got %v", err)
	}

	// 2. Non-App Antigravity CLI runtime exits cleanly with code 0.
	t.Setenv(hooks.EnvAntigravityAppDataDir, "/tmp/antigravity-cli")
	if _, err := execCmd(t, []string{"push-bridge", "--once"}, ""); err != nil {
		t.Fatalf("expected clean exit 0 inside antigravity-cli runtime, got %v", err)
	}
}

type atomicBool struct {
	mu sync.Mutex
	v  bool
}

func (a *atomicBool) load() bool {
	a.mu.Lock()
	defer a.mu.Unlock()
	return a.v
}

func (a *atomicBool) store(v bool) {
	a.mu.Lock()
	defer a.mu.Unlock()
	a.v = v
}
