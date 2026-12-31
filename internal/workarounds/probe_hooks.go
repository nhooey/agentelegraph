package workarounds

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"time"
)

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
