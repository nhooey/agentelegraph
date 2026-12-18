//! Workspace, mux session, broker, and peer reconciliation operations for `agentelegraph-mux-e2e`.

mod config;
mod peers;
#[cfg(test)]
mod tests;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use agentelegraph::client::BrokerClient;
use agentelegraph::core::env::{ENV_REGISTER_TIMING_DIR, SCRUBBED_ROLE_ENV_VARS};
use agentelegraph::util::fs::ensure_owner_only_dir;
use agentelegraph::util::path::find_on_path;
use agentelegraph::util::pick_ephemeral_loopback_port;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::cli::{
    Backend, DriverError, EXIT_FAIL, EXIT_USAGE, RoleLaunchArgs, RunConfig, Scenario, TransportArg,
};
use crate::mux_tmux;
use crate::state::{
    DesiredSpec, OpStatus, PeerStartupTiming, PlanSummary, build_plan, compute_desired_spec,
    elapsed_ms, mux_observe_for, observe_state, pid_is_alive, read_broker_port, read_pid_file,
    render_plan_human, require_broker_bin_ready, to_pretty_json,
};

use config::op_ensure_config_peer;
pub(crate) use peers::{
    LivePromptState, build_peer_command, maybe_handle_live_startup_prompts, op_ensure_pane_peer,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OpOutcome {
    Applied,
    Skipped,
    SkippedDependencyFailed,
    Failed,
    TimedOut,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ApplyOpResult {
    pub(crate) id: String,
    pub(crate) outcome: OpOutcome,
    pub(crate) duration_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ApplyReport {
    pub(crate) run_id: String,
    pub(crate) backend: Backend,
    pub(crate) scenario: Scenario,
    pub(crate) transport: TransportArg,
    pub(crate) converged: bool,
    pub(crate) total_apply_ms: u64,
    pub(crate) operations: Vec<ApplyOpResult>,
    pub(crate) peer_startup: Vec<PeerStartupTiming>,
    pub(crate) summary: PlanSummary,
}

/// Executes the hidden `_role-launch` subcommand inside a mux pane:
/// scrubs parent-agent and mux env vars, records PID, sets cwd, and execs target.
pub(crate) fn run_role_launch(args: RoleLaunchArgs) -> u8 {
    let Some((program, rest)) = args.command.split_first() else {
        eprintln!("_role-launch: target command after -- is required");
        return EXIT_USAGE;
    };

    let pid_payload = format!("{}\n", std::process::id());
    if let Err(err) = agentelegraph::util::fs::write_atomic(&args.pid_file, pid_payload.as_bytes())
    {
        eprintln!(
            "_role-launch: failed to write pid file {}: {err}",
            args.pid_file.display()
        );
        return EXIT_FAIL;
    }

    if let Err(err) = std::env::set_current_dir(&args.work_dir) {
        eprintln!(
            "_role-launch: failed to chdir to {}: {err}",
            args.work_dir.display()
        );
        return EXIT_FAIL;
    }

    let mut cmd = Command::new(program);
    cmd.args(rest);
    for key in SCRUBBED_ROLE_ENV_VARS {
        cmd.env_remove(key);
    }
    for entry in &args.envs {
        if let Some((k, v)) = entry.split_once('=') {
            cmd.env(k, v);
        } else {
            cmd.env(entry, "");
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = cmd.exec();
        eprintln!("_role-launch: exec {program} failed: {err}");
        EXIT_FAIL
    }
    #[cfg(not(unix))]
    {
        match cmd.status() {
            Ok(status) => u8::try_from(status.code().unwrap_or(1)).unwrap_or(EXIT_FAIL),
            Err(err) => {
                eprintln!("_role-launch: spawn {program} failed: {err}");
                EXIT_FAIL
            }
        }
    }
}

pub(super) fn create_symlink_force(target: &Path, link_path: &Path) -> Result<(), DriverError> {
    if link_path.symlink_metadata().is_ok() {
        let _ = std::fs::remove_file(link_path);
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link_path).map_err(|err| {
            DriverError::Runtime(format!(
                "symlink {} -> {}: {err}",
                link_path.display(),
                target.display()
            ))
        })
    }
    #[cfg(not(unix))]
    {
        std::fs::copy(target, link_path).map(|_| ()).map_err(|err| {
            DriverError::Runtime(format!(
                "copy {} -> {}: {err}",
                target.display(),
                link_path.display()
            ))
        })
    }
}

pub(super) fn current_driver_exe() -> Result<std::path::PathBuf, DriverError> {
    std::env::current_exe()
        .map_err(|err| DriverError::Runtime(format!("resolve current executable path: {err}")))
}

pub(super) fn create_private_dir(path: &Path) -> Result<(), DriverError> {
    ensure_owner_only_dir(path).map_err(|err| {
        DriverError::Runtime(format!("create owner-only dir {}: {err}", path.display()))
    })
}

async fn mux_ensure_session(cfg: &RunConfig) -> Result<(), DriverError> {
    match cfg.backend {
        Backend::Tmux => mux_tmux::ensure_session(&cfg.run_id, &cfg.run_dir),
    }
}

pub(crate) async fn mux_ensure_pane(
    cfg: &RunConfig,
    role: &str,
    work_dir: &Path,
    command: &[String],
) -> Result<(), DriverError> {
    match cfg.backend {
        Backend::Tmux => mux_tmux::ensure_pane(&cfg.run_id, role, work_dir, command),
    }
}

pub(crate) fn mux_capture_screen(cfg: &RunConfig, role: &str) -> Result<String, DriverError> {
    match cfg.backend {
        Backend::Tmux => mux_tmux::capture_screen(&cfg.run_id, role),
    }
}

pub(crate) async fn mux_send_line(
    cfg: &RunConfig,
    role: &str,
    text: &str,
) -> Result<(), DriverError> {
    match cfg.backend {
        Backend::Tmux => {
            let enter_delay = match cfg.scenario {
                Scenario::Mock => Duration::ZERO,
                Scenario::Live => Duration::from_millis(50),
            };
            mux_tmux::send_line(&cfg.run_id, role, text, enter_delay).await
        }
    }
}

pub(crate) fn mux_send_key(cfg: &RunConfig, role: &str, key: &str) -> Result<(), DriverError> {
    match cfg.backend {
        Backend::Tmux => mux_tmux::send_key(&cfg.run_id, role, key),
    }
}

fn mux_require_bin(backend: Backend) -> Result<(), DriverError> {
    match backend {
        Backend::Tmux => mux_tmux::require_bin(),
    }
}

fn op_ensure_workspace(
    cfg: &RunConfig,
    desired: &DesiredSpec,
    broker_bin_path: &Path,
) -> Result<(), DriverError> {
    create_private_dir(&cfg.run_dir)?;
    for dir in [
        cfg.run_dir.join("bin"),
        cfg.run_dir.join("pids"),
        cfg.run_dir.join("logs"),
        cfg.run_dir.join("config"),
        cfg.run_dir.join("register-timing"),
        desired.broker.work_dir.clone(),
    ] {
        std::fs::create_dir_all(&dir)
            .map_err(|err| DriverError::Runtime(format!("create dir {}: {err}", dir.display())))?;
    }

    create_symlink_force(broker_bin_path, &desired.broker.launcher_path)?;
    create_symlink_force(broker_bin_path, &cfg.run_dir.join("bin/agentelegraph"))?;

    if read_broker_port(&cfg.run_dir).is_none() {
        let port = pick_ephemeral_loopback_port().map_err(|err| {
            DriverError::Runtime(format!("allocate ephemeral loopback port: {err}"))
        })?;
        let port_payload = format!("{port}\n");
        agentelegraph::util::fs::write_atomic(
            &cfg.run_dir.join("broker.port"),
            port_payload.as_bytes(),
        )
        .map_err(|err| DriverError::Runtime(format!("write broker.port: {err}")))?;
    }

    let desired_json = format!("{}\n", to_pretty_json(desired)?);
    agentelegraph::util::fs::write_atomic(
        &cfg.run_dir.join("desired.json"),
        desired_json.as_bytes(),
    )
    .map_err(|err| DriverError::Runtime(format!("write desired.json: {err}")))?;
    Ok(())
}

pub(crate) async fn op_ensure_pane_broker(
    cfg: &RunConfig,
    desired: &DesiredSpec,
) -> Result<(), DriverError> {
    let port = read_broker_port(&cfg.run_dir)
        .ok_or_else(|| DriverError::Runtime("broker.port missing".to_owned()))?;
    let driver_exe = current_driver_exe()?;
    let timing_dir = cfg.run_dir.join("register-timing");
    let command = vec![
        driver_exe.display().to_string(),
        "_role-launch".to_owned(),
        "--pid-file".to_owned(),
        desired.broker.pid_file.display().to_string(),
        "--work-dir".to_owned(),
        desired.broker.work_dir.display().to_string(),
        "--env".to_owned(),
        format!("{ENV_REGISTER_TIMING_DIR}={}", timing_dir.display()),
        "--".to_owned(),
        desired.broker.launcher_path.display().to_string(),
        "serve".to_owned(),
        "--host".to_owned(),
        "127.0.0.1".to_owned(),
        "--port".to_owned(),
        port.to_string(),
        "--db-path".to_owned(),
        desired.db_path.display().to_string(),
        "--log-level".to_owned(),
        "info".to_owned(),
    ];

    mux_ensure_pane(cfg, "broker", &desired.broker.work_dir, &command).await?;

    let deadline = Instant::now() + Duration::from_secs(cfg.timeout_seconds);
    let pid_file = desired.broker.pid_file.as_path();
    loop {
        if let Some(pid) = read_pid_file(pid_file)
            && pid_is_alive(pid)
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(DriverError::Timeout(format!(
                "timed out waiting for broker PID file {}",
                pid_file.display()
            )));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

pub(crate) async fn op_ensure_broker_ready(
    cfg: &RunConfig,
    desired: &DesiredSpec,
) -> Result<(), DriverError> {
    let port = read_broker_port(&cfg.run_dir)
        .ok_or_else(|| DriverError::Runtime("broker.port missing".to_owned()))?;
    let db_path = desired.db_path.as_path();
    let base_url = format!("http://127.0.0.1:{port}");
    let client = BrokerClient::from_base_url(base_url, Duration::from_secs(2))
        .map_err(|err| DriverError::Runtime(err.to_string()))?;
    let deadline = Instant::now() + Duration::from_secs(cfg.timeout_seconds);
    let mut poll_delay = Duration::from_millis(25);

    loop {
        if let Ok(reply) = client.healthz().await
            && reply.is_healthy()
            && db_path.is_file()
        {
            return Ok(());
        }
        let mux_obs = mux_observe_for(cfg);
        if mux_obs
            .panes
            .iter()
            .any(|p| p.role == "broker" && !p.liveness.is_alive())
        {
            if let Ok(screen) = mux_capture_screen(cfg, "broker") {
                eprintln!("{screen}");
            }
            return Err(DriverError::Runtime(
                "broker pane exited unexpectedly before becoming healthy".to_owned(),
            ));
        }
        if Instant::now() >= deadline {
            if let Ok(screen) = mux_capture_screen(cfg, "broker") {
                eprintln!("{screen}");
            }
            return Err(DriverError::Timeout(format!(
                "timed out waiting for broker /healthz on 127.0.0.1:{port}"
            )));
        }
        tokio::time::sleep(poll_delay).await;
        poll_delay = (poll_delay * 2).min(Duration::from_millis(200));
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PersistedApplyTimings {
    pub(crate) total_apply_ms: u64,
    pub(crate) peer_startup: Vec<PeerStartupTiming>,
}

pub(crate) fn load_apply_timings(run_dir: &Path) -> Option<PersistedApplyTimings> {
    let raw = std::fs::read_to_string(run_dir.join("apply-timings.json")).ok()?;
    serde_json::from_str(&raw).ok()
}

pub(crate) async fn execute_apply(
    cfg: &RunConfig,
    resolved_broker_bin: &Path,
) -> Result<(ApplyReport, u8), DriverError> {
    let apply_started = Instant::now();
    let broker_bin_path = require_broker_bin_ready(resolved_broker_bin)?;
    let broker_bin_str = broker_bin_path.display().to_string();
    mux_require_bin(cfg.backend)?;

    let desired = compute_desired_spec(cfg, &broker_bin_path);
    if cfg.scenario == Scenario::Live {
        for peer in &desired.peers {
            if find_on_path(peer.harness.as_str()).is_none() {
                return Err(DriverError::Runtime(format!(
                    "live harness CLI '{}' not found on PATH",
                    peer.harness
                )));
            }
        }
    }

    let initial_obs = observe_state(cfg, &desired).await;
    let initial_plan = build_plan(&desired, &initial_obs);
    let op_ids: Vec<String> = initial_plan
        .operations
        .iter()
        .map(|op| op.id.clone())
        .collect();

    let mut op_results: Vec<ApplyOpResult> = Vec::with_capacity(op_ids.len());
    let mut peer_startup: Vec<PeerStartupTiming> = Vec::with_capacity(desired.peers.len());
    let mut failed = false;
    let mut timeout_hit = false;

    for op_id in op_ids {
        let fresh_obs = observe_state(cfg, &desired).await;
        let fresh_plan = build_plan(&desired, &fresh_obs);
        let Some(op_entry) = fresh_plan.operations.iter().find(|op| op.id == op_id) else {
            continue;
        };

        if op_entry.status == OpStatus::Satisfied {
            cfg.log_info(&format!("[skip] {op_id}: postcondition already satisfied"));
            op_results.push(ApplyOpResult {
                id: op_id,
                outcome: OpOutcome::Skipped,
                duration_ms: 0,
            });
            continue;
        }

        let dep_failed = op_entry.depends_on.iter().any(|dep| {
            op_results.iter().any(|res| {
                res.id == *dep
                    && matches!(
                        res.outcome,
                        OpOutcome::Failed
                            | OpOutcome::TimedOut
                            | OpOutcome::SkippedDependencyFailed
                    )
            })
        });
        if dep_failed {
            cfg.log_info(&format!("[skip] {op_id}: upstream dependency failed"));
            op_results.push(ApplyOpResult {
                id: op_id,
                outcome: OpOutcome::SkippedDependencyFailed,
                duration_ms: 0,
            });
            continue;
        }

        cfg.log_info(&format!("[apply] {op_id}"));
        let op_started = Instant::now();
        let mut recorded_startup: Option<PeerStartupTiming> = None;
        let op_res = if op_id == "ensure-workspace" {
            op_ensure_workspace(cfg, &desired, &broker_bin_path)
        } else if op_id == "ensure-mux-session" {
            mux_ensure_session(cfg).await
        } else if op_id == "ensure-pane-broker" {
            op_ensure_pane_broker(cfg, &desired).await
        } else if op_id == "ensure-broker-ready" {
            op_ensure_broker_ready(cfg, &desired).await
        } else if let Some(role) = op_id.strip_prefix("ensure-config-") {
            match desired.peers.iter().find(|p| p.role == role) {
                Some(peer) => op_ensure_config_peer(cfg, peer, &broker_bin_str),
                None => Err(DriverError::Runtime(format!("unknown peer role: {role}"))),
            }
        } else if let Some(role) = op_id.strip_prefix("ensure-pane-") {
            match desired.peers.iter().find(|p| p.role == role) {
                Some(peer) => {
                    match op_ensure_pane_peer(cfg, &desired, peer, &broker_bin_path).await {
                        Ok(timing) => {
                            recorded_startup = Some(timing);
                            Ok(())
                        }
                        Err(err) => Err(err),
                    }
                }
                None => Err(DriverError::Runtime(format!("unknown peer role: {role}"))),
            }
        } else {
            Err(DriverError::Runtime(format!(
                "unknown plan operation: {op_id}"
            )))
        };

        if let Err(err) = op_res {
            let duration_ms = elapsed_ms(op_started);
            eprintln!("error: {err}");
            match err {
                DriverError::Timeout(_) => {
                    timeout_hit = true;
                    op_results.push(ApplyOpResult {
                        id: op_id,
                        outcome: OpOutcome::TimedOut,
                        duration_ms,
                    });
                }
                DriverError::Runtime(_) | DriverError::Usage(_) => {
                    failed = true;
                    op_results.push(ApplyOpResult {
                        id: op_id,
                        outcome: OpOutcome::Failed,
                        duration_ms,
                    });
                }
            }
            continue;
        }

        let verify_obs = observe_state(cfg, &desired).await;
        let verify_plan = build_plan(&desired, &verify_obs);
        let satisfied = verify_plan
            .operations
            .iter()
            .find(|op| op.id == op_id)
            .is_some_and(|op| op.status == OpStatus::Satisfied);
        let duration_ms = elapsed_ms(op_started);
        if !satisfied {
            eprintln!("error: postcondition verification failed after {op_id}");
            failed = true;
            op_results.push(ApplyOpResult {
                id: op_id,
                outcome: OpOutcome::Failed,
                duration_ms,
            });
        } else {
            if let Some(timing) = recorded_startup {
                peer_startup.push(timing);
            }
            op_results.push(ApplyOpResult {
                id: op_id,
                outcome: OpOutcome::Applied,
                duration_ms,
            });
        }
    }

    let final_obs = observe_state(cfg, &desired).await;
    let final_plan = build_plan(&desired, &final_obs);
    let converged = final_plan.summary.converged;
    let total_apply_ms = elapsed_ms(apply_started);

    if cfg.run_dir.is_dir() && !peer_startup.is_empty() {
        let persisted = PersistedApplyTimings {
            total_apply_ms,
            peer_startup: peer_startup.clone(),
        };
        if let Ok(json_str) = to_pretty_json(&persisted) {
            let payload = format!("{json_str}\n");
            let _ = agentelegraph::util::fs::write_atomic(
                &cfg.run_dir.join("apply-timings.json"),
                payload.as_bytes(),
            );
        }
    }

    let report = ApplyReport {
        run_id: cfg.run_id.clone(),
        backend: cfg.backend,
        scenario: cfg.scenario,
        transport: cfg.transport,
        converged,
        total_apply_ms,
        operations: op_results,
        peer_startup,
        summary: final_plan.summary,
    };

    let code = if timeout_hit {
        crate::cli::EXIT_TIMEOUT
    } else if failed || !converged {
        EXIT_FAIL
    } else {
        crate::cli::EXIT_OK
    };

    Ok((report, code))
}

pub(crate) async fn cmd_apply(
    cfg: &RunConfig,
    resolved_broker_bin: &Path,
) -> Result<u8, DriverError> {
    let _ = require_broker_bin_ready(resolved_broker_bin)?;
    if cfg.dry_run {
        let desired = compute_desired_spec(cfg, resolved_broker_bin);
        let obs = observe_state(cfg, &desired).await;
        let plan = build_plan(&desired, &obs);
        if cfg.json {
            println!("{}", to_pretty_json(&plan)?);
        } else {
            print!("{}", render_plan_human(&plan, &cfg.checkpoints_raw));
        }
        return Ok(crate::cli::EXIT_OK);
    }

    let (report, code) = execute_apply(cfg, resolved_broker_bin).await?;
    if cfg.json {
        println!("{}", to_pretty_json(&report)?);
    } else {
        println!(
            "Apply completed: run-id={} converged={} transport={} total_apply_ms={}",
            cfg.run_id,
            report.converged,
            report.transport.as_str(),
            report.total_apply_ms
        );
    }
    Ok(code)
}
