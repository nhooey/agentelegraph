package mux

import (
	"errors"
	"os"
	"path/filepath"
	"slices"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/config"
)

type recordingSink struct {
	commands []Command
	osc2     []string
	cmdErr   error
	oscErr   error
}

func (s *recordingSink) RunCommand(cmd Command) error {
	s.commands = append(s.commands, cmd)
	return s.cmdErr
}

func (s *recordingSink) WriteOSC2(seq string) error {
	s.osc2 = append(s.osc2, seq)
	return s.oscErr
}

func TestPlanTitleSyncTmuxAndOSC2AndOptions(t *testing.T) {
	// 1. Tmux preferred over OSC 2 with -- option terminator and -t pane.
	act := PlanTitleSync("-t injected", Env{Tmux: "/tmp/tmux-1000/default,1,0", TmuxPane: "%7"}, DefaultTitleOptions())
	if act == nil || act.Kind != TitleActionRunCommands || len(act.Commands) != 1 {
		t.Fatalf("unexpected tmux action: %+v", act)
	}
	wantArgs := []string{"rename-window", "-t", "%7", "--", "-t injected"}
	if act.Commands[0].Program != "tmux" || !slices.Equal(act.Commands[0].Args, wantArgs) {
		t.Fatalf("tmux cmd = %+v, want program=tmux args=%v", act.Commands[0], wantArgs)
	}

	// 2. Tmux without TMUX_PANE still uses -- separator.
	actNoPane := PlanTitleSync("  worker-a  ", Env{Tmux: "/tmp/tmux"}, DefaultTitleOptions())
	if actNoPane == nil || actNoPane.Kind != TitleActionRunCommands || len(actNoPane.Commands) != 1 {
		t.Fatalf("unexpected tmux no-pane action: %+v", actNoPane)
	}
	wantNoPane := []string{"rename-window", "--", "worker-a"}
	if !slices.Equal(actNoPane.Commands[0].Args, wantNoPane) {
		t.Fatalf("tmux no-pane args = %v, want %v", actNoPane.Commands[0].Args, wantNoPane)
	}

	// 3. Standalone OSC 2 strips control characters.
	osc := PlanTitleSync("bad\x1b]0;inj\x07title", Env{}, DefaultTitleOptions())
	if osc == nil || osc.Kind != TitleActionWriteOSC2 || osc.OSC2 != "\x1b]2;bad]0;injtitle\x07" {
		t.Fatalf("unexpected OSC2 action: %+v", osc)
	}

	// 4. fallback: none suppresses OSC 2 outside tmux.
	noneOpts := TitleOptionsFromConfig(config.MultiplexerConfig{
		SyncTitle: true,
		Fallback:  config.MultiplexerFallbackNone,
	})
	if got := PlanTitleSync("standalone-title", Env{}, noneOpts); got != nil {
		t.Fatalf("expected nil action for fallback=none outside tmux, got %+v", got)
	}
	// Inside tmux, fallback=none still updates tmux when sync_title=true.
	if got := PlanTitleSync("tmux-title", Env{Tmux: "/tmp/tmux"}, noneOpts); got == nil || got.Kind != TitleActionRunCommands {
		t.Fatalf("expected tmux command for fallback=none inside tmux, got %+v", got)
	}

	// 5. sync_title: false disables both tmux and OSC 2.
	disabledOpts := TitleOptionsFromConfig(config.MultiplexerConfig{
		SyncTitle: false,
		Fallback:  config.MultiplexerFallbackOsc2,
	})
	if got := PlanTitleSync("ignored", Env{Tmux: "/tmp/tmux", TmuxPane: "%1"}, disabledOpts); got != nil {
		t.Fatalf("expected nil action for sync_title=false inside tmux, got %+v", got)
	}
	if got := PlanTitleSync("ignored", Env{}, disabledOpts); got != nil {
		t.Fatalf("expected nil action for sync_title=false outside tmux, got %+v", got)
	}

	// 6. Empty / whitespace title is a no-op.
	if got := PlanTitleSync("   \t\n ", Env{Tmux: "/tmp/tmux"}, DefaultTitleOptions()); got != nil {
		t.Fatalf("expected nil action for blank title, got %+v", got)
	}
}

func TestApplyTitleSyncAndBestEffortSinkErrors(t *testing.T) {
	sink := &recordingSink{
		cmdErr: errors.New("tmux exited 1"),
		oscErr: errors.New("no tty"),
	}
	ApplyTitleSync(nil, sink)
	ApplyTitleSync(PlanTitleSync("noop", Env{}, DefaultTitleOptions()), nil)

	SyncTitleWith("-flag", Env{Tmux: "/tmp/tmux", TmuxPane: "%2"}, DefaultTitleOptions(), sink)
	if len(sink.commands) != 1 || !slices.Equal(sink.commands[0].Args, []string{"rename-window", "-t", "%2", "--", "-flag"}) {
		t.Fatalf("unexpected recorded commands: %+v", sink.commands)
	}

	SyncTitleWith("plain-session", Env{}, DefaultTitleOptions(), sink)
	if len(sink.osc2) != 1 || sink.osc2[0] != "\x1b]2;plain-session\x07" {
		t.Fatalf("unexpected recorded OSC2 sequences: %+v", sink.osc2)
	}
}

func TestSystemTitleSinkOSC2AndBoundedTimeout(t *testing.T) {
	ttyFile := filepath.Join(t.TempDir(), "fake-tty")
	if err := os.WriteFile(ttyFile, nil, 0o600); err != nil {
		t.Fatalf("create fake tty: %v", err)
	}

	sink := &SystemTitleSink{
		CommandTimeout: 50 * time.Millisecond,
		TTYPath:        ttyFile,
	}
	seq := FormatOSC2Sequence("my-peer")
	if err := sink.WriteOSC2(seq); err != nil {
		t.Fatalf("WriteOSC2: %v", err)
	}
	got, err := os.ReadFile(ttyFile)
	if err != nil {
		t.Fatalf("read fake tty: %v", err)
	}
	if string(got) != "\x1b]2;my-peer\x07" {
		t.Fatalf("fake tty contents = %q, want %q", string(got), "\x1b]2;my-peer\x07")
	}

	// Verify RunCommand enforces CommandTimeout against a slow subprocess.
	start := time.Now()
	err = sink.RunCommand(Command{Program: "sleep", Args: []string{"5"}})
	elapsed := time.Since(start)
	if err == nil {
		t.Fatalf("expected timeout error from slow subprocess")
	}
	if elapsed > 2*time.Second {
		t.Fatalf("RunCommand did not enforce bounded timeout: elapsed=%v", elapsed)
	}
}

func TestResolveTitleOptionsFromEnvHonorsMultiplexerConfig(t *testing.T) {
	t.Setenv("XDG_CONFIG_HOME", t.TempDir())
	t.Setenv("AGENTELEGRAPH__MULTIPLEXER__SYNC_TITLE", "false")
	t.Setenv("AGENTELEGRAPH__MULTIPLEXER__FALLBACK", "none")

	opts := ResolveTitleOptionsFromEnv()
	if opts.SyncTitle {
		t.Fatalf("expected SyncTitle=false from env config, got %+v", opts)
	}
	if opts.Fallback != config.MultiplexerFallbackNone {
		t.Fatalf("expected Fallback=none from env config, got %+v", opts)
	}
}

func TestEnvFromLookupTrimsValues(t *testing.T) {
	env := EnvFromLookup(func(key string) (string, bool) {
		switch key {
		case EnvTmux:
			return "  /tmp/tmux-1000/default,1,0  ", true
		case EnvTmuxPane:
			return " %4 ", true
		default:
			return "", false
		}
	})
	if env.Tmux != "/tmp/tmux-1000/default,1,0" || env.TmuxPane != "%4" {
		t.Fatalf("unexpected EnvFromLookup: %+v", env)
	}
}
