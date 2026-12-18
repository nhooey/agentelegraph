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
            Some(&hank_id),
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
            Some(&agnes_id),
        )
        .await
        .unwrap();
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
        .unwrap();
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
        .get_message(None, None, sent.id.as_i64(), Some(&agnes_id))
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
            Some(&agnes_id),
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
