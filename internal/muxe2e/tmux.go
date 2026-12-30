package muxe2e

import (
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"time"
)

func tmuxSocketName(runID string) string  { return "agentelegraph-e2e-" + runID }
func tmuxSessionName(runID string) string { return "agentelegraph-e2e-" + runID }
func tmuxPaneTitle(runID, role string) string {
	return fmt.Sprintf("agentelegraph-e2e-%s:%s", runID, role)
}

func tmuxCmd(runID string, args ...string) *exec.Cmd {
	full := append([]string{"-L", tmuxSocketName(runID), "-f", "/dev/null"}, args...)
	cmd := exec.Command("tmux", full...)
	env := make([]string, 0, len(os.Environ()))
	for _, entry := range os.Environ() {
		if strings.HasPrefix(entry, "TMUX=") || strings.HasPrefix(entry, "TMUX_PANE=") {
			continue
		}
		env = append(env, entry)
	}
	cmd.Env = env
	return cmd
}

func runTmuxChecked(runID string, args ...string) (string, error) {
	out, err := tmuxCmd(runID, args...).CombinedOutput()
	if err != nil {
		return "", RuntimeErr("tmux %s failed: %s", strings.Join(args, " "), strings.TrimSpace(string(out)))
	}
	return string(out), nil
}

// RequireTmuxBin verifies that tmux is available on PATH.
func RequireTmuxBin() error {
	if _, err := exec.LookPath("tmux"); err != nil {
		return RuntimeErr("tmux executable not found on PATH")
	}
	return nil
}

// ParseTmuxWindows parses `tmux list-windows -F '#{window_id}|@@|#{window_name}|@@|#{window_panes}'`.
func ParseTmuxWindows(raw string) []MuxWindow {
	out := make([]MuxWindow, 0)
	for line := range strings.SplitSeq(raw, "\n") {
		if line == "" {
			continue
		}
		parts := strings.Split(line, "|@@|")
		if len(parts) < 3 {
			continue
		}
		count, _ := strconv.ParseUint(parts[2], 10, 64)
		out = append(out, MuxWindow{
			ID:        parts[0],
			Name:      parts[1],
			PaneCount: count,
		})
	}
	return out
}

// ParseTmuxPanes parses `tmux list-panes -s -F '#{pane_id}|@@|#{window_name}|@@|#{pane_pid}|@@|#{pane_dead}|@@|#{pane_dead_status}|@@|#{pane_title}'`.
func ParseTmuxPanes(raw, prefix string) []MuxPane {
	out := make([]MuxPane, 0)
	for line := range strings.SplitSeq(raw, "\n") {
		if line == "" {
			continue
		}
		parts := strings.Split(line, "|@@|")
		if len(parts) < 6 {
			continue
		}
		title := strings.Join(parts[5:], "|@@|")
		role := parts[1]
		if stripped, ok := strings.CutPrefix(title, prefix); ok {
			role = stripped
		}
		var pid *uint32
		if parsedPID, err := strconv.ParseUint(parts[2], 10, 32); err == nil {
			v := uint32(parsedPID)
			pid = &v
		}
		alive := parts[3] == "0"
		var deadStatus *int
		if !alive {
			if ds, err := strconv.Atoi(parts[4]); err == nil {
				deadStatus = &ds
			}
		}
		out = append(out, MuxPane{
			PaneID:     parts[0],
			WindowName: parts[1],
			Title:      title,
			Role:       role,
			PID:        pid,
			Alive:      alive,
			DeadStatus: deadStatus,
		})
	}
	return out
}

// ObserveTmux queries the run-scoped tmux server without mutating state.
func ObserveTmux(runID string) MuxObservedState {
	socket := tmuxSocketName(runID)
	session := tmuxSessionName(runID)
	prefix := fmt.Sprintf("agentelegraph-e2e-%s:", runID)

	serverAlive := false
	sessionExists := false
	rawWindows := ""
	rawPanes := ""

	if _, err := exec.LookPath("tmux"); err == nil {
		if err := tmuxCmd(runID, "list-sessions", "-F", "#{session_name}").Run(); err == nil {
			serverAlive = true
			target := "=" + session
			if err := tmuxCmd(runID, "has-session", "-t", target).Run(); err == nil {
				sessionExists = true
				if out, err := tmuxCmd(runID, "list-windows", "-t", target, "-F", "#{window_id}|@@|#{window_name}|@@|#{window_panes}").Output(); err == nil {
					rawWindows = string(out)
				}
				if out, err := tmuxCmd(runID, "list-panes", "-s", "-t", target, "-F", "#{pane_id}|@@|#{window_name}|@@|#{pane_pid}|@@|#{pane_dead}|@@|#{pane_dead_status}|@@|#{pane_title}").Output(); err == nil {
					rawPanes = string(out)
				}
			}
		}
	}

	return MuxObservedState{
		Backend:       "tmux",
		Target:        socket,
		ServerAlive:   serverAlive,
		SessionName:   session,
		SessionExists: sessionExists,
		Windows:       ParseTmuxWindows(rawWindows),
		Panes:         ParseTmuxPanes(rawPanes, prefix),
	}
}

// EnsureTmuxSession idempotently creates the run-scoped tmux session.
func EnsureTmuxSession(runID, runDir string) error {
	if err := RequireTmuxBin(); err != nil {
		return err
	}
	session := tmuxSessionName(runID)
	target := "=" + session
	if err := tmuxCmd(runID, "has-session", "-t", target).Run(); err == nil {
		return nil
	}
	catBin, err := exec.LookPath("cat")
	if err != nil {
		catBin = "/bin/cat"
	}
	if _, err := runTmuxChecked(runID,
		"new-session", "-d", "-s", session, "-n", "broker",
		"-c", runDir, "-x", "160", "-y", "48", catBin,
	); err != nil {
		return err
	}
	if _, err := runTmuxChecked(runID, "set-option", "-g", "remain-on-exit", "on"); err != nil {
		return err
	}
	if _, err := runTmuxChecked(runID, "set-option", "-g", "allow-rename", "off"); err != nil {
		return err
	}
	if _, err := runTmuxChecked(runID, "set-option", "-g", "-w", "automatic-rename", "off"); err != nil {
		return err
	}
	return nil
}

// EnsureTmuxPane idempotently creates or respawns a role pane running command.
func EnsureTmuxPane(runID, role, workDir string, command []string) error {
	session := tmuxSessionName(runID)
	expectedTitle := tmuxPaneTitle(runID, role)
	obs := ObserveTmux(runID)

	for _, existing := range obs.Panes {
		if existing.WindowName != role {
			continue
		}
		if existing.Title == expectedTitle && existing.Alive {
			return nil
		}
		args := append([]string{"respawn-pane", "-k", "-t", existing.PaneID, "-c", workDir}, command...)
		if _, err := runTmuxChecked(runID, args...); err != nil {
			return err
		}
		_, err := runTmuxChecked(runID, "select-pane", "-t", existing.PaneID, "-T", expectedTitle)
		return err
	}

	args := append([]string{
		"new-window", "-d", "-P", "-F", "#{pane_id}",
		"-t", "=" + session, "-n", role, "-c", workDir,
	}, command...)
	out, err := runTmuxChecked(runID, args...)
	if err != nil {
		return err
	}
	paneID := strings.TrimSpace(out)
	_, err = runTmuxChecked(runID, "select-pane", "-t", paneID, "-T", expectedTitle)
	return err
}

func tmuxPaneTarget(runID, role string) string {
	return fmt.Sprintf("=%s:=%s", tmuxSessionName(runID), role)
}

// SendTmuxLine sends literal text + Enter to the target role pane.
func SendTmuxLine(runID, role, text string, enterDelay time.Duration) error {
	target := tmuxPaneTarget(runID, role)
	if text != "" && enterDelay <= 0 {
		_, err := runTmuxChecked(runID,
			"send-keys", "-t", target, "-l", "--", text,
			";", "send-keys", "-t", target, "Enter",
		)
		return err
	}
	if text != "" {
		if _, err := runTmuxChecked(runID, "send-keys", "-t", target, "-l", "--", text); err != nil {
			return err
		}
		time.Sleep(enterDelay)
	}
	_, err := runTmuxChecked(runID, "send-keys", "-t", target, "Enter")
	return err
}

// SendTmuxKey sends a single tmux key name to the target role pane.
func SendTmuxKey(runID, role, key string) error {
	target := tmuxPaneTarget(runID, role)
	switch strings.ToLower(key) {
	case "enter":
		key = "Enter"
	case "down":
		key = "Down"
	case "up":
		key = "Up"
	case "escape":
		key = "Escape"
	}
	_, err := runTmuxChecked(runID, "send-keys", "-t", target, key)
	return err
}

// CaptureTmuxScreen captures recent scrollback from the target role pane.
func CaptureTmuxScreen(runID, role string) (string, error) {
	target := tmuxPaneTarget(runID, role)
	return runTmuxChecked(runID, "capture-pane", "-p", "-J", "-S", "-500", "-t", target)
}

// TeardownTmux stops the run-scoped tmux server and removes any stale socket file.
func TeardownTmux(runID string) error {
	socket := tmuxSocketName(runID)
	if _, err := exec.LookPath("tmux"); err == nil {
		if err := tmuxCmd(runID, "list-sessions").Run(); err == nil {
			_ = tmuxCmd(runID, "kill-server").Run()
			for range 20 {
				if tmuxCmd(runID, "list-sessions").Run() != nil {
					break
				}
				time.Sleep(100 * time.Millisecond)
			}
		}
	}
	tmuxTmpDir := os.Getenv("TMUX_TMPDIR")
	if tmuxTmpDir == "" {
		tmuxTmpDir = "/tmp"
	}
	socketPath := filepath.Join(strings.TrimRight(tmuxTmpDir, "/"), fmt.Sprintf("tmux-%d", os.Getuid()), socket)
	if info, err := os.Lstat(socketPath); err == nil && (info.Mode()&os.ModeSocket) != 0 {
		_ = os.Remove(socketPath)
	}
	return nil
}
