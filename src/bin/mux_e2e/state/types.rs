//! Desired, observed, and plan data types with wire-compatible serde representations.

use std::path::PathBuf;

use agentelegraph::core::SessionQueryRow;
use agentelegraph::protocol::http::HealthResponse;
use serde::{Deserialize, Serialize};

use crate::cli::{Backend, CheckpointSpec, PeerHarness, Scenario, TransportArg, WorkflowKind};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum DesiredMuxSpec {
    Tmux {
        socket_name: String,
        session_name: String,
        target: String,
    },
}

impl DesiredMuxSpec {
    pub(crate) fn target(&self) -> &str {
        match self {
            Self::Tmux { target, .. } => target,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct DesiredBrokerSpec {
    pub(crate) role: String,
    pub(crate) window_name: String,
    pub(crate) pane_title: String,
    pub(crate) work_dir: PathBuf,
    pub(crate) launcher_path: PathBuf,
    pub(crate) pid_file: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct DesiredPeerSpec {
    pub(crate) role: String,
    pub(crate) harness: PeerHarness,
    pub(crate) vendor: String,
    pub(crate) session_id: String,
    pub(crate) window_name: String,
    pub(crate) pane_title: String,
    pub(crate) work_dir: PathBuf,
    pub(crate) launcher_path: PathBuf,
    pub(crate) pid_file: PathBuf,
    pub(crate) config_marker: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct DesiredSpec {
    pub(crate) run_id: String,
    pub(crate) prefix: String,
    pub(crate) backend: Backend,
    pub(crate) scenario: Scenario,
    pub(crate) transport: TransportArg,
    pub(crate) workflows: Vec<WorkflowKind>,
    pub(crate) run_dir: PathBuf,
    pub(crate) db_path: PathBuf,
    pub(crate) host: String,
    pub(crate) timeout_seconds: u64,
    pub(crate) checkpoints: Vec<CheckpointSpec>,
    pub(crate) broker_bin: PathBuf,
    pub(crate) mux: DesiredMuxSpec,
    pub(crate) broker: DesiredBrokerSpec,
    pub(crate) peers: Vec<DesiredPeerSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PeerStartupTiming {
    pub(crate) role: String,
    pub(crate) harness: PeerHarness,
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

/// Lifecycle state of a multiplexer pane (alive vs exited with optional exit code).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PaneLiveness {
    Alive,
    Dead { exit_status: Option<i32> },
}

impl PaneLiveness {
    pub(crate) const fn is_alive(self) -> bool {
        matches!(self, Self::Alive)
    }

    #[cfg(test)]
    pub(crate) const fn dead_status(self) -> Option<i32> {
        match self {
            Self::Alive => None,
            Self::Dead { exit_status } => exit_status,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct PaneLivenessWire {
    alive: bool,
    dead_status: Option<i32>,
}

impl Serialize for PaneLiveness {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let wire = match *self {
            Self::Alive => PaneLivenessWire {
                alive: true,
                dead_status: None,
            },
            Self::Dead { exit_status } => PaneLivenessWire {
                alive: false,
                dead_status: exit_status,
            },
        };
        wire.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PaneLiveness {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let wire = PaneLivenessWire::deserialize(deserializer)?;
        Ok(if wire.alive {
            Self::Alive
        } else {
            Self::Dead {
                exit_status: wire.dead_status,
            }
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct MuxPane {
    pub(crate) pane_id: String,
    pub(crate) window_name: String,
    pub(crate) title: String,
    pub(crate) role: String,
    pub(crate) pid: Option<u32>,
    #[serde(flatten)]
    pub(crate) liveness: PaneLiveness,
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

/// Observed status of a PID-file-tracked process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProcessStatus {
    /// No valid PID file exists.
    Missing,
    /// PID file recorded `pid`, but the process is no longer alive.
    Exited { pid: u32 },
    /// Process `pid` is alive with optional command line inspection.
    Running {
        pid: u32,
        matches_run: bool,
        command: Option<String>,
    },
}

impl ProcessStatus {
    pub(crate) const fn pid(&self) -> Option<u32> {
        match self {
            Self::Missing => None,
            Self::Exited { pid } | Self::Running { pid, .. } => Some(*pid),
        }
    }

    pub(crate) const fn is_alive(&self) -> bool {
        matches!(self, Self::Running { .. })
    }

    pub(crate) const fn matches_run(&self) -> bool {
        matches!(
            self,
            Self::Running {
                matches_run: true,
                ..
            }
        )
    }

    pub(crate) fn command(&self) -> Option<&str> {
        match self {
            Self::Missing | Self::Exited { .. } => None,
            Self::Running { command, .. } => command.as_deref(),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct BrokerProcessWire {
    pid: Option<u32>,
    pid_alive: bool,
    pid_matches_run: bool,
    command: Option<String>,
}

impl Serialize for ProcessStatus {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let wire = BrokerProcessWire {
            pid: self.pid(),
            pid_alive: self.is_alive(),
            pid_matches_run: self.matches_run(),
            command: self.command().map(ToOwned::to_owned),
        };
        wire.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ProcessStatus {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let wire = BrokerProcessWire::deserialize(deserializer)?;
        Ok(match (wire.pid, wire.pid_alive) {
            (Some(pid), true) => Self::Running {
                pid,
                matches_run: wire.pid_matches_run,
                command: wire.command,
            },
            (Some(pid), false) => Self::Exited { pid },
            (None, _) => Self::Missing,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct BrokerObserved {
    #[serde(flatten)]
    pub(crate) process: ProcessStatus,
    pub(crate) healthz_ok: bool,
    pub(crate) healthz: Option<HealthResponse>,
    pub(crate) sessions: Vec<SessionQueryRow>,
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

#[derive(Debug, Clone)]
pub(crate) struct PeerObserved {
    pub(crate) role: String,
    pub(crate) session_id: String,
    pub(crate) work_dir_exists: bool,
    pub(crate) config_ready: bool,
    pub(crate) pane: Option<PaneLiveness>,
    pub(crate) process: ProcessStatus,
    pub(crate) registered_in_http: bool,
    pub(crate) listening_in_http: bool,
    pub(crate) registered_in_sqlite: bool,
}

impl PeerObserved {
    pub(crate) const fn pane_alive(&self) -> bool {
        matches!(self.pane, Some(PaneLiveness::Alive))
    }
}

#[derive(Serialize, Deserialize)]
struct PeerObservedWire {
    role: String,
    session_id: String,
    work_dir_exists: bool,
    config_ready: bool,
    pane_exists: bool,
    pane_alive: bool,
    pid: Option<u32>,
    pid_alive: bool,
    pid_matches_run: bool,
    registered_in_http: bool,
    listening_in_http: bool,
    registered_in_sqlite: bool,
}

impl Serialize for PeerObserved {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let wire = PeerObservedWire {
            role: self.role.clone(),
            session_id: self.session_id.clone(),
            work_dir_exists: self.work_dir_exists,
            config_ready: self.config_ready,
            pane_exists: self.pane.is_some(),
            pane_alive: self.pane_alive(),
            pid: self.process.pid(),
            pid_alive: self.process.is_alive(),
            pid_matches_run: self.process.matches_run(),
            registered_in_http: self.registered_in_http,
            listening_in_http: self.listening_in_http,
            registered_in_sqlite: self.registered_in_sqlite,
        };
        wire.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PeerObserved {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let wire = PeerObservedWire::deserialize(deserializer)?;
        let pane = if wire.pane_exists {
            Some(if wire.pane_alive {
                PaneLiveness::Alive
            } else {
                PaneLiveness::Dead { exit_status: None }
            })
        } else {
            None
        };
        let process = match (wire.pid, wire.pid_alive) {
            (Some(pid), true) => ProcessStatus::Running {
                pid,
                matches_run: wire.pid_matches_run,
                command: None,
            },
            (Some(pid), false) => ProcessStatus::Exited { pid },
            (None, _) => ProcessStatus::Missing,
        };
        Ok(Self {
            role: wire.role,
            session_id: wire.session_id,
            work_dir_exists: wire.work_dir_exists,
            config_ready: wire.config_ready,
            pane,
            process,
            registered_in_http: wire.registered_in_http,
            listening_in_http: wire.listening_in_http,
            registered_in_sqlite: wire.registered_in_sqlite,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ObservedState {
    pub(crate) run_id: String,
    pub(crate) backend: Backend,
    pub(crate) scenario: Scenario,
    pub(crate) run_dir: PathBuf,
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
