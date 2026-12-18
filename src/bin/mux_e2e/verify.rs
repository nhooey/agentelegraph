use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agentelegraph::client::BrokerClient;
use agentelegraph::core::Harness;
use agentelegraph::util::now_unix_ms;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::cli::{
    Backend, DriverError, EXIT_OK, PeerHarness, RunConfig, Scenario, TransportArg, WorkflowKind,
};
use crate::live_verify::{AckToolsCheck, check_ack_tools_screen, check_sentinel_on_screen};
use crate::mock_peer::{EXPECTED_MCP_TOOLS, probe_mcp_endpoint};
use crate::reconcile::{
    LivePromptState, build_peer_command, load_apply_timings, maybe_handle_live_startup_prompts,
    mux_capture_screen, mux_ensure_pane, mux_send_key, mux_send_line, op_ensure_broker_ready,
    op_ensure_pane_broker,
};
use crate::state::{
    DesiredPeerSpec, DesiredSpec, MessageCounts, PeerStartupTiming, compute_desired_spec,
    elapsed_ms, mux_observe_for, observe_state, pid_is_alive,
    query_sqlite_delivered_message_timing, query_sqlite_session_liveness, read_broker_port,
    read_pid_file, read_pid_state, send_signal_to_pid, session_is_listening, to_compact_json,
    to_pretty_json,
};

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

pub(crate) const fn continue_support_reason(harness: PeerHarness) -> Result<(), &'static str> {
    match harness {
        PeerHarness::Mock
        | PeerHarness::Live(Harness::Antigravity | Harness::ClaudeCode | Harness::OpenCode) => {
            Ok(())
        }
        PeerHarness::Live(Harness::Codex) => {
            Err("codex CLI does not support --continue resume flag")
        }
    }
}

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

const ACK_INCOMPLETE_GRACE_WINDOW: Duration = Duration::from_secs(8);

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

fn epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

async fn dump_failure_diagnostics(cfg: &RunConfig, desired: &DesiredSpec) {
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

async fn wait_screen_contains_all(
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

async fn wait_screen_contains(
    cfg: &RunConfig,
    role: &str,
    needle: &str,
    deadline: Instant,
) -> Result<(), DriverError> {
    wait_screen_contains_all(cfg, role, &[needle], deadline).await
}

async fn wait_session_listening(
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

async fn wait_live_tools_ack(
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

fn count_sqlite_messages(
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

fn find_unexpected_workspace_session(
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

fn extract_round_trip_sqlite_timings(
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

async fn run_live_round_trip_hop(
    cfg: &RunConfig,
    desired: &DesiredSpec,
    db_path: &Path,
    sender: &DesiredPeerSpec,
    receiver: &DesiredPeerSpec,
    hop_nonce: &str,
    deadline: Instant,
) -> Result<RoundTripTiming, DriverError> {
    let hop_started = Instant::now();
    let receiver_prompt = live_receiver_prompt(&sender.session_id, hop_nonce);
    let sender_prompt = live_sender_prompt(&receiver.session_id, hop_nonce);
    mux_send_line(cfg, &receiver.role, &receiver_prompt).await?;
    mux_send_line(cfg, &sender.role, &sender_prompt).await?;

    let ping_like = format!("%PING {hop_nonce}%");
    let pong_like = format!("%PONG {hop_nonce}%");
    let expected_sentinel = format!("ROUND_TRIP_DONE={hop_nonce}");

    loop {
        let ping_rows = count_sqlite_messages(
            db_path,
            &sender.session_id,
            &receiver.session_id,
            "delivered",
            &ping_like,
        )
        .unwrap_or(0);
        let pong_rows = count_sqlite_messages(
            db_path,
            &receiver.session_id,
            &sender.session_id,
            "delivered",
            &pong_like,
        )
        .unwrap_or(0);
        if ping_rows >= 1 && pong_rows >= 1 {
            let sender_screen = mux_capture_screen(cfg, &sender.role).unwrap_or_default();
            if check_sentinel_on_screen(&sender_screen, &expected_sentinel).is_ok() {
                break;
            }
        }
        if Instant::now() >= deadline {
            dump_failure_diagnostics(cfg, desired).await;
            return Err(DriverError::Timeout(format!(
                "timed out waiting for live round-trip nonce {hop_nonce} ({}<->{})",
                sender.role, receiver.role
            )));
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    let total_ms = elapsed_ms(hop_started);
    let (ping_broker_delivery_ms, pong_broker_delivery_ms, turn_around_ms) =
        extract_round_trip_sqlite_timings(
            db_path,
            &sender.session_id,
            &receiver.session_id,
            &ping_like,
            &pong_like,
        );

    Ok(RoundTripTiming {
        from_role: sender.role.clone(),
        to_role: receiver.role.clone(),
        total_ms,
        ping_broker_delivery_ms,
        pong_broker_delivery_ms,
        turn_around_ms,
    })
}

struct MockHopSpec<'a> {
    sender: &'a DesiredPeerSpec,
    receiver: &'a DesiredPeerSpec,
    hop_nonce: &'a str,
    ping_word: &'a str,
    pong_word: &'a str,
    receiver_already_bg_listening: bool,
}

async fn run_mock_round_trip_hop(
    cfg: &RunConfig,
    desired: &DesiredSpec,
    db_path: &Path,
    spec: MockHopSpec<'_>,
    deadline: Instant,
) -> Result<RoundTripTiming, DriverError> {
    let MockHopSpec {
        sender,
        receiver,
        hop_nonce,
        ping_word,
        pong_word,
        receiver_already_bg_listening,
    } = spec;
    let hop_started = Instant::now();

    if !receiver_already_bg_listening {
        mux_send_line(
            cfg,
            &receiver.role,
            &format!("wait {} {hop_nonce}", cfg.timeout_seconds),
        )
        .await?;
        wait_screen_contains(
            cfg,
            &receiver.role,
            &format!(
                "[WAIT_BEGIN] session_id={} timeout={} tag={hop_nonce}",
                receiver.session_id, cfg.timeout_seconds
            ),
            deadline,
        )
        .await?;
    }

    mux_send_line(cfg, &sender.role, "list").await?;
    wait_screen_contains(cfg, &sender.role, "[SESSIONS]", deadline).await?;

    mux_send_line(
        cfg,
        &sender.role,
        &format!("send {} {ping_word} {hop_nonce}", receiver.session_id),
    )
    .await?;
    let ping_needle = format!("{ping_word} {hop_nonce}");
    let recv_marker = if receiver_already_bg_listening {
        "[BG_RECV]"
    } else {
        "[RECV]"
    };
    wait_screen_contains_all(cfg, &receiver.role, &[recv_marker, &ping_needle], deadline).await?;

    mux_send_line(
        cfg,
        &sender.role,
        &format!("wait {} {hop_nonce}", cfg.timeout_seconds),
    )
    .await?;
    wait_screen_contains(
        cfg,
        &sender.role,
        &format!(
            "[WAIT_BEGIN] session_id={} timeout={} tag={hop_nonce}",
            sender.session_id, cfg.timeout_seconds
        ),
        deadline,
    )
    .await?;

    mux_send_line(
        cfg,
        &receiver.role,
        &format!("send {} {pong_word} {hop_nonce}", sender.session_id),
    )
    .await?;
    let pong_needle = format!("{pong_word} {hop_nonce}");
    wait_screen_contains_all(cfg, &sender.role, &["[RECV]", &pong_needle], deadline).await?;

    let ping_like = format!("%{ping_word} {hop_nonce}%");
    let pong_like = format!("%{pong_word} {hop_nonce}%");
    let ping_rows = count_sqlite_messages(
        db_path,
        &sender.session_id,
        &receiver.session_id,
        "delivered",
        &ping_like,
    )?;
    let pong_rows = count_sqlite_messages(
        db_path,
        &receiver.session_id,
        &sender.session_id,
        "delivered",
        &pong_like,
    )?;
    if ping_rows < 1 || pong_rows < 1 {
        dump_failure_diagnostics(cfg, desired).await;
        return Err(DriverError::Runtime(format!(
            "SQLite verification failed for hop ({}<->{}): ping={ping_rows} pong={pong_rows}",
            sender.role, receiver.role
        )));
    }

    let total_ms = elapsed_ms(hop_started);
    let (ping_broker_delivery_ms, pong_broker_delivery_ms, turn_around_ms) =
        extract_round_trip_sqlite_timings(
            db_path,
            &sender.session_id,
            &receiver.session_id,
            &ping_like,
            &pong_like,
        );

    Ok(RoundTripTiming {
        from_role: sender.role.clone(),
        to_role: receiver.role.clone(),
        total_ms,
        ping_broker_delivery_ms,
        pong_broker_delivery_ms,
        turn_around_ms,
    })
}

async fn run_core_workflow(
    cfg: &RunConfig,
    desired: &DesiredSpec,
    db_path: &Path,
    nonce: &str,
    pair_count: usize,
    deadline: Instant,
) -> Result<(BTreeMap<String, u64>, Vec<RoundTripTiming>, Option<u64>), DriverError> {
    let peer_count = desired.peers.len();
    let mut tools_audit_ms = BTreeMap::new();
    let mut round_trips = Vec::with_capacity(pair_count);
    let mut revoke_ms = None;

    match cfg.scenario {
        Scenario::Mock => {
            for peer in &desired.peers {
                let audit_start = Instant::now();
                let screen = mux_capture_screen(cfg, &peer.role)?;
                let expected_banner = format!(
                    "[BANNER] agentelegraph-e2e={} role={}",
                    cfg.run_id, peer.role
                );
                if !screen.contains(&expected_banner) {
                    dump_failure_diagnostics(cfg, desired).await;
                    return Err(DriverError::Runtime(format!(
                        "missing descriptive banner in pane {}",
                        peer.role
                    )));
                }
                for tool in EXPECTED_MCP_TOOLS {
                    if !screen.contains(tool) {
                        dump_failure_diagnostics(cfg, desired).await;
                        return Err(DriverError::Runtime(format!(
                            "missing MCP tool '{tool}' in captured pane {}",
                            peer.role
                        )));
                    }
                }
                tools_audit_ms.insert(peer.role.clone(), elapsed_ms(audit_start));
            }

            for i in 0..pair_count {
                let next_idx = (i + 1) % peer_count;
                let sender = &desired.peers[i];
                let receiver = &desired.peers[next_idx];
                let hop_nonce = format!("{nonce}-h{i}");
                let rt = run_mock_round_trip_hop(
                    cfg,
                    desired,
                    db_path,
                    MockHopSpec {
                        sender,
                        receiver,
                        hop_nonce: &hop_nonce,
                        ping_word: "PING",
                        pong_word: "PONG",
                        receiver_already_bg_listening: false,
                    },
                    deadline,
                )
                .await?;
                round_trips.push(rt);
            }

            // Verify revoke_message and its SQLite row.
            let revoke_started = Instant::now();
            let alpha = &desired.peers[0];
            let beta = &desired.peers[1];
            mux_send_line(
                cfg,
                &alpha.role,
                &format!("send {} REVOKE_PROBE {nonce}", beta.session_id),
            )
            .await?;
            wait_screen_contains(
                cfg,
                &alpha.role,
                &format!("to={} state=pending status=idle", beta.session_id),
                deadline,
            )
            .await?;
            mux_send_line(cfg, &alpha.role, "revoke last").await?;
            wait_screen_contains(cfg, &alpha.role, "[REVOKED]", deadline).await?;

            let revoked_rows = count_sqlite_messages(
                db_path,
                &alpha.session_id,
                &beta.session_id,
                "revoked",
                &format!("%REVOKE_PROBE {nonce}%"),
            )?;
            if revoked_rows < 1 {
                dump_failure_diagnostics(cfg, desired).await;
                return Err(DriverError::Runtime(format!(
                    "SQLite verification failed: revoked={revoked_rows}"
                )));
            }
            revoke_ms = Some(elapsed_ms(revoke_started));
        }
        Scenario::Live => {
            for peer in &desired.peers {
                let audit_start = Instant::now();
                let prompt = live_tools_audit_prompt();
                mux_send_line(cfg, &peer.role, prompt).await?;
                wait_live_tools_ack(cfg, &peer.role, deadline, desired).await?;
                tools_audit_ms.insert(peer.role.clone(), elapsed_ms(audit_start));
            }

            for i in 0..pair_count {
                let next_idx = (i + 1) % peer_count;
                let sender = &desired.peers[i];
                let receiver = &desired.peers[next_idx];
                let hop_nonce = format!("{nonce}-h{i}");
                let rt = run_live_round_trip_hop(
                    cfg, desired, db_path, sender, receiver, &hop_nonce, deadline,
                )
                .await?;
                round_trips.push(rt);
            }
        }
    }

    Ok((tools_audit_ms, round_trips, revoke_ms))
}

async fn run_sync_reply_workflow(
    cfg: &RunConfig,
    desired: &DesiredSpec,
    db_path: &Path,
    client: &BrokerClient,
    nonce: &str,
    deadline: Instant,
) -> Result<SyncReplyTiming, DriverError> {
    let alpha = &desired.peers[0];
    let beta = &desired.peers[1];
    let sync_nonce = format!("{nonce}-sync");
    let wait_reply_secs = cfg.timeout_seconds.clamp(5, 30);
    let ping_like = format!("%SYNC_PING {sync_nonce}%");
    let pong_like = format!("%SYNC_PONG {sync_nonce}%");

    match cfg.scenario {
        Scenario::Mock => {
            // 1. Park a background listener on alpha BEFORE invoking send-sync.
            mux_send_line(
                cfg,
                &alpha.role,
                &format!("bg-wait {} sync-park-{sync_nonce}", cfg.timeout_seconds),
            )
            .await?;
            wait_screen_contains(
                cfg,
                &alpha.role,
                &format!(
                    "[BG_WAIT_BEGIN] session_id={} timeout={} tag=sync-park-{sync_nonce}",
                    alpha.session_id, cfg.timeout_seconds
                ),
                deadline,
            )
            .await?;
            wait_session_listening(client, &alpha.session_id, deadline).await?;

            // 2. Park beta waiting for the synchronous request.
            mux_send_line(
                cfg,
                &beta.role,
                &format!("wait {} sync-req-{sync_nonce}", cfg.timeout_seconds),
            )
            .await?;
            wait_screen_contains(
                cfg,
                &beta.role,
                &format!(
                    "[WAIT_BEGIN] session_id={} timeout={} tag=sync-req-{sync_nonce}",
                    beta.session_id, cfg.timeout_seconds
                ),
                deadline,
            )
            .await?;

            // 3. Issue single-call send_message(..., wait_reply_seconds) from alpha.
            let sync_started = Instant::now();
            mux_send_line(
                cfg,
                &alpha.role,
                &format!(
                    "send-sync {} {wait_reply_secs} SYNC_PING {sync_nonce}",
                    beta.session_id
                ),
            )
            .await?;

            // 4. Beta receives SYNC_PING and replies SYNC_PONG.
            wait_screen_contains_all(
                cfg,
                &beta.role,
                &["[RECV]", &format!("SYNC_PING {sync_nonce}")],
                deadline,
            )
            .await?;
            mux_send_line(
                cfg,
                &beta.role,
                &format!("send {} SYNC_PONG {sync_nonce}", alpha.session_id),
            )
            .await?;

            // 5. Alpha receives SYNC_PONG directly from its single send-sync call.
            wait_screen_contains_all(
                cfg,
                &alpha.role,
                &["[SYNC_REPLY]", &format!("SYNC_PONG {sync_nonce}")],
                deadline,
            )
            .await?;
            let total_ms = elapsed_ms(sync_started);

            // 6. Verify alpha's parked background listener was NOT superseded or cancelled.
            let sessions_resp = client
                .sessions()
                .await
                .map_err(|err| DriverError::Runtime(format!("GET /sessions failed: {err}")))?;
            let sessions = sessions_resp
                .body
                .map_err(|err| {
                    DriverError::Runtime(format!("parse /sessions failed: {}", err.error))
                })?
                .sessions;
            let still_listening = session_is_listening(&sessions, &alpha.session_id);
            let alpha_screen = mux_capture_screen(cfg, &alpha.role).unwrap_or_default();
            if !still_listening || alpha_screen.contains("[BG_WAIT_CANCELLED]") {
                dump_failure_diagnostics(cfg, desired).await;
                return Err(DriverError::Runtime(format!(
                    "sync-reply superseded or cancelled requester {}'s parked listener (listening={still_listening})",
                    alpha.session_id
                )));
            }

            // 7. Send a follow-up async message from beta to prove alpha's parked bg-wait is alive
            //    and drain it cleanly before subsequent workflows.
            mux_send_line(
                cfg,
                &beta.role,
                &format!("send {} AFTER_SYNC {sync_nonce}", alpha.session_id),
            )
            .await?;
            wait_screen_contains_all(
                cfg,
                &alpha.role,
                &["[BG_RECV]", &format!("AFTER_SYNC {sync_nonce}")],
                deadline,
            )
            .await?;

            let (ping_broker_delivery_ms, pong_broker_delivery_ms, _) =
                extract_round_trip_sqlite_timings(
                    db_path,
                    &alpha.session_id,
                    &beta.session_id,
                    &ping_like,
                    &pong_like,
                );
            if ping_broker_delivery_ms.is_none() || pong_broker_delivery_ms.is_none() {
                dump_failure_diagnostics(cfg, desired).await;
                return Err(DriverError::Runtime(format!(
                    "SQLite verification failed for sync-reply ({sync_nonce})"
                )));
            }

            Ok(SyncReplyTiming {
                from_role: alpha.role.clone(),
                to_role: beta.role.clone(),
                total_ms,
                ping_broker_delivery_ms,
                pong_broker_delivery_ms,
                listener_preserved: true,
            })
        }
        Scenario::Live => {
            let was_listening = client
                .sessions()
                .await
                .ok()
                .and_then(|r| r.body.ok())
                .is_some_and(|b| session_is_listening(&b.sessions, &alpha.session_id));

            let responder_prompt = live_sync_responder_prompt(&alpha.session_id, &sync_nonce);
            let requester_prompt =
                live_sync_requester_prompt(&beta.session_id, &sync_nonce, wait_reply_secs);

            mux_send_line(cfg, &beta.role, &responder_prompt).await?;
            let sync_started = Instant::now();
            mux_send_line(cfg, &alpha.role, &requester_prompt).await?;

            let expected_sentinel = format!("SYNC_REPLY_DONE={sync_nonce}");
            loop {
                let ping_rows = count_sqlite_messages(
                    db_path,
                    &alpha.session_id,
                    &beta.session_id,
                    "delivered",
                    &ping_like,
                )
                .unwrap_or(0);
                let pong_rows = count_sqlite_messages(
                    db_path,
                    &beta.session_id,
                    &alpha.session_id,
                    "delivered",
                    &pong_like,
                )
                .unwrap_or(0);
                if ping_rows >= 1 && pong_rows >= 1 {
                    let screen = mux_capture_screen(cfg, &alpha.role).unwrap_or_default();
                    if check_sentinel_on_screen(&screen, &expected_sentinel).is_ok() {
                        break;
                    }
                }
                if Instant::now() >= deadline {
                    dump_failure_diagnostics(cfg, desired).await;
                    return Err(DriverError::Timeout(format!(
                        "timed out waiting for live sync-reply nonce {sync_nonce} ({}<->{})",
                        alpha.role, beta.role
                    )));
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            let total_ms = elapsed_ms(sync_started);

            let still_listening = client
                .sessions()
                .await
                .ok()
                .and_then(|r| r.body.ok())
                .is_some_and(|b| session_is_listening(&b.sessions, &alpha.session_id));
            if was_listening && !still_listening {
                dump_failure_diagnostics(cfg, desired).await;
                return Err(DriverError::Runtime(format!(
                    "live sync-reply superseded requester {}'s parked listener",
                    alpha.session_id
                )));
            }

            let (ping_broker_delivery_ms, pong_broker_delivery_ms, _) =
                extract_round_trip_sqlite_timings(
                    db_path,
                    &alpha.session_id,
                    &beta.session_id,
                    &ping_like,
                    &pong_like,
                );

            Ok(SyncReplyTiming {
                from_role: alpha.role.clone(),
                to_role: beta.role.clone(),
                total_ms,
                ping_broker_delivery_ms,
                pong_broker_delivery_ms,
                listener_preserved: !was_listening || still_listening,
            })
        }
    }
}

async fn run_broker_restart_workflow(
    cfg: &RunConfig,
    desired: &DesiredSpec,
    db_path: &Path,
    client: &BrokerClient,
    nonce: &str,
    deadline: Instant,
) -> Result<BrokerRestartTiming, DriverError> {
    let alpha = &desired.peers[0];
    let beta = &desired.peers[1];
    let restart_nonce = format!("{nonce}-restart");
    let mock_proxy_bg_wait =
        cfg.scenario == Scenario::Mock && cfg.transport == TransportArg::StdioProxy;

    if mock_proxy_bg_wait {
        // Park a background listener on beta BEFORE SIGTERMing the broker so mcp-proxy's
        // silent broker_restarting recovery is proved end-to-end.
        mux_send_line(
            cfg,
            &beta.role,
            &format!(
                "bg-wait {} restart-park-{restart_nonce}",
                cfg.timeout_seconds
            ),
        )
        .await?;
        wait_screen_contains(
            cfg,
            &beta.role,
            &format!(
                "[BG_WAIT_BEGIN] session_id={} timeout={} tag=restart-park-{restart_nonce}",
                beta.session_id, cfg.timeout_seconds
            ),
            deadline,
        )
        .await?;
        wait_session_listening(client, &beta.session_id, deadline).await?;
    }

    let broker_pid_path = desired.broker.pid_file.as_path();
    let old_pid = read_pid_file(broker_pid_path).ok_or_else(|| {
        DriverError::Runtime(format!(
            "broker PID file missing before restart: {}",
            broker_pid_path.display()
        ))
    })?;

    cfg.log_info(&format!(
        "[verify] restarting test broker (pid={old_pid}) in-place on same port and SQLite DB"
    ));
    let restart_started = Instant::now();
    send_signal_to_pid(old_pid, false);

    let stop_deadline = (Instant::now() + Duration::from_secs(5)).min(deadline);
    loop {
        let mux = mux_observe_for(cfg);
        let broker_pane_dead = mux
            .panes
            .iter()
            .find(|p| p.role == "broker")
            .is_none_or(|p| !p.liveness.is_alive());
        if !pid_is_alive(old_pid) && broker_pane_dead {
            break;
        }
        if Instant::now() >= stop_deadline {
            send_signal_to_pid(old_pid, true);
            tokio::time::sleep(Duration::from_millis(200)).await;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let _ = std::fs::remove_file(broker_pid_path);
    op_ensure_pane_broker(cfg, desired).await?;
    op_ensure_broker_ready(cfg, desired).await?;
    let broker_restart_ms = elapsed_ms(restart_started);

    let new_pid = read_pid_file(broker_pid_path);
    if new_pid == Some(old_pid) || new_pid.is_none() {
        dump_failure_diagnostics(cfg, desired).await;
        return Err(DriverError::Runtime(format!(
            "broker restart did not produce a fresh PID (old={old_pid}, new={new_pid:?})"
        )));
    }

    // Confirm persisted sessions survived broker restart in GET /sessions.
    let sessions_resp = client
        .sessions()
        .await
        .map_err(|err| DriverError::Runtime(format!("GET /sessions after restart: {err}")))?;
    let sessions = sessions_resp
        .body
        .map_err(|err| {
            DriverError::Runtime(format!("parse /sessions after restart: {}", err.error))
        })?
        .sessions;
    let sessions_preserved = desired
        .peers
        .iter()
        .filter(|peer| {
            sessions
                .iter()
                .any(|s| s.session_id.as_str() == peer.session_id)
        })
        .count();
    if sessions_preserved < desired.peers.len() {
        dump_failure_diagnostics(cfg, desired).await;
        return Err(DriverError::Runtime(format!(
            "broker restart lost sessions: preserved {sessions_preserved}/{}",
            desired.peers.len()
        )));
    }

    if mock_proxy_bg_wait {
        // Wait for beta's mcp-proxy to reconnect, re-register, and re-park its bg-wait listener.
        wait_session_listening(client, &beta.session_id, deadline).await?;
        let beta_screen = mux_capture_screen(cfg, &beta.role).unwrap_or_default();
        if beta_screen.contains("[BG_WAIT_RESTARTING]") || beta_screen.contains("[BG_ERR]") {
            dump_failure_diagnostics(cfg, desired).await;
            return Err(DriverError::Runtime(format!(
                "mcp-proxy leaked broker_restarting or error to mock peer {} across broker restart",
                beta.role
            )));
        }
    }

    let post_rt = match cfg.scenario {
        Scenario::Mock => {
            run_mock_round_trip_hop(
                cfg,
                desired,
                db_path,
                MockHopSpec {
                    sender: alpha,
                    receiver: beta,
                    hop_nonce: &restart_nonce,
                    ping_word: "RESTART_PING",
                    pong_word: "RESTART_PONG",
                    receiver_already_bg_listening: mock_proxy_bg_wait,
                },
                deadline,
            )
            .await?
        }
        Scenario::Live => {
            run_live_round_trip_hop(cfg, desired, db_path, alpha, beta, &restart_nonce, deadline)
                .await?
        }
    };

    Ok(BrokerRestartTiming {
        broker_restart_ms,
        post_restart_round_trip_ms: post_rt.total_ms,
        sessions_preserved,
        ping_broker_delivery_ms: post_rt.ping_broker_delivery_ms,
        pong_broker_delivery_ms: post_rt.pong_broker_delivery_ms,
    })
}

async fn run_continue_resume_workflow(
    cfg: &RunConfig,
    desired: &DesiredSpec,
    db_path: &Path,
    port: u16,
    client: &BrokerClient,
    nonce: &str,
    deadline: Instant,
) -> Result<Vec<ContinueResumeTiming>, DriverError> {
    let peer_count = desired.peers.len();
    let mut results = Vec::with_capacity(peer_count);

    for (idx, peer) in desired.peers.iter().enumerate() {
        if let Err(reason) = continue_support_reason(peer.harness) {
            results.push(ContinueResumeTiming {
                role: peer.role.clone(),
                harness: peer.harness,
                session_id: peer.session_id.clone(),
                skipped_reason: Some(reason.to_owned()),
                exit_ms: None,
                relaunch_registered_ms: None,
                relaunch_listener_ms: None,
                session_id_preserved: None,
                post_resume_round_trip_ms: None,
                ping_broker_delivery_ms: None,
                pong_broker_delivery_ms: None,
            });
            continue;
        }

        let partner = &desired.peers[(idx + 1) % peer_count];
        let resume_nonce = format!("{nonce}-cont-{idx}");
        let pid_path = peer.pid_file.as_path();
        let old_pid = read_pid_file(pid_path);

        cfg.log_info(&format!(
            "[verify] exiting peer {} ({}) for --continue resume check",
            peer.role, peer.harness
        ));

        // 1. Cleanly exit the peer pane.
        let exit_started = Instant::now();
        match cfg.scenario {
            Scenario::Mock => mux_send_line(cfg, &peer.role, "quit").await?,
            Scenario::Live => mux_send_line(cfg, &peer.role, "/exit").await?,
        }

        let mut sent_ctrl_c = false;
        let ctrl_c_after = Duration::from_secs(10);
        loop {
            let mux = mux_observe_for(cfg);
            let pane_dead = mux
                .panes
                .iter()
                .find(|p| p.role == peer.role)
                .is_none_or(|p| !p.liveness.is_alive());
            let pid_gone = old_pid.is_none_or(|pid| !pid_is_alive(pid));
            if pane_dead && pid_gone {
                break;
            }
            if cfg.scenario == Scenario::Live
                && !sent_ctrl_c
                && exit_started.elapsed() >= ctrl_c_after
            {
                let _ = mux_send_key(cfg, &peer.role, "C-c");
                sent_ctrl_c = true;
            }
            if Instant::now() >= deadline {
                dump_failure_diagnostics(cfg, desired).await;
                return Err(DriverError::Timeout(format!(
                    "timed out waiting for peer {} ({}) to exit before --continue resume",
                    peer.role, peer.session_id
                )));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let exit_ms = elapsed_ms(exit_started);

        let _ = std::fs::remove_file(pid_path);
        let pre_last_seen_ms =
            query_sqlite_session_liveness(db_path, &peer.session_id).map(|(ls, _)| ls);
        let relaunch_epoch_ms = now_unix_ms();

        // 2. Relaunch in the SAME pane with --continue (no --name).
        let relaunch_cmd = build_peer_command(cfg, peer, &desired.broker_bin, port, true)?;
        let relaunch_started = Instant::now();
        mux_ensure_pane(cfg, &peer.role, &peer.work_dir, &relaunch_cmd).await?;

        // 3. Measure relaunch_registered_ms and relaunch_listener_ms, verifying original session_id.
        let mut prompt_state = LivePromptState::default();
        let mut poll_delay = Duration::from_millis(25);
        let mut relaunch_registered_ms: Option<u64> = None;
        let mut relaunch_listener_ms: Option<u64> = None;
        let mut mock_bg_wait_sent = false;
        let mut live_listener_deadline: Option<Instant> = None;

        loop {
            let mux = mux_observe_for(cfg);
            if mux
                .panes
                .iter()
                .any(|p| p.role == peer.role && !p.liveness.is_alive())
            {
                dump_failure_diagnostics(cfg, desired).await;
                return Err(DriverError::Runtime(format!(
                    "resumed peer pane {} ({}) exited unexpectedly",
                    peer.role, peer.session_id
                )));
            }

            maybe_handle_live_startup_prompts(cfg, peer, &mut prompt_state, true).await;

            let new_pid_ready = read_pid_file(pid_path)
                .is_some_and(|pid| pid_is_alive(pid) && old_pid != Some(pid));

            if new_pid_ready {
                let peer_work_dir_str = peer.work_dir.display().to_string();
                if let Some(unexpected) = find_unexpected_workspace_session(
                    db_path,
                    &peer_work_dir_str,
                    &peer.session_id,
                    relaunch_epoch_ms,
                ) {
                    dump_failure_diagnostics(cfg, desired).await;
                    return Err(DriverError::Runtime(format!(
                        "peer {} --continue failed to preserve session_id: expected {}, got {unexpected}",
                        peer.role, peer.session_id
                    )));
                }

                if relaunch_registered_ms.is_none() {
                    let registered_fresh = match cfg.scenario {
                        Scenario::Mock => {
                            let screen = mux_capture_screen(cfg, &peer.role).unwrap_or_default();
                            screen.contains(&format!("[RESUMED] session_id={}", peer.session_id))
                                && screen.contains(&format!("[READY] {}", peer.session_id))
                                && query_sqlite_session_liveness(db_path, &peer.session_id)
                                    .is_some_and(|(_, exited)| exited.is_none())
                        }
                        Scenario::Live => query_sqlite_session_liveness(db_path, &peer.session_id)
                            .is_some_and(|(last_seen, exited)| {
                                exited.is_none()
                                    && (last_seen >= relaunch_epoch_ms
                                        || pre_last_seen_ms.is_none_or(|prev| last_seen > prev))
                            }),
                    };

                    if registered_fresh
                        && let Ok(resp) = client.sessions().await
                        && let Ok(body) = resp.body
                        && body
                            .sessions
                            .iter()
                            .any(|s| s.session_id.as_str() == peer.session_id)
                    {
                        relaunch_registered_ms = Some(elapsed_ms(relaunch_started));
                        if session_is_listening(&body.sessions, &peer.session_id) {
                            relaunch_listener_ms = Some(elapsed_ms(relaunch_started));
                            break;
                        }
                    }
                }

                if relaunch_registered_ms.is_some() {
                    match cfg.scenario {
                        Scenario::Mock => {
                            if !mock_bg_wait_sent {
                                mux_send_line(
                                    cfg,
                                    &peer.role,
                                    &format!(
                                        "bg-wait {} resume-listen-{resume_nonce}",
                                        cfg.timeout_seconds
                                    ),
                                )
                                .await?;
                                mock_bg_wait_sent = true;
                            }
                            if let Ok(resp) = client.sessions().await
                                && let Ok(body) = resp.body
                                && session_is_listening(&body.sessions, &peer.session_id)
                            {
                                relaunch_listener_ms = Some(elapsed_ms(relaunch_started));
                                break;
                            }
                        }
                        Scenario::Live => {
                            if let Ok(resp) = client.sessions().await
                                && let Ok(body) = resp.body
                                && session_is_listening(&body.sessions, &peer.session_id)
                            {
                                relaunch_listener_ms = Some(elapsed_ms(relaunch_started));
                                break;
                            }
                            let wait_until = *live_listener_deadline.get_or_insert_with(|| {
                                (Instant::now() + Duration::from_secs(cfg.timeout_seconds.min(45)))
                                    .min(deadline)
                            });
                            if Instant::now() >= wait_until {
                                break;
                            }
                        }
                    }
                }
            }

            if Instant::now() >= deadline {
                if relaunch_registered_ms.is_some() && cfg.scenario == Scenario::Live {
                    break;
                }
                dump_failure_diagnostics(cfg, desired).await;
                return Err(DriverError::Timeout(format!(
                    "timed out waiting for resumed peer {} ({}) to register with preserved session_id",
                    peer.role, peer.session_id
                )));
            }
            tokio::time::sleep(poll_delay).await;
            poll_delay = (poll_delay * 2).min(Duration::from_millis(250));
        }

        // 4. Verify post-resume round-trip with partner peer.
        let post_rt = match cfg.scenario {
            Scenario::Mock => {
                run_mock_round_trip_hop(
                    cfg,
                    desired,
                    db_path,
                    MockHopSpec {
                        sender: partner,
                        receiver: peer,
                        hop_nonce: &resume_nonce,
                        ping_word: "RESUME_PING",
                        pong_word: "RESUME_PONG",
                        receiver_already_bg_listening: true,
                    },
                    deadline,
                )
                .await?
            }
            Scenario::Live => {
                run_live_round_trip_hop(
                    cfg,
                    desired,
                    db_path,
                    partner,
                    peer,
                    &resume_nonce,
                    deadline,
                )
                .await?
            }
        };

        results.push(ContinueResumeTiming {
            role: peer.role.clone(),
            harness: peer.harness,
            session_id: peer.session_id.clone(),
            skipped_reason: None,
            exit_ms: Some(exit_ms),
            relaunch_registered_ms,
            relaunch_listener_ms,
            session_id_preserved: Some(true),
            post_resume_round_trip_ms: Some(post_rt.total_ms),
            ping_broker_delivery_ms: post_rt.ping_broker_delivery_ms,
            pong_broker_delivery_ms: post_rt.pong_broker_delivery_ms,
        });
    }

    Ok(results)
}

async fn check_soak_liveness(
    cfg: &RunConfig,
    desired: &DesiredSpec,
    checkpoint_label: &str,
) -> Result<(), DriverError> {
    let broker_pid = read_pid_state(&desired.broker.pid_file, &cfg.run_id);
    if !broker_pid.is_alive() {
        dump_failure_diagnostics(cfg, desired).await;
        return Err(DriverError::Runtime(format!(
            "broker process exited early before checkpoint t+{checkpoint_label}"
        )));
    }

    let Some(port) = read_broker_port(&cfg.run_dir) else {
        dump_failure_diagnostics(cfg, desired).await;
        return Err(DriverError::Runtime(format!(
            "broker port missing before checkpoint t+{checkpoint_label}"
        )));
    };
    let healthy =
        BrokerClient::from_base_url(format!("http://127.0.0.1:{port}"), Duration::from_secs(2))
            .ok()
            .map(|client| async move { client.healthz().await.is_ok_and(|r| r.is_healthy()) });
    let is_healthy = match healthy {
        Some(fut) => fut.await,
        None => false,
    };
    if !is_healthy {
        dump_failure_diagnostics(cfg, desired).await;
        return Err(DriverError::Runtime(format!(
            "broker /healthz failed early before checkpoint t+{checkpoint_label}"
        )));
    }

    let mux = mux_observe_for(cfg);
    if !mux
        .panes
        .iter()
        .any(|p| p.role == "broker" && p.liveness.is_alive())
    {
        dump_failure_diagnostics(cfg, desired).await;
        return Err(DriverError::Runtime(format!(
            "broker pane died early before checkpoint t+{checkpoint_label}"
        )));
    }

    for peer in &desired.peers {
        let peer_pid = read_pid_state(&peer.pid_file, &cfg.run_id);
        if !peer_pid.is_alive() {
            dump_failure_diagnostics(cfg, desired).await;
            return Err(DriverError::Runtime(format!(
                "peer process {} exited early before checkpoint t+{checkpoint_label}",
                peer.role
            )));
        }
        if !mux
            .panes
            .iter()
            .any(|p| p.role == peer.role && p.liveness.is_alive())
        {
            dump_failure_diagnostics(cfg, desired).await;
            return Err(DriverError::Runtime(format!(
                "peer pane {} died early before checkpoint t+{checkpoint_label}",
                peer.role
            )));
        }
    }

    Ok(())
}

async fn wait_until_checkpoint(
    cfg: &RunConfig,
    desired: &DesiredSpec,
    t0: Instant,
    target_duration: Duration,
    checkpoint_label: &str,
) -> Result<(), DriverError> {
    let target = t0 + target_duration;
    loop {
        let now = Instant::now();
        if now >= target {
            return Ok(());
        }
        check_soak_liveness(cfg, desired, checkpoint_label).await?;
        let remaining = target.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(());
        }
        let sleep_dur = remaining.min(Duration::from_secs(2));
        tokio::time::sleep(sleep_dur).await;
    }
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

fn format_ms_u64(ms: u64) -> String {
    format!("{ms} ms")
}

fn format_opt_ms_u64(ms: Option<u64>) -> String {
    ms.map_or_else(|| "-".to_owned(), format_ms_u64)
}

fn format_opt_ms_i64(ms: Option<i64>) -> String {
    ms.map_or_else(|| "-".to_owned(), |v| format!("{v} ms"))
}

fn render_table(headers: &[&str], rows: &[Vec<String>], right_align: &[bool]) -> String {
    let widths: Vec<usize> = headers
        .iter()
        .enumerate()
        .map(|(col, header)| {
            rows.iter()
                .filter_map(|row| row.get(col))
                .map(String::len)
                .fold(header.len(), usize::max)
        })
        .collect();

    let format_row = |cells: &[String]| -> String {
        cells
            .iter()
            .enumerate()
            .map(|(col, cell)| {
                let width = widths.get(col).copied().unwrap_or(0);
                if right_align.get(col).copied().unwrap_or(false) {
                    format!("{cell:>width$}")
                } else {
                    format!("{cell:<width$}")
                }
            })
            .collect::<Vec<_>>()
            .join("  ")
    };

    let header_cells: Vec<String> = headers.iter().map(|h| (*h).to_owned()).collect();
    let separator_cells: Vec<String> = widths.iter().map(|&w| "-".repeat(w)).collect();

    std::iter::once(format_row(&header_cells))
        .chain(std::iter::once(format_row(&separator_cells)))
        .chain(rows.iter().map(|row| format_row(row)))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn format_benchmark_summary(
    report: &VerifyPassReport,
    total_run_ms: Option<u64>,
    total_apply_ms: Option<u64>,
    peer_startup: &[PeerStartupTiming],
) -> String {
    let workflows_csv = report
        .workflows
        .iter()
        .map(|w| w.as_str())
        .collect::<Vec<_>>()
        .join(",");
    let mut sections = Vec::new();

    let mut summary_lines = vec![format!(
        "Benchmark Summary (run-id: {}, backend: {}, scenario: {}, transport: {}, workflows: {workflows_csv})",
        report.run_id,
        report.backend.as_str(),
        report.scenario.as_str(),
        report.transport.as_str(),
    )];
    if let Some(run_ms) = total_run_ms {
        summary_lines.push(format!("  Total run:    {:>9}", format_ms_u64(run_ms)));
    }
    if let Some(apply_ms) = total_apply_ms {
        summary_lines.push(format!("  Apply:        {:>9}", format_ms_u64(apply_ms)));
    }
    summary_lines.push(format!(
        "  Verify:       {:>9}",
        format_ms_u64(report.timings.total_verify_ms)
    ));
    summary_lines.push(format!(
        "  MCP probe:    {:>9}",
        format_ms_u64(report.timings.mcp_probe_ms)
    ));
    if let Some(revoke_ms) = report.timings.revoke_ms {
        summary_lines.push(format!("  Revoke:       {:>9}", format_ms_u64(revoke_ms)));
    }
    sections.push(summary_lines.join("\n"));

    if !peer_startup.is_empty() {
        let rows: Vec<Vec<String>> = peer_startup
            .iter()
            .map(|p| {
                vec![
                    p.role.clone(),
                    p.harness.as_str().to_owned(),
                    p.session_id.clone(),
                    format_ms_u64(p.pane_spawn_ms),
                    format_ms_u64(p.registered_ms),
                    format_opt_ms_u64(p.listener_parked_ms),
                ]
            })
            .collect();
        let table = render_table(
            &[
                "Role",
                "Harness",
                "Session",
                "Pane Spawn",
                "Registered",
                "Listener Parked",
            ],
            &rows,
            &[false, false, false, true, true, true],
        );
        sections.push(format!("Peer Startup\n{table}"));
    }

    if !report.timings.tools_audit_ms.is_empty() {
        let rows: Vec<Vec<String>> = report
            .timings
            .tools_audit_ms
            .iter()
            .map(|(role, ms)| vec![role.clone(), format_ms_u64(*ms)])
            .collect();
        let table = render_table(&["Role", "Audit Time"], &rows, &[false, true]);
        sections.push(format!("Tools Audit\n{table}"));
    }

    if !report.timings.round_trips.is_empty() {
        let rows: Vec<Vec<String>> = report
            .timings
            .round_trips
            .iter()
            .map(|rt| {
                vec![
                    format!("{} -> {}", rt.from_role, rt.to_role),
                    format_ms_u64(rt.total_ms),
                    format_opt_ms_i64(rt.ping_broker_delivery_ms),
                    format_opt_ms_i64(rt.pong_broker_delivery_ms),
                    format_opt_ms_i64(rt.turn_around_ms),
                ]
            })
            .collect();
        let table = render_table(
            &[
                "Route",
                "Total",
                "Ping Delivery",
                "Pong Delivery",
                "Turn-Around",
            ],
            &rows,
            &[false, true, true, true, true],
        );
        sections.push(format!("Core Round-Trips\n{table}"));
    }

    if let Some(ref sync) = report.timings.sync_reply {
        let rows = vec![vec![
            format!("{} -> {}", sync.from_role, sync.to_role),
            format_ms_u64(sync.total_ms),
            format_opt_ms_i64(sync.ping_broker_delivery_ms),
            format_opt_ms_i64(sync.pong_broker_delivery_ms),
            if sync.listener_preserved { "yes" } else { "no" }.to_owned(),
        ]];
        let table = render_table(
            &[
                "Route",
                "Total",
                "Ping Delivery",
                "Pong Delivery",
                "Listener Preserved",
            ],
            &rows,
            &[false, true, true, true, false],
        );
        sections.push(format!("Sync-Reply\n{table}"));
    }

    if let Some(ref restart) = report.timings.broker_restart {
        let rows = vec![vec![
            format_ms_u64(restart.broker_restart_ms),
            format_ms_u64(restart.post_restart_round_trip_ms),
            restart.sessions_preserved.to_string(),
            format_opt_ms_i64(restart.ping_broker_delivery_ms),
            format_opt_ms_i64(restart.pong_broker_delivery_ms),
        ]];
        let table = render_table(
            &[
                "Broker Restart",
                "Post-Restart RT",
                "Sessions",
                "Ping Delivery",
                "Pong Delivery",
            ],
            &rows,
            &[true, true, true, true, true],
        );
        sections.push(format!("Broker Restart\n{table}"));
    }

    if !report.timings.continue_resume.is_empty() {
        let rows: Vec<Vec<String>> = report
            .timings
            .continue_resume
            .iter()
            .map(|row| {
                let (status, detail) = match row.skipped_reason.as_deref() {
                    Some(reason) => ("skipped".to_owned(), reason.to_owned()),
                    None => (
                        if row.session_id_preserved == Some(true) {
                            "ok".to_owned()
                        } else {
                            "fail".to_owned()
                        },
                        "-".to_owned(),
                    ),
                };
                vec![
                    row.role.clone(),
                    row.harness.as_str().to_owned(),
                    status,
                    format_opt_ms_u64(row.exit_ms),
                    format_opt_ms_u64(row.relaunch_registered_ms),
                    format_opt_ms_u64(row.relaunch_listener_ms),
                    format_opt_ms_u64(row.post_resume_round_trip_ms),
                    detail,
                ]
            })
            .collect();
        let table = render_table(
            &[
                "Role",
                "Harness",
                "Status",
                "Exit",
                "Re-Register",
                "Listener",
                "Post-Resume RT",
                "Detail",
            ],
            &rows,
            &[false, false, false, true, true, true, true, false],
        );
        sections.push(format!("Continue Resume\n{table}"));
    }

    format!("{}\n", sections.join("\n\n"))
}

pub(crate) fn emit_checkpoint_pass_event(
    cfg: &RunConfig,
    report: &VerifyPassReport,
) -> Result<(), DriverError> {
    if cfg.json {
        let mut val = serde_json::to_value(report)
            .map_err(|err| DriverError::Runtime(format!("serialize checkpoint event: {err}")))?;
        if let Value::Object(ref mut map) = val {
            map.insert("event".to_owned(), Value::String("checkpoint".to_owned()));
            map.insert("status".to_owned(), Value::String("pass".to_owned()));
        }
        println!("{}", to_compact_json(&val)?);
        return Ok(());
    }

    if report.index == 0 {
        println!(
            "[PASS t+{}] checkpoint {}/{} (initial): nonce={} peers={} pairs={} delivered={} revoked={} verify_ms={}",
            report.checkpoint,
            report.index,
            report.total,
            report.nonce,
            report.peers_verified,
            report.pairs_verified,
            report.message_counts.delivered,
            report.message_counts.revoked,
            report.timings.total_verify_ms
        );
    } else {
        println!(
            "[PASS t+{}] checkpoint {}/{} (elapsed={}s): nonce={} peers={} pairs={} delivered={} revoked={} verify_ms={}",
            report.checkpoint,
            report.index,
            report.total,
            report.elapsed_seconds,
            report.nonce,
            report.peers_verified,
            report.pairs_verified,
            report.message_counts.delivered,
            report.message_counts.revoked,
            report.timings.total_verify_ms
        );
    }
    Ok(())
}

pub(crate) fn emit_checkpoint_fail_event(
    cfg: &RunConfig,
    checkpoint_label: &str,
    checkpoint_index: usize,
    total_checkpoints: usize,
    elapsed: Duration,
    exit_code: u8,
) -> Result<(), DriverError> {
    let elapsed_seconds = elapsed.as_secs();
    let elapsed_millis = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
    if cfg.json {
        let payload = json!({
            "event": "checkpoint",
            "status": "fail",
            "ok": false,
            "run_id": cfg.run_id,
            "backend": cfg.backend,
            "scenario": cfg.scenario,
            "checkpoint": checkpoint_label,
            "index": checkpoint_index,
            "total": total_checkpoints,
            "elapsed_seconds": elapsed_seconds,
            "elapsed_millis": elapsed_millis,
            "exit_code": exit_code
        });
        println!("{}", to_compact_json(&payload)?);
        return Ok(());
    }

    if checkpoint_index == 0 {
        println!(
            "[FAIL t+{checkpoint_label}] checkpoint {checkpoint_index}/{total_checkpoints} (initial): exit_code={exit_code}"
        );
    } else {
        println!(
            "[FAIL t+{checkpoint_label}] checkpoint {checkpoint_index}/{total_checkpoints} (elapsed={elapsed_seconds}s): exit_code={exit_code}"
        );
    }
    Ok(())
}

pub(crate) fn emit_soak_summary(
    cfg: &RunConfig,
    passed: bool,
    passed_count: usize,
    total_count: usize,
    elapsed: Duration,
    exit_code: u8,
) -> Result<(), DriverError> {
    let status = if passed { "pass" } else { "fail" };
    let elapsed_seconds = elapsed.as_secs();
    let elapsed_millis = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
    if cfg.json {
        let payload = json!({
            "event": "summary",
            "status": status,
            "ok": exit_code == 0,
            "exit_code": exit_code,
            "run_id": cfg.run_id,
            "backend": cfg.backend,
            "scenario": cfg.scenario,
            "checkpoints_passed": passed_count,
            "checkpoints_total": total_count,
            "elapsed_seconds": elapsed_seconds,
            "elapsed_millis": elapsed_millis
        });
        println!("{}", to_compact_json(&payload)?);
        return Ok(());
    }

    if passed {
        println!(
            "PASS: verified agentelegraph-e2e soak (run-id: {}, backend: {}, scenario: {}, checkpoints: {passed_count}/{total_count}, elapsed: {elapsed_seconds}s)",
            cfg.run_id,
            cfg.backend.as_str(),
            cfg.scenario.as_str()
        );
    } else {
        println!(
            "FAIL: agentelegraph-e2e soak failed (run-id: {}, checkpoints_passed: {passed_count}/{total_count}, elapsed: {elapsed_seconds}s, exit_code: {exit_code})",
            cfg.run_id
        );
    }
    Ok(())
}

pub(crate) async fn execute_verify_single(
    cfg: &RunConfig,
    resolved_broker_bin: &Path,
) -> Result<VerifyPassReport, DriverError> {
    let desired = compute_desired_spec(cfg, resolved_broker_bin);
    verify_checkpoint_pass(cfg, &desired, "0s", 0, 0, Duration::ZERO).await
}

pub(crate) fn print_verify_human_report(
    cfg: &RunConfig,
    report: &VerifyPassReport,
    total_run_ms: Option<u64>,
    total_apply_ms: Option<u64>,
    peer_startup: &[PeerStartupTiming],
) {
    println!(
        "PASS: verified agentelegraph-e2e (run-id: {}, backend: {}, scenario: {}, transport: {}, nonce: {})",
        cfg.run_id,
        cfg.backend.as_str(),
        cfg.scenario.as_str(),
        cfg.transport.as_str(),
        report.nonce
    );
    println!("  mcp_tools:      {}", report.mcp_tools.join(", "));
    println!("  sessions:       {}", report.sessions_count);
    println!(
        "  message_counts: delivered={} revoked={} pending={}",
        report.message_counts.delivered,
        report.message_counts.revoked,
        report.message_counts.pending
    );
    println!();
    print!(
        "{}",
        format_benchmark_summary(report, total_run_ms, total_apply_ms, peer_startup)
    );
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn live_prompts_never_contain_checked_sentinels_or_tool_names() {
        let nonce = "e2e-nonce-unit-h0";
        let prompts = [
            live_tools_audit_prompt().to_owned(),
            live_receiver_prompt("peer-alpha", nonce),
            live_sender_prompt("peer-beta", nonce),
            live_sync_responder_prompt("peer-alpha", nonce),
            live_sync_requester_prompt("peer-beta", nonce, 20),
        ];
        let forbidden = [
            "ACK_TOOLS=",
            "TOOLS_VISIBLE:",
            "ROUND_TRIP_DONE=",
            "SYNC_REPLY_DONE=",
            "PING e2e-nonce-unit-h0",
            "PONG e2e-nonce-unit-h0",
            "SYNC_PING e2e-nonce-unit-h0",
            "SYNC_PONG e2e-nonce-unit-h0",
            "list_sessions",
            "send_message",
            "revoke_message",
            "wait_for_message",
            "register",
        ];
        for prompt in &prompts {
            for token in forbidden {
                assert!(
                    !prompt.contains(token),
                    "live prompt must not contain checked sentinel/tool token {token:?}: {prompt}"
                );
            }
        }
    }

    #[test]
    fn continue_support_classifies_all_harnesses() {
        for supported in [
            PeerHarness::Mock,
            PeerHarness::Live(Harness::Antigravity),
            PeerHarness::Live(Harness::ClaudeCode),
            PeerHarness::Live(Harness::OpenCode),
        ] {
            assert!(continue_support_reason(supported).is_ok());
        }
        let codex_err = continue_support_reason(PeerHarness::Live(Harness::Codex)).unwrap_err();
        assert!(codex_err.contains("codex"));
        assert!(codex_err.contains("--continue"));
    }

    #[test]
    fn ack_wait_state_machine_handles_complete_grace_timeout_and_missing_prefix() {
        let t0 = Instant::now();
        let overall = t0 + Duration::from_secs(30);
        let grace = Duration::from_secs(8);

        // 1. Missing prefix stays in WaitingForAck until overall deadline.
        assert_eq!(
            step_ack_wait(
                AckWaitPhase::WaitingForAck,
                AckScreenState::MissingPrefix,
                t0,
                overall,
                grace,
            ),
            AckWaitStep::Continue(AckWaitPhase::WaitingForAck)
        );
        assert_eq!(
            step_ack_wait(
                AckWaitPhase::WaitingForAck,
                AckScreenState::MissingPrefix,
                overall,
                overall,
                grace,
            ),
            AckWaitStep::TimedOut
        );

        // 2. Incomplete ACK_TOOLS enters GracePeriod and fails once grace elapses.
        let step1 = step_ack_wait(
            AckWaitPhase::WaitingForAck,
            AckScreenState::Incomplete {
                error: "missing revoke_message".to_owned(),
            },
            t0,
            overall,
            grace,
        );
        let phase_grace = match step1 {
            AckWaitStep::Continue(p @ AckWaitPhase::GracePeriod { .. }) => p,
            AckWaitStep::Continue(AckWaitPhase::WaitingForAck)
            | AckWaitStep::Verified
            | AckWaitStep::Failed(_)
            | AckWaitStep::TimedOut => panic!("expected GracePeriod, got {step1:?}"),
        };
        assert_eq!(
            step_ack_wait(
                phase_grace,
                AckScreenState::Complete,
                t0 + Duration::from_secs(2),
                overall,
                grace,
            ),
            AckWaitStep::Verified
        );
        assert_eq!(
            step_ack_wait(
                phase_grace,
                AckScreenState::Incomplete {
                    error: "missing revoke_message".to_owned(),
                },
                t0 + Duration::from_secs(9),
                overall,
                grace,
            ),
            AckWaitStep::Failed("missing revoke_message".to_owned())
        );

        // 3. AckScreenState::from_check classifies live_verify output accurately.
        let missing_check = check_ack_tools_screen("no ack here");
        assert_eq!(
            AckScreenState::from_check(&missing_check),
            AckScreenState::MissingPrefix
        );
        let partial_check = check_ack_tools_screen("ACK_TOOLS=register, list_sessions\n");
        assert!(matches!(
            AckScreenState::from_check(&partial_check),
            AckScreenState::Incomplete { .. }
        ));
        let ok_check = check_ack_tools_screen(
            "ACK_TOOLS=register, list_sessions, send_message, revoke_message, wait_for_message\n",
        );
        assert_eq!(
            AckScreenState::from_check(&ok_check),
            AckScreenState::Complete
        );
    }

    #[test]
    fn format_benchmark_summary_renders_all_workflow_sections() {
        let report = VerifyPassReport {
            ok: true,
            run_id: "bench-01".to_owned(),
            backend: Backend::Tmux,
            scenario: Scenario::Mock,
            transport: TransportArg::StdioProxy,
            workflows: WorkflowKind::ALL.to_vec(),
            nonce: "nonce-1".to_owned(),
            checkpoint: "0s".to_owned(),
            index: 0,
            total: 0,
            elapsed_seconds: 0,
            elapsed_millis: 0,
            peers_verified: 2,
            pairs_verified: 1,
            mcp_tools: EXPECTED_MCP_TOOLS.iter().map(|s| (*s).to_owned()).collect(),
            sessions_count: 2,
            message_counts: MessageCounts {
                pending: 0,
                delivered: 6,
                revoked: 1,
            },
            timings: VerifyTimings {
                mcp_probe_ms: 12,
                tools_audit_ms: BTreeMap::from([
                    ("peer-alpha".to_owned(), 5),
                    ("peer-beta".to_owned(), 6),
                ]),
                round_trips: vec![RoundTripTiming {
                    from_role: "peer-alpha".to_owned(),
                    to_role: "peer-beta".to_owned(),
                    total_ms: 88,
                    ping_broker_delivery_ms: Some(2),
                    pong_broker_delivery_ms: Some(3),
                    turn_around_ms: Some(41),
                }],
                revoke_ms: Some(19),
                sync_reply: Some(SyncReplyTiming {
                    from_role: "peer-alpha".to_owned(),
                    to_role: "peer-beta".to_owned(),
                    total_ms: 54,
                    ping_broker_delivery_ms: Some(1),
                    pong_broker_delivery_ms: Some(2),
                    listener_preserved: true,
                }),
                broker_restart: Some(BrokerRestartTiming {
                    broker_restart_ms: 210,
                    post_restart_round_trip_ms: 75,
                    sessions_preserved: 2,
                    ping_broker_delivery_ms: Some(2),
                    pong_broker_delivery_ms: Some(2),
                }),
                continue_resume: vec![
                    ContinueResumeTiming {
                        role: "peer-alpha".to_owned(),
                        harness: PeerHarness::Live(Harness::Antigravity),
                        session_id: "agentelegraph-e2e-bench-01-peer-alpha".to_owned(),
                        skipped_reason: None,
                        exit_ms: Some(120),
                        relaunch_registered_ms: Some(340),
                        relaunch_listener_ms: Some(420),
                        session_id_preserved: Some(true),
                        post_resume_round_trip_ms: Some(66),
                        ping_broker_delivery_ms: Some(1),
                        pong_broker_delivery_ms: Some(2),
                    },
                    ContinueResumeTiming {
                        role: "peer-beta".to_owned(),
                        harness: PeerHarness::Live(Harness::Codex),
                        session_id: "agentelegraph-e2e-bench-01-peer-beta".to_owned(),
                        skipped_reason: Some(
                            "codex CLI does not support --continue resume flag".to_owned(),
                        ),
                        exit_ms: None,
                        relaunch_registered_ms: None,
                        relaunch_listener_ms: None,
                        session_id_preserved: None,
                        post_resume_round_trip_ms: None,
                        ping_broker_delivery_ms: None,
                        pong_broker_delivery_ms: None,
                    },
                ],
                total_verify_ms: 950,
            },
        };
        let startup = vec![PeerStartupTiming {
            role: "peer-alpha".to_owned(),
            harness: PeerHarness::Live(Harness::Antigravity),
            session_id: "agentelegraph-e2e-bench-01-peer-alpha".to_owned(),
            pane_spawn_ms: 30,
            registered_ms: 200,
            listener_parked_ms: Some(450),
        }];

        let rendered = format_benchmark_summary(&report, Some(1500), Some(500), &startup);
        for needle in [
            "Benchmark Summary",
            "transport: stdio-proxy",
            "workflows: core,sync-reply,restart,continue",
            "Total run:",
            "1500 ms",
            "Peer Startup",
            "450 ms",
            "Tools Audit",
            "Core Round-Trips",
            "peer-alpha -> peer-beta",
            "Sync-Reply",
            "Broker Restart",
            "210 ms",
            "Continue Resume",
            "skipped",
            "codex CLI does not support --continue resume flag",
        ] {
            assert!(
                rendered.contains(needle),
                "benchmark table missing {needle:?}:\n{rendered}"
            );
        }
    }
}
