package conformance

import (
	"encoding/json"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"testing"
	"time"
)

func TestConfigSubcommands(t *testing.T) {
	bin := binaryPath(t)
	root := t.TempDir()

	// 1. config print-default
	stdout, stderr, code := runCLI(t, bin, root, nil, "", "config", "print-default")
	if code != 0 || !strings.Contains(stdout, "server:") {
		t.Fatalf("config print-default: code=%d stderr=%q stdout=%q", code, stderr, stdout)
	}

	// 2. config schema
	stdout, stderr, code = runCLI(t, bin, root, nil, "", "config", "schema")
	if code != 0 || !strings.Contains(stdout, "$schema") {
		t.Fatalf("config schema: code=%d stderr=%q stdout=%q", code, stderr, stdout)
	}

	// 3. config check (valid) -> exit 0
	validCfg := renderFixture(t, "basic.yaml",
		"__PORT__", "7337",
		"__BBOLT_PATH__", filepath.Join(root, "broker.bbolt"),
		"__ADMIN_TOKEN_ENV__", testAdminTokenEnv,
	)
	_, stderr, code = runCLI(t, bin, root, map[string]string{testAdminTokenEnv: testAdminTokenVal}, "", "config", "check", "--config", validCfg)
	if code != 0 {
		t.Fatalf("config check valid: want exit 0, got %d stderr=%q", code, stderr)
	}

	// 4. config check (invalid) -> exit 2
	invalidCfg := renderFixture(t, "invalid_config.yaml")
	_, _, code = runCLI(t, bin, root, nil, "", "config", "check", "--config", invalidCfg)
	if code != 2 {
		t.Fatalf("config check invalid: want exit 2, got %d", code)
	}

	// 5. config show -> reflects overridden port and never prints secret value
	overrideCfg := renderFixture(t, "basic.yaml",
		"__PORT__", "7447",
		"__BBOLT_PATH__", filepath.Join(root, "broker.bbolt"),
		"__ADMIN_TOKEN_ENV__", testAdminTokenEnv,
	)
	stdout, stderr, code = runCLI(t, bin, root, map[string]string{testAdminTokenEnv: testAdminTokenVal}, "", "config", "show", "--config", overrideCfg)
	if code != 0 {
		t.Fatalf("config show: code=%d stderr=%q", code, stderr)
	}
	if !strings.Contains(stdout, "7447") {
		t.Fatalf("config show did not include overridden port 7447:\n%s", stdout)
	}
	if strings.Contains(stdout, testAdminTokenVal) {
		t.Fatalf("config show leaked resolved admin token secret")
	}
}

func TestLaunchPTYFixtures(t *testing.T) {
	bin := binaryPath(t)
	bp := startBroker(t, startBrokerOptions{})
	root := t.TempDir()

	fixtureHealthy, err := filepath.Abs(filepath.Join("..", "fixtures", "launch", "launch_healthy_ok.sh"))
	if err != nil {
		t.Fatal(err)
	}
	fixtureTarget, err := filepath.Abs(filepath.Join("..", "fixtures", "launch", "launch_target_ok.sh"))
	if err != nil {
		t.Fatal(err)
	}

	// 1. launch --check-broker against healthy broker executes fixture script
	stdout, stderr, code := runCLI(t, bin, root, nil, "",
		"launch", "claude",
		"--host", "127.0.0.1",
		"--port", strconv.Itoa(bp.port),
		"--bin", fixtureHealthy,
		"--name", "launch-conformance",
		"--no-prompt-name",
		"--check-broker",
		"--", "--hello", "world",
	)
	if code != 0 {
		t.Fatalf("launch healthy fixture: code=%d stdout=%q stderr=%q", code, stdout, stderr)
	}
	if !strings.Contains(stdout, "HEALTHY_LAUNCH:") {
		t.Fatalf("expected HEALTHY_LAUNCH output, got stdout=%q stderr=%q", stdout, stderr)
	}

	// 2. launch --no-agentelegraph bypasses broker and runs target fixture
	stdout, stderr, code = runCLI(t, bin, root, nil, "",
		"launch", "agy",
		"--no-agentelegraph",
		"--bin", fixtureTarget,
		"--", "--arg1",
	)
	if code != 0 || !strings.Contains(stdout, "TARGET_OK:") {
		t.Fatalf("launch --no-agentelegraph: code=%d stdout=%q stderr=%q", code, stdout, stderr)
	}

	// 3. launch --check-broker against closed port exits 69 (EX_UNAVAILABLE)
	closedPort := freeTCPPort(t)
	_, _, code = runCLI(t, bin, root, nil, "",
		"launch", "agy",
		"--host", "127.0.0.1",
		"--port", strconv.Itoa(closedPort),
		"--bin", fixtureHealthy,
		"--name", "closed-port-test",
		"--no-prompt-name",
		"--check-broker",
		"--healthz-timeout-ms", "200",
		"--dry-run",
	)
	if code != 69 {
		t.Fatalf("launch --check-broker closed port: want exit 69, got %d", code)
	}
}

func TestHarnessHooksAndLatency(t *testing.T) {
	bin := binaryPath(t)
	root := t.TempDir()

	// Create a minimal Codex rollout JSONL file for codex-check-session
	rolloutPath := filepath.Join(root, "rollout.jsonl")
	rolloutLine := `{"type":"session_meta","payload":{"id":"codex-1","title":"codex-peer"}}` + "\n"
	if err := os.WriteFile(rolloutPath, []byte(rolloutLine), 0o600); err != nil {
		t.Fatal(err)
	}

	claudePreInput := `{"tool_name":"mcp__agentelegraph__register","tool_input":{"vendor":"claude-code","workspace":"/tmp/ws","session_id":"claude-peer"}}`
	claudePostInput := `{"tool_name":"mcp__agentelegraph__register","tool_input":{"session_id":"claude-peer"},"tool_response":{"session_id":"claude-peer","session_secret":"hook-test-secret-001"}}`
	claudeWaitInput := `{"tool_name":"mcp__agentelegraph__wait","tool_response":{"messages":[]}}`
	claudeSessionInput := `{"session_id":"claude-sess-1","cwd":"/tmp/ws"}`
	claudePromptInput := `{"session_id":"claude-sess-1","prompt":"hello"}`

	agyPreInput := `{"tool_name":"mcp_agentelegraph_broker_register","tool_input":{"vendor":"antigravity","workspace":"/tmp/ws","session_id":"agy-peer"}}`
	agyPostInput := `{"tool_name":"mcp_agentelegraph_broker_register","tool_input":{"session_id":"agy-peer"},"tool_response":{"session_id":"agy-peer","session_secret":"hook-test-secret-002"}}`
	agyEmptyInput := `{}`

	codexSessionInput := `{"session_id":"codex-sess-1","cwd":"/tmp/ws","transcript_path":"` + rolloutPath + `"}`
	codexPromptInput := `{"session_id":"codex-sess-1","cwd":"/tmp/ws","prompt":"hello"}`
	codexPreInput := `{"session_id":"codex-sess-1","cwd":"/tmp/ws","transcript_path":"` + rolloutPath + `","tool_name":"mcp__agentelegraph__register","tool_input":{"vendor":"codex","workspace":"/tmp/ws","session_id":"codex-peer"}}`
	codexPostInput := `{"session_id":"codex-sess-1","cwd":"/tmp/ws","transcript_path":"` + rolloutPath + `","tool_name":"mcp__agentelegraph__register","tool_input":{"session_id":"codex-peer"},"tool_response":{"session_id":"codex-peer","session_secret":"hook-test-secret-003"}}`

	grokSessionInput := `{"sessionId":"grok-sess-1","cwd":"/tmp/ws"}`
	grokPromptInput := `{"sessionId":"grok-sess-1","cwd":"/tmp/ws","prompt":"hello"}`
	grokPreInput := `{"sessionId":"grok-sess-1","cwd":"/tmp/ws","toolName":"agentelegraph__send","toolInput":{"to_session":"peer","body":"hi"}}`
	grokPostInput := `{"sessionId":"grok-sess-1","cwd":"/tmp/ws","toolName":"agentelegraph__register","toolInput":{"session_id":"grok-peer"},"toolResult":{"session":{"session_id":"grok-peer"},"session_secret":"hook-test-secret-004"}}`

	cases := []struct {
		name       string
		args       []string
		stdin      string
		expectJSON bool
	}{
		{name: "claude-session-start", args: []string{"hook", "claude-session-start"}, stdin: claudeSessionInput},
		{name: "claude-prompt-submit", args: []string{"hook", "claude-prompt-submit"}, stdin: claudePromptInput},
		{name: "claude-pre-register", args: []string{"hook", "claude-pre-register"}, stdin: claudePreInput},
		{name: "claude-post-register", args: []string{"hook", "claude-post-register"}, stdin: claudePostInput},
		{name: "claude-post-wait-for-message", args: []string{"hook", "claude-post-wait-for-message"}, stdin: claudeWaitInput},
		{name: "antigravity-session-start", args: []string{"hook", "antigravity-session-start"}, stdin: agyEmptyInput, expectJSON: true},
		{name: "antigravity-prompt-submit", args: []string{"hook", "antigravity-prompt-submit"}, stdin: agyEmptyInput, expectJSON: true},
		{name: "antigravity-pre-register", args: []string{"hook", "antigravity-pre-register"}, stdin: agyPreInput, expectJSON: true},
		{name: "antigravity-post-register", args: []string{"hook", "antigravity-post-register"}, stdin: agyPostInput, expectJSON: true},
		{name: "antigravity-post-invocation", args: []string{"hook", "antigravity-post-invocation"}, stdin: agyEmptyInput, expectJSON: true},
		{name: "antigravity-stop", args: []string{"hook", "antigravity-stop"}, stdin: agyEmptyInput, expectJSON: true},
		{name: "codex-check-session", args: []string{"hook", "codex-check-session", "--rollout", rolloutPath, "--session-id", "codex-peer"}},
		{name: "codex-session-start", args: []string{"hook", "codex-session-start"}, stdin: codexSessionInput, expectJSON: true},
		{name: "codex-prompt-submit", args: []string{"hook", "codex-prompt-submit"}, stdin: codexPromptInput},
		{name: "codex-pre-tool-use", args: []string{"hook", "codex-pre-tool-use"}, stdin: codexPreInput, expectJSON: true},
		{name: "codex-post-tool-use", args: []string{"hook", "codex-post-tool-use"}, stdin: codexPostInput},
		{name: "grok-session-start", args: []string{"hook", "grok-session-start"}, stdin: grokSessionInput},
		{name: "grok-prompt-submit", args: []string{"hook", "grok-prompt-submit"}, stdin: grokPromptInput},
		{name: "grok-pre-tool-use", args: []string{"hook", "grok-pre-tool-use"}, stdin: grokPreInput},
		{name: "grok-post-tool-use", args: []string{"hook", "grok-post-tool-use"}, stdin: grokPostInput},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			stdout, stderr, code := runCLI(t, bin, root, nil, tc.stdin, tc.args...)
			if code != 0 {
				t.Fatalf("hook %s failed: code=%d stdout=%q stderr=%q", tc.name, code, stdout, stderr)
			}
			if tc.expectJSON {
				trimmed := strings.TrimSpace(stdout)
				if trimmed == "" || !json.Valid([]byte(trimmed)) {
					t.Fatalf("hook %s expected valid JSON stdout, got %q", tc.name, stdout)
				}
			}
		})
	}

	// Measure fast-path hook latency across 15 invocations (informational + generous sandbox ceiling)
	const samples = 15
	durations := make([]time.Duration, 0, samples)
	for i := 0; i < samples; i++ {
		start := time.Now()
		_, stderr, code := runCLI(t, bin, root, map[string]string{"AGENTELEGRAPH_DISABLE": "1"}, claudePreInput, "hook", "claude-pre-register")
		elapsed := time.Since(start)
		if code != 0 {
			t.Fatalf("latency sample %d failed: code=%d stderr=%q", i, code, stderr)
		}
		durations = append(durations, elapsed)
	}
	slices.Sort(durations)
	p95 := durations[(len(durations)*95)/100]
	t.Logf("hook claude-pre-register p50=%s p95=%s max=%s (n=%d)", durations[len(durations)/2], p95, durations[len(durations)-1], samples)
}
