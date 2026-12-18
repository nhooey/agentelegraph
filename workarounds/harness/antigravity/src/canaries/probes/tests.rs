#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use serde_json::json;

use crate::cli::{
    CANARY_MUTATED_TOKEN, CANARY_PUSH_NOTIFICATION_MARKER, CheckSelection, ProbeKind, expand_checks,
};
use crate::mock_server::CancelSignals;
use crate::report::{
    AntigravityHostSurface, ExitHangObservation, HookConversationServiceEnvObservation,
    HookUserMarkdownObservation, McpPushChannelCapabilityObservation,
    PreInvocationTerminateUserMarkdownObservation, PreToolUseOverwriteObservation, ProbeStatus,
    SidecarAgentapiAvailabilityObservation, StdioBackgroundHintsObservation, aggregate_verdict,
    build_final_report, format_final_human,
};

use super::exit_hang::{ExitHangEvent, ExitHangOutcome, ExitHangStage, ExitHangTerminal};
use super::hook_env::{classify_hook_conversation_service_env, parse_hook_env_probe_output};
use super::push_channel::{
    classify_mcp_push_channel_capability, classify_sidecar_agentapi_availability,
    detect_push_channel_capability, mcp_push_settle_delay, mcp_push_setup_ready,
    mcp_push_wake_observed,
};
use super::screen::{
    classify_host_surface, detect_agentapi_send_message_help, detect_auth_or_network_error,
    detect_exit_banner, detect_protobuf_panic_or_hook_error, detect_sidecar_cli_help,
    detect_tool_missing_response, detect_tool_timeout_error,
};
use super::stdio_hints::{StdioMockEvents, classify_stdio_background_hints, parse_stdio_mock_log};
use super::turn1_race::Turn1RaceOutcome;
use super::updated_input::classify_pre_tool_use_overwrite;
use super::user_markdown::{
    classify_hook_user_markdown, classify_pre_invocation_terminate_user_markdown,
};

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
    let immediate =
        ExitHangStage::AwaitingExitBanner.advance(ExitHangEvent::BannerSeen { pane_dead: true });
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
    let race_broken = Turn1RaceOutcome::from_signals(true, 1500, false, true, true, false, None)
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

    let fixed = classify_hook_conversation_service_env(&HookConversationServiceEnvObservation {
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

    let inc_auth = classify_hook_conversation_service_env(&HookConversationServiceEnvObservation {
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
            ProbeKind::PreToolUseOverwrite,
            ProbeKind::HookUserMarkdown,
            ProbeKind::PreInvocationTerminateUserMarkdown,
            ProbeKind::McpPushChannelCapability,
            ProbeKind::SidecarAgentapiAvailability,
            ProbeKind::StdioBackgroundHints,
        ]
    );
    assert_eq!(
        expand_checks(CheckSelection::HookConversationServiceEnv),
        vec![ProbeKind::HookConversationServiceEnv]
    );
    assert_eq!(
        expand_checks(CheckSelection::PreToolUseOverwrite),
        vec![ProbeKind::PreToolUseOverwrite]
    );
    assert_eq!(
        expand_checks(CheckSelection::HookUserMarkdown),
        vec![ProbeKind::HookUserMarkdown]
    );
    assert_eq!(
        expand_checks(CheckSelection::PreInvocationTerminateUserMarkdown),
        vec![ProbeKind::PreInvocationTerminateUserMarkdown]
    );
    assert_eq!(
        expand_checks(CheckSelection::McpPushChannelCapability),
        vec![ProbeKind::McpPushChannelCapability]
    );
    assert_eq!(
        expand_checks(CheckSelection::SidecarAgentapiAvailability),
        vec![ProbeKind::SidecarAgentapiAvailability]
    );
    assert_eq!(
        expand_checks(CheckSelection::StdioBackgroundHints),
        vec![ProbeKind::StdioBackgroundHints]
    );
}

#[test]
fn classifies_pre_tool_use_overwrite_outcomes() {
    let still_broken = classify_pre_tool_use_overwrite(&PreToolUseOverwriteObservation {
        pre_tool_use_fired: true,
        tool_called: true,
        observed_token: Some("original".to_owned()),
        overwrite_applied: false,
        timed_out: false,
        auth_or_network_error: None,
    });
    assert_eq!(still_broken.status, ProbeStatus::StillBroken);
    assert_eq!(still_broken.check, "pre-tool-use-overwrite");

    let fixed = classify_pre_tool_use_overwrite(&PreToolUseOverwriteObservation {
        pre_tool_use_fired: true,
        tool_called: true,
        observed_token: Some(CANARY_MUTATED_TOKEN.to_owned()),
        overwrite_applied: true,
        timed_out: false,
        auth_or_network_error: None,
    });
    assert_eq!(fixed.status, ProbeStatus::Fixed);

    let inc_no_hook = classify_pre_tool_use_overwrite(&PreToolUseOverwriteObservation {
        pre_tool_use_fired: false,
        tool_called: false,
        observed_token: None,
        overwrite_applied: false,
        timed_out: true,
        auth_or_network_error: None,
    });
    assert_eq!(inc_no_hook.status, ProbeStatus::Inconclusive);

    let inc_no_tool = classify_pre_tool_use_overwrite(&PreToolUseOverwriteObservation {
        pre_tool_use_fired: true,
        tool_called: false,
        observed_token: None,
        overwrite_applied: false,
        timed_out: true,
        auth_or_network_error: None,
    });
    assert_eq!(inc_no_tool.status, ProbeStatus::Inconclusive);

    let inc_auth = classify_pre_tool_use_overwrite(&PreToolUseOverwriteObservation {
        pre_tool_use_fired: false,
        tool_called: false,
        observed_token: None,
        overwrite_applied: false,
        timed_out: true,
        auth_or_network_error: Some("oauth-login-required"),
    });
    assert_eq!(inc_auth.status, ProbeStatus::Inconclusive);
}

#[test]
fn classifies_pre_invocation_terminate_user_markdown_outcomes() {
    let fixed = classify_pre_invocation_terminate_user_markdown(
        &PreInvocationTerminateUserMarkdownObservation {
            pre_invocation_fired: true,
            user_markdown_rendered: true,
            llm_fallback_executed: false,
            panic_or_error_seen: false,
            timed_out: false,
            auth_or_network_error: None,
        },
    );
    assert_eq!(fixed.status, ProbeStatus::Fixed);
    assert_eq!(fixed.check, "pre-invocation-terminate-user-markdown");

    let broken_panic = classify_pre_invocation_terminate_user_markdown(
        &PreInvocationTerminateUserMarkdownObservation {
            pre_invocation_fired: true,
            user_markdown_rendered: false,
            llm_fallback_executed: false,
            panic_or_error_seen: true,
            timed_out: false,
            auth_or_network_error: None,
        },
    );
    assert_eq!(broken_panic.status, ProbeStatus::StillBroken);

    let broken_fail_open = classify_pre_invocation_terminate_user_markdown(
        &PreInvocationTerminateUserMarkdownObservation {
            pre_invocation_fired: true,
            user_markdown_rendered: false,
            llm_fallback_executed: true,
            panic_or_error_seen: false,
            timed_out: false,
            auth_or_network_error: None,
        },
    );
    assert_eq!(broken_fail_open.status, ProbeStatus::StillBroken);

    let inc_no_hook = classify_pre_invocation_terminate_user_markdown(
        &PreInvocationTerminateUserMarkdownObservation {
            pre_invocation_fired: false,
            user_markdown_rendered: false,
            llm_fallback_executed: false,
            panic_or_error_seen: false,
            timed_out: true,
            auth_or_network_error: None,
        },
    );
    assert_eq!(inc_no_hook.status, ProbeStatus::Inconclusive);

    let inc_silent = classify_pre_invocation_terminate_user_markdown(
        &PreInvocationTerminateUserMarkdownObservation {
            pre_invocation_fired: true,
            user_markdown_rendered: false,
            llm_fallback_executed: false,
            panic_or_error_seen: false,
            timed_out: true,
            auth_or_network_error: None,
        },
    );
    assert_eq!(inc_silent.status, ProbeStatus::Inconclusive);

    let inc_auth = classify_pre_invocation_terminate_user_markdown(
        &PreInvocationTerminateUserMarkdownObservation {
            pre_invocation_fired: true,
            user_markdown_rendered: false,
            llm_fallback_executed: false,
            panic_or_error_seen: false,
            timed_out: true,
            auth_or_network_error: Some("oauth-login-required"),
        },
    );
    assert_eq!(inc_auth.status, ProbeStatus::Inconclusive);

    assert!(detect_protobuf_panic_or_hook_error(
        "panic: protobuf field scrubbing failed"
    ));
    assert!(detect_protobuf_panic_or_hook_error(
        "hook \"jsonhook__hooks_PostInvocation_0_0\" panicked: type mismatch: cannot convert string to message"
    ));

    let plain_fixed = classify_hook_user_markdown(&HookUserMarkdownObservation {
        hook_fired: true,
        user_markdown_rendered: true,
        turn_completed: true,
        panic_or_error_seen: false,
        timed_out: false,
        auth_or_network_error: None,
    });
    assert_eq!(plain_fixed.status, ProbeStatus::Fixed);
    assert_eq!(plain_fixed.check, "hook-user-markdown");

    let plain_panic = classify_hook_user_markdown(&HookUserMarkdownObservation {
        hook_fired: true,
        user_markdown_rendered: false,
        turn_completed: true,
        panic_or_error_seen: true,
        timed_out: false,
        auth_or_network_error: None,
    });
    assert_eq!(plain_panic.status, ProbeStatus::StillBroken);

    let plain_dropped = classify_hook_user_markdown(&HookUserMarkdownObservation {
        hook_fired: true,
        user_markdown_rendered: false,
        turn_completed: true,
        panic_or_error_seen: false,
        timed_out: false,
        auth_or_network_error: None,
    });
    assert_eq!(plain_dropped.status, ProbeStatus::StillBroken);
    assert!(!detect_protobuf_panic_or_hook_error(
        "CANARY_PRE_INVOCATION_USER_MARKDOWN"
    ));
}

#[test]
fn classifies_mcp_push_channel_capability_outcomes_and_detectors() {
    assert_eq!(
        detect_push_channel_capability(Some(&json!({
            "experimental": { "antigravity/channel": {} }
        }))),
        Some("experimental.antigravity/channel".to_owned())
    );
    assert_eq!(
        detect_push_channel_capability(Some(&json!({ "serverPush": true }))),
        Some("serverPush".to_owned())
    );
    assert_eq!(
        detect_push_channel_capability(Some(&json!({ "roots": {}, "sampling": {} }))),
        None
    );
    assert_eq!(detect_push_channel_capability(None), None);
    assert!(mcp_push_setup_ready(true, false, false, ""));
    assert!(!mcp_push_setup_ready(
        false,
        true,
        true,
        "Prompt mentions CANARY_IDLE_READY once"
    ));
    assert!(mcp_push_setup_ready(
        false,
        true,
        true,
        "Prompt mentions CANARY_IDLE_READY\nAssistant: CANARY_IDLE_READY"
    ));
    assert!(mcp_push_setup_ready(
        false,
        true,
        true,
        "The canary_ping MCP tool is not available right now."
    ));
    assert!(!mcp_push_setup_ready(
        false,
        true,
        false,
        "Prompt mentions CANARY_IDLE_READY\nAssistant: CANARY_IDLE_READY"
    ));

    assert_eq!(mcp_push_settle_delay(Duration::ZERO), None);
    assert_eq!(mcp_push_settle_delay(Duration::from_millis(250)), None);
    assert_eq!(
        mcp_push_settle_delay(Duration::from_millis(900)),
        Some(Duration::from_millis(300))
    );
    assert_eq!(
        mcp_push_settle_delay(Duration::from_secs(6)),
        Some(Duration::from_secs(1))
    );

    // When setup_done is false (fallback push), post_push_request_seen alone must not
    // count as a wake; only the push-specific screen marker counts.
    assert!(!mcp_push_wake_observed(false, true, "idle", "idle"));
    assert!(mcp_push_wake_observed(
        false,
        false,
        "idle",
        &format!("idle\n{CANARY_PUSH_NOTIFICATION_MARKER}")
    ));
    assert!(!mcp_push_wake_observed(
        false,
        false,
        CANARY_PUSH_NOTIFICATION_MARKER,
        CANARY_PUSH_NOTIFICATION_MARKER
    ));
    assert!(mcp_push_wake_observed(true, true, "idle", "idle"));

    let still_broken = classify_mcp_push_channel_capability(&McpPushChannelCapabilityObservation {
        initialize_seen: true,
        advertised_push_capability: None,
        sse_connected: false,
        notification_emitted: true,
        idle_session_woke: false,
        timed_out: false,
        auth_or_network_error: None,
    });
    assert_eq!(still_broken.status, ProbeStatus::StillBroken);
    assert_eq!(still_broken.check, "mcp-push-channel-capability");

    let fixed_by_cap = classify_mcp_push_channel_capability(&McpPushChannelCapabilityObservation {
        initialize_seen: true,
        advertised_push_capability: Some("experimental.antigravity/channel".to_owned()),
        sse_connected: true,
        notification_emitted: true,
        idle_session_woke: false,
        timed_out: false,
        auth_or_network_error: None,
    });
    assert_eq!(fixed_by_cap.status, ProbeStatus::Fixed);

    let fixed_by_wake =
        classify_mcp_push_channel_capability(&McpPushChannelCapabilityObservation {
            initialize_seen: true,
            advertised_push_capability: None,
            sse_connected: true,
            notification_emitted: true,
            idle_session_woke: true,
            timed_out: false,
            auth_or_network_error: None,
        });
    assert_eq!(fixed_by_wake.status, ProbeStatus::Fixed);

    let inc_no_init = classify_mcp_push_channel_capability(&McpPushChannelCapabilityObservation {
        initialize_seen: false,
        advertised_push_capability: None,
        sse_connected: false,
        notification_emitted: false,
        idle_session_woke: false,
        timed_out: true,
        auth_or_network_error: None,
    });
    assert_eq!(inc_no_init.status, ProbeStatus::Inconclusive);

    let inc_auth = classify_mcp_push_channel_capability(&McpPushChannelCapabilityObservation {
        initialize_seen: false,
        advertised_push_capability: None,
        sse_connected: false,
        notification_emitted: false,
        idle_session_woke: false,
        timed_out: true,
        auth_or_network_error: Some("network-or-tls-error"),
    });
    assert_eq!(inc_auth.status, ProbeStatus::Inconclusive);
}

#[test]
fn classifies_sidecar_agentapi_availability_outcomes_and_detectors() {
    assert!(detect_sidecar_cli_help(
        "Commands:\n  sidecar  Manage sidecars"
    ));
    assert!(!detect_sidecar_cli_help("Usage: agy [OPTIONS]"));
    assert!(detect_agentapi_send_message_help(
        "Usage: agentapi send-message <conversation_id> <prompt>"
    ));
    assert!(!detect_agentapi_send_message_help(
        "Usage: agentapi version"
    ));

    assert_eq!(
        classify_host_surface(true, true, true),
        AntigravityHostSurface::AntigravityApp
    );
    assert_eq!(
        classify_host_surface(true, false, false),
        AntigravityHostSurface::AgyCli
    );
    assert_eq!(
        classify_host_surface(false, false, false),
        AntigravityHostSurface::Unknown
    );

    let still_broken =
        classify_sidecar_agentapi_availability(&SidecarAgentapiAvailabilityObservation {
            host_surface: AntigravityHostSurface::AgyCli,
            agy_help_inspected: true,
            sidecar_cli_supported: false,
            agentapi_on_path: false,
            agentapi_send_message_supported: false,
            throwaway_sidecar_manifest_valid: true,
        });
    assert_eq!(still_broken.status, ProbeStatus::StillBroken);
    assert_eq!(still_broken.check, "sidecar-agentapi-availability");

    let fixed_app =
        classify_sidecar_agentapi_availability(&SidecarAgentapiAvailabilityObservation {
            host_surface: AntigravityHostSurface::AntigravityApp,
            agy_help_inspected: true,
            sidecar_cli_supported: false,
            agentapi_on_path: true,
            agentapi_send_message_supported: true,
            throwaway_sidecar_manifest_valid: true,
        });
    assert_eq!(fixed_app.status, ProbeStatus::Fixed);

    let fixed_cli =
        classify_sidecar_agentapi_availability(&SidecarAgentapiAvailabilityObservation {
            host_surface: AntigravityHostSurface::AgyCli,
            agy_help_inspected: true,
            sidecar_cli_supported: true,
            agentapi_on_path: false,
            agentapi_send_message_supported: false,
            throwaway_sidecar_manifest_valid: true,
        });
    assert_eq!(fixed_cli.status, ProbeStatus::Fixed);

    let inc_no_help =
        classify_sidecar_agentapi_availability(&SidecarAgentapiAvailabilityObservation {
            host_surface: AntigravityHostSurface::Unknown,
            agy_help_inspected: false,
            sidecar_cli_supported: false,
            agentapi_on_path: false,
            agentapi_send_message_supported: false,
            throwaway_sidecar_manifest_valid: true,
        });
    assert_eq!(inc_no_help.status, ProbeStatus::Inconclusive);

    let inc_bad_manifest =
        classify_sidecar_agentapi_availability(&SidecarAgentapiAvailabilityObservation {
            host_surface: AntigravityHostSurface::AgyCli,
            agy_help_inspected: true,
            sidecar_cli_supported: false,
            agentapi_on_path: false,
            agentapi_send_message_supported: false,
            throwaway_sidecar_manifest_valid: false,
        });
    assert_eq!(inc_bad_manifest.status, ProbeStatus::Inconclusive);
}

#[test]
fn classifies_stdio_background_hints_outcomes_and_parses_log() {
    let parsed = parse_stdio_mock_log(
        "initialize=1\ntools_list=1\nparked_tool_called=1\nstdin_eof_seen=1\n",
    );
    assert_eq!(
        parsed,
        StdioMockEvents {
            initialize_seen: true,
            tools_list_seen: true,
            parked_tool_called: true,
            cancel_notification_seen: false,
            stdin_eof_seen: true,
        }
    );
    assert!(detect_tool_timeout_error(
        "MCP error -32001: Request timed out"
    ));
    assert!(!detect_tool_timeout_error("CANARY_STDIO_BG_ACK"));

    let fixed_clean = classify_stdio_background_hints(&StdioBackgroundHintsObservation {
        initialize_seen: true,
        tools_list_seen: true,
        parked_tool_called: true,
        background_ack_seen: true,
        timeout_error_seen: false,
        banner_seen: true,
        cancel_notification_seen: false,
        stdin_eof_seen: true,
        exited_cleanly_after_banner: true,
        timed_out: false,
        auth_or_network_error: None,
    });
    assert_eq!(fixed_clean.status, ProbeStatus::Fixed);
    assert_eq!(fixed_clean.check, "stdio-background-hints");

    let fixed_hints_with_exit_hang =
        classify_stdio_background_hints(&StdioBackgroundHintsObservation {
            initialize_seen: true,
            tools_list_seen: true,
            parked_tool_called: true,
            background_ack_seen: true,
            timeout_error_seen: false,
            banner_seen: true,
            cancel_notification_seen: false,
            stdin_eof_seen: false,
            exited_cleanly_after_banner: false,
            timed_out: false,
            auth_or_network_error: None,
        });
    assert_eq!(fixed_hints_with_exit_hang.status, ProbeStatus::Fixed);

    let broken_no_bg = classify_stdio_background_hints(&StdioBackgroundHintsObservation {
        initialize_seen: true,
        tools_list_seen: true,
        parked_tool_called: true,
        background_ack_seen: false,
        timeout_error_seen: false,
        banner_seen: false,
        cancel_notification_seen: false,
        stdin_eof_seen: false,
        exited_cleanly_after_banner: false,
        timed_out: true,
        auth_or_network_error: None,
    });
    assert_eq!(broken_no_bg.status, ProbeStatus::StillBroken);

    let broken_timeout = classify_stdio_background_hints(&StdioBackgroundHintsObservation {
        initialize_seen: true,
        tools_list_seen: true,
        parked_tool_called: true,
        background_ack_seen: false,
        timeout_error_seen: true,
        banner_seen: false,
        cancel_notification_seen: false,
        stdin_eof_seen: false,
        exited_cleanly_after_banner: false,
        timed_out: false,
        auth_or_network_error: None,
    });
    assert_eq!(broken_timeout.status, ProbeStatus::StillBroken);

    let inc_no_init = classify_stdio_background_hints(&StdioBackgroundHintsObservation {
        initialize_seen: false,
        tools_list_seen: false,
        parked_tool_called: false,
        background_ack_seen: false,
        timeout_error_seen: false,
        banner_seen: false,
        cancel_notification_seen: false,
        stdin_eof_seen: false,
        exited_cleanly_after_banner: false,
        timed_out: true,
        auth_or_network_error: None,
    });
    assert_eq!(inc_no_init.status, ProbeStatus::Inconclusive);

    let inc_auth = classify_stdio_background_hints(&StdioBackgroundHintsObservation {
        initialize_seen: true,
        tools_list_seen: true,
        parked_tool_called: false,
        background_ack_seen: false,
        timeout_error_seen: false,
        banner_seen: false,
        cancel_notification_seen: false,
        stdin_eof_seen: false,
        exited_cleanly_after_banner: false,
        timed_out: true,
        auth_or_network_error: Some("oauth-login-required"),
    });
    assert_eq!(inc_auth.status, ProbeStatus::Inconclusive);
}
