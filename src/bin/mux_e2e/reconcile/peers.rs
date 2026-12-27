//! Peer pane launch, startup prompt handling, and readiness polling for `agentelegraph-mux-e2e`.

use std::path::Path;
use std::time::Duration;

use agentelegraph::client::BrokerClient;
use agentelegraph::core::env::{
    ENV_LAUNCH_SYNC_MUX_TITLE, ENV_REGISTER_TIMING_DIR, ENV_SERVER_PORT_OVERRIDE, ENV_URL,
};
use agentelegraph::core::{Harness, MuxE2eLaunchInput};
use agentelegraph::util::path::find_on_path;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use tokio::time::Instant;

use crate::cli::{DriverError, PeerHarness, RunConfig, Scenario};
use crate::live_verify::{
    matches_agy_thought_prompt, matches_ink_bypass_prompt, matches_ink_option,
    matches_ink_trust_prompt,
};
use crate::state::{
    DesiredPeerSpec, DesiredSpec, PeerStartupTiming, elapsed_ms, mux_observe_for,
    query_active_sessions, read_broker_port, read_pid_file, session_is_listening,
};

use super::config::{
    codex_mcp_config_override, peer_mock_state_file, peer_xdg_cache_dir, peer_xdg_state_dir,
};
use super::{
    create_symlink_force, current_driver_exe, mux_capture_screen, mux_ensure_pane, mux_send_key,
    mux_send_line,
};

fn sqlite_session_registered(db_path: &Path, session_id: &str) -> bool {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(conn) = Connection::open_with_flags(db_path, flags) else {
        return false;
    };
    conn.query_row(
        "SELECT COUNT(*) FROM sessions WHERE session_id = ?1",
        [session_id],
        |row| row.get::<_, i64>(0),
    )
    .is_ok_and(|count| count >= 1)
}

#[derive(Debug, Default)]
pub(crate) struct LivePromptState {
    handled_trust: bool,
    handled_bypass: bool,
    agy_retry_sent: bool,
}

pub(crate) fn agy_startup_retry_prompt(session_id: &str, resume: bool) -> String {
    if resume {
        "Check your MCP tools now and re-register with the agentelegraph broker preserving your existing session name in listen mode.".to_owned()
    } else {
        format!(
            "Check your MCP tools now and register with the agentelegraph broker as \"{session_id}\" in listen mode."
        )
    }
}

pub(crate) fn should_send_agy_startup_retry(
    needs_agy_retry: bool,
    agy_retry_sent: bool,
    screen: &str,
) -> bool {
    needs_agy_retry && !agy_retry_sent && matches_agy_thought_prompt(screen)
}

pub(crate) async fn maybe_handle_live_startup_prompts(
    cfg: &RunConfig,
    peer: &DesiredPeerSpec,
    state: &mut LivePromptState,
    resume: bool,
) {
    if cfg.scenario != Scenario::Live {
        return;
    }
    let Ok(screen) = mux_capture_screen(cfg, &peer.role) else {
        return;
    };
    let needs_agy_retry = match peer.harness {
        PeerHarness::Live(harness) => harness.adapter().needs_agy_startup_retry(),
        PeerHarness::Mock => false,
    };
    if !state.handled_trust && matches_ink_trust_prompt(&screen) {
        if matches_ink_option(&screen, "No, exit") {
            let _ = mux_send_key(cfg, &peer.role, "down");
            tokio::time::sleep(Duration::from_millis(250)).await;
        } else if matches_ink_option(&screen, "Yes") || screen.contains("Yes, proceed") {
            let _ = mux_send_key(cfg, &peer.role, "enter");
            state.handled_trust = true;
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    } else if !state.handled_bypass && matches_ink_bypass_prompt(&screen) {
        if matches_ink_option(&screen, "No, exit") {
            let _ = mux_send_key(cfg, &peer.role, "down");
            tokio::time::sleep(Duration::from_millis(250)).await;
        } else if matches_ink_option(&screen, "Yes") {
            let _ = mux_send_key(cfg, &peer.role, "enter");
            state.handled_bypass = true;
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    } else if should_send_agy_startup_retry(needs_agy_retry, state.agy_retry_sent, &screen) {
        cfg.log_info(&format!(
            "[apply] retrying agy registration in {} after startup MCP initialization",
            peer.role
        ));
        tokio::time::sleep(Duration::from_secs(1)).await;
        let retry_prompt = agy_startup_retry_prompt(&peer.session_id, resume);
        let _ = mux_send_line(cfg, &peer.role, &retry_prompt).await;
        state.agy_retry_sent = true;
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

pub(crate) fn build_peer_command_with_paths(
    cfg: &RunConfig,
    peer: &DesiredPeerSpec,
    driver_exe: &Path,
    broker_bin: &str,
    port: u16,
    harness_bin_str: Option<&str>,
    resume: bool,
) -> Result<Vec<String>, DriverError> {
    let mcp_url = format!("http://127.0.0.1:{port}/mcp");
    let state_file = peer_mock_state_file(&cfg.run_dir, &peer.role);

    match cfg.scenario {
        Scenario::Mock => {
            let pid_file_str = peer.pid_file.display().to_string();
            let work_dir_str = peer.work_dir.display().to_string();
            let mut cmd = vec![
                driver_exe.display().to_string(),
                "_role-launch".to_owned(),
                "--pid-file".to_owned(),
                pid_file_str.clone(),
                "--work-dir".to_owned(),
                work_dir_str.clone(),
                "--env".to_owned(),
                format!("AGENTELEGRAPH_E2E_PID_FILE={pid_file_str}"),
                "--".to_owned(),
                peer.launcher_path.display().to_string(),
                "_mock-peer".to_owned(),
                "--run-id".to_owned(),
                cfg.run_id.clone(),
                "--role".to_owned(),
                peer.role.clone(),
                "--vendor".to_owned(),
                peer.vendor.clone(),
                "--workspace".to_owned(),
                work_dir_str,
                "--mcp-url".to_owned(),
                mcp_url,
                "--transport".to_owned(),
                cfg.transport.as_str().to_owned(),
                "--broker-bin".to_owned(),
                broker_bin.to_owned(),
                "--state-file".to_owned(),
                state_file.display().to_string(),
            ];
            if resume {
                cmd.push("--resume".to_owned());
            } else {
                cmd.push("--session-id".to_owned());
                cmd.push(peer.session_id.clone());
            }
            Ok(cmd)
        }
        Scenario::Live => {
            let PeerHarness::Live(harness) = peer.harness else {
                return Err(DriverError::Runtime(
                    "unsupported live harness: mock".to_owned(),
                ));
            };
            let adapter = harness.adapter();

            let harness_bin_owned;
            let harness_bin = match harness_bin_str {
                Some(path) => path,
                None => {
                    let found = find_on_path(adapter.binary_name()).ok_or_else(|| {
                        DriverError::Runtime(format!(
                            "live harness CLI '{}' not found on PATH",
                            peer.harness
                        ))
                    })?;
                    harness_bin_owned = found.display().to_string();
                    &harness_bin_owned
                }
            };
            let xdg_state = peer_xdg_state_dir(&cfg.run_dir, &peer.role);
            let xdg_cache = peer_xdg_cache_dir(&cfg.run_dir, &peer.role);
            let timing_dir = cfg.run_dir.join("register-timing");
            let bin_dir = cfg.run_dir.join("bin");
            let prepended_path = match std::env::var("PATH") {
                Ok(existing) if !existing.is_empty() => {
                    format!("{}:{existing}", bin_dir.display())
                }
                _ => bin_dir.display().to_string(),
            };

            let codex_mcp = if harness == Harness::Codex && !resume {
                Some(codex_mcp_config_override(
                    cfg.transport,
                    broker_bin,
                    &mcp_url,
                )?)
            } else {
                None
            };
            let opencode_compact = if harness == Harness::OpenCode {
                let oc_path = cfg
                    .run_dir
                    .join(format!("config/opencode-{}.json", peer.role));
                let oc_raw = std::fs::read_to_string(&oc_path).map_err(|err| {
                    DriverError::Runtime(format!("read {}: {err}", oc_path.display()))
                })?;
                let oc_val: Value = serde_json::from_str(&oc_raw)
                    .map_err(|err| DriverError::Runtime(err.to_string()))?;
                Some(
                    serde_json::to_string(&oc_val)
                        .map_err(|err| DriverError::Runtime(err.to_string()))?,
                )
            } else {
                None
            };

            let fragment = adapter
                .build_mux_e2e_launch_fragment(&MuxE2eLaunchInput {
                    run_dir: &cfg.run_dir,
                    work_dir: &peer.work_dir,
                    role: &peer.role,
                    resume,
                    codex_mcp_override: codex_mcp.as_deref(),
                    opencode_compact_config: opencode_compact.as_deref(),
                })
                .map_err(|reason| DriverError::Runtime(reason.to_owned()))?;

            let mut base = vec![
                driver_exe.display().to_string(),
                "_role-launch".to_owned(),
                "--pid-file".to_owned(),
                peer.pid_file.display().to_string(),
                "--work-dir".to_owned(),
                peer.work_dir.display().to_string(),
                "--env".to_owned(),
                format!("PATH={prepended_path}"),
                "--env".to_owned(),
                format!("XDG_STATE_HOME={}", xdg_state.display()),
                "--env".to_owned(),
                format!("XDG_CACHE_HOME={}", xdg_cache.display()),
                "--env".to_owned(),
                format!("{ENV_REGISTER_TIMING_DIR}={}", timing_dir.display()),
                "--env".to_owned(),
                format!("{ENV_URL}={mcp_url}"),
                "--env".to_owned(),
                format!("{ENV_SERVER_PORT_OVERRIDE}={port}"),
                "--env".to_owned(),
                format!("{ENV_LAUNCH_SYNC_MUX_TITLE}=false"),
            ];
            for (k, v) in fragment.extra_env {
                base.extend(["--env".to_owned(), format!("{k}={v}")]);
            }
            base.extend([
                "--".to_owned(),
                broker_bin.to_owned(),
                "launch".to_owned(),
                adapter.binary_name().to_owned(),
                "--bin".to_owned(),
                harness_bin.to_owned(),
            ]);
            if !resume {
                base.extend(["--name".to_owned(), peer.session_id.clone()]);
            }
            base.extend([
                "--mode".to_owned(),
                "listen".to_owned(),
                "--port".to_owned(),
                port.to_string(),
                "--check-broker".to_owned(),
                "--".to_owned(),
            ]);
            base.extend(fragment.trailing_args);
            Ok(base)
        }
    }
}

pub(crate) fn build_peer_command(
    cfg: &RunConfig,
    peer: &DesiredPeerSpec,
    broker_bin: &Path,
    port: u16,
    resume: bool,
) -> Result<Vec<String>, DriverError> {
    let driver_exe = current_driver_exe()?;
    if cfg.scenario == Scenario::Mock {
        create_symlink_force(&driver_exe, &peer.launcher_path)?;
    }
    let broker_bin_str = broker_bin.display().to_string();
    build_peer_command_with_paths(cfg, peer, &driver_exe, &broker_bin_str, port, None, resume)
}

fn live_listener_grace_window(harness: PeerHarness, timeout_seconds: u64) -> Duration {
    let max_secs = match harness {
        PeerHarness::Live(h) => h.adapter().live_listener_grace_secs(),
        PeerHarness::Mock => 45,
    };
    Duration::from_secs(timeout_seconds.min(max_secs))
}

pub(crate) async fn op_ensure_pane_peer(
    cfg: &RunConfig,
    desired: &DesiredSpec,
    peer: &DesiredPeerSpec,
    broker_bin: &Path,
) -> Result<PeerStartupTiming, DriverError> {
    let port = read_broker_port(&cfg.run_dir)
        .ok_or_else(|| DriverError::Runtime("broker.port missing".to_owned()))?;
    let command = build_peer_command(cfg, peer, broker_bin, port, false)?;

    let peer_started = Instant::now();
    mux_ensure_pane(cfg, &peer.role, &peer.work_dir, &command).await?;
    let pane_spawn_ms = elapsed_ms(peer_started);

    let deadline = Instant::now() + Duration::from_secs(cfg.timeout_seconds);
    let db_path = desired.db_path.as_path();
    let pid_file = peer.pid_file.as_path();
    let client =
        BrokerClient::from_base_url(format!("http://127.0.0.1:{port}"), Duration::from_secs(2))
            .map_err(|err| DriverError::Runtime(err.to_string()))?;

    let mut prompt_state = LivePromptState::default();
    let mut poll_delay = Duration::from_millis(25);
    let mut registered_ms: Option<u64> = None;
    let mut listener_deadline: Option<Instant> = None;

    loop {
        let mux_obs = mux_observe_for(cfg);
        if mux_obs
            .panes
            .iter()
            .any(|p| p.role == peer.role && !p.liveness.is_alive())
        {
            if let Ok(screen) = mux_capture_screen(cfg, &peer.role) {
                eprintln!("{screen}");
            }
            return Err(DriverError::Runtime(format!(
                "peer pane {} ({}) exited unexpectedly",
                peer.role, peer.session_id
            )));
        }

        maybe_handle_live_startup_prompts(cfg, peer, &mut prompt_state, false).await;

        if read_pid_file(pid_file).is_some()
            && let Ok(sessions) = query_active_sessions(&client).await
            && sessions
                .iter()
                .any(|s| s.session_id.as_str() == peer.session_id)
            && sqlite_session_registered(db_path, &peer.session_id)
        {
            let ready_for_registration = match cfg.scenario {
                Scenario::Mock => mux_capture_screen(cfg, &peer.role)
                    .is_ok_and(|screen| screen.contains(&format!("[READY] {}", peer.session_id))),
                Scenario::Live => true,
            };

            if ready_for_registration {
                let reg_ms = *registered_ms.get_or_insert_with(|| elapsed_ms(peer_started));
                let is_listening = session_is_listening(&sessions, &peer.session_id);
                if is_listening {
                    return Ok(PeerStartupTiming {
                        role: peer.role.clone(),
                        harness: peer.harness,
                        session_id: peer.session_id.clone(),
                        pane_spawn_ms,
                        registered_ms: reg_ms,
                        listener_parked_ms: Some(elapsed_ms(peer_started)),
                    });
                }

                match cfg.scenario {
                    Scenario::Mock => {
                        return Ok(PeerStartupTiming {
                            role: peer.role.clone(),
                            harness: peer.harness,
                            session_id: peer.session_id.clone(),
                            pane_spawn_ms,
                            registered_ms: reg_ms,
                            listener_parked_ms: None,
                        });
                    }
                    Scenario::Live => {
                        let wait_until = *listener_deadline.get_or_insert_with(|| {
                            (Instant::now()
                                + live_listener_grace_window(peer.harness, cfg.timeout_seconds))
                            .min(deadline)
                        });
                        if Instant::now() >= wait_until {
                            cfg.log_info(&format!(
                                "[apply] peer {} ({}) registered in {}ms; listener not yet parked within grace window",
                                peer.role, peer.session_id, reg_ms
                            ));
                            return Ok(PeerStartupTiming {
                                role: peer.role.clone(),
                                harness: peer.harness,
                                session_id: peer.session_id.clone(),
                                pane_spawn_ms,
                                registered_ms: reg_ms,
                                listener_parked_ms: None,
                            });
                        }
                    }
                }
            }
        }

        if Instant::now() >= deadline {
            if let Some(reg_ms) = registered_ms {
                return Ok(PeerStartupTiming {
                    role: peer.role.clone(),
                    harness: peer.harness,
                    session_id: peer.session_id.clone(),
                    pane_spawn_ms,
                    registered_ms: reg_ms,
                    listener_parked_ms: None,
                });
            }
            if let Ok(screen) = mux_capture_screen(cfg, &peer.role) {
                eprintln!("{screen}");
            }
            return Err(DriverError::Timeout(format!(
                "timed out waiting for peer {} ({}) to become ready and registered",
                peer.session_id, peer.role
            )));
        }
        tokio::time::sleep(poll_delay).await;
        poll_delay = (poll_delay * 2).min(Duration::from_millis(250));
    }
}

#[cfg(test)]
mod tests {
    use super::{agy_startup_retry_prompt, should_send_agy_startup_retry};

    #[test]
    fn agy_startup_retry_prompt_branches_for_fresh_and_resumed_sessions() {
        let fresh = agy_startup_retry_prompt("agy-alpha", false);
        assert!(
            fresh.contains("as \"agy-alpha\" in listen mode"),
            "unexpected fresh retry prompt: {fresh:?}"
        );
        assert!(!fresh.contains("preserving your existing session name"));

        let resumed = agy_startup_retry_prompt("agy-alpha", true);
        assert!(
            resumed.contains("preserving your existing session name in listen mode"),
            "unexpected resumed retry prompt: {resumed:?}"
        );
        assert!(!resumed.contains("agy-alpha"));
    }

    #[test]
    fn should_send_agy_startup_retry_triggers_once_for_thought_prompt() {
        let screen = "Thought for 2s\nAuto mode: off\n";
        assert!(should_send_agy_startup_retry(true, false, screen));
        assert!(!should_send_agy_startup_retry(true, true, screen));
        assert!(!should_send_agy_startup_retry(false, false, screen));
        assert!(!should_send_agy_startup_retry(true, false, "plain output"));
    }
}
