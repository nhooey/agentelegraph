package setup

import (
	"encoding/json"
	"encoding/xml"
	"errors"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	toml "github.com/pelletier/go-toml/v2"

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

func TestMergeGrokPluginsEnabledTOMLPreservesCommentsAndEdgeCases(t *testing.T) {
	configPath := "/tmp/grok-config.toml"

	t.Run("preserves_comments_inline_comments_and_other_tables", func(t *testing.T) {
		raw := strings.Join([]string{
			"# Top-level user header comment",
			"model = \"grok-code\" # default model",
			"",
			"[plugins] # plugin settings",
			"# keep this commented-out line",
			"enabled = [\"other-plugin\"] # keep inline comment",
			"extra_flag = true",
			"",
			"[permission]",
			"allow = [\"Bash(git *)\"] # allow git",
			"",
		}, "\n")
		merged, err := MergeGrokPluginsEnabledTOML(configPath, &raw, "agentelegraph")
		if err != nil {
			t.Fatalf("MergeGrokPluginsEnabledTOML: %v", err)
		}
		for _, keep := range []string{
			"# Top-level user header comment",
			"model = \"grok-code\" # default model",
			"[plugins] # plugin settings",
			"# keep this commented-out line",
			`enabled = ["other-plugin", "agentelegraph"] # keep inline comment`,
			"extra_flag = true",
			"allow = [\"Bash(git *)\"] # allow git",
		} {
			if !strings.Contains(merged, keep) {
				t.Errorf("merged TOML lost %q:\n%s", keep, merged)
			}
		}
	})

	t.Run("preserves_multiline_array_comments", func(t *testing.T) {
		raw := "# header\n[plugins]\nenabled = [\n  # first plugin comment\n  \"other-plugin\" # inline item comment\n] # trailing bracket comment\n"
		merged, err := MergeGrokPluginsEnabledTOML(configPath, &raw, "agentelegraph")
		if err != nil {
			t.Fatalf("MergeGrokPluginsEnabledTOML multiline: %v", err)
		}
		for _, keep := range []string{
			"# header",
			"# first plugin comment",
			"\"other-plugin\", # inline item comment",
			"  \"agentelegraph\",",
			"] # trailing bracket comment",
		} {
			if !strings.Contains(merged, keep) {
				t.Errorf("merged multiline TOML lost %q:\n%s", keep, merged)
			}
		}
		var doc map[string]any
		if err := toml.Unmarshal([]byte(merged), &doc); err != nil {
			t.Fatalf("unmarshal merged multiline TOML: %v\n%s", err, merged)
		}
	})

	t.Run("existing_plugins_table_without_enabled_and_commented_out_enabled", func(t *testing.T) {
		raw := "# header\n[plugins]\n# enabled = [\"disabled\"]\nauto_update = false\n\n# next section\n[other]\nkey = \"val\"\n"
		merged, err := MergeGrokPluginsEnabledTOML(configPath, &raw, "agentelegraph")
		if err != nil {
			t.Fatalf("MergeGrokPluginsEnabledTOML missing enabled key: %v", err)
		}
		for _, keep := range []string{
			"# enabled = [\"disabled\"]",
			"auto_update = false\nenabled = [\"agentelegraph\"]\n",
			"# next section\n[other]\nkey = \"val\"\n",
		} {
			if !strings.Contains(merged, keep) {
				t.Errorf("merged TOML missing %q:\n%s", keep, merged)
			}
		}
	})

	t.Run("crlf_line_endings_preserved", func(t *testing.T) {
		raw := "# crlf file\r\n[plugins]\r\nauto_update = true\r\n\r\n[permission]\r\nallow = []\r\n"
		merged, err := MergeGrokPluginsEnabledTOML(configPath, &raw, "agentelegraph")
		if err != nil {
			t.Fatalf("MergeGrokPluginsEnabledTOML CRLF: %v", err)
		}
		if !strings.Contains(merged, "auto_update = true\r\nenabled = [\"agentelegraph\"]\r\n") {
			t.Fatalf("expected CRLF insertion in merged TOML:\n%q", merged)
		}
	})

	t.Run("dotted_and_inline_plugins_forms", func(t *testing.T) {
		dottedEnabled := "# dotted\nplugins.enabled = [\"other\"] # inline\n"
		got1, err := MergeGrokPluginsEnabledTOML(configPath, &dottedEnabled, "agentelegraph")
		if err != nil {
			t.Fatalf("dotted plugins.enabled: %v", err)
		}
		if !strings.Contains(got1, `plugins.enabled = ["other", "agentelegraph"] # inline`) {
			t.Fatalf("unexpected dotted merge:\n%s", got1)
		}

		dottedOther := "# dotted other\nplugins.auto_update = true\n"
		got2, err := MergeGrokPluginsEnabledTOML(configPath, &dottedOther, "agentelegraph")
		if err != nil {
			t.Fatalf("dotted plugins.auto_update: %v", err)
		}
		if !strings.Contains(got2, `plugins.enabled = ["agentelegraph"]`) {
			t.Fatalf("unexpected dotted other merge:\n%s", got2)
		}

		inlineTbl := "# inline table\nplugins = { auto_update = true } # comment\n"
		got3, err := MergeGrokPluginsEnabledTOML(configPath, &inlineTbl, "agentelegraph")
		if err != nil {
			t.Fatalf("inline table without enabled: %v", err)
		}
		if !strings.Contains(got3, `enabled = ["agentelegraph"]`) || !strings.Contains(got3, "# comment") {
			t.Fatalf("unexpected inline table merge:\n%s", got3)
		}
	})

	t.Run("empty_array_and_invalid_bool_enabled", func(t *testing.T) {
		emptyArr := "[plugins]\nenabled = [] # empty\n"
		got, err := MergeGrokPluginsEnabledTOML(configPath, &emptyArr, "agentelegraph")
		if err != nil {
			t.Fatalf("empty array merge: %v", err)
		}
		if !strings.Contains(got, `enabled = ["agentelegraph"] # empty`) {
			t.Fatalf("unexpected empty array merge:\n%s", got)
		}

		badBool := "[plugins]\nenabled = false\n"
		_, err = MergeGrokPluginsEnabledTOML(configPath, &badBool, "agentelegraph")
		var se *SetupError
		if !errors.As(err, &se) || se.Kind != SetupErrInvalidExistingConfig {
			t.Fatalf("expected SetupErrInvalidExistingConfig for boolean enabled, got %v", err)
		}
	})

	t.Run("plugins_subtable_not_confused_with_plugins_table", func(t *testing.T) {
		cases := []struct {
			name   string
			raw    string
			checks []string
		}{
			{
				name: "subtable_before_plugins",
				raw:  "[plugins.agentelegraph]\nfoo = 1\n\n[plugins]\nauto_update = true\n",
				checks: []string{
					"[plugins.agentelegraph]\nfoo = 1\n",
					"[plugins]\nauto_update = true\nenabled = [\"agentelegraph\"]\n",
				},
			},
			{
				name: "subtable_after_plugins",
				raw:  "[plugins]\nauto_update = true\n\n[plugins.agentelegraph]\nfoo = 1\n",
				checks: []string{
					"[plugins]\nauto_update = true\nenabled = [\"agentelegraph\"]\n",
					"[plugins.agentelegraph]\nfoo = 1\n",
				},
			},
			{
				name: "subtable_standalone_without_plugins",
				raw:  "# subtable only\n[plugins.agentelegraph]\nfoo = 1\n",
				checks: []string{
					"# subtable only\n[plugins.agentelegraph]\nfoo = 1\n",
					"[plugins]\nenabled = [\"agentelegraph\"]\n",
				},
			},
		}
		for _, tc := range cases {
			t.Run(tc.name, func(t *testing.T) {
				raw := tc.raw
				merged, err := MergeGrokPluginsEnabledTOML(configPath, &raw, "agentelegraph")
				if err != nil {
					t.Fatalf("MergeGrokPluginsEnabledTOML(%s): %v", tc.name, err)
				}
				for _, want := range tc.checks {
					if !strings.Contains(merged, want) {
						t.Errorf("merged TOML missing %q:\n%s", want, merged)
					}
				}
				var doc map[string]any
				if err := toml.Unmarshal([]byte(merged), &doc); err != nil {
					t.Fatalf("round-trip unmarshal failed: %v\n%s", err, merged)
				}
				plugins := doc["plugins"].(map[string]any)
				sub := plugins["agentelegraph"].(map[string]any)
				if sub["foo"] != int64(1) {
					t.Fatalf("expected [plugins.agentelegraph].foo = 1 preserved, got %#v", sub)
				}
				if _, leaked := sub["enabled"]; leaked {
					t.Fatalf("enabled leaked into [plugins.agentelegraph]: %#v", sub)
				}
			})
		}
	})

	t.Run("inline_table_with_existing_enabled_and_empty_multiline_comment", func(t *testing.T) {
		withEnabled := "plugins = { enabled = [\"other\"], auto_update = true } # keep\n"
		got, err := MergeGrokPluginsEnabledTOML(configPath, &withEnabled, "agentelegraph")
		if err != nil {
			t.Fatalf("inline table with existing enabled: %v", err)
		}
		if got != "plugins = { enabled = [\"other\", \"agentelegraph\"], auto_update = true } # keep\n" {
			t.Fatalf("unexpected inline table enabled splice:\n%s", got)
		}

		emptyMultiline := "plugins = {\n  # keep me\n}\n"
		gotEmpty, err := MergeGrokPluginsEnabledTOML(configPath, &emptyMultiline, "agentelegraph")
		if err != nil {
			t.Fatalf("empty multiline inline table: %v", err)
		}
		if !strings.Contains(gotEmpty, "# keep me") || !strings.Contains(gotEmpty, `enabled = ["agentelegraph"]`) {
			t.Fatalf("empty multiline inline table lost comment or enabled:\n%s", gotEmpty)
		}
	})

	t.Run("no_trailing_newline_with_and_without_plugins_table", func(t *testing.T) {
		withoutPlugins := "model = \"grok-code\""
		got1, err := MergeGrokPluginsEnabledTOML(configPath, &withoutPlugins, "agentelegraph")
		if err != nil {
			t.Fatalf("no trailing newline without [plugins]: %v", err)
		}
		if got1 != "model = \"grok-code\"\n\n[plugins]\nenabled = [\"agentelegraph\"]\n" {
			t.Fatalf("unexpected merge without [plugins] and no trailing newline: %q", got1)
		}

		withPluginsHeaderOnly := "[plugins]"
		got2, err := MergeGrokPluginsEnabledTOML(configPath, &withPluginsHeaderOnly, "agentelegraph")
		if err != nil {
			t.Fatalf("no trailing newline [plugins] header only: %v", err)
		}
		if got2 != "[plugins]\nenabled = [\"agentelegraph\"]\n" {
			t.Fatalf("unexpected merge [plugins] header only: %q", got2)
		}

		withPluginsKeyNoNL := "[plugins]\nauto_update = true"
		got3, err := MergeGrokPluginsEnabledTOML(configPath, &withPluginsKeyNoNL, "agentelegraph")
		if err != nil {
			t.Fatalf("no trailing newline [plugins] with key: %v", err)
		}
		if got3 != "[plugins]\nauto_update = true\nenabled = [\"agentelegraph\"]\n" {
			t.Fatalf("unexpected merge [plugins] with key and no trailing newline: %q", got3)
		}
	})
}

func TestSetupForwardsConfigAndEndpointFlagsAndDeduplicatesClients(t *testing.T) {
	home := t.TempDir()
	bin := "/opt/local/bin/agentelegraph"
	customCfg := "/etc/agentelegraph/custom.yaml"
	brokerURL := "http://[::1]:8444/custom-mcp"

	// Include duplicate clients (and aliases parsed via ParseSetupClient).
	claudeAlias, err := ParseSetupClient("claude-code")
	if err != nil {
		t.Fatal(err)
	}
	awAlias, err := ParseSetupClient("grok-desktop")
	if err != nil {
		t.Fatal(err)
	}

	files, err := PlanSetup(SetupPlanInput{
		Clients: []ClientKind{
			ClientAgy,
			ClientClaude,
			claudeAlias,
			ClientCodex,
			ClientGrok,
			ClientOpenCode,
			ClientAgentsWindow,
			awAlias,
			ClientClaudeDesktop,
			ClientAgy,
		},
		HomeDir:    home,
		BinPath:    bin,
		BrokerURL:  brokerURL,
		ConfigPath: customCfg,
		Transport:  MCPTransportStdioProxy,
	}, map[string]string{})
	if err != nil {
		t.Fatalf("PlanSetup: %v", err)
	}

	// Verify zero duplicate planned file paths.
	seen := map[string]bool{}
	bySuffix := map[string]string{}
	for _, f := range files {
		if seen[f.Path] {
			t.Fatalf("duplicate planned file path: %s", f.Path)
		}
		seen[f.Path] = true
		bySuffix[filepath.ToSlash(strings.TrimPrefix(f.Path, home+string(filepath.Separator)))] = f.Contents
	}

	wantProxyArgs := []any{"mcp-proxy", "--config", customCfg, "--host", "::1", "--port", "8444", "--mcp-path", "/custom-mcp"}

	// 1. Antigravity mcp_config.json + sidecar.json
	var agyMCP map[string]any
	if err := json.Unmarshal([]byte(bySuffix[".gemini/config/plugins/agentelegraph/mcp_config.json"]), &agyMCP); err != nil {
		t.Fatal(err)
	}
	agyArgs := agyMCP["mcpServers"].(map[string]any)["broker"].(map[string]any)["args"].([]any)
	if !slices.Equal(agyArgs, wantProxyArgs) {
		t.Fatalf("agy mcp args = %v, want %v", agyArgs, wantProxyArgs)
	}

	var sidecar map[string]any
	if err := json.Unmarshal([]byte(bySuffix[".gemini/config/plugins/agentelegraph/sidecars/agentelegraph-push/sidecar.json"]), &sidecar); err != nil {
		t.Fatal(err)
	}
	wantSidecarArgs := []any{"push-bridge", "--harness", "antigravity-app", "--config", customCfg, "--host", "::1", "--port", "8444"}
	if got := sidecar["args"].([]any); !slices.Equal(got, wantSidecarArgs) {
		t.Fatalf("sidecar args = %v, want %v", got, wantSidecarArgs)
	}

	// 2. Claude .mcp.json & Grok mcp.json
	var claudeMCP map[string]any
	if err := json.Unmarshal([]byte(bySuffix[".claude/plugins/agentelegraph/.mcp.json"]), &claudeMCP); err != nil {
		t.Fatal(err)
	}
	if got := claudeMCP["mcpServers"].(map[string]any)["agentelegraph"].(map[string]any)["args"].([]any); !slices.Equal(got, wantProxyArgs) {
		t.Fatalf("claude mcp args = %v, want %v", got, wantProxyArgs)
	}

	// 3. OpenCode opencode.json
	var ocDoc map[string]any
	if err := json.Unmarshal([]byte(bySuffix[".config/opencode/opencode.json"]), &ocDoc); err != nil {
		t.Fatal(err)
	}
	wantOCCommand := append([]any{bin}, wantProxyArgs...)
	if got := ocDoc["mcp"].(map[string]any)["agentelegraph"].(map[string]any)["command"].([]any); !slices.Equal(got, wantOCCommand) {
		t.Fatalf("opencode command = %v, want %v", got, wantOCCommand)
	}

	// 4. Desktop JSON (Agents Window)
	var awDoc map[string]any
	if err := json.Unmarshal([]byte(bySuffix[".cursor/mcp.json"]), &awDoc); err != nil {
		t.Fatal(err)
	}
	if got := awDoc["mcpServers"].(map[string]any)["agentelegraph_broker"].(map[string]any)["args"].([]any); !slices.Equal(got, wantProxyArgs) {
		t.Fatalf("agents-window args = %v, want %v", got, wantProxyArgs)
	}
}

func TestRenderLaunchdPlistXMLEscapesSpecialCharacters(t *testing.T) {
	binPath := `/opt/A & B <tools>/bin/agentelegraph "dev"`
	logDir := `/var/logs/O'Brien/my <dir> & logs`
	extraArgs := []string{
		"--config", `/etc/cfg & <prod>/config "1".yaml`,
		"--mcp-path", `/mcp?a=1&b=<2>`,
	}

	plist := RenderLaunchdPlistWithArgs(binPath, logDir, extraArgs)
	if plist == "" {
		t.Fatal("RenderLaunchdPlistWithArgs returned empty string")
	}

	// Parse rendered XML with encoding/xml and extract all <string> elements.
	dec := xml.NewDecoder(strings.NewReader(plist))
	var stringsFound []string
	for {
		tok, err := dec.Token()
		if errors.Is(err, io.EOF) {
			break
		}
		if err != nil {
			t.Fatalf("rendered plist is not valid XML: %v\n%s", err, plist)
		}
		if se, ok := tok.(xml.StartElement); ok && se.Name.Local == "string" {
			var val string
			if err := dec.DecodeElement(&val, &se); err != nil {
				t.Fatalf("decode <string>: %v", err)
			}
			stringsFound = append(stringsFound, val)
		}
	}

	wantStrings := []string{
		"io.github.nhooey.agentelegraph",
		binPath,
		"serve",
		"--config", `/etc/cfg & <prod>/config "1".yaml`,
		"--mcp-path", `/mcp?a=1&b=<2>`,
		filepath.Join(logDir, "agentelegraph.stdout.log"),
		filepath.Join(logDir, "agentelegraph.stderr.log"),
	}
	if !slices.Equal(stringsFound, wantStrings) {
		t.Fatalf("decoded XML <string> elements =\n  %q\nwant:\n  %q\nplist:\n%s", stringsFound, wantStrings, plist)
	}
}
