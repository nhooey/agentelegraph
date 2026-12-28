use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::broker::{BrokerError, BrokerService};
use crate::config::SessionsConfig;
use crate::core::{
    ClientVendor, DeliveryState, DisplayFormat, DomainError, Harness, RecipientStatus,
    RegisterMode, SessionFilter, SessionId,
};
use crate::protocol::mcp::{
    RegisterParams, RevokeMessageParams, SendMessageParams, WaitForMessageParams,
};
use crate::storage::InMemoryStore;

use super::{shipped_display_format, test_broker};

#[tokio::test]
async fn tool_responses_include_broker_rendered_markdown_with_display_overrides() {
    let custom_display = DisplayFormat {
        inbound_prefix: "IN ❮".to_owned(),
        outbound_prefix: "OUT ❯".to_owned(),
        sessions_prefix: "PEERS ❯".to_owned(),
        underline_headers: false,
        frame_body: false,
        quote_thread: false,
        outbound_unread_min_age_seconds: 0,
        ..shipped_display_format()
    };
    let broker = BrokerService::with_display_format(
        Box::new(InMemoryStore::new()),
        SessionsConfig {
            ttl_seconds: 60,
            max_wait_seconds: 0,
            identities: std::collections::BTreeMap::new(),
        },
        custom_display,
    );

    let sender = broker
        .register(
            RegisterParams {
                session_id: Some("sender-1".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "repo-a".to_owned(),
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
    let receiver = broker
        .register(
            RegisterParams {
                session_id: Some("receiver-1".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "repo-b".to_owned(),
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

    let crate::core::QueryResponse::Sessions(listed) = broker
        .query(crate::core::Query::default(), None)
        .await
        .unwrap()
        .data
    else {
        panic!("expected sessions response");
    };
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].session_id.as_str(), "receiver-1");
    assert_eq!(listed[1].session_id.as_str(), "sender-1");

    let sent = broker
        .send_message(
            SendMessageParams {
                to_session: Some("receiver-1".to_owned()),
                body: "Please run tests".to_owned(),
                thread_id: Some("CI check".to_owned()),
                ..SendMessageParams::default()
            },
            Some(&sender.session.binding()),
        )
        .await
        .unwrap()
        .data;
    assert_eq!(sent.recipient_status, Some(RecipientStatus::Idle));
    let sent_msg = sent
        .message
        .as_ref()
        .expect("1:1 send must include message");
    let warning = sent
        .recipient_warning
        .as_deref()
        .expect("idle recipient should include recipient_warning");
    assert!(
        warning.starts_with("ℹ️ 🤖·receiver-1 is not currently listening (last seen "),
        "unexpected warning: {warning}"
    );
    let sent_id = sent_msg.id.as_i64();
    assert!(sent.echo_rendered);
    let rendered = sent
        .rendered
        .as_deref()
        .expect("echo_rendered must include rendered markdown");
    let expected_prefix = format!(
        "OUT ❯ 🤖·`receiver-1`  🧵·`CI check`  🔖·`{sent_id}`\n\n{warning}\n\n⏳ Unread outbound (1): #{sent_id} → receiver-1: CI check (idle,"
    );
    assert!(
        rendered.starts_with(&expected_prefix),
        "unexpected rendered outbound confirmation: {rendered}"
    );

    let (_, received) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: None,
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&receiver.session.binding()),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let received = received.data;
    assert!(received.echo_rendered);
    assert_eq!(received.messages.len(), 1);
    assert_eq!(received.messages[0].body, None);
    assert_eq!(
        received.rendered.as_deref(),
        Some(
            format!(
                "IN ❮ 🤖·`sender-1`  🧵·`CI check`  🔖·`{sent_id}`  🕒·`just now`\n\nPlease run tests"
            )
            .as_str()
        )
    );

    let (_, empty) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: None,
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&receiver.session.binding()),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(empty.data.rendered, None);
}

#[tokio::test(start_paused = true)]
async fn send_message_reports_listening_vs_idle_and_revoke_cancels_pending() {
    let broker = test_broker();
    let sender = broker
        .register(
            RegisterParams {
                session_id: Some("sender".to_owned()),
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
    let receiver = broker
        .register(
            RegisterParams {
                session_id: Some("receiver".to_owned()),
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

    // 1. Sending to an idle peer emits Idle status + warning in rendered.
    let idle_sent = broker
        .send_message(
            SendMessageParams {
                to_session: Some("receiver".to_owned()),
                body: "cancel me".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&sender.session.binding()),
        )
        .await
        .unwrap()
        .data;
    assert_eq!(idle_sent.recipient_status, Some(RecipientStatus::Idle));
    assert!(idle_sent.recipient_warning.is_some());
    assert!(
        idle_sent
            .rendered
            .as_deref()
            .unwrap()
            .contains("ℹ️ 🤖·receiver is not currently listening")
    );
    let idle_msg = idle_sent
        .message
        .as_ref()
        .expect("1:1 send must include message");

    // 2. Revoking the pending message succeeds and formats confirmation.
    let revoked = broker
        .revoke_message(
            RevokeMessageParams {
                message_id: idle_msg.id.as_i64(),
                from_session: None,
                session_secret: None,
            },
            Some(&sender.session.binding()),
        )
        .await
        .unwrap()
        .data;
    assert_eq!(revoked.message.status.state(), DeliveryState::Revoked);
    assert!(revoked.echo_rendered);
    assert_eq!(
        revoked.rendered.as_deref(),
        Some(format!("↩️ ❯ 🤖·`receiver`  🔖·`{}` revoked", idle_msg.id.as_i64()).as_str())
    );

    // 3. Park a waiter for receiver and send again: status should be Listening with no warning.
    let waiter_broker = broker.clone();
    let recv_id = receiver.session.session_id.clone();
    let waiter = tokio::spawn(async move {
        waiter_broker
            .wait_for_message(
                WaitForMessageParams {
                    session_id: None,
                    timeout_seconds: Some(-1),
                    ..WaitForMessageParams::default()
                },
                Some(&super::bound(&recv_id)),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap()
    });
    tokio::time::sleep(Duration::from_millis(20)).await;

    let live_sent = broker
        .send_message(
            SendMessageParams {
                to_session: Some("receiver".to_owned()),
                body: "live ping".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&sender.session.binding()),
        )
        .await
        .unwrap()
        .data;
    assert_eq!(live_sent.recipient_status, Some(RecipientStatus::Listening));
    assert_eq!(live_sent.recipient_warning, None);

    let (_, wait_resp) = tokio::time::timeout(Duration::from_secs(1), waiter)
        .await
        .unwrap()
        .unwrap();
    let wait_resp = wait_resp.data;
    assert_eq!(wait_resp.messages.len(), 1);
    assert_eq!(wait_resp.messages[0].body, None);
    assert!(wait_resp.rendered.as_deref().unwrap().contains("live ping"));
}

#[tokio::test(start_paused = true)]
async fn list_sessions_and_send_message_support_faceted_filters_and_count_guards() {
    let broker = test_broker();

    let coord = broker
        .register(
            RegisterParams {
                session_id: Some("coord".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/git/agentelegraph".to_owned(),
                description: Some("coordinator".to_owned()),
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
    let w1 = broker
        .register(
            RegisterParams {
                session_id: Some("worker-1".to_owned()),
                vendor: "claude-code".to_owned(),
                workspace: "/git/agentelegraph".to_owned(),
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
    let w2 = broker
        .register(
            RegisterParams {
                session_id: Some("worker-2".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/git/agentelegraph".to_owned(),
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
    let _other = broker
        .register(
            RegisterParams {
                session_id: Some("worker-other".to_owned()),
                vendor: "opencode".to_owned(),
                workspace: "/git/other-repo".to_owned(),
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
        .unwrap();

    // Park a live waiter on worker-1 so worker-1 is Listening while worker-2 is Idle.
    let waiter_broker = broker.clone();
    let w1_id = w1.session.session_id.clone();
    let w1_waiter = tokio::spawn(async move {
        waiter_broker
            .wait_for_message(
                WaitForMessageParams {
                    timeout_seconds: Some(-1),
                    ..WaitForMessageParams::default()
                },
                Some(&super::bound(&w1_id)),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap()
    });
    tokio::time::sleep(Duration::from_millis(20)).await;

    // 1. query(Sessions) with faceted filter (workspace glob + status + exclude_self default false).
    let crate::core::QueryResponse::Sessions(listed_listening) = broker
        .query(
            crate::core::Query::sessions(SessionFilter {
                workspace: Some("*/agentelegraph".to_owned()),
                status: vec![RecipientStatus::Listening],
                ..SessionFilter::default()
            }),
            Some(&coord.session.session_id),
        )
        .await
        .unwrap()
        .data
    else {
        panic!("expected sessions response");
    };
    assert_eq!(listed_listening.len(), 1);
    assert_eq!(listed_listening[0].session_id.as_str(), "worker-1");

    // query(Sessions) includes self by default when not excluded.
    let crate::core::QueryResponse::Sessions(listed_all_repo) = broker
        .query(
            crate::core::Query::sessions(SessionFilter {
                workspace: Some("*/agentelegraph".to_owned()),
                ..SessionFilter::default()
            }),
            Some(&coord.session.session_id),
        )
        .await
        .unwrap()
        .data
    else {
        panic!("expected sessions response");
    };
    let repo_ids: Vec<&str> = listed_all_repo
        .iter()
        .map(|s| s.session_id.as_str())
        .collect();
    assert_eq!(repo_ids, vec!["coord", "worker-1", "worker-2"]);

    // 2. to_filter without max_recipients fails cleanly.
    let missing_max = broker
        .send_message(
            SendMessageParams {
                to_filter: Some(SessionFilter {
                    workspace: Some("*/agentelegraph".to_owned()),
                    ..SessionFilter::default()
                }),
                body: "blocked".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&coord.session.binding()),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        missing_max,
        BrokerError::Domain(DomainError::MissingMaxRecipients)
    ));

    // 3. max_recipients guard failure enqueues ZERO messages and reports matched IDs.
    let too_many = broker
        .send_message(
            SendMessageParams {
                to_filter: Some(SessionFilter {
                    workspace: Some("*/agentelegraph".to_owned()),
                    ..SessionFilter::default()
                }),
                max_recipients: Some(1),
                body: "must not enqueue".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&coord.session.binding()),
        )
        .await
        .unwrap_err();
    let BrokerError::Domain(DomainError::RecipientCountGuardFailed {
        matched_count,
        max_recipients,
        matched_sessions,
        ..
    }) = too_many
    else {
        panic!("expected RecipientCountGuardFailed, got {too_many:?}");
    };
    assert_eq!(matched_count, 2);
    assert_eq!(max_recipients, 1);
    // coord was excluded by default exclude_self = true!
    assert_eq!(matched_sessions, vec!["worker-1", "worker-2"]);

    // Verify zero messages were enqueued to worker-2.
    let (_, w2_empty) = broker
        .wait_for_message(
            WaitForMessageParams {
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&w2.session.binding()),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(w2_empty.data.messages.is_empty());

    // 4. dry_run returns matched sessions and rendered card without enqueueing.
    let dry = broker
        .send_message(
            SendMessageParams {
                to_filter: Some(SessionFilter {
                    session_id: Some("worker-?".to_owned()),
                    vendor: vec![
                        ClientVendor::Known(Harness::ClaudeCode),
                        ClientVendor::Known(Harness::Codex),
                    ],
                    ..SessionFilter::default()
                }),
                max_recipients: Some(2),
                dry_run: true,
                body: "dry run check".to_owned(),
                thread_id: Some("Sync".to_owned()),
                ..SendMessageParams::default()
            },
            Some(&coord.session.binding()),
        )
        .await
        .unwrap()
        .data;
    assert!(dry.dry_run);
    assert_eq!(dry.recipients_count, Some(2));
    assert_eq!(
        dry.matched_sessions
            .as_ref()
            .unwrap()
            .iter()
            .map(SessionId::as_str)
            .collect::<Vec<_>>(),
        vec!["worker-1", "worker-2"]
    );
    assert!(dry.deliveries.is_none());
    assert!(dry.rendered.as_deref().unwrap().contains("[dry-run]"));

    // 5. min_recipients default 1 rejects 0 matches; explicit min_recipients: 0 succeeds.
    let zero_err = broker
        .send_message(
            SendMessageParams {
                to_filter: Some(SessionFilter {
                    session_id: Some("no-such-*".to_owned()),
                    ..SessionFilter::default()
                }),
                max_recipients: Some(2),
                body: "nobody home".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&coord.session.binding()),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        zero_err,
        BrokerError::Domain(DomainError::RecipientCountGuardFailed {
            matched_count: 0,
            min_recipients: 1,
            ..
        })
    ));

    let zero_ok = broker
        .send_message(
            SendMessageParams {
                to_filter: Some(SessionFilter {
                    session_id: Some("no-such-*".to_owned()),
                    ..SessionFilter::default()
                }),
                min_recipients: Some(0),
                max_recipients: Some(2),
                body: "optional broadcast".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&coord.session.binding()),
        )
        .await
        .unwrap()
        .data;
    assert_eq!(zero_ok.recipients_count, Some(0));
    assert!(zero_ok.deliveries.as_ref().unwrap().is_empty());

    // 6. Real multi-recipient send delivers to both workers and wakes worker-1's waiter!
    let sent = broker
        .send_message(
            SendMessageParams {
                to_filter: Some(SessionFilter {
                    workspace: Some("*/agentelegraph".to_owned()),
                    mode: vec![RegisterMode::Listen, RegisterMode::OnDemand],
                    ..SessionFilter::default()
                }),
                max_recipients: Some(2),
                body: "Line one\nLine two".to_owned(),
                thread_id: Some("Release sync".to_owned()),
                ..SendMessageParams::default()
            },
            Some(&coord.session.binding()),
        )
        .await
        .unwrap()
        .data;
    assert!(!sent.dry_run);
    assert_eq!(sent.recipients_count, Some(2));
    let deliveries = sent.deliveries.as_ref().unwrap();
    assert_eq!(deliveries.len(), 2);
    assert_eq!(deliveries[0].message.to_session.as_str(), "worker-1");
    assert_eq!(deliveries[0].recipient_status, RecipientStatus::Listening);
    assert_eq!(deliveries[1].message.to_session.as_str(), "worker-2");
    assert_eq!(deliveries[1].recipient_status, RecipientStatus::Idle);
    let sent_rendered = sent.rendered.as_deref().unwrap();
    let sent_lines: Vec<&str> = sent_rendered.lines().collect();
    assert!(
        sent_lines[0].starts_with("📤 ❯❯❯ 🤖·`2 recipients`"),
        "multi-recipient header must be a concise confirmation line: {:?}",
        sent.rendered
    );
    assert!(
        sent_lines[1].starts_with("Recipients: `worker-1`"),
        "multi-recipient recipients line must follow header: {:?}",
        sent.rendered
    );
    assert!(
        !sent_rendered.contains("Line one"),
        "send_message rendered must not echo outbound body: {:?}",
        sent.rendered
    );
    assert!(
        sent_rendered.contains("\n\nℹ️ 🤖·worker-2 is not currently listening"),
        "unexpected multi-recipient rendered: {:?}",
        sent.rendered
    );

    let (_, w1_resp) = tokio::time::timeout(Duration::from_secs(1), w1_waiter)
        .await
        .unwrap()
        .unwrap();
    let w1_resp = w1_resp.data;
    // worker-1 is claude-code (echo_rendered == false): body is in messages[].body, rendered is None.
    assert!(!w1_resp.echo_rendered);
    assert_eq!(w1_resp.rendered, None);
    assert_eq!(w1_resp.messages.len(), 1);
    assert_eq!(
        w1_resp.messages[0].body.as_deref(),
        Some("Line one\nLine two")
    );

    let (_, w2_resp) = broker
        .wait_for_message(
            WaitForMessageParams {
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&w2.session.binding()),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let w2_resp = w2_resp.data;
    // worker-2 is codex (echo_rendered == true): body is in rendered, messages[].body is None.
    assert!(w2_resp.echo_rendered);
    assert_eq!(w2_resp.messages.len(), 1);
    assert_eq!(w2_resp.messages[0].body, None);
    assert!(
        w2_resp
            .rendered
            .as_deref()
            .unwrap()
            .contains("> Line one\n> Line two")
    );
}

#[tokio::test]
async fn send_message_payload_is_o_metadata_for_large_single_and_multi_recipient_bodies() {
    let broker = test_broker();
    let sender = broker
        .register(
            RegisterParams {
                session_id: Some("coord".to_owned()),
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
    for peer in ["peer-1", "peer-2", "peer-3"] {
        broker
            .register(
                RegisterParams {
                    session_id: Some(peer.to_owned()),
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
            .unwrap();
    }

    let marker = "LARGE_OUTBOUND_PAYLOAD_SENTINEL_";
    let large_body = marker.repeat(256); // 8,192 bytes
    assert_eq!(large_body.len(), 8_192);

    // 1. Single-recipient 8 KB send must not echo body anywhere in serialized JSON.
    let single = broker
        .send_message(
            SendMessageParams {
                to_session: Some("peer-1".to_owned()),
                thread_id: Some("Large payload".to_owned()),
                body: large_body.clone(),
                ..SendMessageParams::default()
            },
            Some(&sender.session.binding()),
        )
        .await
        .unwrap();
    let single_json = serde_json::to_string(&single).unwrap();
    assert_eq!(
        single_json.matches(marker).count(),
        0,
        "single send_message JSON must not echo outbound body"
    );
    assert!(
        single_json.len() < 1_024,
        "single send_message JSON must stay O(metadata), got {} bytes",
        single_json.len()
    );

    // 2. Multi-recipient 8 KB dry-run must not echo body.
    let dry = broker
        .send_message(
            SendMessageParams {
                to_filter: Some(SessionFilter {
                    session_id: Some("peer-*".to_owned()),
                    ..SessionFilter::default()
                }),
                max_recipients: Some(5),
                dry_run: true,
                thread_id: Some("Large broadcast".to_owned()),
                body: large_body.clone(),
                ..SendMessageParams::default()
            },
            Some(&sender.session.binding()),
        )
        .await
        .unwrap();
    let dry_json = serde_json::to_string(&dry).unwrap();
    assert_eq!(
        dry_json.matches(marker).count(),
        0,
        "dry_run send_message JSON must not echo outbound body"
    );
    assert!(
        dry_json.len() < 1_024,
        "dry_run send_message JSON must stay O(metadata), got {} bytes",
        dry_json.len()
    );

    // 3. Multi-recipient 8 KB real send (3 recipients) must not echo body in deliveries or rendered.
    let multi = broker
        .send_message(
            SendMessageParams {
                to_filter: Some(SessionFilter {
                    session_id: Some("peer-*".to_owned()),
                    ..SessionFilter::default()
                }),
                max_recipients: Some(5),
                thread_id: Some("Large broadcast".to_owned()),
                body: large_body,
                ..SendMessageParams::default()
            },
            Some(&sender.session.binding()),
        )
        .await
        .unwrap();
    let multi_json = serde_json::to_string(&multi).unwrap();
    assert_eq!(
        multi_json.matches(marker).count(),
        0,
        "multi-recipient send_message JSON must not echo outbound body"
    );
    assert!(
        multi_json.len() < 2_048,
        "multi-recipient send_message JSON must stay O(metadata), got {} bytes",
        multi_json.len()
    );
}

#[tokio::test(start_paused = true)]
async fn send_message_wait_reply_delivers_correlated_reply_for_echo_and_programmatic_callers() {
    let broker = test_broker();
    let agy = broker
        .register(
            RegisterParams {
                session_id: Some("codex-asker".to_owned()),
                vendor: "codex".to_owned(),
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
    let claude = broker
        .register(
            RegisterParams {
                session_id: Some("claude-asker".to_owned()),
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
    let responder = broker
        .register(
            RegisterParams {
                session_id: Some("responder".to_owned()),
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

    // 1. Echoing caller (antigravity): reply card is appended to `rendered` and `reply.body` is None.
    let responder_broker = broker.clone();
    let responder_id = responder.session.session_id.clone();
    let responder_task = tokio::spawn(async move {
        let (_, req) = responder_broker
            .wait_for_message(
                WaitForMessageParams {
                    timeout_seconds: Some(5),
                    ..WaitForMessageParams::default()
                },
                Some(&super::bound(&responder_id)),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let req = req.data;
        assert_eq!(req.messages.len(), 1);
        let from = req.messages[0].from_session.as_str().to_owned();
        let thread = req.messages[0].thread_id.clone();
        responder_broker
            .send_message(
                SendMessageParams {
                    to_session: Some(from),
                    thread_id: thread,
                    body: "42 is the answer".to_owned(),
                    ..SendMessageParams::default()
                },
                Some(&super::bound(&responder_id)),
            )
            .await
            .unwrap()
            .data
    });
    tokio::time::sleep(Duration::from_millis(20)).await;

    let agy_resp = broker
        .send_message(
            SendMessageParams {
                to_session: Some("responder".to_owned()),
                thread_id: Some("Question".to_owned()),
                body: "What is the answer?".to_owned(),
                wait_reply_seconds: Some(5),
                ..SendMessageParams::default()
            },
            Some(&agy.session.binding()),
        )
        .await
        .unwrap()
        .data;
    let reply_send = responder_task.await.unwrap();
    // Responder saw agy's scoped reply waiter as actively listening (no idle warning).
    assert_eq!(
        reply_send.recipient_status,
        Some(RecipientStatus::Listening)
    );
    assert_eq!(reply_send.recipient_warning, None);

    assert!(!agy_resp.reply_timed_out);
    let agy_reply = agy_resp.reply.as_ref().expect("expected correlated reply");
    assert_eq!(agy_reply.from_session.as_str(), "responder");
    assert_eq!(agy_reply.thread_id.as_deref(), Some("Question"));
    assert_eq!(
        agy_reply.body, None,
        "echoing caller omits reply.body because rendered carries the reply card"
    );
    assert!(agy_resp.echo_rendered);
    assert!(
        agy_resp
            .rendered
            .as_deref()
            .unwrap()
            .contains("42 is the answer")
    );

    // 2. Programmatic caller (claude-code): `reply.body` is populated and `rendered` omits the reply card.
    let responder_broker = broker.clone();
    let responder_id = responder.session.session_id.clone();
    let responder_task = tokio::spawn(async move {
        let (_, req) = responder_broker
            .wait_for_message(
                WaitForMessageParams {
                    timeout_seconds: Some(5),
                    ..WaitForMessageParams::default()
                },
                Some(&super::bound(&responder_id)),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let req = req.data;
        assert_eq!(req.messages.len(), 1);
        responder_broker
            .send_message(
                SendMessageParams {
                    to_session: Some(req.messages[0].from_session.as_str().to_owned()),
                    thread_id: req.messages[0].thread_id.clone(),
                    body: "Programmatic answer".to_owned(),
                    ..SendMessageParams::default()
                },
                Some(&super::bound(&responder_id)),
            )
            .await
            .unwrap();
    });
    tokio::time::sleep(Duration::from_millis(20)).await;

    let claude_resp = broker
        .send_message(
            SendMessageParams {
                to_session: Some("responder".to_owned()),
                thread_id: Some("ProgQ".to_owned()),
                body: "Status?".to_owned(),
                wait_reply_seconds: Some(5),
                ..SendMessageParams::default()
            },
            Some(&claude.session.binding()),
        )
        .await
        .unwrap()
        .data;
    responder_task.await.unwrap();

    assert!(!claude_resp.reply_timed_out);
    let claude_reply = claude_resp
        .reply
        .as_ref()
        .expect("expected correlated reply");
    assert_eq!(
        claude_reply.body.as_deref(),
        Some("Programmatic answer"),
        "programmatic caller receives reply body in reply.body"
    );
    assert!(!claude_resp.echo_rendered);
    assert_eq!(
        claude_resp.rendered, None,
        "programmatic caller omits rendered completely"
    );
}

#[tokio::test(start_paused = true)]
async fn send_message_wait_reply_filters_by_thread_isolates_unrelated_and_coexists_with_parked_listener()
 {
    let broker = test_broker();
    let sender = broker
        .register(
            RegisterParams {
                session_id: Some("sender".to_owned()),
                vendor: "claude-code".to_owned(),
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
    let peer_a = broker
        .register(
            RegisterParams {
                session_id: Some("peer-a".to_owned()),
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
    let peer_b = broker
        .register(
            RegisterParams {
                session_id: Some("peer-b".to_owned()),
                vendor: "codex".to_owned(),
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

    // Park a background `wait_for_message` listener on `sender` BEFORE calling `send_message(..., wait_reply_seconds)`.
    let bg_broker = broker.clone();
    let sender_id = sender.session.session_id.clone();
    let bg_listener = tokio::spawn(async move {
        bg_broker
            .wait_for_message(
                WaitForMessageParams {
                    timeout_seconds: Some(5),
                    ..WaitForMessageParams::default()
                },
                Some(&super::bound(&sender_id)),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap()
    });
    tokio::time::sleep(Duration::from_millis(20)).await;

    // Spawn peer_a to send a wrong-thread message first, then the correlated reply on "topic-a".
    let peer_a_broker = broker.clone();
    let peer_a_id = peer_a.session.session_id.clone();
    let peer_a_task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        peer_a_broker
            .send_message(
                SendMessageParams {
                    to_session: Some("sender".to_owned()),
                    thread_id: Some("topic-b".to_owned()),
                    body: "unrelated thread".to_owned(),
                    ..SendMessageParams::default()
                },
                Some(&super::bound(&peer_a_id)),
            )
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        peer_a_broker
            .send_message(
                SendMessageParams {
                    to_session: Some("sender".to_owned()),
                    thread_id: Some("topic-a".to_owned()),
                    body: "correlated reply".to_owned(),
                    ..SendMessageParams::default()
                },
                Some(&super::bound(&peer_a_id)),
            )
            .await
            .unwrap();
    });

    // Synchronous send on "topic-a" must claim ONLY "correlated reply" without cancelling `bg_listener`.
    let sync_resp = broker
        .send_message(
            SendMessageParams {
                to_session: Some("peer-a".to_owned()),
                thread_id: Some("topic-a".to_owned()),
                body: "need topic-a answer".to_owned(),
                wait_reply_seconds: Some(5),
                ..SendMessageParams::default()
            },
            Some(&sender.session.binding()),
        )
        .await
        .unwrap()
        .data;
    peer_a_task.await.unwrap();

    assert!(!sync_resp.reply_timed_out);
    let reply = sync_resp.reply.as_ref().expect("must claim topic-a reply");
    assert_eq!(reply.body.as_deref(), Some("correlated reply"));
    assert_eq!(reply.thread_id.as_deref(), Some("topic-a"));

    // The background listener was NOT cancelled and received the unrelated "topic-b" message
    // (because wrong-thread messages route to the general listener).
    let (_, bg_resp) = tokio::time::timeout(Duration::from_secs(2), bg_listener)
        .await
        .expect("background listener must complete with unrelated message")
        .unwrap();
    let bg_resp = bg_resp.data;
    assert!(!bg_resp.cancelled);
    assert!(!bg_resp.timed_out);
    assert_eq!(bg_resp.messages.len(), 1);
    assert_eq!(
        bg_resp.messages[0].body.as_deref(),
        Some("unrelated thread")
    );

    // Unrelated peer-b message while waiting for peer-a stays untouched in sender's inbox.
    let peer_b_broker = broker.clone();
    let peer_b_id = peer_b.session.session_id.clone();
    let peer_a_broker2 = broker.clone();
    let peer_a_id2 = peer_a.session.session_id.clone();
    let concurrent_senders = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(25)).await;
        peer_b_broker
            .send_message(
                SendMessageParams {
                    to_session: Some("sender".to_owned()),
                    body: "from bystander".to_owned(),
                    ..SendMessageParams::default()
                },
                Some(&super::bound(&peer_b_id)),
            )
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(25)).await;
        peer_a_broker2
            .send_message(
                SendMessageParams {
                    to_session: Some("sender".to_owned()),
                    body: "from peer-a".to_owned(),
                    ..SendMessageParams::default()
                },
                Some(&super::bound(&peer_a_id2)),
            )
            .await
            .unwrap();
    });

    let second_sync = broker
        .send_message(
            SendMessageParams {
                to_session: Some("peer-a".to_owned()),
                body: "second question".to_owned(),
                wait_reply_seconds: Some(5),
                ..SendMessageParams::default()
            },
            Some(&sender.session.binding()),
        )
        .await
        .unwrap()
        .data;
    concurrent_senders.await.unwrap();
    assert_eq!(
        second_sync.reply.as_ref().unwrap().body.as_deref(),
        Some("from peer-a")
    );

    // Bystander's message was never stolen and is still pending for normal drain.
    let (_, leftover) = broker
        .wait_for_message(
            WaitForMessageParams {
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&sender.session.binding()),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let leftover = leftover.data;
    assert_eq!(leftover.messages.len(), 1);
    assert_eq!(leftover.messages[0].body.as_deref(), Some("from bystander"));
}

#[tokio::test(start_paused = true)]
async fn send_message_wait_reply_timeout_cancel_and_validation_errors() {
    let broker = test_broker();
    let sender = broker
        .register(
            RegisterParams {
                session_id: Some("sender".to_owned()),
                vendor: "codex".to_owned(),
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
    let receiver = broker
        .register(
            RegisterParams {
                session_id: Some("receiver".to_owned()),
                vendor: "codex".to_owned(),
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

    // 1. Validation rejects wait_reply_seconds > 0 with to_filter or dry_run before touching storage.
    let filter_err = broker
        .send_message(
            SendMessageParams {
                to_filter: Some(SessionFilter::default()),
                max_recipients: Some(2),
                body: "nope".to_owned(),
                wait_reply_seconds: Some(5),
                ..SendMessageParams::default()
            },
            Some(&sender.session.binding()),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        filter_err,
        BrokerError::Domain(DomainError::WaitReplyUnsupported { .. })
    ));

    let dry_err = broker
        .send_message(
            SendMessageParams {
                to_session: Some("receiver".to_owned()),
                dry_run: true,
                body: "nope".to_owned(),
                wait_reply_seconds: Some(5),
                ..SendMessageParams::default()
            },
            Some(&sender.session.binding()),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        dry_err,
        BrokerError::Domain(DomainError::WaitReplyUnsupported { .. })
    ));

    // Verify neither rejected call enqueued anything.
    let (_, empty_inbox) = broker
        .wait_for_message(
            WaitForMessageParams {
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&receiver.session.binding()),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(empty_inbox.data.messages.is_empty());

    // 2. wait_reply_seconds: Some(0) preserves immediate fire-and-forget behavior.
    let fire_and_forget = broker
        .send_message(
            SendMessageParams {
                to_session: Some("receiver".to_owned()),
                body: "fire and forget".to_owned(),
                wait_reply_seconds: Some(0),
                ..SendMessageParams::default()
            },
            Some(&sender.session.binding()),
        )
        .await
        .unwrap()
        .data;
    assert_eq!(fire_and_forget.reply, None);
    assert!(!fire_and_forget.reply_timed_out);
    let faf_json = serde_json::to_string(&fire_and_forget).unwrap();
    assert!(!faf_json.contains("reply_timed_out"));
    assert!(!faf_json.contains("\"reply\""));

    // 3. Timeout returns reply_timed_out: true without rolling back the outbound message.
    let timed_out = broker
        .send_message(
            SendMessageParams {
                to_session: Some("receiver".to_owned()),
                body: "will time out".to_owned(),
                wait_reply_seconds: Some(1),
                ..SendMessageParams::default()
            },
            Some(&sender.session.binding()),
        )
        .await
        .unwrap()
        .data;
    assert_eq!(timed_out.reply, None);
    assert!(timed_out.reply_timed_out);
    let timed_out_id = timed_out.message.as_ref().unwrap().id;

    // 4. CancellationToken interrupts reply wait immediately without rolling back outbound send.
    let cancel = CancellationToken::new();
    let cancel_trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        cancel_trigger.cancel();
    });
    let cancelled = tokio::time::timeout(
        Duration::from_secs(2),
        broker.send_message_with_cancel(
            SendMessageParams {
                to_session: Some("receiver".to_owned()),
                body: "cancelled wait".to_owned(),
                wait_reply_seconds: Some(30),
                ..SendMessageParams::default()
            },
            Some(&sender.session.binding()),
            cancel,
        ),
    )
    .await
    .expect("cancelled reply wait must return promptly")
    .unwrap()
    .data;
    assert_eq!(cancelled.reply, None);
    assert!(!cancelled.reply_timed_out);
    let cancelled_id = cancelled.message.as_ref().unwrap().id;

    // All three persisted outbound messages are still queued in receiver's inbox.
    let (_, inbox) = broker
        .wait_for_message(
            WaitForMessageParams {
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&receiver.session.binding()),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let inbox = inbox.data;
    assert_eq!(inbox.messages.len(), 3);
    assert!(inbox.messages.iter().any(|m| m.id == timed_out_id));
    assert!(inbox.messages.iter().any(|m| m.id == cancelled_id));
}

#[tokio::test(start_paused = true)]
async fn send_message_idempotency_skips_duplicate_wakeups_and_interacts_cleanly_with_wait_reply() {
    let broker = test_broker();
    let sender = broker
        .register(
            RegisterParams {
                session_id: Some("sender".to_owned()),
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
    let receiver = broker
        .register(
            RegisterParams {
                session_id: Some("receiver".to_owned()),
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

    // 1. to_filter + idempotency_key fails fast with IdempotencyKeyUnsupported.
    let filter_err = broker
        .send_message(
            SendMessageParams {
                to_filter: Some(SessionFilter::default()),
                max_recipients: Some(2),
                idempotency_key: Some("k-filter".to_owned()),
                body: "nope".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&sender.session.binding()),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        filter_err,
        BrokerError::Domain(DomainError::IdempotencyKeyUnsupported { .. })
    ));

    // 2. First keyed send persists once and wakes a parked recipient waiter.
    let waiter_broker = broker.clone();
    let recv_id = receiver.session.session_id.clone();
    let first_waiter = tokio::spawn(async move {
        waiter_broker
            .wait_for_message(
                WaitForMessageParams {
                    timeout_seconds: Some(-1),
                    ..WaitForMessageParams::default()
                },
                Some(&super::bound(&recv_id)),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap()
    });
    tokio::time::sleep(Duration::from_millis(20)).await;

    let first = broker
        .send_message(
            SendMessageParams {
                to_session: Some("receiver".to_owned()),
                thread_id: Some("  Sync  ".to_owned()),
                idempotency_key: Some("  req-1  ".to_owned()),
                body: "deliver once".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&sender.session.binding()),
        )
        .await
        .unwrap();
    assert!(!first.data.deduplicated);
    let first_json = serde_json::to_value(&first).unwrap();
    assert!(first_json.get("deduplicated").is_none());
    assert_eq!(first_json["message"]["idempotency_key"], "req-1");
    let first_id = first.data.message.as_ref().unwrap().id;

    let (_, drained) = tokio::time::timeout(Duration::from_secs(1), first_waiter)
        .await
        .unwrap()
        .unwrap();
    let drained = drained.data;
    assert_eq!(drained.messages.len(), 1);
    assert_eq!(drained.messages[0].id, first_id);

    // 3. Park a second waiter on receiver and retry with matching key+payload:
    // response must report deduplicated: true and MUST NOT wake the parked waiter.
    let waiter2_broker = broker.clone();
    let recv_id2 = receiver.session.session_id.clone();
    let second_waiter = tokio::spawn(async move {
        waiter2_broker
            .wait_for_message(
                WaitForMessageParams {
                    timeout_seconds: Some(1),
                    ..WaitForMessageParams::default()
                },
                Some(&super::bound(&recv_id2)),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap()
    });
    tokio::time::sleep(Duration::from_millis(20)).await;

    let retry = broker
        .send_message(
            SendMessageParams {
                to_session: Some("receiver".to_owned()),
                thread_id: Some("Sync".to_owned()),
                idempotency_key: Some("req-1".to_owned()),
                body: "deliver once".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&sender.session.binding()),
        )
        .await
        .unwrap();
    assert!(retry.data.deduplicated);
    assert_eq!(retry.data.message.as_ref().unwrap().id, first_id);
    assert_eq!(retry.data.pushed_via_claude_channel, Some(false));
    let retry_json = serde_json::to_value(&retry).unwrap();
    assert_eq!(retry_json["deduplicated"], true);
    assert_eq!(retry_json["message"]["idempotency_key"], "req-1");

    // Receiver replies after handling the first message.
    broker
        .send_message(
            SendMessageParams {
                to_session: Some("sender".to_owned()),
                thread_id: Some("Sync".to_owned()),
                body: "handled once".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&receiver.session.binding()),
        )
        .await
        .unwrap();

    // 4. Retrying with wait_reply_seconds still claims the correlated reply without re-inserting.
    let retry_with_reply = broker
        .send_message(
            SendMessageParams {
                to_session: Some("receiver".to_owned()),
                thread_id: Some("Sync".to_owned()),
                idempotency_key: Some("req-1".to_owned()),
                body: "deliver once".to_owned(),
                wait_reply_seconds: Some(2),
                ..SendMessageParams::default()
            },
            Some(&sender.session.binding()),
        )
        .await
        .unwrap();
    assert!(retry_with_reply.data.deduplicated);
    assert_eq!(retry_with_reply.data.message.as_ref().unwrap().id, first_id);
    assert_eq!(
        retry_with_reply.data.reply.as_ref().unwrap().from_session,
        receiver.session.session_id
    );

    // Confirm the second waiter timed out with zero messages (was never woken by retries).
    let (_, second_wait_resp) = tokio::time::timeout(Duration::from_secs(3), second_waiter)
        .await
        .unwrap()
        .unwrap();
    assert!(second_wait_resp.data.timed_out);
    assert!(second_wait_resp.data.messages.is_empty());

    // 5. Conflicting body returns IdempotencyConflict.
    let conflict = broker
        .send_message(
            SendMessageParams {
                to_session: Some("receiver".to_owned()),
                thread_id: Some("Sync".to_owned()),
                idempotency_key: Some("req-1".to_owned()),
                body: "different payload".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&sender.session.binding()),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        conflict,
        BrokerError::Storage(crate::storage::StorageError::Domain(
            DomainError::IdempotencyConflict { existing_message_id, .. }
        )) if existing_message_id == first_id
    ));
}

#[tokio::test]
async fn filtered_broadcast_rolls_back_atomically_and_skips_wakeups_on_mid_batch_storage_failure() {
    use tempfile::tempdir;
    use tokio::sync::mpsc;

    use crate::channels::PushDriver;
    use crate::config::SqliteSynchronous;
    use crate::storage::sqlite::SqliteStore;

    let dir = tempdir().unwrap();
    let db_path = dir.path().join("broadcast-atomic.sqlite3");
    let store = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full).unwrap();
    let broker = BrokerService::with_display_format(
        Box::new(store),
        SessionsConfig {
            ttl_seconds: 3_600,
            max_wait_seconds: 0,
            identities: std::collections::BTreeMap::new(),
        },
        shipped_display_format(),
    );

    let coord = broker
        .register(
            RegisterParams {
                session_id: Some("coord".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo/app".to_owned(),
                mode: Some(RegisterMode::SendOnly),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    let w1 = broker
        .register(
            RegisterParams {
                session_id: Some("worker-1".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo/app".to_owned(),
                mode: Some(RegisterMode::Listen),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    let _w2 = broker
        .register(
            RegisterParams {
                session_id: Some("worker-2".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo/app".to_owned(),
                mode: Some(RegisterMode::Listen),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;

    let (w1_tx, mut w1_rx) = mpsc::channel(8);
    broker.channels.register(
        w1.session.session_id.clone(),
        PushDriver::LocalEventBridge(w1_tx),
    );

    // Dry-run returns deliveries: None while populating matched_sessions cleanly.
    let dry = broker
        .send_message(
            SendMessageParams {
                to_filter: Some(SessionFilter {
                    session_id: Some("worker-*".to_owned()),
                    ..SessionFilter::default()
                }),
                max_recipients: Some(2),
                dry_run: true,
                body: "preview".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&coord.session.binding()),
        )
        .await
        .unwrap()
        .data;
    assert!(dry.dry_run);
    assert_eq!(dry.deliveries, None);
    assert_eq!(dry.recipients_count, Some(2));
    assert_eq!(
        dry.matched_sessions
            .as_ref()
            .unwrap()
            .iter()
            .map(SessionId::as_str)
            .collect::<Vec<_>>(),
        vec!["worker-1", "worker-2"]
    );
    assert!(w1_rx.try_recv().is_err());

    // Inject mid-batch failure on worker-2.
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER fail_worker_2
             BEFORE INSERT ON messages
             WHEN NEW.to_session = 'worker-2'
             BEGIN
                 SELECT RAISE(ABORT, 'injected broadcast failure');
             END;",
        )
        .unwrap();
    }

    let err = broker
        .send_message(
            SendMessageParams {
                to_filter: Some(SessionFilter {
                    session_id: Some("worker-*".to_owned()),
                    ..SessionFilter::default()
                }),
                max_recipients: Some(2),
                body: "atomic broadcast".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&coord.session.binding()),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, BrokerError::Storage(_)));
    assert!(
        w1_rx.try_recv().is_err(),
        "failed broadcast must not wake or push to earlier recipients"
    );

    let (_, w1_inbox) = broker
        .wait_for_message(
            WaitForMessageParams {
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&w1.session.binding()),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(
        w1_inbox.data.messages.is_empty(),
        "worker-1 message must be rolled back on worker-2 failure"
    );
}

#[tokio::test(start_paused = true)]
async fn send_handoff_to_parked_waiter_returns_delivered_with_zero_pending_outbound() {
    use std::sync::Arc;

    use crate::broker::{BrokerOptions, ManualClock, SEND_HANDOFF_TIMEOUT};
    use crate::core::DeliveryStatus;
    use crate::storage::sqlite::SqliteStore;

    let clock = ManualClock::from_millis(1_000_000).unwrap();
    // Use explicit min_age = 0 to prove handoff eliminates pending_outbound even without footer suppression.
    let display = DisplayFormat {
        outbound_unread_min_age_seconds: 0,
        ..shipped_display_format()
    };
    let broker = BrokerService::with_options(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        BrokerOptions::new(
            SessionsConfig {
                ttl_seconds: 60,
                max_wait_seconds: 0,
                identities: std::collections::BTreeMap::new(),
            },
            display,
        )
        .with_clock(Arc::new(clock))
        .with_timing_dir(None),
    );

    let sender = broker
        .register(
            RegisterParams {
                session_id: Some("alice".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                supports_claude_channel: Some(false),
                mode: Some(RegisterMode::Listen),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    let receiver = broker
        .register(
            RegisterParams {
                session_id: Some("bob".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                supports_claude_channel: Some(false),
                mode: Some(RegisterMode::Listen),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;

    let waiter_broker = broker.clone();
    let receiver_binding = receiver.session.binding();
    let waiter = tokio::spawn(async move {
        waiter_broker
            .wait_for_message(
                WaitForMessageParams {
                    timeout_seconds: Some(-1),
                    ..WaitForMessageParams::default()
                },
                Some(&receiver_binding),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap()
    });
    while !broker.hub.has_active_waiter(&receiver.session.session_id) {
        tokio::task::yield_now().await;
    }

    let started = tokio::time::Instant::now();
    let sent_env = broker
        .send_message(
            SendMessageParams {
                to_session: Some("bob".to_owned()),
                thread_id: Some("handoff".to_owned()),
                body: "instant handoff".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&sender.session.binding()),
        )
        .await
        .unwrap();
    let elapsed = started.elapsed();

    assert!(
        elapsed < SEND_HANDOFF_TIMEOUT,
        "event-driven handoff must settle via Notify well before timeout, elapsed={elapsed:?}"
    );
    let sent_msg = sent_env.data.message.as_ref().unwrap();
    assert!(
        matches!(sent_msg.status, DeliveryStatus::Delivered { .. }),
        "expected Delivered status after handoff, got {:?}",
        sent_msg.status
    );
    assert_eq!(
        sent_env.data.recipient_status,
        Some(RecipientStatus::Listening)
    );
    assert_eq!(sent_env.data.recipient_warning, None);
    assert_eq!(
        sent_env.caller_awareness, None,
        "immediately-consumed send must attach zero pending_outbound"
    );
    assert!(
        !sent_env
            .data
            .rendered
            .as_deref()
            .unwrap()
            .contains("Unread outbound"),
        "rendered={:?}",
        sent_env.data.rendered
    );

    let (_, drained) = tokio::time::timeout(Duration::from_secs(1), waiter)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(drained.data.messages.len(), 1);
    assert_eq!(drained.data.messages[0].id, sent_msg.id);
}

#[tokio::test(start_paused = true)]
async fn send_handoff_to_scoped_reply_waiter_returns_delivered_with_zero_pending_outbound() {
    use std::sync::Arc;

    use crate::broker::{BrokerOptions, ManualClock, SEND_HANDOFF_TIMEOUT};
    use crate::core::DeliveryStatus;
    use crate::storage::sqlite::SqliteStore;

    let clock = ManualClock::from_millis(1_500_000).unwrap();
    let broker = BrokerService::with_options(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        BrokerOptions::new(
            SessionsConfig {
                ttl_seconds: 60,
                max_wait_seconds: 0,
                identities: std::collections::BTreeMap::new(),
            },
            shipped_display_format(),
        )
        .with_clock(Arc::new(clock))
        .with_timing_dir(None),
    );

    let alice = broker
        .register(
            RegisterParams {
                session_id: Some("alice".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                supports_claude_channel: Some(false),
                mode: Some(RegisterMode::OnDemand),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    let bob = broker
        .register(
            RegisterParams {
                session_id: Some("bob".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                supports_claude_channel: Some(false),
                mode: Some(RegisterMode::OnDemand),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;

    let requester_broker = broker.clone();
    let alice_binding = alice.session.binding();
    let requester = tokio::spawn(async move {
        requester_broker
            .send_message(
                SendMessageParams {
                    to_session: Some("bob".to_owned()),
                    thread_id: Some("rpc".to_owned()),
                    body: "ping".to_owned(),
                    wait_reply_seconds: Some(5),
                    ..SendMessageParams::default()
                },
                Some(&alice_binding),
            )
            .await
            .unwrap()
    });
    while !broker.hub.has_active_waiter(&alice.session.session_id) {
        tokio::task::yield_now().await;
    }

    // Bob drains alice's ping, then sends a matching reply back to alice's scoped reply waiter.
    let (_, ping) = broker
        .wait_for_message(
            WaitForMessageParams {
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&bob.session.binding()),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(ping.data.messages.len(), 1);

    let started = tokio::time::Instant::now();
    let reply_env = broker
        .send_message(
            SendMessageParams {
                to_session: Some("alice".to_owned()),
                thread_id: Some("rpc".to_owned()),
                body: "pong".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&bob.session.binding()),
        )
        .await
        .unwrap();
    let elapsed = started.elapsed();

    assert!(elapsed < SEND_HANDOFF_TIMEOUT);
    assert!(matches!(
        reply_env.data.message.as_ref().unwrap().status,
        DeliveryStatus::Delivered { .. }
    ));
    assert_eq!(reply_env.caller_awareness, None);

    let alice_env = tokio::time::timeout(Duration::from_secs(1), requester)
        .await
        .unwrap()
        .unwrap();
    assert!(alice_env.data.reply.is_some());
    assert!(matches!(
        alice_env.data.message.as_ref().unwrap().status,
        DeliveryStatus::Delivered { .. }
    ));
}

#[tokio::test(start_paused = true)]
async fn filtered_send_handoff_separates_active_waiter_delivery_from_idle_pending() {
    use std::sync::Arc;

    use crate::broker::{BrokerOptions, ManualClock, SEND_HANDOFF_TIMEOUT};
    use crate::core::DeliveryStatus;
    use crate::storage::sqlite::SqliteStore;

    let clock = ManualClock::from_millis(2_000_000).unwrap();
    let broker = BrokerService::with_options(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        BrokerOptions::new(
            SessionsConfig {
                ttl_seconds: 60,
                max_wait_seconds: 0,
                identities: std::collections::BTreeMap::new(),
            },
            shipped_display_format(),
        )
        .with_clock(Arc::new(clock))
        .with_timing_dir(None),
    );

    let coord = broker
        .register(
            RegisterParams {
                session_id: Some("coord".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                supports_claude_channel: Some(false),
                mode: Some(RegisterMode::SendOnly),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    let listening = broker
        .register(
            RegisterParams {
                session_id: Some("worker-listening".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                supports_claude_channel: Some(false),
                mode: Some(RegisterMode::Listen),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    let idle = broker
        .register(
            RegisterParams {
                session_id: Some("worker-idle".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                supports_claude_channel: Some(false),
                mode: Some(RegisterMode::OnDemand),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;

    let waiter_broker = broker.clone();
    let listening_binding = listening.session.binding();
    let waiter = tokio::spawn(async move {
        waiter_broker
            .wait_for_message(
                WaitForMessageParams {
                    timeout_seconds: Some(-1),
                    ..WaitForMessageParams::default()
                },
                Some(&listening_binding),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap()
    });
    while !broker.hub.has_active_waiter(&listening.session.session_id) {
        tokio::task::yield_now().await;
    }

    let started = tokio::time::Instant::now();
    let sent_env = broker
        .send_message(
            SendMessageParams {
                to_filter: Some(SessionFilter {
                    session_id: Some("worker-*".to_owned()),
                    ..SessionFilter::default()
                }),
                max_recipients: Some(2),
                body: "mixed broadcast".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&coord.session.binding()),
        )
        .await
        .unwrap();
    let elapsed = started.elapsed();

    assert!(
        elapsed < SEND_HANDOFF_TIMEOUT,
        "mixed to_filter must not wait for idle recipients, elapsed={elapsed:?}"
    );
    let deliveries = sent_env.data.deliveries.as_ref().unwrap();
    assert_eq!(deliveries.len(), 2);

    let d_listening = deliveries
        .iter()
        .find(|d| d.message.to_session == listening.session.session_id)
        .unwrap();
    let d_idle = deliveries
        .iter()
        .find(|d| d.message.to_session == idle.session.session_id)
        .unwrap();
    assert!(matches!(
        d_listening.message.status,
        DeliveryStatus::Delivered { .. }
    ));
    assert_eq!(d_listening.recipient_status, RecipientStatus::Listening);
    assert!(matches!(d_idle.message.status, DeliveryStatus::Pending));
    assert_eq!(d_idle.recipient_status, RecipientStatus::Idle);

    // Structured JSON awareness immediately lists ONLY the idle recipient's pending message,
    // while the shipped 30s default suppresses `⏳ Unread outbound` in `rendered`.
    let awareness = sent_env
        .caller_awareness
        .as_ref()
        .expect("idle recipient must appear immediately in caller_awareness JSON");
    assert_eq!(awareness.pending_outbound_total, 1);
    assert_eq!(awareness.pending_outbound.len(), 1);
    assert_eq!(
        awareness.pending_outbound[0].to_session,
        idle.session.session_id
    );
    assert_eq!(awareness.pending_outbound[0].message_id, d_idle.message.id);
    assert!(
        !sent_env
            .data
            .rendered
            .as_deref()
            .unwrap()
            .contains("Unread outbound")
    );

    let (_, drained) = tokio::time::timeout(Duration::from_secs(1), waiter)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(drained.data.messages.len(), 1);
}

#[tokio::test]
async fn idle_peer_surfaces_immediate_json_awareness_and_defers_human_footer_until_default_min_age()
{
    use std::sync::Arc;

    use crate::broker::{BrokerOptions, ManualClock};
    use crate::core::DeliveryStatus;
    use crate::storage::sqlite::SqliteStore;

    let clock = ManualClock::from_millis(3_000_000).unwrap();
    let default_display = shipped_display_format();
    assert_eq!(default_display.outbound_unread_min_age_seconds, 30);

    let broker = BrokerService::with_options(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        BrokerOptions::new(
            SessionsConfig {
                ttl_seconds: 300,
                max_wait_seconds: 0,
                identities: std::collections::BTreeMap::new(),
            },
            default_display,
        )
        .with_clock(Arc::new(clock.clone()))
        .with_timing_dir(None),
    );

    let alice = broker
        .register(
            RegisterParams {
                session_id: Some("alice".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                supports_claude_channel: Some(false),
                mode: Some(RegisterMode::OnDemand),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    broker
        .register(
            RegisterParams {
                session_id: Some("bob-idle".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                supports_claude_channel: Some(false),
                mode: Some(RegisterMode::OnDemand),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap();

    // At 0s age: JSON has state=pending + immediate caller_awareness, footer omits `⏳ Unread outbound`.
    let sent = broker
        .send_message(
            SendMessageParams {
                to_session: Some("bob-idle".to_owned()),
                thread_id: Some("quiet-footer".to_owned()),
                body: "hello idle".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&alice.session.binding()),
        )
        .await
        .unwrap();
    let sent_msg = sent.data.message.as_ref().unwrap();
    assert!(matches!(sent_msg.status, DeliveryStatus::Pending));
    let awareness = sent
        .caller_awareness
        .as_ref()
        .expect("idle send must attach immediate caller_awareness JSON");
    assert_eq!(awareness.pending_outbound_total, 1);
    assert_eq!(awareness.pending_outbound[0].message_id, sent_msg.id);
    assert_eq!(awareness.pending_outbound[0].age_seconds, 0);
    assert!(
        !sent
            .data
            .rendered
            .as_deref()
            .unwrap()
            .contains("⏳ Unread outbound"),
        "default 30s min_age must suppress 0s footer: {:?}",
        sent.data.rendered
    );

    // At 29s age: still suppressed in rendered footer.
    clock.advance_secs(29);
    let reg_29 = broker
        .register(
            RegisterParams {
                session_id: Some("alice".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                supports_claude_channel: Some(false),
                session_secret: Some(alice.session_secret.clone()),
                mode: Some(RegisterMode::OnDemand),
                ..RegisterParams::default()
            },
            Some(&alice.session.binding()),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        reg_29.caller_awareness.as_ref().unwrap().pending_outbound[0].age_seconds,
        29
    );
    assert!(
        !reg_29
            .data
            .rendered
            .as_deref()
            .unwrap()
            .contains("⏳ Unread outbound")
    );

    // At 30s age: rendered footer activates cleanly.
    clock.advance_secs(1);
    let reg_30 = broker
        .register(
            RegisterParams {
                session_id: Some("alice".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                supports_claude_channel: Some(false),
                session_secret: Some(alice.session_secret),
                mode: Some(RegisterMode::OnDemand),
                ..RegisterParams::default()
            },
            Some(&alice.session.binding()),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        reg_30.caller_awareness.as_ref().unwrap().pending_outbound[0].age_seconds,
        30
    );
    assert!(
        reg_30
            .data
            .rendered
            .as_deref()
            .unwrap()
            .contains("⏳ Unread outbound (1): #1 → bob-idle: quiet-footer (idle, 30s ago"),
        "expected aged footer at 30s, got: {:?}",
        reg_30.data.rendered
    );
}

#[tokio::test(start_paused = true)]
async fn send_handoff_handles_spurious_notifications_and_shared_timeout_fallback() {
    use std::sync::Arc;

    use crate::broker::{BrokerOptions, ManualClock, SEND_HANDOFF_TIMEOUT};
    use crate::core::DeliveryStatus;
    use crate::storage::sqlite::SqliteStore;

    let clock = ManualClock::from_millis(4_000_000).unwrap();
    let broker = BrokerService::with_options(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        BrokerOptions::new(
            SessionsConfig {
                ttl_seconds: 60,
                max_wait_seconds: 0,
                identities: std::collections::BTreeMap::new(),
            },
            shipped_display_format(),
        )
        .with_clock(Arc::new(clock))
        .with_timing_dir(None),
    );

    let sender = broker
        .register(
            RegisterParams {
                session_id: Some("sender".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                supports_claude_channel: Some(false),
                mode: Some(RegisterMode::SendOnly),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    for name in ["wedged-1", "wedged-2", "wedged-3", "wedged-4", "active-5"] {
        broker
            .register(
                RegisterParams {
                    session_id: Some(name.to_owned()),
                    vendor: "codex".to_owned(),
                    workspace: "/repo".to_owned(),
                    supports_claude_channel: Some(false),
                    mode: Some(RegisterMode::Listen),
                    ..RegisterParams::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
    }

    // 1. Single-recipient wedged waiter + spurious delivery notification: must NOT report
    //    Delivered on a spurious wakeup and must fall back cleanly to Pending at 50 ms.
    let wedged_1_id = SessionId::parse("wedged-1").unwrap();
    let wedged_guard_1 = broker.hub.register_waiter(&wedged_1_id);
    let spurious_hub = broker.hub.clone();
    let spurious_target = wedged_1_id.clone();
    let spurious_task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(10)).await;
        spurious_hub.notify_delivery(&spurious_target);
    });

    let started = tokio::time::Instant::now();
    let single_timeout = broker
        .send_message(
            SendMessageParams {
                to_session: Some("wedged-1".to_owned()),
                body: "wedged single".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&sender.session.binding()),
        )
        .await
        .unwrap();
    let single_elapsed = started.elapsed();
    spurious_task.await.unwrap();

    assert_eq!(
        single_elapsed, SEND_HANDOFF_TIMEOUT,
        "spurious wakeup must re-await within the same single 50 ms deadline"
    );
    assert!(matches!(
        single_timeout.data.message.as_ref().unwrap().status,
        DeliveryStatus::Pending
    ));
    assert_eq!(
        single_timeout
            .caller_awareness
            .as_ref()
            .unwrap()
            .pending_outbound_total,
        1
    );

    // 2. Multi-recipient `to_filter` with 4 wedged waiters + 1 live draining waiter shares ONE
    //    50 ms deadline (never 4 * 50 ms) and still refreshes the live waiter to Delivered.
    let wedged_guard_2 = broker
        .hub
        .register_waiter(&SessionId::parse("wedged-2").unwrap());
    let wedged_guard_3 = broker
        .hub
        .register_waiter(&SessionId::parse("wedged-3").unwrap());
    let wedged_guard_4 = broker
        .hub
        .register_waiter(&SessionId::parse("wedged-4").unwrap());
    let active_5_id = SessionId::parse("active-5").unwrap();
    let active_broker = broker.clone();
    let active_5_binding = super::bound(&active_5_id);
    let active_waiter = tokio::spawn(async move {
        active_broker
            .wait_for_message(
                WaitForMessageParams {
                    timeout_seconds: Some(-1),
                    ..WaitForMessageParams::default()
                },
                Some(&active_5_binding),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap()
    });
    while !broker.hub.has_active_waiter(&active_5_id) {
        tokio::task::yield_now().await;
    }

    let batch_started = tokio::time::Instant::now();
    let batch_env = broker
        .send_message(
            SendMessageParams {
                to_filter: Some(SessionFilter {
                    workspace: Some("/repo".to_owned()),
                    ..SessionFilter::default()
                }),
                max_recipients: Some(5),
                body: "shared deadline broadcast".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&sender.session.binding()),
        )
        .await
        .unwrap();
    let batch_elapsed = batch_started.elapsed();

    assert_eq!(
        batch_elapsed, SEND_HANDOFF_TIMEOUT,
        "to_filter with 4 wedged waiters must share one 50 ms deadline, not 50 ms * N"
    );
    let deliveries = batch_env.data.deliveries.as_ref().unwrap();
    assert_eq!(deliveries.len(), 5);
    for delivery in deliveries {
        if delivery.message.to_session == active_5_id {
            assert!(matches!(
                delivery.message.status,
                DeliveryStatus::Delivered { .. }
            ));
        } else {
            assert!(matches!(delivery.message.status, DeliveryStatus::Pending));
        }
    }

    let (_, active_drained) = tokio::time::timeout(Duration::from_secs(1), active_waiter)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(active_drained.data.messages.len(), 1);
    drop(wedged_guard_1);
    drop(wedged_guard_2);
    drop(wedged_guard_3);
    drop(wedged_guard_4);
}

#[derive(Debug)]
struct RecordingWakeExecutor {
    calls: std::sync::Arc<tokio::sync::Mutex<Vec<crate::broker::WakeRequest>>>,
}

impl RecordingWakeExecutor {
    fn new() -> (
        Self,
        std::sync::Arc<tokio::sync::Mutex<Vec<crate::broker::WakeRequest>>>,
    ) {
        let calls = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::new()));
        (
            Self {
                calls: std::sync::Arc::clone(&calls),
            },
            calls,
        )
    }
}

impl crate::broker::WakeExecutor for RecordingWakeExecutor {
    fn execute(
        &self,
        request: crate::broker::WakeRequest,
        _cancel: CancellationToken,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = crate::broker::WakeExecutionOutcome> + Send>,
    > {
        let calls = std::sync::Arc::clone(&self.calls);
        Box::pin(async move {
            calls.lock().await.push(request);
            crate::broker::WakeExecutionOutcome::Exited { code: Some(0) }
        })
    }
}

fn sample_local_arrival_message(
    id: i64,
    from: &str,
    to: &str,
    thread_id: Option<&str>,
    now_ms: i64,
) -> crate::core::MessageRecord {
    crate::core::MessageRecord {
        id: crate::core::MessageId::new(id).unwrap(),
        from_session: SessionId::parse(from).unwrap(),
        to_session: SessionId::parse(to).unwrap(),
        thread_id: thread_id.map(str::to_owned),
        idempotency_key: None,
        body: "arrival payload".to_owned(),
        metadata: std::collections::BTreeMap::new(),
        status: crate::core::DeliveryStatus::Pending,
        created_at: crate::core::TimestampMs::new(now_ms).unwrap(),
        ack_state: crate::core::AckState::Unacked,
        ack_updated_at_ms: None,
        ack_note: None,
        require_ack: false,
        ack_timeout_seconds: None,
        ack_deadline_at_ms: None,
        delivery_attempts: 0,
        ack_expired: false,
        unread_alert_at: None,
        unread_alert_sent_at: None,
        ack_expiry_alert_sent_at: None,
        unread_surfaced_at: None,
        unread_resolved_notified_at: None,
        origin_node: None,
        origin_message_id: None,
        envelope_id: None,
    }
}

#[tokio::test(start_paused = true)]
async fn notify_local_arrival_prefers_scoped_reply_waiter_over_general_waiter_and_push_channel() {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Arc;

    use tokio::sync::mpsc;

    use crate::broker::send::LocalArrivalContext;
    use crate::broker::{
        BrokerOptions, ManualClock, ResolvedStaticIdentity, ResolvedWakeConfig, WakeDispatchStatus,
        WakeSkipReason,
    };
    use crate::channels::{PushDriver, PushDriverKind, PushOutcome};
    use crate::core::{SessionSecret, TimestampMs};

    let now = TimestampMs::new(10_000).unwrap();
    let target = SessionId::parse("target").unwrap();
    let sender = SessionId::parse("sender").unwrap();
    let (executor, wake_calls) = RecordingWakeExecutor::new();
    let static_identities = BTreeMap::from([(
        target.clone(),
        ResolvedStaticIdentity {
            secret: SessionSecret::parse("target-static-secret").unwrap(),
            secret_env: None,
            allow_takeover: true,
            description: None,
            roles: BTreeSet::new(),
            wake: Some(ResolvedWakeConfig {
                command: vec!["/usr/bin/env".to_owned(), "target-bot".to_owned()],
                cooldown_seconds: 30,
                timeout_seconds: 60,
                working_dir: None,
            }),
        },
    )]);
    let broker = BrokerService::with_options(
        Box::new(InMemoryStore::new()),
        BrokerOptions::new(
            SessionsConfig {
                ttl_seconds: 60,
                max_wait_seconds: 0,
                identities: BTreeMap::new(),
            },
            shipped_display_format(),
        )
        .with_clock(Arc::new(ManualClock::new(now)))
        .with_static_identities(static_identities)
        .with_wake_executor(Arc::new(executor)),
    );

    let general_guard = broker.hub.register_waiter(&target);
    let reply_guard = broker
        .hub
        .register_reply_waiter(&target, &sender, Some("rpc-1"));
    let (push_tx, mut push_rx) = mpsc::channel(4);
    broker
        .push_channels()
        .register(target.clone(), PushDriver::LocalEventBridge(push_tx));

    // 1. Matching reply wakes ONLY the scoped reply waiter, skipping general waiter, push channel, and wake.
    let general_notified = general_guard.notifier().notified();
    tokio::pin!(general_notified);
    general_notified.as_mut().enable();

    let reply_notified = reply_guard.notifier().notified();
    tokio::pin!(reply_notified);
    reply_notified.as_mut().enable();

    let matching_msg = sample_local_arrival_message(1, "sender", "target", Some("rpc-1"), 10_000);
    let outcome = broker
        .notify_local_arrival(
            &matching_msg,
            LocalArrivalContext {
                deduplicated: false,
                had_matching_waiter: false,
                recipient_last_seen_at: now,
                recipient_exited_or_stale: false,
                effective_ttl_seconds: 60,
                now,
            },
        )
        .await;

    assert!(outcome.woke_reply_waiter);
    assert!(!outcome.woke_general_waiter);
    assert!(outcome.woke_waiter());
    assert_eq!(outcome.push_outcome, PushOutcome::NoSubscriber);
    assert!(!outcome.pushed_via_claude_channel());
    assert!(outcome.has_listener);
    assert_eq!(
        outcome.wake_status,
        Some(WakeDispatchStatus::Skipped(WakeSkipReason::ActiveListener))
    );
    assert_eq!(outcome.recipient_status, RecipientStatus::Listening);

    tokio::time::timeout(Duration::from_millis(50), reply_notified)
        .await
        .expect("matching scoped reply waiter must wake");
    assert!(
        tokio::time::timeout(Duration::from_millis(20), &mut general_notified)
            .await
            .is_err(),
        "general waiter must NOT wake when a scoped reply waiter claims the arrival"
    );
    assert!(
        push_rx.try_recv().is_err(),
        "push channel must NOT receive a push when a scoped reply waiter claims the arrival"
    );

    // 2. Non-matching thread falls back to waking the general waiter AND pushing to the push channel.
    let reply_notified_2 = reply_guard.notifier().notified();
    tokio::pin!(reply_notified_2);
    reply_notified_2.as_mut().enable();

    let other_msg =
        sample_local_arrival_message(2, "sender", "target", Some("other-thread"), 10_100);
    let fallback_outcome = broker
        .notify_local_arrival(
            &other_msg,
            LocalArrivalContext {
                deduplicated: false,
                had_matching_waiter: false,
                recipient_last_seen_at: now,
                recipient_exited_or_stale: false,
                effective_ttl_seconds: 60,
                now,
            },
        )
        .await;

    assert!(!fallback_outcome.woke_reply_waiter);
    assert!(fallback_outcome.woke_general_waiter);
    assert!(fallback_outcome.woke_waiter());
    assert_eq!(
        fallback_outcome.push_outcome,
        PushOutcome::Pushed(PushDriverKind::LocalEventBridge)
    );
    assert!(!fallback_outcome.pushed_via_claude_channel());
    assert!(fallback_outcome.has_listener);
    assert_eq!(
        fallback_outcome.wake_status,
        Some(WakeDispatchStatus::Skipped(WakeSkipReason::ActiveListener))
    );
    assert_eq!(
        fallback_outcome.recipient_status,
        RecipientStatus::Listening
    );

    tokio::time::timeout(Duration::from_millis(50), general_notified)
        .await
        .expect("general waiter must wake when scoped reply waiter does not match");
    assert!(
        tokio::time::timeout(Duration::from_millis(20), reply_notified_2)
            .await
            .is_err(),
        "non-matching scoped reply waiter must NOT wake"
    );
    let pushed = push_rx
        .try_recv()
        .expect("push channel must receive non-matching message");
    assert_eq!(pushed.message.id, other_msg.id);

    broker.drain_wake_tasks().await;
    assert!(wake_calls.lock().await.is_empty());
}

#[tokio::test(start_paused = true)]
async fn notify_local_arrival_deduplicated_suppresses_side_effects_and_triggers_wake_when_idle() {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Arc;

    use tokio::sync::mpsc;

    use crate::broker::send::LocalArrivalContext;
    use crate::broker::{
        BrokerOptions, ManualClock, ResolvedStaticIdentity, ResolvedWakeConfig, WakeDispatchStatus,
    };
    use crate::channels::{PushDriver, PushOutcome};
    use crate::core::{SessionSecret, TimestampMs};

    let now = TimestampMs::new(20_000).unwrap();
    let target = SessionId::parse("worker").unwrap();
    let sender = SessionId::parse("coord").unwrap();
    let (executor, wake_calls) = RecordingWakeExecutor::new();
    let static_identities = BTreeMap::from([(
        target.clone(),
        ResolvedStaticIdentity {
            secret: SessionSecret::parse("worker-static-secret").unwrap(),
            secret_env: None,
            allow_takeover: true,
            description: None,
            roles: BTreeSet::new(),
            wake: Some(ResolvedWakeConfig {
                command: vec!["/usr/bin/env".to_owned(), "worker-bot".to_owned()],
                cooldown_seconds: 30,
                timeout_seconds: 60,
                working_dir: None,
            }),
        },
    )]);
    let broker = BrokerService::with_options(
        Box::new(InMemoryStore::new()),
        BrokerOptions::new(
            SessionsConfig {
                ttl_seconds: 60,
                max_wait_seconds: 0,
                identities: BTreeMap::new(),
            },
            shipped_display_format(),
        )
        .with_clock(Arc::new(ManualClock::new(now)))
        .with_static_identities(static_identities)
        .with_wake_executor(Arc::new(executor)),
    );

    let msg = sample_local_arrival_message(10, "coord", "worker", Some("T1"), 20_000);

    // 1. Deduplicated arrival with active waiter + push channel fires zero wakeups/pushes/wakes
    //    while still reporting live Listening status.
    let reply_guard = broker
        .hub
        .register_reply_waiter(&target, &sender, Some("T1"));
    let (push_tx, mut push_rx) = mpsc::channel(4);
    broker
        .push_channels()
        .register(target.clone(), PushDriver::LocalEventBridge(push_tx));

    {
        let reply_notified = reply_guard.notifier().notified();
        tokio::pin!(reply_notified);
        reply_notified.as_mut().enable();

        let dedup_listening = broker
            .notify_local_arrival(
                &msg,
                LocalArrivalContext {
                    deduplicated: true,
                    had_matching_waiter: false,
                    recipient_last_seen_at: now,
                    recipient_exited_or_stale: false,
                    effective_ttl_seconds: 60,
                    now,
                },
            )
            .await;
        assert!(!dedup_listening.woke_waiter());
        assert_eq!(dedup_listening.push_outcome, PushOutcome::NoSubscriber);
        assert!(dedup_listening.has_listener);
        assert_eq!(dedup_listening.wake_status, None);
        assert_eq!(dedup_listening.recipient_status, RecipientStatus::Listening);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), reply_notified)
                .await
                .is_err()
        );
        assert!(push_rx.try_recv().is_err());
    }

    // 2. Without listeners, deduplicated arrival classifies Idle vs Stale (exited) without waking.
    drop(reply_guard);
    broker.push_channels().unregister(&target);

    let dedup_idle = broker
        .notify_local_arrival(
            &msg,
            LocalArrivalContext {
                deduplicated: true,
                had_matching_waiter: false,
                recipient_last_seen_at: now,
                recipient_exited_or_stale: false,
                effective_ttl_seconds: 60,
                now,
            },
        )
        .await;
    assert!(!dedup_idle.has_listener);
    assert_eq!(dedup_idle.wake_status, None);
    assert_eq!(dedup_idle.recipient_status, RecipientStatus::Idle);

    let dedup_stale = broker
        .notify_local_arrival(
            &msg,
            LocalArrivalContext {
                deduplicated: true,
                had_matching_waiter: false,
                recipient_last_seen_at: now,
                recipient_exited_or_stale: true,
                effective_ttl_seconds: 60,
                now,
            },
        )
        .await;
    assert!(!dedup_stale.has_listener);
    assert_eq!(dedup_stale.wake_status, None);
    assert_eq!(dedup_stale.recipient_status, RecipientStatus::Stale);
    broker.drain_wake_tasks().await;
    assert!(wake_calls.lock().await.is_empty());

    // 3. Fresh arrival to idle exited static identity triggers wake_command and reports Stale.
    let fresh_stale = broker
        .notify_local_arrival(
            &msg,
            LocalArrivalContext {
                deduplicated: false,
                had_matching_waiter: false,
                recipient_last_seen_at: now,
                recipient_exited_or_stale: true,
                effective_ttl_seconds: 60,
                now,
            },
        )
        .await;
    assert!(!fresh_stale.woke_waiter());
    assert!(!fresh_stale.has_listener);
    assert_eq!(fresh_stale.wake_status, Some(WakeDispatchStatus::Triggered));
    assert_eq!(fresh_stale.recipient_status, RecipientStatus::Stale);
    broker.drain_wake_tasks().await;
    let recorded = wake_calls.lock().await;
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].session_id, target);
    assert_eq!(recorded[0].message_id, msg.id);
}
