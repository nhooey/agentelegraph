package launch

import (
	"bytes"
	"slices"
	"strings"
	"testing"

	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/harness"
)

func TestResolveLaunchInputsAndRewriteAgyContinue(t *testing.T) {
	if got := DefaultSessionName("/repos/_broker"); got != "_broker-dev" {
		t.Fatalf("DefaultSessionName(_broker) = %q, want _broker-dev", got)
	}
	if got := DefaultSessionName("/repos/agentelegraph"); got != "agentelegraph" {
		t.Fatalf("DefaultSessionName = %q, want agentelegraph", got)
	}

	inputs := ResolveLaunchInputs(
		harness.HarnessClaudeCode,
		"",
		"inherited",
		"/tmp/my-repo",
		[]string{"--continue", "--name", "  claude-title  ", "--verbose"},
	)
	if !inputs.IsResuming {
		t.Fatal("expected IsResuming=true")
	}
	if !slices.Equal(inputs.FilteredExtraArgs, []string{"--continue", "--verbose"}) {
		t.Fatalf("unexpected FilteredExtraArgs: %v", inputs.FilteredExtraArgs)
	}
	if inputs.InitialName.SessionName != "claude-title" || inputs.InitialName.NameSource != NameSourceExplicit {
		t.Fatalf("unexpected InitialName: %+v", inputs.InitialName)
	}

	rewritten := RewriteAgyContinueArg(
		harness.HarnessAntigravity,
		[]string{"--model", "fast", "-c", "--", "-c"},
		"conv-surface-1",
	)
	wantRewritten := []string{"--model", "fast", "--conversation=conv-surface-1", "--", "-c"}
	if !slices.Equal(rewritten, wantRewritten) {
		t.Fatalf("RewriteAgyContinueArg = %v, want %v", rewritten, wantRewritten)
	}

	// Explicit --conversation is preserved untouched.
	explicit := []string{"-c", "--conversation=explicit-1"}
	if got := RewriteAgyContinueArg(harness.HarnessAntigravity, explicit, "conv-surface-1"); !slices.Equal(got, explicit) {
		t.Fatalf("expected explicit conversation preserved, got %v", got)
	}
}

func TestPromptShorthandCollisionAndIO(t *testing.T) {
	if got := NextAvailableSessionName("repo", []string{"repo", "repo-3"}); got != "repo-2" {
		t.Fatalf("NextAvailableSessionName gap = %q, want repo-2", got)
	}
	if got := ExpandNameShorthand("research", "agentelegraph", true); got != "agentelegraph: research" {
		t.Fatalf("ExpandNameShorthand = %q", got)
	}
	if got := ExpandNameShorthand("=custom", "agentelegraph", true); got != "custom" {
		t.Fatalf("ExpandNameShorthand escape = %q", got)
	}

	// Collision + non-TTY -> AutoRename
	dec := ShouldPromptForName(PromptEligibilityInput{
		Policy:            config.PromptNameOnCollision,
		NameSource:        NameSourceWorkspaceDefault,
		TTYAvailable:      false,
		BaseName:          "repo",
		ActiveSessions:    []string{"repo", "repo-2"},
		HasActiveSessions: true,
	})
	if dec.Kind != PromptDecisionAutoRename || dec.ResolvedName != "repo-3" {
		t.Fatalf("unexpected non-TTY collision decision: %+v", dec)
	}

	// Interactive IO: Enter accepts default
	var out bytes.Buffer
	outcome, err := PromptSessionNameWithIO(strings.NewReader("\n"), &out, SessionNamePrompt{
		HarnessExe:     "agy",
		DefaultName:    "repo-2",
		RepoBasename:   "repo",
		CollidingName:  "repo",
		ActiveSessions: []string{"repo"},
		NameShorthand:  true,
	})
	if err != nil {
		t.Fatal(err)
	}
	if outcome.Kind != TtyPromptConfirmed || outcome.Name != "repo-2" {
		t.Fatalf("Enter outcome = %+v", outcome)
	}
	if !strings.Contains(out.String(), `agentelegraph: session "repo" is already active:`) {
		t.Fatalf("unexpected prompt output: %q", out.String())
	}

	// Entering "-" skips registration
	out.Reset()
	skipOut, err := PromptSessionNameWithIO(strings.NewReader(" - \n"), &out, SessionNamePrompt{
		HarnessExe:   "agy",
		DefaultName:  "repo-2",
		RepoBasename: "repo",
	})
	if err != nil || skipOut.Kind != TtyPromptSkipRegistration {
		t.Fatalf("expected SkipRegistration, got %+v err=%v", skipOut, err)
	}
}

func TestExitBannerAndPromptReadyWatchers(t *testing.T) {
	watcher := DefaultExitBannerWatcher()

	// False positive inline prose must not trigger or consume latch.
	if cid, ok := watcher.Feed([]byte("Assistant quoted: Resume with -c (or command below): inline\r\nagy --conversation=fake\r\n")); ok {
		t.Fatalf("unexpected false positive trigger: %q", cid)
	}
	if watcher.IsTriggered() {
		t.Fatal("watcher should not be triggered")
	}

	// Real two-line footer with split ANSI escapes fed one byte at a time.
	stream := []byte("spinner...\r\x1b[2K\x1b[38;5;245mResume \x1b[1mwith -c\x1b[22m (or \x1b]0;t\x07command below):\x1b[0m\r\n\x1b[36magy --conversation=ansi-conv-42\x1b[0m\r\n")
	var matched []string
	for _, b := range stream {
		if cid, ok := watcher.Feed([]byte{b}); ok {
			matched = append(matched, cid)
		}
	}
	if !slices.Equal(matched, []string{"ansi-conv-42"}) {
		t.Fatalf("matched = %v, want [ansi-conv-42]", matched)
	}
	// Single-shot: repeating does not re-trigger.
	if cid, ok := watcher.Feed([]byte("Resume with -c (or command below):\r\nagy --conversation=second\r\n")); ok {
		t.Fatalf("watcher must be single-shot, got %q", cid)
	}

	pw := DefaultPromptReadyWatcher()
	chunks := [][]byte{
		[]byte("\x1b[2J\x1b[38;5;242m? for "),
		[]byte("\x1b]0;agy\x07short"),
		[]byte("\x1b[1mcuts\x1b[0m\r\n"),
	}
	triggers := 0
	for _, c := range chunks {
		if pw.Feed(c) {
			triggers++
		}
	}
	if triggers != 1 || !pw.IsTriggered() {
		t.Fatalf("PromptReadyWatcher triggers=%d triggered=%v", triggers, pw.IsTriggered())
	}
}

func TestBuildLaunchSpecAndDirectLaunchSpec(t *testing.T) {
	// BuildLaunchSpec + TakeAgyInteractivePrompt
	spec := BuildLaunchSpec(harness.HarnessAntigravity, "my-agy", "/tmp/my-repo", core.RegisterModeListen, nil, "/opt/my wrappers/agy")
	stripped, prompt, ok := spec.TakeAgyInteractivePrompt()
	if !ok || !strings.Contains(prompt, `/agentelegraph register as "my-agy"`) {
		t.Fatalf("TakeAgyInteractivePrompt ok=%v prompt=%q", ok, prompt)
	}
	if len(stripped.Args) != 0 {
		t.Fatalf("expected empty stripped args, got %v", stripped.Args)
	}

	// Direct launch spec sets AGENTELEGRAPH_DISABLE=1 and strips bypass & session-title flags.
	direct := BuildDirectLaunchSpec(harness.HarnessAntigravity, []string{"--no-agentelegraph", "--session-title", "x", "--model", "fast"}, "")
	if direct.Program != "agy" || !slices.Equal(direct.Args, []string{"--model", "fast"}) {
		t.Fatalf("unexpected direct spec: %+v", direct)
	}
	if v, ok := direct.EnvValue(EnvDisable); !ok || v != "1" {
		t.Fatalf("expected AGENTELEGRAPH_DISABLE=1, got %+v", direct.Env)
	}
}

func TestLaunchScrubsResumeTokenOnFreshLaunches(t *testing.T) {
	allHarnesses := []harness.Harness{
		harness.HarnessAntigravity,
		harness.HarnessClaudeCode,
		harness.HarnessCodex,
		harness.HarnessGrok,
		harness.HarnessOpenCode,
	}
	for _, h := range allHarnesses {
		scrubFresh := LaunchScrubEnvVars(h, false)
		if !slices.Contains(scrubFresh, EnvLaunchResumeToken) {
			t.Fatalf("LaunchScrubEnvVars(%s, false) = %v, must include %s", h, scrubFresh, EnvLaunchResumeToken)
		}
		if scrubResume := LaunchScrubEnvVars(h, true); len(scrubResume) != 0 {
			t.Fatalf("LaunchScrubEnvVars(%s, true) = %v, want empty", h, scrubResume)
		}
	}
	if !slices.Contains(LaunchScrubEnvVars(harness.HarnessCodex, false), harness.EnvCodexThreadID) {
		t.Fatalf("codex fresh scrub must preserve %s", harness.EnvCodexThreadID)
	}

	baseEnv := []string{
		"PATH=/usr/bin",
		EnvLaunchResumeToken + "=parent-resume-tok",
		harness.EnvCodexThreadID + "=old-thread",
	}

	// Fresh launch spec must scrub inherited AGENTELEGRAPH_LAUNCH_RESUME_TOKEN.
	freshSpec := BuildLaunchSpec(harness.HarnessAntigravity, "fresh-agy", "/tmp/repo", core.RegisterModeListen, nil, "")
	if !slices.Contains(freshSpec.EnvRemove, EnvLaunchResumeToken) {
		t.Fatalf("freshSpec.EnvRemove = %v, want %s", freshSpec.EnvRemove, EnvLaunchResumeToken)
	}
	freshEnv := BuildChildEnv(baseEnv, freshSpec, false)
	for _, kv := range freshEnv {
		if strings.HasPrefix(kv, EnvLaunchResumeToken+"=") {
			t.Fatalf("fresh launch leaked inherited resume token: %v", freshEnv)
		}
	}

	// Resumed launch with explicit fresh token in spec.Env receives only the new token.
	resumeSpec := BuildLaunchSpec(harness.HarnessAntigravity, "", "/tmp/repo", core.RegisterModeListen, []string{"-c"}, "")
	resumeSpec.Env = append(resumeSpec.Env, EnvPair{Key: EnvLaunchResumeToken, Value: "child-resume-tok"})
	resumeEnv := BuildChildEnv(baseEnv, resumeSpec, false)
	var resumeTokens []string
	for _, kv := range resumeEnv {
		if val, ok := strings.CutPrefix(kv, EnvLaunchResumeToken+"="); ok {
			resumeTokens = append(resumeTokens, val)
		}
	}
	if !slices.Equal(resumeTokens, []string{"child-resume-tok"}) {
		t.Fatalf("resumed launch tokens = %v, want [child-resume-tok]", resumeTokens)
	}

	// Even a resumed launch for another harness (without explicit resume token in spec.Env)
	// must not inherit a stale AGENTELEGRAPH_LAUNCH_RESUME_TOKEN from the parent process.
	claudeResume := BuildLaunchSpec(harness.HarnessClaudeCode, "", "/tmp/repo", core.RegisterModeListen, []string{"--continue"}, "")
	claudeEnv := BuildChildEnv(baseEnv, claudeResume, false)
	for _, kv := range claudeEnv {
		if strings.HasPrefix(kv, EnvLaunchResumeToken+"=") {
			t.Fatalf("non-agy resumed launch leaked inherited resume token: %v", claudeEnv)
		}
	}
}
