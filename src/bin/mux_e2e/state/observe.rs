//! Live filesystem, process, SQLite, HTTP, and multiplexer observation helpers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use agentelegraph::client::BrokerClient;
use agentelegraph::core::{Query, QueryResponse, RecipientStatus, SessionQueryRow};
use agentelegraph::util::path::{find_on_path, is_executable_file};
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use serde_json::Value;

use crate::cli::{Backend, DriverError, RunConfig, canonicalize_missing};
use crate::mux_tmux;

use super::types::{
    BrokerObserved, DesiredSpec, MessageCounts, MuxObservedState, ObservedState, PeerObserved,
    ProcessStatus, SqliteSessionRow, SqliteSummary, WorkspaceObserved,
};

pub(crate) fn resolve_broker_bin_optional(
    broker_bin_opt: Option<&str>,
) -> Result<PathBuf, DriverError> {
    if let Some(raw) = broker_bin_opt {
        if raw.contains('/') {
            let p = Path::new(raw);
            if is_executable_file(p) {
                return Ok(canonicalize_missing(p));
            }
            return Err(DriverError::Runtime(format!(
                "--broker-bin is not executable: {raw}"
            )));
        }
        if let Some(found) = find_on_path(raw) {
            return Ok(canonicalize_missing(&found));
        }
        return Err(DriverError::Runtime(format!(
            "--broker-bin not found on PATH: {raw}"
        )));
    }

    if let Some(found) = find_on_path("agentelegraph") {
        Ok(canonicalize_missing(&found))
    } else {
        Ok(PathBuf::from("agentelegraph"))
    }
}

pub(crate) fn require_broker_bin_ready(resolved: &Path) -> Result<PathBuf, DriverError> {
    if resolved == Path::new("agentelegraph") {
        let found = find_on_path("agentelegraph").ok_or_else(|| {
            DriverError::Runtime(
                "agentelegraph binary not found on PATH (pass --broker-bin <path>)".to_owned(),
            )
        })?;
        return Ok(canonicalize_missing(&found));
    }
    if !is_executable_file(resolved) {
        return Err(DriverError::Runtime(format!(
            "broker binary is not executable: {}",
            resolved.display()
        )));
    }
    Ok(canonicalize_missing(resolved))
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

pub(crate) fn read_pid_state(pid_file: &Path, run_id: &str) -> ProcessStatus {
    let Some(pid) = read_pid_file(pid_file) else {
        return ProcessStatus::Missing;
    };
    if !pid_is_alive(pid) {
        return ProcessStatus::Exited { pid };
    }
    let command = read_process_cmdline(pid);
    let needle = format!("agentelegraph-e2e-{run_id}");
    let matches_run = command.as_deref().is_some_and(|cmd| cmd.contains(&needle));
    ProcessStatus::Running {
        pid,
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

/// Fetches active sessions from the broker via `POST /query`.
pub(crate) async fn query_active_sessions(
    client: &BrokerClient,
) -> Result<Vec<SessionQueryRow>, String> {
    let resp = client
        .query(&Query::default())
        .await
        .map_err(|err| format!("POST /query failed: {err}"))?;
    let envelope = resp
        .body
        .map_err(|err| format!("POST /query error: {}", err.error))?;
    match envelope.data {
        QueryResponse::Sessions(sessions) => Ok(sessions),
        other @ (QueryResponse::Messages(_)
        | QueryResponse::Threads(_)
        | QueryResponse::Summary(_)) => Err(format!("unexpected POST /query view: {other:?}")),
    }
}

/// Returns true if `session_id` currently reports `status == RecipientStatus::Listening` on `POST /query`.
pub(crate) fn session_is_listening(sessions: &[SessionQueryRow], session_id: &str) -> bool {
    sessions
        .iter()
        .any(|s| s.session_id.as_str() == session_id && s.status == RecipientStatus::Listening)
}

pub(crate) fn mux_observe_for(cfg: &RunConfig) -> MuxObservedState {
    match cfg.backend {
        Backend::Tmux => mux_tmux::observe(&cfg.run_id),
    }
}

pub(crate) async fn observe_state(cfg: &RunConfig, desired: &DesiredSpec) -> ObservedState {
    let run_dir_exists = cfg.run_dir.is_dir();
    let db_path = desired.db_path.as_path();
    let db_exists = db_path.is_file();
    let broker_launcher_path = desired.broker.launcher_path.as_path();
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
    let broker_process = read_pid_state(&desired.broker.pid_file, &cfg.run_id);

    let (healthz_ok, healthz, sessions_http) = if let Some(port) = broker_port {
        let base_url = format!("http://127.0.0.1:{port}");
        if let Ok(client) = BrokerClient::from_base_url(base_url, Duration::from_secs(2)) {
            match client.healthz().await {
                Ok(reply) if reply.is_healthy() => {
                    let sessions = query_active_sessions(&client).await.unwrap_or_default();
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
        process: broker_process,
        healthz_ok,
        healthz,
        sessions: sessions_http,
    };

    let sqlite = query_sqlite_summary(db_path);

    let peers = desired
        .peers
        .iter()
        .map(|p| {
            let work_dir_exists = p.work_dir.is_dir();
            let config_ready = p.config_marker.is_file();
            let process = read_pid_state(&p.pid_file, &cfg.run_id);
            let pane = mux
                .panes
                .iter()
                .find(|pane| pane.role == p.role)
                .map(|pane| pane.liveness);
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
                pane,
                process,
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
