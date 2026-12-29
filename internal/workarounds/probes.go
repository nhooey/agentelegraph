package workarounds

import (
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"time"
)

const minPushWakeBudget = 250 * time.Millisecond

// --- Exit-hang pure state machine & classifier ---

type ExitHangStageKind int

const (
	ExitHangWaitingForParkedTool ExitHangStageKind = iota
	ExitHangAwaitingExitBanner
	ExitHangAwaitingCleanExit
	ExitHangFinished
)

type ExitHangTerminalKind int

const (
	ExitHangTerminalNeverParked ExitHangTerminalKind = iota
	ExitHangTerminalBannerTimedOut
	ExitHangTerminalExitedAfterBanner
	ExitHangTerminalHungAfterBanner
)

type ExitHangTerminal struct {
	Kind                ExitHangTerminalKind
	ExitedWithoutBanner bool
}

type ExitHangStage struct {
	Kind     ExitHangStageKind
	Terminal ExitHangTerminal
}

type ExitHangEventKind int

const (
	ExitHangEventParkedToolCalled ExitHangEventKind = iota
	ExitHangEventBannerSeen
	ExitHangEventPaneExited
	ExitHangEventStageTimedOut
)

type ExitHangEvent struct {
	Kind                 ExitHangEventKind
	PaneDead             bool
	FinalScreenHasBanner bool
}

// Advance transitions the exit-hang probe state machine on event.
func (s ExitHangStage) Advance(ev ExitHangEvent) ExitHangStage {
	switch s.Kind {
	case ExitHangWaitingForParkedTool:
		switch ev.Kind {
		case ExitHangEventParkedToolCalled:
			return ExitHangStage{Kind: ExitHangAwaitingExitBanner}
		case ExitHangEventPaneExited, ExitHangEventStageTimedOut:
			return ExitHangStage{
				Kind:     ExitHangFinished,
				Terminal: ExitHangTerminal{Kind: ExitHangTerminalNeverParked},
			}
		default:
			return s
		}
	case ExitHangAwaitingExitBanner:
		switch ev.Kind {
		case ExitHangEventBannerSeen:
			if ev.PaneDead {
				return ExitHangStage{
					Kind:     ExitHangFinished,
					Terminal: ExitHangTerminal{Kind: ExitHangTerminalExitedAfterBanner},
				}
			}
			return ExitHangStage{Kind: ExitHangAwaitingCleanExit}
		case ExitHangEventPaneExited:
			if ev.FinalScreenHasBanner {
				return ExitHangStage{
					Kind:     ExitHangFinished,
					Terminal: ExitHangTerminal{Kind: ExitHangTerminalExitedAfterBanner},
				}
			}
			return ExitHangStage{
				Kind: ExitHangFinished,
				Terminal: ExitHangTerminal{
					Kind:                ExitHangTerminalBannerTimedOut,
					ExitedWithoutBanner: true,
				},
			}
		case ExitHangEventStageTimedOut:
			return ExitHangStage{
				Kind: ExitHangFinished,
				Terminal: ExitHangTerminal{
					Kind:                ExitHangTerminalBannerTimedOut,
					ExitedWithoutBanner: false,
				},
			}
		default:
			return s
		}
	case ExitHangAwaitingCleanExit:
		switch ev.Kind {
		case ExitHangEventPaneExited:
			return ExitHangStage{
				Kind:     ExitHangFinished,
				Terminal: ExitHangTerminal{Kind: ExitHangTerminalExitedAfterBanner},
			}
		case ExitHangEventStageTimedOut:
			return ExitHangStage{
				Kind:     ExitHangFinished,
				Terminal: ExitHangTerminal{Kind: ExitHangTerminalHungAfterBanner},
			}
		default:
			return s
		}
	default:
		return s
	}
}

// ClassifyExitHang classifies the terminal state of the exit-hang probe.
func ClassifyExitHang(
	terminal ExitHangTerminal,
	parkedToolCalled bool,
	finalScreenHasBanner bool,
	signals CancelSignals,
	authOrNetErr string,
) ProbeResult {
	var bannerSeen, exitedCleanly, timedOut bool
	switch terminal.Kind {
	case ExitHangTerminalNeverParked:
		bannerSeen = finalScreenHasBanner
		timedOut = true
	case ExitHangTerminalBannerTimedOut:
		bannerSeen = finalScreenHasBanner
		exitedCleanly = terminal.ExitedWithoutBanner
		timedOut = true
	case ExitHangTerminalExitedAfterBanner:
		bannerSeen = true
		exitedCleanly = true
	case ExitHangTerminalHungAfterBanner:
		bannerSeen = true
	}

	obs := ExitHangObservation{
		ParkedToolCalled:         parkedToolCalled,
		BannerSeen:               bannerSeen,
		CancelNotificationSeen:   signals.CancelNotificationSeen,
		DeleteMCPSeen:            signals.DeleteMCPSeen,
		StreamClosedByClient:     signals.StreamClosedByClient,
		ExitedCleanlyAfterBanner: exitedCleanly,
		TimedOut:                 timedOut,
		AuthOrNetworkError:       strPtr(authOrNetErr),
	}
	spec := ProbeExitHang.Spec()

	switch {
	case authOrNetErr != "":
		return MakeProbeResult(spec, StatusInconclusive, fmt.Sprintf("agy hit an external auth/network condition (%s)", authOrNetErr), obs)
	case !parkedToolCalled:
		return MakeProbeResult(spec, StatusInconclusive, "bare agy never called the parked canary_park MCP tool before timeout", obs)
	case !bannerSeen:
		return MakeProbeResult(spec, StatusInconclusive, "agy did not print the /exit resume banner before timeout", obs)
	case exitedCleanly && signals.Any():
		return MakeProbeResult(spec, StatusFixed, "agy sent cancellation/disconnect and exited cleanly after /exit", obs)
	case exitedCleanly:
		return MakeProbeResult(spec, StatusFixed, "agy exited cleanly after /exit without hanging on the parked MCP tool", obs)
	case signals.Any():
		return MakeProbeResult(spec, StatusInconclusive, "agy sent a cancel/disconnect signal after /exit but did not exit cleanly within the check window", obs)
	default:
		return MakeProbeResult(spec, StatusStillBroken, "agy printed the exit banner and hung with zero MCP cancel/DELETE/close signals until released", obs)
	}
}

// --- Turn-1 MCP race classifier ---

// ClassifyTurn1MCPRace classifies the turn1-mcp-race probe signals.
func ClassifyTurn1MCPRace(obs Turn1RaceObservation) ProbeResult {
	spec := ProbeTurn1MCPRace.Spec()
	switch {
	case obs.AuthOrNetworkError != nil && *obs.AuthOrNetworkError != "":
		return MakeProbeResult(spec, StatusInconclusive, fmt.Sprintf("agy hit an external auth/network condition (%s)", *obs.AuthOrNetworkError), obs)
	case !obs.ToolsListRequested:
		return MakeProbeResult(spec, StatusInconclusive, "bare agy never requested tools/list from the local mock MCP server", obs)
	case obs.ProbeToolCalledTurn1:
		return MakeProbeResult(spec, StatusFixed, "bare agy waited for delayed tools/list and called canary_ping on turn 1", obs)
	case obs.ToolMissingReported || obs.Turn1Completed:
		return MakeProbeResult(spec, StatusStillBroken, "turn 1 finished without calling canary_ping while tools/list was delayed", obs)
	default:
		return MakeProbeResult(spec, StatusInconclusive, "turn 1 neither called canary_ping nor completed before timeout", obs)
	}
}

// --- Hook conversation service env parser & classifier ---

// ParseHookEnvProbeOutput parses the key=value marker file emitted by record-env.sh.
func ParseHookEnvProbeOutput(raw string) (hasLSAddress, hasCSRFToken, hasConversationID bool) {
	for line := range strings.SplitSeq(raw, "\n") {
		trimmed := strings.TrimSpace(line)
		if val, ok := strings.CutPrefix(trimmed, "ls_address="); ok {
			hasLSAddress = val == "1"
		} else if val, ok := strings.CutPrefix(trimmed, "csrf_token="); ok {
			hasCSRFToken = val == "1"
		} else if val, ok := strings.CutPrefix(trimmed, "conversation_id="); ok {
			hasConversationID = val == "1"
		}
	}
	return hasLSAddress, hasCSRFToken, hasConversationID
}

// ClassifyHookConversationServiceEnv classifies hook-conversation-service-env observations.
func ClassifyHookConversationServiceEnv(obs HookConversationServiceEnvObservation) ProbeResult {
	spec := ProbeHookConversationServiceEnv.Spec()
	switch {
	case obs.AuthOrNetworkError != nil && *obs.AuthOrNetworkError != "":
		return MakeProbeResult(spec, StatusInconclusive, fmt.Sprintf("agy hit an external auth/network condition (%s)", *obs.AuthOrNetworkError), obs)
	case !obs.SessionStartFired:
		return MakeProbeResult(spec, StatusInconclusive, "bare agy never fired the SessionStart hook before timeout", obs)
	case obs.HasLSAddress && obs.HasCSRFToken:
		return MakeProbeResult(spec, StatusFixed, "bare agy injected ANTIGRAVITY_LS_ADDRESS and ANTIGRAVITY_CSRF_TOKEN into the SessionStart hook subprocess", obs)
	default:
		return MakeProbeResult(spec, StatusStillBroken, "SessionStart fired without ANTIGRAVITY_LS_ADDRESS and/or ANTIGRAVITY_CSRF_TOKEN in the hook environment", obs)
	}
}

// --- PreToolUse overwrite classifier ---

// ClassifyPreToolUseOverwrite classifies pre-tool-use-overwrite observations.
func ClassifyPreToolUseOverwrite(obs PreToolUseOverwriteObservation) ProbeResult {
	spec := ProbePreToolUseOverwrite.Spec()
	switch {
	case obs.AuthOrNetworkError != nil && *obs.AuthOrNetworkError != "":
		return MakeProbeResult(spec, StatusInconclusive, fmt.Sprintf("agy hit an external auth/network condition (%s)", *obs.AuthOrNetworkError), obs)
	case !obs.PreToolUseFired:
		return MakeProbeResult(spec, StatusInconclusive, "bare agy never fired the PreToolUse hook before timeout", obs)
	case !obs.ToolCalled:
		return MakeProbeResult(spec, StatusInconclusive, "PreToolUse fired but bare agy never called the canary_ping MCP tool before timeout", obs)
	case obs.OverwriteApplied:
		return MakeProbeResult(spec, StatusFixed, "bare agy applied PreToolUse overwrite mutation to MCP tool arguments", obs)
	default:
		return MakeProbeResult(spec, StatusStillBroken, "PreToolUse returned overwrite but bare agy delivered unmutated arguments to the MCP server", obs)
	}
}

// --- Hook user_markdown classifiers ---

// ClassifyHookUserMarkdown classifies plain hook-user-markdown observations.
func ClassifyHookUserMarkdown(obs HookUserMarkdownObservation) ProbeResult {
	spec := ProbeHookUserMarkdown.Spec()
	switch {
	case obs.AuthOrNetworkError != nil && *obs.AuthOrNetworkError != "":
		return MakeProbeResult(spec, StatusInconclusive, fmt.Sprintf("agy hit an external auth/network condition (%s)", *obs.AuthOrNetworkError), obs)
	case !obs.HookFired:
		return MakeProbeResult(spec, StatusInconclusive, "bare agy never fired the PreInvocation hook before timeout", obs)
	case obs.PanicOrErrorSeen:
		return MakeProbeResult(spec, StatusStillBroken, "plain hook systemMessage.metadata.user_markdown triggered a ScrubInternalFields protobuf panic or hook error", obs)
	case obs.UserMarkdownRendered:
		return MakeProbeResult(spec, StatusFixed, "plain hook systemMessage.metadata.user_markdown rendered inline without protobuf scrubbing panics", obs)
	case obs.TurnCompleted:
		return MakeProbeResult(spec, StatusStillBroken, "plain hook systemMessage.metadata.user_markdown did not render before the turn completed", obs)
	default:
		return MakeProbeResult(spec, StatusInconclusive, "PreInvocation fired without observable user_markdown rendering, turn completion, or error before timeout", obs)
	}
}

// ClassifyPreInvocationTerminateUserMarkdown classifies pre-invocation-terminate-user-markdown observations.
func ClassifyPreInvocationTerminateUserMarkdown(obs PreInvocationTerminateUserMarkdownObservation) ProbeResult {
	spec := ProbePreInvocationTerminateUserMarkdown.Spec()
	switch {
	case obs.AuthOrNetworkError != nil && *obs.AuthOrNetworkError != "":
		return MakeProbeResult(spec, StatusInconclusive, fmt.Sprintf("agy hit an external auth/network condition (%s)", *obs.AuthOrNetworkError), obs)
	case !obs.PreInvocationFired:
		return MakeProbeResult(spec, StatusInconclusive, "bare agy never fired the PreInvocation hook before timeout", obs)
	case obs.PanicOrErrorSeen:
		return MakeProbeResult(spec, StatusStillBroken, "PreInvocation with terminationBehavior='terminate' and metadata.user_markdown triggered a panic or hook error", obs)
	case obs.LLMFallbackExecuted:
		return MakeProbeResult(spec, StatusStillBroken, "PreInvocation returned terminationBehavior='terminate' with metadata.user_markdown, but bare agy failed open and ran the LLM turn", obs)
	case obs.UserMarkdownRendered:
		return MakeProbeResult(spec, StatusFixed, "PreInvocation terminated the turn cleanly and rendered metadata.user_markdown inline without panicking", obs)
	default:
		return MakeProbeResult(spec, StatusInconclusive, "PreInvocation fired without observable user_markdown rendering, LLM fallback, or error before timeout", obs)
	}
}

// --- MCP push channel & sidecar classifiers ---

// DetectPushChannelCapability inspects MCP initialize client capabilities for push/channel keys.
func DetectPushChannelCapability(capabilities map[string]any) string {
	if capabilities == nil {
		return ""
	}
	isPushKey := func(k string) bool {
		lower := strings.ToLower(k)
		return strings.Contains(lower, "channel") || strings.Contains(lower, "push")
	}
	for k := range capabilities {
		if isPushKey(k) {
			return k
		}
	}
	if exp, ok := capabilities["experimental"].(map[string]any); ok {
		for k := range exp {
			if isPushKey(k) {
				return "experimental." + k
			}
		}
	}
	return ""
}

// MCPPushSetupReady reports whether the push-channel setup turn has completed.
func MCPPushSetupReady(pingToolCalled, initializeSeen, sseConnected bool, cleanedScreen string) bool {
	if pingToolCalled {
		return true
	}
	return initializeSeen && sseConnected && (strings.Count(cleanedScreen, "CANARY_IDLE_READY") >= 2 || DetectToolMissingResponse(cleanedScreen))
}

// MCPPushSettleDelay computes the pre-push settle delay from remaining probe budget.
func MCPPushSettleDelay(remaining time.Duration) (time.Duration, bool) {
	if remaining <= minPushWakeBudget {
		return 0, false
	}
	d := remaining / 3
	if d > time.Second {
		d = time.Second
	}
	return d, true
}

// MCPPushWakeObserved reports whether an idle-session wake signal was observed after emitting SSE push.
func MCPPushWakeObserved(setupDone, postPushRequestSeen bool, baselineScreen, currentScreen string) bool {
	markerAppeared := !strings.Contains(baselineScreen, CanaryPushNotificationMarker) &&
		strings.Contains(currentScreen, CanaryPushNotificationMarker)
	return (setupDone && postPushRequestSeen) || markerAppeared
}

// ClassifyMCPPushChannelCapability classifies mcp-push-channel-capability observations.
func ClassifyMCPPushChannelCapability(obs MCPPushChannelCapabilityObservation) ProbeResult {
	spec := ProbeMCPPushChannelCapability.Spec()
	switch {
	case obs.AuthOrNetworkError != nil && *obs.AuthOrNetworkError != "":
		return MakeProbeResult(spec, StatusInconclusive, fmt.Sprintf("agy hit an external auth/network condition (%s)", *obs.AuthOrNetworkError), obs)
	case !obs.InitializeSeen:
		return MakeProbeResult(spec, StatusInconclusive, "bare agy never sent MCP initialize to the local mock server before timeout", obs)
	case obs.AdvertisedPushCapability != nil && *obs.AdvertisedPushCapability != "":
		return MakeProbeResult(spec, StatusFixed, fmt.Sprintf("bare agy advertised MCP push-channel client capability '%s' during initialize", *obs.AdvertisedPushCapability), obs)
	case obs.IdleSessionWoke:
		return MakeProbeResult(spec, StatusFixed, "bare agy woke the idle conversation on a server-initiated GET /mcp SSE notification", obs)
	default:
		return MakeProbeResult(spec, StatusStillBroken, "bare agy advertised no MCP push-channel capability and did not wake on server-initiated GET /mcp SSE notifications", obs)
	}
}

// ClassifySidecarAgentapiAvailability classifies sidecar-agentapi-availability observations.
func ClassifySidecarAgentapiAvailability(obs SidecarAgentapiAvailabilityObservation) ProbeResult {
	spec := ProbeSidecarAgentapiAvailability.Spec()
	switch {
	case !obs.ThrowawaySidecarManifestValid:
		return MakeProbeResult(spec, StatusInconclusive, "failed to prepare or verify throwaway sidecar.json probe manifest", obs)
	case obs.AgentapiOnPath && obs.AgentapiSendMessageSupported:
		return MakeProbeResult(spec, StatusFixed, "installed Antigravity runtime exposes agentapi send-message support for sidecar push delivery", obs)
	case obs.SidecarCLISupported:
		return MakeProbeResult(spec, StatusFixed, "installed agy CLI documents Sidecar management support in --help", obs)
	case !obs.AgyHelpInspected:
		return MakeProbeResult(spec, StatusInconclusive, "unable to inspect agy --help output and agentapi is not available on PATH", obs)
	default:
		return MakeProbeResult(spec, StatusStillBroken, "installed agy CLI does not expose Sidecar management or agentapi send-message support", obs)
	}
}

// --- Stdio background hints parser & classifier ---

// StdioMockEvents holds parsed lifecycle flags from the internal stdio mock server log.
type StdioMockEvents struct {
	InitializeSeen         bool
	ToolsListSeen          bool
	ParkedToolCalled       bool
	CancelNotificationSeen bool
	StdinEOFSeen           bool
}

// ParseStdioMockLog parses newline-delimited key=value lines written by RunInternalStdioMockServer.
func ParseStdioMockLog(raw string) StdioMockEvents {
	var events StdioMockEvents
	for line := range strings.SplitSeq(raw, "\n") {
		switch strings.TrimSpace(line) {
		case "initialize=1":
			events.InitializeSeen = true
		case "tools_list=1":
			events.ToolsListSeen = true
		case "parked_tool_called=1":
			events.ParkedToolCalled = true
		case "cancel_notification_seen=1":
			events.CancelNotificationSeen = true
		case "stdin_eof_seen=1":
			events.StdinEOFSeen = true
		}
	}
	return events
}

// ClassifyStdioBackgroundHints classifies stdio-background-hints observations.
func ClassifyStdioBackgroundHints(obs StdioBackgroundHintsObservation) ProbeResult {
	spec := ProbeStdioBackgroundHints.Spec()
	switch {
	case obs.AuthOrNetworkError != nil && *obs.AuthOrNetworkError != "":
		return MakeProbeResult(spec, StatusInconclusive, fmt.Sprintf("agy hit an external auth/network condition (%s)", *obs.AuthOrNetworkError), obs)
	case !obs.InitializeSeen || !obs.ToolsListSeen:
		return MakeProbeResult(spec, StatusInconclusive, "bare agy never initialized or requested tools/list from the local stdio MCP server before timeout", obs)
	case !obs.ParkedToolCalled:
		return MakeProbeResult(spec, StatusInconclusive, "bare agy connected to the stdio MCP server but never called canary_park before timeout", obs)
	case obs.TimeoutErrorSeen:
		return MakeProbeResult(spec, StatusStillBroken, "bare agy timed out the parked stdio MCP tool instead of honoring timeoutSeconds=-1", obs)
	case !obs.BackgroundAckSeen:
		return MakeProbeResult(spec, StatusStillBroken, "bare agy called canary_park over stdio but did not park it in the background (background='always' not honored)", obs)
	case obs.ExitedCleanlyAfterBanner || obs.CancelNotificationSeen || obs.StdinEOFSeen:
		return MakeProbeResult(spec, StatusFixed, "bare agy honored eager, background='always', and timeoutSeconds=-1 on stdio mcp_config.json and closed/cancelled cleanly on /exit", obs)
	case obs.BannerSeen:
		return MakeProbeResult(spec, StatusFixed, "bare agy honored eager, background='always', and timeoutSeconds=-1 on stdio mcp_config.json (note: /exit hung without closing stdio stdin, matching the upstream exit-hang bug)", obs)
	default:
		return MakeProbeResult(spec, StatusInconclusive, "bare agy honored stdio background hints, but did not print the /exit resume banner before timeout", obs)
	}
}

// --- Live probe runners ---

// RunProbe dispatches a single ProbeKind against agyBin with timeoutSeconds.
func RunProbe(kind ProbeKind, agyBin string, timeoutSeconds uint64) (ProbeResult, error) {
	switch kind {
	case ProbeExitHang:
		return runExitHangProbe(agyBin, timeoutSeconds)
	case ProbeTurn1MCPRace:
		return runTurn1MCPRaceProbe(agyBin, timeoutSeconds)
	case ProbeHookConversationServiceEnv:
		return runHookConversationServiceEnvProbe(agyBin, timeoutSeconds)
	case ProbePreToolUseOverwrite:
		return runPreToolUseOverwriteProbe(agyBin, timeoutSeconds)
	case ProbeHookUserMarkdown:
		return runHookUserMarkdownProbe(agyBin, timeoutSeconds)
	case ProbePreInvocationTerminateUserMarkdown:
		return runPreInvocationTerminateUserMarkdownProbe(agyBin, timeoutSeconds)
	case ProbeMCPPushChannelCapability:
		return runMCPPushChannelCapabilityProbe(agyBin, timeoutSeconds)
	case ProbeSidecarAgentapiAvailability:
		return runSidecarAgentapiAvailabilityProbe(agyBin)
	case ProbeStdioBackgroundHints:
		return runStdioBackgroundHintsProbe(agyBin, timeoutSeconds)
	default:
		return ProbeResult{}, fmt.Errorf("unknown probe kind: %s", kind)
	}
}

func spawnTmuxProbeSession(tmux *TmuxServerGuard, session, workdir, agyBin string, extraArgs []string, stripAntigravityEnv bool) error {
	args := []string{"new-session", "-d", "-s", session, "-c", workdir, "-x", "160", "-y", "48", agyBin}
	args = append(args, extraArgs...)
	cmd := tmux.Cmd(args...)
	if stripAntigravityEnv {
		cmd.Env = filteredEnvWithoutPrefix(cmd.Env, "ANTIGRAVITY_")
	}
	if err := cmd.Run(); err != nil {
		return fmt.Errorf("tmux new-session failed for %s: %w", session, err)
	}
	_ = tmux.Cmd("set-option", "-t", session, "remain-on-exit", "on").Run()
	return nil
}

func runExitHangProbe(agyBin string, timeoutSeconds uint64) (ProbeResult, error) {
	server, err := StartMockServer(ProbeExitHang, 0)
	if err != nil {
		return ProbeResult{}, err
	}
	defer server.Stop()

	mcpConfig := map[string]any{
		"mcpServers": map[string]any{
			"canary": map[string]any{
				"url":            fmt.Sprintf("http://127.0.0.1:%d/mcp", server.Port),
				"timeoutSeconds": -1,
				"tools": map[string]any{
					"canary_park": map[string]any{"eager": true, "background": "always"},
				},
			},
		},
	}
	workspace, err := initProbeWorkspace(mcpConfig)
	if err != nil {
		return ProbeResult{}, err
	}
	defer func() { _ = os.RemoveAll(workspace) }()

	tmux := NewTmuxServerGuard("exit-hang")
	defer tmux.Close()

	session := "canary-exit-hang"
	target := session + ":0.0"
	prompt := "Call the canary_park MCP tool immediately with label='exit-hang-canary' and do not ask follow-up questions."
	if err := spawnTmuxProbeSession(tmux, session, workspace, agyBin, []string{"--dangerously-skip-permissions", "--prompt-interactive", prompt}, false); err != nil {
		return ProbeResult{}, err
	}

	deadline := time.Now().Add(time.Duration(timeoutSeconds) * time.Second)
	stage := ExitHangStage{Kind: ExitHangWaitingForParkedTool}
	for stage.Kind != ExitHangFinished {
		switch stage.Kind {
		case ExitHangWaitingForParkedTool:
			trust := TrustPromptPending
			for time.Now().Before(deadline) {
				if server.State.ParkedToolCalled.Load() {
					stage = stage.Advance(ExitHangEvent{Kind: ExitHangEventParkedToolCalled})
					break
				}
				if tmux.PaneIsDead(target) {
					stage = stage.Advance(ExitHangEvent{Kind: ExitHangEventPaneExited})
					break
				}
				nextTrust, confirmed := PollProjectTrustPromptPane(trust, tmux, target)
				trust = nextTrust
				if confirmed {
					time.Sleep(TrustPromptConfirmSettleDelay)
					continue
				}
				time.Sleep(200 * time.Millisecond)
			}
			if stage.Kind == ExitHangWaitingForParkedTool {
				stage = stage.Advance(ExitHangEvent{Kind: ExitHangEventStageTimedOut})
			}
		case ExitHangAwaitingExitBanner:
			time.Sleep(400 * time.Millisecond)
			tmux.SendLine(target, "/exit")
			bannerDeadline := minTime(time.Now().Add(8*time.Second), deadline)
			for time.Now().Before(bannerDeadline) {
				screen := tmux.CapturePane(target)
				if DetectExitBanner(screen) {
					stage = stage.Advance(ExitHangEvent{Kind: ExitHangEventBannerSeen, PaneDead: tmux.PaneIsDead(target)})
					break
				}
				if tmux.PaneIsDead(target) {
					finalScreen := tmux.CapturePane(target)
					stage = stage.Advance(ExitHangEvent{Kind: ExitHangEventPaneExited, FinalScreenHasBanner: DetectExitBanner(finalScreen)})
					break
				}
				time.Sleep(200 * time.Millisecond)
			}
			if stage.Kind == ExitHangAwaitingExitBanner {
				stage = stage.Advance(ExitHangEvent{Kind: ExitHangEventStageTimedOut})
			}
		case ExitHangAwaitingCleanExit:
			exitWindow := time.Now().Add(5 * time.Second)
			for time.Now().Before(exitWindow) {
				if tmux.PaneIsDead(target) {
					stage = stage.Advance(ExitHangEvent{Kind: ExitHangEventPaneExited, FinalScreenHasBanner: true})
					break
				}
				time.Sleep(200 * time.Millisecond)
			}
			if stage.Kind == ExitHangAwaitingCleanExit {
				stage = stage.Advance(ExitHangEvent{Kind: ExitHangEventStageTimedOut})
			}
		}
	}

	screen := tmux.CapturePane(target)
	return ClassifyExitHang(
		stage.Terminal,
		server.State.ParkedToolCalled.Load(),
		DetectExitBanner(screen),
		server.State.CancelSignals(),
		DetectAuthOrNetworkError(screen),
	), nil
}

func runTurn1MCPRaceProbe(agyBin string, timeoutSeconds uint64) (ProbeResult, error) {
	server, err := StartMockServer(ProbeTurn1MCPRace, Turn1ToolsListDelayMs)
	if err != nil {
		return ProbeResult{}, err
	}
	defer server.Stop()

	mcpConfig := map[string]any{
		"mcpServers": map[string]any{
			"canary": map[string]any{
				"url":   fmt.Sprintf("http://127.0.0.1:%d/mcp", server.Port),
				"tools": map[string]any{"canary_ping": map[string]any{"eager": true}},
			},
		},
	}
	workspace, err := initProbeWorkspace(mcpConfig)
	if err != nil {
		return ProbeResult{}, err
	}
	defer func() { _ = os.RemoveAll(workspace) }()

	tmux := NewTmuxServerGuard("turn1-mcp-race")
	defer tmux.Close()

	session := "canary-turn1-race"
	target := session + ":0.0"
	prompt := "Call the canary_ping MCP tool right now with token='turn1'. If canary_ping is not available, reply with exactly CANARY_TOOL_MISSING and nothing else."
	if err := spawnTmuxProbeSession(tmux, session, workspace, agyBin, []string{"--dangerously-skip-permissions", "--prompt-interactive", prompt}, false); err != nil {
		return ProbeResult{}, err
	}

	deadline := time.Now().Add(time.Duration(timeoutSeconds) * time.Second)
	turn1Completed := false
	trust := TrustPromptPending
	for time.Now().Before(deadline) {
		if server.State.PingToolCalled.Load() {
			turn1Completed = true
			break
		}
		screen := tmux.CapturePane(target)
		nextTrust, confirmed := ApplyProjectTrustPromptScreen(trust, tmux, target, screen)
		trust = nextTrust
		if confirmed {
			time.Sleep(TrustPromptConfirmSettleDelay)
			continue
		}
		if DetectToolMissingResponse(screen) || tmux.PaneIsDead(target) {
			turn1Completed = true
			break
		}
		time.Sleep(250 * time.Millisecond)
	}

	screen := tmux.CapturePane(target)
	tmux.SendLine(target, "/exit")
	time.Sleep(300 * time.Millisecond)

	obs := Turn1RaceObservation{
		ToolsListRequested:   server.State.ToolsListRequested.Load(),
		ToolsListDelayMs:     Turn1ToolsListDelayMs,
		ProbeToolCalledTurn1: server.State.PingToolCalled.Load(),
		Turn1Completed:       turn1Completed,
		ToolMissingReported:  DetectToolMissingResponse(screen),
		TimedOut:             !turn1Completed,
		AuthOrNetworkError:   strPtr(DetectAuthOrNetworkError(screen)),
	}
	return ClassifyTurn1MCPRace(obs), nil
}

func runHookConversationServiceEnvProbe(agyBin string, timeoutSeconds uint64) (ProbeResult, error) {
	workspace, markerPath, err := initHookProbeWorkspace()
	if err != nil {
		return ProbeResult{}, err
	}
	defer func() { _ = os.RemoveAll(workspace) }()

	tmux := NewTmuxServerGuard("hook-conv-env")
	defer tmux.Close()

	session := "canary-hook-conv-env"
	target := session + ":0.0"
	if err := spawnTmuxProbeSession(tmux, session, workspace, agyBin, []string{"--dangerously-skip-permissions", "--prompt-interactive", "Reply with OK."}, true); err != nil {
		return ProbeResult{}, err
	}

	deadline := time.Now().Add(time.Duration(timeoutSeconds) * time.Second)
	var captured string
	var fired bool
	trust := TrustPromptPending
	for time.Now().Before(deadline) {
		if raw, err := os.ReadFile(markerPath); err == nil {
			captured = string(raw)
			fired = true
			break
		}
		if tmux.PaneIsDead(target) {
			if raw, err := os.ReadFile(markerPath); err == nil {
				captured = string(raw)
				fired = true
			}
			break
		}
		nextTrust, confirmed := PollProjectTrustPromptPane(trust, tmux, target)
		trust = nextTrust
		if confirmed {
			time.Sleep(TrustPromptConfirmSettleDelay)
			continue
		}
		time.Sleep(200 * time.Millisecond)
	}

	screen := tmux.CapturePane(target)
	tmux.SendLine(target, "/exit")
	time.Sleep(300 * time.Millisecond)

	var hasLS, hasCSRF, hasConv bool
	if fired {
		hasLS, hasCSRF, hasConv = ParseHookEnvProbeOutput(captured)
	}
	obs := HookConversationServiceEnvObservation{
		SessionStartFired:  fired,
		HasLSAddress:       hasLS,
		HasCSRFToken:       hasCSRF,
		HasConversationID:  hasConv,
		TimedOut:           !fired,
		AuthOrNetworkError: strPtr(DetectAuthOrNetworkError(screen)),
	}
	return ClassifyHookConversationServiceEnv(obs), nil
}

func runPreToolUseOverwriteProbe(agyBin string, timeoutSeconds uint64) (ProbeResult, error) {
	server, err := StartMockServer(ProbePreToolUseOverwrite, 0)
	if err != nil {
		return ProbeResult{}, err
	}
	defer server.Stop()

	mcpConfig := map[string]any{
		"mcpServers": map[string]any{
			"canary": map[string]any{
				"url":   fmt.Sprintf("http://127.0.0.1:%d/mcp", server.Port),
				"tools": map[string]any{"canary_ping": map[string]any{"eager": true}},
			},
		},
	}
	workspace, markerPath, err := initOverwriteProbeWorkspace(mcpConfig)
	if err != nil {
		return ProbeResult{}, err
	}
	defer func() { _ = os.RemoveAll(workspace) }()

	tmux := NewTmuxServerGuard("pre-tool-use-overwrite")
	defer tmux.Close()

	session := "canary-pre-tool-use-overwrite"
	target := session + ":0.0"
	prompt := "Call the canary_ping MCP tool right now with token='original' and do not ask follow-up questions."
	if err := spawnTmuxProbeSession(tmux, session, workspace, agyBin, []string{"--dangerously-skip-permissions", "--prompt-interactive", prompt}, false); err != nil {
		return ProbeResult{}, err
	}

	deadline := time.Now().Add(time.Duration(timeoutSeconds) * time.Second)
	completed := false
	trust := TrustPromptPending
	for time.Now().Before(deadline) {
		if server.State.PingToolCalled.Load() || tmux.PaneIsDead(target) {
			completed = true
			break
		}
		nextTrust, confirmed := PollProjectTrustPromptPane(trust, tmux, target)
		trust = nextTrust
		if confirmed {
			time.Sleep(TrustPromptConfirmSettleDelay)
			continue
		}
		time.Sleep(200 * time.Millisecond)
	}

	screen := tmux.CapturePane(target)
	tmux.SendLine(target, "/exit")
	time.Sleep(300 * time.Millisecond)

	_, markerErr := os.Stat(markerPath)
	observedToken := server.State.LastPingToken()
	obs := PreToolUseOverwriteObservation{
		PreToolUseFired:    markerErr == nil,
		ToolCalled:         server.State.PingToolCalled.Load(),
		ObservedToken:      strPtr(observedToken),
		OverwriteApplied:   observedToken == CanaryMutatedToken,
		TimedOut:           !completed,
		AuthOrNetworkError: strPtr(DetectAuthOrNetworkError(screen)),
	}
	return ClassifyPreToolUseOverwrite(obs), nil
}

func runHookUserMarkdownProbe(agyBin string, timeoutSeconds uint64) (ProbeResult, error) {
	workspace, markerPath, err := initHookUserMarkdownProbeWorkspace()
	if err != nil {
		return ProbeResult{}, err
	}
	defer func() { _ = os.RemoveAll(workspace) }()

	logPath := filepath.Join(workspace, "agy-hook-user-markdown.log")
	tmux := NewTmuxServerGuard("hook-user-markdown")
	defer tmux.Close()

	session := "canary-hook-user-markdown"
	target := session + ":0.0"
	prompt := fmt.Sprintf("Reply with EXACTLY %s and nothing else.", CanaryLLMFallbackMarker)
	if err := spawnTmuxProbeSession(tmux, session, workspace, agyBin, []string{"--dangerously-skip-permissions", "--log-file", logPath, "--prompt-interactive", prompt}, false); err != nil {
		return ProbeResult{}, err
	}

	deadline := time.Now().Add(time.Duration(timeoutSeconds) * time.Second)
	completed := false
	trust := TrustPromptPending
	var settledAt time.Time
	for time.Now().Before(deadline) {
		_, firedErr := os.Stat(markerPath)
		fired := firedErr == nil
		cleaned := StripANSI(tmux.CapturePane(target))
		nextTrust, confirmed := ApplyProjectTrustPromptScreen(trust, tmux, target, cleaned)
		trust = nextTrust
		if confirmed {
			time.Sleep(TrustPromptConfirmSettleDelay)
			continue
		}
		logBytes, _ := os.ReadFile(logPath)
		panicSeen := DetectProtobufPanicOrHookError(cleaned) || DetectProtobufPanicOrHookError(string(logBytes))
		turnCompleted := strings.Contains(cleaned, CanaryLLMFallbackMarker)
		renderedSeen := strings.Contains(cleaned, CanaryPlainUserMarkdownMarker)

		if fired && (panicSeen || tmux.PaneIsDead(target)) {
			completed = true
			break
		}
		if fired && (renderedSeen || turnCompleted) {
			if settledAt.IsZero() {
				settledAt = time.Now()
			}
			if time.Since(settledAt) >= 1500*time.Millisecond {
				completed = true
				break
			}
		}
		time.Sleep(200 * time.Millisecond)
	}

	screen := tmux.CapturePane(target)
	tmux.SendLine(target, "/exit")
	time.Sleep(300 * time.Millisecond)

	cleaned := StripANSI(screen)
	logBytes, _ := os.ReadFile(logPath)
	_, firedErr := os.Stat(markerPath)
	obs := HookUserMarkdownObservation{
		HookFired:            firedErr == nil,
		UserMarkdownRendered: strings.Contains(cleaned, CanaryPlainUserMarkdownMarker),
		TurnCompleted:        strings.Contains(cleaned, CanaryLLMFallbackMarker),
		PanicOrErrorSeen:     DetectProtobufPanicOrHookError(cleaned) || DetectProtobufPanicOrHookError(string(logBytes)),
		TimedOut:             !completed,
		AuthOrNetworkError:   strPtr(DetectAuthOrNetworkError(screen)),
	}
	return ClassifyHookUserMarkdown(obs), nil
}

func runPreInvocationTerminateUserMarkdownProbe(agyBin string, timeoutSeconds uint64) (ProbeResult, error) {
	workspace, markerPath, err := initPreInvocationTerminateProbeWorkspace()
	if err != nil {
		return ProbeResult{}, err
	}
	defer func() { _ = os.RemoveAll(workspace) }()

	logPath := filepath.Join(workspace, "agy-pre-invocation-terminate.log")
	tmux := NewTmuxServerGuard("pre-invocation-terminate")
	defer tmux.Close()

	session := "canary-pre-invocation-terminate"
	target := session + ":0.0"
	prompt := fmt.Sprintf("Reply with EXACTLY %s and nothing else.", CanaryLLMFallbackMarker)
	if err := spawnTmuxProbeSession(tmux, session, workspace, agyBin, []string{"--dangerously-skip-permissions", "--log-file", logPath, "--prompt-interactive", prompt}, false); err != nil {
		return ProbeResult{}, err
	}

	deadline := time.Now().Add(time.Duration(timeoutSeconds) * time.Second)
	completed := false
	trust := TrustPromptPending
	var renderedAt time.Time
	for time.Now().Before(deadline) {
		_, firedErr := os.Stat(markerPath)
		fired := firedErr == nil
		cleaned := StripANSI(tmux.CapturePane(target))
		nextTrust, confirmed := ApplyProjectTrustPromptScreen(trust, tmux, target, cleaned)
		trust = nextTrust
		if confirmed {
			time.Sleep(TrustPromptConfirmSettleDelay)
			continue
		}
		logBytes, _ := os.ReadFile(logPath)
		panicSeen := DetectProtobufPanicOrHookError(cleaned) || DetectProtobufPanicOrHookError(string(logBytes))
		fallbackSeen := strings.Contains(cleaned, CanaryLLMFallbackMarker)
		renderedSeen := strings.Contains(cleaned, CanaryUserMarkdownMarker)

		if fired && (panicSeen || fallbackSeen || tmux.PaneIsDead(target)) {
			completed = true
			break
		}
		if fired && renderedSeen {
			if renderedAt.IsZero() {
				renderedAt = time.Now()
			}
			if time.Since(renderedAt) >= 1500*time.Millisecond {
				completed = true
				break
			}
		}
		time.Sleep(200 * time.Millisecond)
	}

	screen := tmux.CapturePane(target)
	tmux.SendLine(target, "/exit")
	time.Sleep(300 * time.Millisecond)

	cleaned := StripANSI(screen)
	logBytes, _ := os.ReadFile(logPath)
	_, firedErr := os.Stat(markerPath)
	obs := PreInvocationTerminateUserMarkdownObservation{
		PreInvocationFired:   firedErr == nil,
		UserMarkdownRendered: strings.Contains(cleaned, CanaryUserMarkdownMarker),
		LLMFallbackExecuted:  strings.Contains(cleaned, CanaryLLMFallbackMarker),
		PanicOrErrorSeen:     DetectProtobufPanicOrHookError(cleaned) || DetectProtobufPanicOrHookError(string(logBytes)),
		TimedOut:             !completed,
		AuthOrNetworkError:   strPtr(DetectAuthOrNetworkError(screen)),
	}
	return ClassifyPreInvocationTerminateUserMarkdown(obs), nil
}

func runMCPPushChannelCapabilityProbe(agyBin string, timeoutSeconds uint64) (ProbeResult, error) {
	server, err := StartMockServer(ProbeMCPPushChannelCapability, 0)
	if err != nil {
		return ProbeResult{}, err
	}
	defer server.Stop()

	mcpConfig := map[string]any{
		"mcpServers": map[string]any{
			"canary": map[string]any{
				"url":   fmt.Sprintf("http://127.0.0.1:%d/mcp", server.Port),
				"tools": map[string]any{"canary_ping": map[string]any{"eager": true}},
			},
		},
	}
	workspace, err := initProbeWorkspace(mcpConfig)
	if err != nil {
		return ProbeResult{}, err
	}
	defer func() { _ = os.RemoveAll(workspace) }()

	tmux := NewTmuxServerGuard("mcp-push-channel")
	defer tmux.Close()

	session := "canary-mcp-push-channel"
	target := session + ":0.0"
	prompt := fmt.Sprintf("Call the canary_ping MCP tool right now with token='%s', then reply with CANARY_IDLE_READY and stop.", CanaryPushSetupToken)
	if err := spawnTmuxProbeSession(tmux, session, workspace, agyBin, []string{"--dangerously-skip-permissions", "--prompt-interactive", prompt}, false); err != nil {
		return ProbeResult{}, err
	}

	deadline := time.Now().Add(time.Duration(timeoutSeconds) * time.Second)
	pushWindow := min(6*time.Second, time.Duration(timeoutSeconds/2)*time.Second)
	setupDeadline := deadline.Add(-pushWindow)
	setupDone := false
	trust := TrustPromptPending
	for time.Now().Before(setupDeadline) {
		cleaned := StripANSI(tmux.CapturePane(target))
		nextTrust, confirmed := ApplyProjectTrustPromptScreen(trust, tmux, target, cleaned)
		trust = nextTrust
		if confirmed {
			time.Sleep(TrustPromptConfirmSettleDelay)
			continue
		}
		if MCPPushSetupReady(server.State.PingToolCalled.Load(), server.State.InitializeSeen.Load(), server.State.SSEConnected.Load(), cleaned) || tmux.PaneIsDead(target) {
			setupDone = true
			break
		}
		time.Sleep(200 * time.Millisecond)
	}

	canEmitPush := (setupDone || (server.State.InitializeSeen.Load() && server.State.SSEConnected.Load())) && !tmux.PaneIsDead(target)
	notificationEmitted := false
	idleSessionWoke := false
	if canEmitPush {
		if settleDelay, ok := MCPPushSettleDelay(time.Until(deadline)); ok {
			time.Sleep(settleDelay)
			if time.Now().Before(deadline) && !tmux.PaneIsDead(target) {
				baselineScreen := StripANSI(tmux.CapturePane(target))
				pushPayload := map[string]any{
					"jsonrpc": "2.0",
					"method":  CanaryPushNotificationMethod,
					"params": map[string]any{
						"content": fmt.Sprintf("%s: reply immediately with %s", CanaryPushNotificationMarker, CanaryPushNotificationMarker),
						"marker":  CanaryPushNotificationMarker,
					},
				}
				_ = server.State.EmitPushNotification(pushPayload)
				notificationEmitted = true

				wakeDeadline := minTime(time.Now().Add(5*time.Second), deadline)
				for time.Now().Before(wakeDeadline) {
					currentScreen := StripANSI(tmux.CapturePane(target))
					if MCPPushWakeObserved(setupDone, server.State.PostPushRequestSeen.Load(), baselineScreen, currentScreen) {
						idleSessionWoke = true
						break
					}
					if tmux.PaneIsDead(target) {
						break
					}
					time.Sleep(200 * time.Millisecond)
				}
			}
		}
	}

	screen := tmux.CapturePane(target)
	tmux.SendLine(target, "/exit")
	time.Sleep(300 * time.Millisecond)

	initSeen := server.State.InitializeSeen.Load()
	obs := MCPPushChannelCapabilityObservation{
		InitializeSeen:           initSeen,
		AdvertisedPushCapability: strPtr(DetectPushChannelCapability(server.State.InitializeCapabilities())),
		SSEConnected:             server.State.SSEConnected.Load(),
		NotificationEmitted:      notificationEmitted,
		IdleSessionWoke:          idleSessionWoke,
		TimedOut:                 !initSeen,
		AuthOrNetworkError:       strPtr(DetectAuthOrNetworkError(screen)),
	}
	return ClassifyMCPPushChannelCapability(obs), nil
}

func runSidecarAgentapiAvailabilityProbe(agyBin string) (ProbeResult, error) {
	workspace, manifestPath, err := initSidecarProbeWorkspace()
	if err != nil {
		return ProbeResult{}, err
	}
	defer func() { _ = os.RemoveAll(workspace) }()

	manifestValid := false
	if raw, err := os.ReadFile(manifestPath); err == nil {
		var parsed map[string]any
		if json.Unmarshal(raw, &parsed) == nil {
			if _, ok := parsed["command"].(string); ok {
				manifestValid = true
			}
		}
	}

	agyHelp, agyHelpOK := ReadCommandOutput(agyBin, "--help")
	agyHelpInspected := agyHelpOK && strings.TrimSpace(agyHelp) != ""
	sidecarCLISupported := agyHelpOK && DetectSidecarCLIHelp(agyHelp)

	agentapiPath, lookErr := exec.LookPath("agentapi")
	agentapiOnPath := lookErr == nil && agentapiPath != ""
	agentapiSendMsgSupported := false
	if agentapiOnPath {
		if out, ok := ReadCommandOutput(agentapiPath, "send-message", "--help"); ok && DetectAgentapiSendMessageHelp(out) {
			agentapiSendMsgSupported = true
		} else if out, ok := ReadCommandOutput(agentapiPath, "--help"); ok && DetectAgentapiSendMessageHelp(out) {
			agentapiSendMsgSupported = true
		}
	}

	obs := SidecarAgentapiAvailabilityObservation{
		HostSurface:                   ClassifyHostSurface(agyHelpInspected, agentapiOnPath, agentapiSendMsgSupported),
		AgyHelpInspected:              agyHelpInspected,
		SidecarCLISupported:           sidecarCLISupported,
		AgentapiOnPath:                agentapiOnPath,
		AgentapiSendMessageSupported:  agentapiSendMsgSupported,
		ThrowawaySidecarManifestValid: manifestValid,
	}
	return ClassifySidecarAgentapiAvailability(obs), nil
}

func runStdioBackgroundHintsProbe(agyBin string, timeoutSeconds uint64) (ProbeResult, error) {
	canaryExe, err := os.Executable()
	if err != nil {
		return ProbeResult{}, fmt.Errorf("resolve current check-agy-workarounds binary: %w", err)
	}
	workspace, logPath, err := initStdioBackgroundHintsProbeWorkspace(canaryExe)
	if err != nil {
		return ProbeResult{}, err
	}
	defer func() { _ = os.RemoveAll(workspace) }()

	tmux := NewTmuxServerGuard("stdio-bg-hints")
	defer tmux.Close()

	session := "canary-stdio-bg-hints"
	target := session + ":0.0"
	prompt := fmt.Sprintf("Call the canary_park MCP tool immediately with label='stdio-bg-canary'. As soon as it starts running in the background, reply with exactly %s and nothing else.", CanaryStdioBgAckMarker)
	if err := spawnTmuxProbeSession(tmux, session, workspace, agyBin, []string{"--dangerously-skip-permissions", "--prompt-interactive", "Reply with WARMUP_DONE."}, false); err != nil {
		return ProbeResult{}, err
	}

	deadline := time.Now().Add(time.Duration(timeoutSeconds) * time.Second)
	var events StdioMockEvents
	backgroundAckSeen := false
	timeoutErrorSeen := false
	completedBeforeExit := false
	trust := TrustPromptPending
	promptSent := false
	var toolsListSeenAt time.Time

	for time.Now().Before(deadline) {
		if raw, err := os.ReadFile(logPath); err == nil {
			events = ParseStdioMockLog(string(raw))
		}
		cleaned := StripANSI(tmux.CapturePane(target))
		nextTrust, confirmed := ApplyProjectTrustPromptScreen(trust, tmux, target, cleaned)
		trust = nextTrust
		if confirmed {
			time.Sleep(TrustPromptConfirmSettleDelay)
			continue
		}
		if events.ToolsListSeen {
			if toolsListSeenAt.IsZero() {
				toolsListSeenAt = time.Now()
			}
			if !promptSent && (strings.Count(cleaned, "WARMUP_DONE") >= 2 || time.Since(toolsListSeenAt) >= 6*time.Second) {
				time.Sleep(600 * time.Millisecond)
				tmux.SendLine(target, prompt)
				promptSent = true
				time.Sleep(400 * time.Millisecond)
				continue
			}
		}
		if DetectToolTimeoutError(cleaned) {
			timeoutErrorSeen = true
			completedBeforeExit = true
			break
		}
		if events.ParkedToolCalled && strings.Count(cleaned, CanaryStdioBgAckMarker) >= 2 {
			backgroundAckSeen = true
			completedBeforeExit = true
			break
		}
		if tmux.PaneIsDead(target) {
			completedBeforeExit = true
			break
		}
		time.Sleep(200 * time.Millisecond)
	}

	bannerSeen := false
	exitedCleanly := false
	if events.ParkedToolCalled && !tmux.PaneIsDead(target) {
		time.Sleep(400 * time.Millisecond)
		tmux.SendLine(target, "/exit")
		bannerDeadline := minTime(time.Now().Add(8*time.Second), deadline)
		for time.Now().Before(bannerDeadline) {
			screen := tmux.CapturePane(target)
			if DetectExitBanner(screen) {
				bannerSeen = true
				break
			}
			if tmux.PaneIsDead(target) {
				finalScreen := tmux.CapturePane(target)
				bannerSeen = DetectExitBanner(finalScreen)
				exitedCleanly = bannerSeen
				break
			}
			time.Sleep(200 * time.Millisecond)
		}
		if bannerSeen && !exitedCleanly {
			exitWindow := time.Now().Add(5 * time.Second)
			for time.Now().Before(exitWindow) {
				if tmux.PaneIsDead(target) {
					exitedCleanly = true
					break
				}
				time.Sleep(200 * time.Millisecond)
			}
		}
	}

	if raw, err := os.ReadFile(logPath); err == nil {
		events = ParseStdioMockLog(string(raw))
	}
	screen := tmux.CapturePane(target)
	if DetectToolTimeoutError(StripANSI(screen)) {
		timeoutErrorSeen = true
	}

	obs := StdioBackgroundHintsObservation{
		InitializeSeen:           events.InitializeSeen,
		ToolsListSeen:            events.ToolsListSeen,
		ParkedToolCalled:         events.ParkedToolCalled,
		BackgroundAckSeen:        backgroundAckSeen,
		TimeoutErrorSeen:         timeoutErrorSeen,
		BannerSeen:               bannerSeen,
		CancelNotificationSeen:   events.CancelNotificationSeen,
		StdinEOFSeen:             events.StdinEOFSeen,
		ExitedCleanlyAfterBanner: exitedCleanly,
		TimedOut:                 !completedBeforeExit,
		AuthOrNetworkError:       strPtr(DetectAuthOrNetworkError(screen)),
	}
	return ClassifyStdioBackgroundHints(obs), nil
}

func minTime(a, b time.Time) time.Time {
	if a.Before(b) {
		return a
	}
	return b
}
