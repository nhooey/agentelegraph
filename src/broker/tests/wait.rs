use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::broker::BrokerService;
use crate::broker::wait::wait_heartbeat_interval;
use crate::config::SessionsConfig;
use crate::core::RegisterMode;
use crate::protocol::mcp::{
    ListSessionsParams, RegisterParams, SendMessageParams, WaitForMessageParams,
};
use crate::storage::InMemoryStore;

use super::{shipped_display_format, test_broker};

#[tokio::test]
async fn wait_for_message_wakes_immediately_on_send() {
    let broker = test_broker();
    let agy_reg = broker
        .register(
            RegisterParams {
                session_id: Some("agy".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    let codex_reg = broker
        .register(
            RegisterParams {
                session_id: Some("codex".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: None,
            },
            None,
            None,
        )
        .await
        .unwrap();

    let waiter_broker = broker.clone();
    let agy_id = agy_reg.session.session_id.clone();
    let waiter = tokio::spawn(async move {
        waiter_broker
            .wait_for_message(
                WaitForMessageParams {
                    session_id: None,
                    timeout_seconds: Some(-1),
                    ..WaitForMessageParams::default()
                },
                Some(&agy_id),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap()
    });

    tokio::time::sleep(Duration::from_millis(20)).await;
    broker
        .send_message(
            SendMessageParams {
                to_session: Some("agy".to_owned()),
                body: "ping from codex".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&codex_reg.session.session_id),
        )
        .await
        .unwrap();

    let (resolved_id, resp) = tokio::time::timeout(Duration::from_secs(1), waiter)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resolved_id, agy_reg.session.session_id);
    assert!(!resp.timed_out);
    assert_eq!(resp.messages.len(), 1);
    assert_eq!(resp.messages[0].body, "ping from codex");
}

#[tokio::test]
async fn wait_for_message_returns_timed_out_when_empty() {
    let broker = test_broker();
    let reg = broker
        .register(
            RegisterParams {
                session_id: Some("opencode".to_owned()),
                vendor: "opencode".to_owned(),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: None,
            },
            None,
            None,
        )
        .await
        .unwrap();

    let (_, resp) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("opencode".to_owned()),
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&reg.session.session_id),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(resp.timed_out);
    assert!(!resp.cancelled);
    assert!(resp.messages.is_empty());
}

#[tokio::test]
async fn cancelled_wait_for_message_exits_without_draining_subsequent_message() {
    let broker = test_broker();
    let agy = broker
        .register(
            RegisterParams {
                session_id: Some("agy".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    let codex = broker
        .register(
            RegisterParams {
                session_id: Some("codex".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: None,
            },
            None,
            None,
        )
        .await
        .unwrap();

    let cancel = CancellationToken::new();
    let waiter_cancel = cancel.clone();
    let waiter_broker = broker.clone();
    let agy_id = agy.session.session_id.clone();
    let cancelled_waiter = tokio::spawn(async move {
        waiter_broker
            .wait_for_message(
                WaitForMessageParams {
                    session_id: None,
                    timeout_seconds: Some(-1),
                    ..WaitForMessageParams::default()
                },
                Some(&agy_id),
                None,
                waiter_cancel,
            )
            .await
            .unwrap()
    });

    tokio::time::sleep(Duration::from_millis(20)).await;
    cancel.cancel();

    let (_, cancelled_resp) = tokio::time::timeout(Duration::from_secs(1), cancelled_waiter)
        .await
        .expect("cancelled waiter must exit immediately")
        .unwrap();
    assert!(cancelled_resp.cancelled);
    assert!(!cancelled_resp.timed_out);
    assert!(cancelled_resp.messages.is_empty());

    // Sending a message after cancellation must still be deliverable to the next waiter.
    broker
        .send_message(
            SendMessageParams {
                to_session: Some("agy".to_owned()),
                body: "delivered to live waiter".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&codex.session.session_id),
        )
        .await
        .unwrap();

    let (_, next_resp) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: None,
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&agy.session.session_id),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!next_resp.cancelled);
    assert!(!next_resp.timed_out);
    assert_eq!(next_resp.messages.len(), 1);
    assert_eq!(next_resp.messages[0].body, "delivered to live waiter");
}

#[tokio::test]
async fn newer_wait_for_message_supersedes_previous_waiter_without_stealing_message() {
    let broker = test_broker();
    let agy = broker
        .register(
            RegisterParams {
                session_id: Some("agy".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    let codex = broker
        .register(
            RegisterParams {
                session_id: Some("codex".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: None,
            },
            None,
            None,
        )
        .await
        .unwrap();

    // Park an older waiter (simulating a stale connection that never sent cancel).
    let first_broker = broker.clone();
    let first_id = agy.session.session_id.clone();
    let first_waiter = tokio::spawn(async move {
        first_broker
            .wait_for_message(
                WaitForMessageParams {
                    session_id: None,
                    timeout_seconds: Some(-1),
                    ..WaitForMessageParams::default()
                },
                Some(&first_id),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap()
    });

    tokio::time::sleep(Duration::from_millis(20)).await;

    // Start a newer waiter for the same session_id; it must supersede the first.
    let second_broker = broker.clone();
    let second_id = agy.session.session_id.clone();
    let second_waiter = tokio::spawn(async move {
        second_broker
            .wait_for_message(
                WaitForMessageParams {
                    session_id: None,
                    timeout_seconds: Some(-1),
                    ..WaitForMessageParams::default()
                },
                Some(&second_id),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap()
    });

    let (_, first_resp) = tokio::time::timeout(Duration::from_secs(1), first_waiter)
        .await
        .expect("superseded waiter must exit immediately")
        .unwrap();
    assert!(first_resp.cancelled);
    assert!(!first_resp.timed_out);
    assert!(first_resp.messages.is_empty());

    // Now send a message; the live second waiter must receive it.
    broker
        .send_message(
            SendMessageParams {
                to_session: Some("agy".to_owned()),
                body: "only for live waiter".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&codex.session.session_id),
        )
        .await
        .unwrap();

    let (_, second_resp) = tokio::time::timeout(Duration::from_secs(1), second_waiter)
        .await
        .expect("live waiter should receive the message")
        .unwrap();
    assert!(!second_resp.cancelled);
    assert!(!second_resp.timed_out);
    assert_eq!(second_resp.messages.len(), 1);
    assert_eq!(second_resp.messages[0].body, "only for live waiter");
}

#[tokio::test]
async fn pre_cancelled_wait_for_message_does_not_drain_or_supersede_active_waiter() {
    let broker = test_broker();
    let agy = broker
        .register(
            RegisterParams {
                session_id: Some("agy".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    let codex = broker
        .register(
            RegisterParams {
                session_id: Some("codex".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: None,
            },
            None,
            None,
        )
        .await
        .unwrap();

    let active_broker = broker.clone();
    let active_id = agy.session.session_id.clone();
    let active_waiter = tokio::spawn(async move {
        active_broker
            .wait_for_message(
                WaitForMessageParams {
                    session_id: None,
                    timeout_seconds: Some(-1),
                    ..WaitForMessageParams::default()
                },
                Some(&active_id),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap()
    });

    tokio::time::sleep(Duration::from_millis(20)).await;

    let pre_cancelled = CancellationToken::new();
    pre_cancelled.cancel();
    let (_, cancelled_resp) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: None,
                timeout_seconds: Some(-1),
                ..WaitForMessageParams::default()
            },
            Some(&agy.session.session_id),
            None,
            pre_cancelled,
        )
        .await
        .unwrap();
    assert!(cancelled_resp.cancelled);
    assert!(cancelled_resp.messages.is_empty());

    // The active waiter must still be alive and receive the message.
    broker
        .send_message(
            SendMessageParams {
                to_session: Some("agy".to_owned()),
                body: "active waiter unaffected".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&codex.session.session_id),
        )
        .await
        .unwrap();

    let (_, active_resp) = tokio::time::timeout(Duration::from_secs(1), active_waiter)
        .await
        .expect("active waiter should remain active and receive message")
        .unwrap();
    assert!(!active_resp.cancelled);
    assert_eq!(active_resp.messages.len(), 1);
    assert_eq!(active_resp.messages[0].body, "active waiter unaffected");
}

#[test]
fn wait_heartbeat_interval_scales_with_ttl_and_caps_at_five_minutes() {
    assert_eq!(wait_heartbeat_interval(3600), Duration::from_secs(300));
    assert_eq!(wait_heartbeat_interval(120), Duration::from_secs(60));
    assert_eq!(wait_heartbeat_interval(2), Duration::from_secs(1));
    assert_eq!(wait_heartbeat_interval(1), Duration::from_millis(500));
}

#[tokio::test]
async fn parked_wait_for_message_refreshes_last_seen_past_session_ttl() {
    let broker = BrokerService::new(
        Box::new(InMemoryStore::new()),
        SessionsConfig {
            ttl_seconds: 1,
            max_wait_seconds: 0,
        },
        shipped_display_format(),
    );
    let reg = broker
        .register(
            RegisterParams {
                session_id: Some("agy-parked".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    let initial_last_seen = reg.session.last_seen_at;

    let cancel = CancellationToken::new();
    let waiter_cancel = cancel.clone();
    let waiter_broker = broker.clone();
    let waiter_id = reg.session.session_id.clone();
    let waiter = tokio::spawn(async move {
        waiter_broker
            .wait_for_message(
                WaitForMessageParams {
                    session_id: None,
                    timeout_seconds: Some(-1),
                    ..WaitForMessageParams::default()
                },
                Some(&waiter_id),
                None,
                waiter_cancel,
            )
            .await
            .unwrap()
    });

    tokio::time::sleep(Duration::from_millis(1300)).await;

    let listed = broker
        .list_sessions(ListSessionsParams::default(), None)
        .await
        .unwrap();
    assert_eq!(
        listed.sessions.len(),
        1,
        "parked waiter must remain listed past ttl_seconds"
    );
    assert!(
        listed.sessions[0].last_seen_at > initial_last_seen,
        "parked waiter must advance last_seen_at while idle"
    );

    cancel.cancel();
    let (_, resp) = tokio::time::timeout(Duration::from_secs(1), waiter)
        .await
        .unwrap()
        .unwrap();
    assert!(resp.cancelled);
    assert_eq!(resp.rendered, None);
}

#[tokio::test]
async fn wait_for_message_auto_registers_unbound_session_and_unknown_target_lists_peers() {
    let broker = test_broker();

    let (resolved_id, drain_resp) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("agy-auto".to_owned()),
                timeout_seconds: Some(0),
                vendor: Some("antigravity".to_owned()),
                workspace: Some("agentelegraph".to_owned()),
                description: Some("auto listener".to_owned()),
                mode: Some(RegisterMode::Listen),
                ..WaitForMessageParams::default()
            },
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(resolved_id.as_str(), "agy-auto");
    assert!(drain_resp.timed_out);
    assert!(drain_resp.echo_rendered);
    assert!(drain_resp.session_secret.is_some());

    let claude = broker
        .register(
            RegisterParams {
                session_id: Some("claude-peer".to_owned()),
                vendor: "claude-code".to_owned(),
                workspace: "agentelegraph".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: Some(RegisterMode::OnDemand),
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(claude.mode, RegisterMode::OnDemand);
    assert!(!claude.echo_inbound_rendered);
    assert_eq!(
        claude.rendered,
        "📡 ❯ 🤖·`claude-peer` registered, check inbox on demand"
    );
    assert_eq!(claude.active_peers.len(), 2);

    let err = broker
        .send_message(
            SendMessageParams {
                to_session: Some("nonexistent-peer".to_owned()),
                body: "hello".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&claude.session.session_id),
        )
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("nonexistent-peer"), "got: {msg}");
    assert!(msg.contains("agy-auto"), "got: {msg}");
    assert!(msg.contains("claude-peer"), "got: {msg}");
}

#[tokio::test]
async fn begin_shutdown_unblocks_parked_waiter_with_broker_restarting() {
    let broker = test_broker();
    let reg = broker
        .register(
            RegisterParams {
                session_id: Some("agy-shutdown".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo/agentelegraph".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: Some(RegisterMode::Listen),
            },
            None,
            None,
        )
        .await
        .unwrap();

    let waiter_broker = broker.clone();
    let secret = reg.session_secret.clone();
    let wait_task = tokio::spawn(async move {
        waiter_broker
            .wait_for_message(
                WaitForMessageParams {
                    session_id: Some("agy-shutdown".to_owned()),
                    session_secret: Some(secret),
                    timeout_seconds: Some(-1),
                    ..WaitForMessageParams::default()
                },
                None,
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap()
    });

    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(broker.active_waiter_count(), 1);

    let drained = broker.begin_shutdown();
    assert_eq!(drained, 1);

    let (resolved_id, resp) = tokio::time::timeout(Duration::from_secs(1), wait_task)
        .await
        .expect("parked waiter must unblock immediately on begin_shutdown")
        .unwrap();
    assert_eq!(resolved_id.as_str(), "agy-shutdown");
    assert!(resp.cancelled);
    assert!(resp.broker_restarting);
    assert!(!resp.timed_out);
    assert!(resp.messages.is_empty());

    // Subsequent wait calls after shutdown return broker_restarting immediately without parking.
    let (_, after) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("agy-shutdown".to_owned()),
                session_secret: Some(reg.session_secret),
                timeout_seconds: Some(-1),
                ..WaitForMessageParams::default()
            },
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(after.cancelled);
    assert!(after.broker_restarting);
    assert_eq!(broker.active_waiter_count(), 0);
}
