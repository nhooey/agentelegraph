use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::time::sleep;

use crate::cli::ProbeKind;
use crate::mock_server::{CancelSignals, RunningMockServer};
use crate::report::{ExitHangObservation, ProbeResult, ProbeStatus, make_probe_result};
use crate::runtime::{TmuxServerGuard, init_probe_workspace};
use crate::trust_prompt::{ProjectTrustPromptState, poll_and_confirm_project_trust_prompt};

use super::screen::{detect_auth_or_network_error, detect_exit_banner};

/// Pure execution stages of the `exit-hang` probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExitHangStage {
    WaitingForParkedTool,
    AwaitingExitBanner,
    AwaitingCleanExit,
    Finished(ExitHangTerminal),
}

/// Terminal phase reached by the `exit-hang` polling loop before final
/// domain outcome classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExitHangTerminal {
    NeverParked,
    BannerTimedOut { exited_without_banner: bool },
    ExitedAfterBanner,
    HungAfterBanner,
}

/// Events observed by the async probe shell and fed into `ExitHangStage::advance`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExitHangEvent {
    ParkedToolCalled,
    BannerSeen { pane_dead: bool },
    PaneExited { final_screen_has_banner: bool },
    StageTimedOut,
}

impl ExitHangStage {
    pub(crate) const fn advance(self, event: ExitHangEvent) -> Self {
        match (self, event) {
            (Self::WaitingForParkedTool, ExitHangEvent::ParkedToolCalled) => {
                Self::AwaitingExitBanner
            }
            (
                Self::WaitingForParkedTool,
                ExitHangEvent::PaneExited { .. } | ExitHangEvent::StageTimedOut,
            ) => Self::Finished(ExitHangTerminal::NeverParked),
            (Self::WaitingForParkedTool, ExitHangEvent::BannerSeen { .. }) => self,

            (Self::AwaitingExitBanner, ExitHangEvent::BannerSeen { pane_dead: true }) => {
                Self::Finished(ExitHangTerminal::ExitedAfterBanner)
            }
            (Self::AwaitingExitBanner, ExitHangEvent::BannerSeen { pane_dead: false }) => {
                Self::AwaitingCleanExit
            }
            (
                Self::AwaitingExitBanner,
                ExitHangEvent::PaneExited {
                    final_screen_has_banner: true,
                },
            ) => Self::Finished(ExitHangTerminal::ExitedAfterBanner),
            (
                Self::AwaitingExitBanner,
                ExitHangEvent::PaneExited {
                    final_screen_has_banner: false,
                },
            ) => Self::Finished(ExitHangTerminal::BannerTimedOut {
                exited_without_banner: true,
            }),
            (Self::AwaitingExitBanner, ExitHangEvent::StageTimedOut) => {
                Self::Finished(ExitHangTerminal::BannerTimedOut {
                    exited_without_banner: false,
                })
            }
            (Self::AwaitingExitBanner, ExitHangEvent::ParkedToolCalled) => self,

            (Self::AwaitingCleanExit, ExitHangEvent::PaneExited { .. }) => {
                Self::Finished(ExitHangTerminal::ExitedAfterBanner)
            }
            (Self::AwaitingCleanExit, ExitHangEvent::StageTimedOut) => {
                Self::Finished(ExitHangTerminal::HungAfterBanner)
            }
            (
                Self::AwaitingCleanExit,
                ExitHangEvent::ParkedToolCalled | ExitHangEvent::BannerSeen { .. },
            ) => self,

            (
                Self::Finished(terminal),
                ExitHangEvent::ParkedToolCalled
                | ExitHangEvent::BannerSeen { .. }
                | ExitHangEvent::PaneExited { .. }
                | ExitHangEvent::StageTimedOut,
            ) => Self::Finished(terminal),
        }
    }
}

/// Final domain outcome of the `exit-hang` probe, decoupled from the
/// read-only `ExitHangObservation` JSON telemetry view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExitHangOutcome {
    AuthOrNetworkError {
        error: &'static str,
        parked_tool_called: bool,
        banner_seen: bool,
        exited_cleanly_after_banner: bool,
        timed_out: bool,
        signals: CancelSignals,
    },
    NeverParked {
        banner_seen: bool,
        signals: CancelSignals,
    },
    BannerNotSeen {
        exited_cleanly_after_banner: bool,
        signals: CancelSignals,
    },
    ExitedCleanlyAfterBanner {
        timed_out: bool,
        signals: CancelSignals,
    },
    HungAfterBanner {
        timed_out: bool,
        signals: CancelSignals,
    },
}

impl ExitHangOutcome {
    pub(crate) const fn from_terminal(
        terminal: ExitHangTerminal,
        parked_tool_called: bool,
        final_screen_has_banner: bool,
        signals: CancelSignals,
        auth_or_network_error: Option<&'static str>,
    ) -> Self {
        let (banner_seen, exited_cleanly_after_banner, timed_out) = match terminal {
            ExitHangTerminal::NeverParked => (final_screen_has_banner, false, true),
            ExitHangTerminal::BannerTimedOut {
                exited_without_banner,
            } => (final_screen_has_banner, exited_without_banner, true),
            ExitHangTerminal::ExitedAfterBanner => (true, true, false),
            ExitHangTerminal::HungAfterBanner => (true, false, false),
        };

        if let Some(error) = auth_or_network_error {
            return Self::AuthOrNetworkError {
                error,
                parked_tool_called,
                banner_seen,
                exited_cleanly_after_banner,
                timed_out,
                signals,
            };
        }

        if !parked_tool_called {
            return Self::NeverParked {
                banner_seen,
                signals,
            };
        }

        if !banner_seen {
            return Self::BannerNotSeen {
                exited_cleanly_after_banner,
                signals,
            };
        }

        if exited_cleanly_after_banner {
            Self::ExitedCleanlyAfterBanner { timed_out, signals }
        } else {
            Self::HungAfterBanner { timed_out, signals }
        }
    }

    pub(crate) const fn observation(self) -> ExitHangObservation {
        match self {
            Self::AuthOrNetworkError {
                error,
                parked_tool_called,
                banner_seen,
                exited_cleanly_after_banner,
                timed_out,
                signals,
            } => ExitHangObservation {
                parked_tool_called,
                banner_seen,
                cancel_notification_seen: signals.cancel_notification_seen,
                delete_mcp_seen: signals.delete_mcp_seen,
                stream_closed_by_client: signals.stream_closed_by_client,
                exited_cleanly_after_banner,
                timed_out,
                auth_or_network_error: Some(error),
            },
            Self::NeverParked {
                banner_seen,
                signals,
            } => ExitHangObservation {
                parked_tool_called: false,
                banner_seen,
                cancel_notification_seen: signals.cancel_notification_seen,
                delete_mcp_seen: signals.delete_mcp_seen,
                stream_closed_by_client: signals.stream_closed_by_client,
                exited_cleanly_after_banner: false,
                timed_out: true,
                auth_or_network_error: None,
            },
            Self::BannerNotSeen {
                exited_cleanly_after_banner,
                signals,
            } => ExitHangObservation {
                parked_tool_called: true,
                banner_seen: false,
                cancel_notification_seen: signals.cancel_notification_seen,
                delete_mcp_seen: signals.delete_mcp_seen,
                stream_closed_by_client: signals.stream_closed_by_client,
                exited_cleanly_after_banner,
                timed_out: true,
                auth_or_network_error: None,
            },
            Self::ExitedCleanlyAfterBanner { timed_out, signals } => ExitHangObservation {
                parked_tool_called: true,
                banner_seen: true,
                cancel_notification_seen: signals.cancel_notification_seen,
                delete_mcp_seen: signals.delete_mcp_seen,
                stream_closed_by_client: signals.stream_closed_by_client,
                exited_cleanly_after_banner: true,
                timed_out,
                auth_or_network_error: None,
            },
            Self::HungAfterBanner { timed_out, signals } => ExitHangObservation {
                parked_tool_called: true,
                banner_seen: true,
                cancel_notification_seen: signals.cancel_notification_seen,
                delete_mcp_seen: signals.delete_mcp_seen,
                stream_closed_by_client: signals.stream_closed_by_client,
                exited_cleanly_after_banner: false,
                timed_out,
                auth_or_network_error: None,
            },
        }
    }

    pub(crate) fn into_probe_result(self) -> ProbeResult {
        let spec = ProbeKind::ExitHang.spec();
        let obs = self.observation();
        let signals_json = serde_json::to_value(&obs).unwrap_or(Value::Null);

        let (status, reason) = match self {
            Self::AuthOrNetworkError { error, .. } => (
                ProbeStatus::Inconclusive,
                format!("agy hit an external auth/network condition ({error})"),
            ),
            Self::NeverParked { .. } => (
                ProbeStatus::Inconclusive,
                "bare agy never called the parked canary_park MCP tool before timeout".to_owned(),
            ),
            Self::BannerNotSeen { .. } => (
                ProbeStatus::Inconclusive,
                "agy did not print the /exit resume banner before timeout".to_owned(),
            ),
            Self::ExitedCleanlyAfterBanner { signals, .. } if signals.any() => (
                ProbeStatus::Fixed,
                "agy sent cancellation/disconnect and exited cleanly after /exit".to_owned(),
            ),
            Self::ExitedCleanlyAfterBanner { .. } => (
                ProbeStatus::Fixed,
                "agy exited cleanly after /exit without hanging on the parked MCP tool".to_owned(),
            ),
            Self::HungAfterBanner { signals, .. } if signals.any() => (
                ProbeStatus::Inconclusive,
                "agy sent a cancel/disconnect signal after /exit but did not exit cleanly within the check window".to_owned(),
            ),
            Self::HungAfterBanner { .. } => (
                ProbeStatus::StillBroken,
                "agy printed the exit banner and hung with zero MCP cancel/DELETE/close signals until released".to_owned(),
            ),
        };

        make_probe_result(spec, status, reason, signals_json)
    }
}

async fn drive_exit_hang_stages(
    server: &RunningMockServer,
    tmux: &TmuxServerGuard,
    target: &str,
    deadline: Instant,
) -> ExitHangTerminal {
    let mut stage = ExitHangStage::WaitingForParkedTool;
    loop {
        match stage {
            ExitHangStage::WaitingForParkedTool => {
                let mut trust_prompt = ProjectTrustPromptState::Pending;
                while Instant::now() < deadline {
                    if server.state.parked_tool_called.load(Ordering::SeqCst) {
                        stage = stage.advance(ExitHangEvent::ParkedToolCalled);
                        break;
                    }
                    if tmux.pane_is_dead(target) {
                        stage = stage.advance(ExitHangEvent::PaneExited {
                            final_screen_has_banner: false,
                        });
                        break;
                    }
                    let (next_trust_prompt, confirmed_now) =
                        poll_and_confirm_project_trust_prompt(trust_prompt, tmux, target).await;
                    trust_prompt = next_trust_prompt;
                    if confirmed_now {
                        continue;
                    }
                    sleep(Duration::from_millis(200)).await;
                }
                if stage == ExitHangStage::WaitingForParkedTool {
                    stage = stage.advance(ExitHangEvent::StageTimedOut);
                }
            }
            ExitHangStage::AwaitingExitBanner => {
                sleep(Duration::from_millis(400)).await;
                tmux.send_line(target, "/exit");

                let banner_deadline = (Instant::now() + Duration::from_secs(8)).min(deadline);
                while Instant::now() < banner_deadline {
                    let screen = tmux.capture_pane(target);
                    if detect_exit_banner(&screen) {
                        stage = stage.advance(ExitHangEvent::BannerSeen {
                            pane_dead: tmux.pane_is_dead(target),
                        });
                        break;
                    }
                    if tmux.pane_is_dead(target) {
                        let final_screen = tmux.capture_pane(target);
                        stage = stage.advance(ExitHangEvent::PaneExited {
                            final_screen_has_banner: detect_exit_banner(&final_screen),
                        });
                        break;
                    }
                    sleep(Duration::from_millis(200)).await;
                }
                if stage == ExitHangStage::AwaitingExitBanner {
                    stage = stage.advance(ExitHangEvent::StageTimedOut);
                }
            }
            ExitHangStage::AwaitingCleanExit => {
                let exit_window = Instant::now() + Duration::from_secs(5);
                while Instant::now() < exit_window {
                    if tmux.pane_is_dead(target) {
                        stage = stage.advance(ExitHangEvent::PaneExited {
                            final_screen_has_banner: true,
                        });
                        break;
                    }
                    sleep(Duration::from_millis(200)).await;
                }
                if stage == ExitHangStage::AwaitingCleanExit {
                    stage = stage.advance(ExitHangEvent::StageTimedOut);
                }
            }
            ExitHangStage::Finished(terminal) => return terminal,
        }
    }
}

pub(crate) async fn run_exit_hang_probe(
    agy_bin: &Path,
    timeout_seconds: u64,
) -> Result<ProbeResult, String> {
    let server = RunningMockServer::start(ProbeKind::ExitHang, 0).await?;
    let mcp_config = json!({
        "mcpServers": {
            "canary": {
                "url": format!("http://127.0.0.1:{}/mcp", server.port),
                "timeoutSeconds": -1,
                "tools": {
                    "canary_park": {
                        "eager": true,
                        "background": "always"
                    }
                }
            }
        }
    });
    let workspace = init_probe_workspace(&mcp_config)?;
    let tmux = TmuxServerGuard::new("exit-hang");
    let session = "canary-exit-hang";
    let target = "canary-exit-hang:0.0";
    let prompt = "Call the canary_park MCP tool immediately with label='exit-hang-canary' and do not ask follow-up questions.";

    let spawn_status = tmux
        .cmd()
        .args(["new-session", "-d", "-s", session, "-c"])
        .arg(workspace.path())
        .args(["-x", "160", "-y", "48"])
        .arg(agy_bin)
        .args([
            "--dangerously-skip-permissions",
            "--prompt-interactive",
            prompt,
        ])
        .status()
        .map_err(|err| format!("failed to spawn tmux session: {err}"))?;
    if !spawn_status.success() {
        server.stop().await;
        return Err("tmux new-session failed for exit-hang probe".to_owned());
    }
    let _ = tmux
        .cmd()
        .args(["set-option", "-t", session, "remain-on-exit", "on"])
        .status();

    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
    let terminal = drive_exit_hang_stages(&server, &tmux, target, deadline).await;

    let screen = tmux.capture_pane(target);
    let outcome = ExitHangOutcome::from_terminal(
        terminal,
        server.state.parked_tool_called.load(Ordering::SeqCst),
        detect_exit_banner(&screen),
        server.state.cancel_signals(),
        detect_auth_or_network_error(&screen),
    );

    server.stop().await;
    drop(tmux);
    drop(workspace);

    Ok(outcome.into_probe_result())
}
