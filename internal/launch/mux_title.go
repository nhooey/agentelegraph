package launch

import (
	"context"
	"fmt"
	"os"
	"os/exec"
	"strings"
	"time"
	"unicode"

	"github.com/nhooey/agentelegraph/internal/config"
)

const (
	// EnvTmux is set inside a tmux session.
	EnvTmux = "TMUX"
	// EnvTmuxPane identifies the active tmux pane (e.g. %0).
	EnvTmuxPane = "TMUX_PANE"
	// DefaultMuxCommandTimeout bounds each best-effort tmux title-sync subprocess.
	DefaultMuxCommandTimeout = 500 * time.Millisecond
)

// MuxEnv captures multiplexer environment variables used to choose a title-sync target.
type MuxEnv struct {
	Tmux     string
	TmuxPane string
}

// MuxEnvFromLookup captures MuxEnv using an injectable lookup function.
func MuxEnvFromLookup(lookup func(string) (string, bool)) MuxEnv {
	read := func(key string) string {
		v, ok := lookup(key)
		if !ok {
			return ""
		}
		return strings.TrimSpace(v)
	}
	return MuxEnv{
		Tmux:     read(EnvTmux),
		TmuxPane: read(EnvTmuxPane),
	}
}

// MuxEnvFromEnv captures MuxEnv from the current process environment.
func MuxEnvFromEnv() MuxEnv {
	return MuxEnvFromLookup(os.LookupEnv)
}

// MuxTitleOptions governs multiplexer title synchronization.
type MuxTitleOptions struct {
	SyncMuxTitle bool
	Fallback     config.MultiplexerFallback
}

// DefaultMuxTitleOptions returns MuxTitleOptions with SyncMuxTitle enabled and OSC 2 fallback.
func DefaultMuxTitleOptions() MuxTitleOptions {
	return MuxTitleOptions{
		SyncMuxTitle: true,
		Fallback:     config.MultiplexerFallbackOsc2,
	}
}

// MuxTitleOptionsFromConfig projects MultiplexerConfig into MuxTitleOptions.
func MuxTitleOptionsFromConfig(cfg config.MultiplexerConfig) MuxTitleOptions {
	return MuxTitleOptions{
		SyncMuxTitle: cfg.SyncTitle,
		Fallback:     cfg.Fallback,
	}
}

// MuxCommand describes an external command planned for a multiplexer title update.
type MuxCommand struct {
	Program string
	Args    []string
}

// MuxTitleActionKind distinguishes multiplexer commands from OSC 2 terminal escapes.
type MuxTitleActionKind int

const (
	MuxTitleActionRunCommands MuxTitleActionKind = iota
	MuxTitleActionWriteOSC2
)

// MuxTitleAction is the pure planned title-sync action.
type MuxTitleAction struct {
	Kind     MuxTitleActionKind
	Commands []MuxCommand
	OSC2     string
}

// FormatOSC2Sequence formats an OSC 2 terminal title escape (\x1b]2;<title>\x07),
// stripping control characters so untrusted text cannot inject escape sequences.
func FormatOSC2Sequence(title string) string {
	var b strings.Builder
	b.Grow(len(title) + 5)
	b.WriteString("\x1b]2;")
	for _, r := range title {
		if !unicode.IsControl(r) {
			b.WriteRune(r)
		}
	}
	b.WriteByte('\x07')
	return b.String()
}

// PlanMuxTitleSync plans the multiplexer or terminal title update for title under env and options.
func PlanMuxTitleSync(title string, env MuxEnv, options MuxTitleOptions) *MuxTitleAction {
	if !options.SyncMuxTitle {
		return nil
	}
	trimmed := strings.TrimSpace(title)
	if trimmed == "" {
		return nil
	}
	if strings.TrimSpace(env.Tmux) != "" {
		args := []string{"rename-window"}
		if pane := strings.TrimSpace(env.TmuxPane); pane != "" {
			args = append(args, "-t", pane)
		}
		args = append(args, "--", trimmed)
		return &MuxTitleAction{
			Kind: MuxTitleActionRunCommands,
			Commands: []MuxCommand{
				{Program: "tmux", Args: args},
			},
		}
	}
	if options.Fallback == config.MultiplexerFallbackNone {
		return nil
	}
	return &MuxTitleAction{
		Kind: MuxTitleActionWriteOSC2,
		OSC2: FormatOSC2Sequence(trimmed),
	}
}

// MuxTitleSink is the effect boundary for executing multiplexer title updates.
type MuxTitleSink interface {
	RunCommand(cmd MuxCommand) error
	WriteOSC2(sequence string) error
}

// ApplyMuxTitleAction executes action against sink, ignoring errors so title sync is strictly best-effort.
func ApplyMuxTitleAction(action *MuxTitleAction, sink MuxTitleSink) {
	if action == nil || sink == nil {
		return
	}
	switch action.Kind {
	case MuxTitleActionRunCommands:
		for _, cmd := range action.Commands {
			_ = sink.RunCommand(cmd)
		}
	case MuxTitleActionWriteOSC2:
		_ = sink.WriteOSC2(action.OSC2)
	}
}

// SystemMuxTitleSink runs tmux with null stdio under a bounded timeout or writes OSC 2 to /dev/tty.
type SystemMuxTitleSink struct {
	CommandTimeout time.Duration
}

// NewSystemMuxTitleSink creates a SystemMuxTitleSink with DefaultMuxCommandTimeout.
func NewSystemMuxTitleSink() *SystemMuxTitleSink {
	return &SystemMuxTitleSink{CommandTimeout: DefaultMuxCommandTimeout}
}

// RunCommand executes cmd with bounded CommandTimeout and null stdio.
func (s *SystemMuxTitleSink) RunCommand(command MuxCommand) error {
	timeout := s.CommandTimeout
	if timeout <= 0 {
		timeout = DefaultMuxCommandTimeout
	}
	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()
	c := exec.CommandContext(ctx, command.Program, command.Args...)
	c.Stdin = nil
	c.Stdout = nil
	c.Stderr = nil
	if err := c.Run(); err != nil {
		return fmt.Errorf("%s failed: %w", command.Program, err)
	}
	return nil
}

// WriteOSC2 writes an OSC 2 escape sequence to /dev/tty.
func (s *SystemMuxTitleSink) WriteOSC2(sequence string) error {
	f, err := os.OpenFile("/dev/tty", os.O_WRONLY, 0)
	if err != nil {
		return err
	}
	defer func() { _ = f.Close() }()
	_, err = f.WriteString(sequence)
	return err
}

// SyncMuxTitleWith plans and executes a best-effort mux title update using explicit env, options, and sink.
func SyncMuxTitleWith(title string, env MuxEnv, options MuxTitleOptions, sink MuxTitleSink) {
	if action := PlanMuxTitleSync(title, env, options); action != nil {
		ApplyMuxTitleAction(action, sink)
	}
}

// SyncMuxTitle performs a best-effort mux title update using process env and options.
func SyncMuxTitle(title string, options MuxTitleOptions) {
	SyncMuxTitleWith(title, MuxEnvFromEnv(), options, NewSystemMuxTitleSink())
}

// SyncMuxTitleFromEnv performs a best-effort mux title update using effective multiplexer config.
func SyncMuxTitleFromEnv(title string) {
	opts := DefaultMuxTitleOptions()
	if effective, err := config.LoadFromEnvironment(nil, config.FlagOverrides{}); err == nil {
		opts = MuxTitleOptionsFromConfig(effective.Config.Multiplexer)
	}
	SyncMuxTitle(title, opts)
}
