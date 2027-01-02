package launch

import (
	"context"
	"errors"
	"io"
	"net/netip"
	"os"
	"os/exec"
	"os/signal"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"syscall"
	"time"

	"github.com/creack/pty"
	"golang.org/x/term"

	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/hooks"
)

const (
	healthzSnapshotTimeout = 500 * time.Millisecond
	mcpReadyPollInterval   = 100 * time.Millisecond
	promptEnterDelay       = 50 * time.Millisecond
	defaultPtyCols         = 80
	defaultPtyRows         = 24
)

// ResolveMCPReadyFallbackTimeout resolves the fallback timeout for MCP-ready prompt injection,
// honoring AGENTELEGRAPH_MCP_READY_FALLBACK_MS when set to a positive integer.
func ResolveMCPReadyFallbackTimeout() time.Duration {
	if raw := strings.TrimSpace(os.Getenv(EnvMCPReadyFallbackMs)); raw != "" {
		if ms, err := strconv.ParseUint(raw, 10, 64); err == nil && ms > 0 {
			return time.Duration(ms) * time.Millisecond
		}
	}
	return DefaultMCPReadyFallbackTimeout
}

// SnapshotMCPToolsListedCount snapshots the broker's current mcp_tools_listed_count from GET /healthz.
func SnapshotMCPToolsListedCount(ctx context.Context, brokerAddr netip.AddrPort) (uint64, bool) {
	reqCtx, cancel := context.WithTimeout(ctx, healthzSnapshotTimeout)
	defer cancel()
	bc := client.FromAddrPort(brokerAddr, healthzSnapshotTimeout)
	reply, err := bc.Healthz(reqCtx)
	if err != nil || !reply.IsHealthy() || reply.Body.MCPToolsListedCount == nil {
		return 0, false
	}
	return *reply.Body.MCPToolsListedCount, true
}

// ShouldUsePtyProxy reports whether both stdin and stdout are connected to interactive TTYs.
func ShouldUsePtyProxy() bool {
	return term.IsTerminal(int(os.Stdin.Fd())) && term.IsTerminal(int(os.Stdout.Fd()))
}

func currentPtySize() *pty.Winsize {
	if term.IsTerminal(int(os.Stdin.Fd())) {
		if cols, rows, err := term.GetSize(int(os.Stdin.Fd())); err == nil && cols > 0 && rows > 0 {
			return &pty.Winsize{Rows: uint16(rows), Cols: uint16(cols)}
		}
	}
	if term.IsTerminal(int(os.Stdout.Fd())) {
		if cols, rows, err := term.GetSize(int(os.Stdout.Fd())); err == nil && cols > 0 && rows > 0 {
			return &pty.Winsize{Rows: uint16(rows), Cols: uint16(cols)}
		}
	}
	return &pty.Winsize{Rows: defaultPtyRows, Cols: defaultPtyCols}
}

func resizePtyToTerminal(ptmx *os.File) {
	if term.IsTerminal(int(os.Stdin.Fd())) {
		if pty.InheritSize(os.Stdin, ptmx) == nil {
			return
		}
	}
	if term.IsTerminal(int(os.Stdout.Fd())) {
		if pty.InheritSize(os.Stdout, ptmx) == nil {
			return
		}
	}
	_ = pty.Setsize(ptmx, currentPtySize())
}

// PtyIOOptions configures optional I/O overrides for testing RunPtyLaunchWithOptions.
type PtyIOOptions struct {
	Stdin    io.Reader
	Stdout   io.Writer
	StateDir string
}

// RunPtyLaunch spawns spec inside a Unix PTY using creack/pty and x/term, forwards interactive
// terminal I/O and SIGWINCH, optionally injects the registration prompt once agy's TUI is ready
// and MCP tools/list increments (or after fallback timeout), watches for agy's exit banner or
// SIGTERM/SIGHUP to cancel parked waiters, restores outer raw TTY on exit, and returns exit code.
func RunPtyLaunch(
	ctx context.Context,
	spec LaunchSpec,
	cancelCtx PtyCancelContext,
	promptInjection *PtyPromptInjection,
) (int, error) {
	return RunPtyLaunchWithOptions(ctx, spec, cancelCtx, promptInjection, PtyIOOptions{
		Stdin:    os.Stdin,
		Stdout:   os.Stdout,
		StateDir: hooks.DefaultAntigravityStateDir(),
	})
}

// RunPtyLaunchWithOptions runs the PTY launcher with injectable I/O and stateDir for hermetic testing.
func RunPtyLaunchWithOptions(
	parentCtx context.Context,
	spec LaunchSpec,
	cancelCtx PtyCancelContext,
	promptInjection *PtyPromptInjection,
	ioOpts PtyIOOptions,
) (int, error) {
	if parentCtx == nil {
		parentCtx = context.Background()
	}
	ctx, cancel := context.WithCancel(parentCtx)
	defer cancel()

	stdinReader := ioOpts.Stdin
	if stdinReader == nil {
		stdinReader = os.Stdin
	}
	stdoutWriter := ioOpts.Stdout
	if stdoutWriter == nil {
		stdoutWriter = os.Stdout
	}

	cmd := exec.Command(spec.Program, spec.Args...)
	if cancelCtx.Workspace != "" {
		cmd.Dir = cancelCtx.Workspace
	}
	cmd.Env = BuildChildEnv(os.Environ(), spec, false)

	ptmx, err := pty.StartWithSize(cmd, currentPtySize())
	if err != nil {
		return 1, err
	}
	defer func() {
		_ = ptmx.Close()
	}()

	// Put outer stdin into raw mode when connected to a real terminal and restore on exit.
	if stdinFile, ok := stdinReader.(*os.File); ok && term.IsTerminal(int(stdinFile.Fd())) {
		if oldState, rawErr := term.MakeRaw(int(stdinFile.Fd())); rawErr == nil {
			defer func() {
				_ = term.Restore(int(stdinFile.Fd()), oldState)
			}()
		}
	}

	var ptyWriteMu sync.Mutex
	writePTY := func(data []byte) error {
		ptyWriteMu.Lock()
		defer ptyWriteMu.Unlock()
		_, werr := ptmx.Write(data)
		return werr
	}

	bannerCh := make(chan string, 1)
	promptReadyCh := make(chan struct{}, 1)
	mcpReadyCh := make(chan struct{}, 1)
	userInputCh := make(chan struct{}, 1)
	readerDoneCh := make(chan struct{})
	var userInputSeen atomic.Bool

	watchPrompt := promptInjection != nil
	watchUserInput := promptInjection != nil && promptInjection.Origin == PromptOriginAutoRegister

	// Reader goroutine: PTY master -> stdout + ExitBannerWatcher + PromptReadyWatcher.
	go func() {
		defer close(readerDoneCh)
		exitWatcher := DefaultExitBannerWatcher()
		var promptWatcher *PromptReadyWatcher
		if watchPrompt {
			promptWatcher = DefaultPromptReadyWatcher()
		}
		buf := make([]byte, 4096)
		for {
			n, rerr := ptmx.Read(buf)
			if n > 0 {
				chunk := buf[:n]
				_, _ = stdoutWriter.Write(chunk)
				if promptWatcher != nil && promptWatcher.Feed(chunk) {
					select {
					case promptReadyCh <- struct{}{}:
					default:
					}
				}
				if convID, matched := exitWatcher.Feed(chunk); matched {
					select {
					case bannerCh <- convID:
					default:
					}
				}
			}
			if rerr != nil {
				return
			}
		}
	}()

	// Stdin forwarding goroutine: stdin -> PTY master (+ UserInputWatcher for auto-register).
	go func() {
		var inputWatcher *UserInputWatcher
		if watchUserInput {
			inputWatcher = NewUserInputWatcher()
		}
		buf := make([]byte, 1024)
		for {
			n, rerr := stdinReader.Read(buf)
			if n > 0 {
				chunk := buf[:n]
				detected := inputWatcher != nil && inputWatcher.Feed(chunk)
				ptyWriteMu.Lock()
				if detected {
					userInputSeen.Store(true)
				}
				_, werr := ptmx.Write(chunk)
				ptyWriteMu.Unlock()
				if detected {
					select {
					case userInputCh <- struct{}{}:
					default:
					}
				}
				if werr != nil {
					return
				}
			}
			if rerr != nil {
				return
			}
		}
	}()

	// Wait for child process exit.
	exitCh := make(chan error, 1)
	go func() {
		exitCh <- cmd.Wait()
	}()

	// Subscribe to SIGWINCH, SIGTERM, SIGHUP.
	sigWinchCh := make(chan os.Signal, 4)
	signal.Notify(sigWinchCh, syscall.SIGWINCH)
	defer signal.Stop(sigWinchCh)

	sigTermCh := make(chan os.Signal, 2)
	signal.Notify(sigTermCh, syscall.SIGTERM)
	defer signal.Stop(sigTermCh)

	sigHupCh := make(chan os.Signal, 2)
	signal.Notify(sigHupCh, syscall.SIGHUP)
	defer signal.Stop(sigHupCh)

	hasSessionName := false
	if cancelCtx.SessionName != "" {
		_, err := core.ParseSessionId(cancelCtx.SessionName)
		hasSessionName = err == nil
	}
	promptPhase := PromptPhaseFromInjection(promptInjection)
	cancelPhase := NewCancelPhase(hasSessionName)

	fallbackTimeout := DefaultMCPReadyFallbackTimeout
	var mcpPollCancel context.CancelFunc
	if promptInjection != nil {
		if promptInjection.FallbackTimeout > 0 {
			fallbackTimeout = promptInjection.FallbackTimeout
		}
		var pollCtx context.Context
		pollCtx, mcpPollCancel = context.WithCancel(ctx)
		go pollMCPReady(pollCtx, cancelCtx.BrokerAddr, promptInjection.BaselineToolsListed, mcpReadyCh)
	}
	defer func() {
		if mcpPollCancel != nil {
			mcpPollCancel()
		}
	}()

	surfaceKey := hooks.ResolveSurfaceKeyFromEnv()

	var fallbackTimer *time.Timer
	var fallbackCh <-chan time.Time
	stopFallback := func() {
		if fallbackTimer != nil {
			fallbackTimer.Stop()
			fallbackTimer = nil
			fallbackCh = nil
		}
	}
	defer stopFallback()

	var promptInjectCancel context.CancelFunc
	abortPromptInject := func() {
		if promptInjectCancel != nil {
			promptInjectCancel()
			promptInjectCancel = nil
		}
	}
	defer abortPromptInject()

	var cancelDoneCh chan int
	var childExitErr error
	ctxDone := ctx.Done()

mainLoop:
	for {
		var activeUserInput <-chan struct{}
		if watchUserInput && (promptPhase.cancelsOnUserInput() || promptInjectCancel != nil) {
			activeUserInput = userInputCh
		}
		var activePromptReady <-chan struct{}
		if promptPhase.wantsTUIReady() {
			activePromptReady = promptReadyCh
		}
		var activeMCPReady <-chan struct{}
		if promptPhase.wantsMCPReady() {
			activeMCPReady = mcpReadyCh
		}
		var activeBanner <-chan string
		if !cancelPhase.CancelledSession {
			activeBanner = bannerCh
		}

		var ev ptyEvent
		select {
		case err := <-exitCh:
			childExitErr = err
			break mainLoop
		case <-ctxDone:
			ctxDone = nil
			ev = ptyEvent{kind: ptyEventSigTerm}
		case <-activeUserInput:
			watchUserInput = false
			abortPromptInject()
			ev = ptyEvent{kind: ptyEventUserInput}
		case <-activePromptReady:
			ev = ptyEvent{kind: ptyEventTUIReady}
		case <-activeMCPReady:
			ev = ptyEvent{kind: ptyEventMCPReady}
		case <-fallbackCh:
			fallbackTimer = nil
			fallbackCh = nil
			ev = ptyEvent{kind: ptyEventFallbackExpired}
		case convID := <-activeBanner:
			ev = ptyEvent{kind: ptyEventExitBanner, conversationID: convID}
		case <-sigWinchCh:
			ev = ptyEvent{kind: ptyEventSigWinch}
		case <-sigTermCh:
			ev = ptyEvent{kind: ptyEventSigTerm}
		case <-sigHupCh:
			ev = ptyEvent{kind: ptyEventSigHup}
		}

		var effects []ptyEffect
		promptPhase, cancelPhase, effects = stepPty(promptPhase, cancelPhase, ev)
		for _, eff := range effects {
			switch eff.kind {
			case ptyEffectStartFallbackTimer:
				stopFallback()
				fallbackTimer = time.NewTimer(fallbackTimeout)
				fallbackCh = fallbackTimer.C
			case ptyEffectCancelFallbackTimer:
				stopFallback()
			case ptyEffectAbortMCPPoller:
				if mcpPollCancel != nil {
					mcpPollCancel()
					mcpPollCancel = nil
				}
			case ptyEffectInjectPrompt:
				abortPromptInject()
				var injCtx context.Context
				injCtx, promptInjectCancel = context.WithCancel(ctx)
				go injectPromptIntoPTY(injCtx, writePTY, &userInputSeen, eff.prompt, eff.origin)
			case ptyEffectTriggerCancel:
				abortPromptInject()
				if eff.conversationID != "" {
					RecordPtyExitSurfaceMappingWithStateDir(
						cancelCtx,
						eff.conversationID,
						surfaceKey,
						ioOpts.StateDir,
						time.Now().UnixMilli(),
					)
				}
				ch := make(chan int, 1)
				cancelDoneCh = ch
				convIDCopy := eff.conversationID
				go func() {
					ch <- CancelAgySessionWaitersWithStateDir(context.Background(), cancelCtx, convIDCopy, ioOpts.StateDir)
				}()
			case ptyEffectForwardSignal:
				abortPromptInject()
				if cmd.Process != nil {
					_ = cmd.Process.Signal(eff.signal)
				}
			case ptyEffectResizePty:
				resizePtyToTerminal(ptmx)
			}
		}
	}

	if mcpPollCancel != nil {
		mcpPollCancel()
	}
	abortPromptInject()
	stopFallback()

	// Brief post-exit reader drain so final output & exit banner are flushed and cancelled.
	select {
	case <-readerDoneCh:
	case <-time.After(readerDrainTimeout):
	}
	select {
	case convID := <-bannerCh:
		if !cancelPhase.RecordedSurface {
			RecordPtyExitSurfaceMappingWithStateDir(
				cancelCtx,
				convID,
				surfaceKey,
				ioOpts.StateDir,
				time.Now().UnixMilli(),
			)
			cancelPhase.RecordedSurface = true
		}
		if !cancelPhase.CancelledSession {
			cancelPhase.CancelledSession = true
			_ = CancelAgySessionWaitersWithStateDir(context.Background(), cancelCtx, convID, ioOpts.StateDir)
		}
	default:
		if !cancelPhase.CancelledSession {
			fallbackConvID := extractConversationArg(spec.Args)
			if fallbackConvID != "" || cancelPhase.HasSessionName {
				cancelPhase.CancelledSession = true
				_ = CancelAgySessionWaitersWithStateDir(context.Background(), cancelCtx, fallbackConvID, ioOpts.StateDir)
			}
		}
	}

	if cancelDoneCh != nil {
		select {
		case <-cancelDoneCh:
		case <-time.After(cancelHTTPTimeout):
		}
	}

	return exitErrToCode(childExitErr), nil
}

func injectPromptIntoPTY(
	ctx context.Context,
	writePTY func([]byte) error,
	userInputSeen *atomic.Bool,
	prompt string,
	origin PromptOrigin,
) {
	cancelOnInput := origin == PromptOriginAutoRegister
	if cancelOnInput && userInputSeen.Load() {
		return
	}
	payload := FormatPtyPromptPayload(prompt)
	if err := writePTY(payload); err != nil {
		return
	}
	timer := time.NewTimer(promptEnterDelay)
	defer timer.Stop()
	select {
	case <-ctx.Done():
		return
	case <-timer.C:
	}
	if cancelOnInput && userInputSeen.Load() {
		return
	}
	_ = writePTY([]byte("\r"))
}

func pollMCPReady(ctx context.Context, brokerAddr netip.AddrPort, baseline uint64, readyCh chan<- struct{}) {
	bc := client.FromAddrPort(brokerAddr, healthzSnapshotTimeout)
	ticker := time.NewTicker(mcpReadyPollInterval)
	defer ticker.Stop()
	for {
		select {
		case <-ctx.Done():
			return
		case <-ticker.C:
			reqCtx, cancel := context.WithTimeout(ctx, healthzSnapshotTimeout)
			reply, err := bc.Healthz(reqCtx)
			cancel()
			if err == nil && reply.IsHealthy() && reply.Body.MCPToolsListedCount != nil && *reply.Body.MCPToolsListedCount > baseline {
				select {
				case readyCh <- struct{}{}:
				default:
				}
				return
			}
		}
	}
}

func extractConversationArg(args []string) string {
	var convID string
	for i := 0; i < len(args); i++ {
		arg := args[i]
		if arg == "--" {
			break
		}
		if val, ok := strings.CutPrefix(arg, "--conversation="); ok {
			if trimmed := strings.TrimSpace(val); trimmed != "" {
				convID = trimmed
			}
			continue
		}
		if arg == "--conversation" && i+1 < len(args) {
			i++
			if trimmed := strings.TrimSpace(args[i]); trimmed != "" {
				convID = trimmed
			}
		}
	}
	return convID
}

func exitErrToCode(err error) int {
	if err == nil {
		return 0
	}
	var exitErr *exec.ExitError
	if errors.As(err, &exitErr) {
		code := exitErr.ExitCode()
		if code > 0 {
			return code
		}
		if status, ok := exitErr.Sys().(syscall.WaitStatus); ok && status.Signaled() {
			return 128 + int(status.Signal())
		}
	}
	return 1
}
