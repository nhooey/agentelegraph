#![forbid(unsafe_code)]

//! Live multi-vendor integration test harness for `agentelegraph`.
//!
//! Spawns a local `agentelegraph` broker backed by a temporary SQLite database,
//! configures Nix-packaged `claude`, `agy`, `codex`, and `opencode` CLIs against
//! its Streamable HTTP MCP endpoint, runs a ring-relay conversation across all
//! participating agents, verifies every registration and delivered hop in SQLite,
//! and reports per-harness latency benchmarks.

mod prompts;
mod report;
mod runner;
mod telemetry;

use std::path::PathBuf;
use std::process::ExitCode;

use agentelegraph::core::Harness;
use clap::{Parser, ValueEnum};
use tokio::time::Instant;

use crate::report::format_benchmark_tables;
use crate::runner::run_test;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum HarnessArg {
    Claude,
    Agy,
    Codex,
    Grok,
    Opencode,
}

impl From<HarnessArg> for Harness {
    fn from(value: HarnessArg) -> Self {
        match value {
            HarnessArg::Claude => Self::ClaudeCode,
            HarnessArg::Agy => Self::Antigravity,
            HarnessArg::Codex => Self::Codex,
            HarnessArg::Grok => Self::Grok,
            HarnessArg::Opencode => Self::OpenCode,
        }
    }
}

impl std::fmt::Display for HarnessArg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(Harness::from(*self).binary_name())
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "agentelegraph-live-test",
    about = "End-to-end ring-relay integration test using Nix-packaged claude, agy, codex, and opencode CLIs"
)]
pub(crate) struct Cli {
    /// Agents to include in the relay ring (in hop order).
    #[arg(
        long,
        value_delimiter = ',',
        default_values_t = [HarnessArg::Claude, HarnessArg::Agy, HarnessArg::Codex, HarnessArg::Opencode]
    )]
    pub(crate) agents: Vec<HarnessArg>,

    /// Overall timeout in seconds for each phase (peer registration and ring completion).
    #[arg(long, default_value_t = 120)]
    pub(crate) timeout_seconds: u64,

    /// Path to the `agentelegraph` broker binary (defaults to `agentelegraph` on PATH).
    #[arg(long, default_value = "agentelegraph")]
    pub(crate) broker_bin: PathBuf,

    /// Keep the temporary workspace, SQLite database, and per-agent logs on exit.
    #[arg(long)]
    pub(crate) keep_temp: bool,

    /// Emit machine-readable benchmark telemetry JSON on stdout (progress logs go to stderr).
    #[arg(long)]
    pub(crate) json: bool,

    /// Also benchmark resuming each supported harness (`agy`, `claude`, `grok`, `opencode`) via `--continue`.
    #[arg(long)]
    pub(crate) test_continue: bool,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum LiveTestError {
    #[error("timed out waiting for agent processes to exit")]
    AgentExitTimeout(#[source] tokio::time::error::Elapsed),
}

pub(crate) fn log_info(json_mode: bool, msg: &str) {
    if json_mode {
        eprintln!("{msg}");
    } else {
        println!("{msg}");
    }
}

pub(crate) fn elapsed_ms(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    if cli.agents.len() < 2 {
        eprintln!("error: --agents must specify at least 2 agents to form a relay ring");
        return ExitCode::FAILURE;
    }

    match run_test(&cli).await {
        Ok(report) => {
            if cli.json {
                match serde_json::to_string_pretty(&report) {
                    Ok(serialized) => println!("{serialized}"),
                    Err(err) => {
                        eprintln!("FAIL: failed to serialize benchmark JSON: {err}");
                        return ExitCode::FAILURE;
                    }
                }
            } else {
                println!();
                print!("{}", format_benchmark_tables(&report));
                println!();
                println!(
                    "PASS: all agents registered, relayed messages over MCP, and persisted delivered hops in SQLite."
                );
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            if let Some(source) = err.source() {
                eprintln!("FAIL: {err}: {source}");
            } else {
                eprintln!("FAIL: {err}");
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use agentelegraph::core::build_headless_agy_mcp_config;

    use super::*;
    use crate::report::{BenchmarkInputs, ContinueResumeBenchmark, build_benchmark_report};
    use crate::runner::{AgentRole, AgentRunOutput, continue_resume_support};
    use crate::telemetry::{StoredMessageRow, StoredSessionRow};

    fn sample_run_outputs() -> Vec<AgentRunOutput> {
        vec![
            AgentRunOutput {
                harness: Harness::ClaudeCode,
                role: AgentRole::Initiator,
                spawn_epoch_ms: 10_000,
                exit_epoch_ms: 28_000,
                wall_ms: 18_000,
                success: true,
                exit_code: Some(0),
                stdout_path: PathBuf::from("claude.stdout.log"),
                stderr_path: PathBuf::from("claude.stderr.log"),
            },
            AgentRunOutput {
                harness: Harness::Antigravity,
                role: AgentRole::Relay,
                spawn_epoch_ms: 1_000,
                exit_epoch_ms: 21_500,
                wall_ms: 20_500,
                success: true,
                exit_code: Some(0),
                stdout_path: PathBuf::from("agy.stdout.log"),
                stderr_path: PathBuf::from("agy.stderr.log"),
            },
            AgentRunOutput {
                harness: Harness::Codex,
                role: AgentRole::Relay,
                spawn_epoch_ms: 1_010,
                exit_epoch_ms: 25_010,
                wall_ms: 24_000,
                success: true,
                exit_code: Some(0),
                stdout_path: PathBuf::from("codex.stdout.log"),
                stderr_path: PathBuf::from("codex.stderr.log"),
            },
        ]
    }

    fn sample_sessions() -> Vec<StoredSessionRow> {
        vec![
            StoredSessionRow {
                session_id: "agy-test".to_string(),
                vendor: "antigravity".to_string(),
                registered_at_ms: 5_200,
                last_seen_at_ms: 20_000,
            },
            StoredSessionRow {
                session_id: "claude-test".to_string(),
                vendor: "claude-code".to_string(),
                registered_at_ms: 13_500,
                last_seen_at_ms: 27_500,
            },
            StoredSessionRow {
                session_id: "codex-test".to_string(),
                vendor: "codex".to_string(),
                registered_at_ms: 7_010,
                last_seen_at_ms: 24_500,
            },
        ]
    }

    fn sample_messages() -> Vec<StoredMessageRow> {
        vec![
            StoredMessageRow {
                id: 1,
                from_session: "claude-test".to_string(),
                to_session: "agy-test".to_string(),
                body: "RELAY relay-abc12345: claude-test".to_string(),
                delivery_state: "delivered".to_string(),
                created_at_ms: 15_000,
                delivered_at_ms: Some(15_006),
            },
            StoredMessageRow {
                id: 2,
                from_session: "agy-test".to_string(),
                to_session: "codex-test".to_string(),
                body: "RELAY relay-abc12345: claude-test -> agy-test".to_string(),
                delivery_state: "delivered".to_string(),
                created_at_ms: 19_206,
                delivered_at_ms: Some(19_211),
            },
            StoredMessageRow {
                id: 3,
                from_session: "codex-test".to_string(),
                to_session: "claude-test".to_string(),
                body: "RELAY relay-abc12345: claude-test -> agy-test -> codex-test".to_string(),
                delivery_state: "delivered".to_string(),
                created_at_ms: 23_711,
                delivered_at_ms: Some(23_715),
            },
        ]
    }

    #[test]
    fn computes_registration_broker_delivery_and_hop_turn_latencies() {
        let agents_order = [Harness::ClaudeCode, Harness::Antigravity, Harness::Codex];
        let run_outputs = sample_run_outputs();
        let sessions = sample_sessions();
        let messages = sample_messages();
        let report = build_benchmark_report(&BenchmarkInputs {
            nonce: "relay-abc12345",
            agents_order: &agents_order,
            broker_startup_ms: 45,
            peer_registration_phase_ms: 8_900,
            total_wall_ms: 28_500,
            run_outputs: &run_outputs,
            sessions: &sessions,
            messages: &messages,
            continue_resume: &[],
        })
        .expect("benchmark report should succeed");

        assert_eq!(report.broker_startup_ms, 45);
        assert_eq!(report.peer_registration_phase_ms, 8_900);
        assert_eq!(report.ring_round_trip_ms, Some(8_715));
        assert_eq!(report.total_wall_ms, 28_500);

        assert_eq!(report.agents.len(), 3);
        assert_eq!(report.agents[0].agent, "claude");
        assert_eq!(report.agents[0].registration_ms, 3_500);
        assert_eq!(report.agents[0].wall_ms, 18_000);
        assert_eq!(report.agents[1].agent, "agy");
        assert_eq!(report.agents[1].registration_ms, 4_200);
        assert_eq!(report.agents[2].agent, "codex");
        assert_eq!(report.agents[2].registration_ms, 6_000);

        assert_eq!(report.hops.len(), 3);
        assert_eq!(report.hops[0].broker_delivery_ms, 6);
        assert_eq!(report.hops[0].hop_turn_ms, None);
        assert_eq!(report.hops[1].broker_delivery_ms, 5);
        assert_eq!(report.hops[1].hop_turn_ms, Some(4_200));
        assert_eq!(report.hops[2].broker_delivery_ms, 4);
        assert_eq!(report.hops[2].hop_turn_ms, Some(4_500));
    }

    #[test]
    fn rejects_missing_delivered_hop() {
        let agents_order = [Harness::ClaudeCode, Harness::Antigravity, Harness::Codex];
        let run_outputs = sample_run_outputs();
        let sessions = sample_sessions();
        let mut messages = sample_messages();
        messages.pop();

        let err = build_benchmark_report(&BenchmarkInputs {
            nonce: "relay-abc12345",
            agents_order: &agents_order,
            broker_startup_ms: 45,
            peer_registration_phase_ms: 8_900,
            total_wall_ms: 28_500,
            run_outputs: &run_outputs,
            sessions: &sessions,
            messages: &messages,
            continue_resume: &[],
        })
        .expect_err("missing hop must fail");

        assert!(err.contains("codex-test"));
        assert!(err.contains("claude-test"));
    }

    #[test]
    fn formats_aligned_tables_and_valid_json() {
        let agents_order = [Harness::ClaudeCode, Harness::Antigravity, Harness::Codex];
        let run_outputs = sample_run_outputs();
        let sessions = sample_sessions();
        let messages = sample_messages();
        let report = build_benchmark_report(&BenchmarkInputs {
            nonce: "relay-abc12345",
            agents_order: &agents_order,
            broker_startup_ms: 45,
            peer_registration_phase_ms: 8_900,
            total_wall_ms: 28_500,
            run_outputs: &run_outputs,
            sessions: &sessions,
            messages: &messages,
            continue_resume: &[],
        })
        .expect("benchmark report should succeed");

        let rendered = format_benchmark_tables(&report);
        assert!(rendered.contains("Benchmark Summary (nonce: relay-abc12345)"));
        assert!(rendered.contains("Broker startup:              45 ms"));
        assert!(rendered.contains("Ring round-trip:           8715 ms"));
        assert!(
            rendered.contains('┌'),
            "must use shared comfy-table UTF8_FULL borders"
        );
        assert!(
            !rendered.contains('\x1b'),
            "plain benchmark tables must emit zero ANSI"
        );
        assert!(rendered.contains("claude-test -> agy-test"));
        assert!(rendered.contains("4200 ms"));
        assert!(rendered.contains("4500 ms"));

        let json_str = serde_json::to_string(&report).expect("report should serialize to JSON");
        let parsed: serde_json::Value =
            serde_json::from_str(&json_str).expect("serialized JSON should parse");
        assert_eq!(parsed["ring_round_trip_ms"], 8_715);
        assert_eq!(parsed["hops"][1]["hop_turn_ms"], 4_200);
        assert_eq!(parsed["agents"][0]["role"], "initiator");
    }

    #[test]
    fn agy_mcp_config_sets_no_timeout_and_eager_tools_without_background() {
        let config = build_headless_agy_mcp_config("http://127.0.0.1:7337/mcp");
        assert!(config["mcpServers"].get("agentelegraph").is_none());
        let server = &config["mcpServers"]["broker"];
        assert_eq!(server["url"], "http://127.0.0.1:7337/mcp");
        assert_eq!(server["timeoutSeconds"], -1);
        for tool in ["register", "query", "send", "revoke", "wait", "ack"] {
            assert_eq!(server["tools"][tool]["eager"], true);
            assert!(server["tools"][tool].get("background").is_none());
        }
    }

    #[test]
    fn cli_parses_test_continue_flag_and_continue_support_classifies_harnesses() {
        let default_cli = Cli::try_parse_from(["agentelegraph-live-test"]).unwrap();
        assert!(!default_cli.test_continue);
        assert_eq!(
            default_cli.agents,
            vec![
                HarnessArg::Claude,
                HarnessArg::Agy,
                HarnessArg::Codex,
                HarnessArg::Opencode,
            ]
        );

        let enabled_cli =
            Cli::try_parse_from(["agentelegraph-live-test", "--test-continue"]).unwrap();
        assert!(enabled_cli.test_continue);

        let grok_cli =
            Cli::try_parse_from(["agentelegraph-live-test", "--agents", "claude,grok"]).unwrap();
        assert_eq!(grok_cli.agents, vec![HarnessArg::Claude, HarnessArg::Grok]);
        assert_eq!(Harness::from(HarnessArg::Grok), Harness::Grok);

        assert!(continue_resume_support(Harness::Antigravity).is_ok());
        assert!(continue_resume_support(Harness::ClaudeCode).is_ok());
        assert!(continue_resume_support(Harness::Grok).is_ok());
        assert!(continue_resume_support(Harness::OpenCode).is_ok());
        let codex_reason = continue_resume_support(Harness::Codex).unwrap_err();
        assert!(codex_reason.contains("codex"));
        assert!(codex_reason.contains("--continue"));
    }

    #[test]
    fn continue_resume_benchmarks_serialize_and_render_aligned_table_with_codex_skipped() {
        let agents_order = [Harness::ClaudeCode, Harness::Antigravity, Harness::Codex];
        let run_outputs = sample_run_outputs();
        let sessions = sample_sessions();
        let messages = sample_messages();
        let continue_rows = vec![
            ContinueResumeBenchmark {
                agent: "claude".to_owned(),
                session_id: "claude-test".to_owned(),
                supported: true,
                skipped_reason: None,
                relaunch_register_ms: Some(1_850),
                wall_ms: Some(4_200),
                session_id_preserved: Some(true),
                exit_code: Some(0),
                success: true,
            },
            ContinueResumeBenchmark {
                agent: "agy".to_owned(),
                session_id: "agy-test".to_owned(),
                supported: true,
                skipped_reason: None,
                relaunch_register_ms: Some(2_100),
                wall_ms: Some(5_100),
                session_id_preserved: Some(true),
                exit_code: Some(0),
                success: true,
            },
            ContinueResumeBenchmark {
                agent: "opencode".to_owned(),
                session_id: "opencode-test".to_owned(),
                supported: true,
                skipped_reason: None,
                relaunch_register_ms: Some(980),
                wall_ms: Some(2_400),
                session_id_preserved: Some(true),
                exit_code: Some(0),
                success: true,
            },
            ContinueResumeBenchmark {
                agent: "codex".to_owned(),
                session_id: "codex-test".to_owned(),
                supported: false,
                skipped_reason: Some(
                    "codex CLI does not support --continue resume flag".to_owned(),
                ),
                relaunch_register_ms: None,
                wall_ms: None,
                session_id_preserved: None,
                exit_code: None,
                success: true,
            },
        ];

        let report = build_benchmark_report(&BenchmarkInputs {
            nonce: "relay-abc12345",
            agents_order: &agents_order,
            broker_startup_ms: 45,
            peer_registration_phase_ms: 8_900,
            total_wall_ms: 40_200,
            run_outputs: &run_outputs,
            sessions: &sessions,
            messages: &messages,
            continue_resume: &continue_rows,
        })
        .expect("benchmark report with continue_resume should succeed");

        assert_eq!(report.continue_resume.len(), 4);
        let rendered = format_benchmark_tables(&report);
        for needle in [
            "Continue / Resume Timings",
            "Re-Register",
            "Preserved",
            "claude",
            "1850 ms",
            "4200 ms",
            "agy",
            "2100 ms",
            "opencode",
            "980 ms",
            "codex",
            "skipped",
            "codex CLI does not support --continue resume flag",
        ] {
            assert!(
                rendered.contains(needle),
                "expected {needle:?} in rendered continue table:\n{rendered}"
            );
        }

        let json_val: serde_json::Value =
            serde_json::to_value(&report).expect("serialize benchmark report");
        let cont_arr = json_val["continue_resume"].as_array().unwrap();
        assert_eq!(cont_arr.len(), 4);
        assert_eq!(cont_arr[0]["agent"], "claude");
        assert_eq!(cont_arr[0]["relaunch_register_ms"], 1_850);
        assert_eq!(cont_arr[0]["session_id_preserved"], true);
        assert_eq!(cont_arr[1]["agent"], "agy");
        assert_eq!(cont_arr[2]["agent"], "opencode");
        assert_eq!(cont_arr[3]["agent"], "codex");
        assert_eq!(cont_arr[3]["supported"], false);
        assert_eq!(
            cont_arr[3]["skipped_reason"],
            "codex CLI does not support --continue resume flag"
        );
    }
}
