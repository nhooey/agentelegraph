package harness_test

import (
	"slices"
	"testing"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/harness"
)

func TestFiveHarnessRegistryAndPolicies(t *testing.T) {
	all := harness.All()
	if len(all) != 5 {
		t.Fatalf("expected 5 harnesses in registry, got %d", len(all))
	}

	cases := []struct {
		alias        string
		wantHarness  harness.Harness
		wantBin      string
		wantCap      display.DisplayCapability
		wantAutoEcho bool
		wantHook     harness.PreToolUseHookSchema
		wantContinue bool
	}{
		{"agy", harness.HarnessAntigravity, "agy", display.DisplayCapabilityProgrammaticInlineMarkdown, false, harness.PreToolUseHookSchemaAntigravity, true},
		{"claude", harness.HarnessClaudeCode, "claude", display.DisplayCapabilityProgrammaticChannelAndHook, false, harness.PreToolUseHookSchemaClaudeCode, true},
		{"codex-cli", harness.HarnessCodex, "codex", display.DisplayCapabilitySkillEcho, true, harness.PreToolUseHookSchemaCodex, false},
		{"xai", harness.HarnessGrok, "grok", display.DisplayCapabilitySkillEcho, true, harness.PreToolUseHookSchemaClaudeCode, true},
		{"open-code", harness.HarnessOpenCode, "opencode", display.DisplayCapabilityProgrammaticTuiToast, false, harness.PreToolUseHookSchemaNone, true},
	}

	for _, tc := range cases {
		adapter, ok := harness.LookupByAlias(tc.alias)
		if !ok {
			t.Fatalf("LookupByAlias(%q) failed", tc.alias)
		}
		if adapter.Harness != tc.wantHarness || adapter.BinaryName != tc.wantBin {
			t.Fatalf("alias %q: got (%s, %s), want (%s, %s)", tc.alias, adapter.Harness, adapter.BinaryName, tc.wantHarness, tc.wantBin)
		}
		if adapter.DisplayCapability != tc.wantCap {
			t.Fatalf("alias %q: got capability %s, want %s", tc.alias, adapter.DisplayCapability, tc.wantCap)
		}
		if adapter.ShouldEchoRendered(display.ProgrammaticRenderAuto) != tc.wantAutoEcho {
			t.Fatalf("alias %q: auto echo mismatch", tc.alias)
		}
		if adapter.ShouldEchoRendered(display.ProgrammaticRenderAlways) {
			t.Fatalf("alias %q: always policy must suppress echo", tc.alias)
		}
		if !adapter.ShouldEchoRendered(display.ProgrammaticRenderNever) {
			t.Fatalf("alias %q: never policy must always echo", tc.alias)
		}
		if adapter.PreToolUseHookSchema != tc.wantHook {
			t.Fatalf("alias %q: got hook schema %s, want %s", tc.alias, adapter.PreToolUseHookSchema, tc.wantHook)
		}
		if adapter.SupportsContinueResume != tc.wantContinue {
			t.Fatalf("alias %q: SupportsContinueResume = %v, want %v", tc.alias, adapter.SupportsContinueResume, tc.wantContinue)
		}
	}

	// Unknown vendor falls back safely to SkillEcho.
	if capUnknown := harness.DisplayCapabilityForRawVendor("custom-agent"); capUnknown != display.DisplayCapabilitySkillEcho {
		t.Fatalf("expected SkillEcho for unknown vendor, got %s", capUnknown)
	}
}

func TestLaunchArgAssemblyAndPromptInjection(t *testing.T) {
	agy, _ := harness.Lookup(harness.HarnessAntigravity)
	if !agy.ShouldInjectRegisterPrompt(core.RegisterModeListen, true, false) {
		t.Fatalf("antigravity listen mode must inject register prompt even when pre-reg is enabled")
	}
	if agy.ShouldInjectRegisterPrompt(core.RegisterModeOnDemand, true, false) {
		t.Fatalf("antigravity on-demand mode should not inject when pre-reg is enabled")
	}
	agyArgs := agy.BuildLaunchArgs(harness.LaunchArgInput{
		FilteredExtraArgs:    []string{"--verbose"},
		Mode:                 core.RegisterModeListen,
		Prompt:               "/agentelegraph register",
		InjectRegisterPrompt: true,
	})
	if !slices.Equal(agyArgs, []string{"--verbose", "--prompt-interactive", "/agentelegraph register"}) {
		t.Fatalf("unexpected agy launch args: %v", agyArgs)
	}

	claude, _ := harness.Lookup(harness.HarnessClaudeCode)
	name := "reviewer"
	claudeArgs := claude.BuildLaunchArgs(harness.LaunchArgInput{
		FilteredExtraArgs:    []string{"--model", "opus"},
		SessionName:          &name,
		Mode:                 core.RegisterModeListen,
		Prompt:               "/agentelegraph register",
		InjectRegisterPrompt: true,
	})
	if !slices.Equal(claudeArgs, []string{"--name", "reviewer", "--model", "opus", "/agentelegraph register"}) {
		t.Fatalf("unexpected claude launch args: %v", claudeArgs)
	}

	codex, _ := harness.Lookup(harness.HarnessCodex)
	codexHintArgs := codex.BuildLaunchArgs(harness.LaunchArgInput{
		FilteredExtraArgs:    []string{"--no-alt-screen"},
		Mode:                 core.RegisterModeListen,
		InjectRegisterPrompt: false,
		PreRegisteredHint:    "park listener now",
	})
	if !slices.Equal(codexHintArgs, []string{"--no-alt-screen", "park listener now"}) {
		t.Fatalf("unexpected codex hint launch args: %v", codexHintArgs)
	}
}

func TestVendorAliasParityBetweenCoreAndHarness(t *testing.T) {
	coreAliases := core.CanonicalVendorAliases()
	if len(coreAliases) == 0 {
		t.Fatalf("core.CanonicalVendorAliases returned empty map")
	}

	// 1. Every alias in core.CanonicalVendorAliases must resolve identically via harness.Parse and core.ParseClientVendor.
	for alias, canonical := range coreAliases {
		parsedVendor, err := core.ParseClientVendor(alias)
		if err != nil {
			t.Fatalf("core.ParseClientVendor(%q): %v", alias, err)
		}
		if parsedVendor.String() != canonical {
			t.Fatalf("core.ParseClientVendor(%q) = %q, want %q", alias, parsedVendor.String(), canonical)
		}
		adapter, ok := harness.LookupByAlias(alias)
		if !ok {
			t.Fatalf("harness.LookupByAlias(%q) failed for core canonical alias -> %q", alias, canonical)
		}
		if adapter.CanonicalVendorLabel != canonical {
			t.Fatalf("harness.LookupByAlias(%q).CanonicalVendorLabel = %q, want %q", alias, adapter.CanonicalVendorLabel, canonical)
		}
	}

	// 2. Every alias declared on every harness Adapter must appear in core.CanonicalVendorAliases with matching canonical label.
	for _, adapter := range harness.All() {
		if len(adapter.Aliases) == 0 {
			t.Fatalf("harness %s has no aliases", adapter.Harness)
		}
		for _, alias := range adapter.Aliases {
			wantCanonical, ok := coreAliases[alias]
			if !ok {
				t.Fatalf("harness %s alias %q missing from core.CanonicalVendorAliases", adapter.Harness, alias)
			}
			if wantCanonical != adapter.CanonicalVendorLabel {
				t.Fatalf("core.CanonicalVendorAliases[%q] = %q, want %q", alias, wantCanonical, adapter.CanonicalVendorLabel)
			}
		}
	}

	// 3. Explicit regression check: "claude_code" resolves to ClaudeCode's programmatic capability (never SkillEcho).
	if h, ok := harness.Parse("claude_code"); !ok || h != harness.HarnessClaudeCode {
		t.Fatalf("harness.Parse(%q) = (%q, %v), want (%q, true)", "claude_code", h, ok, harness.HarnessClaudeCode)
	}
	if capClaude := harness.DisplayCapabilityForRawVendor("claude_code"); capClaude != display.DisplayCapabilityProgrammaticChannelAndHook {
		t.Fatalf("DisplayCapabilityForRawVendor(%q) = %s, want %s", "claude_code", capClaude, display.DisplayCapabilityProgrammaticChannelAndHook)
	}
}

func TestLookupBySpecIDAndMCPNaming(t *testing.T) {
	cases := []struct {
		specID      string
		wantHarness harness.Harness
		server      string
		tool        string
		wantName    string
	}{
		{"antigravity-cli", harness.HarnessAntigravity, "agentelegraph_broker", "register", "mcp_agentelegraph_broker_register"},
		{"claude-code", harness.HarnessClaudeCode, "agentelegraph", "register", "mcp__agentelegraph__register"},
		{"codex", harness.HarnessCodex, "agentelegraph", "wait", "mcp__agentelegraph__wait"},
		{"grok-build", harness.HarnessGrok, "agentelegraph", "send", "agentelegraph__send"},
		{"opencode", harness.HarnessOpenCode, "agentelegraph", "query", "agentelegraph_query"},
	}

	for _, tc := range cases {
		adapter, ok := harness.LookupBySpecID(tc.specID)
		if !ok {
			t.Fatalf("LookupBySpecID(%q) failed", tc.specID)
		}
		if adapter.Harness != tc.wantHarness {
			t.Fatalf("SpecID %q: got %s, want %s", tc.specID, adapter.Harness, tc.wantHarness)
		}
		if got := adapter.FormatMCPToolName(tc.server, tc.tool); got != tc.wantName {
			t.Fatalf("FormatMCPToolName(%q, %q) = %q, want %q", tc.server, tc.tool, got, tc.wantName)
		}
	}

	if _, ok := harness.LookupBySpecID("unknown-harness"); ok {
		t.Fatal("expected unknown spec ID lookup to fail")
	}
}
