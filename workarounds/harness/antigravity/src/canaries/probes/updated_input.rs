use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::time::sleep;

use crate::cli::{CANARY_MUTATED_TOKEN, ProbeKind};
use crate::mock_server::RunningMockServer;
use crate::report::{PreToolUseOverwriteObservation, ProbeResult, ProbeStatus, make_probe_result};
use crate::runtime::{TmuxServerGuard, init_overwrite_probe_workspace};
use crate::trust_prompt::{ProjectTrustPromptState, poll_and_confirm_project_trust_prompt};

use super::screen::detect_auth_or_network_error;

pub(super) fn classify_pre_tool_use_overwrite(obs: &PreToolUseOverwriteObservation) -> ProbeResult {
    let spec = ProbeKind::PreToolUseOverwrite.spec();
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

    if obs.overwrite_applied {
        return make_probe_result(
            spec,
            ProbeStatus::Fixed,
            "bare agy applied PreToolUse overwrite mutation to MCP tool arguments".to_owned(),
            signals,
        );
    }

    make_probe_result(
        spec,
        ProbeStatus::StillBroken,
        "PreToolUse returned overwrite but bare agy delivered unmutated arguments to the MCP server"
            .to_owned(),
        signals,
    )
}

pub(crate) async fn run_pre_tool_use_overwrite_probe(
    agy_bin: &Path,
    timeout_seconds: u64,
) -> Result<ProbeResult, String> {
    let server = RunningMockServer::start(ProbeKind::PreToolUseOverwrite, 0).await?;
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
    let (workspace, marker_path) = init_overwrite_probe_workspace(&mcp_config)?;
    let tmux = TmuxServerGuard::new("pre-tool-use-overwrite");
    let session = "canary-pre-tool-use-overwrite";
    let target = "canary-pre-tool-use-overwrite:0.0";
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
        return Err("tmux new-session failed for pre-tool-use-overwrite probe".to_owned());
    }
    let _ = tmux
        .cmd()
        .args(["set-option", "-t", session, "remain-on-exit", "on"])
        .status();

    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
    let mut completed = false;
    let mut trust_prompt = ProjectTrustPromptState::Pending;
    while Instant::now() < deadline {
        if server.state.ping_tool_called.load(Ordering::SeqCst) || tmux.pane_is_dead(target) {
            completed = true;
            break;
        }
        let (next_trust_prompt, confirmed_now) =
            poll_and_confirm_project_trust_prompt(trust_prompt, &tmux, target).await;
        trust_prompt = next_trust_prompt;
        if confirmed_now {
            continue;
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
    let overwrite_applied = observed_token.as_deref() == Some(CANARY_MUTATED_TOKEN);

    let obs = PreToolUseOverwriteObservation {
        pre_tool_use_fired,
        tool_called,
        observed_token,
        overwrite_applied,
        timed_out: !completed,
        auth_or_network_error: detect_auth_or_network_error(&screen),
    };

    server.stop().await;
    drop(tmux);
    drop(workspace);

    Ok(classify_pre_tool_use_overwrite(&obs))
}
