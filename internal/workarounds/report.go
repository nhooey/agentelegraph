package workarounds

import (
	"fmt"
	"strings"
)

// ProbeStatus classifies a single probe or aggregated canary verdict.
type ProbeStatus string

const (
	StatusStillBroken  ProbeStatus = "still-broken"
	StatusFixed        ProbeStatus = "fixed"
	StatusInconclusive ProbeStatus = "inconclusive"
)

// AntigravityHostSurface distinguishes agy CLI vs Antigravity App host runtimes.
type AntigravityHostSurface string

const (
	HostSurfaceAgyCLI         AntigravityHostSurface = "agy-cli"
	HostSurfaceAntigravityApp AntigravityHostSurface = "antigravity-app"
	HostSurfaceUnknown        AntigravityHostSurface = "unknown"
)

// ExitHangObservation is the JSON telemetry view for the `exit-hang` probe.
type ExitHangObservation struct {
	ParkedToolCalled         bool    `json:"parked_tool_called"`
	BannerSeen               bool    `json:"banner_seen"`
	CancelNotificationSeen   bool    `json:"cancel_notification_seen"`
	DeleteMCPSeen            bool    `json:"delete_mcp_seen"`
	StreamClosedByClient     bool    `json:"stream_closed_by_client"`
	ExitedCleanlyAfterBanner bool    `json:"exited_cleanly_after_banner"`
	TimedOut                 bool    `json:"timed_out"`
	AuthOrNetworkError       *string `json:"auth_or_network_error"`
}

// Turn1RaceObservation is the JSON telemetry view for the `turn1-mcp-race` probe.
type Turn1RaceObservation struct {
	ToolsListRequested   bool    `json:"tools_list_requested"`
	ToolsListDelayMs     uint64  `json:"tools_list_delay_ms"`
	ProbeToolCalledTurn1 bool    `json:"probe_tool_called_on_turn1"`
	Turn1Completed       bool    `json:"turn1_completed"`
	ToolMissingReported  bool    `json:"tool_missing_reported"`
	TimedOut             bool    `json:"timed_out"`
	AuthOrNetworkError   *string `json:"auth_or_network_error"`
}

// HookConversationServiceEnvObservation is the JSON telemetry view for `hook-conversation-service-env`.
type HookConversationServiceEnvObservation struct {
	SessionStartFired  bool    `json:"session_start_fired"`
	HasLSAddress       bool    `json:"has_ls_address"`
	HasCSRFToken       bool    `json:"has_csrf_token"`
	HasConversationID  bool    `json:"has_conversation_id"`
	TimedOut           bool    `json:"timed_out"`
	AuthOrNetworkError *string `json:"auth_or_network_error"`
}

// PreToolUseOverwriteObservation is the JSON telemetry view for `pre-tool-use-overwrite`.
type PreToolUseOverwriteObservation struct {
	PreToolUseFired    bool    `json:"pre_tool_use_fired"`
	ToolCalled         bool    `json:"tool_called"`
	ObservedToken      *string `json:"observed_token"`
	OverwriteApplied   bool    `json:"overwrite_applied"`
	TimedOut           bool    `json:"timed_out"`
	AuthOrNetworkError *string `json:"auth_or_network_error"`
}

// HookUserMarkdownObservation is the JSON telemetry view for `hook-user-markdown`.
type HookUserMarkdownObservation struct {
	HookFired            bool    `json:"hook_fired"`
	UserMarkdownRendered bool    `json:"user_markdown_rendered"`
	TurnCompleted        bool    `json:"turn_completed"`
	PanicOrErrorSeen     bool    `json:"panic_or_error_seen"`
	TimedOut             bool    `json:"timed_out"`
	AuthOrNetworkError   *string `json:"auth_or_network_error"`
}

// PreInvocationTerminateUserMarkdownObservation is the JSON telemetry view for `pre-invocation-terminate-user-markdown`.
type PreInvocationTerminateUserMarkdownObservation struct {
	PreInvocationFired   bool    `json:"pre_invocation_fired"`
	UserMarkdownRendered bool    `json:"user_markdown_rendered"`
	LLMFallbackExecuted  bool    `json:"llm_fallback_executed"`
	PanicOrErrorSeen     bool    `json:"panic_or_error_seen"`
	TimedOut             bool    `json:"timed_out"`
	AuthOrNetworkError   *string `json:"auth_or_network_error"`
}

// MCPPushChannelCapabilityObservation is the JSON telemetry view for `mcp-push-channel-capability`.
type MCPPushChannelCapabilityObservation struct {
	InitializeSeen           bool    `json:"initialize_seen"`
	AdvertisedPushCapability *string `json:"advertised_push_capability"`
	SSEConnected             bool    `json:"sse_connected"`
	NotificationEmitted      bool    `json:"notification_emitted"`
	IdleSessionWoke          bool    `json:"idle_session_woke"`
	TimedOut                 bool    `json:"timed_out"`
	AuthOrNetworkError       *string `json:"auth_or_network_error"`
}

// SidecarAgentapiAvailabilityObservation is the JSON telemetry view for `sidecar-agentapi-availability`.
type SidecarAgentapiAvailabilityObservation struct {
	HostSurface                   AntigravityHostSurface `json:"host_surface"`
	AgyHelpInspected              bool                   `json:"agy_help_inspected"`
	SidecarCLISupported           bool                   `json:"sidecar_cli_supported"`
	AgentapiOnPath                bool                   `json:"agentapi_on_path"`
	AgentapiSendMessageSupported  bool                   `json:"agentapi_send_message_supported"`
	ThrowawaySidecarManifestValid bool                   `json:"throwaway_sidecar_manifest_valid"`
}

// StdioBackgroundHintsObservation is the JSON telemetry view for `stdio-background-hints`.
type StdioBackgroundHintsObservation struct {
	InitializeSeen           bool    `json:"initialize_seen"`
	ToolsListSeen            bool    `json:"tools_list_seen"`
	ParkedToolCalled         bool    `json:"parked_tool_called"`
	BackgroundAckSeen        bool    `json:"background_ack_seen"`
	TimeoutErrorSeen         bool    `json:"timeout_error_seen"`
	BannerSeen               bool    `json:"banner_seen"`
	CancelNotificationSeen   bool    `json:"cancel_notification_seen"`
	StdinEOFSeen             bool    `json:"stdin_eof_seen"`
	ExitedCleanlyAfterBanner bool    `json:"exited_cleanly_after_banner"`
	TimedOut                 bool    `json:"timed_out"`
	AuthOrNetworkError       *string `json:"auth_or_network_error"`
}

// ProbeResult is the JSON-serializable outcome of one canary probe.
type ProbeResult struct {
	Check              string      `json:"check"`
	Status             ProbeStatus `json:"status"`
	Reason             string      `json:"reason"`
	PRRef              string      `json:"pr_ref"`
	WorkaroundFiles    []string    `json:"workaround_files"`
	WorkaroundSymbols  []string    `json:"workaround_symbols"`
	RetirementGuidance string      `json:"retirement_guidance"`
	Signals            any         `json:"signals"`
}

// RetireableWorkaround identifies a workaround whose upstream canary returned `fixed`.
type RetireableWorkaround struct {
	Check              string   `json:"check"`
	PRRef              string   `json:"pr_ref"`
	WorkaroundFiles    []string `json:"workaround_files"`
	WorkaroundSymbols  []string `json:"workaround_symbols"`
	RetirementGuidance string   `json:"retirement_guidance"`
}

// DryRunReport is the JSON output emitted by `check-agy-workarounds --dry-run --json`.
type DryRunReport struct {
	DryRun         bool        `json:"dry_run"`
	Status         string      `json:"status"`
	ExitCode       int         `json:"exit_code"`
	AgyBin         string      `json:"agy_bin"`
	AgyVersion     string      `json:"agy_version"`
	TimeoutSeconds uint64      `json:"timeout_seconds"`
	PlannedProbes  []ProbeSpec `json:"planned_probes"`
}

// FinalReport is the JSON output emitted by `check-agy-workarounds --json`.
type FinalReport struct {
	Status                ProbeStatus            `json:"status"`
	ExitCode              int                    `json:"exit_code"`
	AgyBin                string                 `json:"agy_bin"`
	AgyVersion            string                 `json:"agy_version"`
	Reason                string                 `json:"reason,omitempty"`
	Checks                []ProbeResult          `json:"checks"`
	RetireableWorkarounds []RetireableWorkaround `json:"retireable_workarounds"`
}

// MakeProbeResult constructs a ProbeResult from a ProbeSpec and classification outcome.
func MakeProbeResult(spec ProbeSpec, status ProbeStatus, reason string, signals any) ProbeResult {
	return ProbeResult{
		Check:              spec.Name,
		Status:             status,
		Reason:             reason,
		PRRef:              spec.PRRef,
		WorkaroundFiles:    spec.WorkaroundFiles,
		WorkaroundSymbols:  spec.WorkaroundSymbols,
		RetirementGuidance: spec.RetirementGuidance,
		Signals:            signals,
	}
}

// AggregateVerdict computes the overall canary status and 3-state exit code:
// 0 = still-broken, 1 = fixed, 2 = inconclusive.
func AggregateVerdict(results []ProbeResult) (ProbeStatus, int) {
	if len(results) == 0 {
		return StatusInconclusive, 2
	}
	for _, r := range results {
		if r.Status == StatusFixed {
			return StatusFixed, 1
		}
	}
	allBroken := true
	for _, r := range results {
		if r.Status != StatusStillBroken {
			allBroken = false
			break
		}
	}
	if allBroken {
		return StatusStillBroken, 0
	}
	return StatusInconclusive, 2
}

// BuildDryRunReport constructs the dry-run plan report for the selected checks.
func BuildDryRunReport(checks []ProbeKind, agyBin, agyVersion string, timeoutSeconds uint64) DryRunReport {
	planned := make([]ProbeSpec, len(checks))
	for i, c := range checks {
		planned[i] = c.Spec()
	}
	return DryRunReport{
		DryRun:         true,
		Status:         "dry-run",
		ExitCode:       0,
		AgyBin:         agyBin,
		AgyVersion:     agyVersion,
		TimeoutSeconds: timeoutSeconds,
		PlannedProbes:  planned,
	}
}

// BuildFinalReport aggregates probe results into a FinalReport with exact 3-state exit code.
func BuildFinalReport(agyBin, agyVersion string, results []ProbeResult) FinalReport {
	status, exitCode := AggregateVerdict(results)
	retireable := make([]RetireableWorkaround, 0)
	for _, r := range results {
		if r.Status == StatusFixed {
			retireable = append(retireable, RetireableWorkaround{
				Check:              r.Check,
				PRRef:              r.PRRef,
				WorkaroundFiles:    r.WorkaroundFiles,
				WorkaroundSymbols:  r.WorkaroundSymbols,
				RetirementGuidance: r.RetirementGuidance,
			})
		}
	}
	if results == nil {
		results = []ProbeResult{}
	}
	return FinalReport{
		Status:                status,
		ExitCode:              exitCode,
		AgyBin:                agyBin,
		AgyVersion:            agyVersion,
		Checks:                results,
		RetireableWorkarounds: retireable,
	}
}

// BuildInconclusiveReport constructs a FinalReport for an inconclusive preflight/runtime error.
func BuildInconclusiveReport(agyBin, agyVersion, reason string) FinalReport {
	return FinalReport{
		Status:                StatusInconclusive,
		ExitCode:              2,
		AgyBin:                agyBin,
		AgyVersion:            agyVersion,
		Reason:                reason,
		Checks:                []ProbeResult{},
		RetireableWorkarounds: []RetireableWorkaround{},
	}
}

// FormatDryRunHuman renders a human-readable dry-run plan.
func FormatDryRunHuman(report DryRunReport) string {
	var b strings.Builder
	fmt.Fprintf(&b, "dry-run: agy=%s (%s), timeout=%ds\n", report.AgyBin, report.AgyVersion, report.TimeoutSeconds)
	for _, probe := range report.PlannedProbes {
		fmt.Fprintf(&b, "  - %s (%s): %s [files: %s]\n",
			probe.Name,
			probe.PRRef,
			probe.Summary,
			strings.Join(probe.WorkaroundFiles, ", "),
		)
	}
	return b.String()
}

// FormatFinalHuman renders a human-readable canary verdict report.
func FormatFinalHuman(report FinalReport) string {
	var b strings.Builder
	fmt.Fprintf(&b, "%s (exit %d) agy=%s version=%s\n",
		report.Status, report.ExitCode, report.AgyBin, report.AgyVersion)
	if report.Reason != "" {
		fmt.Fprintf(&b, "  reason: %s\n", report.Reason)
	}
	for _, check := range report.Checks {
		fmt.Fprintf(&b, "  [%s] %s (%s): %s\n", check.Status, check.Check, check.PRRef, check.Reason)
	}
	if len(report.RetireableWorkarounds) > 0 {
		b.WriteString("retireable workarounds:\n")
		for _, item := range report.RetireableWorkarounds {
			fmt.Fprintf(&b, "  - %s (%s): %s\n", item.Check, item.PRRef, item.RetirementGuidance)
		}
	}
	return b.String()
}

func strPtr(s string) *string {
	if s == "" {
		return nil
	}
	return &s
}
