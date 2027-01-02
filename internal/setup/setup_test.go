package setup

import (
	"encoding/json"
	"errors"
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/nhooey/agentelegraph"
)

func TestPlanSetupAllSevenClientsAndDryRun(t *testing.T) {
	home := t.TempDir()
	bin := "/opt/local/bin/agentelegraph"
	customCfg := "/etc/agentelegraph/custom.yaml"

	files, err := PlanSetupFromDisk(SetupPlanInput{
		Clients:        AllSetupClients(),
		InstallService: true,
		HomeDir:        home,
		BinPath:        bin,
		BrokerURL:      "http://[::1]:8444/custom-mcp",
		ConfigPath:     customCfg,
		Transport:      MCPTransportStdioProxy,
	})
	if err != nil {
		t.Fatalf("PlanSetupFromDisk: %v", err)
	}
	if len(files) < 15 {
		t.Fatalf("expected >= 15 planned files across all 7 clients + launchd, got %d", len(files))
	}

	// Verify launchd plist substitution.
	var plist *PlannedFile
	for i := range files {
		if strings.HasSuffix(files[i].Path, "io.github.nhooey.agentelegraph.plist") {
			plist = &files[i]
			break
		}
	}
	if plist == nil {
		t.Fatal("missing launchd plist in planned files")
	}
	for _, want := range []string{
		"/opt/local/bin/agentelegraph",
		"<string>--config</string>",
		"<string>/etc/agentelegraph/custom.yaml</string>",
		"<string>--host</string>",
		"<string>::1</string>",
		"<string>--port</string>",
		"<string>8444</string>",
		"<string>--mcp-path</string>",
		"<string>/custom-mcp</string>",
	} {
		if !strings.Contains(plist.Contents, want) {
			t.Errorf("plist missing %q:\n%s", want, plist.Contents)
		}
	}
	if strings.Contains(plist.Contents, "@AGENTELEGRAPH_BIN@") {
		t.Error("plist still contains @AGENTELEGRAPH_BIN@ placeholder")
	}

	// Dry-run must not write anything.
	if err := ApplyPlan(files, true); err != nil {
		t.Fatalf("ApplyPlan dryRun: %v", err)
	}
	if _, err := os.Stat(plist.Path); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("dry-run wrote plist to disk: %v", err)
	}

	// Real apply writes all files cleanly.
	if err := ApplyPlan(files, false); err != nil {
		t.Fatalf("ApplyPlan write: %v", err)
	}
	if _, err := os.Stat(plist.Path); err != nil {
		t.Fatalf("expected plist on disk after apply: %v", err)
	}
}

func TestDirectHTTPAndClaudeDesktopStdioFallback(t *testing.T) {
	home := t.TempDir()
	bin := "/opt/local/bin/agentelegraph"
	clients := []ClientKind{ClientAgy, ClientClaude, ClientGrok, ClientOpenCode, ClientAgentsWindow, ClientClaudeDesktop}

	notices := DirectHTTPFallbackNotices(clients, MCPTransportDirectHTTP)
	if len(notices) != 1 || !strings.Contains(notices[0], "Claude Desktop") {
		t.Fatalf("unexpected direct-http fallback notices: %v", notices)
	}

	files, err := PlanSetup(SetupPlanInput{
		Clients:   clients,
		HomeDir:   home,
		BinPath:   bin,
		BrokerURL: "http://127.0.0.1:8444/custom-mcp",
		Transport: MCPTransportDirectHTTP,
	}, map[string]string{})
	if err != nil {
		t.Fatalf("PlanSetup: %v", err)
	}

	bySuffix := func(suffix string) string {
		for _, f := range files {
			if strings.HasSuffix(f.Path, suffix) {
				return f.Contents
			}
		}
		t.Fatalf("missing planned file ending in %s", suffix)
		return ""
	}

	// Claude Desktop must stay stdio proxy even under --direct-http.
	var cd map[string]any
	if err := json.Unmarshal([]byte(bySuffix("claude_desktop_config.json")), &cd); err != nil {
		t.Fatalf("unmarshal claude desktop: %v", err)
	}
	cdEntry := cd["mcpServers"].(map[string]any)["agentelegraph_broker"].(map[string]any)
	if cdEntry["command"] != bin {
		t.Errorf("claude-desktop command = %v, want %s", cdEntry["command"], bin)
	}

	// Agents Window honors --direct-http.
	var aw map[string]any
	if err := json.Unmarshal([]byte(bySuffix(filepath.Join(".cursor", "mcp.json"))), &aw); err != nil {
		t.Fatalf("unmarshal agents window: %v", err)
	}
	awEntry := aw["mcpServers"].(map[string]any)["agentelegraph_broker"].(map[string]any)
	if awEntry["type"] != "http" || awEntry["url"] != "http://127.0.0.1:8444/custom-mcp" {
		t.Errorf("agents-window entry = %#v", awEntry)
	}

	// Grok uses agent_plugins_v1 streamable-http.
	var grok map[string]any
	if err := json.Unmarshal([]byte(bySuffix(filepath.Join(".grok", "plugins", "agentelegraph", "mcp.json"))), &grok); err != nil {
		t.Fatalf("unmarshal grok: %v", err)
	}
	grokEntry := grok["mcpServers"].(map[string]any)["agentelegraph"].(map[string]any)
	if grokEntry["type"] != "streamable-http" {
		t.Errorf("grok type = %v, want streamable-http", grokEntry["type"])
	}
}

func TestHooksConfigQuotesSpecialBinaryPath(t *testing.T) {
	home := t.TempDir()
	bin := `/opt/my "dir"/bin/agentelegraph`
	files, err := PlanSetup(SetupPlanInput{
		Clients:   []ClientKind{ClientAgy, ClientClaude, ClientCodex},
		HomeDir:   home,
		BinPath:   bin,
		BrokerURL: "http://127.0.0.1:7337/mcp",
		Transport: MCPTransportStdioProxy,
	}, map[string]string{})
	if err != nil {
		t.Fatalf("PlanSetup: %v", err)
	}
	found := 0
	for _, f := range files {
		if strings.HasSuffix(f.Path, "hooks.json") {
			found++
			var parsed any
			if err := json.Unmarshal([]byte(f.Contents), &parsed); err != nil {
				t.Fatalf("rendered %s is invalid JSON: %v", f.Path, err)
			}
			if !strings.Contains(f.Contents, `'/opt/my \"dir\"/bin/agentelegraph' hook `) {
				t.Errorf("expected shell-quoted binary path in %s:\n%s", f.Path, f.Contents)
			}
		}
	}
	if found != 3 {
		t.Fatalf("expected 3 hooks.json files, got %d", found)
	}
}

func TestApplyPlanRefusesNixStoreSymlink(t *testing.T) {
	home := t.TempDir()
	pluginDir := filepath.Join(home, ".claude", "plugins")
	if err := os.MkdirAll(pluginDir, 0o755); err != nil {
		t.Fatal(err)
	}
	nixLink := filepath.Join(pluginDir, "agentelegraph")
	if err := os.Symlink("/nix/store/fake-agentelegraph-plugin", nixLink); err != nil {
		t.Fatal(err)
	}
	err := ApplyPlan([]PlannedFile{{
		Path:     filepath.Join(nixLink, ".mcp.json"),
		Contents: "{}",
	}}, true)
	var se *SetupError
	if !errors.As(err, &se) || se.Kind != SetupErrNixManagedPath {
		t.Fatalf("expected SetupErrNixManagedPath, got %v", err)
	}
}

func TestGrokSetupHooksManifestAndConfigTOMLMerge(t *testing.T) {
	home := t.TempDir()
	bin := "/opt/local/bin/agentelegraph"
	configPath := GrokConfigPath(home)

	existingTOML := "# user grok config\n[permission]\nallow = [\"Bash(git *)\"]\n"
	files, err := PlanSetup(SetupPlanInput{
		Clients:   []ClientKind{ClientGrok},
		HomeDir:   home,
		BinPath:   bin,
		BrokerURL: "http://127.0.0.1:7337/mcp",
		Transport: MCPTransportStdioProxy,
	}, map[string]string{configPath: existingTOML})
	if err != nil {
		t.Fatalf("PlanSetup grok: %v", err)
	}

	bySuffix := map[string]string{}
	for _, f := range files {
		bySuffix[filepath.Base(f.Path)] = f.Contents
	}

	// 1. plugin.json declares explicit mcpServers and hooks overrides.
	var manifest map[string]any
	if err := json.Unmarshal([]byte(bySuffix["plugin.json"]), &manifest); err != nil {
		t.Fatalf("unmarshal grok plugin.json: %v", err)
	}
	if manifest["mcpServers"] != "./mcp.json" || manifest["hooks"] != "./hooks.json" {
		t.Fatalf("unexpected grok plugin.json overrides: %#v", manifest)
	}

	// 2. hooks.json rewrites command to concrete binary path while keeping args array.
	var hooksDoc map[string]any
	if err := json.Unmarshal([]byte(bySuffix["hooks.json"]), &hooksDoc); err != nil {
		t.Fatalf("unmarshal grok hooks.json: %v", err)
	}
	if !strings.Contains(bySuffix["hooks.json"], `"command": "/opt/local/bin/agentelegraph"`) {
		t.Fatalf("expected rewritten binary path in grok hooks.json:\n%s", bySuffix["hooks.json"])
	}

	// 3. config.toml preserves existing user comments & sections and adds [plugins].enabled.
	merged := bySuffix["config.toml"]
	if !strings.Contains(merged, "# user grok config") || !strings.Contains(merged, `allow = ["Bash(git *)"]`) {
		t.Fatalf("expected preserved user config in config.toml:\n%s", merged)
	}
	if !strings.Contains(merged, "[plugins]") || !strings.Contains(merged, `enabled = ["agentelegraph"]`) {
		t.Fatalf("expected [plugins].enabled in config.toml:\n%s", merged)
	}

	// 4. Existing [plugins] table with other plugins appends agentelegraph without clobbering.
	existingPlugins := "[plugins]\nenabled = [\"other-plugin\"]\n"
	updated, err := MergeGrokPluginsEnabledTOML(configPath, &existingPlugins, "agentelegraph")
	if err != nil {
		t.Fatalf("MergeGrokPluginsEnabledTOML append: %v", err)
	}
	if !strings.Contains(updated, "other-plugin") || !strings.Contains(updated, "agentelegraph") {
		t.Fatalf("expected both plugins in merged config.toml:\n%s", updated)
	}

	// 5. Idempotency: already-enabled config returns unchanged verbatim.
	already := "# keep me\n[plugins]\nenabled = [\"agentelegraph\"]\n"
	unchanged, err := MergeGrokPluginsEnabledTOML(configPath, &already, "agentelegraph")
	if err != nil {
		t.Fatalf("MergeGrokPluginsEnabledTOML idempotent: %v", err)
	}
	if unchanged != already {
		t.Fatalf("expected verbatim unchanged TOML, got:\n%s", unchanged)
	}

	// 6. binPath with spaces remains unquoted for args-array Grok hooks.
	spacedBin := `/opt/my dir/bin/agentelegraph`
	spacedFiles, err := PlanSetup(SetupPlanInput{
		Clients:   []ClientKind{ClientGrok},
		HomeDir:   home,
		BinPath:   spacedBin,
		BrokerURL: "http://127.0.0.1:7337/mcp",
		Transport: MCPTransportStdioProxy,
	}, map[string]string{})
	if err != nil {
		t.Fatalf("PlanSetup grok spaced bin: %v", err)
	}
	for _, f := range spacedFiles {
		if filepath.Base(f.Path) == "hooks.json" {
			if !strings.Contains(f.Contents, `"command": "/opt/my dir/bin/agentelegraph"`) {
				t.Fatalf("expected unquoted command in args-array hooks.json:\n%s", f.Contents)
			}
		}
	}

	// 7. Invalid TOML and non-table [plugins] return SetupErrInvalidExistingConfig.
	for _, bad := range []string{"[plugins\n", "plugins = 123\n", "[plugins]\nenabled = \"not-an-array\"\n"} {
		badCopy := bad
		_, err := MergeGrokPluginsEnabledTOML(configPath, &badCopy, "agentelegraph")
		var se *SetupError
		if !errors.As(err, &se) || se.Kind != SetupErrInvalidExistingConfig {
			t.Fatalf("expected SetupErrInvalidExistingConfig for %q, got %v", bad, err)
		}
	}
}

func TestOpenCodeSetupPlansAndWritesPluginHelpers(t *testing.T) {
	home := t.TempDir()
	xdgConfigHome := filepath.Join(home, "xdg-config")
	configDir := OpenCodeConfigDir(home, xdgConfigHome)

	files, err := PlanSetup(SetupPlanInput{
		Clients:       []ClientKind{ClientOpenCode},
		HomeDir:       home,
		XDGConfigHome: xdgConfigHome,
		BinPath:       "/opt/local/bin/agentelegraph",
		BrokerURL:     "http://127.0.0.1:7337/mcp",
		Transport:     MCPTransportStdioProxy,
	}, map[string]string{})
	if err != nil {
		t.Fatalf("PlanSetup opencode: %v", err)
	}

	byPath := make(map[string]string, len(files))
	var helperPaths []string
	helpersDir := filepath.Join(configDir, "plugins", "agentelegraph")
	for _, f := range files {
		byPath[f.Path] = f.Contents
		if strings.HasPrefix(f.Path, helpersDir+string(filepath.Separator)) {
			helperPaths = append(helperPaths, f.Path)
		}
		if strings.HasSuffix(f.Path, "agentelegraph.test.ts") {
			t.Fatalf("unexpected test file in setup plan: %s", f.Path)
		}
	}

	scriptPath := filepath.Join(configDir, "plugins", "agentelegraph.ts")
	wantScript, err := fs.ReadFile(agentelegraph.PluginsFS, "plugins/opencode/agentelegraph.ts")
	if err != nil {
		t.Fatalf("read embedded agentelegraph.ts: %v", err)
	}
	if got, ok := byPath[scriptPath]; !ok || got != string(wantScript) {
		t.Fatalf("planned %s missing or mismatched (present=%v)", scriptPath, ok)
	}

	wantHelpers := []string{
		"env.ts",
		"envelopes.ts",
		"format.ts",
		"hooks.ts",
		"listener.ts",
		"state.ts",
		"types.ts",
	}
	wantHelperPaths := make([]string, len(wantHelpers))
	for i, name := range wantHelpers {
		wantHelperPaths[i] = filepath.Join(helpersDir, name)
	}
	if !slices.Equal(helperPaths, wantHelperPaths) {
		t.Fatalf("planned helper paths = %v, want %v", helperPaths, wantHelperPaths)
	}

	for _, name := range wantHelpers {
		embedPath := "plugins/opencode/agentelegraph/" + name
		wantBytes, err := fs.ReadFile(agentelegraph.PluginsFS, embedPath)
		if err != nil {
			t.Fatalf("read embedded %s: %v", embedPath, err)
		}
		destPath := filepath.Join(helpersDir, name)
		if got := byPath[destPath]; got != string(wantBytes) {
			t.Fatalf("planned %s contents mismatch", destPath)
		}
	}

	if err := ApplyPlan(files, false); err != nil {
		t.Fatalf("ApplyPlan opencode: %v", err)
	}

	for _, f := range files {
		gotBytes, err := os.ReadFile(f.Path)
		if err != nil {
			t.Fatalf("read applied %s: %v", f.Path, err)
		}
		if string(gotBytes) != f.Contents {
			t.Fatalf("applied %s contents mismatch", f.Path)
		}
	}
}

func TestCodexSetupPlansAgentPluginsV1ManifestMCPAndHooks(t *testing.T) {
	home := t.TempDir()
	bin := "/opt/local/bin/agentelegraph"

	files, err := PlanSetup(SetupPlanInput{
		Clients:   []ClientKind{ClientCodex},
		HomeDir:   home,
		BinPath:   bin,
		BrokerURL: "http://127.0.0.1:7337/mcp",
		Transport: MCPTransportStdioProxy,
	}, map[string]string{})
	if err != nil {
		t.Fatalf("PlanSetup codex: %v", err)
	}

	bySuffix := map[string]string{}
	for _, f := range files {
		rel, relErr := filepath.Rel(filepath.Join(home, ".codex", "plugins", "agentelegraph"), f.Path)
		if relErr != nil {
			t.Fatalf("rel path %s: %v", f.Path, relErr)
		}
		bySuffix[filepath.ToSlash(rel)] = f.Contents
	}

	var manifest map[string]any
	if err := json.Unmarshal([]byte(bySuffix["plugin.json"]), &manifest); err != nil {
		t.Fatalf("unmarshal codex plugin.json: %v", err)
	}
	if manifest["$schema"] != "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json" || manifest["name"] != "agentelegraph" {
		t.Fatalf("unexpected codex plugin.json: %#v", manifest)
	}

	var mcpDoc map[string]any
	if err := json.Unmarshal([]byte(bySuffix["mcp.json"]), &mcpDoc); err != nil {
		t.Fatalf("unmarshal codex mcp.json: %v", err)
	}
	entry := mcpDoc["mcpServers"].(map[string]any)["agentelegraph"].(map[string]any)
	if entry["type"] != "stdio" || entry["command"] != bin {
		t.Fatalf("unexpected codex mcp.json entry: %#v", entry)
	}

	if !strings.Contains(bySuffix["hooks/hooks.json"], bin+" hook codex-pre-tool-use") {
		t.Fatalf("expected rewritten hook command in codex hooks/hooks.json:\n%s", bySuffix["hooks/hooks.json"])
	}

	httpFiles, err := PlanSetup(SetupPlanInput{
		Clients:   []ClientKind{ClientCodex},
		HomeDir:   home,
		BinPath:   bin,
		BrokerURL: "http://127.0.0.1:8444/mcp",
		Transport: MCPTransportDirectHTTP,
	}, map[string]string{})
	if err != nil {
		t.Fatalf("PlanSetup codex direct-http: %v", err)
	}
	for _, f := range httpFiles {
		if filepath.Base(f.Path) == "mcp.json" {
			var doc map[string]any
			if err := json.Unmarshal([]byte(f.Contents), &doc); err != nil {
				t.Fatalf("unmarshal direct-http codex mcp.json: %v", err)
			}
			srv := doc["mcpServers"].(map[string]any)["agentelegraph"].(map[string]any)
			if srv["type"] != "streamable-http" || srv["url"] != "http://127.0.0.1:8444/mcp" {
				t.Fatalf("unexpected direct-http codex mcp.json entry: %#v", srv)
			}
		}
	}
}
