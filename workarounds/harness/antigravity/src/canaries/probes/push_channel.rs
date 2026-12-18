use std::fs;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::time::sleep;

use crate::cli::{
    CANARY_PUSH_NOTIFICATION_MARKER, CANARY_PUSH_NOTIFICATION_METHOD, CANARY_PUSH_SETUP_TOKEN,
    ProbeKind,
};
use crate::mock_server::RunningMockServer;
use crate::report::{
    McpPushChannelCapabilityObservation, ProbeResult, ProbeStatus,
    SidecarAgentapiAvailabilityObservation, make_probe_result,
};
use crate::runtime::{
    TmuxServerGuard, init_probe_workspace, init_sidecar_probe_workspace, read_command_output,
    resolve_binary_on_path,
};
use crate::trust_prompt::{ProjectTrustPromptState, confirm_project_trust_prompt_from_screen};

use super::screen::{
    classify_host_surface, detect_agentapi_send_message_help, detect_auth_or_network_error,
    detect_sidecar_cli_help, detect_tool_missing_response, strip_ansi,
};

const MIN_PUSH_WAKE_BUDGET: Duration = Duration::from_millis(250);

pub(crate) fn detect_push_channel_capability(capabilities: Option<&Value>) -> Option<String> {
    let obj = capabilities?.as_object()?;
    let is_push_key = |key: &str| {
        let lower = key.to_ascii_lowercase();
        lower.contains("channel") || lower.contains("push")
    };

    if let Some(key) = obj.keys().find(|key| is_push_key(key)) {
        return Some(key.clone());
    }
    if let Some(experimental) = obj.get("experimental").and_then(Value::as_object)
        && let Some(key) = experimental.keys().find(|key| is_push_key(key))
    {
        return Some(format!("experimental.{key}"));
    }
    None
}

/// Returns `true` when the `mcp-push-channel-capability` probe's setup turn has
/// completed (either via `canary_ping` or after MCP + SSE initialization and an
/// idle/tool-missing turn-1 reply) so the server can emit its SSE push probe.
pub(crate) fn mcp_push_setup_ready(
    ping_tool_called: bool,
    initialize_seen: bool,
    sse_connected: bool,
    cleaned_screen: &str,
) -> bool {
    if ping_tool_called {
        return true;
    }
    initialize_seen
        && sse_connected
        && (cleaned_screen.matches("CANARY_IDLE_READY").count() >= 2
            || detect_tool_missing_response(cleaned_screen))
}

/// Computes the pre-push settle delay from the remaining probe budget, or
/// returns `None` when not enough time remains to observe a wake window.
pub(crate) fn mcp_push_settle_delay(remaining: Duration) -> Option<Duration> {
    if remaining <= MIN_PUSH_WAKE_BUDGET {
        return None;
    }
    Some(Duration::from_secs(1).min(remaining / 3))
}

/// Returns `true` when an idle-session wake signal was observed after emitting
/// the SSE push notification.
///
/// When `setup_done` is `false` (fallback push after `initialize` + `GET /mcp`
/// SSE without confirmed turn-1 completion), only the push-specific screen
/// marker counts so late turn-1 MCP POSTs cannot trigger a false positive.
pub(crate) fn mcp_push_wake_observed(
    setup_done: bool,
    post_push_request_seen: bool,
    baseline_screen: &str,
    current_screen: &str,
) -> bool {
    let marker_appeared = !baseline_screen.contains(CANARY_PUSH_NOTIFICATION_MARKER)
        && current_screen.contains(CANARY_PUSH_NOTIFICATION_MARKER);
    (setup_done && post_push_request_seen) || marker_appeared
}

pub(super) fn classify_mcp_push_channel_capability(
    obs: &McpPushChannelCapabilityObservation,
) -> ProbeResult {
    let spec = ProbeKind::McpPushChannelCapability.spec();
    let signals = serde_json::to_value(obs).unwrap_or(Value::Null);

    if let Some(err) = obs.auth_or_network_error {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            format!("agy hit an external auth/network condition ({err})"),
            signals,
        );
    }

    if !obs.initialize_seen {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            "bare agy never sent MCP initialize to the local mock server before timeout".to_owned(),
            signals,
        );
    }

    if let Some(capability) = obs.advertised_push_capability.as_deref() {
        return make_probe_result(
            spec,
            ProbeStatus::Fixed,
            format!(
                "bare agy advertised MCP push-channel client capability '{capability}' during initialize"
            ),
            signals,
        );
    }

    if obs.idle_session_woke {
        return make_probe_result(
            spec,
            ProbeStatus::Fixed,
            "bare agy woke the idle conversation on a server-initiated GET /mcp SSE notification"
                .to_owned(),
            signals,
        );
    }

    make_probe_result(
        spec,
        ProbeStatus::StillBroken,
        "bare agy advertised no MCP push-channel capability and did not wake on server-initiated GET /mcp SSE notifications".to_owned(),
        signals,
    )
}

pub(super) fn classify_sidecar_agentapi_availability(
    obs: &SidecarAgentapiAvailabilityObservation,
) -> ProbeResult {
    let spec = ProbeKind::SidecarAgentapiAvailability.spec();
    let signals = serde_json::to_value(obs).unwrap_or(Value::Null);

    if !obs.throwaway_sidecar_manifest_valid {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            "failed to prepare or verify throwaway sidecar.json probe manifest".to_owned(),
            signals,
        );
    }

    if obs.agentapi_on_path && obs.agentapi_send_message_supported {
        return make_probe_result(
            spec,
            ProbeStatus::Fixed,
            "installed Antigravity runtime exposes agentapi send-message support for sidecar push delivery".to_owned(),
            signals,
        );
    }

    if obs.sidecar_cli_supported {
        return make_probe_result(
            spec,
            ProbeStatus::Fixed,
            "installed agy CLI documents Sidecar management support in --help".to_owned(),
            signals,
        );
    }

    if !obs.agy_help_inspected {
        return make_probe_result(
            spec,
            ProbeStatus::Inconclusive,
            "unable to inspect agy --help output and agentapi is not available on PATH".to_owned(),
            signals,
        );
    }

    make_probe_result(
        spec,
        ProbeStatus::StillBroken,
        "installed agy CLI does not expose Sidecar management or agentapi send-message support"
            .to_owned(),
        signals,
    )
}

pub(crate) async fn run_mcp_push_channel_capability_probe(
    agy_bin: &Path,
    timeout_seconds: u64,
) -> Result<ProbeResult, String> {
    let server = RunningMockServer::start(ProbeKind::McpPushChannelCapability, 0).await?;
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
    let tmux = TmuxServerGuard::new("mcp-push-channel");
    let session = "canary-mcp-push-channel";
    let target = "canary-mcp-push-channel:0.0";
    let prompt = format!(
        "Call the canary_ping MCP tool right now with token='{CANARY_PUSH_SETUP_TOKEN}', then reply with CANARY_IDLE_READY and stop."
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
            &prompt,
        ])
        .status()
        .map_err(|err| format!("failed to spawn tmux session: {err}"))?;
    if !spawn_status.success() {
        server.stop().await;
        return Err("tmux new-session failed for mcp-push-channel-capability probe".to_owned());
    }
    let _ = tmux
        .cmd()
        .args(["set-option", "-t", session, "remain-on-exit", "on"])
        .status();

    let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
    let push_window = Duration::from_secs(6).min(Duration::from_secs(timeout_seconds / 2));
    let setup_deadline = deadline.checked_sub(push_window).unwrap_or(deadline);
    let mut setup_done = false;
    let mut trust_prompt = ProjectTrustPromptState::Pending;
    while Instant::now() < setup_deadline {
        let screen = tmux.capture_pane(target);
        let cleaned = strip_ansi(&screen);
        let (next_trust_prompt, confirmed_now) =
            confirm_project_trust_prompt_from_screen(trust_prompt, &tmux, target, &cleaned).await;
        trust_prompt = next_trust_prompt;
        if confirmed_now {
            continue;
        }
        if mcp_push_setup_ready(
            server.state.ping_tool_called.load(Ordering::SeqCst),
            server.state.initialize_seen.load(Ordering::SeqCst),
            server.state.sse_connected.load(Ordering::SeqCst),
            &cleaned,
        ) || tmux.pane_is_dead(target)
        {
            setup_done = true;
            break;
        }
        sleep(Duration::from_millis(200)).await;
    }

    let can_emit_push = (setup_done
        || (server.state.initialize_seen.load(Ordering::SeqCst)
            && server.state.sse_connected.load(Ordering::SeqCst)))
        && !tmux.pane_is_dead(target);
    let mut notification_emitted = false;
    let mut idle_session_woke = false;
    if can_emit_push
        && let Some(settle_delay) =
            mcp_push_settle_delay(deadline.saturating_duration_since(Instant::now()))
    {
        sleep(settle_delay).await;
        if Instant::now() < deadline && !tmux.pane_is_dead(target) {
            let baseline_screen = strip_ansi(&tmux.capture_pane(target));
            let push_payload = json!({
                "jsonrpc": "2.0",
                "method": CANARY_PUSH_NOTIFICATION_METHOD,
                "params": {
                    "content": format!(
                        "{CANARY_PUSH_NOTIFICATION_MARKER}: reply immediately with {CANARY_PUSH_NOTIFICATION_MARKER}"
                    ),
                    "marker": CANARY_PUSH_NOTIFICATION_MARKER,
                }
            });
            let _ = server.state.emit_push_notification(&push_payload);
            notification_emitted = true;

            let wake_deadline = (Instant::now() + Duration::from_secs(5)).min(deadline);
            while Instant::now() < wake_deadline {
                let current_screen = strip_ansi(&tmux.capture_pane(target));
                if mcp_push_wake_observed(
                    setup_done,
                    server.state.post_push_request_seen.load(Ordering::SeqCst),
                    &baseline_screen,
                    &current_screen,
                ) {
                    idle_session_woke = true;
                    break;
                }
                if tmux.pane_is_dead(target) {
                    break;
                }
                sleep(Duration::from_millis(200)).await;
            }
        }
    }

    let screen = tmux.capture_pane(target);
    tmux.send_line(target, "/exit");
    sleep(Duration::from_millis(300)).await;

    let initialize_seen = server.state.initialize_seen.load(Ordering::SeqCst);
    let advertised_push_capability =
        detect_push_channel_capability(server.state.initialize_capabilities().as_ref());
    let obs = McpPushChannelCapabilityObservation {
        initialize_seen,
        advertised_push_capability,
        sse_connected: server.state.sse_connected.load(Ordering::SeqCst),
        notification_emitted,
        idle_session_woke,
        timed_out: !initialize_seen,
        auth_or_network_error: detect_auth_or_network_error(&screen),
    };

    server.stop().await;
    drop(tmux);
    drop(workspace);

    Ok(classify_mcp_push_channel_capability(&obs))
}

pub(crate) fn run_sidecar_agentapi_availability_probe(
    agy_bin: &Path,
) -> Result<ProbeResult, String> {
    let (workspace, manifest_path) = init_sidecar_probe_workspace()?;
    let throwaway_sidecar_manifest_valid = fs::read_to_string(&manifest_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .is_some_and(|val| val.get("command").and_then(Value::as_str).is_some());

    let agy_help = read_command_output(agy_bin, &["--help"]);
    let agy_help_inspected = agy_help
        .as_deref()
        .is_some_and(|text| !text.trim().is_empty());
    let sidecar_cli_supported = agy_help.as_deref().is_some_and(detect_sidecar_cli_help);

    let agentapi_path = resolve_binary_on_path("agentapi");
    let agentapi_on_path = agentapi_path.is_some();
    let agentapi_send_message_supported = agentapi_path.as_deref().is_some_and(|bin| {
        read_command_output(bin, &["send-message", "--help"])
            .or_else(|| read_command_output(bin, &["--help"]))
            .is_some_and(|text| detect_agentapi_send_message_help(&text))
    });

    let host_surface = classify_host_surface(
        agy_help_inspected,
        agentapi_on_path,
        agentapi_send_message_supported,
    );

    let obs = SidecarAgentapiAvailabilityObservation {
        host_surface,
        agy_help_inspected,
        sidecar_cli_supported,
        agentapi_on_path,
        agentapi_send_message_supported,
        throwaway_sidecar_manifest_valid,
    };

    drop(workspace);

    Ok(classify_sidecar_agentapi_availability(&obs))
}
