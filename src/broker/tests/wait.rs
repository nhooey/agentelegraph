use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::broker::wait::wait_heartbeat_interval;
use crate::broker::{BrokerError, BrokerOptions, BrokerService, ManualClock};
use crate::config::SessionsConfig;
use crate::core::{DomainError, RegisterMode, TimestampMs};
use crate::protocol::mcp::{RegisterParams, SendMessageParams, WaitForMessageParams};
use crate::storage::{InMemoryStore, StoredMcpSession};

use super::{shipped_display_format, test_broker};

#[tokio::test(start_paused = true)]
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
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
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
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;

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
                Some(&super::bound(&agy_id)),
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
            Some(&codex_reg.session.binding()),
        )
        .await
        .unwrap();

    let (resolved_id, resp) = tokio::time::timeout(Duration::from_secs(1), waiter)
        .await
        .unwrap()
        .unwrap();
    let resp = resp.data;
    assert_eq!(resolved_id, agy_reg.session.session_id);
    assert!(!resp.timed_out);
    assert!(!resp.echo_rendered);
    assert_eq!(resp.rendered, None);
    assert_eq!(resp.messages.len(), 1);
    assert_eq!(resp.messages[0].body.as_deref(), Some("ping from codex"));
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
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;

    let (_, resp) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("opencode".to_owned()),
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&reg.session.binding()),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let resp = resp.data;
    assert!(resp.timed_out);
    assert!(!resp.cancelled);
    assert!(resp.messages.is_empty());
}

#[tokio::test(start_paused = true)]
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
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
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
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;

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
                Some(&super::bound(&agy_id)),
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
    let cancelled_resp = cancelled_resp.data;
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
            Some(&codex.session.binding()),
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
            Some(&agy.session.binding()),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let next_resp = next_resp.data;
    assert!(!next_resp.cancelled);
    assert!(!next_resp.timed_out);
    assert!(!next_resp.echo_rendered);
    assert_eq!(next_resp.rendered, None);
    assert_eq!(next_resp.messages.len(), 1);
    assert_eq!(
        next_resp.messages[0].body.as_deref(),
        Some("delivered to live waiter")
    );
}

#[tokio::test(start_paused = true)]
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
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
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
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;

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
                Some(&super::bound(&first_id)),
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
                Some(&super::bound(&second_id)),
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
    let first_resp = first_resp.data;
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
            Some(&codex.session.binding()),
        )
        .await
        .unwrap();

    let (_, second_resp) = tokio::time::timeout(Duration::from_secs(1), second_waiter)
        .await
        .expect("live waiter should receive the message")
        .unwrap();
    let second_resp = second_resp.data;
    assert!(!second_resp.cancelled);
    assert!(!second_resp.timed_out);
    assert!(!second_resp.echo_rendered);
    assert_eq!(second_resp.rendered, None);
    assert_eq!(second_resp.messages.len(), 1);
    assert_eq!(
        second_resp.messages[0].body.as_deref(),
        Some("only for live waiter")
    );
}

#[tokio::test(start_paused = true)]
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
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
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
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;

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
                Some(&super::bound(&active_id)),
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
            Some(&agy.session.binding()),
            None,
            pre_cancelled,
        )
        .await
        .unwrap();
    let cancelled_resp = cancelled_resp.data;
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
            Some(&codex.session.binding()),
        )
        .await
        .unwrap();

    let (_, active_resp) = tokio::time::timeout(Duration::from_secs(1), active_waiter)
        .await
        .expect("active waiter should remain active and receive message")
        .unwrap();
    let active_resp = active_resp.data;
    assert!(!active_resp.cancelled);
    assert!(!active_resp.echo_rendered);
    assert_eq!(active_resp.rendered, None);
    assert_eq!(active_resp.messages.len(), 1);
    assert_eq!(
        active_resp.messages[0].body.as_deref(),
        Some("active waiter unaffected")
    );
}

#[test]
fn wait_heartbeat_interval_scales_with_ttl_and_caps_at_five_minutes() {
    assert_eq!(wait_heartbeat_interval(3600), Duration::from_secs(300));
    assert_eq!(wait_heartbeat_interval(120), Duration::from_secs(60));
    assert_eq!(wait_heartbeat_interval(2), Duration::from_secs(1));
    assert_eq!(wait_heartbeat_interval(1), Duration::from_millis(500));
}

#[tokio::test(start_paused = true)]
async fn parked_wait_for_message_refreshes_last_seen_past_session_ttl() {
    let clock = ManualClock::from_millis(10_000).unwrap();
    let options = BrokerOptions::new(
        SessionsConfig {
            ttl_seconds: 1,
            max_wait_seconds: 0,
            identities: std::collections::BTreeMap::new(),
        },
        shipped_display_format(),
    )
    .with_clock(Arc::new(clock.clone()));
    let broker = BrokerService::with_options(Box::new(InMemoryStore::new()), options);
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
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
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
                Some(&super::bound(&waiter_id)),
                None,
                waiter_cancel,
            )
            .await
            .unwrap()
    });

    while broker.active_waiter_count() == 0 {
        tokio::task::yield_now().await;
    }

    // Advance virtual time and manual clock through two 500ms heartbeats and past the 1s TTL.
    for step_ms in [500_u64, 500, 300] {
        clock.advance_ms(step_ms);
        tokio::time::advance(Duration::from_millis(step_ms)).await;
        tokio::task::yield_now().await;
    }

    let crate::core::QueryResponse::Sessions(listed) = broker
        .query(crate::core::Query::default(), None)
        .await
        .unwrap()
        .data
    else {
        panic!("expected sessions response");
    };
    assert_eq!(
        listed.len(),
        1,
        "parked waiter must remain listed past ttl_seconds"
    );
    assert!(
        listed[0].last_seen_at > initial_last_seen,
        "parked waiter must advance last_seen_at while idle"
    );

    cancel.cancel();
    let (_, resp) = tokio::time::timeout(Duration::from_secs(1), waiter)
        .await
        .unwrap()
        .unwrap();
    let resp = resp.data;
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
    let drain_resp = drain_resp.data;
    assert_eq!(resolved_id.as_str(), "agy-auto");
    assert!(drain_resp.timed_out);
    assert!(!drain_resp.echo_rendered);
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
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    assert_eq!(claude.mode, RegisterMode::OnDemand);
    assert!(!claude.echo_rendered);
    assert!(!claude.echo_inbound_rendered);
    assert_eq!(claude.rendered, None);
    assert_eq!(claude.active_peers.len(), 2);

    let err = broker
        .send_message(
            SendMessageParams {
                to_session: Some("nonexistent-peer".to_owned()),
                body: "hello".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&claude.session.binding()),
        )
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("nonexistent-peer"), "got: {msg}");
    assert!(msg.contains("agy-auto"), "got: {msg}");
    assert!(msg.contains("claude-peer"), "got: {msg}");
}

#[tokio::test(start_paused = true)]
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
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;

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
    let resp = resp.data;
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
    let after = after.data;
    assert!(after.cancelled);
    assert!(after.broker_restarting);
    assert_eq!(broker.active_waiter_count(), 0);
}

#[tokio::test]
async fn wait_for_message_serializes_each_body_once_for_large_messages_and_batches() {
    let broker = test_broker();
    let sender = broker
        .register(
            RegisterParams {
                session_id: Some("sender".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: Some(RegisterMode::SendOnly),
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    let agy = broker
        .register(
            RegisterParams {
                session_id: Some("agy-recv".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: Some(RegisterMode::Listen),
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    let claude = broker
        .register(
            RegisterParams {
                session_id: Some("claude-recv".to_owned()),
                vendor: "claude-code".to_owned(),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: Some(RegisterMode::OnDemand),
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;

    // 1. Single 8 KB message to Antigravity (echo_rendered == true): body appears once in `rendered`.
    let single_body = format!("SINGLE_8K_START_{}_END", "x".repeat(8_172));
    assert_eq!(single_body.len(), 8_192);
    broker
        .send_message(
            SendMessageParams {
                to_session: Some("agy-recv".to_owned()),
                thread_id: Some("Single 8K".to_owned()),
                body: single_body.clone(),
                ..SendMessageParams::default()
            },
            Some(&sender.session.binding()),
        )
        .await
        .unwrap();

    let (_, agy_single) = broker
        .wait_for_message(
            WaitForMessageParams {
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&agy.session.binding()),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let agy_single = agy_single.data;
    assert!(agy_single.echo_rendered);
    assert_eq!(agy_single.messages.len(), 1);
    assert_eq!(agy_single.messages[0].body, None);
    let agy_single_json = serde_json::to_string(&agy_single).unwrap();
    assert_eq!(
        agy_single_json.matches("SINGLE_8K_START_").count(),
        1,
        "Antigravity wait_for_message must serialize 8 KB body exactly once"
    );
    assert!(!agy_single_json.contains("rendered_plain"));
    assert!(
        agy_single_json.len() < 10_000,
        "8 KB wait_for_message JSON must stay well under truncation cap, got {} bytes",
        agy_single_json.len()
    );

    // 2. Multi-message batch (3 x 4 KB) to Antigravity (echo_rendered == true) and Claude (echo_rendered == false).
    for idx in 0..3 {
        let marker = format!("BATCH_ITEM_{idx}_");
        let body = format!("{marker}{}", "y".repeat(4_096 - marker.len()));
        for target in ["agy-recv", "claude-recv"] {
            broker
                .send_message(
                    SendMessageParams {
                        to_session: Some(target.to_owned()),
                        thread_id: Some(format!("Batch {idx}")),
                        body: body.clone(),
                        ..SendMessageParams::default()
                    },
                    Some(&sender.session.binding()),
                )
                .await
                .unwrap();
        }
    }

    let (_, agy_batch) = broker
        .wait_for_message(
            WaitForMessageParams {
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&agy.session.binding()),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let agy_batch = agy_batch.data;
    assert_eq!(agy_batch.messages.len(), 3);
    assert!(agy_batch.messages.iter().all(|m| m.body.is_none()));
    let agy_batch_json = serde_json::to_string(&agy_batch).unwrap();
    for idx in 0..3 {
        let marker = format!("BATCH_ITEM_{idx}_");
        assert_eq!(
            agy_batch_json.matches(&marker).count(),
            1,
            "Antigravity batch must serialize item {idx} exactly once"
        );
    }
    assert!(!agy_batch_json.contains("rendered_plain"));
    assert!(
        agy_batch_json.len() < 15_000,
        "12 KB batch for Antigravity must stay compact, got {} bytes",
        agy_batch_json.len()
    );

    let (_, claude_batch) = broker
        .wait_for_message(
            WaitForMessageParams {
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&claude.session.binding()),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let claude_batch = claude_batch.data;
    assert!(!claude_batch.echo_rendered);
    assert_eq!(claude_batch.rendered, None);
    assert_eq!(claude_batch.messages.len(), 3);
    assert!(claude_batch.messages.iter().all(|m| m.body.is_some()));
    let claude_batch_json = serde_json::to_string(&claude_batch).unwrap();
    for idx in 0..3 {
        let marker = format!("BATCH_ITEM_{idx}_");
        assert_eq!(
            claude_batch_json.matches(&marker).count(),
            1,
            "Claude batch must serialize item {idx} exactly once"
        );
    }
    assert!(!claude_batch_json.contains("rendered_plain"));
    assert!(!claude_batch_json.contains("\"rendered\""));
    assert!(
        claude_batch_json.len() < 15_000,
        "12 KB batch for Claude must stay compact, got {} bytes",
        claude_batch_json.len()
    );
}

#[tokio::test(start_paused = true)]
async fn wait_for_message_with_on_bind_awaits_async_bind_before_parking_waiter() {
    let broker = test_broker();
    let mcp_id = "mcp-session-async-bind";
    broker
        .save_mcp_session(&StoredMcpSession {
            mcp_session_id: mcp_id.to_owned(),
            initialize_params_json: "{}".to_owned(),
            bound_session_id: None,
            session_epoch: 1,
            updated_at_ms: TimestampMs::new(1_700_000_000_000).unwrap(),
        })
        .await
        .unwrap();

    let (bind_started_tx, bind_started_rx) = tokio::sync::oneshot::channel::<()>();
    let (release_bind_tx, release_bind_rx) = tokio::sync::oneshot::channel::<()>();
    let cancel = CancellationToken::new();

    let waiter_broker = broker.clone();
    let bind_broker = broker.clone();
    let waiter_cancel = cancel.clone();
    let waiter = tokio::spawn(async move {
        waiter_broker
            .wait_for_message_with_on_bind(
                WaitForMessageParams {
                    session_id: Some("agy-async-bind".to_owned()),
                    vendor: Some("antigravity".to_owned()),
                    workspace: Some("/repo".to_owned()),
                    mode: Some(RegisterMode::Listen),
                    timeout_seconds: Some(-1),
                    ..WaitForMessageParams::default()
                },
                None,
                None,
                waiter_cancel,
                move |session_id, session_epoch| async move {
                    let _ = bind_started_tx.send(());
                    let _ = release_bind_rx.await;
                    bind_broker
                        .bind_mcp_session(mcp_id, &session_id, session_epoch)
                        .await
                        .unwrap();
                },
            )
            .await
            .unwrap()
    });

    tokio::time::timeout(Duration::from_secs(1), bind_started_rx)
        .await
        .expect("on_bind must start promptly")
        .unwrap();

    // Waiter must not be registered in WakeupHub until async on_bind completes.
    tokio::task::yield_now().await;
    assert_eq!(
        broker.active_waiter_count(),
        0,
        "waiter must not park in WakeupHub before on_bind finishes"
    );

    release_bind_tx.send(()).unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    while broker.active_waiter_count() == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for waiter to park after on_bind completed"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let stored = broker
        .load_mcp_session(mcp_id)
        .await
        .unwrap()
        .expect("stored MCP session must exist");
    assert_eq!(
        stored
            .bound_session_id
            .as_ref()
            .map(crate::core::SessionId::as_str),
        Some("agy-async-bind"),
        "MCP session binding must be durable before waiter parks"
    );

    cancel.cancel();
    let (resolved_id, resp) = tokio::time::timeout(Duration::from_secs(1), waiter)
        .await
        .expect("cancelled waiter must exit promptly")
        .unwrap();
    let resp = resp.data;
    assert_eq!(resolved_id.as_str(), "agy-async-bind");
    assert!(resp.cancelled);
    assert!(resp.session_secret.is_some());
}

#[tokio::test]
async fn bound_wait_for_message_accepts_matching_metadata_and_rejects_conflicting_session_id() {
    let broker = test_broker();
    let reg = broker
        .register(
            RegisterParams {
                session_id: Some("agy-bound-meta".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo".to_owned(),
                description: Some("listener".to_owned()),
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: Some(RegisterMode::Listen),
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;

    // Matching session_id + vendor + workspace on an already-bound connection takes WaitAuthPlan::Bound.
    let (resolved_id, resp) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("agy-bound-meta".to_owned()),
                vendor: Some("antigravity".to_owned()),
                workspace: Some("/repo".to_owned()),
                mode: Some(RegisterMode::Listen),
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&reg.session.binding()),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let resp = resp.data;
    assert_eq!(resolved_id, reg.session.session_id);
    assert!(resp.timed_out);
    assert_eq!(resp.session_secret, None);

    // Conflicting session_id on a bound connection must still fail with UnauthorizedSession.
    let err = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("other-session".to_owned()),
                vendor: Some("antigravity".to_owned()),
                workspace: Some("/repo".to_owned()),
                mode: Some(RegisterMode::Listen),
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&reg.session.binding()),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    let BrokerError::Domain(DomainError::UnauthorizedSession { session_id }) = err else {
        panic!("expected UnauthorizedSession, got {err:?}");
    };
    assert_eq!(session_id.as_str(), "other-session");
}
