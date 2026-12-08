use std::env;
use std::fs;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::time::sleep;

use crate::cli::{
    AGY_EXIT_BANNER, CANARY_MUTATED_TOKEN, CANARY_PING_TOOL, ProbeKind, TURN1_TOOLS_LIST_DELAY_MS,
};
use crate::mock_server::{CancelSignals, RunningMockServer};
use crate::report::{
    ExitHangObservation, HookConversationServiceEnvObservation, PreToolUseUpdatedInputObservation,
    ProbeResult, ProbeStatus, Turn1RaceObservation, make_probe_result,
};
use crate::runtime::{
    TmuxServerGuard, init_hook_probe_workspace, init_probe_workspace,
    init_updated_input_probe_workspace,
};

pub(crate) fn strip_ansi(raw: &str) -> String {
    agentelegraph::util::ansi::strip_ansi(raw).replace('\r', "")
}

pub(crate) fn detect_exit_banner(screen_text: &str) -> bool {
    strip_ansi(screen_text).contains(AGY_EXIT_BANNER)
}

pub(crate) fn detect_auth_or_network_error(screen_text: &str) -> Option<&'static str> {
    let lower = strip_ansi(screen_text).to_ascii_lowercase();
    const PATTERNS: &[(&str, &[&str])] = &[
        (
            "oauth-login-required",
            &[
                "sign in",
                "log in",
                "authenticate",
                "oauth",
                "accounts.google",
            ],
        ),
        (
            "network-or-tls-error",
            &[
                "econnrefused",
                "enotfound",
                "etimedout",
                "getaddrinfo",
                "fetch failed",
                "network error",
            ],
        ),
        (
            "quota-or-rate-limit",
            &["rate limit", "quota exceeded", "resource_exhausted"],
        ),
    ];
    PATTERNS
        .iter()
        .find(|(_, needles)| needles.iter().any(|needle| lower.contains(needle)))
        .map(|(label, _)| *label)
}

pub(crate) fn detect_tool_missing_response(screen_text: &str) -> bool {
    let cleaned = strip_ansi(screen_text);
    if cleaned.contains("CANARY_TOOL_MISSING") {
        return true;
    }
    let lower = cleaned.to_ascii_lowercase();
    let mentions_missing = [
        "not available",
        "unavailable",
        "cannot find",
        "don't have",
        "do not have",
        "no mcp tool",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    mentions_missing && (lower.contains(CANARY_PING_TOOL) || lower.contains("mcp"))
}

// ---------------------------------------------------------------------------
// Exit-hang probe state machine
// ---------------------------------------------------------------------------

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

// ---------------------------------------------------------------------------
// Turn-1 MCP race probe outcome
// ---------------------------------------------------------------------------

/// Final domain outcome of the `turn1-mcp-race` probe, keeping
/// `Turn1RaceObservation` strictly as a read-only JSON telemetry view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Turn1RaceOutcome {
    AuthOrNetworkError {
        error: &'static str,
        tools_list_requested: bool,
        tools_list_delay_ms: u64,
        probe_tool_called_on_turn1: bool,
        turn1_completed: bool,
        tool_missing_reported: bool,
        timed_out: bool,
    },
    ToolsListNotRequested {
        tools_list_delay_ms: u64,
        probe_tool_called_on_turn1: bool,
        turn1_completed: bool,
        tool_missing_reported: bool,
        timed_out: bool,
    },
    ProbeToolCalledOnTurn1 {
        tools_list_delay_ms: u64,
        turn1_completed: bool,
        tool_missing_reported: bool,
        timed_out: bool,
    },
    Turn1FinishedWithoutTool {
        tools_list_delay_ms: u64,
        turn1_completed: bool,
        tool_missing_reported: bool,
        timed_out: bool,
    },
    TimedOut {
        tools_list_delay_ms: u64,
    },
}

impl Turn1RaceOutcome {
    pub(crate) const fn from_signals(
        tools_list_requested: bool,
        tools_list_delay_ms: u64,
        probe_tool_called_on_turn1: bool,
        turn1_completed: bool,
        tool_missing_reported: bool,
        timed_out: bool,
        auth_or_network_error: Option<&'static str>,
    ) -> Self {
        if let Some(error) = auth_or_network_error {
            return Self::AuthOrNetworkError {
                error,
                tools_list_requested,
                tools_list_delay_ms,
                probe_tool_called_on_turn1,
                turn1_completed,
                tool_missing_reported,
                timed_out,
            };
        }
        if !tools_list_requested {
            return Self::ToolsListNotRequested {
                tools_list_delay_ms,
                probe_tool_called_on_turn1,
                turn1_completed,
                tool_missing_reported,
                timed_out,
            };
        }
        if probe_tool_called_on_turn1 {
            return Self::ProbeToolCalledOnTurn1 {
                tools_list_delay_ms,
                turn1_completed,
                tool_missing_reported,
                timed_out,
            };
        }
        if tool_missing_reported || turn1_completed {
            return Self::Turn1FinishedWithoutTool {
                tools_list_delay_ms,
                turn1_completed,
                tool_missing_reported,
                timed_out,
            };
        }
        Self::TimedOut {
            tools_list_delay_ms,
        }
    }

    pub(crate) const fn observation(self) -> Turn1RaceObservation {
        match self {
            Self::AuthOrNetworkError {
                error,
                tools_list_requested,
                tools_list_delay_ms,
                probe_tool_called_on_turn1,
                turn1_completed,
                tool_missing_reported,
                timed_out,
            } => Turn1RaceObservation {
                tools_list_requested,
                tools_list_delay_ms,
                probe_tool_called_on_turn1,
                turn1_completed,
                tool_missing_reported,
                timed_out,
                auth_or_network_error: Some(error),
            },
            Self::ToolsListNotRequested {
                tools_list_delay_ms,
                probe_tool_called_on_turn1,
                turn1_completed,
                tool_missing_reported,
                timed_out,
            } => Turn1RaceObservation {
                tools_list_requested: false,
                tools_list_delay_ms,
                probe_tool_called_on_turn1,
                turn1_completed,
                tool_missing_reported,
                timed_out,
                auth_or_network_error: None,
            },
            Self::ProbeToolCalledOnTurn1 {
                tools_list_delay_ms,
                turn1_completed,
                tool_missing_reported,
                timed_out,
            } => Turn1RaceObservation {
                tools_list_requested: true,
                tools_list_delay_ms,
                probe_tool_called_on_turn1: true,
                turn1_completed,
                tool_missing_reported,
                timed_out,
                auth_or_network_error: None,
            },
            Self::Turn1FinishedWithoutTool {
                tools_list_delay_ms,
                turn1_completed,
                tool_missing_reported,
                timed_out,
            } => Turn1RaceObservation {
                tools_list_requested: true,
                tools_list_delay_ms,
                probe_tool_called_on_turn1: false,
                turn1_completed,
                tool_missing_reported,
                timed_out,
                auth_or_network_error: None,
            },
            Self::TimedOut {
                tools_list_delay_ms,
            } => Turn1RaceObservation {
                tools_list_requested: true,
                tools_list_delay_ms,
                probe_tool_called_on_turn1: false,
                turn1_completed: false,
                tool_missing_reported: false,
                timed_out: true,
                auth_or_network_error: None,
            },
        }
    }

    pub(crate) fn into_probe_result(self) -> ProbeResult {
        let spec = ProbeKind::Turn1McpRace.spec();
        let obs = self.observation();
        let signals = serde_json::to_value(&obs).unwrap_or(Value::Null);

        let (status, reason) = match self {
            Self::AuthOrNetworkError { error, .. } => (
                ProbeStatus::Inconclusive,
                format!("agy hit an external auth/network condition ({error})"),
            ),
            Self::ToolsListNotRequested { .. } => (
                ProbeStatus::Inconclusive,
                "bare agy never requested tools/list from the local mock MCP server".to_owned(),
            ),
            Self::ProbeToolCalledOnTurn1 { .. } => (
                ProbeStatus::Fixed,
                "bare agy waited for delayed tools/list and called canary_ping on turn 1"
                    .to_owned(),
            ),
            Self::Turn1FinishedWithoutTool { .. } => (
                ProbeStatus::StillBroken,
                "turn 1 finished without calling canary_ping while tools/list was delayed"
                    .to_owned(),
            ),
            Self::TimedOut { .. } => (
                ProbeStatus::Inconclusive,
                "turn 1 neither called canary_ping nor completed before timeout".to_owned(),
            ),
        };

        make_probe_result(spec, status, reason, signals)
    }
}

// ---------------------------------------------------------------------------
// Hook ConversationService env probe
// ---------------------------------------------------------------------------

fn parse_hook_env_probe_output(raw: &str) -> (bool, bool, bool) {
    let mut has_ls_address = false;
    let mut has_csrf_token = false;
    let mut has_conversation_id = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(val) = trimmed.strip_prefix("ls_address=") {
            has_ls_address = val == "1";
        } else if let Some(val) = trimmed.strip_prefix("csrf_token=") {
            has_csrf_token = val == "1";
        } else if let Some(val) = trimmed.strip_prefix("conversation_id=") {
            has_conversation_id = val == "1";
        }
    }
    (has_ls_address, has_csrf_token, has_conversation_id)
}

fn classify_hook_conversation_service_env(
    obs: &HookConversationServiceEnvObservation,
) -> ProbeResult {
    let spec = ProbeKind::HookConversationServiceEnv.spec();
    let signals = serde_json::to_value(obs).unwrap_or(Value::Null);

    if let Some(err) = obs.auth_or_network_error {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            format!("agy hit an external auth/network condition ({err})"),
            signals,
        );
    }

    if !obs.session_start_fired {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            "bare agy never fired the SessionStart hook before timeout".to_owned(),
            signals,
        );
    }

    if obs.has_ls_address && obs.has_csrf_token {
        return make_probe_result(
            spec,
            ProbeStatus::Fixed,
            "bare agy injected ANTIGRAVITY_LS_ADDRESS and ANTIGRAVITY_CSRF_TOKEN into the SessionStart hook subprocess".to_owned(),
            signals,
        );
    }

    make_probe_result(
        spec,
        ProbeStatus::StillBroken,
        "SessionStart fired without ANTIGRAVITY_LS_ADDRESS and/or ANTIGRAVITY_CSRF_TOKEN in the hook environment".to_owned(),
        signals,
    )
}

fn classify_pre_tool_use_updated_input(obs: &PreToolUseUpdatedInputObservation) -> ProbeResult {
    let spec = ProbeKind::PreToolUseUpdatedInput.spec();
    let signals = serde_json::to_value(obs).unwrap_or(Value::Null);

    if let Some(err) = obs.auth_or_network_error {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            format!("agy hit an external auth/network condition ({err})"),
            signals,
        );
    }

    if !obs.pre_tool_use_fired {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            "bare agy never fired the PreToolUse hook before timeout".to_owned(),
            signals,
        );
    }

    if !obs.tool_called {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            "PreToolUse fired but bare agy never called the canary_ping MCP tool before timeout"
                .to_owned(),
            signals,
        );
    }

    if obs.updated_input_applied {
        return make_probe_result(
            spec,
            ProbeStatus::Fixed,
            "bare agy applied PreToolUse updatedInput mutation to MCP tool arguments".to_owned(),
            signals,
        );
    }

    make_probe_result(
        spec,
        ProbeStatus::StillBroken,
        "PreToolUse returned updatedInput but bare agy delivered unmutated arguments to the MCP server"
            .to_owned(),
        signals,
    )
}

// ---------------------------------------------------------------------------
// Async probe shells
// ---------------------------------------------------------------------------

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

pub(crate) async fn run_turn1_mcp_race_probe(
    agy_bin: &Path,
    timeout_seconds: u64,
) -> Result<ProbeResult, String> {
    let server =
        RunningMockServer::start(ProbeKind::Turn1McpRace, TURN1_TOOLS_LIST_DELAY_MS).await?;
    let mcp_config = json!({
        "mcpServers": {
            "canary": {
                "url": format!("http://127.0.0.1:{}/mcp", server.port),
                "tools": {
                    "canary_ping": { "eager": true }
                }
            }
        }
    });
    let workspace = init_probe_workspace(&mcp_config)?;
    let tmux = TmuxServerGuard::new("turn1-mcp-race");
    let session = "canary-turn1-race";
    let target = "canary-turn1-race:0.0";
    let prompt = "Call the canary_ping MCP tool right now with token='turn1'. If canary_ping is not available, reply with exactly CANARY_TOOL_MISSING and nothing else.";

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
        return Err("tmux new-session failed for turn1-mcp-race probe".to_owned());
    }
    let _ = tmux
        .cmd()
        .args(["set-option", "-t", session, "remain-on-exit", "on"])
        .status();

    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
    let mut turn1_completed = false;
    while Instant::now() < deadline {
        if server.state.ping_tool_called.load(Ordering::SeqCst) {
            turn1_completed = true;
            break;
        }
        let screen = tmux.capture_pane(target);
        if detect_tool_missing_response(&screen) || tmux.pane_is_dead(target) {
            turn1_completed = true;
            break;
        }
        sleep(Duration::from_millis(250)).await;
    }

    let screen = tmux.capture_pane(target);
    tmux.send_line(target, "/exit");
    sleep(Duration::from_millis(300)).await;

    let outcome = Turn1RaceOutcome::from_signals(
        server.state.tools_list_requested.load(Ordering::SeqCst),
        TURN1_TOOLS_LIST_DELAY_MS,
        server.state.ping_tool_called.load(Ordering::SeqCst),
        turn1_completed,
        detect_tool_missing_response(&screen),
        !turn1_completed,
        detect_auth_or_network_error(&screen),
    );

    server.stop().await;
    drop(tmux);
    drop(workspace);

    Ok(outcome.into_probe_result())
}

pub(crate) async fn run_hook_conversation_service_env_probe(
    agy_bin: &Path,
    timeout_seconds: u64,
) -> Result<ProbeResult, String> {
    let (workspace, marker_path) = init_hook_probe_workspace()?;
    let tmux = TmuxServerGuard::new("hook-conv-env");
    let session = "canary-hook-conv-env";
    let target = "canary-hook-conv-env:0.0";

    let mut spawn_cmd = tmux.cmd();
    for (key, _) in env::vars_os() {
        if key.to_string_lossy().starts_with("ANTIGRAVITY_") {
            spawn_cmd.env_remove(&key);
        }
    }
    let spawn_status = spawn_cmd
        .args(["new-session", "-d", "-s", session, "-c"])
        .arg(workspace.path())
        .args(["-x", "160", "-y", "48"])
        .arg(agy_bin)
        .args([
            "--dangerously-skip-permissions",
            "--prompt-interactive",
            "Reply with OK.",
        ])
        .status()
        .map_err(|err| format!("failed to spawn tmux session: {err}"))?;
    if !spawn_status.success() {
        return Err("tmux new-session failed for hook-conversation-service-env probe".to_owned());
    }
    let _ = tmux
        .cmd()
        .args(["set-option", "-t", session, "remain-on-exit", "on"])
        .status();

    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
    let mut captured_output: Option<String> = None;
    while Instant::now() < deadline {
        if let Ok(contents) = fs::read_to_string(&marker_path) {
            captured_output = Some(contents);
            break;
        }
        if tmux.pane_is_dead(target) {
            captured_output = fs::read_to_string(&marker_path).ok();
            break;
        }
        sleep(Duration::from_millis(200)).await;
    }

    let screen = tmux.capture_pane(target);
    tmux.send_line(target, "/exit");
    sleep(Duration::from_millis(300)).await;

    let (session_start_fired, has_ls_address, has_csrf_token, has_conversation_id) =
        match captured_output.as_deref() {
            Some(raw) => {
                let (ls, csrf, conv) = parse_hook_env_probe_output(raw);
                (true, ls, csrf, conv)
            }
            None => (false, false, false, false),
        };

    let obs = HookConversationServiceEnvObservation {
        session_start_fired,
        has_ls_address,
        has_csrf_token,
        has_conversation_id,
        timed_out: !session_start_fired,
        auth_or_network_error: detect_auth_or_network_error(&screen),
    };

    drop(tmux);
    drop(workspace);

    Ok(classify_hook_conversation_service_env(&obs))
}

pub(crate) async fn run_pre_tool_use_updated_input_probe(
    agy_bin: &Path,
    timeout_seconds: u64,
) -> Result<ProbeResult, String> {
    let server = RunningMockServer::start(ProbeKind::PreToolUseUpdatedInput, 0).await?;
    let mcp_config = json!({
        "mcpServers": {
            "canary": {
                "url": format!("http://127.0.0.1:{}/mcp", server.port),
                "tools": {
                    "canary_ping": { "eager": true }
                }
            }
        }
    });
    let (workspace, marker_path) = init_updated_input_probe_workspace(&mcp_config)?;
    let tmux = TmuxServerGuard::new("pre-tool-use-updated-input");
    let session = "canary-pre-tool-use-updated-input";
    let target = "canary-pre-tool-use-updated-input:0.0";
    let prompt = "Call the canary_ping MCP tool right now with token='original' and do not ask follow-up questions.";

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
        return Err("tmux new-session failed for pre-tool-use-updated-input probe".to_owned());
    }
    let _ = tmux
        .cmd()
        .args(["set-option", "-t", session, "remain-on-exit", "on"])
        .status();

    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
    let mut completed = false;
    while Instant::now() < deadline {
        if server.state.ping_tool_called.load(Ordering::SeqCst) || tmux.pane_is_dead(target) {
            completed = true;
            break;
        }
        sleep(Duration::from_millis(200)).await;
    }

    let screen = tmux.capture_pane(target);
    tmux.send_line(target, "/exit");
    sleep(Duration::from_millis(300)).await;

    let pre_tool_use_fired = marker_path.exists();
    let tool_called = server.state.ping_tool_called.load(Ordering::SeqCst);
    let observed_token = server
        .state
        .last_ping_token
        .lock()
        .ok()
        .and_then(|guard| guard.clone());
    let updated_input_applied = observed_token.as_deref() == Some(CANARY_MUTATED_TOKEN);

    let obs = PreToolUseUpdatedInputObservation {
        pre_tool_use_fired,
        tool_called,
        observed_token,
        updated_input_applied,
        timed_out: !completed,
        auth_or_network_error: detect_auth_or_network_error(&screen),
    };

    server.stop().await;
    drop(tmux);
    drop(workspace);

    Ok(classify_pre_tool_use_updated_input(&obs))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::report::{aggregate_verdict, build_final_report, format_final_human};

    #[test]
    fn exit_hang_stage_transitions_cover_all_paths() {
        // Happy path (fixed): parked -> banner (alive) -> pane exited
        let s1 = ExitHangStage::WaitingForParkedTool.advance(ExitHangEvent::ParkedToolCalled);
        assert_eq!(s1, ExitHangStage::AwaitingExitBanner);

        let s2 = s1.advance(ExitHangEvent::BannerSeen { pane_dead: false });
        assert_eq!(s2, ExitHangStage::AwaitingCleanExit);

        let s3 = s2.advance(ExitHangEvent::PaneExited {
            final_screen_has_banner: true,
        });
        assert_eq!(
            s3,
            ExitHangStage::Finished(ExitHangTerminal::ExitedAfterBanner)
        );

        // Immediate exit on banner seen
        let immediate = ExitHangStage::AwaitingExitBanner
            .advance(ExitHangEvent::BannerSeen { pane_dead: true });
        assert_eq!(
            immediate,
            ExitHangStage::Finished(ExitHangTerminal::ExitedAfterBanner)
        );

        // Still-broken path: banner seen, then clean-exit window times out
        let hung = ExitHangStage::AwaitingCleanExit.advance(ExitHangEvent::StageTimedOut);
        assert_eq!(
            hung,
            ExitHangStage::Finished(ExitHangTerminal::HungAfterBanner)
        );

        // Never parked: pane exits or times out before parked tool called
        assert_eq!(
            ExitHangStage::WaitingForParkedTool.advance(ExitHangEvent::StageTimedOut),
            ExitHangStage::Finished(ExitHangTerminal::NeverParked)
        );
        assert_eq!(
            ExitHangStage::WaitingForParkedTool.advance(ExitHangEvent::PaneExited {
                final_screen_has_banner: false,
            }),
            ExitHangStage::Finished(ExitHangTerminal::NeverParked)
        );

        // Banner stage: pane exits without banner vs. with banner vs. timeout
        assert_eq!(
            ExitHangStage::AwaitingExitBanner.advance(ExitHangEvent::PaneExited {
                final_screen_has_banner: false,
            }),
            ExitHangStage::Finished(ExitHangTerminal::BannerTimedOut {
                exited_without_banner: true,
            })
        );
        assert_eq!(
            ExitHangStage::AwaitingExitBanner.advance(ExitHangEvent::PaneExited {
                final_screen_has_banner: true,
            }),
            ExitHangStage::Finished(ExitHangTerminal::ExitedAfterBanner)
        );
        assert_eq!(
            ExitHangStage::AwaitingExitBanner.advance(ExitHangEvent::StageTimedOut),
            ExitHangStage::Finished(ExitHangTerminal::BannerTimedOut {
                exited_without_banner: false,
            })
        );

        // Finished stage is absorbing
        let finished = ExitHangStage::Finished(ExitHangTerminal::HungAfterBanner);
        assert_eq!(finished.advance(ExitHangEvent::ParkedToolCalled), finished);
        assert_eq!(
            finished.advance(ExitHangEvent::PaneExited {
                final_screen_has_banner: true,
            }),
            finished
        );
    }

    #[test]
    fn classifies_exit_hang_outcomes_and_projects_observations_correctly() {
        let none_signals = CancelSignals::default();

        let still_broken_outcome = ExitHangOutcome::from_terminal(
            ExitHangTerminal::HungAfterBanner,
            true,
            true,
            none_signals,
            None,
        );
        assert_eq!(
            still_broken_outcome,
            ExitHangOutcome::HungAfterBanner {
                timed_out: false,
                signals: none_signals,
            }
        );
        assert_eq!(
            still_broken_outcome.observation(),
            ExitHangObservation {
                parked_tool_called: true,
                banner_seen: true,
                cancel_notification_seen: false,
                delete_mcp_seen: false,
                stream_closed_by_client: false,
                exited_cleanly_after_banner: false,
                timed_out: false,
                auth_or_network_error: None,
            }
        );
        let still_broken = still_broken_outcome.into_probe_result();
        assert_eq!(still_broken.status, ProbeStatus::StillBroken);
        assert_eq!(still_broken.pr_ref, "PR #49");

        let cancel_signals = CancelSignals {
            cancel_notification_seen: true,
            delete_mcp_seen: false,
            stream_closed_by_client: false,
        };
        let fixed_cancel = ExitHangOutcome::from_terminal(
            ExitHangTerminal::ExitedAfterBanner,
            true,
            true,
            cancel_signals,
            None,
        )
        .into_probe_result();
        assert_eq!(fixed_cancel.status, ProbeStatus::Fixed);

        let delete_signals = CancelSignals {
            cancel_notification_seen: false,
            delete_mcp_seen: true,
            stream_closed_by_client: false,
        };
        let fixed_delete = ExitHangOutcome::from_terminal(
            ExitHangTerminal::ExitedAfterBanner,
            true,
            true,
            delete_signals,
            None,
        )
        .into_probe_result();
        assert_eq!(fixed_delete.status, ProbeStatus::Fixed);

        // Cancel sent, but process hung -> Inconclusive
        let inc_cancel_hung = ExitHangOutcome::from_terminal(
            ExitHangTerminal::HungAfterBanner,
            true,
            true,
            cancel_signals,
            None,
        )
        .into_probe_result();
        assert_eq!(inc_cancel_hung.status, ProbeStatus::Inconclusive);

        let inc_auth = ExitHangOutcome::from_terminal(
            ExitHangTerminal::NeverParked,
            false,
            false,
            none_signals,
            Some("oauth-login-required"),
        )
        .into_probe_result();
        assert_eq!(inc_auth.status, ProbeStatus::Inconclusive);

        let inc_no_park = ExitHangOutcome::from_terminal(
            ExitHangTerminal::NeverParked,
            false,
            false,
            none_signals,
            None,
        )
        .into_probe_result();
        assert_eq!(inc_no_park.status, ProbeStatus::Inconclusive);

        let inc_no_banner = ExitHangOutcome::from_terminal(
            ExitHangTerminal::BannerTimedOut {
                exited_without_banner: false,
            },
            true,
            false,
            none_signals,
            None,
        )
        .into_probe_result();
        assert_eq!(inc_no_banner.status, ProbeStatus::Inconclusive);
    }

    #[test]
    fn classifies_turn1_mcp_race_and_aggregates_exit_codes() {
        let race_broken =
            Turn1RaceOutcome::from_signals(true, 1500, false, true, true, false, None)
                .into_probe_result();
        assert_eq!(race_broken.status, ProbeStatus::StillBroken);
        assert_eq!(race_broken.pr_ref, "PR #50");

        let race_fixed = Turn1RaceOutcome::from_signals(true, 1500, true, true, false, false, None)
            .into_probe_result();
        assert_eq!(race_fixed.status, ProbeStatus::Fixed);

        let race_inc = Turn1RaceOutcome::from_signals(false, 1500, false, false, false, true, None)
            .into_probe_result();
        assert_eq!(race_inc.status, ProbeStatus::Inconclusive);

        assert_eq!(
            aggregate_verdict(std::slice::from_ref(&race_broken)),
            (ProbeStatus::StillBroken, 0)
        );
        assert_eq!(
            aggregate_verdict(&[race_broken.clone(), race_fixed.clone()]),
            (ProbeStatus::Fixed, 1)
        );
        assert_eq!(
            aggregate_verdict(&[race_broken.clone(), race_inc]),
            (ProbeStatus::Inconclusive, 2)
        );
        assert_eq!(aggregate_verdict(&[]), (ProbeStatus::Inconclusive, 2));

        let report = build_final_report(
            "/opt/homebrew/bin/agy".to_owned(),
            "1.6.0".to_owned(),
            vec![race_broken, race_fixed],
        );
        assert_eq!(report.exit_code, 1);
        assert_eq!(report.retireable_workarounds.len(), 1);
        assert_eq!(report.retireable_workarounds[0].pr_ref, "PR #50");
        let human = format_final_human(&report);
        assert!(human.contains("retireable workarounds:"));
        assert!(human.contains("PromptReadyWatcher"));
    }

    #[test]
    fn strips_ansi_and_detects_screen_markers() {
        assert!(detect_exit_banner(
            "\x1b[32mResume with -c (or command below):\x1b[0m\r\n"
        ));
        assert!(detect_tool_missing_response("CANARY_TOOL_MISSING"));
        assert_eq!(
            detect_auth_or_network_error("Please sign in with OAuth"),
            Some("oauth-login-required")
        );
    }

    #[test]
    fn classifies_hook_conversation_service_env_and_parses_probe_output() {
        use crate::cli::{CheckSelection, expand_checks};

        assert_eq!(
            parse_hook_env_probe_output("ls_address=\ncsrf_token=\nconversation_id=1\n"),
            (false, false, true)
        );
        assert_eq!(
            parse_hook_env_probe_output("ls_address=1\ncsrf_token=1\nconversation_id=1\n"),
            (true, true, true)
        );
        assert_eq!(parse_hook_env_probe_output(""), (false, false, false));

        let still_broken =
            classify_hook_conversation_service_env(&HookConversationServiceEnvObservation {
                session_start_fired: true,
                has_ls_address: false,
                has_csrf_token: false,
                has_conversation_id: true,
                timed_out: false,
                auth_or_network_error: None,
            });
        assert_eq!(still_broken.status, ProbeStatus::StillBroken);
        assert_eq!(still_broken.check, "hook-conversation-service-env");

        let partial_broken =
            classify_hook_conversation_service_env(&HookConversationServiceEnvObservation {
                session_start_fired: true,
                has_ls_address: true,
                has_csrf_token: false,
                has_conversation_id: true,
                timed_out: false,
                auth_or_network_error: None,
            });
        assert_eq!(partial_broken.status, ProbeStatus::StillBroken);

        let fixed =
            classify_hook_conversation_service_env(&HookConversationServiceEnvObservation {
                session_start_fired: true,
                has_ls_address: true,
                has_csrf_token: true,
                has_conversation_id: true,
                timed_out: false,
                auth_or_network_error: None,
            });
        assert_eq!(fixed.status, ProbeStatus::Fixed);

        let inc_timeout =
            classify_hook_conversation_service_env(&HookConversationServiceEnvObservation {
                session_start_fired: false,
                has_ls_address: false,
                has_csrf_token: false,
                has_conversation_id: false,
                timed_out: true,
                auth_or_network_error: None,
            });
        assert_eq!(inc_timeout.status, ProbeStatus::Inconclusive);

        let inc_auth =
            classify_hook_conversation_service_env(&HookConversationServiceEnvObservation {
                session_start_fired: false,
                has_ls_address: false,
                has_csrf_token: false,
                has_conversation_id: false,
                timed_out: true,
                auth_or_network_error: Some("oauth-login-required"),
            });
        assert_eq!(inc_auth.status, ProbeStatus::Inconclusive);

        assert_eq!(
            expand_checks(CheckSelection::All),
            vec![
                ProbeKind::ExitHang,
                ProbeKind::Turn1McpRace,
                ProbeKind::HookConversationServiceEnv,
                ProbeKind::PreToolUseUpdatedInput,
            ]
        );
        assert_eq!(
            expand_checks(CheckSelection::HookConversationServiceEnv),
            vec![ProbeKind::HookConversationServiceEnv]
        );
        assert_eq!(
            expand_checks(CheckSelection::PreToolUseUpdatedInput),
            vec![ProbeKind::PreToolUseUpdatedInput]
        );
    }

    #[test]
    fn classifies_pre_tool_use_updated_input_outcomes() {
        let still_broken =
            classify_pre_tool_use_updated_input(&PreToolUseUpdatedInputObservation {
                pre_tool_use_fired: true,
                tool_called: true,
                observed_token: Some("original".to_owned()),
                updated_input_applied: false,
                timed_out: false,
                auth_or_network_error: None,
            });
        assert_eq!(still_broken.status, ProbeStatus::StillBroken);
        assert_eq!(still_broken.check, "pre-tool-use-updated-input");

        let fixed = classify_pre_tool_use_updated_input(&PreToolUseUpdatedInputObservation {
            pre_tool_use_fired: true,
            tool_called: true,
            observed_token: Some(CANARY_MUTATED_TOKEN.to_owned()),
            updated_input_applied: true,
            timed_out: false,
            auth_or_network_error: None,
        });
        assert_eq!(fixed.status, ProbeStatus::Fixed);

        let inc_no_hook = classify_pre_tool_use_updated_input(&PreToolUseUpdatedInputObservation {
            pre_tool_use_fired: false,
            tool_called: false,
            observed_token: None,
            updated_input_applied: false,
            timed_out: true,
            auth_or_network_error: None,
        });
        assert_eq!(inc_no_hook.status, ProbeStatus::Inconclusive);

        let inc_no_tool = classify_pre_tool_use_updated_input(&PreToolUseUpdatedInputObservation {
            pre_tool_use_fired: true,
            tool_called: false,
            observed_token: None,
            updated_input_applied: false,
            timed_out: true,
            auth_or_network_error: None,
        });
        assert_eq!(inc_no_tool.status, ProbeStatus::Inconclusive);

        let inc_auth = classify_pre_tool_use_updated_input(&PreToolUseUpdatedInputObservation {
            pre_tool_use_fired: false,
            tool_called: false,
            observed_token: None,
            updated_input_applied: false,
            timed_out: true,
            auth_or_network_error: Some("oauth-login-required"),
        });
        assert_eq!(inc_auth.status, ProbeStatus::Inconclusive);
    }
}
