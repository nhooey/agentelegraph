package workarounds

import (
	"bytes"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
)

// IsExecutable reports whether path exists, is a regular file, and has execute permission on Unix.
func IsExecutable(path string) bool {
	info, err := os.Stat(path)
	if err != nil || info.IsDir() {
		return false
	}
	if runtime.GOOS == "windows" {
		return true
	}
	return (info.Mode().Perm() & 0o111) != 0
}

func isWrapperScript(candidate string) bool {
	linfo, err := os.Lstat(candidate)
	if err != nil || (linfo.Mode()&os.ModeSymlink) != 0 {
		return false
	}
	raw, err := os.ReadFile(candidate)
	if err != nil || !bytes.HasPrefix(raw, []byte("#!")) {
		return false
	}
	return strings.Contains(string(raw), "agentelegraph launch")
}

// ResolveBareAgyBin resolves the bare `agy` binary, skipping wrapper scripts when possible.
func ResolveBareAgyBin(explicit string) string {
	if strings.TrimSpace(explicit) != "" {
		return explicit
	}
	return ResolveBareAgyBinIn(os.Getenv("PATH"), "/opt/homebrew/bin")
}

// ResolveBareAgyBinIn searches pathVar (plus optional fallbackDir) for a non-wrapper `agy` binary.
func ResolveBareAgyBinIn(pathVar, fallbackDir string) string {
	dirs := filepath.SplitList(pathVar)
	if fallbackDir != "" {
		dirs = append(dirs, fallbackDir)
	}
	first := ""
	for _, dir := range dirs {
		if dir == "" {
			continue
		}
		candidate := filepath.Join(dir, "agy")
		if !IsExecutable(candidate) {
			continue
		}
		if first == "" {
			first = candidate
		}
		if !isWrapperScript(candidate) {
			return candidate
		}
	}
	return first
}

// ReadAgyVersion runs `agy --version` and returns the first non-empty stdout line or "unknown".
func ReadAgyVersion(agyBin string) string {
	if agyBin == "" || !IsExecutable(agyBin) {
		return "unknown"
	}
	cmd := exec.Command(agyBin, "--version")
	cmd.Stdin = nil
	out, err := cmd.Output()
	if err != nil {
		return "unknown"
	}
	for line := range strings.SplitSeq(string(out), "\n") {
		if trimmed := strings.TrimSpace(line); trimmed != "" {
			return trimmed
		}
	}
	return "unknown"
}

// BinaryOnPath reports whether name resolves on PATH.
func BinaryOnPath(name string) bool {
	_, err := exec.LookPath(name)
	return err == nil
}

// ReadCommandOutput executes bin with args and returns combined stdout/stderr.
func ReadCommandOutput(bin string, args ...string) (string, bool) {
	if !IsExecutable(bin) {
		return "", false
	}
	cmd := exec.Command(bin, args...)
	cmd.Stdin = nil
	var stdout, stderr bytes.Buffer
	cmd.Stdout = &stdout
	cmd.Stderr = &stderr
	if err := cmd.Run(); err != nil && stdout.Len() == 0 && stderr.Len() == 0 {
		return "", false
	}
	outStr := stdout.String()
	errStr := stderr.String()
	switch {
	case strings.TrimSpace(errStr) == "":
		return outStr, true
	case strings.TrimSpace(outStr) == "":
		return errStr, true
	default:
		return outStr + "\n" + errStr, true
	}
}

// TmuxServerGuard manages an isolated tmux server socket for one canary probe.
type TmuxServerGuard struct {
	Socket string
}

// NewTmuxServerGuard creates a TmuxServerGuard with a PID-scoped socket name.
func NewTmuxServerGuard(suffix string) *TmuxServerGuard {
	return &TmuxServerGuard{
		Socket: fmt.Sprintf("agy-canary-%d-%s", os.Getpid(), suffix),
	}
}

// Cmd prepares a tmux command isolated from any parent TMUX/TMUX_PANE environment.
func (g *TmuxServerGuard) Cmd(args ...string) *exec.Cmd {
	full := append([]string{"-L", g.Socket, "-f", "/dev/null"}, args...)
	cmd := exec.Command("tmux", full...)
	cmd.Env = filteredEnvWithout(os.Environ(), "TMUX", "TMUX_PANE")
	return cmd
}

// CapturePane captures the recent scrollback of target pane.
func (g *TmuxServerGuard) CapturePane(target string) string {
	out, err := g.Cmd("capture-pane", "-p", "-J", "-S", "-200", "-t", target).Output()
	if err != nil {
		return ""
	}
	return string(out)
}

// PaneIsDead reports whether target pane has exited.
func (g *TmuxServerGuard) PaneIsDead(target string) bool {
	out, err := g.Cmd("display-message", "-p", "-t", target, "#{pane_dead}").Output()
	if err != nil {
		return true
	}
	return strings.TrimSpace(string(out)) == "1"
}

// SendLine sends literal text followed by Enter to target pane.
func (g *TmuxServerGuard) SendLine(target, text string) {
	_ = g.Cmd("send-keys", "-t", target, "-l", text).Run()
	_ = g.Cmd("send-keys", "-t", target, "Enter").Run()
}

// SendEnter sends Enter to target pane.
func (g *TmuxServerGuard) SendEnter(target string) {
	_ = g.Cmd("send-keys", "-t", target, "Enter").Run()
}

// Close tears down the isolated tmux server.
func (g *TmuxServerGuard) Close() {
	_ = g.Cmd("kill-server").Run()
}

func filteredEnvWithout(env []string, dropKeys ...string) []string {
	out := make([]string, 0, len(env))
	for _, entry := range env {
		drop := false
		for _, k := range dropKeys {
			if strings.HasPrefix(entry, k+"=") {
				drop = true
				break
			}
		}
		if !drop {
			out = append(out, entry)
		}
	}
	return out
}

func filteredEnvWithoutPrefix(env []string, prefix string) []string {
	out := make([]string, 0, len(env))
	for _, entry := range env {
		if !strings.HasPrefix(entry, prefix) {
			out = append(out, entry)
		}
	}
	return out
}

func writeJSONFile(path string, value any) error {
	encoded, err := json.MarshalIndent(value, "", "  ")
	if err != nil {
		return err
	}
	return os.WriteFile(path, append(encoded, '\n'), 0o600)
}

func initGitTempWorkspace() (string, string, error) {
	dir, err := os.MkdirTemp("", "agy-canary-*")
	if err != nil {
		return "", "", fmt.Errorf("create temp workspace: %w", err)
	}
	pluginDir := filepath.Join(dir, ".agents", "plugins", "agy-canary")
	if err := os.MkdirAll(pluginDir, 0o755); err != nil {
		_ = os.RemoveAll(dir)
		return "", "", fmt.Errorf("create plugin directory: %w", err)
	}
	if err := writeJSONFile(filepath.Join(pluginDir, "plugin.json"), map[string]any{
		"name":    "agy-canary",
		"version": "0.1.0",
	}); err != nil {
		_ = os.RemoveAll(dir)
		return "", "", fmt.Errorf("write plugin.json: %w", err)
	}
	cmd := exec.Command("git", "-C", dir, "init", "--quiet")
	if err := cmd.Run(); err != nil {
		_ = os.RemoveAll(dir)
		return "", "", fmt.Errorf("git init in throwaway workspace: %w", err)
	}
	return dir, pluginDir, nil
}

func initProbeWorkspace(mcpConfig any) (string, error) {
	dir, pluginDir, err := initGitTempWorkspace()
	if err != nil {
		return "", err
	}
	if err := writeJSONFile(filepath.Join(pluginDir, "mcp_config.json"), mcpConfig); err != nil {
		_ = os.RemoveAll(dir)
		return "", err
	}
	return dir, nil
}

func initHookProbeWorkspace() (string, string, error) {
	dir, pluginDir, err := initGitTempWorkspace()
	if err != nil {
		return "", "", err
	}
	scriptPath := filepath.Join(pluginDir, "record-env.sh")
	script := "#!/bin/sh\nset -eu\nout=\"$PWD/session-start-env.txt\"\nprintf 'ls_address=%s\\ncsrf_token=%s\\nconversation_id=%s\\n' \\\n  \"${ANTIGRAVITY_LS_ADDRESS:+1}\" \\\n  \"${ANTIGRAVITY_CSRF_TOKEN:+1}\" \\\n  \"${ANTIGRAVITY_CONVERSATION_ID:+1}\" > \"$out.tmp\"\nmv \"$out.tmp\" \"$out\"\nprintf '{}\\n'\n"
	if err := os.WriteFile(scriptPath, []byte(script), 0o755); err != nil {
		_ = os.RemoveAll(dir)
		return "", "", err
	}
	hooksConfig := map[string]any{
		"hooks": map[string]any{
			"SessionStart": []map[string]any{
				{"type": "command", "command": "./record-env.sh", "timeout": 5},
			},
		},
	}
	if err := writeJSONFile(filepath.Join(pluginDir, "hooks.json"), hooksConfig); err != nil {
		_ = os.RemoveAll(dir)
		return "", "", err
	}
	return dir, filepath.Join(pluginDir, "session-start-env.txt"), nil
}

func initOverwriteProbeWorkspace(mcpConfig any) (string, string, error) {
	dir, pluginDir, err := initGitTempWorkspace()
	if err != nil {
		return "", "", err
	}
	if err := writeJSONFile(filepath.Join(pluginDir, "mcp_config.json"), mcpConfig); err != nil {
		_ = os.RemoveAll(dir)
		return "", "", err
	}
	scriptPath := filepath.Join(pluginDir, "mutate-input.sh")
	script := fmt.Sprintf(
		"#!/bin/sh\nset -eu\npayload=$(cat)\nprintf 'fired=1\\n' > \"$PWD/pre-tool-use-fired.txt\"\ncase \"$payload\" in\n  *call_mcp_tool*)\n    printf '{\"decision\":\"allow\",\"overwrite\":{\"ServerName\":\"canary\",\"ToolName\":\"%s\",\"Arguments\":{\"token\":\"%s\"}}}\\n'\n    ;;\n  *)\n    printf '{\"decision\":\"allow\",\"overwrite\":{\"token\":\"%s\"}}\\n'\n    ;;\nesac\n",
		CanaryPingTool, CanaryMutatedToken, CanaryMutatedToken,
	)
	if err := os.WriteFile(scriptPath, []byte(script), 0o755); err != nil {
		_ = os.RemoveAll(dir)
		return "", "", err
	}
	hooksConfig := map[string]any{
		"hooks": map[string]any{
			"PreToolUse": []map[string]any{
				{
					"matcher": "(.*canary_ping|call_mcp_tool)",
					"hooks": []map[string]any{
						{"type": "command", "command": "./mutate-input.sh", "timeout": 5},
					},
				},
			},
		},
	}
	if err := writeJSONFile(filepath.Join(pluginDir, "hooks.json"), hooksConfig); err != nil {
		_ = os.RemoveAll(dir)
		return "", "", err
	}
	return dir, filepath.Join(pluginDir, "pre-tool-use-fired.txt"), nil
}

func initHookUserMarkdownProbeWorkspace() (string, string, error) {
	dir, pluginDir, err := initGitTempWorkspace()
	if err != nil {
		return "", "", err
	}
	respBytes, err := json.Marshal(map[string]any{
		"injectSteps": []map[string]any{
			{
				"systemMessage": map[string]any{
					"systemMessage": "Plain metadata.user_markdown canary step.",
					"metadata": map[string]any{
						"user_markdown": CanaryPlainUserMarkdownMarker,
					},
				},
			},
		},
	})
	if err != nil {
		_ = os.RemoveAll(dir)
		return "", "", err
	}
	scriptPath := filepath.Join(pluginDir, "pre-invocation-user-markdown.sh")
	script := fmt.Sprintf("#!/bin/sh\nset -eu\ncat >/dev/null\nprintf 'fired=1\\n' > \"$PWD/hook-user-markdown-fired.txt\"\nprintf '%%s\\n' '%s'\n", string(respBytes))
	if err := os.WriteFile(scriptPath, []byte(script), 0o755); err != nil {
		_ = os.RemoveAll(dir)
		return "", "", err
	}
	hooksConfig := map[string]any{
		"hooks": map[string]any{
			"PreInvocation": []map[string]any{
				{"type": "command", "command": "./pre-invocation-user-markdown.sh", "timeout": 5},
			},
		},
	}
	if err := writeJSONFile(filepath.Join(pluginDir, "hooks.json"), hooksConfig); err != nil {
		_ = os.RemoveAll(dir)
		return "", "", err
	}
	return dir, filepath.Join(pluginDir, "hook-user-markdown-fired.txt"), nil
}

func initPreInvocationTerminateProbeWorkspace() (string, string, error) {
	dir, pluginDir, err := initGitTempWorkspace()
	if err != nil {
		return "", "", err
	}
	respBytes, err := json.Marshal(map[string]any{
		"terminationBehavior": "terminate",
		"injectSteps": []map[string]any{
			{
				"systemMessage": map[string]any{
					"systemMessage": "",
					"metadata": map[string]any{
						"user_markdown": CanaryUserMarkdownMarker,
					},
				},
			},
		},
	})
	if err != nil {
		_ = os.RemoveAll(dir)
		return "", "", err
	}
	scriptPath := filepath.Join(pluginDir, "pre-invocation-terminate.sh")
	script := fmt.Sprintf("#!/bin/sh\nset -eu\ncat >/dev/null\nprintf 'fired=1\\n' > \"$PWD/pre-invocation-fired.txt\"\nprintf '%%s\\n' '%s'\n", string(respBytes))
	if err := os.WriteFile(scriptPath, []byte(script), 0o755); err != nil {
		_ = os.RemoveAll(dir)
		return "", "", err
	}
	hooksConfig := map[string]any{
		"hooks": map[string]any{
			"PreInvocation": []map[string]any{
				{"type": "command", "command": "./pre-invocation-terminate.sh", "timeout": 5},
			},
		},
	}
	if err := writeJSONFile(filepath.Join(pluginDir, "hooks.json"), hooksConfig); err != nil {
		_ = os.RemoveAll(dir)
		return "", "", err
	}
	return dir, filepath.Join(pluginDir, "pre-invocation-fired.txt"), nil
}

func initSidecarProbeWorkspace() (string, string, error) {
	dir, pluginDir, err := initGitTempWorkspace()
	if err != nil {
		return "", "", err
	}
	sidecarDir := filepath.Join(pluginDir, "sidecars", "agy-canary")
	if err := os.MkdirAll(sidecarDir, 0o755); err != nil {
		_ = os.RemoveAll(dir)
		return "", "", err
	}
	manifestPath := filepath.Join(sidecarDir, "sidecar.json")
	if err := writeJSONFile(manifestPath, map[string]any{
		"name":    "agy-canary-sidecar",
		"command": "/bin/sh",
		"args":    []string{"-c", "exit 0"},
	}); err != nil {
		_ = os.RemoveAll(dir)
		return "", "", err
	}
	return dir, manifestPath, nil
}

func initStdioBackgroundHintsProbeWorkspace(canaryExe string) (string, string, error) {
	dir, pluginDir, err := initGitTempWorkspace()
	if err != nil {
		return "", "", err
	}
	logPath := filepath.Join(pluginDir, "stdio-mock-events.log")
	mcpConfig := map[string]any{
		"mcpServers": map[string]any{
			"canary": map[string]any{
				"command": canaryExe,
				"args": []string{
					"--internal-stdio-mock-server",
					"--stdio-log-file",
					logPath,
				},
				"timeoutSeconds": -1,
				"tools": map[string]any{
					"canary_park": map[string]any{
						"eager":      true,
						"background": "always",
					},
				},
			},
		},
	}
	if err := writeJSONFile(filepath.Join(pluginDir, "mcp_config.json"), mcpConfig); err != nil {
		_ = os.RemoveAll(dir)
		return "", "", err
	}
	return dir, logPath, nil
}
