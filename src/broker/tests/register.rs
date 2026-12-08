use tokio_util::sync::CancellationToken;

use crate::broker::{BrokerError, BrokerService};
use crate::config::SessionsConfig;
use crate::core::{
    ClientVendor, DomainError, Harness, RegisterInput, RegisterMode, SessionId, SessionSecret,
    TimestampMs,
};
use crate::protocol::mcp::{RegisterParams, SendMessageParams, WaitForMessageParams};
use crate::storage::{BrokerStore, InMemoryStore, StorageError};

use super::{shipped_display_format, test_broker};

#[tokio::test]
async fn register_reports_pending_unread_count_on_reconnect() {
    let broker = test_broker();
    let receiver = broker
        .register(
            RegisterParams {
                session_id: Some("claude-reconnect".to_owned()),
                vendor: "claude-code".to_owned(),
                workspace: "/repo".to_owned(),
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
    assert_eq!(receiver.unread_count, 0);

    let sender = broker
        .register(
            RegisterParams {
                session_id: Some("agy-sender".to_owned()),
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

    for body in ["first missed note", "second missed note"] {
        broker
            .send_message(
                SendMessageParams {
                    to_session: Some("claude-reconnect".to_owned()),
                    body: body.to_owned(),
                    ..SendMessageParams::default()
                },
                Some(&sender.session.session_id),
            )
            .await
            .unwrap();
    }

    let reconnected = broker
        .register(
            RegisterParams {
                session_id: Some("claude-reconnect".to_owned()),
                vendor: "claude-code".to_owned(),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: Some(receiver.session_secret.clone()),
                mode: Some(RegisterMode::Listen),
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(!reconnected.created);
    assert_eq!(reconnected.unread_count, 2);
}

#[tokio::test]
async fn live_and_active_waiter_sessions_reject_duplicate_registration_while_expired_is_reclaimed()
{
    let mut store = InMemoryStore::new();
    let expired_id = SessionId::parse("stale-peer").unwrap();
    let old_secret = SessionSecret::parse("stale-old-secret").unwrap();
    store
        .register(RegisterInput {
            session_id: expired_id.clone(),
            vendor: ClientVendor::Known(Harness::Antigravity),
            workspace: "/repo/old".to_owned(),
            description: Some("old".to_owned()),
            supports_claude_channel: false,
            mode: RegisterMode::Listen,
            caller_already_bound: false,
            provided_secret: None,
            generated_secret: old_secret.clone(),
            has_active_listener: false,
            session_ttl_seconds: 60,
            now: TimestampMs::new(1_000).unwrap(),
        })
        .unwrap();

    let broker = BrokerService::new(
        Box::new(store),
        SessionsConfig {
            ttl_seconds: 60,
            max_wait_seconds: 0,
        },
        shipped_display_format(),
    );

    // 1. Live session strictly rejects duplicate registration without matching secret.
    let live = broker
        .register(
            RegisterParams {
                session_id: Some("live-peer".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo/live".to_owned(),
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
    assert!(live.created);

    let live_dup = broker
        .register(
            RegisterParams {
                session_id: Some("live-peer".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo/other".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: None,
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        live_dup,
        BrokerError::Storage(StorageError::Domain(
            DomainError::UnauthorizedSession { .. }
        ))
    ));

    // 2. Session with an active WakeupHub waiter rejects duplicate registration even when last_seen_at is old.
    let waiter_guard = broker.hub.register_waiter(&expired_id);
    let active_waiter_err = broker
        .register(
            RegisterParams {
                session_id: Some("stale-peer".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo/new".to_owned(),
                description: Some("reclaimed".to_owned()),
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: Some(RegisterMode::OnDemand),
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        active_waiter_err,
        BrokerError::Storage(StorageError::Domain(
            DomainError::UnauthorizedSession { .. }
        ))
    ));
    drop(waiter_guard);

    // 3. Once no active waiter or channel subscriber exists, the expired session is cleanly reclaimed.
    let reclaimed = broker
        .register(
            RegisterParams {
                session_id: Some("stale-peer".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo/new".to_owned(),
                description: Some("reclaimed".to_owned()),
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: Some(RegisterMode::OnDemand),
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(reclaimed.created);
    assert_ne!(reclaimed.session_secret, old_secret.as_str());
    assert_eq!(
        reclaimed.session.vendor,
        ClientVendor::Known(Harness::Codex)
    );
    assert_eq!(reclaimed.session.workspace, "/repo/new");
    assert_eq!(reclaimed.session.description.as_deref(), Some("reclaimed"));
    assert_eq!(reclaimed.mode, RegisterMode::OnDemand);
    assert!(reclaimed.session.registered_at.as_i64() > 1_000);

    // 4. Old secret is rejected afterwards while the new secret is accepted.
    let old_secret_err = broker
        .resolve_authorized_session(None, Some("stale-peer"), Some(old_secret.as_str()))
        .await
        .unwrap_err();
    assert!(matches!(
        old_secret_err,
        BrokerError::Domain(DomainError::UnauthorizedSession { .. })
    ));

    let authed = broker
        .resolve_authorized_session(None, Some("stale-peer"), Some(&reclaimed.session_secret))
        .await
        .unwrap();
    assert_eq!(authed, expired_id);
}

#[tokio::test]
async fn wait_for_message_auto_register_reclaims_expired_session_and_rejects_live_duplicate() {
    let mut store = InMemoryStore::new();
    let expired_id = SessionId::parse("auto-stale").unwrap();
    let old_secret = SessionSecret::parse("auto-old-secret").unwrap();
    store
        .register(RegisterInput {
            session_id: expired_id,
            vendor: ClientVendor::Known(Harness::Antigravity),
            workspace: "/repo/old".to_owned(),
            description: None,
            supports_claude_channel: false,
            mode: RegisterMode::Listen,
            caller_already_bound: false,
            provided_secret: None,
            generated_secret: old_secret.clone(),
            has_active_listener: false,
            session_ttl_seconds: 60,
            now: TimestampMs::new(1_000).unwrap(),
        })
        .unwrap();

    let broker = BrokerService::new(
        Box::new(store),
        SessionsConfig {
            ttl_seconds: 60,
            max_wait_seconds: 0,
        },
        shipped_display_format(),
    );

    let (resolved_id, resp) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("auto-stale".to_owned()),
                timeout_seconds: Some(0),
                vendor: Some("codex".to_owned()),
                workspace: Some("/repo/reclaimed".to_owned()),
                description: Some("reclaimed via wait".to_owned()),
                mode: Some(RegisterMode::Listen),
                ..WaitForMessageParams::default()
            },
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(resolved_id.as_str(), "auto-stale");
    assert!(resp.timed_out);
    let new_secret = resp
        .session_secret
        .expect("auto-register reclaim must return fresh session_secret");
    assert_ne!(new_secret, old_secret.as_str());

    // Now that it is live, another unbound auto-register without secret is rejected.
    let dup_err = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("auto-stale".to_owned()),
                timeout_seconds: Some(0),
                vendor: Some("opencode".to_owned()),
                workspace: Some("/repo/hijack".to_owned()),
                ..WaitForMessageParams::default()
            },
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        dup_err,
        BrokerError::Storage(StorageError::Domain(
            DomainError::UnauthorizedSession { .. }
        ))
    ));
}
