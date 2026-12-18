use std::env;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::time::sleep;

use crate::cli::ProbeKind;
use crate::report::{
    HookConversationServiceEnvObservation, ProbeResult, ProbeStatus, make_probe_result,
};
use crate::runtime::{TmuxServerGuard, init_hook_probe_workspace};
use crate::trust_prompt::{ProjectTrustPromptState, poll_and_confirm_project_trust_prompt};

use super::screen::detect_auth_or_network_error;

pub(super) fn parse_hook_env_probe_output(raw: &str) -> (bool, bool, bool) {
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

pub(super) fn classify_hook_conversation_service_env(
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
    let mut trust_prompt = ProjectTrustPromptState::Pending;
    while Instant::now() < deadline {
        if let Ok(contents) = fs::read_to_string(&marker_path) {
            captured_output = Some(contents);
            break;
        }
        if tmux.pane_is_dead(target) {
            captured_output = fs::read_to_string(&marker_path).ok();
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
