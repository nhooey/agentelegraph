package workarounds

import (
	"strings"
	"time"

	"github.com/nhooey/agentelegraph/internal/core/display"
)

// TrustPromptConfirmSettleDelay is the settle delay after pressing Enter on agy's
// interactive project-trust prompt.
const TrustPromptConfirmSettleDelay = 400 * time.Millisecond

// StripANSI removes ANSI escape sequences and carriage returns from captured terminal text.
func StripANSI(raw string) string {
	return strings.ReplaceAll(display.StripANSI(raw), "\r", "")
}

// DetectExitBanner reports whether screenText contains agy's /exit resume banner.
func DetectExitBanner(screenText string) bool {
	return strings.Contains(StripANSI(screenText), AgyExitBanner)
}

// DetectAuthOrNetworkError classifies external OAuth, network, or quota failures in captured output.
func DetectAuthOrNetworkError(screenText string) string {
	lower := strings.ToLower(StripANSI(screenText))
	patterns := []struct {
		label   string
		needles []string
	}{
		{
			label:   "oauth-login-required",
			needles: []string{"sign in", "log in", "authenticate", "oauth", "accounts.google"},
		},
		{
			label:   "network-or-tls-error",
			needles: []string{"econnrefused", "enotfound", "etimedout", "getaddrinfo", "fetch failed", "network error"},
		},
		{
			label:   "quota-or-rate-limit",
			needles: []string{"rate limit", "quota exceeded", "resource_exhausted"},
		},
	}
	for _, p := range patterns {
		for _, needle := range p.needles {
			if strings.Contains(lower, needle) {
				return p.label
			}
		}
	}
	return ""
}

// DetectToolMissingResponse reports whether screenText indicates canary_ping was unavailable on turn 1.
func DetectToolMissingResponse(screenText string) bool {
	cleaned := StripANSI(screenText)
	if strings.Contains(cleaned, "CANARY_TOOL_MISSING") {
		return true
	}
	lower := strings.ToLower(cleaned)
	mentionsMissing := false
	for _, needle := range []string{
		"not available",
		"unavailable",
		"cannot find",
		"don't have",
		"do not have",
		"no mcp tool",
	} {
		if strings.Contains(lower, needle) {
			mentionsMissing = true
			break
		}
	}
	return mentionsMissing && (strings.Contains(lower, CanaryPingTool) || strings.Contains(lower, "mcp"))
}

// DetectProtobufPanicOrHookError reports whether screenText contains a protobuf scrubbing panic or hook error.
func DetectProtobufPanicOrHookError(screenText string) bool {
	lower := strings.ToLower(StripANSI(screenText))
	for _, needle := range []string{
		"panic:",
		"panicked:",
		"panicked at",
		"cannot convert string to message",
		"scrubinternalfields",
		"protobuf",
		"protojson",
		"scrubbing",
		"runtime error:",
		"failed to execute hook",
		"hook error",
		"internal error",
	} {
		if strings.Contains(lower, needle) {
			return true
		}
	}
	return false
}

// DetectToolTimeoutError reports whether screenText shows an MCP tool timeout error.
func DetectToolTimeoutError(screenText string) bool {
	lower := strings.ToLower(StripANSI(screenText))
	for _, needle := range []string{
		"tool call timed out",
		"request timed out",
		"mcp error -32001",
		"deadline exceeded",
		"context deadline exceeded",
	} {
		if strings.Contains(lower, needle) {
			return true
		}
	}
	return false
}

// DetectSidecarCLIHelp reports whether agy --help documents sidecar support.
func DetectSidecarCLIHelp(helpText string) bool {
	return strings.Contains(strings.ToLower(helpText), "sidecar")
}

// DetectAgentapiSendMessageHelp reports whether agentapi help documents send-message.
func DetectAgentapiSendMessageHelp(helpText string) bool {
	return strings.Contains(strings.ToLower(helpText), "send-message")
}

// ClassifyHostSurface determines the Antigravity host surface from probe observations.
func ClassifyHostSurface(agyHelpInspected, agentapiOnPath, agentapiSendMessageSupported bool) AntigravityHostSurface {
	if agentapiOnPath && agentapiSendMessageSupported {
		return HostSurfaceAntigravityApp
	}
	if agyHelpInspected {
		return HostSurfaceAgyCLI
	}
	return HostSurfaceUnknown
}

// DetectProjectTrustPrompt reports whether terminal output shows agy's project-trust prompt.
func DetectProjectTrustPrompt(screenText string) bool {
	return strings.Contains(strings.ToLower(StripANSI(screenText)), "trust the contents of this project")
}

// ProjectTrustPromptState tracks one-shot auto-confirmation of agy's project-trust prompt.
type ProjectTrustPromptState int

const (
	TrustPromptPending ProjectTrustPromptState = iota
	TrustPromptConfirmed
)

// ProjectTrustPromptAction is the edge action produced by ProjectTrustPromptState.Step.
type ProjectTrustPromptAction int

const (
	TrustPromptNoOp ProjectTrustPromptAction = iota
	TrustPromptConfirmWithEnter
)

// Step evaluates screenText and returns the next state and edge action.
func (s ProjectTrustPromptState) Step(screenText string) (ProjectTrustPromptState, ProjectTrustPromptAction) {
	if s == TrustPromptPending && DetectProjectTrustPrompt(screenText) {
		return TrustPromptConfirmed, TrustPromptConfirmWithEnter
	}
	return s, TrustPromptNoOp
}

// TrustPromptPane abstracts reading pane output and pressing Enter for unit tests.
type TrustPromptPane interface {
	CapturePane(target string) string
	SendEnter(target string)
}

// ApplyProjectTrustPromptScreen evaluates an already-captured screen and sends Enter once if needed.
func ApplyProjectTrustPromptScreen(
	state ProjectTrustPromptState,
	pane TrustPromptPane,
	target string,
	screenText string,
) (ProjectTrustPromptState, bool) {
	next, action := state.Step(screenText)
	if action == TrustPromptConfirmWithEnter {
		pane.SendEnter(target)
		return next, true
	}
	return next, false
}

// PollProjectTrustPromptPane captures pane only while Pending and sends Enter once visible.
func PollProjectTrustPromptPane(
	state ProjectTrustPromptState,
	pane TrustPromptPane,
	target string,
) (ProjectTrustPromptState, bool) {
	if state == TrustPromptConfirmed {
		return TrustPromptConfirmed, false
	}
	return ApplyProjectTrustPromptScreen(state, pane, target, pane.CapturePane(target))
}
