use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::broker::{BrokerError, BrokerService};
use crate::config::SessionsConfig;
use crate::core::{
    ClientVendor, DeliveryState, DisplayFormat, DomainError, Harness, RecipientStatus,
    RegisterMode, SessionFilter, SessionId,
};
use crate::protocol::mcp::{
    ListSessionsParams, RegisterParams, RevokeMessageParams, SendMessageParams,
    WaitForMessageParams,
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
        },
        custom_display,
    );

    let sender = broker
        .register(
            RegisterParams {
                session_id: Some("sender-1".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "repo-a".to_owned(),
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
            },
            None,
            None,
        )
        .await
        .unwrap();

    let listed = broker
        .list_sessions(ListSessionsParams::default(), None)
        .await
        .unwrap();
    assert!(listed.rendered.starts_with("PEERS ❯ 🤖·`2`\n\n| Session |"));
    assert!(
        listed
            .rendered
            .contains("| `sender-1` | `antigravity` | 0 | `repo-a` |")
    );

    let sent = broker
        .send_message(
            SendMessageParams {
                to_session: Some("receiver-1".to_owned()),
                body: "Please run tests".to_owned(),
                thread_id: Some("CI check".to_owned()),
                ..SendMessageParams::default()
            },
            Some(&sender.session.session_id),
        )
        .await
        .unwrap();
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
    assert_eq!(
        sent.rendered,
        format!(
            "OUT ❯ 🤖·`receiver-1`  🧵·`CI check`  🔖·`{sent_id}`\n\nPlease run tests\n\n{warning}"
        )
    );

    let (_, received) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: None,
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&receiver.session.session_id),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(received.echo_rendered);
    assert_eq!(
        received.rendered.as_deref(),
        Some(
            format!(
                "IN ❮ 🤖·`sender-1`  🧵·`CI check`  🔖·`{sent_id}`  🕒·`just now`\n\nPlease run tests"
            )
            .as_str()
        )
    );
    assert_eq!(
        received.rendered_plain.as_deref(),
        Some(
            format!(
                "IN ❮ 🤖·sender-1  🧵·CI check  🔖·{}  🕒·just now\nPlease run tests",
                sent_msg.id.as_i64()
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
            Some(&receiver.session.session_id),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(empty.rendered, None);
    assert_eq!(empty.rendered_plain, None);
}

#[tokio::test]
async fn send_message_reports_listening_vs_idle_and_revoke_cancels_pending() {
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
                mode: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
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
            },
            None,
            None,
        )
        .await
        .unwrap();

    // 1. Sending to an idle peer emits Idle status + warning in rendered.
    let idle_sent = broker
        .send_message(
            SendMessageParams {
                to_session: Some("receiver".to_owned()),
                body: "cancel me".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&sender.session.session_id),
        )
        .await
        .unwrap();
    assert_eq!(idle_sent.recipient_status, Some(RecipientStatus::Idle));
    assert!(idle_sent.recipient_warning.is_some());
    assert!(
        idle_sent
            .rendered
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
            Some(&sender.session.session_id),
        )
        .await
        .unwrap();
    assert_eq!(revoked.message.status.state(), DeliveryState::Revoked);
    assert_eq!(
        revoked.rendered,
        format!("↩️ ❯ 🤖·`receiver`  🔖·`{}` revoked", idle_msg.id.as_i64())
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
                Some(&recv_id),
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
            Some(&sender.session.session_id),
        )
        .await
        .unwrap();
    assert_eq!(live_sent.recipient_status, Some(RecipientStatus::Listening));
    assert_eq!(live_sent.recipient_warning, None);

    let (_, wait_resp) = tokio::time::timeout(Duration::from_secs(1), waiter)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(wait_resp.messages.len(), 1);
    assert_eq!(wait_resp.messages[0].body, "live ping");
}

#[tokio::test]
async fn list_sessions_and_send_message_support_faceted_filters_and_count_guards() {
    let broker = test_broker();

    let coord = broker
        .register(
            RegisterParams {
                session_id: Some("coord".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/git/agentelegraph".to_owned(),
                description: Some("coordinator".to_owned()),
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: Some(RegisterMode::SendOnly),
            },
            None,
            None,
        )
        .await
        .unwrap();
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
            },
            None,
            None,
        )
        .await
        .unwrap();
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
            },
            None,
            None,
        )
        .await
        .unwrap();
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
                Some(&w1_id),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap()
    });
    tokio::time::sleep(Duration::from_millis(20)).await;

    // 1. list_sessions with faceted filter (workspace glob + status + exclude_self default false).
    let listed_listening = broker
        .list_sessions(
            ListSessionsParams {
                ttl_seconds: None,
                filter: Some(SessionFilter {
                    workspace: Some("*/agentelegraph".to_owned()),
                    status: vec![RecipientStatus::Listening],
                    ..SessionFilter::default()
                }),
            },
            Some(&coord.session.session_id),
        )
        .await
        .unwrap();
    assert_eq!(listed_listening.sessions.len(), 1);
    assert_eq!(listed_listening.sessions[0].session_id.as_str(), "worker-1");

    // list_sessions includes self by default when not excluded.
    let listed_all_repo = broker
        .list_sessions(
            ListSessionsParams {
                ttl_seconds: None,
                filter: Some(SessionFilter {
                    workspace: Some("*/agentelegraph".to_owned()),
                    ..SessionFilter::default()
                }),
            },
            Some(&coord.session.session_id),
        )
        .await
        .unwrap();
    let repo_ids: Vec<&str> = listed_all_repo
        .sessions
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
            Some(&coord.session.session_id),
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
            Some(&coord.session.session_id),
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
            Some(&w2.session.session_id),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(w2_empty.messages.is_empty());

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
            Some(&coord.session.session_id),
        )
        .await
        .unwrap();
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
    assert!(dry.deliveries.as_ref().unwrap().is_empty());
    assert!(dry.rendered.contains("[dry-run]"));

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
            Some(&coord.session.session_id),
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
            Some(&coord.session.session_id),
        )
        .await
        .unwrap();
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
            Some(&coord.session.session_id),
        )
        .await
        .unwrap();
    assert!(!sent.dry_run);
    assert_eq!(sent.recipients_count, Some(2));
    let deliveries = sent.deliveries.as_ref().unwrap();
    assert_eq!(deliveries.len(), 2);
    assert_eq!(deliveries[0].message.to_session.as_str(), "worker-1");
    assert_eq!(deliveries[0].recipient_status, RecipientStatus::Listening);
    assert_eq!(deliveries[1].message.to_session.as_str(), "worker-2");
    assert_eq!(deliveries[1].recipient_status, RecipientStatus::Idle);
    let sent_lines: Vec<&str> = sent.rendered.lines().collect();
    assert!(
        sent_lines[0].starts_with("> 📤 ❯❯❯ 🤖·`2 recipients`"),
        "multi-recipient header must sit inside blockquote: {:?}",
        sent.rendered
    );
    assert!(
        sent_lines[1].starts_with("> Recipients: `worker-1`"),
        "multi-recipient recipients line must sit inside blockquote: {:?}",
        sent.rendered
    );
    assert!(
        sent_lines[2].starts_with("> ┄"),
        "multi-recipient divider must sit inside blockquote: {:?}",
        sent.rendered
    );
    assert!(
        sent.rendered
            .contains("\n> Line one\n> Line two\n\nℹ️ 🤖·worker-2 is not currently listening"),
        "unexpected multi-recipient rendered: {:?}",
        sent.rendered
    );

    let (_, w1_resp) = tokio::time::timeout(Duration::from_secs(1), w1_waiter)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(w1_resp.messages.len(), 1);
    assert_eq!(w1_resp.messages[0].body, "Line one\nLine two");

    let (_, w2_resp) = broker
        .wait_for_message(
            WaitForMessageParams {
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&w2.session.session_id),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(w2_resp.messages.len(), 1);
    assert_eq!(w2_resp.messages[0].body, "Line one\nLine two");
}
