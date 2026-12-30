package workarounds

import (
	"fmt"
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
