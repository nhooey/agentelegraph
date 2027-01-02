package harness_test

import (
	"bytes"
	"encoding/json"
	"io/fs"
	"os"
	"path/filepath"
	"reflect"
	"regexp"
	"slices"
	"strings"
	"testing"

	"github.com/santhosh-tekuri/jsonschema/v6"

	"github.com/nhooey/agentelegraph"
	"github.com/nhooey/agentelegraph/internal/core/harness"
)

type pinnedSpecsRegistry struct {
	SchemaVersion int `json:"schema_version"`
	Canonical     struct {
		Lifecycle struct {
			SchemaVersion int                        `json:"schema_version"`
			HookModes     []string                   `json:"hook_modes"`
			Events        map[string]json.RawMessage `json:"events"`
		} `json:"lifecycle"`
		Plugins struct {
			SchemaVersion       int      `json:"schema_version"`
			Surfaces            []string `json:"surfaces"`
			PackagingInvariants []string `json:"packaging_invariants"`
		} `json:"plugins"`
	} `json:"canonical"`
	Harnesses map[string]pinnedHarnessSpec `json:"harnesses"`
}

type pinnedHarnessSpec struct {
	Meta struct {
		Harness     string `json:"harness"`
		DisplayName string `json:"display_name"`
		Vendor      string `json:"vendor"`
		Binary      string `json:"binary"`
	} `json:"meta"`
	Tools struct {
		MCPNamingPattern string `json:"mcp_naming_pattern"`
	} `json:"tools"`
	Plugins struct {
		InstallMode *string `json:"install_mode"`
		Surfaces    map[string]struct {
			Paths              []string `json:"paths"`
			NativeName         *string  `json:"native_name"`
			VerificationStatus string   `json:"verification_status"`
		} `json:"surfaces"`
		Packaging map[string]struct {
			Value              any      `json:"value"`
			Paths              []string `json:"paths"`
			PackageExports     []string `json:"package_exports"`
			Format             *string  `json:"format"`
			VerificationStatus string   `json:"verification_status"`
		} `json:"packaging"`
	} `json:"plugins"`
	Lifecycle struct {
		ExecutionModel struct {
			ConfigShapes      []string `json:"config_shapes"`
			HandlerTypes      []string `json:"handler_types"`
			Transport         string   `json:"transport"`
			FailPolicyDefault string   `json:"fail_policy_default"`
			MatcherModel      string   `json:"matcher_model"`
			WireSchema        *struct {
				EnvelopeStyle string            `json:"envelope_style"`
				ExitCodeBlock *int              `json:"exit_code_block"`
				VerdictMap    map[string]string `json:"verdict_map"`
				AskFallback   string            `json:"ask_fallback"`
			} `json:"wire_schema"`
		} `json:"execution_model"`
		Events map[string]struct {
			NativeName         *string  `json:"native_name"`
			Aliases            []string `json:"aliases"`
			Capabilities       []string `json:"capabilities"`
			ConfigShape        *string  `json:"config_shape"`
			VerificationStatus string   `json:"verification_status"`
		} `json:"events"`
	} `json:"lifecycle"`
}

func loadPinnedSpecs(t *testing.T) pinnedSpecsRegistry {
	t.Helper()
	raw, err := os.ReadFile(filepath.Join("testdata", "agent-harness-specs.json"))
	if err != nil {
		t.Fatalf("read pinned agent-harness-specs.json: %v", err)
	}
	var reg pinnedSpecsRegistry
	if err := json.Unmarshal(raw, &reg); err != nil {
		t.Fatalf("unmarshal pinned agent-harness-specs.json: %v", err)
	}
	return reg
}

func compileTestSchema(t *testing.T, schemaFile string) *jsonschema.Schema {
	t.Helper()
	path := filepath.Join("testdata", "schemas", schemaFile)
	raw, err := os.ReadFile(path)
	if err != nil {
		t.Fatalf("read schema %s: %v", path, err)
	}
	doc, err := jsonschema.UnmarshalJSON(bytes.NewReader(raw))
	if err != nil {
		t.Fatalf("parse schema %s: %v", path, err)
	}
	compiler := jsonschema.NewCompiler()
	url := "https://agentelegraph.local/schemas/" + schemaFile
	if err := compiler.AddResource(url, doc); err != nil {
		t.Fatalf("add schema resource %s: %v", schemaFile, err)
	}
	compiled, err := compiler.Compile(url)
	if err != nil {
		t.Fatalf("compile schema %s: %v", schemaFile, err)
	}
	return compiled
}

func validateEmbeddedJSONAgainstSchema(t *testing.T, assetPath, schemaFile string) map[string]any {
	t.Helper()
	raw, err := fs.ReadFile(agentelegraph.PluginsFS, assetPath)
	if err != nil {
		t.Fatalf("read embedded plugin asset %s: %v", assetPath, err)
	}
	inst, err := jsonschema.UnmarshalJSON(bytes.NewReader(raw))
	if err != nil {
		t.Fatalf("parse JSON %s: %v", assetPath, err)
	}
	schema := compileTestSchema(t, schemaFile)
	if err := schema.Validate(inst); err != nil {
		t.Fatalf("%s failed strict schema validation (%s): %v", assetPath, schemaFile, err)
	}
	obj, ok := inst.(map[string]any)
	if !ok {
		t.Fatalf("%s: expected top-level JSON object", assetPath)
	}
	return obj
}

func stringVal(v any) string {
	s, _ := v.(string)
	return s
}

func TestHarnessRegistryMatchesPinnedAgentHarnessSpecs(t *testing.T) {
	specs := loadPinnedSpecs(t)

	if !slices.Equal(harness.CanonicalHookModes, specs.Canonical.Lifecycle.HookModes) {
		t.Fatalf("CanonicalHookModes = %v, want %v", harness.CanonicalHookModes, specs.Canonical.Lifecycle.HookModes)
	}

	all := harness.All()
	if len(all) != len(specs.Harnesses) {
		t.Fatalf("adapter count = %d, want %d from agent-harness-specs", len(all), len(specs.Harnesses))
	}

	wantPackaging := map[string]struct {
		agentPluginsStandard any
		marketplace          any
		symlinkTolerance     any
	}{
		"antigravity-cli": {agentPluginsStandard: "1.1.0", marketplace: false, symlinkTolerance: "inside_root_only"},
		"claude-code":     {agentPluginsStandard: false, marketplace: false, symlinkTolerance: true},
		"codex":           {agentPluginsStandard: "1.0.0", marketplace: true, symlinkTolerance: false},
		"grok-build":      {agentPluginsStandard: false, marketplace: false, symlinkTolerance: true},
		"opencode":        {agentPluginsStandard: false, marketplace: false, symlinkTolerance: true},
	}

	for _, adapter := range all {
		t.Run(adapter.Spec.SpecID, func(t *testing.T) {
			spec, ok := specs.Harnesses[adapter.Spec.SpecID]
			if !ok {
				t.Fatalf("adapter %s references unknown spec ID %q", adapter.Harness, adapter.Spec.SpecID)
			}
			if adapter.BinaryName != spec.Meta.Binary {
				t.Errorf("BinaryName = %q, want %q", adapter.BinaryName, spec.Meta.Binary)
			}
			if adapter.Spec.MCPNamingPattern != spec.Tools.MCPNamingPattern {
				t.Errorf("MCPNamingPattern = %q, want %q", adapter.Spec.MCPNamingPattern, spec.Tools.MCPNamingPattern)
			}
			if got := stringVal(spec.Plugins.Packaging["packaging.manifest"].Value); adapter.Spec.ManifestPath != got {
				t.Errorf("ManifestPath = %q, want %q", adapter.Spec.ManifestPath, got)
			}
			if got := stringVal(spec.Plugins.Packaging["packaging.hook_file_path"].Value); adapter.Spec.HookFilePath != got {
				t.Errorf("HookFilePath = %q, want %q", adapter.Spec.HookFilePath, got)
			}
			if got := stringVal(spec.Plugins.Packaging["packaging.agent_plugins_standard"].Value); adapter.Spec.AgentPluginsStandard != got {
				t.Errorf("AgentPluginsStandard = %q, want %q", adapter.Spec.AgentPluginsStandard, got)
			}
			if got := stringVal(spec.Plugins.Packaging["packaging.vendor_namespace_dir"].Value); adapter.Spec.VendorNamespaceDir != got {
				t.Errorf("VendorNamespaceDir = %q, want %q", adapter.Spec.VendorNamespaceDir, got)
			}

			wantPkg, hasPkg := wantPackaging[adapter.Spec.SpecID]
			if !hasPkg {
				t.Fatalf("missing expected packaging invariants table entry for %q", adapter.Spec.SpecID)
			}
			if got := spec.Plugins.Packaging["packaging.agent_plugins_standard"].Value; !reflect.DeepEqual(got, wantPkg.agentPluginsStandard) {
				t.Errorf("packaging.agent_plugins_standard = %#v (%T), want %#v (%T)", got, got, wantPkg.agentPluginsStandard, wantPkg.agentPluginsStandard)
			}
			if got := spec.Plugins.Packaging["packaging.marketplace"].Value; !reflect.DeepEqual(got, wantPkg.marketplace) {
				t.Errorf("packaging.marketplace = %#v (%T), want %#v (%T)", got, got, wantPkg.marketplace, wantPkg.marketplace)
			}
			if got := spec.Plugins.Packaging["packaging.symlink_tolerance"].Value; !reflect.DeepEqual(got, wantPkg.symlinkTolerance) {
				t.Errorf("packaging.symlink_tolerance = %#v (%T), want %#v (%T)", got, got, wantPkg.symlinkTolerance, wantPkg.symlinkTolerance)
			}

			specMCPPaths := spec.Plugins.Surfaces["plugin.mcp_servers"].Paths
			if !slices.Equal(adapter.Spec.MCPConfigPaths, specMCPPaths) {
				t.Errorf("MCPConfigPaths = %v, want %v", adapter.Spec.MCPConfigPaths, specMCPPaths)
			}

			wantShapes := make([]harness.HookConfigShape, 0, len(spec.Lifecycle.ExecutionModel.ConfigShapes))
			for _, s := range spec.Lifecycle.ExecutionModel.ConfigShapes {
				wantShapes = append(wantShapes, harness.HookConfigShape(s))
			}
			if !slices.Equal(adapter.Spec.ConfigShapes, wantShapes) {
				t.Errorf("ConfigShapes = %v, want %v", adapter.Spec.ConfigShapes, wantShapes)
			}

			ws := spec.Lifecycle.ExecutionModel.WireSchema
			if adapter.Spec.SpecID == "grok-build" {
				if ws != nil {
					t.Errorf("grok-build wire_schema = %+v, expected nil in pinned spec (update test when upstream adds wire_schema)", ws)
				}
			} else {
				if ws == nil {
					t.Fatalf("wire_schema is nil for %q in pinned specs", adapter.Spec.SpecID)
				}
				if string(adapter.Spec.EnvelopeStyle) != ws.EnvelopeStyle {
					t.Errorf("EnvelopeStyle = %q, want %q", adapter.Spec.EnvelopeStyle, ws.EnvelopeStyle)
				}
				if (adapter.Spec.ExitCodeBlock == nil) != (ws.ExitCodeBlock == nil) {
					t.Errorf("ExitCodeBlock nil mismatch: got %v, want %v", adapter.Spec.ExitCodeBlock, ws.ExitCodeBlock)
				} else if adapter.Spec.ExitCodeBlock != nil && *adapter.Spec.ExitCodeBlock != *ws.ExitCodeBlock {
					t.Errorf("ExitCodeBlock = %d, want %d", *adapter.Spec.ExitCodeBlock, *ws.ExitCodeBlock)
				}
			}

			for canonicalEvent, nativeName := range adapter.Spec.LifecycleEvents {
				if _, exists := specs.Canonical.Lifecycle.Events[canonicalEvent]; !exists {
					t.Errorf("lifecycle event %q is absent from canonical/lifecycle.yaml", canonicalEvent)
				}
				evSpec, exists := spec.Lifecycle.Events[canonicalEvent]
				if !exists {
					t.Errorf("lifecycle event %q is absent from harnesses/%s/lifecycle.yaml", canonicalEvent, adapter.Spec.SpecID)
					continue
				}
				if evSpec.NativeName == nil || *evSpec.NativeName != nativeName {
					t.Errorf("event %q native_name = %q, want %v", canonicalEvent, nativeName, evSpec.NativeName)
				}
			}
		})
	}
}

func nativeEventShapes(spec pinnedHarnessSpec) map[string]string {
	shapes := make(map[string]string, len(spec.Lifecycle.Events))
	for _, ev := range spec.Lifecycle.Events {
		if ev.NativeName == nil || *ev.NativeName == "" {
			continue
		}
		shape := ""
		if ev.ConfigShape != nil {
			shape = *ev.ConfigShape
		}
		shapes[*ev.NativeName] = shape
	}
	return shapes
}

func assertPathAbsent(t *testing.T, assetPath string) {
	t.Helper()
	if _, err := fs.Stat(agentelegraph.PluginsFS, assetPath); err == nil {
		t.Fatalf("unexpected legacy or ignored plugin file exists: %s", assetPath)
	}
}

var nonBrokerToolNames = []string{
	"Bash",
	"read_file",
	"run_command",
	"mcp__other__wait",
	"other_server__register",
	"mcp_other_register",
}

func assertMatcherMatchesAndExcludes(t *testing.T, assetPath, eventName, pattern string, wantMatch, wantExclude []string) {
	t.Helper()
	re, err := regexp.Compile(pattern)
	if err != nil {
		t.Fatalf("%s %s matcher %q failed to compile: %v", assetPath, eventName, pattern, err)
	}
	for _, name := range wantMatch {
		if !re.MatchString(name) {
			t.Errorf("%s %s matcher %q does not match canonical MCP tool %q", assetPath, eventName, pattern, name)
		}
	}
	for _, name := range wantExclude {
		if re.MatchString(name) {
			t.Errorf("%s %s matcher %q unexpectedly matched non-target tool %q", assetPath, eventName, pattern, name)
		}
	}
}

func TestAllFiveHarnessPluginsValidateStrictlyAgainstSchemasAndSpecs(t *testing.T) {
	specs := loadPinnedSpecs(t)
	allSixTools := []string{"register", "wait", "send", "revoke", "ack", "query"}
	regAndWait := []string{"register", "wait"}

	versions := map[string]string{}

	t.Run("antigravity", func(t *testing.T) {
		adapter, _ := harness.Lookup(harness.HarnessAntigravity)
		spec := specs.Harnesses[adapter.Spec.SpecID]

		manifest := validateEmbeddedJSONAgainstSchema(t, "plugins/antigravity/plugin.json", "plugin-manifest-native.schema.json")
		versions["antigravity"] = stringVal(manifest["version"])
		validateEmbeddedJSONAgainstSchema(t, "plugins/antigravity/mcp_config.json", "mcp-antigravity.schema.json")
		hooksDoc := validateEmbeddedJSONAgainstSchema(t, "plugins/antigravity/hooks.json", "hooks-antigravity.schema.json")
		validateEmbeddedJSONAgainstSchema(t, "plugins/antigravity/sidecars/agentelegraph-push/sidecar.json", "sidecar-antigravity.schema.json")
		assertPathAbsent(t, "plugins/antigravity/hooks/hooks.json")

		validEvents := nativeEventShapes(spec)
		group := hooksDoc["agentelegraph"].(map[string]any)
		for eventName, rawEntries := range group {
			wantShape, ok := validEvents[eventName]
			if !ok {
				t.Errorf("plugins/antigravity/hooks.json event %q is not declared in harnesses/antigravity-cli/lifecycle.yaml", eventName)
				continue
			}
			entries := rawEntries.([]any)
			first := entries[0].(map[string]any)
			_, hasHooksKey := first["hooks"]
			if wantShape == "flat" && hasHooksKey {
				t.Errorf("plugins/antigravity/hooks.json event %q must use flat shape per lifecycle.yaml", eventName)
			}
			if wantShape == "grouped" && !hasHooksKey {
				t.Errorf("plugins/antigravity/hooks.json event %q must use grouped shape per lifecycle.yaml", eventName)
			}
		}

		preMatcher := group["PreToolUse"].([]any)[0].(map[string]any)["matcher"].(string)
		postMatcher := group["PostToolUse"].([]any)[0].(map[string]any)["matcher"].(string)
		preNames := []string{"call_mcp_tool"}
		for _, tool := range allSixTools {
			preNames = append(preNames, adapter.FormatMCPToolName("agentelegraph_broker", tool))
		}
		assertMatcherMatchesAndExcludes(t, "plugins/antigravity/hooks.json", "PreToolUse", preMatcher, preNames, nonBrokerToolNames)

		postNames := []string{"call_mcp_tool"}
		for _, tool := range regAndWait {
			postNames = append(postNames, adapter.FormatMCPToolName("agentelegraph_broker", tool))
		}
		postExcludes := append(slices.Clone(nonBrokerToolNames),
			adapter.FormatMCPToolName("agentelegraph_broker", "send"),
			adapter.FormatMCPToolName("agentelegraph_broker", "query"),
		)
		assertMatcherMatchesAndExcludes(t, "plugins/antigravity/hooks.json", "PostToolUse", postMatcher, postNames, postExcludes)
	})

	t.Run("claude-code", func(t *testing.T) {
		adapter, _ := harness.Lookup(harness.HarnessClaudeCode)
		spec := specs.Harnesses[adapter.Spec.SpecID]

		manifest := validateEmbeddedJSONAgainstSchema(t, "plugins/claude/.claude-plugin/plugin.json", "plugin-manifest-native.schema.json")
		versions["claude"] = stringVal(manifest["version"])
		validateEmbeddedJSONAgainstSchema(t, "plugins/claude/.mcp.json", "mcp-legacy-claude.schema.json")
		hooksDoc := validateEmbeddedJSONAgainstSchema(t, "plugins/claude/hooks/hooks.json", "hooks-grouped-shell.schema.json")
		assertPathAbsent(t, "plugins/claude/plugin.json")
		assertPathAbsent(t, "plugins/claude/hooks.json")

		validEvents := nativeEventShapes(spec)
		hooksMap := hooksDoc["hooks"].(map[string]any)
		for eventName := range hooksMap {
			if _, ok := validEvents[eventName]; !ok {
				t.Errorf("plugins/claude/hooks/hooks.json event %q is not declared in harnesses/claude-code/lifecycle.yaml", eventName)
			}
		}

		preMatcher := hooksMap["PreToolUse"].([]any)[0].(map[string]any)["matcher"].(string)
		var preNames []string
		for _, tool := range allSixTools {
			preNames = append(preNames,
				adapter.FormatMCPToolName("agentelegraph", tool),
				adapter.FormatMCPToolName("plugin_agentelegraph_agentelegraph", tool),
			)
		}
		assertMatcherMatchesAndExcludes(t, "plugins/claude/hooks/hooks.json", "PreToolUse", preMatcher, preNames, nonBrokerToolNames)

		postEntries := hooksMap["PostToolUse"].([]any)
		if len(postEntries) != 2 {
			t.Fatalf("plugins/claude/hooks/hooks.json PostToolUse entries = %d, want 2", len(postEntries))
		}
		postRegMatcher := postEntries[0].(map[string]any)["matcher"].(string)
		var postRegNames []string
		for _, tool := range regAndWait {
			postRegNames = append(postRegNames,
				adapter.FormatMCPToolName("agentelegraph", tool),
				adapter.FormatMCPToolName("plugin_agentelegraph_agentelegraph", tool),
			)
		}
		postRegExcludes := append(slices.Clone(nonBrokerToolNames), adapter.FormatMCPToolName("agentelegraph", "send"))
		assertMatcherMatchesAndExcludes(t, "plugins/claude/hooks/hooks.json", "PostToolUse[0]", postRegMatcher, postRegNames, postRegExcludes)

		postWaitMatcher := postEntries[1].(map[string]any)["matcher"].(string)
		var postWaitNames []string
		for _, tool := range []string{"wait", "send", "revoke", "query", "ack"} {
			postWaitNames = append(postWaitNames,
				adapter.FormatMCPToolName("agentelegraph", tool),
				adapter.FormatMCPToolName("plugin_agentelegraph_agentelegraph", tool),
			)
		}
		postWaitExcludes := append(slices.Clone(nonBrokerToolNames), adapter.FormatMCPToolName("agentelegraph", "register"))
		assertMatcherMatchesAndExcludes(t, "plugins/claude/hooks/hooks.json", "PostToolUse[1]", postWaitMatcher, postWaitNames, postWaitExcludes)
	})

	t.Run("codex", func(t *testing.T) {
		adapter, _ := harness.Lookup(harness.HarnessCodex)
		spec := specs.Harnesses[adapter.Spec.SpecID]

		manifest := validateEmbeddedJSONAgainstSchema(t, "plugins/codex/plugin.json", "plugin-manifest-agent-plugins-1.0.schema.json")
		versions["codex"] = stringVal(manifest["version"])
		validateEmbeddedJSONAgainstSchema(t, "plugins/codex/mcp.json", "mcp-agent-plugins.schema.json")
		hooksDoc := validateEmbeddedJSONAgainstSchema(t, "plugins/codex/hooks/hooks.json", "hooks-grouped-shell.schema.json")
		assertPathAbsent(t, "plugins/codex/.codex-plugin/plugin.json")
		assertPathAbsent(t, "plugins/codex/.mcp.json")

		validEvents := nativeEventShapes(spec)
		hooksMap := hooksDoc["hooks"].(map[string]any)
		for eventName := range hooksMap {
			if _, ok := validEvents[eventName]; !ok {
				t.Errorf("plugins/codex/hooks/hooks.json event %q is not declared in harnesses/codex/lifecycle.yaml", eventName)
			}
		}

		preMatcher := hooksMap["PreToolUse"].([]any)[0].(map[string]any)["matcher"].(string)
		var preNames []string
		for _, tool := range allSixTools {
			preNames = append(preNames, adapter.FormatMCPToolName("agentelegraph", tool))
		}
		assertMatcherMatchesAndExcludes(t, "plugins/codex/hooks/hooks.json", "PreToolUse", preMatcher, preNames, nonBrokerToolNames)

		postMatcher := hooksMap["PostToolUse"].([]any)[0].(map[string]any)["matcher"].(string)
		var postNames []string
		for _, tool := range regAndWait {
			postNames = append(postNames, adapter.FormatMCPToolName("agentelegraph", tool))
		}
		postExcludes := append(slices.Clone(nonBrokerToolNames),
			adapter.FormatMCPToolName("agentelegraph", "send"),
			adapter.FormatMCPToolName("agentelegraph", "query"),
		)
		assertMatcherMatchesAndExcludes(t, "plugins/codex/hooks/hooks.json", "PostToolUse", postMatcher, postNames, postExcludes)
	})

	t.Run("grok-build", func(t *testing.T) {
		adapter, _ := harness.Lookup(harness.HarnessGrok)
		spec := specs.Harnesses[adapter.Spec.SpecID]

		manifest := validateEmbeddedJSONAgainstSchema(t, "plugins/grok/plugin.json", "plugin-manifest-agent-plugins-1.1.schema.json")
		versions["grok"] = stringVal(manifest["version"])
		if manifest["mcpServers"] != "./mcp.json" || manifest["hooks"] != "./hooks.json" {
			t.Fatalf("plugins/grok/plugin.json must explicitly declare ./mcp.json and ./hooks.json per harnesses/grok-build/plugins.yaml")
		}
		validateEmbeddedJSONAgainstSchema(t, "plugins/grok/mcp.json", "mcp-agent-plugins.schema.json")
		hooksDoc := validateEmbeddedJSONAgainstSchema(t, "plugins/grok/hooks.json", "hooks-grouped-argv.schema.json")

		validEvents := nativeEventShapes(spec)
		hooksMap := hooksDoc["hooks"].(map[string]any)
		for eventName := range hooksMap {
			if _, ok := validEvents[eventName]; !ok {
				t.Errorf("plugins/grok/hooks.json event %q is not declared in harnesses/grok-build/lifecycle.yaml", eventName)
			}
		}

		preMatcher := hooksMap["PreToolUse"].([]any)[0].(map[string]any)["matcher"].(string)
		var preNames []string
		for _, tool := range allSixTools {
			preNames = append(preNames, adapter.FormatMCPToolName("agentelegraph", tool))
		}
		assertMatcherMatchesAndExcludes(t, "plugins/grok/hooks.json", "PreToolUse", preMatcher, preNames, nonBrokerToolNames)

		postMatcher := hooksMap["PostToolUse"].([]any)[0].(map[string]any)["matcher"].(string)
		assertMatcherMatchesAndExcludes(t, "plugins/grok/hooks.json", "PostToolUse", postMatcher, preNames, nonBrokerToolNames)
	})

	t.Run("opencode", func(t *testing.T) {
		entryRaw, err := fs.ReadFile(agentelegraph.PluginsFS, "plugins/opencode/agentelegraph.ts")
		if err != nil {
			t.Fatalf("read embedded plugins/opencode/agentelegraph.ts: %v", err)
		}
		entry := string(entryRaw)
		for _, required := range []string{
			`id: "agentelegraph"`,
			`async setup(ctx`,
			`ctx.tool.hook("execute.before"`,
			`ctx.tool.hook("execute.after"`,
			`ctx.event?.subscribe`,
			`export default AgentelegraphV2Plugin`,
		} {
			if !strings.Contains(entry, required) {
				t.Errorf("plugins/opencode/agentelegraph.ts missing OpenCode V2 contract token %q", required)
			}
		}

		envRaw, err := fs.ReadFile(agentelegraph.PluginsFS, "plugins/opencode/agentelegraph/env.ts")
		if err != nil {
			t.Fatalf("read embedded plugins/opencode/agentelegraph/env.ts: %v", err)
		}
		envSrc := string(envRaw)
		if strings.Contains(envSrc, `\x00`) || strings.Contains(envSrc, `\x1f`) {
			t.Errorf("plugins/opencode/agentelegraph/env.ts must not contain control-character regex literals (use code-point helper)")
		}
		if !strings.Contains(envSrc, "hasControlCharacter") {
			t.Errorf("plugins/opencode/agentelegraph/env.ts must define hasControlCharacter helper")
		}

		typesRaw, err := fs.ReadFile(agentelegraph.PluginsFS, "plugins/opencode/agentelegraph/types.ts")
		if err != nil {
			t.Fatalf("read embedded plugins/opencode/agentelegraph/types.ts: %v", err)
		}
		var openCodeVersion string
		for line := range strings.SplitSeq(string(typesRaw), "\n") {
			trimmed := strings.TrimSpace(line)
			if rest, ok := strings.CutPrefix(trimmed, `export const PLUGIN_VERSION = "`); ok {
				if ver, ok := strings.CutSuffix(rest, `";`); ok {
					openCodeVersion = ver
					break
				}
			}
		}
		if openCodeVersion == "" {
			t.Errorf("plugins/opencode/agentelegraph/types.ts must export PLUGIN_VERSION")
		} else {
			versions["opencode"] = openCodeVersion
		}
	})

	// All five plugin manifests/scripts must share one identical version.
	var wantVersion string
	for name, ver := range versions {
		if wantVersion == "" {
			wantVersion = ver
			continue
		}
		if ver != wantVersion {
			t.Errorf("plugin manifest version mismatch: %s has %q, want %q", name, ver, wantVersion)
		}
	}
}
