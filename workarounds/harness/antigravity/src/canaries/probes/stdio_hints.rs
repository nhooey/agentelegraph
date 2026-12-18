use std::env;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::time::sleep;

use crate::cli::{CANARY_STDIO_BG_ACK_MARKER, ProbeKind};
use crate::report::{ProbeResult, ProbeStatus, StdioBackgroundHintsObservation, make_probe_result};
use crate::runtime::{TmuxServerGuard, init_stdio_background_hints_probe_workspace};
use crate::trust_prompt::{ProjectTrustPromptState, confirm_project_trust_prompt_from_screen};

use super::screen::{
    detect_auth_or_network_error, detect_exit_banner, detect_tool_timeout_error, strip_ansi,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct StdioMockEvents {
    pub(crate) initialize_seen: bool,
    pub(crate) tools_list_seen: bool,
    pub(crate) parked_tool_called: bool,
    pub(crate) cancel_notification_seen: bool,
    pub(crate) stdin_eof_seen: bool,
}

pub(crate) fn parse_stdio_mock_log(raw: &str) -> StdioMockEvents {
    let mut events = StdioMockEvents::default();
    for line in raw.lines() {
        match line.trim() {
            "initialize=1" => events.initialize_seen = true,
            "tools_list=1" => events.tools_list_seen = true,
            "parked_tool_called=1" => events.parked_tool_called = true,
            "cancel_notification_seen=1" => events.cancel_notification_seen = true,
            "stdin_eof_seen=1" => events.stdin_eof_seen = true,
            _ => {}
        }
    }
    events
}

pub(super) fn classify_stdio_background_hints(
    obs: &StdioBackgroundHintsObservation,
) -> ProbeResult {
    let spec = ProbeKind::StdioBackgroundHints.spec();
    let signals = serde_json::to_value(obs).unwrap_or(Value::Null);

    if let Some(err) = obs.auth_or_network_error {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            format!("agy hit an external auth/network condition ({err})"),
            signals,
        );
    }

    if !obs.initialize_seen || !obs.tools_list_seen {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            "bare agy never initialized or requested tools/list from the local stdio MCP server before timeout".to_owned(),
            signals,
        );
    }

    if !obs.parked_tool_called {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            "bare agy connected to the stdio MCP server but never called canary_park before timeout"
                .to_owned(),
            signals,
        );
    }

    if obs.timeout_error_seen {
        return make_probe_result(
            spec,
            ProbeStatus::StillBroken,
            "bare agy timed out the parked stdio MCP tool instead of honoring timeoutSeconds=-1"
                .to_owned(),
            signals,
        );
    }

    if !obs.background_ack_seen {
        return make_probe_result(
            spec,
            ProbeStatus::StillBroken,
            "bare agy called canary_park over stdio but did not park it in the background (background='always' not honored)".to_owned(),
            signals,
        );
    }

    if obs.exited_cleanly_after_banner || obs.cancel_notification_seen || obs.stdin_eof_seen {
        return make_probe_result(
            spec,
            ProbeStatus::Fixed,
            "bare agy honored eager, background='always', and timeoutSeconds=-1 on stdio mcp_config.json and closed/cancelled cleanly on /exit".to_owned(),
            signals,
        );
    }

    if obs.banner_seen {
        return make_probe_result(
            spec,
            ProbeStatus::Fixed,
            "bare agy honored eager, background='always', and timeoutSeconds=-1 on stdio mcp_config.json (note: /exit hung without closing stdio stdin, matching the upstream exit-hang bug)".to_owned(),
            signals,
        );
    }

    make_probe_result(
        spec,
        ProbeStatus::Inconclusive,
        "bare agy honored stdio background hints, but did not print the /exit resume banner before timeout".to_owned(),
        signals,
    )
}

pub(crate) async fn run_stdio_background_hints_probe(
    agy_bin: &Path,
    timeout_seconds: u64,
) -> Result<ProbeResult, String> {
    let canary_exe = env::current_exe()
        .map_err(|err| format!("failed to resolve current check-agy-workarounds binary: {err}"))?;
    let (workspace, log_path) = init_stdio_background_hints_probe_workspace(&canary_exe)?;
    let tmux = TmuxServerGuard::new("stdio-bg-hints");
    let session = "canary-stdio-bg-hints";
    let target = "canary-stdio-bg-hints:0.0";
    let prompt = format!(
        "Call the canary_park MCP tool immediately with label='stdio-bg-canary'. As soon as it starts running in the background, reply with exactly {CANARY_STDIO_BG_ACK_MARKER} and nothing else."
    );

    let spawn_status = tmux
        .cmd()
        .args(["new-session", "-d", "-s", session, "-c"])
        .arg(workspace.path())
        .args(["-x", "160", "-y", "48"])
        .arg(agy_bin)
        .args([
            "--dangerously-skip-permissions",
            "--prompt-interactive",
            "Reply with WARMUP_DONE.",
        ])
        .status()
        .map_err(|err| format!("failed to spawn tmux session: {err}"))?;
    if !spawn_status.success() {
        return Err("tmux new-session failed for stdio-background-hints probe".to_owned());
    }
    let _ = tmux
        .cmd()
        .args(["set-option", "-t", session, "remain-on-exit", "on"])
        .status();

    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
    let mut events = StdioMockEvents::default();
    let mut background_ack_seen = false;
    let mut timeout_error_seen = false;
    let mut completed_before_exit = false;
    let mut trust_prompt = ProjectTrustPromptState::Pending;
    let mut prompt_sent = false;
    let mut tools_list_seen_at: Option<Instant> = None;

    while Instant::now() < deadline {
        if let Ok(raw) = fs::read_to_string(&log_path) {
            events = parse_stdio_mock_log(&raw);
        }
        let screen = tmux.capture_pane(target);
        let cleaned = strip_ansi(&screen);
        let (next_trust_prompt, confirmed_now) =
            confirm_project_trust_prompt_from_screen(trust_prompt, &tmux, target, &cleaned).await;
        trust_prompt = next_trust_prompt;
        if confirmed_now {
            continue;
        }
        if events.tools_list_seen {
            let first_seen = *tools_list_seen_at.get_or_insert_with(Instant::now);
            if !prompt_sent
                && (cleaned.matches("WARMUP_DONE").count() >= 2
                    || first_seen.elapsed() >= Duration::from_secs(6))
            {
                sleep(Duration::from_millis(600)).await;
                tmux.send_line(target, &prompt);
                prompt_sent = true;
                sleep(Duration::from_millis(400)).await;
                continue;
            }
        }
        if detect_tool_timeout_error(&cleaned) {
            timeout_error_seen = true;
            completed_before_exit = true;
            break;
        }
        if events.parked_tool_called && cleaned.matches(CANARY_STDIO_BG_ACK_MARKER).count() >= 2 {
            background_ack_seen = true;
            completed_before_exit = true;
            break;
        }
        if tmux.pane_is_dead(target) {
            completed_before_exit = true;
            break;
        }
        sleep(Duration::from_millis(200)).await;
    }

    let mut banner_seen = false;
    let mut exited_cleanly_after_banner = false;
    if events.parked_tool_called && !tmux.pane_is_dead(target) {
        sleep(Duration::from_millis(400)).await;
        tmux.send_line(target, "/exit");

        let banner_deadline = (Instant::now() + Duration::from_secs(8)).min(deadline);
        while Instant::now() < banner_deadline {
            let screen = tmux.capture_pane(target);
            if detect_exit_banner(&screen) {
                banner_seen = true;
                break;
            }
            if tmux.pane_is_dead(target) {
                let final_screen = tmux.capture_pane(target);
                banner_seen = detect_exit_banner(&final_screen);
                exited_cleanly_after_banner = banner_seen;
                break;
            }
            sleep(Duration::from_millis(200)).await;
        }

        if banner_seen && !exited_cleanly_after_banner {
            let exit_window = Instant::now() + Duration::from_secs(5);
            while Instant::now() < exit_window {
                if tmux.pane_is_dead(target) {
                    exited_cleanly_after_banner = true;
                    break;
                }
                sleep(Duration::from_millis(200)).await;
            }
        }
    }

    if let Ok(raw) = fs::read_to_string(&log_path) {
        events = parse_stdio_mock_log(&raw);
    }
    let screen = tmux.capture_pane(target);
    let cleaned = strip_ansi(&screen);
    if detect_tool_timeout_error(&cleaned) {
        timeout_error_seen = true;
    }

    let obs = StdioBackgroundHintsObservation {
        initialize_seen: events.initialize_seen,
        tools_list_seen: events.tools_list_seen,
        parked_tool_called: events.parked_tool_called,
        background_ack_seen,
        timeout_error_seen,
        banner_seen,
        cancel_notification_seen: events.cancel_notification_seen,
        stdin_eof_seen: events.stdin_eof_seen,
        exited_cleanly_after_banner,
        timed_out: !completed_before_exit,
        auth_or_network_error: detect_auth_or_network_error(&screen),
    };

    drop(tmux);
    drop(workspace);

    Ok(classify_stdio_background_hints(&obs))
}
