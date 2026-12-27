//! Unit tests for `Clock`, `SystemClock`, `ManualClock`, and `BrokerOptions`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::broker::{BrokerError, BrokerOptions, BrokerService, Clock, ManualClock, SystemClock};
use crate::config::SessionsConfig;
use crate::core::{DeliveryStatus, DomainError, ProgrammaticRenderPolicy, TimestampMs};
use crate::protocol::mcp::{
    RegisterParams, RevokeMessageParams, SendMessageParams, WaitForMessageParams,
};
use crate::storage::InMemoryStore;

use super::shipped_display_format;

#[test]
fn system_clock_returns_positive_timestamp() {
    let now = SystemClock.now_ms().unwrap();
    assert!(now.as_i64() > 0);
}

#[test]
fn manual_clock_supports_set_advance_shared_clones_and_saturation() {
    assert!(matches!(
        ManualClock::from_millis(-1),
        Err(DomainError::InvalidTimestamp { value: -1 })
    ));

    let clock = ManualClock::from_millis(10_000).unwrap();
    let cloned = clock.clone();
    let shared: Arc<dyn Clock> = Arc::new(clock.clone());

    assert_eq!(clock.current(), TimestampMs::new(10_000).unwrap());
    assert_eq!(shared.now_ms().unwrap(), TimestampMs::new(10_000).unwrap());

    assert_eq!(clock.advance_ms(500), TimestampMs::new(10_500).unwrap());
    assert_eq!(cloned.now_ms().unwrap(), TimestampMs::new(10_500).unwrap());
    assert_eq!(shared.now_ms().unwrap(), TimestampMs::new(10_500).unwrap());

    assert_eq!(cloned.advance_secs(5), TimestampMs::new(15_500).unwrap());
    assert_eq!(
        clock.advance(Duration::from_millis(250)),
        TimestampMs::new(15_750).unwrap()
    );

    clock.set(TimestampMs::new(42_000).unwrap());
    assert_eq!(shared.now_ms().unwrap(), TimestampMs::new(42_000).unwrap());

    assert!(matches!(
        clock.set_millis(-5),
        Err(DomainError::InvalidTimestamp { value: -5 })
    ));
    assert_eq!(clock.current(), TimestampMs::new(42_000).unwrap());
    assert_eq!(
        clock.set_millis(50_000).unwrap(),
        TimestampMs::new(50_000).unwrap()
    );

    // Concurrent thread updates accumulate without lost increments.
    let mut handles = Vec::new();
    for _ in 0..4 {
        let worker_clock = clock.clone();
        handles.push(std::thread::spawn(move || {
            for _ in 0..25 {
                worker_clock.advance_ms(10);
            }
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }
    assert_eq!(clock.current(), TimestampMs::new(51_000).unwrap());

    // Saturating addition near i64::MAX never wraps negative.
    clock.set(TimestampMs::new(i64::MAX - 5).unwrap());
    assert_eq!(clock.advance_ms(100), TimestampMs::new(i64::MAX).unwrap());
}

#[tokio::test]
async fn broker_with_options_and_manual_clock_drives_deterministic_lifecycle() {
    let clock = ManualClock::from_millis(10_000).unwrap();
    let mut display = shipped_display_format();
    display.programmatic_render = ProgrammaticRenderPolicy::Auto;

    let options = BrokerOptions::new(
        SessionsConfig {
            ttl_seconds: 60,
            max_wait_seconds: 0,
            identities: std::collections::BTreeMap::new(),
        },
        display,
    )
    .with_clock(Arc::new(clock.clone()))
    .with_timing_dir(None)
    .with_antigravity_user_markdown_safe(false);

    let broker = BrokerService::with_options(Box::new(InMemoryStore::new()), options);
    assert_eq!(
        broker.clock().now_ms().unwrap(),
        TimestampMs::new(10_000).unwrap()
    );

    // Register alpha at t = 10_000; antigravity_user_markdown_safe = false forces echo_rendered.
    let reg_alpha = broker
        .register(
            RegisterParams {
                session_id: Some("alpha".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo/app".to_owned(),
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
    assert!(reg_alpha.created);
    assert!(reg_alpha.echo_rendered);
    assert_eq!(
        reg_alpha.session.registered_at,
        TimestampMs::new(10_000).unwrap()
    );
    assert_eq!(
        reg_alpha.session.last_seen_at,
        TimestampMs::new(10_000).unwrap()
    );

    // At exact TTL boundary (t = 70_000), alpha is still active and cannot be hijacked.
    clock.advance_secs(60);
    let crate::core::QueryResponse::Sessions(listed_at_boundary) = broker
        .query(crate::core::Query::default(), None)
        .await
        .unwrap()
        .data
    else {
        panic!("expected sessions response");
    };
    assert_eq!(listed_at_boundary.len(), 1);
    assert_eq!(listed_at_boundary[0].session_id.as_str(), "alpha");

    let hijack = broker
        .register(
            RegisterParams {
                session_id: Some("alpha".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo/new".to_owned(),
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
        .await;
    assert!(matches!(
        hijack,
        Err(BrokerError::Storage(crate::storage::StorageError::Domain(
            DomainError::UnauthorizedSession { .. }
        )))
    ));

    // Advance 1ms past TTL (t = 70_001): alpha expires deterministically without sleeping.
    clock.advance_ms(1);
    let crate::core::QueryResponse::Sessions(listed_past_ttl) = broker
        .query(crate::core::Query::default(), None)
        .await
        .unwrap()
        .data
    else {
        panic!("expected sessions response");
    };
    assert!(listed_past_ttl.is_empty());

    // Reclaim alpha at t = 70_001 and register sender beta at t = 70_100.
    let reclaimed = broker
        .register(
            RegisterParams {
                session_id: Some("alpha".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo/reclaimed".to_owned(),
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
    assert!(reclaimed.created);
    assert_ne!(reclaimed.session_secret, reg_alpha.session_secret);
    assert_eq!(
        reclaimed.session.registered_at,
        TimestampMs::new(70_001).unwrap()
    );

    clock.set_millis(70_100).unwrap();
    let reg_beta = broker
        .register(
            RegisterParams {
                session_id: Some("beta".to_owned()),
                vendor: "claude-code".to_owned(),
                workspace: "/repo/reclaimed".to_owned(),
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

    // Send two messages at t = 70_500 and t = 70_600; revoke the second at t = 70_700.
    clock.set_millis(70_500).unwrap();
    let sent_keep = broker
        .send_message(
            SendMessageParams {
                from_session: Some("beta".to_owned()),
                session_secret: Some(reg_beta.session_secret.clone()),
                to_session: Some("alpha".to_owned()),
                to_filter: None,
                min_recipients: None,
                max_recipients: None,
                dry_run: false,
                thread_id: Some("clock-test".to_owned()),
                idempotency_key: None,
                body: "keep".to_owned(),
                metadata: BTreeMap::new(),
                wait_reply_seconds: None,
                ..SendMessageParams::default()
            },
            Some(&reg_beta.session.binding()),
        )
        .await
        .unwrap();
    assert_eq!(
        sent_keep.data.message.as_ref().unwrap().created_at,
        TimestampMs::new(70_500).unwrap()
    );

    clock.set_millis(70_600).unwrap();
    let sent_revoke = broker
        .send_message(
            SendMessageParams {
                from_session: Some("beta".to_owned()),
                session_secret: Some(reg_beta.session_secret.clone()),
                to_session: Some("alpha".to_owned()),
                to_filter: None,
                min_recipients: None,
                max_recipients: None,
                dry_run: false,
                thread_id: Some("clock-test".to_owned()),
                idempotency_key: None,
                body: "withdraw".to_owned(),
                metadata: BTreeMap::new(),
                wait_reply_seconds: None,
                ..SendMessageParams::default()
            },
            Some(&reg_beta.session.binding()),
        )
        .await
        .unwrap();

    clock.set_millis(70_700).unwrap();
    let revoked = broker
        .revoke_message(
            RevokeMessageParams {
                from_session: Some("beta".to_owned()),
                session_secret: Some(reg_beta.session_secret),
                message_id: sent_revoke.data.message.as_ref().unwrap().id.as_i64(),
            },
            Some(&reg_beta.session.binding()),
        )
        .await
        .unwrap()
        .data;
    assert_eq!(
        revoked.message.status,
        DeliveryStatus::Revoked {
            at: TimestampMs::new(70_700).unwrap()
        }
    );

    // Drain via wait_for_message at t = 70_900 -> delivered timestamp matches ManualClock.
    clock.set_millis(70_900).unwrap();
    let (_, drained) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("alpha".to_owned()),
                session_secret: Some(reclaimed.session_secret),
                timeout_seconds: Some(0),
                vendor: None,
                workspace: None,
                description: None,
                mode: None,
            },
            Some(&reclaimed.session.binding()),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(drained.data.messages.len(), 1);
    assert_eq!(
        drained.data.messages[0].status,
        DeliveryStatus::Delivered {
            at: TimestampMs::new(70_900).unwrap()
        }
    );
}
