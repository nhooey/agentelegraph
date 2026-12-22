use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::broker::{
    BrokerError, BrokerOptions, BrokerService, ManualClock, ResolvedStaticIdentity,
};
use crate::config::SessionsConfig;
use crate::core::{
    DeliveryState, DomainError, MAX_REGISTER_RECENT_MESSAGES, RegisterMode, SessionId,
    SessionSecret,
};
use crate::protocol::http::ListMessagesQueryParams;
use crate::protocol::mcp::{RegisterParams, SendMessageParams, WaitForMessageParams};
use crate::storage::{InMemoryStore, StorageError};

use super::shipped_display_format;

#[tokio::test(start_paused = true)]
async fn register_include_recent_messages_and_list_messages_enforce_auth_caps_and_non_destructive()
{
    let clock = ManualClock::from_millis(10_000).unwrap();
    let hank_id = SessionId::parse("hank").unwrap();
    let hank_secret = SessionSecret::parse("hank-static-secret").unwrap();
    let static_identities = BTreeMap::from([(
        hank_id.clone(),
        ResolvedStaticIdentity {
            secret: hank_secret.clone(),
            secret_env: None,
            allow_takeover: true,
            description: Some("Permanent Hank".to_owned()),
            roles: BTreeSet::new(),
            wake: None,
        },
    )]);

    let options = BrokerOptions::new(
        SessionsConfig {
            ttl_seconds: 3_600,
            max_wait_seconds: 0,
            identities: BTreeMap::new(),
        },
        shipped_display_format(),
    )
    .with_clock(Arc::new(clock.clone()))
    .with_timing_dir(None)
    .with_static_identities(static_identities);
    let broker = BrokerService::with_options(Box::new(InMemoryStore::new()), options);

    // 1. Register hank (claude-code), agnes, and eve.
    let hank_initial = broker
        .register(
            RegisterParams {
                session_id: Some("hank".to_owned()),
                vendor: "claude-code".to_owned(),
                workspace: "/repo/claude".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: Some(hank_secret.as_str().to_owned()),
                mode: Some(RegisterMode::Listen),
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(hank_initial.data.recent_messages, None);
    let initial_json = serde_json::to_value(&hank_initial).unwrap();
    assert!(initial_json.get("recent_messages").is_none());

    let agnes = broker
        .register(
            RegisterParams {
                session_id: Some("agnes".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: Some(RegisterMode::Listen),
                include_recent_messages: Some(0),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    assert_eq!(agnes.recent_messages, None);

    let eve = broker
        .register(
            RegisterParams {
                session_id: Some("eve".to_owned()),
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

    // 2. Seed 55 messages between hank and agnes (plus 2 between agnes and eve) to test capping at 50.
    for idx in 1..=55_usize {
        clock.advance_ms(10);
        let (from, secret, to) = if idx % 2 == 1 {
            ("hank", hank_secret.as_str(), "agnes")
        } else {
            ("agnes", agnes.session_secret.as_str(), "hank")
        };
        broker
            .send_message(
                SendMessageParams {
                    from_session: Some(from.to_owned()),
                    session_secret: Some(secret.to_owned()),
                    to_session: Some(to.to_owned()),
                    thread_id: Some(if idx <= 50 { "Old" } else { "Recent" }.to_owned()),
                    body: format!("msg-{idx}"),
                    ..SendMessageParams::default()
                },
                None,
            )
            .await
            .unwrap();
    }
    for idx in 1..=2_usize {
        clock.advance_ms(10);
        broker
            .send_message(
                SendMessageParams {
                    from_session: Some("agnes".to_owned()),
                    session_secret: Some(agnes.session_secret.clone()),
                    to_session: Some("eve".to_owned()),
                    thread_id: Some("Secret".to_owned()),
                    body: format!("eve-msg-{idx}"),
                    ..SendMessageParams::default()
                },
                None,
            )
            .await
            .unwrap();
    }

    // Drain hank's messages so prior inbound messages are now `delivered`, then send one fresh pending message.
    let (_, drained) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("hank".to_owned()),
                session_secret: Some(hank_secret.as_str().to_owned()),
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(drained.data.messages.len(), 27);

    clock.advance_ms(10);
    broker
        .send_message(
            SendMessageParams {
                from_session: Some("agnes".to_owned()),
                session_secret: Some(agnes.session_secret.clone()),
                to_session: Some("hank".to_owned()),
                thread_id: Some("Recent".to_owned()),
                body: "pending-after-drain".to_owned(),
                ..SendMessageParams::default()
            },
            None,
        )
        .await
        .unwrap();

    // 3. Unauthorized takeover with include_recent_messages fails without leaking history.
    let unauth_reg = broker
        .register(
            RegisterParams {
                session_id: Some("hank".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo/codex".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: Some("wrong-secret".to_owned()),
                mode: Some(RegisterMode::Listen),
                include_recent_messages: Some(10),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        unauth_reg,
        BrokerError::Storage(StorageError::Domain(
            DomainError::UnauthorizedSession { .. }
        ))
    ));

    // 4. Authorized takeover from codex requesting 100 recent messages caps at 50,
    //    returns the latest 50 ordered id ASC, includes delivered + pending, and excludes eve.
    let takeover = broker
        .register(
            RegisterParams {
                session_id: Some("hank".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo/codex".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: Some(hank_secret.as_str().to_owned()),
                mode: Some(RegisterMode::Listen),
                include_recent_messages: Some(100),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let recent = takeover
        .data
        .recent_messages
        .expect("include_recent_messages must populate recent_messages");
    assert_eq!(recent.len(), MAX_REGISTER_RECENT_MESSAGES);
    assert!(recent.windows(2).all(|w| w[0].id < w[1].id));
    assert_eq!(recent.first().unwrap().body, "msg-7");
    assert_eq!(recent.last().unwrap().body, "pending-after-drain");
    assert_eq!(
        recent.last().unwrap().status.state(),
        DeliveryState::Pending
    );
    assert!(recent.iter().all(|m| !m.body.starts_with("eve-msg")));

    // 5. BrokerService::list_messages rejects missing/wrong secret and isolates third parties.
    let missing_err = broker
        .list_messages(
            Some("hank"),
            None,
            &ListMessagesQueryParams::default(),
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        missing_err,
        BrokerError::Domain(DomainError::SessionNotBound)
    ));

    let wrong_err = broker
        .list_messages(
            Some("hank"),
            Some("wrong-secret"),
            &ListMessagesQueryParams::default(),
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        wrong_err,
        BrokerError::Domain(DomainError::UnauthorizedSession { .. })
    ));

    let eve_view = broker
        .list_messages(
            Some("eve"),
            Some(&eve.session_secret),
            &ListMessagesQueryParams {
                peer: Some("hank".to_owned()),
                ..ListMessagesQueryParams::default()
            },
            None,
        )
        .await
        .unwrap();
    assert!(eve_view.messages.is_empty());

    // 6. Reading history does NOT wake a parked listener or mutate pending delivery_state.
    let waiter_broker = broker.clone();
    let waiter_secret = hank_secret.as_str().to_owned();
    let (_, drain_pending) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("hank".to_owned()),
                session_secret: Some(hank_secret.as_str().to_owned()),
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(drain_pending.data.messages.len(), 1);
    assert_eq!(drain_pending.data.messages[0].id, recent.last().unwrap().id);
    assert!(
        drain_pending
            .data
            .rendered
            .as_deref()
            .unwrap()
            .contains("pending-after-drain")
    );

    let parked_wait = tokio::spawn(async move {
        waiter_broker
            .wait_for_message(
                WaitForMessageParams {
                    session_id: Some("hank".to_owned()),
                    session_secret: Some(waiter_secret),
                    timeout_seconds: Some(1),
                    ..WaitForMessageParams::default()
                },
                None,
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap()
    });
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert!(broker.has_active_listener(&hank_id));

    let hist = broker
        .list_messages(
            Some("hank"),
            Some(hank_secret.as_str()),
            &ListMessagesQueryParams {
                peer: Some("agnes".to_owned()),
                thread_id: Some("Recent".to_owned()),
                since_id: None,
                limit: Some(10),
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(hist.messages.len(), 6);
    assert!(broker.has_active_listener(&hank_id));

    let (_, wait_done) = tokio::time::timeout(Duration::from_secs(3), parked_wait)
        .await
        .unwrap()
        .unwrap();
    assert!(wait_done.data.timed_out);
    assert!(wait_done.data.messages.is_empty());
}
