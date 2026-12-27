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
