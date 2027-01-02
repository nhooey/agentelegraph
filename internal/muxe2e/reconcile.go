package muxe2e

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io/fs"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"syscall"
	"time"

	"github.com/nhooey/agentelegraph"
	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/harness"
	"github.com/nhooey/agentelegraph/internal/protocol"
	"github.com/nhooey/agentelegraph/internal/setup"
)

// RoleLaunchArgs holds flags for the hidden `_role-launch` subcommand.
type RoleLaunchArgs struct {
	PIDFile string
	WorkDir string
	Envs    []string
	Command []string
}

var scrubbedRoleEnvVars = []string{
	"TMUX",
	"TMUX_PANE",
	"CMUX_WORKSPACE_ID",
	"CMUX_SURFACE_ID",
	"CLAUDECODE",
	"CLAUDE_SESSION_ID",
	"ANTIGRAVITY_CONVERSATION_ID",
	"ANTIGRAVITY_LS_ADDRESS",
	"ANTIGRAVITY_CSRF_TOKEN",
	"AGY_WRAPPED",
	"CODEX_CI",
	"CODEX_THREAD_ID",
	"GROK_SESSION_ID",
	"OPENCODE",
}

// RunRoleLaunch scrubs parent-agent and mux env vars, records PID, chdirs to WorkDir, and execs target.
func RunRoleLaunch(args RoleLaunchArgs) int {
	if len(args.Command) == 0 {
		_, _ = fmt.Fprintln(os.Stderr, "_role-launch: target command after -- is required")
		return ExitUsage
	}
	if err := os.WriteFile(args.PIDFile, []byte(fmt.Sprintf("%d\n", os.Getpid())), 0o600); err != nil {
		_, _ = fmt.Fprintf(os.Stderr, "_role-launch: write pid file %s: %v\n", args.PIDFile, err)
		return ExitFail
	}
	if err := os.Chdir(args.WorkDir); err != nil {
		_, _ = fmt.Fprintf(os.Stderr, "_role-launch: chdir %s: %v\n", args.WorkDir, err)
		return ExitFail
	}

	program, err := exec.LookPath(args.Command[0])
	if err != nil {
		_, _ = fmt.Fprintf(os.Stderr, "_role-launch: lookup %s: %v\n", args.Command[0], err)
		return ExitFail
	}

	scrub := make(map[string]bool, len(scrubbedRoleEnvVars))
	for _, k := range scrubbedRoleEnvVars {
		scrub[k] = true
	}
	envMap := map[string]string{}
	for _, entry := range os.Environ() {
		k, v, ok := strings.Cut(entry, "=")
		if !ok || scrub[k] {
			continue
		}
		envMap[k] = v
	}
	for _, entry := range args.Envs {
		if k, v, ok := strings.Cut(entry, "="); ok {
			envMap[k] = v
		} else if entry != "" {
			envMap[entry] = ""
		}
	}
	env := make([]string, 0, len(envMap))
	for k, v := range envMap {
		env = append(env, k+"="+v)
	}
	sort.Strings(env)

	if err := syscall.Exec(program, args.Command, env); err != nil {
		_, _ = fmt.Fprintf(os.Stderr, "_role-launch: exec %s: %v\n", program, err)
		return ExitFail
	}
	return ExitFail
}

func createSymlinkForce(target, linkPath string) error {
	if _, err := os.Lstat(linkPath); err == nil {
		_ = os.Remove(linkPath)
	}
	if err := os.Symlink(target, linkPath); err != nil {
		return RuntimeErr("symlink %s -> %s: %v", linkPath, target, err)
	}
	return nil
}

func pickEphemeralLoopbackPort() (uint16, error) {
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return 0, err
	}
	defer func() { _ = ln.Close() }()
	addr, ok := ln.Addr().(*net.TCPAddr)
	if !ok {
		return 0, fmt.Errorf("unexpected tcp addr %T", ln.Addr())
	}
	return uint16(addr.Port), nil
}

func ensureBrokerAdminToken(runDir string) (string, error) {
	tokenPath := BrokerAdminTokenPath(runDir)
	if _, ok := ReadBrokerAdminToken(runDir); ok {
		return tokenPath, nil
	}
	var raw [32]byte
	if _, err := rand.Read(raw[:]); err != nil {
		return "", RuntimeErr("generate broker admin token: %v", err)
	}
	token := hex.EncodeToString(raw[:]) + "\n"
	if err := os.WriteFile(tokenPath, []byte(token), 0o600); err != nil {
		return "", RuntimeErr("write %s: %v", tokenPath, err)
	}
	return tokenPath, nil
}

func opEnsureWorkspace(cfg *RunConfig, desired DesiredSpec, brokerBinPath string) error {
	if err := os.MkdirAll(cfg.RunDir, 0o700); err != nil {
		return RuntimeErr("create run_dir %s: %v", cfg.RunDir, err)
	}
	for _, sub := range []string{
		filepath.Join(cfg.RunDir, "bin"),
		filepath.Join(cfg.RunDir, "pids"),
		filepath.Join(cfg.RunDir, "logs"),
		filepath.Join(cfg.RunDir, "config"),
		filepath.Join(cfg.RunDir, "register-timing"),
		desired.Broker.WorkDir,
	} {
		if err := os.MkdirAll(sub, 0o755); err != nil {
			return RuntimeErr("create dir %s: %v", sub, err)
		}
	}
	if err := createSymlinkForce(brokerBinPath, desired.Broker.LauncherPath); err != nil {
		return err
	}
	if err := createSymlinkForce(brokerBinPath, filepath.Join(cfg.RunDir, "bin", "agentelegraph")); err != nil {
		return err
	}
	if _, ok := ReadBrokerPort(cfg.RunDir); !ok {
		port, err := pickEphemeralLoopbackPort()
		if err != nil {
			return RuntimeErr("allocate ephemeral loopback port: %v", err)
		}
		if err := os.WriteFile(filepath.Join(cfg.RunDir, "broker.port"), []byte(fmt.Sprintf("%d\n", port)), 0o600); err != nil {
			return RuntimeErr("write broker.port: %v", err)
		}
	}
	if _, err := ensureBrokerAdminToken(cfg.RunDir); err != nil {
		return err
	}
	desiredJSON, err := ToPrettyJSON(desired)
	if err != nil {
		return err
	}
	if err := os.WriteFile(filepath.Join(cfg.RunDir, "desired.json"), []byte(desiredJSON+"\n"), 0o600); err != nil {
		return RuntimeErr("write desired.json: %v", err)
	}
	return nil
}

// OpEnsurePaneBroker starts or repairs the broker pane and waits for its PID file.
func OpEnsurePaneBroker(cfg *RunConfig, desired DesiredSpec) error {
	port, ok := ReadBrokerPort(cfg.RunDir)
	if !ok {
		return RuntimeErr("broker.port missing")
	}
	adminTokenPath, err := ensureBrokerAdminToken(cfg.RunDir)
	if err != nil {
		return err
	}
	driverExe, err := os.Executable()
	if err != nil {
		return RuntimeErr("resolve current executable: %v", err)
	}
	timingDir := filepath.Join(cfg.RunDir, "register-timing")
	command := []string{
		driverExe,
		"_role-launch",
		"--pid-file", desired.Broker.PIDFile,
		"--work-dir", desired.Broker.WorkDir,
		"--env", "AGENTELEGRAPH_REGISTER_TIMING_DIR=" + timingDir,
		"--env", "AGENTELEGRAPH__STORAGE__BBOLT_PATH=" + desired.BboltPath,
		"--env", "AGENTELEGRAPH__SERVER__ADMIN_TOKEN_ENV=null",
		"--env", "AGENTELEGRAPH__SERVER__ADMIN_TOKEN_FILE=" + adminTokenPath,
		"--",
		desired.Broker.LauncherPath,
		"serve",
		"--host", "127.0.0.1",
		"--port", strconv.Itoa(int(port)),
		"--log-level", "info",
	}
	if err := EnsureTmuxPane(cfg.RunID, "broker", desired.Broker.WorkDir, command); err != nil {
		return err
	}
	deadline := time.Now().Add(time.Duration(cfg.TimeoutSeconds) * time.Second)
	for {
		if pid, ok := ReadPIDFile(desired.Broker.PIDFile); ok && PIDIsAlive(pid) {
			return nil
		}
		if time.Now().After(deadline) {
			return TimeoutErr("timed out waiting for broker PID file %s", desired.Broker.PIDFile)
		}
		time.Sleep(50 * time.Millisecond)
	}
}

// OpEnsureBrokerReady polls GET /healthz until healthy and the broker store file exists.
func OpEnsureBrokerReady(ctx context.Context, cfg *RunConfig, desired DesiredSpec) error {
	port, ok := ReadBrokerPort(cfg.RunDir)
	if !ok {
		return RuntimeErr("broker.port missing")
	}
	c := client.FromBaseURL(fmt.Sprintf("http://127.0.0.1:%d", port), 2*time.Second)
	deadline := time.Now().Add(time.Duration(cfg.TimeoutSeconds) * time.Second)
	pollDelay := 25 * time.Millisecond
	for {
		if reply, err := c.Healthz(ctx); err == nil && reply.IsHealthy() {
			if info, serr := os.Stat(desired.BboltPath); serr == nil && !info.IsDir() {
				return nil
			}
		}
		muxObs := ObserveTmux(cfg.RunID)
		for _, p := range muxObs.Panes {
			if p.Role == "broker" && !p.Alive {
				if screen, serr := CaptureTmuxScreen(cfg.RunID, "broker"); serr == nil {
					_, _ = fmt.Fprintln(cfg.Stderr, screen)
				}
				return RuntimeErr("broker pane exited unexpectedly before becoming healthy")
			}
		}
		if time.Now().After(deadline) {
			if screen, serr := CaptureTmuxScreen(cfg.RunID, "broker"); serr == nil {
				_, _ = fmt.Fprintln(cfg.Stderr, screen)
			}
			return TimeoutErr("timed out waiting for broker /healthz on 127.0.0.1:%d", port)
		}
		time.Sleep(pollDelay)
		pollDelay = min(pollDelay*2, 200*time.Millisecond)
	}
}

func peerXDGStateDir(runDir, role string) string { return filepath.Join(runDir, "xdg-state-"+role) }
func peerXDGCacheDir(runDir, role string) string { return filepath.Join(runDir, "xdg-cache-"+role) }
func peerMockStateFile(runDir, role string) string {
	return filepath.Join(runDir, "config", "mock-state-"+role+".json")
}

type embeddedAssetFile struct {
	relPath string
	content string
}

const openCodeHelpersEmbedDir = "plugins/opencode/agentelegraph"

func readOpenCodeHelperAssets() ([]embeddedAssetFile, error) {
	if overrideDir := os.Getenv("AGENTELEGRAPH_MUX_E2E_ASSETS_DIR"); overrideDir != "" {
		overrideRoot := filepath.Join(overrideDir, filepath.FromSlash(openCodeHelpersEmbedDir))
		if info, err := os.Stat(overrideRoot); err == nil && info.IsDir() {
			var files []embeddedAssetFile
			err := filepath.WalkDir(overrideRoot, func(path string, d fs.DirEntry, walkErr error) error {
				if walkErr != nil {
					return walkErr
				}
				if d.IsDir() {
					return nil
				}
				fileInfo, err := os.Stat(path)
				if err != nil {
					return err
				}
				if !fileInfo.Mode().IsRegular() {
					return nil
				}
				rel, err := filepath.Rel(overrideRoot, path)
				if err != nil {
					return err
				}
				raw, err := os.ReadFile(path)
				if err != nil {
					return err
				}
				files = append(files, embeddedAssetFile{
					relPath: filepath.ToSlash(rel),
					content: string(raw),
				})
				return nil
			})
			if err != nil {
				return nil, RuntimeErr("read override asset dir %s: %v", overrideRoot, err)
			}
			return files, nil
		}
	}

	var files []embeddedAssetFile
	err := fs.WalkDir(agentelegraph.PluginsFS, openCodeHelpersEmbedDir, func(path string, d fs.DirEntry, walkErr error) error {
		if walkErr != nil {
			return walkErr
		}
		if d.IsDir() || !d.Type().IsRegular() {
			return nil
		}
		rel, ok := strings.CutPrefix(path, openCodeHelpersEmbedDir+"/")
		if !ok {
			return nil
		}
		raw, err := fs.ReadFile(agentelegraph.PluginsFS, path)
		if err != nil {
			return err
		}
		files = append(files, embeddedAssetFile{
			relPath: rel,
			content: string(raw),
		})
		return nil
	})
	if err != nil {
		return nil, RuntimeErr("read embedded asset dir %s: %v", openCodeHelpersEmbedDir, err)
	}
	return files, nil
}

func readEmbeddedAsset(relPath string) (string, error) {
	if overrideDir := os.Getenv("AGENTELEGRAPH_MUX_E2E_ASSETS_DIR"); overrideDir != "" {
		if raw, err := os.ReadFile(filepath.Join(overrideDir, relPath)); err == nil {
			return string(raw), nil
		}
	}
	if relPath == "skills/agentelegraph/SKILL.md" {
		return string(agentelegraph.SkillMD), nil
	}
	raw, err := fs.ReadFile(agentelegraph.PluginsFS, relPath)
	if err != nil {
		return "", RuntimeErr("read embedded asset %s: %v", relPath, err)
	}
	return string(raw), nil
}

func opEnsureConfigPeer(cfg *RunConfig, peer DesiredPeerSpec, brokerBin string) error {
	port, ok := ReadBrokerPort(cfg.RunDir)
	if !ok {
		return RuntimeErr("broker.port missing")
	}
	mcpURL := fmt.Sprintf("http://127.0.0.1:%d/mcp", port)
	if err := os.MkdirAll(peer.WorkDir, 0o755); err != nil {
		return RuntimeErr("create work_dir %s: %v", peer.WorkDir, err)
	}

	if cfg.Scenario == ScenarioLive {
		if info, err := os.Stat(filepath.Join(peer.WorkDir, ".git")); err != nil || !info.IsDir() {
			if out, err := exec.Command("git", "-C", peer.WorkDir, "init", "--quiet").CombinedOutput(); err != nil {
				return RuntimeErr("git init failed in %s: %s", peer.WorkDir, strings.TrimSpace(string(out)))
			}
		}
		if err := os.MkdirAll(peerXDGStateDir(cfg.RunDir, peer.Role), 0o700); err != nil {
			return RuntimeErr("create xdg-state: %v", err)
		}
		if err := os.MkdirAll(peerXDGCacheDir(cfg.RunDir, peer.Role), 0o700); err != nil {
			return RuntimeErr("create xdg-cache: %v", err)
		}
		h, ok := peer.Harness.LiveHarness()
		if !ok {
			return RuntimeErr("unsupported live harness: %s", peer.Harness)
		}
		if err := stageLivePeerFiles(cfg, peer, h, brokerBin, mcpURL); err != nil {
			return err
		}
	}

	marker, err := ToPrettyJSON(map[string]any{
		"role":       peer.Role,
		"harness":    peer.Harness,
		"session_id": peer.SessionID,
		"transport":  cfg.Transport,
		"mcp_url":    mcpURL,
		"work_dir":   peer.WorkDir,
	})
	if err != nil {
		return err
	}
	if err := os.WriteFile(peer.ConfigMarker, []byte(marker+"\n"), 0o600); err != nil {
		return RuntimeErr("write %s: %v", peer.ConfigMarker, err)
	}
	return nil
}

func stageLivePeerFiles(cfg *RunConfig, peer DesiredPeerSpec, h harness.Harness, brokerBin, mcpURL string) error {
	mode := cfg.Transport.ToSetupMode()
	writeFile := func(dest, content string) error {
		if err := os.MkdirAll(filepath.Dir(dest), 0o755); err != nil {
			return RuntimeErr("mkdir %s: %v", filepath.Dir(dest), err)
		}
		if err := os.WriteFile(dest, []byte(content), 0o600); err != nil {
			return RuntimeErr("write %s: %v", dest, err)
		}
		return nil
	}

	skillMD, err := readEmbeddedAsset("skills/agentelegraph/SKILL.md")
	if err != nil {
		return err
	}

	switch h {
	case harness.HarnessAntigravity:
		root := filepath.Join(peer.WorkDir, ".agents", "plugins", "agentelegraph-e2e")
		manifest, err := readEmbeddedAsset("plugins/antigravity/plugin.json")
		if err != nil {
			return err
		}
		mcpTmpl, err := readEmbeddedAsset("plugins/antigravity/mcp_config.json")
		if err != nil {
			return err
		}
		hooksTmpl, err := readEmbeddedAsset("plugins/antigravity/hooks.json")
		if err != nil {
			return err
		}
		if err := writeFile(filepath.Join(root, "plugin.json"), manifest); err != nil {
			return err
		}
		if err := writeFile(filepath.Join(root, "mcp_config.json"), setup.RenderMCPConfig(mcpTmpl, brokerBin, mcpURL, "", mode, harness.McpConfigSchemaAntigravity)); err != nil {
			return err
		}
		if err := writeFile(filepath.Join(root, "hooks.json"), setup.RenderHooksConfig(hooksTmpl, brokerBin)); err != nil {
			return err
		}
		return writeFile(filepath.Join(root, "skills", "agentelegraph", "SKILL.md"), skillMD)

	case harness.HarnessClaudeCode:
		root := filepath.Join(cfg.RunDir, "config", "claude-plugin-"+peer.Role)
		manifest, err := readEmbeddedAsset("plugins/claude/.claude-plugin/plugin.json")
		if err != nil {
			return err
		}
		mcpTmpl, err := readEmbeddedAsset("plugins/claude/.mcp.json")
		if err != nil {
			return err
		}
		hooksTmpl, err := readEmbeddedAsset("plugins/claude/hooks/hooks.json")
		if err != nil {
			return err
		}
		if err := writeFile(filepath.Join(root, ".claude-plugin", "plugin.json"), manifest); err != nil {
			return err
		}
		if err := writeFile(filepath.Join(root, ".mcp.json"), setup.RenderMCPConfig(mcpTmpl, brokerBin, mcpURL, "", mode, harness.McpConfigSchemaLegacyClaude)); err != nil {
			return err
		}
		if err := writeFile(filepath.Join(root, "hooks", "hooks.json"), setup.RenderHooksConfig(hooksTmpl, brokerBin)); err != nil {
			return err
		}
		return writeFile(filepath.Join(root, "skills", "agentelegraph", "SKILL.md"), skillMD)

	case harness.HarnessCodex:
		return writeFile(filepath.Join(peer.WorkDir, ".agents", "skills", "agentelegraph", "SKILL.md"), skillMD)

	case harness.HarnessGrok:
		root := filepath.Join(peer.WorkDir, ".grok", "plugins", "agentelegraph-e2e")
		manifest, err := readEmbeddedAsset("plugins/grok/plugin.json")
		if err != nil {
			return err
		}
		mcpTmpl, err := readEmbeddedAsset("plugins/grok/mcp.json")
		if err != nil {
			return err
		}
		hooksTmpl, err := readEmbeddedAsset("plugins/grok/hooks.json")
		if err != nil {
			return err
		}
		if err := writeFile(filepath.Join(root, "plugin.json"), manifest); err != nil {
			return err
		}
		if err := writeFile(filepath.Join(root, "mcp.json"), setup.RenderMCPConfig(mcpTmpl, brokerBin, mcpURL, "", mode, harness.McpConfigSchemaAgentPluginsV1)); err != nil {
			return err
		}
		if err := writeFile(filepath.Join(root, "hooks.json"), setup.RenderHooksConfig(hooksTmpl, brokerBin)); err != nil {
			return err
		}
		if err := writeFile(filepath.Join(peer.WorkDir, ".grok", "config.toml"), "[plugins]\nenabled = [\"agentelegraph\"]\n"); err != nil {
			return err
		}
		return writeFile(filepath.Join(root, "skills", "agentelegraph", "SKILL.md"), skillMD)

	case harness.HarnessOpenCode:
		ocPath := filepath.Join(cfg.RunDir, "config", "opencode-"+peer.Role+".json")
		ocCfg, err := setup.MergeOpenCodeMCPConfig(ocPath, nil, brokerBin, mcpURL, "", mode)
		if err != nil {
			return RuntimeErr("render opencode config: %v", err)
		}
		if err := writeFile(ocPath, ocCfg); err != nil {
			return err
		}
		script, err := readEmbeddedAsset("plugins/opencode/agentelegraph.ts")
		if err != nil {
			return err
		}
		if err := writeFile(filepath.Join(peer.WorkDir, ".opencode", "plugins", "agentelegraph.ts"), script); err != nil {
			return err
		}
		helpers, err := readOpenCodeHelperAssets()
		if err != nil {
			return err
		}
		for _, helper := range helpers {
			dest := filepath.Join(peer.WorkDir, ".opencode", "plugins", "agentelegraph", filepath.FromSlash(helper.relPath))
			if err := writeFile(dest, helper.content); err != nil {
				return err
			}
		}
		return writeFile(filepath.Join(peer.WorkDir, ".opencode", "skills", "agentelegraph", "SKILL.md"), skillMD)
	}
	return nil
}

// BuildPeerCommand constructs the `_role-launch` argv for a mock or live peer pane.
func BuildPeerCommand(cfg *RunConfig, peer DesiredPeerSpec, brokerBin string, port uint16, resume bool) ([]string, error) {
	driverExe, err := os.Executable()
	if err != nil {
		return nil, RuntimeErr("resolve current executable: %v", err)
	}
	mcpURL := fmt.Sprintf("http://127.0.0.1:%d/mcp", port)
	stateFile := peerMockStateFile(cfg.RunDir, peer.Role)

	if cfg.Scenario == ScenarioMock {
		if err := createSymlinkForce(driverExe, peer.LauncherPath); err != nil {
			return nil, err
		}
		cmd := []string{
			driverExe, "_role-launch",
			"--pid-file", peer.PIDFile,
			"--work-dir", peer.WorkDir,
			"--env", "AGENTELEGRAPH_E2E_PID_FILE=" + peer.PIDFile,
			"--",
			peer.LauncherPath, "_mock-peer",
			"--run-id", cfg.RunID,
			"--role", peer.Role,
			"--vendor", peer.Vendor,
			"--workspace", peer.WorkDir,
			"--mcp-url", mcpURL,
			"--transport", string(cfg.Transport),
			"--broker-bin", brokerBin,
			"--state-file", stateFile,
		}
		if resume {
			cmd = append(cmd, "--resume")
		} else {
			cmd = append(cmd, "--session-id", peer.SessionID)
		}
		return cmd, nil
	}

	h, ok := peer.Harness.LiveHarness()
	if !ok {
		return nil, RuntimeErr("unsupported live harness: %s", peer.Harness)
	}
	adapter, _ := harness.Lookup(h)
	harnessBin, err := exec.LookPath(adapter.BinaryName)
	if err != nil {
		return nil, RuntimeErr("live harness CLI %q not found on PATH", adapter.BinaryName)
	}
	binDir := filepath.Join(cfg.RunDir, "bin")
	prependedPath := binDir
	if existing := os.Getenv("PATH"); existing != "" {
		prependedPath = binDir + string(os.PathListSeparator) + existing
	}

	cmd := []string{
		driverExe, "_role-launch",
		"--pid-file", peer.PIDFile,
		"--work-dir", peer.WorkDir,
		"--env", "PATH=" + prependedPath,
		"--env", "XDG_STATE_HOME=" + peerXDGStateDir(cfg.RunDir, peer.Role),
		"--env", "XDG_CACHE_HOME=" + peerXDGCacheDir(cfg.RunDir, peer.Role),
		"--env", "AGENTELEGRAPH_REGISTER_TIMING_DIR=" + filepath.Join(cfg.RunDir, "register-timing"),
		"--env", "AGENTELEGRAPH_URL=" + mcpURL,
		"--env", "AGENTELEGRAPH_SERVER_PORT_OVERRIDE=" + strconv.Itoa(int(port)),
		"--env", "AGENTELEGRAPH__MULTIPLEXER__SYNC_TITLE=false",
	}

	var trailingArgs []string
	switch h {
	case harness.HarnessAntigravity:
		trailingArgs = []string{"--dangerously-skip-permissions"}
		if resume {
			trailingArgs = append(trailingArgs, "--continue")
		}
	case harness.HarnessClaudeCode:
		pluginDir := filepath.Join(cfg.RunDir, "config", "claude-plugin-"+peer.Role)
		trailingArgs = []string{"--dangerously-skip-permissions", "--plugin-dir", pluginDir}
		if resume {
			trailingArgs = append(trailingArgs, "--continue")
		}
	case harness.HarnessCodex:
		if resume {
			return nil, RuntimeErr("codex CLI does not support --continue resume flag")
		}
		if cfg.Transport == TransportDirectHTTP {
			quotedURL, _ := json.Marshal(mcpURL)
			trailingArgs = []string{
				"--dangerously-bypass-approvals-and-sandbox",
				"-c", "mcp_servers.agentelegraph.url=" + string(quotedURL),
			}
		} else {
			quotedBin, _ := json.Marshal(brokerBin)
			quotedArgs, _ := json.Marshal(setup.ProxyArgsForBrokerURL(mcpURL))
			trailingArgs = []string{
				"--dangerously-bypass-approvals-and-sandbox",
				"-c", "mcp_servers.agentelegraph.command=" + string(quotedBin),
				"-c", "mcp_servers.agentelegraph.args=" + string(quotedArgs),
			}
		}
	case harness.HarnessGrok:
		trailingArgs = []string{"--always-approve"}
		if resume {
			trailingArgs = append(trailingArgs, "--continue")
		}
	case harness.HarnessOpenCode:
		ocRaw, rerr := os.ReadFile(filepath.Join(cfg.RunDir, "config", "opencode-"+peer.Role+".json"))
		if rerr != nil {
			return nil, RuntimeErr("read opencode config: %v", rerr)
		}
		var ocVal any
		if uerr := json.Unmarshal(ocRaw, &ocVal); uerr == nil {
			if compact, merr := json.Marshal(ocVal); merr == nil {
				cmd = append(cmd, "--env", "OPENCODE_CONFIG_CONTENT="+string(compact))
			}
		}
		if resume {
			trailingArgs = []string{"--continue"}
		}
	}

	cmd = append(cmd, "--", brokerBin, "launch", adapter.BinaryName, "--bin", harnessBin)
	if !resume {
		cmd = append(cmd, "--name", peer.SessionID)
	}
	cmd = append(cmd, "--mode", "listen", "--port", strconv.Itoa(int(port)), "--check-broker", "--")
	cmd = append(cmd, trailingArgs...)
	return cmd, nil
}

// LivePromptState tracks one-shot startup prompt auto-confirmations for live peers.
type LivePromptState struct {
	HandledTrust  bool
	HandledBypass bool
	AgyRetrySent  bool
}

func maybeHandleLiveStartupPrompts(cfg *RunConfig, peer DesiredPeerSpec, state *LivePromptState, resume bool) {
	if cfg.Scenario != ScenarioLive {
		return
	}
	screen, err := CaptureTmuxScreen(cfg.RunID, peer.Role)
	if err != nil {
		return
	}
	needsAgyRetry := false
	if h, ok := peer.Harness.LiveHarness(); ok {
		if adapter, found := harness.Lookup(h); found {
			needsAgyRetry = adapter.NeedsAgyStartupRetry
		}
	}
	switch {
	case !state.HandledTrust && MatchesInkTrustPrompt(screen):
		if MatchesInkOption(screen, "No, exit") {
			_ = SendTmuxKey(cfg.RunID, peer.Role, "down")
			time.Sleep(250 * time.Millisecond)
		} else if MatchesInkOption(screen, "Yes") || strings.Contains(screen, "Yes, proceed") {
			_ = SendTmuxKey(cfg.RunID, peer.Role, "enter")
			state.HandledTrust = true
			time.Sleep(500 * time.Millisecond)
		}
	case !state.HandledBypass && MatchesInkBypassPrompt(screen):
		if MatchesInkOption(screen, "No, exit") {
			_ = SendTmuxKey(cfg.RunID, peer.Role, "down")
			time.Sleep(250 * time.Millisecond)
		} else if MatchesInkOption(screen, "Yes") {
			_ = SendTmuxKey(cfg.RunID, peer.Role, "enter")
			state.HandledBypass = true
			time.Sleep(500 * time.Millisecond)
		}
	case needsAgyRetry && !state.AgyRetrySent && MatchesAgyThoughtPrompt(screen):
		cfg.LogInfo(fmt.Sprintf("[apply] retrying agy registration in %s after startup MCP initialization", peer.Role))
		time.Sleep(time.Second)
		retryPrompt := fmt.Sprintf("Check your MCP tools now and register with the agentelegraph broker as %q in listen mode.", peer.SessionID)
		if resume {
			retryPrompt = "Check your MCP tools now and re-register with the agentelegraph broker preserving your existing session name in listen mode."
		}
		_ = SendTmuxLine(cfg.RunID, peer.Role, retryPrompt, 50*time.Millisecond)
		state.AgyRetrySent = true
		time.Sleep(500 * time.Millisecond)
	}
}

// OpEnsurePanePeer launches a peer pane and polls HTTP POST /query (sessions) until registered.
func OpEnsurePanePeer(ctx context.Context, cfg *RunConfig, peer DesiredPeerSpec, brokerBin string) (PeerStartupTiming, error) {
	port, ok := ReadBrokerPort(cfg.RunDir)
	if !ok {
		return PeerStartupTiming{}, RuntimeErr("broker.port missing")
	}
	command, err := BuildPeerCommand(cfg, peer, brokerBin, port, false)
	if err != nil {
		return PeerStartupTiming{}, err
	}

	peerStarted := time.Now()
	if err := EnsureTmuxPane(cfg.RunID, peer.Role, peer.WorkDir, command); err != nil {
		return PeerStartupTiming{}, err
	}
	paneSpawnMs := uint64(time.Since(peerStarted).Milliseconds())

	deadline := time.Now().Add(time.Duration(cfg.TimeoutSeconds) * time.Second)
	c := client.FromBaseURL(fmt.Sprintf("http://127.0.0.1:%d", port), 2*time.Second)
	var promptState LivePromptState
	pollDelay := 25 * time.Millisecond
	var registeredMs *uint64
	var listenerDeadline time.Time

	for {
		muxObs := ObserveTmux(cfg.RunID)
		for _, p := range muxObs.Panes {
			if p.Role == peer.Role && !p.Alive {
				if screen, serr := CaptureTmuxScreen(cfg.RunID, peer.Role); serr == nil {
					_, _ = fmt.Fprintln(cfg.Stderr, screen)
				}
				return PeerStartupTiming{}, RuntimeErr("peer pane %s (%s) exited unexpectedly", peer.Role, peer.SessionID)
			}
		}

		maybeHandleLiveStartupPrompts(cfg, peer, &promptState, false)

		if _, hasPID := ReadPIDFile(peer.PIDFile); hasPID {
			if sessions, qerr := QueryActiveSessions(ctx, c); qerr == nil && SessionIsRegistered(sessions, peer.SessionID) {
				ready := cfg.Scenario == ScenarioLive
				if !ready {
					if screen, serr := CaptureTmuxScreen(cfg.RunID, peer.Role); serr == nil {
						ready = strings.Contains(screen, "[READY] "+peer.SessionID)
					}
				}
				if ready {
					if registeredMs == nil {
						ms := uint64(time.Since(peerStarted).Milliseconds())
						registeredMs = &ms
					}
					if SessionIsListening(sessions, peer.SessionID) {
						lp := uint64(time.Since(peerStarted).Milliseconds())
						return PeerStartupTiming{
							Role:             peer.Role,
							Harness:          peer.Harness,
							SessionID:        peer.SessionID,
							PaneSpawnMs:      paneSpawnMs,
							RegisteredMs:     *registeredMs,
							ListenerParkedMs: &lp,
						}, nil
					}
					if cfg.Scenario == ScenarioMock {
						return PeerStartupTiming{
							Role:         peer.Role,
							Harness:      peer.Harness,
							SessionID:    peer.SessionID,
							PaneSpawnMs:  paneSpawnMs,
							RegisteredMs: *registeredMs,
						}, nil
					}
					if listenerDeadline.IsZero() {
						graceSecs := uint64(45)
						if h, ok := peer.Harness.LiveHarness(); ok {
							if adapter, found := harness.Lookup(h); found && adapter.LiveListenerGraceSecs > 0 {
								graceSecs = adapter.LiveListenerGraceSecs
							}
						}
						d := time.Now().Add(time.Duration(min(cfg.TimeoutSeconds, graceSecs)) * time.Second)
						if d.After(deadline) {
							d = deadline
						}
						listenerDeadline = d
					}
					if !time.Now().Before(listenerDeadline) {
						return PeerStartupTiming{
							Role:         peer.Role,
							Harness:      peer.Harness,
							SessionID:    peer.SessionID,
							PaneSpawnMs:  paneSpawnMs,
							RegisteredMs: *registeredMs,
						}, nil
					}
				}
			}
		}

		if time.Now().After(deadline) {
			if registeredMs != nil {
				return PeerStartupTiming{
					Role:         peer.Role,
					Harness:      peer.Harness,
					SessionID:    peer.SessionID,
					PaneSpawnMs:  paneSpawnMs,
					RegisteredMs: *registeredMs,
				}, nil
			}
			if screen, serr := CaptureTmuxScreen(cfg.RunID, peer.Role); serr == nil {
				_, _ = fmt.Fprintln(cfg.Stderr, screen)
			}
			return PeerStartupTiming{}, TimeoutErr("timed out waiting for peer %s (%s) to become ready and registered", peer.SessionID, peer.Role)
		}
		time.Sleep(pollDelay)
		pollDelay = min(pollDelay*2, 250*time.Millisecond)
	}
}

// ExecuteApply idempotently reconciles all pending plan operations.
func ExecuteApply(ctx context.Context, cfg *RunConfig, resolvedBrokerBin string) (ApplyReport, int, error) {
	applyStarted := time.Now()
	brokerBinPath, err := RequireBrokerBinReady(resolvedBrokerBin)
	if err != nil {
		return ApplyReport{}, ExitCodeOf(err), err
	}
	if err := RequireTmuxBin(); err != nil {
		return ApplyReport{}, ExitCodeOf(err), err
	}

	desired := ComputeDesiredSpec(cfg, brokerBinPath)
	if cfg.Scenario == ScenarioLive {
		for _, peer := range desired.Peers {
			if _, err := exec.LookPath(string(peer.Harness)); err != nil {
				return ApplyReport{}, ExitFail, RuntimeErr("live harness CLI %q not found on PATH", peer.Harness)
			}
		}
	}

	initialObs := ObserveState(ctx, cfg, desired)
	initialPlan := BuildPlan(desired, initialObs)
	opResults := make([]ApplyOpResult, 0, len(initialPlan.Operations))
	peerStartup := make([]PeerStartupTiming, 0, len(desired.Peers))
	failed := false
	timeoutHit := false

	for _, initialOp := range initialPlan.Operations {
		opID := initialOp.ID
		freshObs := ObserveState(ctx, cfg, desired)
		freshPlan := BuildPlan(desired, freshObs)
		var opEntry *PlanOperation
		for i := range freshPlan.Operations {
			if freshPlan.Operations[i].ID == opID {
				opEntry = &freshPlan.Operations[i]
				break
			}
		}
		if opEntry == nil {
			continue
		}
		if opEntry.Status == OpStatusSatisfied {
			cfg.LogInfo(fmt.Sprintf("[skip] %s: postcondition already satisfied", opID))
			opResults = append(opResults, ApplyOpResult{ID: opID, Outcome: OpOutcomeSkipped})
			continue
		}

		depFailed := false
		for _, dep := range opEntry.DependsOn {
			for _, res := range opResults {
				if res.ID == dep && (res.Outcome == OpOutcomeFailed || res.Outcome == OpOutcomeTimedOut || res.Outcome == OpOutcomeSkippedDependencyFailed) {
					depFailed = true
					break
				}
			}
		}
		if depFailed {
			cfg.LogInfo(fmt.Sprintf("[skip] %s: upstream dependency failed", opID))
			opResults = append(opResults, ApplyOpResult{ID: opID, Outcome: OpOutcomeSkippedDependencyFailed})
			continue
		}

		cfg.LogInfo("[apply] " + opID)
		opStarted := time.Now()
		var recordedStartup *PeerStartupTiming
		var opErr error
		switch {
		case opID == "ensure-workspace":
			opErr = opEnsureWorkspace(cfg, desired, brokerBinPath)
		case opID == "ensure-mux-session":
			opErr = EnsureTmuxSession(cfg.RunID, cfg.RunDir)
		case opID == "ensure-pane-broker":
			opErr = OpEnsurePaneBroker(cfg, desired)
		case opID == "ensure-broker-ready":
			opErr = OpEnsureBrokerReady(ctx, cfg, desired)
		case strings.HasPrefix(opID, "ensure-config-"):
			role := strings.TrimPrefix(opID, "ensure-config-")
			peer, found := findPeer(desired.Peers, role)
			if !found {
				opErr = RuntimeErr("unknown peer role: %s", role)
			} else {
				opErr = opEnsureConfigPeer(cfg, peer, brokerBinPath)
			}
		case strings.HasPrefix(opID, "ensure-pane-"):
			role := strings.TrimPrefix(opID, "ensure-pane-")
			peer, found := findPeer(desired.Peers, role)
			if !found {
				opErr = RuntimeErr("unknown peer role: %s", role)
			} else {
				timing, perr := OpEnsurePanePeer(ctx, cfg, peer, brokerBinPath)
				if perr != nil {
					opErr = perr
				} else {
					recordedStartup = &timing
				}
			}
		default:
			opErr = RuntimeErr("unknown plan operation: %s", opID)
		}

		durMs := uint64(time.Since(opStarted).Milliseconds())
		if opErr != nil {
			_, _ = fmt.Fprintf(cfg.Stderr, "error: %v\n", opErr)
			if ExitCodeOf(opErr) == ExitTimeout {
				timeoutHit = true
				opResults = append(opResults, ApplyOpResult{ID: opID, Outcome: OpOutcomeTimedOut, DurationMs: durMs})
			} else {
				failed = true
				opResults = append(opResults, ApplyOpResult{ID: opID, Outcome: OpOutcomeFailed, DurationMs: durMs})
			}
			continue
		}

		verifyObs := ObserveState(ctx, cfg, desired)
		verifyPlan := BuildPlan(desired, verifyObs)
		satisfied := false
		for _, op := range verifyPlan.Operations {
			if op.ID == opID && op.Status == OpStatusSatisfied {
				satisfied = true
				break
			}
		}
		if !satisfied {
			_, _ = fmt.Fprintf(cfg.Stderr, "error: postcondition verification failed after %s\n", opID)
			failed = true
			opResults = append(opResults, ApplyOpResult{ID: opID, Outcome: OpOutcomeFailed, DurationMs: durMs})
			continue
		}
		if recordedStartup != nil {
			peerStartup = append(peerStartup, *recordedStartup)
		}
		opResults = append(opResults, ApplyOpResult{ID: opID, Outcome: OpOutcomeApplied, DurationMs: durMs})
	}

	finalObs := ObserveState(ctx, cfg, desired)
	finalPlan := BuildPlan(desired, finalObs)
	totalApplyMs := uint64(time.Since(applyStarted).Milliseconds())
	report := ApplyReport{
		RunID:        cfg.RunID,
		Backend:      cfg.Backend,
		Scenario:     cfg.Scenario,
		Transport:    cfg.Transport,
		Converged:    finalPlan.Summary.Converged,
		TotalApplyMs: totalApplyMs,
		Operations:   opResults,
		PeerStartup:  peerStartup,
		Summary:      finalPlan.Summary,
	}

	code := ExitOK
	if timeoutHit {
		code = ExitTimeout
	} else if failed || !finalPlan.Summary.Converged {
		code = ExitFail
	}
	return report, code, nil
}

func findPeer(peers []DesiredPeerSpec, role string) (DesiredPeerSpec, bool) {
	for _, p := range peers {
		if p.Role == role {
			return p, true
		}
	}
	return DesiredPeerSpec{}, false
}

func cancelRunWaiters(ctx context.Context, cfg *RunConfig, c *client.BrokerClient) bool {
	if adminToken, ok := ReadBrokerAdminToken(cfg.RunDir); ok {
		if resp, err := c.CancelWaitersWithAuth(ctx, protocol.CancelTarget{Kind: protocol.CancelTargetAll}, "", adminToken); err == nil && resp.IsSuccess() {
			return true
		}
	}
	creds := loadAllPeerCredentials(cfg.RunDir)
	if len(creds) == 0 {
		return false
	}
	attempted := false
	allOK := true
	for _, cred := range creds {
		sid, err := core.ParseSessionId(cred.SessionID)
		if err != nil {
			continue
		}
		attempted = true
		resp, err := c.CancelWaitersWithAuth(ctx, protocol.CancelTarget{
			Kind:      protocol.CancelTargetSession,
			SessionID: sid,
		}, cred.SessionSecret, "")
		if err != nil || !resp.IsSuccess() {
			allOK = false
		}
	}
	return attempted && allOK
}

// ExecuteTeardown cancels waiters, stops run-owned PIDs, tears down tmux, and removes run_dir unless --keep-temp.
func ExecuteTeardown(ctx context.Context, cfg *RunConfig) (TeardownReport, error) {
	waitersCancelled := false
	if port, ok := ReadBrokerPort(cfg.RunDir); ok {
		c := client.FromBaseURL(fmt.Sprintf("http://127.0.0.1:%d", port), 2*time.Second)
		waitersCancelled = cancelRunWaiters(ctx, cfg, c)
	}

	pidsDir := filepath.Join(cfg.RunDir, "pids")
	if entries, err := os.ReadDir(pidsDir); err == nil {
		var pidFiles []string
		for _, e := range entries {
			if strings.HasSuffix(e.Name(), ".pid") {
				pidFiles = append(pidFiles, filepath.Join(pidsDir, e.Name()))
			}
		}
		sort.Strings(pidFiles)
		for _, pf := range pidFiles {
			terminateRecordedPID(cfg, pf)
		}
	}

	if err := TeardownTmux(cfg.RunID); err != nil {
		return TeardownReport{}, err
	}

	runDirRemoved := false
	if !cfg.KeepTemp {
		if info, err := os.Stat(cfg.RunDir); err == nil && info.IsDir() {
			expectedName := "agentelegraph-e2e-" + cfg.RunID
			if filepath.Base(cfg.RunDir) != expectedName {
				return TeardownReport{}, RuntimeErr("refusing to delete unexpected run_dir path: %s", cfg.RunDir)
			}
			if err := os.RemoveAll(cfg.RunDir); err != nil {
				return TeardownReport{}, RuntimeErr("remove run_dir %s: %v", cfg.RunDir, err)
			}
			runDirRemoved = true
		}
	}

	return TeardownReport{
		OK:               true,
		RunID:            cfg.RunID,
		Backend:          cfg.Backend,
		RunDir:           cfg.RunDir,
		WaitersCancelled: waitersCancelled,
		MuxTornDown:      true,
		RunDirRemoved:    runDirRemoved,
		KeepTemp:         cfg.KeepTemp,
	}, nil
}

func terminateRecordedPID(cfg *RunConfig, pidFile string) {
	pid, ok := ReadPIDFile(pidFile)
	if !ok {
		return
	}
	needle := "agentelegraph-e2e-" + cfg.RunID
	if cmdline, hasCmd := ReadProcessCmdline(pid); hasCmd {
		if !strings.Contains(cmdline, needle) {
			cfg.LogInfo(fmt.Sprintf("[teardown] skipping PID %d: command does not belong to %s", pid, cfg.RunID))
			return
		}
	} else if !PIDIsAlive(pid) {
		return
	}
	SendSignalToPID(pid, false)
	deadline := time.Now().Add(3 * time.Second)
	for PIDIsAlive(pid) {
		if time.Now().After(deadline) {
			SendSignalToPID(pid, true)
			break
		}
		time.Sleep(100 * time.Millisecond)
	}
}
