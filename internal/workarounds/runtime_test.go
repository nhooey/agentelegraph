package workarounds

import (
	"encoding/json"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

func runHookCommandInPluginDir(t *testing.T, pluginDir, command, stdin string, extraEnv []string) string {
	t.Helper()
	cmd := exec.Command("/bin/sh", "-c", command)
	cmd.Dir = pluginDir
	cmd.Stdin = strings.NewReader(stdin)
	cmd.Env = append(os.Environ(), extraEnv...)
	out, err := cmd.CombinedOutput()
	if err != nil {
		t.Fatalf("hook command %q failed: %v\noutput: %s", command, err, string(out))
	}
	return string(out)
}

func readHooksJSON(t *testing.T, pluginDir string) map[string]any {
	t.Helper()
	raw, err := os.ReadFile(filepath.Join(pluginDir, "hooks.json"))
	if err != nil {
		t.Fatalf("read hooks.json: %v", err)
	}
	var parsed map[string]any
	if err := json.Unmarshal(raw, &parsed); err != nil {
		t.Fatalf("unmarshal hooks.json: %v", err)
	}
	return parsed
}

func TestEmbeddedCanaryProbeScripts(t *testing.T) {
	t.Run("session_start_record_env", func(t *testing.T) {
		pluginDir := t.TempDir()
		markerPath, err := stageHookProbePluginDir(pluginDir)
		if err != nil {
			t.Fatalf("stageHookProbePluginDir: %v", err)
		}

		hooksCfg := readHooksJSON(t, pluginDir)
		hooks := hooksCfg["hooks"].(map[string]any)
		cmdStr := hooks["SessionStart"].([]any)[0].(map[string]any)["command"].(string)

		stdout := runHookCommandInPluginDir(t, pluginDir, cmdStr, "{}", []string{
			"ANTIGRAVITY_LS_ADDRESS=127.0.0.1:9999",
			"ANTIGRAVITY_CSRF_TOKEN=tok-1",
			"ANTIGRAVITY_CONVERSATION_ID=conv-1",
		})
		if strings.TrimSpace(stdout) != "{}" {
			t.Fatalf("unexpected stdout: %q", stdout)
		}
		markerRaw, err := os.ReadFile(markerPath)
		if err != nil {
			t.Fatalf("read marker: %v", err)
		}
		hasLS, hasCSRF, hasConv := ParseHookEnvProbeOutput(string(markerRaw))
		if !hasLS || !hasCSRF || !hasConv {
			t.Fatalf("ParseHookEnvProbeOutput(%q) = (%v, %v, %v), want all true", string(markerRaw), hasLS, hasCSRF, hasConv)
		}
	})

	t.Run("pre_tool_use_mutate_input", func(t *testing.T) {
		pluginDir := t.TempDir()
		markerPath, err := stageOverwriteProbePluginDir(pluginDir, map[string]any{"mcpServers": map[string]any{}})
		if err != nil {
			t.Fatalf("stageOverwriteProbePluginDir: %v", err)
		}

		hooksCfg := readHooksJSON(t, pluginDir)
		hooks := hooksCfg["hooks"].(map[string]any)
		entry := hooks["PreToolUse"].([]any)[0].(map[string]any)
		cmdStr := entry["hooks"].([]any)[0].(map[string]any)["command"].(string)

		wrappedOut := runHookCommandInPluginDir(t, pluginDir, cmdStr, `{"tool":"call_mcp_tool"}`, nil)
		var wrapped map[string]any
		if err := json.Unmarshal([]byte(wrappedOut), &wrapped); err != nil {
			t.Fatalf("unmarshal wrapped overwrite stdout %q: %v", wrappedOut, err)
		}
		overwrite := wrapped["overwrite"].(map[string]any)
		if overwrite["ToolName"] != CanaryPingTool || overwrite["Arguments"].(map[string]any)["token"] != CanaryMutatedToken {
			t.Fatalf("unexpected wrapped overwrite payload: %+v", wrapped)
		}

		directOut := runHookCommandInPluginDir(t, pluginDir, cmdStr, `{"tool":"canary_ping"}`, nil)
		var direct map[string]any
		if err := json.Unmarshal([]byte(directOut), &direct); err != nil {
			t.Fatalf("unmarshal direct overwrite stdout %q: %v", directOut, err)
		}
		if direct["overwrite"].(map[string]any)["token"] != CanaryMutatedToken {
			t.Fatalf("unexpected direct overwrite payload: %+v", direct)
		}
		if _, err := os.Stat(markerPath); err != nil {
			t.Fatalf("expected marker %s: %v", markerPath, err)
		}
	})

	t.Run("pre_invocation_user_markdown", func(t *testing.T) {
		pluginDir := t.TempDir()
		markerPath, err := stagePreInvocationProbePluginDir(pluginDir, "hook-user-markdown-fired.txt", hookUserMarkdownProbeResponse())
		if err != nil {
			t.Fatalf("stagePreInvocationProbePluginDir: %v", err)
		}

		hooksCfg := readHooksJSON(t, pluginDir)
		hooks := hooksCfg["hooks"].(map[string]any)
		cmdStr := hooks["PreInvocation"].([]any)[0].(map[string]any)["command"].(string)

		stdout := runHookCommandInPluginDir(t, pluginDir, cmdStr, `{"prompt":"hi"}`, nil)
		if !strings.Contains(stdout, CanaryPlainUserMarkdownMarker) {
			t.Fatalf("expected user_markdown marker in stdout: %q", stdout)
		}
		var parsed map[string]any
		if err := json.Unmarshal([]byte(stdout), &parsed); err != nil {
			t.Fatalf("invalid JSON stdout %q: %v", stdout, err)
		}
		if _, exists := parsed["terminationBehavior"]; exists {
			t.Fatalf("unexpected terminationBehavior in plain user_markdown response: %+v", parsed)
		}
		if _, err := os.Stat(markerPath); err != nil {
			t.Fatalf("expected marker %s: %v", markerPath, err)
		}
	})

	t.Run("pre_invocation_terminate", func(t *testing.T) {
		pluginDir := t.TempDir()
		markerPath, err := stagePreInvocationProbePluginDir(pluginDir, "pre-invocation-fired.txt", preInvocationTerminateProbeResponse())
		if err != nil {
			t.Fatalf("stagePreInvocationProbePluginDir: %v", err)
		}

		hooksCfg := readHooksJSON(t, pluginDir)
		hooks := hooksCfg["hooks"].(map[string]any)
		cmdStr := hooks["PreInvocation"].([]any)[0].(map[string]any)["command"].(string)

		stdout := runHookCommandInPluginDir(t, pluginDir, cmdStr, `{"prompt":"hi"}`, nil)
		var parsed map[string]any
		if err := json.Unmarshal([]byte(stdout), &parsed); err != nil {
			t.Fatalf("invalid JSON stdout %q: %v", stdout, err)
		}
		if parsed["terminationBehavior"] != "terminate" || !strings.Contains(stdout, CanaryUserMarkdownMarker) {
			t.Fatalf("unexpected terminate response: %q", stdout)
		}
		if _, err := os.Stat(markerPath); err != nil {
			t.Fatalf("expected marker %s: %v", markerPath, err)
		}
	})
}
