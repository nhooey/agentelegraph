use std::path::Path;
use std::time::Duration;

use agentelegraph::client::BrokerClient;
use rusqlite::{Connection, OpenFlags};
use tokio::time::Instant;

use crate::cli::{DriverError, RunConfig};
use crate::live_verify::{AckToolsCheck, check_ack_tools_screen};
use crate::reconcile::mux_capture_screen;
use crate::state::{
    DesiredSpec, query_sqlite_delivered_message_timing, read_broker_port, session_is_listening,
};

/// Classification of a live peer's captured PTY screen while awaiting `ACK_TOOLS=`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AckScreenState {
    Complete,
    MissingPrefix,
    Incomplete { error: String },
}

impl AckScreenState {
    pub(crate) fn from_check(check: &AckToolsCheck) -> Self {
        if check.ok {
            Self::Complete
        } else if check.matched.is_empty()
            && check
                .error
                .as_deref()
                .is_some_and(|msg| msg.starts_with("missing ACK_TOOLS="))
        {
            Self::MissingPrefix
        } else {
            Self::Incomplete {
                error: check.error.clone().unwrap_or_else(|| {
                    format!(
                        "ACK_TOOLS= output missing required tools: {}",
                        check.missing.join(", ")
                    )
                }),
            }
        }
    }
}

/// Lifecycle phase of waiting for a live peer's `ACK_TOOLS=` audit line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AckWaitPhase {
    WaitingForAck,
    GracePeriod { grace_deadline: Instant },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AckWaitStep {
    Continue(AckWaitPhase),
    Verified,
    Failed(String),
    TimedOut,
}

pub(super) const ACK_INCOMPLETE_GRACE_WINDOW: Duration = Duration::from_secs(8);

pub(crate) fn step_ack_wait(
    phase: AckWaitPhase,
    screen_state: AckScreenState,
    now: Instant,
    overall_deadline: Instant,
    grace_window: Duration,
) -> AckWaitStep {
    match screen_state {
        AckScreenState::Complete => AckWaitStep::Verified,
        AckScreenState::Incomplete { error } => {
            let grace_deadline = match phase {
                AckWaitPhase::WaitingForAck => now + grace_window,
                AckWaitPhase::GracePeriod { grace_deadline } => grace_deadline,
            };
            if now >= grace_deadline || now >= overall_deadline {
                AckWaitStep::Failed(error)
            } else {
                AckWaitStep::Continue(AckWaitPhase::GracePeriod { grace_deadline })
            }
        }
        AckScreenState::MissingPrefix => {
            if now >= overall_deadline {
                AckWaitStep::TimedOut
            } else {
                AckWaitStep::Continue(phase)
            }
        }
    }
}

pub(super) async fn dump_failure_diagnostics(cfg: &RunConfig, desired: &DesiredSpec) {
    if let Some(port) = read_broker_port(&cfg.run_dir)
        && let Ok(client) =
            BrokerClient::from_base_url(format!("http://127.0.0.1:{port}"), Duration::from_secs(2))
        && let Ok(resp) = client.sessions().await
        && let Ok(body) = resp.body
        && let Ok(raw) = serde_json::to_string_pretty(&body)
    {
        eprintln!("=== diagnostic GET /sessions ===\n{raw}");
    }

    if let Ok(screen) = mux_capture_screen(cfg, "broker")
        && !screen.is_empty()
    {
        eprintln!("=== diagnostic pane capture (broker) ===\n{screen}");
    }
    for peer in &desired.peers {
        if let Ok(screen) = mux_capture_screen(cfg, &peer.role)
            && !screen.is_empty()
        {
            eprintln!("=== diagnostic pane capture ({}) ===\n{screen}", peer.role);
        }
    }

    let logs_dir = cfg.run_dir.join("logs");
    if let Ok(entries) = std::fs::read_dir(&logs_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("log")
                && let Ok(content) = std::fs::read_to_string(&path)
            {
                let lines: Vec<&str> = content.lines().collect();
                let start = lines.len().saturating_sub(40);
                eprintln!(
                    "=== diagnostic log tail ({}) ===\n{}",
                    path.display(),
                    lines[start..].join("\n")
                );
            }
        }
    }
}

pub(super) async fn wait_screen_contains_all(
    cfg: &RunConfig,
    role: &str,
    needles: &[&str],
    deadline: Instant,
) -> Result<(), DriverError> {
    let mut poll_delay = Duration::from_millis(15);
    loop {
        let screen = mux_capture_screen(cfg, role).unwrap_or_default();
        if needles.iter().all(|needle| screen.contains(needle)) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            eprintln!("--- captured screen ({role}) ---\n{screen}");
            return Err(DriverError::Timeout(format!(
                "timed out waiting for '{}' in pane {role}",
                needles.join("' and '")
            )));
        }
        tokio::time::sleep(poll_delay).await;
        poll_delay = (poll_delay * 2).min(Duration::from_millis(200));
    }
}

pub(super) async fn wait_screen_contains(
    cfg: &RunConfig,
    role: &str,
    needle: &str,
    deadline: Instant,
) -> Result<(), DriverError> {
    wait_screen_contains_all(cfg, role, &[needle], deadline).await
}

pub(super) async fn wait_session_listening(
    client: &BrokerClient,
    session_id: &str,
    deadline: Instant,
) -> Result<(), DriverError> {
    let mut poll_delay = Duration::from_millis(15);
    loop {
        if let Ok(resp) = client.sessions().await
            && let Ok(body) = resp.body
            && session_is_listening(&body.sessions, session_id)
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(DriverError::Timeout(format!(
                "timed out waiting for session {session_id} to report status=listening"
            )));
        }
        tokio::time::sleep(poll_delay).await;
        poll_delay = (poll_delay * 2).min(Duration::from_millis(200));
    }
}

pub(super) async fn wait_live_tools_ack(
    cfg: &RunConfig,
    role: &str,
    deadline: Instant,
    desired: &DesiredSpec,
) -> Result<(), DriverError> {
    let mut phase = AckWaitPhase::WaitingForAck;

    loop {
        let screen = mux_capture_screen(cfg, role).unwrap_or_default();
        let screen_state = AckScreenState::from_check(&check_ack_tools_screen(&screen));
        match step_ack_wait(
            phase,
            screen_state,
            Instant::now(),
            deadline,
            ACK_INCOMPLETE_GRACE_WINDOW,
        ) {
            AckWaitStep::Verified => return Ok(()),
            AckWaitStep::Failed(err_msg) => {
                dump_failure_diagnostics(cfg, desired).await;
                return Err(DriverError::Runtime(format!("live peer {role}: {err_msg}")));
            }
            AckWaitStep::TimedOut => {
                dump_failure_diagnostics(cfg, desired).await;
                return Err(DriverError::Timeout(format!(
                    "timed out waiting for live tool audit output in pane {role}"
                )));
            }
            AckWaitStep::Continue(next_phase) => {
                phase = next_phase;
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
    }
}

pub(super) fn count_sqlite_messages(
    db_path: &Path,
    from_session: &str,
    to_session: &str,
    delivery_state: &str,
    body_like: &str,
) -> Result<i64, DriverError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(db_path, flags)
        .map_err(|err| DriverError::Runtime(format!("open sqlite {}: {err}", db_path.display())))?;
    conn.query_row(
        "SELECT COUNT(*) FROM messages \
         WHERE from_session = ?1 AND to_session = ?2 AND delivery_state = ?3 AND body LIKE ?4",
        rusqlite::params![from_session, to_session, delivery_state, body_like],
        |row| row.get::<_, i64>(0),
    )
    .map_err(|err| DriverError::Runtime(format!("query sqlite messages: {err}")))
}

pub(super) fn find_unexpected_workspace_session(
    db_path: &Path,
    workspace: &str,
    expected_session_id: &str,
    since_ms: i64,
) -> Option<String> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(db_path, flags).ok()?;
    conn.query_row(
        "SELECT session_id FROM sessions \
         WHERE workspace = ?1 AND session_id != ?2 AND registered_at_ms >= ?3 \
         ORDER BY registered_at_ms DESC LIMIT 1",
        rusqlite::params![workspace, expected_session_id, since_ms],
        |row| row.get::<_, String>(0),
    )
    .ok()
}

pub(super) fn extract_round_trip_sqlite_timings(
    db_path: &Path,
    sender_sid: &str,
    receiver_sid: &str,
    ping_like: &str,
    pong_like: &str,
) -> (Option<i64>, Option<i64>, Option<i64>) {
    let ping = query_sqlite_delivered_message_timing(db_path, sender_sid, receiver_sid, ping_like);
    let pong = query_sqlite_delivered_message_timing(db_path, receiver_sid, sender_sid, pong_like);
    let ping_delivery = ping.map(|(c, d)| d.saturating_sub(c));
    let pong_delivery = pong.map(|(c, d)| d.saturating_sub(c));
    let turn_around = ping
        .zip(pong)
        .map(|((_, ping_delivered), (pong_created, _))| {
            pong_created.saturating_sub(ping_delivered)
        });
    (ping_delivery, pong_delivery, turn_around)
}

pub(crate) fn live_tools_audit_prompt() -> &'static str {
    "Inspect every active MCP tool exposed by this session's agentelegraph or broker server and print one plain line beginning with the 9-letter prefix ACK_TOOLS immediately followed by an equals sign and all callable MCP tool names separated by commas."
}

pub(crate) fn live_receiver_prompt(sender_sid: &str, hop_nonce: &str) -> String {
    format!(
        "Listen for an inbound message from {sender_sid} carrying token {hop_nonce} (via your wait tool or channel notification), then reply to {sender_sid} with the two-part payload built by joining the uppercase word PONG, one space, and {hop_nonce}."
    )
}

pub(crate) fn live_sender_prompt(receiver_sid: &str, hop_nonce: &str) -> String {
    format!(
        "Send a message to {receiver_sid} whose body joins the uppercase word PING, one space, and {hop_nonce}. Then await the reply from {receiver_sid} carrying PONG and {hop_nonce}, and once received print one plain line joining ROUND_TRIP with _DONE={hop_nonce}."
    )
}

pub(crate) fn live_sync_responder_prompt(requester_sid: &str, sync_nonce: &str) -> String {
    format!(
        "Listen for an inbound message from {requester_sid} carrying token {sync_nonce} (via your wait tool or channel notification), then reply to {requester_sid} with the two-part payload built by joining the uppercase word SYNC_PONG, one space, and {sync_nonce}."
    )
}

pub(crate) fn live_sync_requester_prompt(
    responder_sid: &str,
    sync_nonce: &str,
    wait_reply_seconds: u64,
) -> String {
    format!(
        "Use your outbound messaging tool in a single call targeting {responder_sid} with wait_reply_seconds set to {wait_reply_seconds} and body joining the uppercase word SYNC_PING, one space, and {sync_nonce}. Do not call a separate wait tool. Once the reply carrying SYNC_PONG and {sync_nonce} returns from that single call, print one plain line joining SYNC_REPLY with _DONE={sync_nonce}."
    )
}
