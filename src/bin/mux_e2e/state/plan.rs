//! Pure desired-spec computation, reconciliation planning, and human-readable rendering.

use std::path::Path;

use crate::cli::{Backend, RunConfig};

use super::types::{
    DesiredBrokerSpec, DesiredMuxSpec, DesiredPeerSpec, DesiredSpec, ObservedState, OpKind,
    OpStatus, PlanOperation, PlanSummary, ReconcilePlan,
};

pub(crate) fn pane_title_for(backend: Backend, _run_id: &str, prefix: &str, role: &str) -> String {
    match backend {
        Backend::Tmux => format!("{prefix}:{role}"),
    }
}

pub(crate) fn compute_desired_spec(cfg: &RunConfig, broker_bin: &Path) -> DesiredSpec {
    let prefix = cfg.prefix();
    let run_dir = &cfg.run_dir;
    let mux = match cfg.backend {
        Backend::Tmux => DesiredMuxSpec::Tmux {
            socket_name: prefix.clone(),
            session_name: prefix.clone(),
            target: format!("tmux:{prefix}"),
        },
    };

    let broker = DesiredBrokerSpec {
        role: "broker".to_owned(),
        window_name: "broker".to_owned(),
        pane_title: pane_title_for(cfg.backend, &cfg.run_id, &prefix, "broker"),
        work_dir: run_dir.join(format!("work-{prefix}-broker")),
        launcher_path: run_dir.join("bin").join(format!("{prefix}-broker")),
        pid_file: run_dir.join("pids").join("broker.pid"),
    };

    let peers = cfg
        .peers
        .iter()
        .map(|p| DesiredPeerSpec {
            role: p.role.clone(),
            harness: p.harness,
            vendor: p.vendor.clone(),
            session_id: format!("{prefix}-{}", p.role),
            window_name: p.role.clone(),
            pane_title: pane_title_for(cfg.backend, &cfg.run_id, &prefix, &p.role),
            work_dir: run_dir.join(format!("work-{prefix}-{}", p.role)),
            launcher_path: run_dir.join("bin").join(format!("{prefix}-{}", p.role)),
            pid_file: run_dir.join("pids").join(format!("{}.pid", p.role)),
            config_marker: run_dir
                .join("config")
                .join(format!("ready-{}.json", p.role)),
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
        db_path: run_dir.join("broker.sqlite3"),
        host: "127.0.0.1".to_owned(),
        timeout_seconds: cfg.timeout_seconds,
        checkpoints: cfg.checkpoints.clone(),
        broker_bin: broker_bin.to_path_buf(),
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
        pane.title == desired.broker.pane_title
            && pane.liveness.is_alive()
            && obs.broker.process.is_alive()
    });
    let broker_ready_ok = obs.broker.healthz_ok && obs.workspace.db_exists;

    let broker_health_target = match obs.workspace.broker_port {
        Some(port) => format!("http://127.0.0.1:{port}/healthz"),
        None => "http://127.0.0.1:<ephemeral>/healthz".to_owned(),
    };

    let mut operations = vec![
        make_op(OpSpec {
            id: "ensure-workspace".to_owned(),
            target: desired.run_dir.display().to_string(),
            depends_on: Vec::new(),
            precondition: "Parent --state-dir is writable and broker binary resolves".to_owned(),
            postcondition: "Run workspace, subdirs, role symlinks, and broker.port exist"
                .to_owned(),
            satisfied: ws_ok,
            create_summary: format!(
                "Create run workspace {} and allocate loopback port",
                desired.run_dir.display()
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
            repair_needed: broker_pane.is_some_and(|pane| !pane.liveness.is_alive()),
        }),
        make_op(OpSpec {
            id: "ensure-broker-ready".to_owned(),
            target: broker_health_target,
            depends_on: vec!["ensure-pane-broker".to_owned()],
            precondition: "Broker process is running in broker pane".to_owned(),
            postcondition: format!(
                "GET /healthz returns status=ok and SQLite database exists at {}",
                desired.db_path.display()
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
        let peer_ok = pane.is_some_and(|item| item.liveness.is_alive())
            && po.is_some_and(|item| {
                item.process.is_alive() && item.registered_in_http && item.registered_in_sqlite
            });

        operations.push(make_op(OpSpec {
            id: format!("ensure-config-{}", p.role),
            target: p.work_dir.display().to_string(),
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
            repair_needed: pane.is_some_and(|item| !item.liveness.is_alive()),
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
        .process
        .pid()
        .map_or_else(|| "none".to_owned(), |p| p.to_string());

    out.push_str(&format!(
        "Observed: agentelegraph-e2e (run-id: {}, backend: {}, scenario: {})\n",
        obs.run_id,
        obs.backend.as_str(),
        obs.scenario.as_str()
    ));
    out.push_str(&format!(
        "  run_dir:    {} (exists={})\n",
        obs.run_dir.display(),
        obs.workspace.run_dir_exists
    ));
    out.push_str(&format!(
        "  mux:        {} (server_alive={}, session_exists={})\n",
        obs.mux.target, obs.mux.server_alive, obs.mux.session_exists
    ));
    out.push_str(&format!(
        "  broker:     port={} healthz_ok={} pid={} alive={}\n",
        port_display,
        obs.broker.healthz_ok,
        broker_pid_display,
        obs.broker.process.is_alive()
    ));
    for peer in &obs.peers {
        let pid_display = peer
            .process
            .pid()
            .map_or_else(|| "none".to_owned(), |p| p.to_string());
        out.push_str(&format!(
            "  peer {:<10} session={} pane_alive={} pid={} http={} sqlite={}\n",
            peer.role,
            peer.session_id,
            peer.pane_alive(),
            pid_display,
            peer.registered_in_http,
            peer.registered_in_sqlite
        ));
    }
    out
}
