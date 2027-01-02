package cli

import (
	"bytes"
	"encoding/json"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"testing"

	"github.com/spf13/pflag"

	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/protocol"
)

func execCmd(t *testing.T, args []string, stdin string) (string, error) {
	t.Helper()
	root := NewRootCmd()
	var stdout, stderr bytes.Buffer
	root.SetOut(&stdout)
	root.SetErr(&stderr)
	if stdin != "" {
		root.SetIn(strings.NewReader(stdin))
	}
	root.SetArgs(args)
	err := root.Execute()
	return stdout.String(), err
}

func TestAllNineteenSubcommandsRegisteredAndFlagConflictsEnforced(t *testing.T) {
	root := NewRootCmd()
	expected := []string{
		"serve", "status", "activity", "query", "unread", "send", "wait",
		"revoke", "ack", "messages", "cancel-waiter", "config", "hook",
		"setup", "launch", "mcp-proxy", "preview", "session-title", "push-bridge",
	}
	found := map[string]bool{}
	for _, c := range root.Commands() {
		found[c.Name()] = true
	}
	for _, name := range expected {
		if !found[name] {
			t.Errorf("missing expected subcommand %q", name)
		}
	}

	// Top-level serve flags before a subcommand must be rejected.
	_, err := execCmd(t, []string{"--port", "8888", "config", "print-default"}, "")
	if err == nil || !strings.Contains(err.Error(), "top-level serve option") {
		t.Fatalf("expected top-level serve override error, got %v", err)
	}

	// Mutual exclusion: send --body vs --stdin.
	_, err = execCmd(t, []string{"send", "peer", "--body", "hi", "--stdin"}, "")
	if err == nil {
		t.Fatal("expected error when combining --body and --stdin")
	}

	// Mutual exclusion: unread --include-body vs --no-body.
	_, err = execCmd(t, []string{"unread", "--include-body", "--no-body"}, "")
	if err == nil {
		t.Fatal("expected error when combining --include-body and --no-body")
	}

	// Mutual exclusion: messages --peer vs --to.
	_, err = execCmd(t, []string{"messages", "--peer", "alice", "--to", "bob"}, "")
	if err == nil {
		t.Fatal("expected error when combining --peer and --to")
	}

	// Mutual exclusion: cancel-waiter <session> vs --all.
	_, err = execCmd(t, []string{"cancel-waiter", "alice", "--all"}, "")
	if err == nil {
		t.Fatal("expected error when combining <session_id> and --all")
	}

	// Requires: status --from without --message.
	_, err = execCmd(t, []string{"status", "--from", "alice"}, "")
	if err == nil {
		t.Fatal("expected error for status --from without --message")
	}

	// Requires: send --ack-timeout-seconds without --require-ack.
	_, err = execCmd(t, []string{"send", "peer", "hi", "--ack-timeout-seconds", "30"}, "")
	if err == nil {
		t.Fatal("expected error for --ack-timeout-seconds without --require-ack")
	}
}

func TestConfigSubcommandsAndExitCode2OnInvalidConfig(t *testing.T) {
	t.Setenv("XDG_CONFIG_HOME", t.TempDir())
	stdout, err := execCmd(t, []string{"config", "print-default"}, "")
	if err != nil || !strings.Contains(stdout, "server:") {
		t.Fatalf("config print-default failed: err=%v out=%q", err, stdout)
	}

	stdout, err = execCmd(t, []string{"config", "schema"}, "")
	if err != nil || !strings.Contains(stdout, "properties:") {
		t.Fatalf("config schema failed: err=%v", err)
	}

	// Valid config check exits 0.
	_, err = execCmd(t, []string{"config", "check"}, "")
	if err != nil {
		t.Fatalf("config check failed on defaults: %v", err)
	}

	// Invalid config file exits with code 2.
	badCfg := filepath.Join(t.TempDir(), "bad.yaml")
	if err := os.WriteFile(badCfg, []byte("server:\n  port: 999999\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	_, err = execCmd(t, []string{"config", "check", "--config", badCfg}, "")
	if ExitCode(err) != 2 {
		t.Fatalf("expected exit code 2 for invalid config, got %d (err=%v)", ExitCode(err), err)
	}

	// Removed --storage-backend flag must be rejected.
	if _, err := execCmd(t, []string{"config", "check", "--storage-backend", "bbolt"}, ""); err == nil {
		t.Fatal("expected removed --storage-backend flag to fail")
	}

	// Explicit empty flag overrides must not be ignored.
	for _, flagArgs := range [][]string{
		{"config", "check", "--host", ""},
		{"config", "check", "--mcp-path", ""},
		{"config", "check", "--system-config", ""},
		{"config", "check", "--config", ""},
		{"config", "check", "--config", "   "},
	} {
		if _, err := execCmd(t, flagArgs, ""); ExitCode(err) != 2 {
			t.Fatalf("expected exit code 2 for %v, got %d (err=%v)", flagArgs, ExitCode(err), err)
		}
	}
	if _, err := execCmd(t, []string{"preview", "--config", ""}, ""); err == nil {
		t.Fatal("expected preview --config '' to fail")
	}
	if _, err := execCmd(t, []string{"preview", "--system-config", ""}, ""); err == nil {
		t.Fatal("expected preview --system-config '' to fail")
	}
}

func TestFlagOverridesHonorExplicitEmptyValues(t *testing.T) {
	var serve ServeOverrides
	serveFS := pflag.NewFlagSet("serve", pflag.ContinueOnError)
	serve.AddFlags(serveFS)
	if err := serveFS.Parse([]string{"--host", "", "--mcp-path", "", "--log-level", "", "--system-config", "", "--config", "", "--port", "0", "--ttl-seconds", "0"}); err != nil {
		t.Fatalf("parse serve flags: %v", err)
	}
	so := serve.ToFlagOverrides()
	if so.Host == nil || *so.Host != "" || so.MCPPath == nil || *so.MCPPath != "" || so.LogLevel == nil || *so.LogLevel != "" || so.SystemConfig == nil || *so.SystemConfig != "" {
		t.Fatalf("expected explicit empty string overrides on ServeOverrides, got %+v", so)
	}
	if so.Port == nil || *so.Port != 0 || so.TTLSeconds == nil || *so.TTLSeconds != 0 {
		t.Fatalf("expected explicit zero integer overrides on ServeOverrides, got %+v", so)
	}
	if serveCfgPtr := serve.ConfigPathPtr(); serveCfgPtr == nil || *serveCfgPtr != "" {
		t.Fatalf("expected non-nil empty ServeOverrides.ConfigPathPtr when --config '' passed, got %v", serveCfgPtr)
	}

	var brokerURL BrokerURLArgs
	urlFS := pflag.NewFlagSet("url", pflag.ContinueOnError)
	brokerURL.AddFlags(urlFS)
	if err := urlFS.Parse([]string{"--system-config", "", "--config", "", "--host", "", "--port", "0", "--mcp-path", ""}); err != nil {
		t.Fatalf("parse broker URL flags: %v", err)
	}
	uo := brokerURL.ToFlagOverrides()
	if uo.SystemConfig == nil || *uo.SystemConfig != "" || uo.Host == nil || *uo.Host != "" || uo.MCPPath == nil || *uo.MCPPath != "" || uo.Port == nil || *uo.Port != 0 {
		t.Fatalf("expected explicit empty overrides on BrokerURLArgs, got %+v", uo)
	}
	cfgPtr := brokerURL.ConfigPathPtr()
	if cfgPtr == nil || *cfgPtr != "" {
		t.Fatalf("expected non-nil empty ConfigPathPtr when --config '' passed, got %v", cfgPtr)
	}
}

func TestSetupDryRunSubcommand(t *testing.T) {
	home := t.TempDir()
	t.Setenv("HOME", home)
	stdout, err := execCmd(t, []string{"setup", "--dry-run", "--clients", "claude,claude-code,agy,claude"}, "")
	if err != nil {
		t.Fatalf("setup --dry-run failed: %v", err)
	}
	if !strings.Contains(stdout, "would write:") || !strings.Contains(stdout, "SKILL.md") {
		t.Fatalf("unexpected setup --dry-run output:\n%s", stdout)
	}
	seenLines := map[string]bool{}
	for line := range strings.SplitSeq(strings.TrimSpace(stdout), "\n") {
		if seenLines[line] {
			t.Fatalf("duplicate planned line in setup --dry-run output: %q\nfull output:\n%s", line, stdout)
		}
		seenLines[line] = true
	}
}

func TestHookSubcommandsViaCLI(t *testing.T) {
	dir := t.TempDir()
	transcript := filepath.Join(dir, "transcript.jsonl")
	if err := os.WriteFile(transcript, []byte("{\"type\":\"custom-title\",\"customTitle\":\"cli-peer\"}\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	payload, _ := json.Marshal(map[string]any{
		"tool_name":       "mcp__agentelegraph__register",
		"tool_input":      map[string]any{},
		"cwd":             "/work/repo",
		"transcript_path": transcript,
	})
	stdout, err := execCmd(t, []string{"hook", "claude-pre-register"}, string(payload))
	if err != nil {
		t.Fatalf("hook claude-pre-register failed: %v", err)
	}
	if !strings.Contains(stdout, `"permissionDecision":"allow"`) || !strings.Contains(stdout, `"session_id":"cli-peer"`) {
		t.Fatalf("unexpected hook output: %s", stdout)
	}

	// Antigravity pre-register on non-broker tool emits {"decision":"allow"}.
	agyOut, err := execCmd(t, []string{"hook", "antigravity-pre-register"}, `{"tool_name":"read_file","tool_input":{}}`)
	if err != nil {
		t.Fatalf("hook antigravity-pre-register failed: %v", err)
	}
	if strings.TrimSpace(agyOut) != `{"decision":"allow"}` {
		t.Fatalf("unexpected agy hook output: %q", agyOut)
	}

	// Retired grok-pre-register / grok-post-register aliases must be absent from both fast dispatch and Cobra.
	for _, retired := range []string{"grok-pre-register", "grok-post-register"} {
		if handled, _ := tryFastHookDispatch([]string{"hook", retired}); handled {
			t.Fatalf("retired alias %q was still matched by tryFastHookDispatch", retired)
		}
		if _, err := execCmd(t, []string{"hook", retired}, `{}`); err == nil {
			t.Fatalf("retired alias %q unexpectedly succeeded in Cobra", retired)
		}
	}
}

func TestStatusAndQueryAgainstMockBroker(t *testing.T) {
	t.Setenv("XDG_CONFIG_HOME", t.TempDir())
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		switch r.URL.Path {
		case "/healthz":
			_ = json.NewEncoder(w).Encode(protocol.NewHealthResponseOK("0.7.0", 1, 0, 0, 1))
		case "/query":
			env := query.NewCommandEnvelope(query.QueryResponse{
				View:     query.QueryViewSessions,
				Sessions: []query.SessionQueryRow{},
			})
			_ = json.NewEncoder(w).Encode(env)
		default:
			w.WriteHeader(http.StatusNotFound)
			_ = json.NewEncoder(w).Encode(protocol.NewApiErrorResponse("not found"))
		}
	}))
	defer srv.Close()

	host, portStr, err := net.SplitHostPort(strings.TrimPrefix(srv.URL, "http://"))
	if err != nil {
		t.Fatal(err)
	}
	if _, err := strconv.Atoi(portStr); err != nil {
		t.Fatal(err)
	}

	stdout, err := execCmd(t, []string{"status", "--host", host, "--port", portStr, "--json"}, "")
	if err != nil {
		// Inside strict network-isolated sandboxes, loopback dial may be blocked; skip only in that case.
		if strings.Contains(err.Error(), "operation not permitted") {
			t.Skipf("loopback connect blocked by sandbox: %v", err)
		}
		t.Fatalf("status --json failed: %v", err)
	}
	if !strings.Contains(stdout, `"status": "ok"`) {
		t.Fatalf("unexpected status JSON: %s", stdout)
	}

	qOut, err := execCmd(t, []string{"query", "sessions", "--host", host, "--port", portStr}, "")
	if err != nil {
		t.Fatalf("query sessions failed: %v", err)
	}
	if !strings.Contains(qOut, "No matching sessions.") {
		t.Fatalf("unexpected query output: %q", qOut)
	}
}
