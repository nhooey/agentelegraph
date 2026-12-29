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

func TestMuxTitlePlanAndDirectLaunchSpec(t *testing.T) {
	// Tmux preferred over OSC 2 with -- separator.
	act := PlanMuxTitleSync("-t injected", MuxEnv{Tmux: "/tmp/tmux", TmuxPane: "%7"}, DefaultMuxTitleOptions())
	if act == nil || act.Kind != MuxTitleActionRunCommands || len(act.Commands) != 1 {
		t.Fatalf("unexpected tmux action: %+v", act)
	}
	wantArgs := []string{"rename-window", "-t", "%7", "--", "-t injected"}
	if !slices.Equal(act.Commands[0].Args, wantArgs) {
		t.Fatalf("tmux args = %v, want %v", act.Commands[0].Args, wantArgs)
	}

	// Standalone OSC 2 strips control chars.
	osc := PlanMuxTitleSync("bad\x1b]0;inj\x07title", MuxEnv{}, DefaultMuxTitleOptions())
	if osc == nil || osc.Kind != MuxTitleActionWriteOSC2 || osc.OSC2 != "\x1b]2;bad]0;injtitle\x07" {
		t.Fatalf("unexpected OSC2 action: %+v", osc)
	}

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
