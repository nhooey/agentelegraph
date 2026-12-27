use std::collections::BTreeMap;
use std::sync::Arc;

use crate::broker::{BrokerError, BrokerOptions, BrokerService, ManualClock};
use crate::config::SessionsConfig;
use crate::core::{AckState, AckStatus, DeliveryState, DomainError, SessionId, TimestampMs};
use crate::protocol::mcp::{
    AckMessageParams, RegisterParams, RevokeMessageParams, SendMessageParams,
};
use crate::storage::{InMemoryStore, StorageError};

use super::shipped_display_format;

#[tokio::test]
async fn broker_ack_message_and_get_message_enforce_auth_clock_and_transitions() {
    let clock = Arc::new(ManualClock::new(TimestampMs::new(10_000).unwrap()));
    let sessions_config = SessionsConfig {
        ttl_seconds: 3600,
        max_wait_seconds: 0,
        identities: BTreeMap::new(),
    };
    let options =
        BrokerOptions::new(sessions_config, shipped_display_format()).with_clock(clock.clone());
    let broker = BrokerService::with_options(Box::new(InMemoryStore::new()), options);

    let register = |id: &str| {
        let broker = broker.clone();
        let id = id.to_owned();
        async move {
            broker
                .register(
                    RegisterParams {
                        session_id: Some(id),
                        vendor: "codex".to_owned(),
                        workspace: "/repo".to_owned(),
                        ..RegisterParams::default()
                    },
                    None,
                    None,
                )
                .await
                .unwrap()
                .data
        }
    };

    let hank = register("hank").await;
    let agnes = register("agnes").await;
    let eve = register("eve").await;

    let sent = broker
        .send_message(
            SendMessageParams {
                from_session: Some("hank".to_owned()),
                session_secret: Some(hank.session_secret.clone()),
                to_session: Some("agnes".to_owned()),
                thread_id: Some("Release".to_owned()),
                body: "please verify".to_owned(),
                ..SendMessageParams::default()
            },
            None,
        )
        .await
        .unwrap()
        .data
        .message
        .unwrap();

    // Unbound without secret fails with SessionNotBound.
    let unauth_ack = broker
        .ack_message(
            AckMessageParams {
                message_id: sent.id.as_i64(),
                status: AckStatus::Accepted,
                note: None,
                session_id: Some("agnes".to_owned()),
                session_secret: None,
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        unauth_ack,
        BrokerError::Domain(DomainError::SessionNotBound)
    ));

    // Bound sender hank cannot ack his own message -> UnauthorizedAck.
    let hank_id = SessionId::parse("hank").unwrap();
    let sender_ack = broker
        .ack_message(
            AckMessageParams {
                message_id: sent.id.as_i64(),
                status: AckStatus::Accepted,
                note: None,
                session_id: None,
                session_secret: None,
            },
            Some(&super::bound(&hank_id)),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        sender_ack,
        BrokerError::Storage(StorageError::Domain(DomainError::UnauthorizedAck { .. }))
    ));

    // Bound recipient agnes walks accepted -> started -> finished using deterministic ManualClock.
    let agnes_id = SessionId::parse("agnes").unwrap();
    clock.advance_ms(500);
    let accepted = broker
        .ack_message(
            AckMessageParams {
                message_id: sent.id.as_i64(),
                status: AckStatus::Accepted,
                note: Some("picked up".to_owned()),
                session_id: None,
                session_secret: None,
            },
            Some(&super::bound(&agnes_id)),
        )
        .await
        .unwrap()
        .data;
    assert_eq!(accepted.message.ack_state, AckState::Accepted);
    assert_eq!(
        accepted.message.ack_updated_at_ms,
        Some(TimestampMs::new(10_500).unwrap())
    );
    assert_eq!(accepted.message.ack_note.as_deref(), Some("picked up"));

    clock.advance_ms(750);
    let finished = broker
        .ack_message(
            AckMessageParams {
                message_id: sent.id.as_i64(),
                status: AckStatus::Finished,
                note: Some("verified".to_owned()),
                session_id: Some("agnes".to_owned()),
                session_secret: Some(agnes.session_secret.clone()),
            },
            None,
        )
        .await
        .unwrap()
        .data;
    assert_eq!(finished.message.ack_state, AckState::Finished);
    assert_eq!(
        finished.message.ack_updated_at_ms,
        Some(TimestampMs::new(11_250).unwrap())
    );
    assert_eq!(finished.message.ack_note.as_deref(), Some("verified"));

    // Sender and recipient can inspect via get_message; third-party eve is rejected.
    let by_hank = broker
        .get_message(
            Some("hank"),
            Some(&hank.session_secret),
            sent.id.as_i64(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(by_hank.message, finished.message);

    let by_agnes = broker
        .get_message(None, None, sent.id.as_i64(), Some(&super::bound(&agnes_id)))
        .await
        .unwrap();
    assert_eq!(by_agnes.message, finished.message);

    let by_eve = broker
        .get_message(
            Some("eve"),
            Some(&eve.session_secret),
            sent.id.as_i64(),
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        by_eve,
        BrokerError::Storage(StorageError::Domain(
            DomainError::UnauthorizedSession { .. }
        ))
    ));

    // Revoked message cannot be acknowledged.
    let revocable = broker
        .send_message(
            SendMessageParams {
                from_session: Some("hank".to_owned()),
                session_secret: Some(hank.session_secret.clone()),
                to_session: Some("agnes".to_owned()),
                body: "retract".to_owned(),
                ..SendMessageParams::default()
            },
            None,
        )
        .await
        .unwrap()
        .data
        .message
        .unwrap();
    broker
        .revoke_message(
            RevokeMessageParams {
                message_id: revocable.id.as_i64(),
                from_session: Some("hank".to_owned()),
                session_secret: Some(hank.session_secret.clone()),
            },
            None,
        )
        .await
        .unwrap();
    let revoked_ack = broker
        .ack_message(
            AckMessageParams {
                message_id: revocable.id.as_i64(),
                status: AckStatus::Accepted,
                note: None,
                session_id: None,
                session_secret: None,
            },
            Some(&super::bound(&agnes_id)),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        revoked_ack,
        BrokerError::Storage(StorageError::Domain(DomainError::InvalidAckTransition {
            delivery_state: DeliveryState::Revoked,
            ..
        }))
    ));
}

#[tokio::test]
async fn broker_projects_ack_expired_purely_against_manual_clock_on_get_list_and_register() {
    use tokio_util::sync::CancellationToken;

    use crate::config::MessagesConfig;
    use crate::core::{MessageFilter, Query, QueryResponse};
    use crate::protocol::mcp::WaitForMessageParams;

    let clock = Arc::new(ManualClock::new(TimestampMs::new(10_000).unwrap()));
    let sessions_config = SessionsConfig {
        ttl_seconds: 3600,
        max_wait_seconds: 0,
        identities: BTreeMap::new(),
    };
    let messages_config = MessagesConfig {
        default_ack_timeout_seconds: 25,
        redeliver_on_ack_timeout: false,
        max_delivery_attempts: 3,
        ..MessagesConfig::default()
    };
    let options = BrokerOptions::new(sessions_config, shipped_display_format())
        .with_messages_config(messages_config)
        .with_clock(clock.clone());
    let broker = BrokerService::with_options(Box::new(InMemoryStore::new()), options);

    let hank = broker
        .register(
            RegisterParams {
                session_id: Some("hank".to_owned()),
                vendor: "claude-code".to_owned(),
                workspace: "/repo".to_owned(),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    let agnes = broker
        .register(
            RegisterParams {
                session_id: Some("agnes".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;

    // Validation rejects ack_timeout_seconds: 0 and ack_timeout_seconds without require_ack.
    let zero_err = broker
        .send_message(
            SendMessageParams {
                from_session: Some("hank".to_owned()),
                session_secret: Some(hank.session_secret.clone()),
                to_session: Some("agnes".to_owned()),
                body: "bad zero".to_owned(),
                require_ack: Some(true),
                ack_timeout_seconds: Some(0),
                ..SendMessageParams::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        zero_err,
        BrokerError::Domain(DomainError::InvalidAckTimeout { .. })
    ));

    let mismatched_err = broker
        .send_message(
            SendMessageParams {
                from_session: Some("hank".to_owned()),
                session_secret: Some(hank.session_secret.clone()),
                to_session: Some("agnes".to_owned()),
                body: "bad combo".to_owned(),
                require_ack: Some(false),
                ack_timeout_seconds: Some(15),
                ..SendMessageParams::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        mismatched_err,
        BrokerError::Domain(DomainError::InvalidAckTimeout { .. })
    ));

    // Omitting ack_timeout_seconds when require_ack: true resolves to messages.default_ack_timeout_seconds (25s).
    let sent = broker
        .send_message(
            SendMessageParams {
                from_session: Some("hank".to_owned()),
                session_secret: Some(hank.session_secret.clone()),
                to_session: Some("agnes".to_owned()),
                body: "deploy with default lease".to_owned(),
                require_ack: Some(true),
                ack_timeout_seconds: None,
                ..SendMessageParams::default()
            },
            None,
        )
        .await
        .unwrap()
        .data
        .message
        .unwrap();
    assert!(sent.require_ack);
    assert_eq!(sent.ack_timeout_seconds, Some(25));

    // Agnes drains at t = 10_000 -> ack_deadline_at_ms = 35_000.
    let (_, waited) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("agnes".to_owned()),
                session_secret: Some(agnes.session_secret.clone()),
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(waited.data.messages.len(), 1);
    assert!(waited.data.messages[0].require_ack);
    assert_eq!(waited.data.messages[0].delivery_attempts, 1);
    assert_eq!(
        waited.data.messages[0].ack_deadline_at_ms,
        Some(TimestampMs::new(35_000).unwrap())
    );

    // At t = 34_999 (1ms before deadline), ack_expired is false across get_message, query, register.
    clock.set_millis(34_999).unwrap();
    let before_get = broker
        .get_message(
            Some("hank"),
            Some(&hank.session_secret),
            sent.id.as_i64(),
            None,
        )
        .await
        .unwrap();
    assert!(!before_get.message.ack_expired);
    let QueryResponse::Messages(before_list) = broker
        .query(
            Query::messages(MessageFilter::default()),
            Some(&hank.session.session_id),
        )
        .await
        .unwrap()
        .data
    else {
        panic!("expected messages response");
    };
    assert!(!before_list[0].ack_expired);

    // At t = 35_000 (exact deadline), ack_expired flips purely to true across get_message, query, and register.include_recent_messages.
    clock.set_millis(35_000).unwrap();
    let after_get = broker
        .get_message(
            Some("hank"),
            Some(&hank.session_secret),
            sent.id.as_i64(),
            None,
        )
        .await
        .unwrap();
    assert!(after_get.message.ack_expired);
    assert_eq!(after_get.message.delivery_attempts, 1);

    let QueryResponse::Messages(after_list) = broker
        .query(
            Query::messages(MessageFilter::default()),
            Some(&hank.session.session_id),
        )
        .await
        .unwrap()
        .data
    else {
        panic!("expected messages response");
    };
    assert!(after_list[0].ack_expired);

    let after_register = broker
        .register(
            RegisterParams {
                session_id: Some("hank".to_owned()),
                session_secret: Some(hank.session_secret.clone()),
                vendor: "claude-code".to_owned(),
                workspace: "/repo".to_owned(),
                include_recent_messages: Some(5),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let recent = after_register.data.recent_messages.unwrap();
    assert_eq!(recent.len(), 1);
    assert!(recent[0].ack_expired);
}

#[tokio::test]
async fn broker_ack_renews_lease_on_accepted_and_started_and_clears_on_terminal() {
    use tokio_util::sync::CancellationToken;

    use crate::config::MessagesConfig;
    use crate::protocol::mcp::WaitForMessageParams;

    let clock = Arc::new(ManualClock::new(TimestampMs::new(10_000).unwrap()));
    let sessions_config = SessionsConfig {
        ttl_seconds: 3600,
        max_wait_seconds: 0,
        identities: BTreeMap::new(),
    };
    let messages_config = MessagesConfig {
        default_ack_timeout_seconds: 10,
        redeliver_on_ack_timeout: true,
        max_delivery_attempts: 3,
        ..MessagesConfig::default()
    };
    let options = BrokerOptions::new(sessions_config, shipped_display_format())
        .with_messages_config(messages_config)
        .with_clock(clock.clone());
    let broker = BrokerService::with_options(Box::new(InMemoryStore::new()), options);

    let hank = broker
        .register(
            RegisterParams {
                session_id: Some("hank".to_owned()),
                vendor: "claude-code".to_owned(),
                workspace: "/repo".to_owned(),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    let agnes = broker
        .register(
            RegisterParams {
                session_id: Some("agnes".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;

    let sent = broker
        .send_message(
            SendMessageParams {
                from_session: Some("hank".to_owned()),
                session_secret: Some(hank.session_secret.clone()),
                to_session: Some("agnes".to_owned()),
                body: "run task".to_owned(),
                require_ack: Some(true),
                ack_timeout_seconds: Some(10),
                ..SendMessageParams::default()
            },
            None,
        )
        .await
        .unwrap()
        .data
        .message
        .unwrap();

    // Drain at t = 10_000 -> deadline 20_000.
    let (_, d1) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("agnes".to_owned()),
                session_secret: Some(agnes.session_secret.clone()),
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(d1.data.messages.len(), 1);
    assert_eq!(
        d1.data.messages[0].ack_deadline_at_ms,
        Some(TimestampMs::new(20_000).unwrap())
    );

    // Accept at t = 14_000 -> renews deadline to 24_000.
    clock.set_millis(14_000).unwrap();
    let accepted = broker
        .ack_message(
            AckMessageParams {
                message_id: sent.id.as_i64(),
                status: AckStatus::Accepted,
                note: Some("queued".to_owned()),
                session_id: Some("agnes".to_owned()),
                session_secret: Some(agnes.session_secret.clone()),
            },
            None,
        )
        .await
        .unwrap()
        .data
        .message;
    assert_eq!(
        accepted.ack_deadline_at_ms,
        Some(TimestampMs::new(24_000).unwrap())
    );

    // Crash after `accepted`: at t = 24_000, ack_expired is true and wait requeues cleanly with ack_state = unacked.
    clock.set_millis(24_000).unwrap();
    let expired_accepted = broker
        .get_message(
            Some("hank"),
            Some(&hank.session_secret),
            sent.id.as_i64(),
            None,
        )
        .await
        .unwrap()
        .message;
    assert!(expired_accepted.ack_expired);
    assert_eq!(expired_accepted.ack_state, AckState::Accepted);

    let (_, d2) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("agnes".to_owned()),
                session_secret: Some(agnes.session_secret.clone()),
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(d2.data.messages.len(), 1);
    assert_eq!(d2.data.messages[0].delivery_attempts, 2);
    let redelivered_rec = broker
        .get_message(
            Some("hank"),
            Some(&hank.session_secret),
            sent.id.as_i64(),
            None,
        )
        .await
        .unwrap()
        .message;
    assert_eq!(redelivered_rec.ack_state, AckState::Unacked);
    assert_eq!(redelivered_rec.ack_updated_at_ms, None);
    assert_eq!(redelivered_rec.ack_note, None);

    // Transition to `started` at t = 25_000 (deadline 35_000), heartbeat `started` at t = 30_000 (deadline 40_000).
    clock.set_millis(25_000).unwrap();
    let started_1 = broker
        .ack_message(
            AckMessageParams {
                message_id: sent.id.as_i64(),
                status: AckStatus::Started,
                note: Some("phase 1".to_owned()),
                session_id: Some("agnes".to_owned()),
                session_secret: Some(agnes.session_secret.clone()),
            },
            None,
        )
        .await
        .unwrap()
        .data
        .message;
    assert_eq!(
        started_1.ack_deadline_at_ms,
        Some(TimestampMs::new(35_000).unwrap())
    );

    clock.set_millis(30_000).unwrap();
    let started_2 = broker
        .ack_message(
            AckMessageParams {
                message_id: sent.id.as_i64(),
                status: AckStatus::Started,
                note: Some("phase 2".to_owned()),
                session_id: Some("agnes".to_owned()),
                session_secret: Some(agnes.session_secret.clone()),
            },
            None,
        )
        .await
        .unwrap()
        .data
        .message;
    assert_eq!(
        started_2.ack_deadline_at_ms,
        Some(TimestampMs::new(40_000).unwrap())
    );

    // At t = 40_000, started lease lapses -> ack_expired is true, and wait does NOT requeue.
    clock.set_millis(40_000).unwrap();
    let expired_started = broker
        .get_message(
            Some("hank"),
            Some(&hank.session_secret),
            sent.id.as_i64(),
            None,
        )
        .await
        .unwrap()
        .message;
    assert!(expired_started.ack_expired);
    assert_eq!(expired_started.ack_state, AckState::Started);

    let (_, d3) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("agnes".to_owned()),
                session_secret: Some(agnes.session_secret.clone()),
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(d3.data.messages.is_empty());

    // Transitioning to terminal `failed` clears ack_deadline_at_ms so ack_expired stays false.
    clock.set_millis(41_000).unwrap();
    let failed = broker
        .ack_message(
            AckMessageParams {
                message_id: sent.id.as_i64(),
                status: AckStatus::Failed,
                note: Some("aborted".to_owned()),
                session_id: Some("agnes".to_owned()),
                session_secret: Some(agnes.session_secret.clone()),
            },
            None,
        )
        .await
        .unwrap()
        .data
        .message;
    assert_eq!(failed.ack_deadline_at_ms, None);
    clock.set_millis(999_000).unwrap();
    let inspected_failed = broker
        .get_message(
            Some("hank"),
            Some(&hank.session_secret),
            sent.id.as_i64(),
            None,
        )
        .await
        .unwrap()
        .message;
    assert!(!inspected_failed.ack_expired);
}
