use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use agentelegraph::client::BrokerClient;
use agentelegraph::util::now_unix_ms;
use tokio::time::Instant;

use crate::cli::{DriverError, RunConfig, Scenario, TransportArg};
use crate::live_verify::check_sentinel_on_screen;
use crate::mock_peer::EXPECTED_MCP_TOOLS;
use crate::reconcile::{
    LivePromptState, build_peer_command, maybe_handle_live_startup_prompts, mux_capture_screen,
    mux_ensure_pane, mux_send_key, mux_send_line, op_ensure_broker_ready, op_ensure_pane_broker,
};
use crate::state::{
    DesiredPeerSpec, DesiredSpec, elapsed_ms, mux_observe_for, pid_is_alive,
    query_sqlite_session_liveness, read_broker_port, read_pid_file, read_pid_state,
    send_signal_to_pid, session_is_listening,
};

use super::ack::{
    count_sqlite_messages, dump_failure_diagnostics, extract_round_trip_sqlite_timings,
    find_unexpected_workspace_session, live_receiver_prompt, live_sender_prompt,
    live_sync_requester_prompt, live_sync_responder_prompt, live_tools_audit_prompt,
    wait_live_tools_ack, wait_screen_contains, wait_screen_contains_all, wait_session_listening,
};
use super::{
    BrokerRestartTiming, ContinueResumeTiming, RoundTripTiming, SyncReplyTiming,
    continue_support_reason,
};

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

pub(super) async fn run_core_workflow(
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

pub(super) async fn run_sync_reply_workflow(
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

pub(super) async fn run_broker_restart_workflow(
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

pub(super) async fn run_continue_resume_workflow(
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

pub(super) async fn wait_until_checkpoint(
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
