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
		{"codex-cli", harness.HarnessCodex, "codex", display.DisplayCapabilitySkillEcho, true, harness.PreToolUseHookSchemaNone, false},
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
