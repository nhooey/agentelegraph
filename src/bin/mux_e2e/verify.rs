use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agentelegraph::client::BrokerClient;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::cli::{Backend, DriverError, EXIT_OK, RunConfig, Scenario};
use crate::live_verify::{check_ack_tools_screen, check_sentinel_on_screen};
use crate::mock_peer::{EXPECTED_MCP_TOOLS, probe_mcp_endpoint};
use crate::reconcile::{mux_capture_screen, mux_send_line};
use crate::state::{
    DesiredSpec, MessageCounts, compute_desired_spec, mux_observe_for, observe_state,
    read_broker_port, read_pid_state, to_compact_json, to_pretty_json,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct VerifyPassReport {
    pub(crate) ok: bool,
    pub(crate) run_id: String,
    pub(crate) backend: Backend,
    pub(crate) scenario: Scenario,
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

async fn wait_live_tools_ack(
    cfg: &RunConfig,
    role: &str,
    deadline: Instant,
    desired: &DesiredSpec,
) -> Result<(), DriverError> {
    let mut saw_ack_deadline: Option<Instant> = None;

    loop {
        let screen = mux_capture_screen(cfg, role).unwrap_or_default();
        let check = check_ack_tools_screen(&screen);
        if check.ok {
            return Ok(());
        }
        if let Some(ref err_msg) = check.error
            && !err_msg.starts_with("missing ACK_TOOLS=")
        {
            let grace =
                *saw_ack_deadline.get_or_insert_with(|| Instant::now() + Duration::from_secs(8));
            if Instant::now() >= grace {
                dump_failure_diagnostics(cfg, desired).await;
                return Err(DriverError::Runtime(format!("live peer {role}: {err_msg}")));
            }
        }

        if Instant::now() >= deadline {
            if let Some(err_msg) = check.error
                && !err_msg.starts_with("missing ACK_TOOLS=")
            {
                dump_failure_diagnostics(cfg, desired).await;
                return Err(DriverError::Runtime(format!("live peer {role}: {err_msg}")));
            }
            dump_failure_diagnostics(cfg, desired).await;
            return Err(DriverError::Timeout(format!(
                "timed out waiting for live tool audit output in pane {role}"
            )));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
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

async fn check_soak_liveness(
    cfg: &RunConfig,
    desired: &DesiredSpec,
    checkpoint_label: &str,
) -> Result<(), DriverError> {
    let broker_pid = read_pid_state(Path::new(&desired.broker.pid_file), &cfg.run_id);
    if !broker_pid.alive {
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
    if !mux.panes.iter().any(|p| p.role == "broker" && p.alive) {
        dump_failure_diagnostics(cfg, desired).await;
        return Err(DriverError::Runtime(format!(
            "broker pane died early before checkpoint t+{checkpoint_label}"
        )));
    }

    for peer in &desired.peers {
        let peer_pid = read_pid_state(Path::new(&peer.pid_file), &cfg.run_id);
        if !peer_pid.alive {
            dump_failure_diagnostics(cfg, desired).await;
            return Err(DriverError::Runtime(format!(
                "peer process {} exited early before checkpoint t+{checkpoint_label}",
                peer.role
            )));
        }
        if !mux.panes.iter().any(|p| p.role == peer.role && p.alive) {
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
    let obs = observe_state(cfg, desired).await;
    let port = read_broker_port(&cfg.run_dir);
    let db_path = Path::new(&desired.db_path);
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
    let mcp_url = format!("http://127.0.0.1:{port}/mcp");

    // 1. Verify MCP endpoint and all 5 tool schemas directly.
    let probe = probe_mcp_endpoint(&mcp_url, Duration::from_secs(15)).await;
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
            .any(|p| p.role == peer.role && p.pane_alive)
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

    let deadline = Instant::now() + Duration::from_secs(cfg.timeout_seconds);

    match cfg.scenario {
        Scenario::Mock => {
            // 3. Verify captured PTY tool list and banner on every mock peer.
            for peer in &desired.peers {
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
            }

            // 4. Interactive PTY ring round-trip across all configured peers.
            for i in 0..pair_count {
                let next_idx = (i + 1) % peer_count;
                let sender = &desired.peers[i];
                let receiver = &desired.peers[next_idx];
                let hop_nonce = format!("{nonce}-h{i}");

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

                mux_send_line(cfg, &sender.role, "list").await?;
                wait_screen_contains(cfg, &sender.role, "[SESSIONS]", deadline).await?;

                mux_send_line(
                    cfg,
                    &sender.role,
                    &format!("send {} PING {hop_nonce}", receiver.session_id),
                )
                .await?;
                let ping_needle = format!("PING {hop_nonce}");
                wait_screen_contains_all(cfg, &receiver.role, &["[RECV]", &ping_needle], deadline)
                    .await?;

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
                    &format!("send {} PONG {hop_nonce}", sender.session_id),
                )
                .await?;
                let pong_needle = format!("PONG {hop_nonce}");
                wait_screen_contains_all(cfg, &sender.role, &["[RECV]", &pong_needle], deadline)
                    .await?;

                let ping_rows = count_sqlite_messages(
                    db_path,
                    &sender.session_id,
                    &receiver.session_id,
                    "delivered",
                    &format!("%PING {hop_nonce}%"),
                )?;
                let pong_rows = count_sqlite_messages(
                    db_path,
                    &receiver.session_id,
                    &sender.session_id,
                    "delivered",
                    &format!("%PONG {hop_nonce}%"),
                )?;
                if ping_rows < 1 || pong_rows < 1 {
                    dump_failure_diagnostics(cfg, desired).await;
                    return Err(DriverError::Runtime(format!(
                        "SQLite verification failed for hop {i} ({}<->{}): ping={ping_rows} pong={pong_rows}",
                        sender.role, receiver.role
                    )));
                }
            }

            // 5. Verify revoke_message and its SQLite row.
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
        }
        Scenario::Live => {
            // Live interactive AI CLI verification: audit all 5 tools in each peer and run ring nonce round-trips.
            // Prompts avoid typing literal sentinel markers or checked tool names so PTY echo cannot pass verification.
            for peer in &desired.peers {
                let prompt = live_tools_audit_prompt();
                mux_send_line(cfg, &peer.role, prompt).await?;
                wait_live_tools_ack(cfg, &peer.role, deadline, desired).await?;
            }

            for i in 0..pair_count {
                let next_idx = (i + 1) % peer_count;
                let sender = &desired.peers[i];
                let receiver = &desired.peers[next_idx];
                let hop_nonce = format!("{nonce}-h{i}");

                let receiver_prompt = live_receiver_prompt(&sender.session_id, &hop_nonce);
                let sender_prompt = live_sender_prompt(&receiver.session_id, &hop_nonce);
                mux_send_line(cfg, &receiver.role, &receiver_prompt).await?;
                mux_send_line(cfg, &sender.role, &sender_prompt).await?;

                let expected_sentinel = format!("ROUND_TRIP_DONE={hop_nonce}");
                loop {
                    let ping_rows = count_sqlite_messages(
                        db_path,
                        &sender.session_id,
                        &receiver.session_id,
                        "delivered",
                        &format!("%PING {hop_nonce}%"),
                    )
                    .unwrap_or(0);
                    let pong_rows = count_sqlite_messages(
                        db_path,
                        &receiver.session_id,
                        &sender.session_id,
                        "delivered",
                        &format!("%PONG {hop_nonce}%"),
                    )
                    .unwrap_or(0);
                    if ping_rows >= 1 && pong_rows >= 1 {
                        let sender_screen =
                            mux_capture_screen(cfg, &sender.role).unwrap_or_default();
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
            }
        }
    }

    let final_obs = observe_state(cfg, desired).await;
    Ok(VerifyPassReport {
        ok: true,
        run_id: cfg.run_id.clone(),
        backend: cfg.backend,
        scenario: cfg.scenario,
        nonce,
        checkpoint: checkpoint_label.to_owned(),
        index: checkpoint_index,
        total: total_checkpoints,
        elapsed_seconds: elapsed.as_secs(),
        elapsed_millis: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
        peers_verified: peer_count,
        pairs_verified: pair_count,
        mcp_tools: probe.tools,
        sessions_count: final_obs.sqlite.sessions.len(),
        message_counts: final_obs.sqlite.message_counts,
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
            "[PASS t+{}] checkpoint {}/{} (initial): nonce={} peers={} pairs={} delivered={} revoked={}",
            report.checkpoint,
            report.index,
            report.total,
            report.nonce,
            report.peers_verified,
            report.pairs_verified,
            report.message_counts.delivered,
            report.message_counts.revoked
        );
    } else {
        println!(
            "[PASS t+{}] checkpoint {}/{} (elapsed={}s): nonce={} peers={} pairs={} delivered={} revoked={}",
            report.checkpoint,
            report.index,
            report.total,
            report.elapsed_seconds,
            report.nonce,
            report.peers_verified,
            report.pairs_verified,
            report.message_counts.delivered,
            report.message_counts.revoked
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
    resolved_broker_bin: &str,
) -> Result<VerifyPassReport, DriverError> {
    let desired = compute_desired_spec(cfg, resolved_broker_bin);
    verify_checkpoint_pass(cfg, &desired, "0s", 0, 0, Duration::ZERO).await
}

pub(crate) async fn cmd_verify(
    cfg: &RunConfig,
    resolved_broker_bin: &str,
) -> Result<u8, DriverError> {
    let desired = compute_desired_spec(cfg, resolved_broker_bin);

    if cfg.checkpoints.is_empty() {
        let report = verify_checkpoint_pass(cfg, &desired, "0s", 0, 0, Duration::ZERO).await?;
        if cfg.json {
            println!("{}", to_pretty_json(&report)?);
        } else {
            println!(
                "PASS: verified agentelegraph-e2e (run-id: {}, backend: {}, scenario: {}, nonce: {})",
                cfg.run_id,
                cfg.backend.as_str(),
                cfg.scenario.as_str(),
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
        ];
        let forbidden = [
            "ACK_TOOLS=",
            "TOOLS_VISIBLE:",
            "ROUND_TRIP_DONE=",
            "PING e2e-nonce-unit-h0",
            "PONG e2e-nonce-unit-h0",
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
}
