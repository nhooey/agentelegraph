#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::time::Duration;

use agentelegraph::core::Harness;
use tokio::time::Instant;

use crate::cli::{Backend, PeerHarness, Scenario, TransportArg, WorkflowKind};
use crate::live_verify::check_ack_tools_screen;
use crate::mock_peer::EXPECTED_MCP_TOOLS;
use crate::state::{MessageCounts, PeerStartupTiming};

use super::ack::{
    AckScreenState, AckWaitPhase, AckWaitStep, live_receiver_prompt, live_sender_prompt,
    live_sync_requester_prompt, live_sync_responder_prompt, live_tools_audit_prompt, step_ack_wait,
};
use super::report::format_benchmark_summary;
use super::{
    BrokerRestartTiming, ContinueResumeTiming, RoundTripTiming, SyncReplyTiming, VerifyPassReport,
    VerifyTimings, continue_support_reason,
};

#[test]
fn live_prompts_never_contain_checked_sentinels_or_tool_names() {
    let nonce = "e2e-nonce-unit-h0";
    let prompts = [
        live_tools_audit_prompt().to_owned(),
        live_receiver_prompt("peer-alpha", nonce),
        live_sender_prompt("peer-beta", nonce),
        live_sync_responder_prompt("peer-alpha", nonce),
        live_sync_requester_prompt("peer-beta", nonce, 20),
    ];
    let forbidden = [
        "ACK_TOOLS=",
        "TOOLS_VISIBLE:",
        "ROUND_TRIP_DONE=",
        "SYNC_REPLY_DONE=",
        "PING e2e-nonce-unit-h0",
        "PONG e2e-nonce-unit-h0",
        "SYNC_PING e2e-nonce-unit-h0",
        "SYNC_PONG e2e-nonce-unit-h0",
        "list_sessions",
        "send_message",
        "revoke_message",
        "wait_for_message",
        "register",
    ];
    for prompt in &prompts {
        for token in forbidden {
            assert!(
                !prompt.contains(token),
                "live prompt must not contain checked sentinel/tool token {token:?}: {prompt}"
            );
        }
    }
}

#[test]
fn continue_support_classifies_all_harnesses() {
    for supported in [
        PeerHarness::Mock,
        PeerHarness::Live(Harness::Antigravity),
        PeerHarness::Live(Harness::ClaudeCode),
        PeerHarness::Live(Harness::OpenCode),
    ] {
        assert!(continue_support_reason(supported).is_ok());
    }
    let codex_err = continue_support_reason(PeerHarness::Live(Harness::Codex)).unwrap_err();
    assert!(codex_err.contains("codex"));
    assert!(codex_err.contains("--continue"));
}

#[test]
fn ack_wait_state_machine_handles_complete_grace_timeout_and_missing_prefix() {
    let t0 = Instant::now();
    let overall = t0 + Duration::from_secs(30);
    let grace = Duration::from_secs(8);

    // 1. Missing prefix stays in WaitingForAck until overall deadline.
    assert_eq!(
        step_ack_wait(
            AckWaitPhase::WaitingForAck,
            AckScreenState::MissingPrefix,
            t0,
            overall,
            grace,
        ),
        AckWaitStep::Continue(AckWaitPhase::WaitingForAck)
    );
    assert_eq!(
        step_ack_wait(
            AckWaitPhase::WaitingForAck,
            AckScreenState::MissingPrefix,
            overall,
            overall,
            grace,
        ),
        AckWaitStep::TimedOut
    );

    // 2. Incomplete ACK_TOOLS enters GracePeriod and fails once grace elapses.
    let step1 = step_ack_wait(
        AckWaitPhase::WaitingForAck,
        AckScreenState::Incomplete {
            error: "missing revoke_message".to_owned(),
        },
        t0,
        overall,
        grace,
    );
    let phase_grace = match step1 {
        AckWaitStep::Continue(p @ AckWaitPhase::GracePeriod { .. }) => p,
        AckWaitStep::Continue(AckWaitPhase::WaitingForAck)
        | AckWaitStep::Verified
        | AckWaitStep::Failed(_)
        | AckWaitStep::TimedOut => panic!("expected GracePeriod, got {step1:?}"),
    };
    assert_eq!(
        step_ack_wait(
            phase_grace,
            AckScreenState::Complete,
            t0 + Duration::from_secs(2),
            overall,
            grace,
        ),
        AckWaitStep::Verified
    );
    assert_eq!(
        step_ack_wait(
            phase_grace,
            AckScreenState::Incomplete {
                error: "missing revoke_message".to_owned(),
            },
            t0 + Duration::from_secs(9),
            overall,
            grace,
        ),
        AckWaitStep::Failed("missing revoke_message".to_owned())
    );

    // 3. AckScreenState::from_check classifies live_verify output accurately.
    let missing_check = check_ack_tools_screen("no ack here");
    assert_eq!(
        AckScreenState::from_check(&missing_check),
        AckScreenState::MissingPrefix
    );
    let partial_check = check_ack_tools_screen("ACK_TOOLS=register, list_sessions\n");
    assert!(matches!(
        AckScreenState::from_check(&partial_check),
        AckScreenState::Incomplete { .. }
    ));
    let ok_check = check_ack_tools_screen(
        "ACK_TOOLS=register, list_sessions, send_message, revoke_message, wait_for_message\n",
    );
    assert_eq!(
        AckScreenState::from_check(&ok_check),
        AckScreenState::Complete
    );
}

#[test]
fn format_benchmark_summary_renders_all_workflow_sections() {
    let report = VerifyPassReport {
        ok: true,
        run_id: "bench-01".to_owned(),
        backend: Backend::Tmux,
        scenario: Scenario::Mock,
        transport: TransportArg::StdioProxy,
        workflows: WorkflowKind::ALL.to_vec(),
        nonce: "nonce-1".to_owned(),
        checkpoint: "0s".to_owned(),
        index: 0,
        total: 0,
        elapsed_seconds: 0,
        elapsed_millis: 0,
        peers_verified: 2,
        pairs_verified: 1,
        mcp_tools: EXPECTED_MCP_TOOLS.iter().map(|s| (*s).to_owned()).collect(),
        sessions_count: 2,
        message_counts: MessageCounts {
            pending: 0,
            delivered: 6,
            revoked: 1,
        },
        timings: VerifyTimings {
            mcp_probe_ms: 12,
            tools_audit_ms: BTreeMap::from([
                ("peer-alpha".to_owned(), 5),
                ("peer-beta".to_owned(), 6),
            ]),
            round_trips: vec![RoundTripTiming {
                from_role: "peer-alpha".to_owned(),
                to_role: "peer-beta".to_owned(),
                total_ms: 88,
                ping_broker_delivery_ms: Some(2),
                pong_broker_delivery_ms: Some(3),
                turn_around_ms: Some(41),
            }],
            revoke_ms: Some(19),
            sync_reply: Some(SyncReplyTiming {
                from_role: "peer-alpha".to_owned(),
                to_role: "peer-beta".to_owned(),
                total_ms: 54,
                ping_broker_delivery_ms: Some(1),
                pong_broker_delivery_ms: Some(2),
                listener_preserved: true,
            }),
            broker_restart: Some(BrokerRestartTiming {
                broker_restart_ms: 210,
                post_restart_round_trip_ms: 75,
                sessions_preserved: 2,
                ping_broker_delivery_ms: Some(2),
                pong_broker_delivery_ms: Some(2),
            }),
            continue_resume: vec![
                ContinueResumeTiming {
                    role: "peer-alpha".to_owned(),
                    harness: PeerHarness::Live(Harness::Antigravity),
                    session_id: "agentelegraph-e2e-bench-01-peer-alpha".to_owned(),
                    skipped_reason: None,
                    exit_ms: Some(120),
                    relaunch_registered_ms: Some(340),
                    relaunch_listener_ms: Some(420),
                    session_id_preserved: Some(true),
                    post_resume_round_trip_ms: Some(66),
                    ping_broker_delivery_ms: Some(1),
                    pong_broker_delivery_ms: Some(2),
                },
                ContinueResumeTiming {
                    role: "peer-beta".to_owned(),
                    harness: PeerHarness::Live(Harness::Codex),
                    session_id: "agentelegraph-e2e-bench-01-peer-beta".to_owned(),
                    skipped_reason: Some(
                        "codex CLI does not support --continue resume flag".to_owned(),
                    ),
                    exit_ms: None,
                    relaunch_registered_ms: None,
                    relaunch_listener_ms: None,
                    session_id_preserved: None,
                    post_resume_round_trip_ms: None,
                    ping_broker_delivery_ms: None,
                    pong_broker_delivery_ms: None,
                },
            ],
            total_verify_ms: 950,
        },
    };
    let startup = vec![PeerStartupTiming {
        role: "peer-alpha".to_owned(),
        harness: PeerHarness::Live(Harness::Antigravity),
        session_id: "agentelegraph-e2e-bench-01-peer-alpha".to_owned(),
        pane_spawn_ms: 30,
        registered_ms: 200,
        listener_parked_ms: Some(450),
    }];

    let rendered = format_benchmark_summary(&report, Some(1500), Some(500), &startup);
    for needle in [
        "Benchmark Summary",
        "transport: stdio-proxy",
        "workflows: core,sync-reply,restart,continue",
        "Total run:",
        "1500 ms",
        "Peer Startup",
        "450 ms",
        "Tools Audit",
        "Core Round-Trips",
        "peer-alpha -> peer-beta",
        "Sync-Reply",
        "Broker Restart",
        "210 ms",
        "Continue Resume",
        "skipped",
        "codex CLI does not support --continue resume flag",
    ] {
        assert!(
            rendered.contains(needle),
            "benchmark table missing {needle:?}:\n{rendered}"
        );
    }
}
