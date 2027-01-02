// Package mux plans and executes best-effort terminal and multiplexer title
// synchronization across launch, hooks, and session-title CLI commands.
package mux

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
	// DefaultCommandTimeout bounds each best-effort tmux title-sync subprocess.
	DefaultCommandTimeout = 500 * time.Millisecond
)

// Env captures multiplexer environment variables used to choose a title-sync target.
type Env struct {
	Tmux     string
	TmuxPane string
}

// EnvFromLookup captures Env using an injectable lookup function.
func EnvFromLookup(lookup func(string) (string, bool)) Env {
	read := func(key string) string {
		v, ok := lookup(key)
		if !ok {
			return ""
		}
		return strings.TrimSpace(v)
	}
	return Env{
		Tmux:     read(EnvTmux),
		TmuxPane: read(EnvTmuxPane),
	}
}

// EnvFromProcess captures Env from the current process environment.
func EnvFromProcess() Env {
	return EnvFromLookup(os.LookupEnv)
}

// TitleOptions governs multiplexer and terminal title synchronization.
type TitleOptions struct {
	SyncTitle bool
	Fallback  config.MultiplexerFallback
}

// DefaultTitleOptions returns TitleOptions with SyncTitle enabled and OSC 2 fallback.
func DefaultTitleOptions() TitleOptions {
	return TitleOptions{
		SyncTitle: true,
		Fallback:  config.MultiplexerFallbackOsc2,
	}
}

// TitleOptionsFromConfig projects config.MultiplexerConfig into TitleOptions.
func TitleOptionsFromConfig(cfg config.MultiplexerConfig) TitleOptions {
	return TitleOptions{
		SyncTitle: cfg.SyncTitle,
		Fallback:  cfg.Fallback,
	}
}

// Command describes an external command planned for a multiplexer title update.
type Command struct {
	Program string
	Args    []string
}

// TitleActionKind distinguishes multiplexer commands from OSC 2 terminal escapes.
type TitleActionKind int

const (
	TitleActionRunCommands TitleActionKind = iota
	TitleActionWriteOSC2
)

// TitleAction is the pure planned title-sync action.
type TitleAction struct {
	Kind     TitleActionKind
	Commands []Command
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

// PlanTitleSync plans the multiplexer or terminal title update for title under env and options.
func PlanTitleSync(title string, env Env, options TitleOptions) *TitleAction {
	if !options.SyncTitle {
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
		return &TitleAction{
			Kind: TitleActionRunCommands,
			Commands: []Command{
				{Program: "tmux", Args: args},
			},
		}
	}
	if options.Fallback == config.MultiplexerFallbackNone {
		return nil
	}
	return &TitleAction{
		Kind: TitleActionWriteOSC2,
		OSC2: FormatOSC2Sequence(trimmed),
	}
}

// TitleSink is the effect boundary for executing multiplexer and terminal title updates.
type TitleSink interface {
	RunCommand(cmd Command) error
	WriteOSC2(sequence string) error
}

// ApplyTitleSync executes action against sink, ignoring errors so title sync is strictly best-effort.
func ApplyTitleSync(action *TitleAction, sink TitleSink) {
	if action == nil || sink == nil {
		return
	}
	switch action.Kind {
	case TitleActionRunCommands:
		for _, cmd := range action.Commands {
			_ = sink.RunCommand(cmd)
		}
	case TitleActionWriteOSC2:
		_ = sink.WriteOSC2(action.OSC2)
	}
}

// SystemTitleSink executes tmux commands with null stdio under a bounded timeout
// or writes OSC 2 sequences to TTYPath (defaulting to /dev/tty).
type SystemTitleSink struct {
	CommandTimeout time.Duration
	TTYPath        string
}

// NewSystemTitleSink creates a SystemTitleSink with DefaultCommandTimeout and /dev/tty.
func NewSystemTitleSink() *SystemTitleSink {
	return &SystemTitleSink{
		CommandTimeout: DefaultCommandTimeout,
		TTYPath:        "/dev/tty",
	}
}

// RunCommand executes command with bounded CommandTimeout and null stdio.
func (s *SystemTitleSink) RunCommand(command Command) error {
	timeout := s.CommandTimeout
	if timeout <= 0 {
		timeout = DefaultCommandTimeout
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

// WriteOSC2 writes an OSC 2 escape sequence to s.TTYPath (defaulting to /dev/tty).
func (s *SystemTitleSink) WriteOSC2(sequence string) error {
	ttyPath := strings.TrimSpace(s.TTYPath)
	if ttyPath == "" {
		ttyPath = "/dev/tty"
	}
	f, err := os.OpenFile(ttyPath, os.O_WRONLY, 0)
	if err != nil {
		return err
	}
	defer func() { _ = f.Close() }()
	_, err = f.WriteString(sequence)
	return err
}

// SyncTitleWith plans and executes a best-effort title update using explicit env, options, and sink.
func SyncTitleWith(title string, env Env, options TitleOptions, sink TitleSink) {
	if action := PlanTitleSync(title, env, options); action != nil {
		ApplyTitleSync(action, sink)
	}
}

// SyncTitle performs a best-effort title update using the process environment and options.
func SyncTitle(title string, options TitleOptions) {
	SyncTitleWith(title, EnvFromProcess(), options, NewSystemTitleSink())
}

// SyncTitleFromConfig performs a best-effort title update honoring cfg.
func SyncTitleFromConfig(title string, cfg config.MultiplexerConfig) {
	SyncTitle(title, TitleOptionsFromConfig(cfg))
}

// ResolveTitleOptionsFromEnv loads effective multiplexer title options from the environment,
// falling back to DefaultTitleOptions if configuration cannot be loaded.
func ResolveTitleOptionsFromEnv() TitleOptions {
	if effective, err := config.LoadFromEnvironment(nil, config.FlagOverrides{}); err == nil {
		return TitleOptionsFromConfig(effective.Config.Multiplexer)
	}
	return DefaultTitleOptions()
}

// SyncTitleFromEnv performs a best-effort title update using effective multiplexer configuration.
func SyncTitleFromEnv(title string) {
	SyncTitle(title, ResolveTitleOptionsFromEnv())
}
