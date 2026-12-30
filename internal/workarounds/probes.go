package workarounds

import (
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"strings"
	"time"
)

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
