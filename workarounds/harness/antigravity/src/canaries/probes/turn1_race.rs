use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::time::sleep;

use crate::cli::{ProbeKind, TURN1_TOOLS_LIST_DELAY_MS};
use crate::mock_server::RunningMockServer;
use crate::report::{ProbeResult, ProbeStatus, Turn1RaceObservation, make_probe_result};
use crate::runtime::{TmuxServerGuard, init_probe_workspace};
use crate::trust_prompt::{ProjectTrustPromptState, confirm_project_trust_prompt_from_screen};

use super::screen::{detect_auth_or_network_error, detect_tool_missing_response};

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
    let mut trust_prompt = ProjectTrustPromptState::Pending;
    while Instant::now() < deadline {
        if server.state.ping_tool_called.load(Ordering::SeqCst) {
            turn1_completed = true;
            break;
        }
        let screen = tmux.capture_pane(target);
        let (next_trust_prompt, confirmed_now) =
            confirm_project_trust_prompt_from_screen(trust_prompt, &tmux, target, &screen).await;
        trust_prompt = next_trust_prompt;
        if confirmed_now {
            continue;
        }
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
