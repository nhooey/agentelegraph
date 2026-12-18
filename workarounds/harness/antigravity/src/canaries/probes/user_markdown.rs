use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::time::sleep;

use crate::cli::{
    CANARY_LLM_FALLBACK_MARKER, CANARY_PLAIN_USER_MARKDOWN_MARKER, CANARY_USER_MARKDOWN_MARKER,
    ProbeKind,
};
use crate::report::{
    HookUserMarkdownObservation, PreInvocationTerminateUserMarkdownObservation, ProbeResult,
    ProbeStatus, make_probe_result,
};
use crate::runtime::{
    TmuxServerGuard, init_hook_user_markdown_probe_workspace,
    init_pre_invocation_terminate_probe_workspace,
};
use crate::trust_prompt::{ProjectTrustPromptState, confirm_project_trust_prompt_from_screen};

use super::screen::{
    detect_auth_or_network_error, detect_protobuf_panic_or_hook_error, strip_ansi,
};

pub(super) fn classify_hook_user_markdown(obs: &HookUserMarkdownObservation) -> ProbeResult {
    let spec = ProbeKind::HookUserMarkdown.spec();
    let signals = serde_json::to_value(obs).unwrap_or(Value::Null);

    if let Some(err) = obs.auth_or_network_error {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            format!("agy hit an external auth/network condition ({err})"),
            signals,
        );
    }

    if !obs.hook_fired {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            "bare agy never fired the PreInvocation hook before timeout".to_owned(),
            signals,
        );
    }

    if obs.panic_or_error_seen {
        return make_probe_result(
            spec,
            ProbeStatus::StillBroken,
            "plain hook systemMessage.metadata.user_markdown triggered a ScrubInternalFields protobuf panic or hook error".to_owned(),
            signals,
        );
    }

    if obs.user_markdown_rendered {
        return make_probe_result(
            spec,
            ProbeStatus::Fixed,
            "plain hook systemMessage.metadata.user_markdown rendered inline without protobuf scrubbing panics".to_owned(),
            signals,
        );
    }

    if obs.turn_completed {
        return make_probe_result(
            spec,
            ProbeStatus::StillBroken,
            "plain hook systemMessage.metadata.user_markdown did not render before the turn completed".to_owned(),
            signals,
        );
    }

    make_probe_result(
        spec,
        ProbeStatus::Inconclusive,
        "PreInvocation fired without observable user_markdown rendering, turn completion, or error before timeout".to_owned(),
        signals,
    )
}

pub(super) fn classify_pre_invocation_terminate_user_markdown(
    obs: &PreInvocationTerminateUserMarkdownObservation,
) -> ProbeResult {
    let spec = ProbeKind::PreInvocationTerminateUserMarkdown.spec();
    let signals = serde_json::to_value(obs).unwrap_or(Value::Null);

    if let Some(err) = obs.auth_or_network_error {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            format!("agy hit an external auth/network condition ({err})"),
            signals,
        );
    }

    if !obs.pre_invocation_fired {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            "bare agy never fired the PreInvocation hook before timeout".to_owned(),
            signals,
        );
    }

    if obs.panic_or_error_seen {
        return make_probe_result(
            spec,
            ProbeStatus::StillBroken,
            "PreInvocation with terminationBehavior='terminate' and metadata.user_markdown triggered a panic or hook error".to_owned(),
            signals,
        );
    }

    if obs.llm_fallback_executed {
        return make_probe_result(
            spec,
            ProbeStatus::StillBroken,
            "PreInvocation returned terminationBehavior='terminate' with metadata.user_markdown, but bare agy failed open and ran the LLM turn".to_owned(),
            signals,
        );
    }

    if obs.user_markdown_rendered {
        return make_probe_result(
            spec,
            ProbeStatus::Fixed,
            "PreInvocation terminated the turn cleanly and rendered metadata.user_markdown inline without panicking".to_owned(),
            signals,
        );
    }

    make_probe_result(
        spec,
        ProbeStatus::Inconclusive,
        "PreInvocation fired without observable user_markdown rendering, LLM fallback, or error before timeout".to_owned(),
        signals,
    )
}

pub(crate) async fn run_hook_user_markdown_probe(
    agy_bin: &Path,
    timeout_seconds: u64,
) -> Result<ProbeResult, String> {
    let (workspace, marker_path) = init_hook_user_markdown_probe_workspace()?;
    let log_path = workspace.path().join("agy-hook-user-markdown.log");
    let tmux = TmuxServerGuard::new("hook-user-markdown");
    let session = "canary-hook-user-markdown";
    let target = "canary-hook-user-markdown:0.0";
    let prompt = format!("Reply with EXACTLY {CANARY_LLM_FALLBACK_MARKER} and nothing else.");

    let spawn_status = tmux
        .cmd()
        .args(["new-session", "-d", "-s", session, "-c"])
        .arg(workspace.path())
        .args(["-x", "160", "-y", "48"])
        .arg(agy_bin)
        .args([
            "--dangerously-skip-permissions",
            "--log-file",
            &log_path.display().to_string(),
            "--prompt-interactive",
            &prompt,
        ])
        .status()
        .map_err(|err| format!("failed to spawn tmux session: {err}"))?;
    if !spawn_status.success() {
        return Err("tmux new-session failed for hook-user-markdown probe".to_owned());
    }
    let _ = tmux
        .cmd()
        .args(["set-option", "-t", session, "remain-on-exit", "on"])
        .status();

    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
    let mut completed = false;
    let mut trust_prompt = ProjectTrustPromptState::Pending;
    let mut settled_at: Option<Instant> = None;

    while Instant::now() < deadline {
        let fired = marker_path.exists();
        let screen = tmux.capture_pane(target);
        let cleaned = strip_ansi(&screen);
        let (next_trust_prompt, confirmed_now) =
            confirm_project_trust_prompt_from_screen(trust_prompt, &tmux, target, &cleaned).await;
        trust_prompt = next_trust_prompt;
        if confirmed_now {
            continue;
        }
        let log_text = fs::read_to_string(&log_path).unwrap_or_default();
        let panic_seen = detect_protobuf_panic_or_hook_error(&cleaned)
            || detect_protobuf_panic_or_hook_error(&log_text);
        let turn_completed = cleaned.contains(CANARY_LLM_FALLBACK_MARKER);
        let rendered_seen = cleaned.contains(CANARY_PLAIN_USER_MARKDOWN_MARKER);

        if fired && (panic_seen || tmux.pane_is_dead(target)) {
            completed = true;
            break;
        }
        if fired && (rendered_seen || turn_completed) {
            let first_seen = *settled_at.get_or_insert_with(Instant::now);
            if first_seen.elapsed() >= Duration::from_millis(1500) {
                completed = true;
                break;
            }
        }
        sleep(Duration::from_millis(200)).await;
    }

    let screen = tmux.capture_pane(target);
    tmux.send_line(target, "/exit");
    sleep(Duration::from_millis(300)).await;

    let cleaned = strip_ansi(&screen);
    let log_text = fs::read_to_string(&log_path).unwrap_or_default();
    let obs = HookUserMarkdownObservation {
        hook_fired: marker_path.exists(),
        user_markdown_rendered: cleaned.contains(CANARY_PLAIN_USER_MARKDOWN_MARKER),
        turn_completed: cleaned.contains(CANARY_LLM_FALLBACK_MARKER),
        panic_or_error_seen: detect_protobuf_panic_or_hook_error(&cleaned)
            || detect_protobuf_panic_or_hook_error(&log_text),
        timed_out: !completed,
        auth_or_network_error: detect_auth_or_network_error(&screen),
    };

    drop(tmux);
    drop(workspace);

    Ok(classify_hook_user_markdown(&obs))
}

pub(crate) async fn run_pre_invocation_terminate_user_markdown_probe(
    agy_bin: &Path,
    timeout_seconds: u64,
) -> Result<ProbeResult, String> {
    let (workspace, marker_path) = init_pre_invocation_terminate_probe_workspace()?;
    let log_path = workspace.path().join("agy-pre-invocation-terminate.log");
    let tmux = TmuxServerGuard::new("pre-invocation-terminate");
    let session = "canary-pre-invocation-terminate";
    let target = "canary-pre-invocation-terminate:0.0";
    let prompt = format!("Reply with EXACTLY {CANARY_LLM_FALLBACK_MARKER} and nothing else.");

    let spawn_status = tmux
        .cmd()
        .args(["new-session", "-d", "-s", session, "-c"])
        .arg(workspace.path())
        .args(["-x", "160", "-y", "48"])
        .arg(agy_bin)
        .args([
            "--dangerously-skip-permissions",
            "--log-file",
            &log_path.display().to_string(),
            "--prompt-interactive",
            &prompt,
        ])
        .status()
        .map_err(|err| format!("failed to spawn tmux session: {err}"))?;
    if !spawn_status.success() {
        return Err(
            "tmux new-session failed for pre-invocation-terminate-user-markdown probe".to_owned(),
        );
    }
    let _ = tmux
        .cmd()
        .args(["set-option", "-t", session, "remain-on-exit", "on"])
        .status();

    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
    let mut completed = false;
    let mut trust_prompt = ProjectTrustPromptState::Pending;
    let mut rendered_seen_at: Option<Instant> = None;

    while Instant::now() < deadline {
        let fired = marker_path.exists();
        let screen = tmux.capture_pane(target);
        let cleaned = strip_ansi(&screen);
        let (next_trust_prompt, confirmed_now) =
            confirm_project_trust_prompt_from_screen(trust_prompt, &tmux, target, &cleaned).await;
        trust_prompt = next_trust_prompt;
        if confirmed_now {
            continue;
        }
        let log_text = fs::read_to_string(&log_path).unwrap_or_default();
        let panic_seen = detect_protobuf_panic_or_hook_error(&cleaned)
            || detect_protobuf_panic_or_hook_error(&log_text);
        let fallback_seen = cleaned.contains(CANARY_LLM_FALLBACK_MARKER);
        let rendered_seen = cleaned.contains(CANARY_USER_MARKDOWN_MARKER);

        if fired && (panic_seen || fallback_seen || tmux.pane_is_dead(target)) {
            completed = true;
            break;
        }
        if fired && rendered_seen {
            let first_seen = *rendered_seen_at.get_or_insert_with(Instant::now);
            if first_seen.elapsed() >= Duration::from_millis(1500) {
                completed = true;
                break;
            }
        }
        sleep(Duration::from_millis(200)).await;
    }

    let screen = tmux.capture_pane(target);
    tmux.send_line(target, "/exit");
    sleep(Duration::from_millis(300)).await;

    let cleaned = strip_ansi(&screen);
    let log_text = fs::read_to_string(&log_path).unwrap_or_default();
    let obs = PreInvocationTerminateUserMarkdownObservation {
        pre_invocation_fired: marker_path.exists(),
        user_markdown_rendered: cleaned.contains(CANARY_USER_MARKDOWN_MARKER),
        llm_fallback_executed: cleaned.contains(CANARY_LLM_FALLBACK_MARKER),
        panic_or_error_seen: detect_protobuf_panic_or_hook_error(&cleaned)
            || detect_protobuf_panic_or_hook_error(&log_text),
        timed_out: !completed,
        auth_or_network_error: detect_auth_or_network_error(&screen),
    };

    drop(tmux);
    drop(workspace);

    Ok(classify_pre_invocation_terminate_user_markdown(&obs))
}
