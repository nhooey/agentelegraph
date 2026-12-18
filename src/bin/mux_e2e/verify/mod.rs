mod ack;
mod report;
#[cfg(test)]
mod tests;
mod workflows;

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agentelegraph::client::BrokerClient;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::cli::{
    Backend, DriverError, EXIT_OK, PeerHarness, RunConfig, Scenario, TransportArg, WorkflowKind,
};
use crate::mock_peer::probe_mcp_endpoint;
use crate::reconcile::load_apply_timings;
use crate::state::{
    DesiredSpec, MessageCounts, PeerStartupTiming, compute_desired_spec, elapsed_ms, observe_state,
    read_broker_port, to_pretty_json,
};

use self::ack::dump_failure_diagnostics;
use self::report::{emit_checkpoint_fail_event, emit_checkpoint_pass_event};
use self::workflows::{
    run_broker_restart_workflow, run_continue_resume_workflow, run_core_workflow,
    run_sync_reply_workflow, wait_until_checkpoint,
};

pub(crate) use self::report::{emit_soak_summary, print_verify_human_report};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RoundTripTiming {
    pub(crate) from_role: String,
    pub(crate) to_role: String,
    pub(crate) total_ms: u64,
    pub(crate) ping_broker_delivery_ms: Option<i64>,
    pub(crate) pong_broker_delivery_ms: Option<i64>,
    pub(crate) turn_around_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SyncReplyTiming {
    pub(crate) from_role: String,
    pub(crate) to_role: String,
    pub(crate) total_ms: u64,
    pub(crate) ping_broker_delivery_ms: Option<i64>,
    pub(crate) pong_broker_delivery_ms: Option<i64>,
    pub(crate) listener_preserved: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct BrokerRestartTiming {
    pub(crate) broker_restart_ms: u64,
    pub(crate) post_restart_round_trip_ms: u64,
    pub(crate) sessions_preserved: usize,
    pub(crate) ping_broker_delivery_ms: Option<i64>,
    pub(crate) pong_broker_delivery_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ContinueResumeTiming {
    pub(crate) role: String,
    pub(crate) harness: PeerHarness,
    pub(crate) session_id: String,
    pub(crate) skipped_reason: Option<String>,
    pub(crate) exit_ms: Option<u64>,
    pub(crate) relaunch_registered_ms: Option<u64>,
    pub(crate) relaunch_listener_ms: Option<u64>,
    pub(crate) session_id_preserved: Option<bool>,
    pub(crate) post_resume_round_trip_ms: Option<u64>,
    pub(crate) ping_broker_delivery_ms: Option<i64>,
    pub(crate) pong_broker_delivery_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct VerifyTimings {
    pub(crate) mcp_probe_ms: u64,
    pub(crate) tools_audit_ms: BTreeMap<String, u64>,
    pub(crate) round_trips: Vec<RoundTripTiming>,
    pub(crate) revoke_ms: Option<u64>,
    pub(crate) sync_reply: Option<SyncReplyTiming>,
    pub(crate) broker_restart: Option<BrokerRestartTiming>,
    pub(crate) continue_resume: Vec<ContinueResumeTiming>,
    pub(crate) total_verify_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct RunBenchmarks {
    pub(crate) total_run_ms: u64,
    pub(crate) total_apply_ms: Option<u64>,
    pub(crate) peer_startup: Vec<PeerStartupTiming>,
    pub(crate) verify: Option<VerifyTimings>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct VerifyPassReport {
    pub(crate) ok: bool,
    pub(crate) run_id: String,
    pub(crate) backend: Backend,
    pub(crate) scenario: Scenario,
    pub(crate) transport: TransportArg,
    pub(crate) workflows: Vec<WorkflowKind>,
    pub(crate) nonce: String,
    pub(crate) checkpoint: String,
    pub(crate) index: usize,
    pub(crate) total: usize,
    pub(crate) elapsed_seconds: u64,
    pub(crate) elapsed_millis: u64,
    pub(crate) peers_verified: usize,
    pub(crate) pairs_verified: usize,
    pub(crate) mcp_tools: Vec<String>,
    pub(crate) sessions_count: usize,
    pub(crate) message_counts: MessageCounts,
    pub(crate) timings: VerifyTimings,
}

pub(crate) fn continue_support_reason(harness: PeerHarness) -> Result<(), &'static str> {
    match harness {
        PeerHarness::Mock => Ok(()),
        PeerHarness::Live(live) => live.adapter().supports_continue_resume(),
    }
}

fn epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub(crate) async fn verify_checkpoint_pass(
    cfg: &RunConfig,
    desired: &DesiredSpec,
    checkpoint_label: &str,
    checkpoint_index: usize,
    total_checkpoints: usize,
    elapsed: Duration,
) -> Result<VerifyPassReport, DriverError> {
    let verify_started = Instant::now();
    let obs = observe_state(cfg, desired).await;
    let port = read_broker_port(&cfg.run_dir);
    let db_path = desired.db_path.as_path();
    let nonce = format!(
        "e2e-nonce-{}-cp{checkpoint_index}-{}-{}",
        cfg.run_id,
        epoch_secs(),
        std::process::id()
    );

    let Some(port) = port else {
        dump_failure_diagnostics(cfg, desired).await;
        return Err(DriverError::Runtime(format!(
            "broker is not healthy for run {} at checkpoint t+{checkpoint_label}",
            cfg.run_id
        )));
    };
    if !obs.broker.healthz_ok {
        dump_failure_diagnostics(cfg, desired).await;
        return Err(DriverError::Runtime(format!(
            "broker is not healthy for run {} at checkpoint t+{checkpoint_label}",
            cfg.run_id
        )));
    }
    let base_url = format!("http://127.0.0.1:{port}");
    let mcp_url = format!("{base_url}/mcp");
    let client = BrokerClient::from_base_url(base_url, Duration::from_secs(2))
        .map_err(|err| DriverError::Runtime(err.to_string()))?;

    // 1. Verify MCP endpoint and all 5 tool schemas directly.
    let probe_started = Instant::now();
    let probe = probe_mcp_endpoint(&mcp_url, Duration::from_secs(15)).await;
    let mcp_probe_ms = elapsed_ms(probe_started);
    if !probe.ok {
        dump_failure_diagnostics(cfg, desired).await;
        return Err(DriverError::Runtime(format!(
            "MCP endpoint verification failed at checkpoint t+{checkpoint_label}: {}",
            probe.error.unwrap_or_else(|| "probe failed".to_owned())
        )));
    }

    // 2. Verify panes alive and sessions registered in HTTP /sessions and SQLite.
    let peer_count = desired.peers.len();
    let pair_count = if peer_count == 2 { 1 } else { peer_count };

    for peer in &desired.peers {
        if !obs
            .peers
            .iter()
            .any(|p| p.role == peer.role && p.pane_alive())
        {
            dump_failure_diagnostics(cfg, desired).await;
            return Err(DriverError::Runtime(format!(
                "pane for role {} is not alive at checkpoint t+{checkpoint_label}",
                peer.role
            )));
        }
        if !obs
            .broker
            .sessions
            .iter()
            .any(|s| s.session_id.as_str() == peer.session_id)
        {
            dump_failure_diagnostics(cfg, desired).await;
            return Err(DriverError::Runtime(format!(
                "session {} missing from GET /sessions at checkpoint t+{checkpoint_label}",
                peer.session_id
            )));
        }
        if !obs
            .sqlite
            .sessions
            .iter()
            .any(|s| s.session_id == peer.session_id)
        {
            dump_failure_diagnostics(cfg, desired).await;
            return Err(DriverError::Runtime(format!(
                "session {} missing from SQLite sessions table at checkpoint t+{checkpoint_label}",
                peer.session_id
            )));
        }
    }

    // 3. Execute enabled workflows with independent per-workflow timeout budgets.
    let (tools_audit_ms, round_trips, revoke_ms) = if cfg.workflows.has(WorkflowKind::Core) {
        let core_deadline = Instant::now() + Duration::from_secs(cfg.timeout_seconds);
        run_core_workflow(cfg, desired, db_path, &nonce, pair_count, core_deadline).await?
    } else {
        (BTreeMap::new(), Vec::new(), None)
    };

    let sync_reply = if cfg.workflows.has(WorkflowKind::SyncReply) {
        let sync_deadline = Instant::now() + Duration::from_secs(cfg.timeout_seconds);
        Some(run_sync_reply_workflow(cfg, desired, db_path, &client, &nonce, sync_deadline).await?)
    } else {
        None
    };

    let broker_restart = if cfg.workflows.has(WorkflowKind::Restart) {
        let restart_deadline = Instant::now() + Duration::from_secs(cfg.timeout_seconds);
        Some(
            run_broker_restart_workflow(cfg, desired, db_path, &client, &nonce, restart_deadline)
                .await?,
        )
    } else {
        None
    };

    let continue_resume = if cfg.workflows.has(WorkflowKind::Continue) {
        let continue_deadline = Instant::now() + Duration::from_secs(cfg.timeout_seconds);
        run_continue_resume_workflow(
            cfg,
            desired,
            db_path,
            port,
            &client,
            &nonce,
            continue_deadline,
        )
        .await?
    } else {
        Vec::new()
    };

    let total_verify_ms = elapsed_ms(verify_started);
    let pairs_verified = round_trips.len();
    let final_obs = observe_state(cfg, desired).await;

    Ok(VerifyPassReport {
        ok: true,
        run_id: cfg.run_id.clone(),
        backend: cfg.backend,
        scenario: cfg.scenario,
        transport: cfg.transport,
        workflows: cfg.workflows.kinds(),
        nonce,
        checkpoint: checkpoint_label.to_owned(),
        index: checkpoint_index,
        total: total_checkpoints,
        elapsed_seconds: elapsed.as_secs(),
        elapsed_millis: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
        peers_verified: peer_count,
        pairs_verified,
        mcp_tools: probe.tools,
        sessions_count: final_obs.sqlite.sessions.len(),
        message_counts: final_obs.sqlite.message_counts,
        timings: VerifyTimings {
            mcp_probe_ms,
            tools_audit_ms,
            round_trips,
            revoke_ms,
            sync_reply,
            broker_restart,
            continue_resume,
            total_verify_ms,
        },
    })
}

pub(crate) async fn execute_verify_single(
    cfg: &RunConfig,
    resolved_broker_bin: &Path,
) -> Result<VerifyPassReport, DriverError> {
    let desired = compute_desired_spec(cfg, resolved_broker_bin);
    verify_checkpoint_pass(cfg, &desired, "0s", 0, 0, Duration::ZERO).await
}

pub(crate) async fn cmd_verify(
    cfg: &RunConfig,
    resolved_broker_bin: &Path,
) -> Result<u8, DriverError> {
    let desired = compute_desired_spec(cfg, resolved_broker_bin);

    if cfg.checkpoints.is_empty() {
        let report = verify_checkpoint_pass(cfg, &desired, "0s", 0, 0, Duration::ZERO).await?;
        if cfg.json {
            println!("{}", to_pretty_json(&report)?);
        } else {
            let apply_timings = load_apply_timings(&cfg.run_dir);
            let total_apply_ms = apply_timings.as_ref().map(|t| t.total_apply_ms);
            let startup_slice: &[PeerStartupTiming] = apply_timings
                .as_ref()
                .map_or(&[], |t| t.peer_startup.as_slice());
            print_verify_human_report(cfg, &report, None, total_apply_ms, startup_slice);
        }
        return Ok(EXIT_OK);
    }

    let total_cp = cfg.checkpoints.len();
    let total_passes = total_cp + 1;
    let mut passed = 0usize;

    match verify_checkpoint_pass(cfg, &desired, "0s", 0, total_cp, Duration::ZERO).await {
        Ok(report) => {
            passed = 1;
            emit_checkpoint_pass_event(cfg, &report)?;
        }
        Err(err) => {
            let code = err.exit_code();
            eprintln!("error: {err}");
            emit_checkpoint_fail_event(cfg, "0s", 0, total_cp, Duration::ZERO, code)?;
            emit_soak_summary(cfg, false, passed, total_passes, Duration::ZERO, code)?;
            return Ok(code);
        }
    }

    let t0 = Instant::now();
    for (cp_idx, cp) in cfg.checkpoints.iter().enumerate() {
        let display_idx = cp_idx + 1;
        if let Err(err) = wait_until_checkpoint(cfg, &desired, t0, cp.duration(), &cp.label).await {
            let elapsed = t0.elapsed();
            let code = err.exit_code();
            eprintln!("error: {err}");
            emit_checkpoint_fail_event(cfg, &cp.label, display_idx, total_cp, elapsed, code)?;
            emit_soak_summary(cfg, false, passed, total_passes, elapsed, code)?;
            return Ok(code);
        }

        let elapsed = t0.elapsed();
        match verify_checkpoint_pass(cfg, &desired, &cp.label, display_idx, total_cp, elapsed).await
        {
            Ok(report) => {
                passed += 1;
                emit_checkpoint_pass_event(cfg, &report)?;
            }
            Err(err) => {
                let elapsed_after = t0.elapsed();
                let code = err.exit_code();
                eprintln!("error: {err}");
                emit_checkpoint_fail_event(
                    cfg,
                    &cp.label,
                    display_idx,
                    total_cp,
                    elapsed_after,
                    code,
                )?;
                emit_soak_summary(cfg, false, passed, total_passes, elapsed_after, code)?;
                return Ok(code);
            }
        }
    }

    let final_elapsed = t0.elapsed();
    emit_soak_summary(cfg, true, passed, total_passes, final_elapsed, EXIT_OK)?;
    Ok(EXIT_OK)
}
