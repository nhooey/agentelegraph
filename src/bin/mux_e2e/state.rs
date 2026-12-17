use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use agentelegraph::client::BrokerClient;
use agentelegraph::core::RecipientStatus;
use agentelegraph::protocol::http::{HealthResponse, SessionSummaryDto};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cli::{
    Backend, CheckpointSpec, DriverError, RunConfig, Scenario, TransportArg, WorkflowKind,
    canonicalize_missing,
};
use crate::mux_cmux;
use crate::mux_tmux;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum DesiredMuxSpec {
    Tmux {
        socket_name: String,
        session_name: String,
        target: String,
    },
    Cmux {
        workspace_title: String,
        workspace_description: String,
        target: String,
    },
}

impl DesiredMuxSpec {
    pub(crate) fn target(&self) -> &str {
        match self {
            Self::Tmux { target, .. } | Self::Cmux { target, .. } => target,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct DesiredBrokerSpec {
    pub(crate) role: String,
    pub(crate) window_name: String,
    pub(crate) pane_title: String,
    pub(crate) work_dir: String,
    pub(crate) launcher_path: String,
    pub(crate) pid_file: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct DesiredPeerSpec {
    pub(crate) role: String,
    pub(crate) harness: String,
    pub(crate) vendor: String,
    pub(crate) session_id: String,
    pub(crate) window_name: String,
    pub(crate) pane_title: String,
    pub(crate) work_dir: String,
    pub(crate) launcher_path: String,
    pub(crate) pid_file: String,
    pub(crate) config_marker: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct DesiredSpec {
    pub(crate) run_id: String,
    pub(crate) prefix: String,
    pub(crate) backend: Backend,
    pub(crate) scenario: Scenario,
    pub(crate) transport: TransportArg,
    pub(crate) workflows: Vec<WorkflowKind>,
    pub(crate) run_dir: String,
    pub(crate) db_path: String,
    pub(crate) host: String,
    pub(crate) timeout_seconds: u64,
    pub(crate) checkpoints: Vec<CheckpointSpec>,
    pub(crate) broker_bin: String,
    pub(crate) mux: DesiredMuxSpec,
    pub(crate) broker: DesiredBrokerSpec,
    pub(crate) peers: Vec<DesiredPeerSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PeerStartupTiming {
    pub(crate) role: String,
    pub(crate) harness: String,
    pub(crate) session_id: String,
    pub(crate) pane_spawn_ms: u64,
    pub(crate) registered_ms: u64,
    pub(crate) listener_parked_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct WorkspaceObserved {
    pub(crate) run_dir_exists: bool,
    pub(crate) db_exists: bool,
    pub(crate) broker_launcher_exists: bool,
    pub(crate) broker_port: Option<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct MuxWindow {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) pane_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct MuxPane {
    pub(crate) pane_id: String,
    pub(crate) window_name: String,
    pub(crate) title: String,
    pub(crate) role: String,
    pub(crate) pid: Option<u32>,
    pub(crate) alive: bool,
    pub(crate) dead_status: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct MuxObservedState {
    pub(crate) backend: String,
    pub(crate) target: String,
    pub(crate) server_alive: bool,
    pub(crate) session_name: String,
    pub(crate) session_exists: bool,
    pub(crate) windows: Vec<MuxWindow>,
    pub(crate) panes: Vec<MuxPane>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PidState {
    pub(crate) pid: Option<u32>,
    pub(crate) alive: bool,
    pub(crate) matches_run: bool,
    pub(crate) command: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct BrokerObserved {
    pub(crate) pid: Option<u32>,
    pub(crate) pid_alive: bool,
    pub(crate) pid_matches_run: bool,
    pub(crate) command: Option<String>,
    pub(crate) healthz_ok: bool,
    pub(crate) healthz: Option<HealthResponse>,
    pub(crate) sessions: Vec<SessionSummaryDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SqliteSessionRow {
    pub(crate) session_id: String,
    pub(crate) vendor: String,
    pub(crate) workspace: String,
    pub(crate) registered_at_ms: i64,
    pub(crate) last_seen_at_ms: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct MessageCounts {
    pub(crate) pending: u64,
    pub(crate) delivered: u64,
    pub(crate) revoked: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct SqliteSummary {
    pub(crate) sessions: Vec<SqliteSessionRow>,
    pub(crate) message_counts: MessageCounts,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PeerObserved {
    pub(crate) role: String,
    pub(crate) session_id: String,
    pub(crate) work_dir_exists: bool,
    pub(crate) config_ready: bool,
    pub(crate) pane_exists: bool,
    pub(crate) pane_alive: bool,
    pub(crate) pid: Option<u32>,
    pub(crate) pid_alive: bool,
    pub(crate) pid_matches_run: bool,
    pub(crate) registered_in_http: bool,
    pub(crate) listening_in_http: bool,
    pub(crate) registered_in_sqlite: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ObservedState {
    pub(crate) run_id: String,
    pub(crate) backend: Backend,
    pub(crate) scenario: Scenario,
    pub(crate) run_dir: String,
    pub(crate) workspace: WorkspaceObserved,
    pub(crate) mux: MuxObservedState,
    pub(crate) broker: BrokerObserved,
    pub(crate) sqlite: SqliteSummary,
    pub(crate) peers: Vec<PeerObserved>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum OpStatus {
    Satisfied,
    Pending,
}

impl OpStatus {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Satisfied => "satisfied",
            Self::Pending => "pending",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum OpKind {
    Noop,
    Create,
    Repair,
}

impl OpKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Noop => "noop",
            Self::Create => "create",
            Self::Repair => "repair",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PlanOperation {
    pub(crate) id: String,
    pub(crate) target: String,
    pub(crate) depends_on: Vec<String>,
    pub(crate) precondition: String,
    pub(crate) postcondition: String,
    pub(crate) status: OpStatus,
    pub(crate) kind: OpKind,
    pub(crate) summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PlanSummary {
    pub(crate) total_ops: usize,
    pub(crate) satisfied_ops: usize,
    pub(crate) pending_ops: usize,
    pub(crate) converged: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ReconcilePlan {
    pub(crate) run_id: String,
    pub(crate) backend: Backend,
    pub(crate) scenario: Scenario,
    pub(crate) transport: TransportArg,
    pub(crate) workflows: Vec<WorkflowKind>,
    pub(crate) checkpoints: Vec<CheckpointSpec>,
    pub(crate) operations: Vec<PlanOperation>,
    pub(crate) summary: PlanSummary,
}

pub(crate) fn pane_title_for(backend: Backend, run_id: &str, prefix: &str, role: &str) -> String {
    match backend {
        Backend::Tmux => format!("{prefix}:{role}"),
        Backend::Cmux => format!("agentelegraph-e2e ({run_id}): {role}"),
    }
}

pub(crate) fn compute_desired_spec(cfg: &RunConfig, broker_bin: &str) -> DesiredSpec {
    let prefix = cfg.prefix();
    let run_dir = cfg.run_dir.display().to_string();
    let mux = match cfg.backend {
        Backend::Tmux => DesiredMuxSpec::Tmux {
            socket_name: prefix.clone(),
            session_name: prefix.clone(),
            target: format!("tmux:{prefix}"),
        },
        Backend::Cmux => DesiredMuxSpec::Cmux {
            workspace_title: format!("agentelegraph-e2e ({})", cfg.run_id),
            workspace_description: format!(
                "agentelegraph-e2e run={} scenario={}",
                cfg.run_id,
                cfg.scenario.as_str()
            ),
            target: format!("cmux:agentelegraph-e2e ({})", cfg.run_id),
        },
    };

    let broker = DesiredBrokerSpec {
        role: "broker".to_owned(),
        window_name: "broker".to_owned(),
        pane_title: pane_title_for(cfg.backend, &cfg.run_id, &prefix, "broker"),
        work_dir: format!("{run_dir}/work-{prefix}-broker"),
        launcher_path: format!("{run_dir}/bin/{prefix}-broker"),
        pid_file: format!("{run_dir}/pids/broker.pid"),
    };

    let peers = cfg
        .peers
        .iter()
        .map(|p| DesiredPeerSpec {
            role: p.role.clone(),
            harness: p.harness.clone(),
            vendor: p.vendor.clone(),
            session_id: format!("{prefix}-{}", p.role),
            window_name: p.role.clone(),
            pane_title: pane_title_for(cfg.backend, &cfg.run_id, &prefix, &p.role),
            work_dir: format!("{run_dir}/work-{prefix}-{}", p.role),
            launcher_path: format!("{run_dir}/bin/{prefix}-{}", p.role),
            pid_file: format!("{run_dir}/pids/{}.pid", p.role),
            config_marker: format!("{run_dir}/config/ready-{}.json", p.role),
        })
        .collect();

    DesiredSpec {
        run_id: cfg.run_id.clone(),
        prefix,
        backend: cfg.backend,
        scenario: cfg.scenario,
        transport: cfg.transport,
        workflows: cfg.workflows.kinds(),
        run_dir: run_dir.clone(),
        db_path: format!("{run_dir}/broker.sqlite3"),
        host: "127.0.0.1".to_owned(),
        timeout_seconds: cfg.timeout_seconds,
        checkpoints: cfg.checkpoints.clone(),
        broker_bin: broker_bin.to_owned(),
        mux,
        broker,
        peers,
    }
}

struct OpSpec {
    id: String,
    target: String,
    depends_on: Vec<String>,
    precondition: String,
    postcondition: String,
    satisfied: bool,
    create_summary: String,
    repair_needed: bool,
}

fn make_op(spec: OpSpec) -> PlanOperation {
    let status = if spec.satisfied {
        OpStatus::Satisfied
    } else {
        OpStatus::Pending
    };
    let kind = if spec.satisfied {
        OpKind::Noop
    } else if spec.repair_needed {
        OpKind::Repair
    } else {
        OpKind::Create
    };
    let summary = if spec.satisfied {
        "Already converged".to_owned()
    } else {
        spec.create_summary
    };
    PlanOperation {
        id: spec.id,
        target: spec.target,
        depends_on: spec.depends_on,
        precondition: spec.precondition,
        postcondition: spec.postcondition,
        status,
        kind,
        summary,
    }
}

pub(crate) fn build_plan(desired: &DesiredSpec, obs: &ObservedState) -> ReconcilePlan {
    let ws_ok = obs.workspace.run_dir_exists
        && obs.workspace.broker_launcher_exists
        && obs.workspace.broker_port.is_some();
    let mux_ok = obs.mux.session_exists;
    let broker_pane = obs.mux.panes.iter().find(|p| p.role == "broker");
    let broker_pane_ok = broker_pane.is_some_and(|pane| {
        pane.title == desired.broker.pane_title && pane.alive && obs.broker.pid_alive
    });
    let broker_ready_ok = obs.broker.healthz_ok && obs.workspace.db_exists;

    let broker_health_target = match obs.workspace.broker_port {
        Some(port) => format!("http://127.0.0.1:{port}/healthz"),
        None => "http://127.0.0.1:<ephemeral>/healthz".to_owned(),
    };

    let mut operations = vec![
        make_op(OpSpec {
            id: "ensure-workspace".to_owned(),
            target: desired.run_dir.clone(),
            depends_on: Vec::new(),
            precondition: "Parent --state-dir is writable and broker binary resolves".to_owned(),
            postcondition: "Run workspace, subdirs, role symlinks, and broker.port exist"
                .to_owned(),
            satisfied: ws_ok,
            create_summary: format!(
                "Create run workspace {} and allocate loopback port",
                desired.run_dir
            ),
            repair_needed: false,
        }),
        make_op(OpSpec {
            id: "ensure-mux-session".to_owned(),
            target: desired.mux.target().to_owned(),
            depends_on: vec!["ensure-workspace".to_owned()],
            precondition: "Run workspace exists and mux binary is available".to_owned(),
            postcondition: format!(
                "Run-scoped {} target {} exists",
                desired.backend.as_str(),
                desired.mux.target()
            ),
            satisfied: mux_ok,
            create_summary: format!(
                "Create isolated {} target {}",
                desired.backend.as_str(),
                desired.mux.target()
            ),
            repair_needed: false,
        }),
        make_op(OpSpec {
            id: "ensure-pane-broker".to_owned(),
            target: "pane:broker".to_owned(),
            depends_on: vec!["ensure-mux-session".to_owned()],
            precondition: format!("Run-scoped {} target exists", desired.backend.as_str()),
            postcondition: format!(
                "Pane {} is alive and broker PID is running",
                desired.broker.pane_title
            ),
            satisfied: broker_pane_ok,
            create_summary: format!(
                "Start agentelegraph broker in pane {}",
                desired.broker.pane_title
            ),
            repair_needed: broker_pane.is_some_and(|pane| !pane.alive),
        }),
        make_op(OpSpec {
            id: "ensure-broker-ready".to_owned(),
            target: broker_health_target,
            depends_on: vec!["ensure-pane-broker".to_owned()],
            precondition: "Broker process is running in broker pane".to_owned(),
            postcondition: format!(
                "GET /healthz returns status=ok and SQLite database exists at {}",
                desired.db_path
            ),
            satisfied: broker_ready_ok,
            create_summary: "Wait for broker /healthz status=ok and SQLite schema initialization"
                .to_owned(),
            repair_needed: false,
        }),
    ];

    for p in &desired.peers {
        let po = obs.peers.iter().find(|item| item.role == p.role);
        let pane = obs.mux.panes.iter().find(|item| item.role == p.role);

        let cfg_ok = po.is_some_and(|item| item.work_dir_exists && item.config_ready);
        let peer_ok = pane.is_some_and(|item| item.alive)
            && po.is_some_and(|item| {
                item.pid_alive && item.registered_in_http && item.registered_in_sqlite
            });

        operations.push(make_op(OpSpec {
            id: format!("ensure-config-{}", p.role),
            target: p.work_dir.clone(),
            depends_on: vec!["ensure-broker-ready".to_owned()],
            precondition: "Broker port is allocated and GET /healthz returns ok".to_owned(),
            postcondition: format!(
                "Isolated git workdir and broker-scoped config exist for {}",
                p.role
            ),
            satisfied: cfg_ok,
            create_summary: format!("Create isolated git workdir and config for {}", p.role),
            repair_needed: false,
        }));
        operations.push(make_op(OpSpec {
            id: format!("ensure-pane-{}", p.role),
            target: format!("pane:{}", p.role),
            depends_on: vec![
                "ensure-mux-session".to_owned(),
                format!("ensure-config-{}", p.role),
            ],
            precondition: format!(
                "Mux session exists and isolated config exists for {}",
                p.role
            ),
            postcondition: format!(
                "Pane {} is alive and session {} is registered",
                p.pane_title, p.session_id
            ),
            satisfied: peer_ok,
            create_summary: format!(
                "Ensure mux pane and start interactive peer {}",
                p.session_id
            ),
            repair_needed: pane.is_some_and(|item| !item.alive),
        }));
    }

    let total_ops = operations.len();
    let satisfied_ops = operations
        .iter()
        .filter(|op| op.status == OpStatus::Satisfied)
        .count();
    let pending_ops = total_ops - satisfied_ops;

    ReconcilePlan {
        run_id: desired.run_id.clone(),
        backend: desired.backend,
        scenario: desired.scenario,
        transport: desired.transport,
        workflows: desired.workflows.clone(),
        checkpoints: desired.checkpoints.clone(),
        operations,
        summary: PlanSummary {
            total_ops,
            satisfied_ops,
            pending_ops,
            converged: pending_ops == 0,
        },
    }
}

pub(crate) fn render_plan_human(plan: &ReconcilePlan, checkpoints_raw: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "Plan: agentelegraph-e2e (run-id: {}, backend: {}, scenario: {}, transport: {}, workflows: {})\n",
        plan.run_id,
        plan.backend.as_str(),
        plan.scenario.as_str(),
        plan.transport.as_str(),
        plan.workflows
            .iter()
            .map(|w| w.as_str())
            .collect::<Vec<_>>()
            .join(",")
    ));
    if !checkpoints_raw.is_empty() {
        out.push_str(&format!("Checkpoints: 0s (initial), {checkpoints_raw}\n"));
    }
    out.push_str(&format!(
        "Summary: total={} satisfied={} pending={} converged={}\n\n",
        plan.summary.total_ops,
        plan.summary.satisfied_ops,
        plan.summary.pending_ops,
        plan.summary.converged
    ));
    for op in &plan.operations {
        out.push_str(&format!(
            "  - [{}/{}] {} ({})\n",
            op.status.as_str(),
            op.kind.as_str(),
            op.id,
            op.target
        ));
        out.push_str(&format!("      action:       {}\n", op.summary));
        if !op.depends_on.is_empty() {
            out.push_str(&format!(
                "      depends_on:   {}\n",
                op.depends_on.join(", ")
            ));
        }
        out.push_str(&format!("      precondition: {}\n", op.precondition));
        out.push_str(&format!("      postcondition: {}\n", op.postcondition));
    }
    out
}

pub(crate) fn render_observe_human(obs: &ObservedState) -> String {
    let mut out = String::new();
    let port_display = obs
        .workspace
        .broker_port
        .map_or_else(|| "none".to_owned(), |p| p.to_string());
    let broker_pid_display = obs
        .broker
        .pid
        .map_or_else(|| "none".to_owned(), |p| p.to_string());

    out.push_str(&format!(
        "Observed: agentelegraph-e2e (run-id: {}, backend: {}, scenario: {})\n",
        obs.run_id,
        obs.backend.as_str(),
        obs.scenario.as_str()
    ));
    out.push_str(&format!(
        "  run_dir:    {} (exists={})\n",
        obs.run_dir, obs.workspace.run_dir_exists
    ));
    out.push_str(&format!(
        "  mux:        {} (server_alive={}, session_exists={})\n",
        obs.mux.target, obs.mux.server_alive, obs.mux.session_exists
    ));
    out.push_str(&format!(
        "  broker:     port={} healthz_ok={} pid={} alive={}\n",
        port_display, obs.broker.healthz_ok, broker_pid_display, obs.broker.pid_alive
    ));
    for peer in &obs.peers {
        let pid_display = peer
            .pid
            .map_or_else(|| "none".to_owned(), |p| p.to_string());
        out.push_str(&format!(
            "  peer {:<10} session={} pane_alive={} pid={} http={} sqlite={}\n",
            peer.role,
            peer.session_id,
            peer.pane_alive,
            pid_display,
            peer.registered_in_http,
            peer.registered_in_sqlite
        ));
    }
    out
}

pub(crate) fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub(crate) fn find_on_path(binary: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

pub(crate) fn resolve_broker_bin_optional(
    broker_bin_opt: Option<&str>,
) -> Result<String, DriverError> {
    if let Some(raw) = broker_bin_opt {
        if raw.contains('/') {
            let p = Path::new(raw);
            if is_executable_file(p) {
                return Ok(canonicalize_missing(p).display().to_string());
            }
            return Err(DriverError::Runtime(format!(
                "--broker-bin is not executable: {raw}"
            )));
        }
        if let Some(found) = find_on_path(raw) {
            return Ok(canonicalize_missing(&found).display().to_string());
        }
        return Err(DriverError::Runtime(format!(
            "--broker-bin not found on PATH: {raw}"
        )));
    }

    if let Some(found) = find_on_path("agentelegraph") {
        Ok(canonicalize_missing(&found).display().to_string())
    } else {
        Ok("agentelegraph".to_owned())
    }
}

pub(crate) fn require_broker_bin_ready(resolved: &str) -> Result<PathBuf, DriverError> {
    if resolved == "agentelegraph" {
        let found = find_on_path("agentelegraph").ok_or_else(|| {
            DriverError::Runtime(
                "agentelegraph binary not found on PATH (pass --broker-bin <path>)".to_owned(),
            )
        })?;
        return Ok(canonicalize_missing(&found));
    }
    let path = Path::new(resolved);
    if !is_executable_file(path) {
        return Err(DriverError::Runtime(format!(
            "broker binary is not executable: {resolved}"
        )));
    }
    Ok(canonicalize_missing(path))
}

pub(crate) fn elapsed_ms(since: tokio::time::Instant) -> u64 {
    u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX)
}

pub(crate) fn send_signal_to_pid(pid: u32, force: bool) {
    #[cfg(unix)]
    {
        let Ok(raw_pid) = i32::try_from(pid) else {
            return;
        };
        let Some(rpid) = rustix::process::Pid::from_raw(raw_pid) else {
            return;
        };
        let sig = if force {
            rustix::process::Signal::KILL
        } else {
            rustix::process::Signal::TERM
        };
        let _ = rustix::process::kill_process(rpid, sig);
    }
    #[cfg(not(unix))]
    {
        let _ = (pid, force);
    }
}

pub(crate) fn pid_is_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(raw_pid) = i32::try_from(pid) else {
            return false;
        };
        let Some(rpid) = rustix::process::Pid::from_raw(raw_pid) else {
            return false;
        };
        rustix::process::test_kill_process(rpid).is_ok()
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

pub(crate) fn resolve_ps_bin() -> Option<PathBuf> {
    if let Some(found) = find_on_path("ps") {
        return Some(found);
    }
    for candidate in ["/bin/ps", "/usr/bin/ps"] {
        let path = Path::new(candidate);
        if is_executable_file(path) {
            return Some(path.to_path_buf());
        }
    }
    None
}

pub(crate) fn read_process_cmdline(pid: u32) -> Option<String> {
    let ps_bin = resolve_ps_bin()?;
    let output = Command::new(ps_bin)
        .args(["-o", "command=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if text.is_empty() { None } else { Some(text) }
}

pub(crate) fn read_pid_file(pid_file: &Path) -> Option<u32> {
    let raw = std::fs::read_to_string(pid_file).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    trimmed.parse::<u32>().ok()
}

pub(crate) fn read_pid_state(pid_file: &Path, run_id: &str) -> PidState {
    let Some(pid) = read_pid_file(pid_file) else {
        return PidState {
            pid: None,
            alive: false,
            matches_run: false,
            command: None,
        };
    };
    let alive = pid_is_alive(pid);
    let command = read_process_cmdline(pid);
    let needle = format!("agentelegraph-e2e-{run_id}");
    let matches_run = command.as_deref().is_some_and(|cmd| cmd.contains(&needle));
    PidState {
        pid: Some(pid),
        alive,
        matches_run,
        command,
    }
}

pub(crate) fn read_broker_port(run_dir: &Path) -> Option<u16> {
    let raw = std::fs::read_to_string(run_dir.join("broker.port")).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    trimmed.parse::<u16>().ok()
}

pub(crate) fn query_sqlite_summary(db_path: &Path) -> SqliteSummary {
    if !db_path.is_file() {
        return SqliteSummary::default();
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(conn) = Connection::open_with_flags(db_path, flags) else {
        return SqliteSummary::default();
    };

    let sessions = conn
        .prepare(
            "SELECT session_id, vendor, workspace, registered_at_ms, last_seen_at_ms \
             FROM sessions ORDER BY session_id ASC",
        )
        .ok()
        .and_then(|mut stmt| {
            stmt.query_map([], |row| {
                Ok(SqliteSessionRow {
                    session_id: row.get(0)?,
                    vendor: row.get(1)?,
                    workspace: row.get(2)?,
                    registered_at_ms: row.get(3)?,
                    last_seen_at_ms: row.get(4)?,
                })
            })
            .ok()
            .map(|rows| rows.filter_map(Result::ok).collect())
        })
        .unwrap_or_default();

    let mut counts_map: BTreeMap<String, u64> = BTreeMap::new();
    if let Ok(mut stmt) = conn
        .prepare("SELECT delivery_state, COUNT(*) AS count FROM messages GROUP BY delivery_state")
        && let Ok(rows) = stmt.query_map([], |row| {
            let state: String = row.get(0)?;
            let count: i64 = row.get(1)?;
            Ok((state, u64::try_from(count).unwrap_or(0)))
        })
    {
        for (state, count) in rows.flatten() {
            counts_map.insert(state, count);
        }
    }

    let message_counts = MessageCounts {
        pending: counts_map.get("pending").copied().unwrap_or(0),
        delivered: counts_map.get("delivered").copied().unwrap_or(0),
        revoked: counts_map.get("revoked").copied().unwrap_or(0),
    };

    SqliteSummary {
        sessions,
        message_counts,
    }
}

/// Returns `(last_seen_at_ms, exited_at_ms)` for `session_id` from SQLite, if present.
pub(crate) fn query_sqlite_session_liveness(
    db_path: &Path,
    session_id: &str,
) -> Option<(i64, Option<i64>)> {
    if !db_path.is_file() {
        return None;
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(db_path, flags).ok()?;
    conn.query_row(
        "SELECT last_seen_at_ms, exited_at_ms FROM sessions WHERE session_id = ?1",
        [session_id],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<i64>>(1)?)),
    )
    .ok()
}

/// Returns `(created_at_ms, delivered_at_ms)` for the most recent delivered message matching
/// `(from_session, to_session, body_like)`.
pub(crate) fn query_sqlite_delivered_message_timing(
    db_path: &Path,
    from_session: &str,
    to_session: &str,
    body_like: &str,
) -> Option<(i64, i64)> {
    if !db_path.is_file() {
        return None;
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(db_path, flags).ok()?;
    conn.query_row(
        "SELECT created_at_ms, delivered_at_ms FROM messages \
         WHERE from_session = ?1 AND to_session = ?2 AND delivery_state = 'delivered' \
           AND delivered_at_ms IS NOT NULL AND body LIKE ?3 \
         ORDER BY id DESC LIMIT 1",
        rusqlite::params![from_session, to_session, body_like],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
    )
    .ok()
}

/// Returns true if `session_id` currently reports `status == RecipientStatus::Listening` on `GET /sessions`.
pub(crate) fn session_is_listening(sessions: &[SessionSummaryDto], session_id: &str) -> bool {
    sessions.iter().any(|s| {
        s.session_id.as_str() == session_id && s.status == Some(RecipientStatus::Listening)
    })
}

pub(crate) fn mux_observe_for(cfg: &RunConfig) -> MuxObservedState {
    match cfg.backend {
        Backend::Tmux => mux_tmux::observe(&cfg.run_id),
        Backend::Cmux => mux_cmux::observe(&cfg.run_id, &cfg.run_dir),
    }
}

pub(crate) async fn observe_state(cfg: &RunConfig, desired: &DesiredSpec) -> ObservedState {
    let run_dir_exists = cfg.run_dir.is_dir();
    let db_path = Path::new(&desired.db_path);
    let db_exists = db_path.is_file();
    let broker_launcher_path = Path::new(&desired.broker.launcher_path);
    let broker_launcher_exists = broker_launcher_path.symlink_metadata().is_ok()
        && (broker_launcher_path.is_symlink() || is_executable_file(broker_launcher_path));
    let broker_port = read_broker_port(&cfg.run_dir);

    let workspace = WorkspaceObserved {
        run_dir_exists,
        db_exists,
        broker_launcher_exists,
        broker_port,
    };

    let mux = mux_observe_for(cfg);
    let broker_pid_state = read_pid_state(Path::new(&desired.broker.pid_file), &cfg.run_id);

    let (healthz_ok, healthz, sessions_http) = if let Some(port) = broker_port {
        let base_url = format!("http://127.0.0.1:{port}");
        if let Ok(client) = BrokerClient::from_base_url(base_url, Duration::from_secs(2)) {
            match client.healthz().await {
                Ok(reply) if reply.is_healthy() => {
                    let sessions = match client.sessions().await {
                        Ok(resp) => resp.body.map(|b| b.sessions).unwrap_or_default(),
                        Err(_) => Vec::new(),
                    };
                    (true, Some(reply.body), sessions)
                }
                _ => (false, None, Vec::new()),
            }
        } else {
            (false, None, Vec::new())
        }
    } else {
        (false, None, Vec::new())
    };

    let broker = BrokerObserved {
        pid: broker_pid_state.pid,
        pid_alive: broker_pid_state.alive,
        pid_matches_run: broker_pid_state.matches_run,
        command: broker_pid_state.command,
        healthz_ok,
        healthz,
        sessions: sessions_http,
    };

    let sqlite = query_sqlite_summary(db_path);

    let peers = desired
        .peers
        .iter()
        .map(|p| {
            let work_dir_exists = Path::new(&p.work_dir).is_dir();
            let config_ready = Path::new(&p.config_marker).is_file();
            let pid_state = read_pid_state(Path::new(&p.pid_file), &cfg.run_id);
            let matching_pane = mux.panes.iter().find(|pane| pane.role == p.role);
            let pane_exists = matching_pane.is_some();
            let pane_alive = matching_pane.is_some_and(|pane| pane.alive);
            let registered_in_http = broker
                .sessions
                .iter()
                .any(|s| s.session_id.as_str() == p.session_id);
            let listening_in_http = session_is_listening(&broker.sessions, &p.session_id);
            let registered_in_sqlite = sqlite.sessions.iter().any(|s| s.session_id == p.session_id);

            PeerObserved {
                role: p.role.clone(),
                session_id: p.session_id.clone(),
                work_dir_exists,
                config_ready,
                pane_exists,
                pane_alive,
                pid: pid_state.pid,
                pid_alive: pid_state.alive,
                pid_matches_run: pid_state.matches_run,
                registered_in_http,
                listening_in_http,
                registered_in_sqlite,
            }
        })
        .collect();

    ObservedState {
        run_id: desired.run_id.clone(),
        backend: desired.backend,
        scenario: desired.scenario,
        run_dir: desired.run_dir.clone(),
        workspace,
        mux,
        broker,
        sqlite,
        peers,
    }
}

pub(crate) fn to_pretty_json<T: Serialize>(value: &T) -> Result<String, DriverError> {
    serde_json::to_string_pretty(value)
        .map_err(|err| DriverError::Runtime(format!("JSON serialization failed: {err}")))
}

pub(crate) fn to_compact_json<T: Serialize>(value: &T) -> Result<String, DriverError> {
    serde_json::to_string(value)
        .map_err(|err| DriverError::Runtime(format!("JSON serialization failed: {err}")))
}

pub(crate) fn value_to_pretty_json(value: &Value) -> Result<String, DriverError> {
    serde_json::to_string_pretty(value)
        .map_err(|err| DriverError::Runtime(format!("JSON serialization failed: {err}")))
}
