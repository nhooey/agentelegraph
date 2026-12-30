package workarounds

import (
	"fmt"
	"strings"
)

const (
	AgyExitBanner                        = "Resume with -c (or command below):"
	CanaryParkTool                       = "canary_park"
	CanaryPingTool                       = "canary_ping"
	CanaryMutatedToken                   = "mutated-by-hook"
	CanaryUserMarkdownMarker             = "CANARY_PRE_INVOCATION_USER_MARKDOWN"
	CanaryPlainUserMarkdownMarker        = "CANARY_HOOK_USER_MARKDOWN"
	CanaryLLMFallbackMarker              = "CANARY_LLM_FALLBACK_EXECUTED"
	CanaryPushNotificationMethod         = "notifications/agentelegraph/canary_push"
	CanaryPushNotificationMarker         = "CANARY_MCP_PUSH_RECEIVED"
	CanaryPushSetupToken                 = "push-setup"
	CanaryStdioBgAckMarker               = "CANARY_STDIO_BG_ACK"
	MCPProtocolVersion                   = "2025-03-26"
	Turn1ToolsListDelayMs         uint64 = 1500
)

// ProbeKind identifies one of the 9 upstream Antigravity CLI retirement probes.
type ProbeKind string

const (
	ProbeExitHang                           ProbeKind = "exit-hang"
	ProbeTurn1MCPRace                       ProbeKind = "turn1-mcp-race"
	ProbeHookConversationServiceEnv         ProbeKind = "hook-conversation-service-env"
	ProbePreToolUseOverwrite                ProbeKind = "pre-tool-use-overwrite"
	ProbeHookUserMarkdown                   ProbeKind = "hook-user-markdown"
	ProbePreInvocationTerminateUserMarkdown ProbeKind = "pre-invocation-terminate-user-markdown"
	ProbeMCPPushChannelCapability           ProbeKind = "mcp-push-channel-capability"
	ProbeSidecarAgentapiAvailability        ProbeKind = "sidecar-agentapi-availability"
	ProbeStdioBackgroundHints               ProbeKind = "stdio-background-hints"
)

// AllProbes lists all 9 probes in canonical execution order.
var AllProbes = []ProbeKind{
	ProbeExitHang,
	ProbeTurn1MCPRace,
	ProbeHookConversationServiceEnv,
	ProbePreToolUseOverwrite,
	ProbeHookUserMarkdown,
	ProbePreInvocationTerminateUserMarkdown,
	ProbeMCPPushChannelCapability,
	ProbeSidecarAgentapiAvailability,
	ProbeStdioBackgroundHints,
}

// ProbeSpec holds declarative metadata for a single workaround retirement probe.
type ProbeSpec struct {
	Name               string   `json:"name"`
	Summary            string   `json:"summary"`
	PRRef              string   `json:"pr_ref"`
	WorkaroundFiles    []string `json:"workaround_files"`
	WorkaroundSymbols  []string `json:"workaround_symbols"`
	RetirementGuidance string   `json:"retirement_guidance"`
}

var probeSpecs = map[ProbeKind]ProbeSpec{
	ProbeExitHang: {
		Name:    "exit-hang",
		Summary: "Verify whether bare agy cancels parked background MCP tools on /exit instead of hanging.",
		PRRef:   "PR #49",
		WorkaroundFiles: []string{
			"internal/launch/exit_banner.go",
			"internal/launch/pty.go",
		},
		WorkaroundSymbols:  []string{"ExitBannerWatcher"},
		RetirementGuidance: "Remove ExitBannerWatcher and its PTY cancel-waiter hook in internal/launch/ (PR #49).",
	},
	ProbeTurn1MCPRace: {
		Name:    "turn1-mcp-race",
		Summary: "Verify whether bare agy waits for delayed MCP tools/list before executing turn 1 of --prompt-interactive.",
		PRRef:   "PR #50",
		WorkaroundFiles: []string{
			"internal/launch/exit_banner.go",
			"internal/launch/pty.go",
		},
		WorkaroundSymbols:  []string{"PromptReadyWatcher", "post-tools/list PTY injector"},
		RetirementGuidance: "Remove PromptReadyWatcher and the post-tools/list PTY prompt injector in internal/launch/ (PR #50).",
	},
	ProbeHookConversationServiceEnv: {
		Name:    "hook-conversation-service-env",
		Summary: "Verify whether bare agy injects ANTIGRAVITY_LS_ADDRESS and ANTIGRAVITY_CSRF_TOKEN into SessionStart hook subprocesses.",
		PRRef:   "antigravity-session-start",
		WorkaroundFiles: []string{
			"skills/agentelegraph/SKILL.md",
			"internal/hooks/antigravity.go",
		},
		WorkaroundSymbols:  []string{"agentelegraph session-title", "HandleAntigravitySessionStart"},
		RetirementGuidance: "Retire the Turn 1 `agentelegraph session-title` CLI fallback from default Antigravity startup guidance in skills/agentelegraph/SKILL.md.",
	},
	ProbePreToolUseOverwrite: {
		Name:    "pre-tool-use-overwrite",
		Summary: "Verify whether bare agy applies PreToolUse overwrite mutations to MCP tool arguments.",
		PRRef:   "agy-push-and-hook-canaries",
		WorkaroundFiles: []string{
			"internal/hooks/decision.go",
			"internal/hooks/antigravity.go",
		},
		WorkaroundSymbols: []string{
			"Decision.ToAntigravityPreToolUseJSON",
			"EvaluatePreRegisterWithState",
			"FormatResumedSessionStartSystemMessage",
		},
		RetirementGuidance: "Adopt PreToolUse overwrite argument injection in internal/hooks/decision.go and simplify resumed Antigravity SessionStart prose.",
	},
	ProbeHookUserMarkdown: {
		Name:    "hook-user-markdown",
		Summary: "Verify whether bare agy handles plain hook systemMessage.metadata.user_markdown (without terminationBehavior='terminate') without ScrubInternalFields protobuf panics.",
		PRRef:   "optimize-agy-workflows",
		WorkaroundFiles: []string{
			"internal/workarounds/version.go",
			"internal/hooks/antigravity.go",
			"internal/proxy/proxy.go",
			"internal/broker/service.go",
		},
		WorkaroundSymbols: []string{
			"MinSafeUserMarkdownAgyVersion",
			"IsUserMarkdownSafe",
		},
		RetirementGuidance: "Remove the pre-1.5.29 metadata.user_markdown version gate once all supported agy builds render metadata.user_markdown without panicking.",
	},
	ProbePreInvocationTerminateUserMarkdown: {
		Name:    "pre-invocation-terminate-user-markdown",
		Summary: "Verify whether bare agy handles PreInvocation terminationBehavior='terminate' with systemMessage.metadata.user_markdown without protobuf scrubbing panics.",
		PRRef:   "agy-push-and-hook-canaries",
		WorkaroundFiles: []string{
			"internal/hooks/antigravity.go",
		},
		WorkaroundSymbols:  []string{"HandlePromptSubmit", "terminationBehavior"},
		RetirementGuidance: "Enable PreInvocation terminationBehavior='terminate' paired with systemMessage.metadata.user_markdown for zero-turn slash-command handling.",
	},
	ProbeMCPPushChannelCapability: {
		Name:    "mcp-push-channel-capability",
		Summary: "Verify whether bare agy advertises an MCP push-channel client capability or wakes an idle conversation on server-initiated GET /mcp SSE notifications.",
		PRRef:   "agy-push-and-hook-canaries",
		WorkaroundFiles: []string{
			"internal/channels/channels.go",
			"internal/server/mcp.go",
			"plugins/antigravity/mcp_config.json",
		},
		WorkaroundSymbols:  []string{"Registry", "wait"},
		RetirementGuidance: "Implement an Antigravity MCP push driver in internal/channels/ and internal/server/mcp.go and retire background='always' parked wait in plugins/antigravity/mcp_config.json.",
	},
	ProbeSidecarAgentapiAvailability: {
		Name:    "sidecar-agentapi-availability",
		Summary: "Verify whether the installed Antigravity host runtime exposes documented Sidecars (sidecar.json) and agentapi send-message support.",
		PRRef:   "agy-push-and-hook-canaries",
		WorkaroundFiles: []string{
			"internal/channels/channels.go",
			"internal/launch/exit_banner.go",
			"plugins/antigravity/mcp_config.json",
		},
		WorkaroundSymbols:  []string{"ExitBannerWatcher", "agentelegraph push-bridge", "agentapi"},
		RetirementGuidance: "Enable the opt-in Antigravity sidecar agentapi send-message push bridge when running under a host runtime that supports sidecar.json and agentapi.",
	},
	ProbeStdioBackgroundHints: {
		Name:    "stdio-background-hints",
		Summary: "Verify whether bare agy honors eager, background='always', and timeoutSeconds=-1 on command-based stdio mcp_config.json entries and closes stdio stdin cleanly on /exit.",
		PRRef:   "proxy-plugin-wiring-and-canary",
		WorkaroundFiles: []string{
			"plugins/antigravity/mcp_config.json",
			"internal/setup/setup.go",
		},
		WorkaroundSymbols:  []string{"agentelegraph mcp-proxy", "RenderMCPConfig"},
		RetirementGuidance: "Switch plugins/antigravity/mcp_config.json default transport to stdio `agentelegraph mcp-proxy` with eager, background='always', and timeoutSeconds=-1.",
	},
}

// Spec returns the declarative ProbeSpec for p.
func (p ProbeKind) Spec() ProbeSpec {
	return probeSpecs[p]
}

// RequiresTmux reports whether p spawns `agy` inside an isolated tmux session.
func (p ProbeKind) RequiresTmux() bool {
	return p != ProbeSidecarAgentapiAvailability
}

// ExpandChecks parses a `--check` / `--filter` selection into the list of probes to run.
func ExpandChecks(selection string) ([]ProbeKind, error) {
	trimmed := strings.ToLower(strings.TrimSpace(selection))
	if trimmed == "" || trimmed == "all" {
		out := make([]ProbeKind, len(AllProbes))
		copy(out, AllProbes)
		return out, nil
	}
	for _, p := range AllProbes {
		if string(p) == trimmed {
			return []ProbeKind{p}, nil
		}
	}
	names := make([]string, 0, len(AllProbes)+1)
	names = append(names, "all")
	for _, p := range AllProbes {
		names = append(names, string(p))
	}
	return nil, fmt.Errorf("invalid --check value %q (expected one of: %s)", selection, strings.Join(names, ", "))
}
