#![forbid(unsafe_code)]

mod cli;
mod mock_server;
mod probes;
mod report;
mod runtime;
mod trust_prompt;

use std::process::ExitCode;

use clap::Parser;

use crate::cli::{Cli, ProbeKind, expand_checks};
use crate::mock_server::run_internal_stdio_mock_server;
use crate::probes::{
    run_exit_hang_probe, run_hook_conversation_service_env_probe, run_hook_user_markdown_probe,
    run_mcp_push_channel_capability_probe, run_pre_invocation_terminate_user_markdown_probe,
    run_pre_tool_use_overwrite_probe, run_sidecar_agentapi_availability_probe,
    run_stdio_background_hints_probe, run_turn1_mcp_race_probe,
};
use crate::report::{
    build_dry_run_report, build_final_report, emit_inconclusive, format_dry_run_human,
    format_final_human,
};
use crate::runtime::{binary_on_path, is_executable, read_agy_version, resolve_bare_agy_bin};

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    if cli.internal_stdio_mock_server {
        return run_internal_stdio_mock_server(cli.stdio_log_file.as_deref());
    }
    let checks = expand_checks(cli.check);
    let resolved_agy = resolve_bare_agy_bin(cli.agy_bin.as_deref());
    let agy_version = read_agy_version(resolved_agy.as_deref());
    let agy_bin_display = resolved_agy
        .as_ref()
        .map_or_else(|| "not-found".to_owned(), |p| p.display().to_string());

    if cli.dry_run {
        let report =
            build_dry_run_report(&checks, agy_bin_display, agy_version, cli.timeout_seconds);
        if cli.json {
            if let Ok(serialized) = serde_json::to_string_pretty(&report) {
                println!("{serialized}");
            }
        } else {
            print!("{}", format_dry_run_human(&report));
        }
        return ExitCode::SUCCESS;
    }

    let Some(agy_path) = resolved_agy.filter(|p| is_executable(p)) else {
        return emit_inconclusive(
            agy_bin_display,
            agy_version,
            "bare agy binary not found (pass --agy-bin <path>)".to_owned(),
            cli.json,
        );
    };

    if checks.iter().any(|probe| probe.requires_tmux()) && !binary_on_path("tmux") {
        return emit_inconclusive(
            agy_bin_display,
            agy_version,
            "tmux executable not found on PATH".to_owned(),
            cli.json,
        );
    }

    let mut results = Vec::with_capacity(checks.len());
    for probe in checks {
        let probe_res = match probe {
            ProbeKind::ExitHang => run_exit_hang_probe(&agy_path, cli.timeout_seconds).await,
            ProbeKind::Turn1McpRace => {
                run_turn1_mcp_race_probe(&agy_path, cli.timeout_seconds).await
            }
            ProbeKind::HookConversationServiceEnv => {
                run_hook_conversation_service_env_probe(&agy_path, cli.timeout_seconds).await
            }
            ProbeKind::PreToolUseOverwrite => {
                run_pre_tool_use_overwrite_probe(&agy_path, cli.timeout_seconds).await
            }
            ProbeKind::HookUserMarkdown => {
                run_hook_user_markdown_probe(&agy_path, cli.timeout_seconds).await
            }
            ProbeKind::PreInvocationTerminateUserMarkdown => {
                run_pre_invocation_terminate_user_markdown_probe(&agy_path, cli.timeout_seconds)
                    .await
            }
            ProbeKind::McpPushChannelCapability => {
                run_mcp_push_channel_capability_probe(&agy_path, cli.timeout_seconds).await
            }
            ProbeKind::SidecarAgentapiAvailability => {
                run_sidecar_agentapi_availability_probe(&agy_path)
            }
            ProbeKind::StdioBackgroundHints => {
                run_stdio_background_hints_probe(&agy_path, cli.timeout_seconds).await
            }
        };
        match probe_res {
            Ok(result) => results.push(result),
            Err(err) => {
                return emit_inconclusive(agy_bin_display, agy_version, err, cli.json);
            }
        }
    }

    let report = build_final_report(agy_bin_display, agy_version, results);
    if cli.json {
        if let Ok(serialized) = serde_json::to_string_pretty(&report) {
            println!("{serialized}");
        }
    } else {
        print!("{}", format_final_human(&report));
    }
    ExitCode::from(report.exit_code)
}
