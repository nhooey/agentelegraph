use std::process::ExitCode;

use serde::Serialize;
use serde_json::Value;

use crate::cli::{ProbeKind, ProbeSpec};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ProbeStatus {
    StillBroken,
    Fixed,
    Inconclusive,
}

impl ProbeStatus {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::StillBroken => "still-broken",
            Self::Fixed => "fixed",
            Self::Inconclusive => "inconclusive",
        }
    }
}

/// Read-only JSON telemetry view serialized under `ProbeResult::signals`
/// for the `exit-hang` probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ExitHangObservation {
    pub(crate) parked_tool_called: bool,
    pub(crate) banner_seen: bool,
    pub(crate) cancel_notification_seen: bool,
    pub(crate) delete_mcp_seen: bool,
    pub(crate) stream_closed_by_client: bool,
    pub(crate) exited_cleanly_after_banner: bool,
    pub(crate) timed_out: bool,
    pub(crate) auth_or_network_error: Option<&'static str>,
}

/// Read-only JSON telemetry view serialized under `ProbeResult::signals`
/// for the `turn1-mcp-race` probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Turn1RaceObservation {
    pub(crate) tools_list_requested: bool,
    pub(crate) tools_list_delay_ms: u64,
    pub(crate) probe_tool_called_on_turn1: bool,
    pub(crate) turn1_completed: bool,
    pub(crate) tool_missing_reported: bool,
    pub(crate) timed_out: bool,
    pub(crate) auth_or_network_error: Option<&'static str>,
}

/// Read-only JSON telemetry view serialized under `ProbeResult::signals`
/// for the `hook-conversation-service-env` probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct HookConversationServiceEnvObservation {
    pub(crate) session_start_fired: bool,
    pub(crate) has_ls_address: bool,
    pub(crate) has_csrf_token: bool,
    pub(crate) has_conversation_id: bool,
    pub(crate) timed_out: bool,
    pub(crate) auth_or_network_error: Option<&'static str>,
}

/// Read-only JSON telemetry view serialized under `ProbeResult::signals`
/// for the `pre-tool-use-overwrite` probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct PreToolUseOverwriteObservation {
    pub(crate) pre_tool_use_fired: bool,
    pub(crate) tool_called: bool,
    pub(crate) observed_token: Option<String>,
    pub(crate) overwrite_applied: bool,
    pub(crate) timed_out: bool,
    pub(crate) auth_or_network_error: Option<&'static str>,
}

/// Read-only JSON telemetry view serialized under `ProbeResult::signals`
/// for the `hook-user-markdown` probe (plain `metadata.user_markdown` without `terminate`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct HookUserMarkdownObservation {
    pub(crate) hook_fired: bool,
    pub(crate) user_markdown_rendered: bool,
    pub(crate) turn_completed: bool,
    pub(crate) panic_or_error_seen: bool,
    pub(crate) timed_out: bool,
    pub(crate) auth_or_network_error: Option<&'static str>,
}

/// Read-only JSON telemetry view serialized under `ProbeResult::signals`
/// for the `pre-invocation-terminate-user-markdown` probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct PreInvocationTerminateUserMarkdownObservation {
    pub(crate) pre_invocation_fired: bool,
    pub(crate) user_markdown_rendered: bool,
    pub(crate) llm_fallback_executed: bool,
    pub(crate) panic_or_error_seen: bool,
    pub(crate) timed_out: bool,
    pub(crate) auth_or_network_error: Option<&'static str>,
}

/// Read-only JSON telemetry view serialized under `ProbeResult::signals`
/// for the `mcp-push-channel-capability` probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct McpPushChannelCapabilityObservation {
    pub(crate) initialize_seen: bool,
    pub(crate) advertised_push_capability: Option<String>,
    pub(crate) sse_connected: bool,
    pub(crate) notification_emitted: bool,
    pub(crate) idle_session_woke: bool,
    pub(crate) timed_out: bool,
    pub(crate) auth_or_network_error: Option<&'static str>,
}

/// Documented Antigravity host runtime surface distinguished by the
/// `sidecar-agentapi-availability` probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum AntigravityHostSurface {
    AgyCli,
    AntigravityApp,
    Unknown,
}

/// Read-only JSON telemetry view serialized under `ProbeResult::signals`
/// for the `sidecar-agentapi-availability` probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct SidecarAgentapiAvailabilityObservation {
    pub(crate) host_surface: AntigravityHostSurface,
    pub(crate) agy_help_inspected: bool,
    pub(crate) sidecar_cli_supported: bool,
    pub(crate) agentapi_on_path: bool,
    pub(crate) agentapi_send_message_supported: bool,
    pub(crate) throwaway_sidecar_manifest_valid: bool,
}

/// Read-only JSON telemetry view serialized under `ProbeResult::signals`
/// for the `stdio-background-hints` probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct StdioBackgroundHintsObservation {
    pub(crate) initialize_seen: bool,
    pub(crate) tools_list_seen: bool,
    pub(crate) parked_tool_called: bool,
    pub(crate) background_ack_seen: bool,
    pub(crate) timeout_error_seen: bool,
    pub(crate) banner_seen: bool,
    pub(crate) cancel_notification_seen: bool,
    pub(crate) stdin_eof_seen: bool,
    pub(crate) exited_cleanly_after_banner: bool,
    pub(crate) timed_out: bool,
    pub(crate) auth_or_network_error: Option<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ProbeResult {
    pub(crate) check: &'static str,
    pub(crate) status: ProbeStatus,
    pub(crate) reason: String,
    pub(crate) pr_ref: &'static str,
    pub(crate) workaround_files: &'static [&'static str],
    pub(crate) workaround_symbols: &'static [&'static str],
    pub(crate) retirement_guidance: &'static str,
    pub(crate) signals: Value,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct RetireableWorkaround {
    pub(crate) check: &'static str,
    pub(crate) pr_ref: &'static str,
    pub(crate) workaround_files: &'static [&'static str],
    pub(crate) workaround_symbols: &'static [&'static str],
    pub(crate) retirement_guidance: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct DryRunReport {
    pub(crate) dry_run: bool,
    pub(crate) status: &'static str,
    pub(crate) exit_code: u8,
    pub(crate) agy_bin: String,
    pub(crate) agy_version: String,
    pub(crate) timeout_seconds: u64,
    pub(crate) planned_probes: Vec<ProbeSpec>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct FinalReport {
    pub(crate) status: ProbeStatus,
    pub(crate) exit_code: u8,
    pub(crate) agy_bin: String,
    pub(crate) agy_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<String>,
    pub(crate) checks: Vec<ProbeResult>,
    pub(crate) retireable_workarounds: Vec<RetireableWorkaround>,
}

pub(crate) fn make_probe_result(
    spec: ProbeSpec,
    status: ProbeStatus,
    reason: String,
    signals: Value,
) -> ProbeResult {
    ProbeResult {
        check: spec.name,
        status,
        reason,
        pr_ref: spec.pr_ref,
        workaround_files: spec.workaround_files,
        workaround_symbols: spec.workaround_symbols,
        retirement_guidance: spec.retirement_guidance,
        signals,
    }
}

pub(crate) fn aggregate_verdict(results: &[ProbeResult]) -> (ProbeStatus, u8) {
    if results.is_empty() {
        return (ProbeStatus::Inconclusive, 2);
    }
    if results.iter().any(|r| r.status == ProbeStatus::Fixed) {
        return (ProbeStatus::Fixed, 1);
    }
    if results.iter().all(|r| r.status == ProbeStatus::StillBroken) {
        return (ProbeStatus::StillBroken, 0);
    }
    (ProbeStatus::Inconclusive, 2)
}

pub(crate) fn build_dry_run_report(
    checks: &[ProbeKind],
    agy_bin: String,
    agy_version: String,
    timeout_seconds: u64,
) -> DryRunReport {
    DryRunReport {
        dry_run: true,
        status: "dry-run",
        exit_code: 0,
        agy_bin,
        agy_version,
        timeout_seconds,
        planned_probes: checks.iter().copied().map(ProbeKind::spec).collect(),
    }
}

pub(crate) fn build_final_report(
    agy_bin: String,
    agy_version: String,
    results: Vec<ProbeResult>,
) -> FinalReport {
    let (status, exit_code) = aggregate_verdict(&results);
    let retireable_workarounds = results
        .iter()
        .filter(|r| r.status == ProbeStatus::Fixed)
        .map(|r| RetireableWorkaround {
            check: r.check,
            pr_ref: r.pr_ref,
            workaround_files: r.workaround_files,
            workaround_symbols: r.workaround_symbols,
            retirement_guidance: r.retirement_guidance,
        })
        .collect();
    FinalReport {
        status,
        exit_code,
        agy_bin,
        agy_version,
        reason: None,
        checks: results,
        retireable_workarounds,
    }
}

pub(crate) fn format_dry_run_human(report: &DryRunReport) -> String {
    let header = format!(
        "dry-run: agy={} ({}), timeout={}s",
        report.agy_bin, report.agy_version, report.timeout_seconds
    );
    let lines: Vec<String> = std::iter::once(header)
        .chain(report.planned_probes.iter().map(|probe| {
            format!(
                "  - {} ({}): {} [files: {}]",
                probe.name,
                probe.pr_ref,
                probe.summary,
                probe.workaround_files.join(", ")
            )
        }))
        .collect();
    format!("{}\n", lines.join("\n"))
}

pub(crate) fn format_final_human(report: &FinalReport) -> String {
    let header = format!(
        "{} (exit {}) agy={} version={}",
        report.status.as_str(),
        report.exit_code,
        report.agy_bin,
        report.agy_version
    );
    let reason_line = report
        .reason
        .as_ref()
        .map(|reason| format!("  reason: {reason}"));
    let check_lines = report.checks.iter().map(|check| {
        format!(
            "  [{}] {} ({}): {}",
            check.status.as_str(),
            check.check,
            check.pr_ref,
            check.reason
        )
    });
    let retire_lines: Vec<String> = if report.retireable_workarounds.is_empty() {
        Vec::new()
    } else {
        std::iter::once("retireable workarounds:".to_owned())
            .chain(report.retireable_workarounds.iter().map(|item| {
                format!(
                    "  - {} ({}): {}",
                    item.check, item.pr_ref, item.retirement_guidance
                )
            }))
            .collect()
    };

    let lines: Vec<String> = std::iter::once(header)
        .chain(reason_line)
        .chain(check_lines)
        .chain(retire_lines)
        .collect();
    format!("{}\n", lines.join("\n"))
}

pub(crate) fn emit_inconclusive(
    agy_bin: String,
    agy_version: String,
    reason: String,
    as_json: bool,
) -> ExitCode {
    let report = FinalReport {
        status: ProbeStatus::Inconclusive,
        exit_code: 2,
        agy_bin,
        agy_version,
        reason: Some(reason),
        checks: Vec::new(),
        retireable_workarounds: Vec::new(),
    };
    if as_json {
        if let Ok(serialized) = serde_json::to_string_pretty(&report) {
            println!("{serialized}");
        }
    } else {
        print!("{}", format_final_human(&report));
    }
    ExitCode::from(2)
}
