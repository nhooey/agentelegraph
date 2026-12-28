//! Broker-level unit and integration tests for `BrokerService::query`, unified filtered sends,
//! piggybacked `CallerAwareness` envelopes, and summary-backed `health_metrics`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::broker::{
    BrokerError, BrokerOptions, BrokerService, ManualClock, ResolvedStaticIdentity,
};
use crate::channels::PushDriver;
use crate::config::{PolicyConfig, PolicyGrant, SessionsConfig};
use crate::core::{
    AckStatus, CallerAwareness, DeliveryState, DisplayFormat, DomainError, MessageFilter,
    OutboundAwarenessItem, PendingOutboundSummary, Query, QueryResponse, QuerySort, QueryView,
    RecipientStatus, RegisterMode, SessionFilter, SessionId, SessionSecret, SummaryBucket,
    SummaryGroupBy, build_caller_awareness_footer, format_caller_awareness_footer,
};
use crate::protocol::mcp::{
    AckMessageParams, RegisterParams, RevokeMessageParams, SendMessageParams, WaitForMessageParams,
};
use crate::storage::sqlite::SqliteStore;

use super::shipped_display_format;

fn sqlite_broker(
    clock: &ManualClock,
    ttl_seconds: u64,
    display: DisplayFormat,
    policy: PolicyConfig,
    static_identities: BTreeMap<SessionId, ResolvedStaticIdentity>,
) -> BrokerService {
    let options = BrokerOptions::new(
        SessionsConfig {
            ttl_seconds,
            max_wait_seconds: 0,
            identities: BTreeMap::new(),
        },
        display,
    )
    .with_clock(Arc::new(clock.clone()))
    .with_timing_dir(None)
    .with_policy(policy)
    .with_static_identities(static_identities);
    BrokerService::with_options(Box::new(SqliteStore::open_in_memory().unwrap()), options)
}

async fn register_peer(
    broker: &BrokerService,
    session_id: &str,
    vendor: &str,
    workspace: &str,
    mode: RegisterMode,
    secret: Option<&str>,
) -> (SessionId, String) {
    let env = broker
        .register(
            RegisterParams {
                session_id: Some(session_id.to_owned()),
                vendor: vendor.to_owned(),
                workspace: workspace.to_owned(),
                description: Some(format!("desc-{session_id}")),
                supports_claude_channel: Some(false),
                session_secret: secret.map(ToOwned::to_owned),
                mode: Some(mode),
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    (env.data.session.session_id, env.data.session_secret)
}

#[tokio::test(start_paused = true)]
async fn query_covers_all_views_live_liveness_and_non_destructive_peeks() {
    let clock = ManualClock::from_millis(1_000_000).unwrap();
    let broker = sqlite_broker(
        &clock,
        60,
        shipped_display_format(),
        PolicyConfig::default(),
        BTreeMap::new(),
    );

    let (stale_id, _) = register_peer(
        &broker,
        "worker-stale",
        "opencode",
        "/repos/app",
        RegisterMode::OnDemand,
        None,
    )
    .await;

    // Advance past 60s TTL so `worker-stale` expires before the live peers register.
    clock.advance_secs(120);
    let (coord_id, _) = register_peer(
        &broker,
        "coord",
        "codex",
        "/repos/app",
        RegisterMode::Listen,
        None,
    )
    .await;
    let (push_id, _) = register_peer(
        &broker,
        "worker-push",
        "claude-code",
        "/repos/app",
        RegisterMode::Listen,
        None,
    )
    .await;
    let (idle_id, _) = register_peer(
        &broker,
        "worker-idle",
        "codex",
        "/repos/app",
        RegisterMode::OnDemand,
        None,
    )
    .await;

    // Attach a LocalEventBridge push channel to `worker-push`.
    let (push_tx, mut push_rx) = mpsc::channel(8);
    broker
        .push_channels()
        .register(push_id.clone(), PushDriver::LocalEventBridge(push_tx));

    // Queue pending messages: one to `worker-push` (named thread) and one to `worker-idle` (unthreaded).
    clock.advance_secs(5);
    let m_push = broker
        .send_message(
            SendMessageParams {
                to_session: Some("worker-push".to_owned()),
                thread_id: Some("plan-04".to_owned()),
                body: "SECRET_PUSH_BODY".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&coord_id)),
        )
        .await
        .unwrap()
        .data
        .message
        .unwrap()
        .id;
    let _pushed_event = push_rx.recv().await.expect("initial send pushes once");

    clock.advance_secs(5);
    let m_idle = broker
        .send_message(
            SendMessageParams {
                to_session: Some("worker-idle".to_owned()),
                body: "SECRET_IDLE_BODY".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&coord_id)),
        )
        .await
        .unwrap()
        .data
        .message
        .unwrap()
        .id;

    // Send and immediately revoke a third message to `worker-stale`.
    clock.advance_secs(5);
    let m_revoked = broker
        .send_message(
            SendMessageParams {
                to_session: Some("worker-stale".to_owned()),
                thread_id: Some("plan-04".to_owned()),
                body: "retracted".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&coord_id)),
        )
        .await
        .unwrap()
        .data
        .message
        .unwrap()
        .id;
    broker
        .revoke_message(
            RevokeMessageParams {
                message_id: m_revoked.as_i64(),
                from_session: None,
                session_secret: None,
            },
            Some(&super::bound(&coord_id)),
        )
        .await
        .unwrap();

    // Park a live WakeupHub waiter on `coord` so both WakeupHub and PushChannelRegistry feed `active_listeners`.
    let cancel_coord = CancellationToken::new();
    let waiter_broker = broker.clone();
    let waiter_coord_id = coord_id.clone();
    let waiter_cancel = cancel_coord.clone();
    let coord_waiter = tokio::spawn(async move {
        waiter_broker
            .wait_for_message(
                WaitForMessageParams {
                    timeout_seconds: Some(-1),
                    ..WaitForMessageParams::default()
                },
                Some(&super::bound(&waiter_coord_id)),
                None,
                waiter_cancel,
            )
            .await
            .unwrap()
    });
    while !broker.hub.has_active_waiter(&coord_id) {
        tokio::task::yield_now().await;
    }

    assert_eq!(
        broker.active_listeners(),
        BTreeSet::from([coord_id.clone(), push_id.clone()])
    );

    // 1. QueryView::Sessions: default excludes stale, classifies Listening vs Idle live.
    let sessions_env = broker
        .query(Query::default(), Some(&coord_id))
        .await
        .unwrap();
    let QueryResponse::Sessions(session_rows) = sessions_env.data else {
        panic!("expected Sessions response");
    };
    let session_statuses: Vec<(&str, RecipientStatus)> = session_rows
        .iter()
        .map(|row| (row.session_id.as_str(), row.status))
        .collect();
    assert_eq!(
        session_statuses,
        vec![
            ("coord", RecipientStatus::Listening),
            ("worker-idle", RecipientStatus::Idle),
            ("worker-push", RecipientStatus::Listening),
        ]
    );

    let stale_env = broker
        .query(
            Query::sessions(SessionFilter {
                status: vec![RecipientStatus::Stale],
                ..SessionFilter::default()
            }),
            None,
        )
        .await
        .unwrap();
    assert_eq!(stale_env.caller_awareness, None);
    let QueryResponse::Sessions(stale_rows) = stale_env.data else {
        panic!("expected Sessions response");
    };
    assert_eq!(stale_rows.len(), 1);
    assert_eq!(stale_rows[0].session_id, stale_id);
    assert_eq!(stale_rows[0].status, RecipientStatus::Stale);

    // 2. QueryView::Messages: joins live sender/recipient status, respects include_body = false.
    let msgs_env = broker
        .query(
            Query {
                view: QueryView::Messages,
                messages: Some(MessageFilter {
                    state: vec![DeliveryState::Pending],
                    ..MessageFilter::default()
                }),
                sort: Some(QuerySort::CreatedAsc),
                include_body: false,
                ..Query::default()
            },
            Some(&coord_id),
        )
        .await
        .unwrap();
    let QueryResponse::Messages(msg_rows) = msgs_env.data else {
        panic!("expected Messages response");
    };
    assert_eq!(msg_rows.len(), 2);
    assert_eq!(msg_rows[0].id, m_push);
    assert_eq!(msg_rows[0].body, None);
    assert_eq!(msg_rows[0].sender_status, Some(RecipientStatus::Listening));
    assert_eq!(
        msg_rows[0].recipient_status,
        Some(RecipientStatus::Listening)
    );
    assert_eq!(msg_rows[1].id, m_idle);
    assert_eq!(msg_rows[1].recipient_status, Some(RecipientStatus::Idle));

    // 3. QueryView::Threads: aggregates named thread ("plan-04") and unthreaded pair cleanly.
    let threads_env = broker
        .query(Query::threads(MessageFilter::default()), None)
        .await
        .unwrap();
    let QueryResponse::Threads(threads) = threads_env.data else {
        panic!("expected Threads response");
    };
    assert_eq!(threads.len(), 2);
    let plan_thread = threads
        .iter()
        .find(|t| t.thread_id.as_deref() == Some("plan-04"))
        .expect("named thread must be present");
    assert_eq!(plan_thread.message_count, 2);
    assert_eq!(plan_thread.pending_count, 1);
    assert_eq!(plan_thread.revoked_count, 1);

    // 4. QueryView::Summary: CountsByState and CountsByVendor.
    let state_env = broker
        .query(Query::summary(SummaryGroupBy::CountsByState), None)
        .await
        .unwrap();
    let QueryResponse::Summary(state_buckets) = state_env.data else {
        panic!("expected Summary response");
    };
    assert_eq!(
        state_buckets,
        vec![
            SummaryBucket {
                key: "pending".to_owned(),
                count: 2,
            },
            SummaryBucket {
                key: "revoked".to_owned(),
                count: 1,
            },
        ]
    );

    // 5. Validation errors fail cleanly before touching storage.
    let bad_limit = broker
        .query(
            Query {
                limit: Some(0),
                ..Query::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        bad_limit,
        BrokerError::Domain(DomainError::InvalidQueryLimit { limit: 0, .. })
    ));

    // 6. Non-destructive peek invariants: zero extra push events, parked waiter undisturbed,
    //    and pending messages remain drainable afterwards.
    assert!(
        push_rx.try_recv().is_err(),
        "query must never trigger PushChannelRegistry notifications"
    );
    assert!(
        broker.hub.has_active_waiter(&coord_id),
        "query must never disturb parked WakeupHub waiters"
    );

    let (_, drained_push) = broker
        .wait_for_message(
            WaitForMessageParams {
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&super::bound(&push_id)),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(drained_push.data.messages.len(), 1);
    assert_eq!(drained_push.data.messages[0].id, m_push);

    let (_, drained_idle) = broker
        .wait_for_message(
            WaitForMessageParams {
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&super::bound(&idle_id)),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(drained_idle.data.messages.len(), 1);
    assert_eq!(drained_idle.data.messages[0].id, m_idle);

    cancel_coord.cancel();
    let (_, coord_done) = tokio::time::timeout(Duration::from_secs(1), coord_waiter)
        .await
        .unwrap()
        .unwrap();
    assert!(coord_done.data.cancelled);
}

#[tokio::test(start_paused = true)]
async fn filtered_send_uses_sqlite_session_selector_guards_and_policy_atomically() {
    let clock = ManualClock::from_millis(500_000).unwrap();
    let static_identities = BTreeMap::from([
        (
            SessionId::parse("coord").unwrap(),
            ResolvedStaticIdentity {
                secret: SessionSecret::parse("coord-secret").unwrap(),
                secret_env: None,
                allow_takeover: true,
                description: None,
                roles: BTreeSet::from(["coordinator".to_owned()]),
                wake: None,
            },
        ),
        (
            SessionId::parse("worker-fast").unwrap(),
            ResolvedStaticIdentity {
                secret: SessionSecret::parse("fast-secret").unwrap(),
                secret_env: None,
                allow_takeover: true,
                description: None,
                roles: BTreeSet::from(["worker".to_owned()]),
                wake: None,
            },
        ),
        (
            SessionId::parse("worker-slow").unwrap(),
            ResolvedStaticIdentity {
                secret: SessionSecret::parse("slow-secret").unwrap(),
                secret_env: None,
                allow_takeover: true,
                description: None,
                roles: BTreeSet::from(["worker".to_owned()]),
                wake: None,
            },
        ),
        (
            SessionId::parse("worker-exited").unwrap(),
            ResolvedStaticIdentity {
                secret: SessionSecret::parse("exited-secret").unwrap(),
                secret_env: None,
                allow_takeover: true,
                description: None,
                roles: BTreeSet::from(["worker".to_owned()]),
                wake: None,
            },
        ),
        (
            SessionId::parse("vault").unwrap(),
            ResolvedStaticIdentity {
                secret: SessionSecret::parse("vault-secret").unwrap(),
                secret_env: None,
                allow_takeover: true,
                description: None,
                roles: BTreeSet::from(["secrets".to_owned()]),
                wake: None,
            },
        ),
    ]);
    let policy = PolicyConfig {
        enforce: true,
        grants: vec![PolicyGrant {
            from: vec!["role:coordinator".to_owned()],
            to: vec!["role:worker".to_owned()],
            broadcast: true,
        }],
    };
    let broker = sqlite_broker(
        &clock,
        300,
        shipped_display_format(),
        policy,
        static_identities,
    );

    let (slow_id, _) = register_peer(
        &broker,
        "worker-slow",
        "codex",
        "/repos/fleet",
        RegisterMode::OnDemand,
        Some("slow-secret"),
    )
    .await;
    let (exited_id, _) = register_peer(
        &broker,
        "worker-exited",
        "codex",
        "/repos/fleet",
        RegisterMode::Listen,
        Some("exited-secret"),
    )
    .await;
    broker
        .cancel_waiter_and_mark_exited(&exited_id)
        .await
        .unwrap();

    // Advance 45s before registering `worker-fast`, `coord`, and `vault` so `last_seen_within_seconds: 15`
    // distinguishes `worker-fast` from `worker-slow`.
    clock.advance_secs(45);
    let (coord_id, _) = register_peer(
        &broker,
        "coord",
        "codex",
        "/repos/fleet",
        RegisterMode::SendOnly,
        Some("coord-secret"),
    )
    .await;
    let (fast_id, _) = register_peer(
        &broker,
        "worker-fast",
        "claude-code",
        "/repos/fleet",
        RegisterMode::Listen,
        Some("fast-secret"),
    )
    .await;
    let (vault_id, _) = register_peer(
        &broker,
        "vault",
        "codex",
        "/repos/fleet",
        RegisterMode::OnDemand,
        Some("vault-secret"),
    )
    .await;

    // Park a live WakeupHub listener on `worker-fast`.
    let waiter_broker = broker.clone();
    let waiter_fast_id = fast_id.clone();
    let fast_waiter = tokio::spawn(async move {
        waiter_broker
            .wait_for_message(
                WaitForMessageParams {
                    timeout_seconds: Some(-1),
                    ..WaitForMessageParams::default()
                },
                Some(&super::bound(&waiter_fast_id)),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap()
    });
    while !broker.hub.has_active_waiter(&fast_id) {
        tokio::task::yield_now().await;
    }

    // 1. Policy denies any broadcast whose SessionSelector matches `vault`, atomically with zero writes.
    let policy_err = broker
        .send_message(
            SendMessageParams {
                to_filter: Some(SessionFilter {
                    workspace: Some("*/fleet".to_owned()),
                    ..SessionFilter::default()
                }),
                max_recipients: Some(5),
                body: "blocked broadcast".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&coord_id)),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        policy_err,
        BrokerError::Domain(DomainError::PolicyDenied { .. })
    ));

    // 2. Count guard rejects when `worker-*` matches 2 workers (`worker-fast`, `worker-slow`) > max 1.
    let guard_err = broker
        .send_message(
            SendMessageParams {
                to_filter: Some(SessionFilter {
                    session_id: Some("worker-*".to_owned()),
                    ..SessionFilter::default()
                }),
                max_recipients: Some(1),
                body: "too many".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&coord_id)),
        )
        .await
        .unwrap_err();
    let BrokerError::Domain(DomainError::RecipientCountGuardFailed {
        matched_count,
        matched_sessions,
        ..
    }) = guard_err
    else {
        panic!("expected RecipientCountGuardFailed, got {guard_err:?}");
    };
    assert_eq!(matched_count, 2);
    assert_eq!(matched_sessions, vec!["worker-fast", "worker-slow"]);

    // 3. `last_seen_within_seconds: 15` + `dry_run: true` narrows strictly to `worker-fast` without writing.
    let dry = broker
        .send_message(
            SendMessageParams {
                to_filter: Some(SessionFilter {
                    session_id: Some("worker-*".to_owned()),
                    last_seen_within_seconds: Some(15),
                    ..SessionFilter::default()
                }),
                max_recipients: Some(2),
                dry_run: true,
                body: "dry check".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&coord_id)),
        )
        .await
        .unwrap();
    assert!(dry.data.dry_run);
    assert_eq!(dry.data.matched_sessions, Some(vec![fast_id.clone()]));
    assert!(dry.data.deliveries.is_none());

    // 4. Live send with `status: [Listening]` targets only `worker-fast` and wakes its parked waiter.
    let live = broker
        .send_message(
            SendMessageParams {
                to_filter: Some(SessionFilter {
                    session_id: Some("worker-*".to_owned()),
                    status: vec![RecipientStatus::Listening],
                    ..SessionFilter::default()
                }),
                min_recipients: Some(1),
                max_recipients: Some(2),
                body: "wake listening worker".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&coord_id)),
        )
        .await
        .unwrap();
    let deliveries = live.data.deliveries.as_ref().unwrap();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].message.to_session, fast_id);
    assert_eq!(deliveries[0].recipient_status, RecipientStatus::Listening);
    assert!(
        !deliveries[0].message.status.is_pending(),
        "in-broker handoff must report active-waiter delivery immediately"
    );
    assert_eq!(
        live.caller_awareness, None,
        "immediately delivered send must not attach pending_outbound"
    );

    let (_, fast_received) = tokio::time::timeout(Duration::from_secs(1), fast_waiter)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fast_received.data.messages.len(), 1);
    assert_eq!(
        fast_received.data.messages[0].body.as_deref(),
        Some("wake listening worker")
    );

    // 5. Explicit `status: [Stale]` matches cleanly exited `worker-exited` and reports Stale delivery status.
    let stale_send = broker
        .send_message(
            SendMessageParams {
                to_filter: Some(SessionFilter {
                    session_id: Some("worker-*".to_owned()),
                    status: vec![RecipientStatus::Stale],
                    ..SessionFilter::default()
                }),
                max_recipients: Some(2),
                body: "for relaunch".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&coord_id)),
        )
        .await
        .unwrap();
    let stale_deliveries = stale_send.data.deliveries.as_ref().unwrap();
    assert_eq!(stale_deliveries.len(), 1);
    assert_eq!(stale_deliveries[0].message.to_session, exited_id);
    assert_eq!(stale_deliveries[0].recipient_status, RecipientStatus::Stale);

    // Confirm `worker-slow` and `vault` received zero messages throughout.
    for untouched in [&slow_id, &vault_id] {
        let (_, drained) = broker
            .wait_for_message(
                WaitForMessageParams {
                    timeout_seconds: Some(0),
                    ..WaitForMessageParams::default()
                },
                Some(&super::bound(untouched)),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(drained.data.messages.is_empty());
    }
}

#[tokio::test]
async fn piggybacked_caller_awareness_across_all_commands_respects_config_live_liveness_and_zero_noise()
 {
    let clock = ManualClock::from_millis(2_000_000).unwrap();
    let display = DisplayFormat {
        outbound_unread_footer: true,
        outbound_unread_min_age_seconds: 10,
        outbound_unread_max_items: 2,
        inbound_unread_footer: true,
        ..shipped_display_format()
    };
    let broker = sqlite_broker(
        &clock,
        60,
        display.clone(),
        PolicyConfig::default(),
        BTreeMap::new(),
    );

    // 1. Clean initial state produces zero caller_awareness and zero footer noise.
    let stale_peer_reg = broker
        .register(
            RegisterParams {
                session_id: Some("peer-stale".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repos/app".to_owned(),
                supports_claude_channel: Some(false),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(stale_peer_reg.caller_awareness, None);
    assert_eq!(
        stale_peer_reg.data.rendered.as_deref(),
        Some("📡 ❯ 🤖·`peer-stale` listening for inbound messages")
    );

    // Expire `peer-stale` (> 60s TTL), then register `coord` (codex, echoing), `prog` (claude-code,
    // programmatic), `peer-listen` (push channel), and `peer-idle`.
    clock.advance_secs(120);
    let (coord_id, coord_secret) = register_peer(
        &broker,
        "coord",
        "codex",
        "/repos/app",
        RegisterMode::Listen,
        None,
    )
    .await;
    let (prog_id, _) = register_peer(
        &broker,
        "prog",
        "claude-code",
        "/repos/app",
        RegisterMode::OnDemand,
        None,
    )
    .await;
    let (listen_id, _) = register_peer(
        &broker,
        "peer-listen",
        "claude-code",
        "/repos/app",
        RegisterMode::Listen,
        None,
    )
    .await;
    let (idle_id, _) = register_peer(
        &broker,
        "peer-idle",
        "codex",
        "/repos/app",
        RegisterMode::OnDemand,
        None,
    )
    .await;

    let (push_tx, _push_rx) = mpsc::channel(8);
    broker
        .push_channels()
        .register(listen_id.clone(), PushDriver::LocalEventBridge(push_tx));

    // Empty poll and query omit `caller_awareness` cleanly.
    let empty_q = broker
        .query(Query::default(), Some(&coord_id))
        .await
        .unwrap();
    assert_eq!(empty_q.caller_awareness, None);
    let empty_q_json = serde_json::to_value(&empty_q).unwrap();
    assert!(empty_q_json.get("caller_awareness").is_none());

    // 2. Seed 3 older pending outbound messages from `coord` (ages 40s, 30s, 15s at inspection)
    //    plus 1 young outbound (age 2s, filtered out by min_age_seconds = 10), plus 1 inbound to `coord`.
    let m1 = broker
        .send_message(
            SendMessageParams {
                to_session: Some("peer-listen".to_owned()),
                thread_id: Some("alpha".to_owned()),
                body: "first".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&coord_id)),
        )
        .await
        .unwrap()
        .data
        .message
        .unwrap()
        .id;
    clock.advance_secs(10);
    let m2 = broker
        .send_message(
            SendMessageParams {
                to_session: Some("peer-idle".to_owned()),
                thread_id: Some("beta".to_owned()),
                body: "second".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&coord_id)),
        )
        .await
        .unwrap()
        .data
        .message
        .unwrap()
        .id;
    clock.advance_secs(15);
    let m3 = broker
        .send_message(
            SendMessageParams {
                to_session: Some("peer-stale".to_owned()),
                body: "third".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&coord_id)),
        )
        .await
        .unwrap()
        .data
        .message
        .unwrap()
        .id;
    clock.advance_secs(13);
    // Send 1 inbound message from `peer-idle` to `coord` (for mid-turn pending_inbound_count = 1).
    let inbound_for_coord = broker
        .send_message(
            SendMessageParams {
                to_session: Some("coord".to_owned()),
                body: "heads up".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&idle_id)),
        )
        .await
        .unwrap()
        .data
        .message
        .unwrap()
        .id;
    // Young outbound from `coord` (will be 2s old at inspection, below min_age_seconds = 10).
    let m_young = broker
        .send_message(
            SendMessageParams {
                to_session: Some("peer-idle".to_owned()),
                body: "fresh".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&coord_id)),
        )
        .await
        .unwrap();
    // Even on `send_message` itself, `coord` sees all 4 pending outbound messages (including
    // `m_young`) immediately in structured JSON plus 1 pending inbound, while its echoing
    // `rendered` card ends with the exact structured awareness footer.
    let send_awareness = m_young
        .caller_awareness
        .as_ref()
        .expect("send_message must attach caller_awareness");
    assert_eq!(send_awareness.pending_outbound_total, 4);
    assert_eq!(send_awareness.pending_outbound_aged_total, Some(3));
    assert_eq!(send_awareness.pending_inbound_count, 1);
    let send_footer_ir = build_caller_awareness_footer(send_awareness, &display).unwrap();
    assert_eq!(send_footer_ir.pending_inbound_count, Some(1));
    assert_eq!(send_footer_ir.outbound.as_ref().unwrap().total_count, 3);
    assert_eq!(send_footer_ir.outbound.as_ref().unwrap().overflow_count, 1);
    let expected_send_footer = format_caller_awareness_footer(send_awareness, &display).unwrap();
    assert!(
        m_young
            .data
            .rendered
            .as_deref()
            .unwrap()
            .ends_with(&format!("\n\n{expected_send_footer}"))
    );

    // Advance 2s so ages are: m1=40s, m2=30s, m3=15s, m_young=2s (< 10s).
    clock.advance_secs(2);

    // 3. `query` piggybacks bounded oldest-first awareness with live Listening/Idle/Stale recipient statuses.
    let q_env = broker
        .query(Query::default(), Some(&coord_id))
        .await
        .unwrap();
    let expected_awareness = CallerAwareness {
        pending_outbound: vec![
            PendingOutboundSummary {
                message_id: m1,
                to_session: listen_id.clone(),
                thread_id: Some("alpha".to_owned()),
                delivery_state: DeliveryState::Pending,
                age_seconds: 40,
                recipient_status: Some(RecipientStatus::Listening),
                unread_alert_in_seconds: Some(260),
            },
            PendingOutboundSummary {
                message_id: m2,
                to_session: idle_id.clone(),
                thread_id: Some("beta".to_owned()),
                delivery_state: DeliveryState::Pending,
                age_seconds: 30,
                recipient_status: Some(RecipientStatus::Idle),
                unread_alert_in_seconds: Some(270),
            },
        ],
        pending_outbound_total: 4,
        pending_outbound_aged_total: Some(3),
        pending_inbound_count: 1,
        resolved_outbound: Vec::new(),
    };
    assert_eq!(q_env.caller_awareness.as_ref(), Some(&expected_awareness));

    // 4. `register` refresh carries identical awareness and attaches footer to `rendered`.
    let reg_refresh = broker
        .register(
            RegisterParams {
                session_id: Some("coord".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repos/app".to_owned(),
                supports_claude_channel: Some(false),
                session_secret: Some(coord_secret),
                mode: Some(RegisterMode::Listen),
                ..RegisterParams::default()
            },
            Some(&super::bound(&coord_id)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        reg_refresh.caller_awareness.as_ref(),
        Some(&expected_awareness)
    );
    let expected_reg_footer =
        format_caller_awareness_footer(&expected_awareness, &display).unwrap();
    assert!(
        reg_refresh
            .data
            .rendered
            .as_deref()
            .unwrap()
            .ends_with(&format!("\n\n{expected_reg_footer}"))
    );

    // 5. `revoke_message` removes m1 so m2 (Idle) and m3 (Stale) shift into the top-2 window.
    let revoked = broker
        .revoke_message(
            RevokeMessageParams {
                message_id: m1.as_i64(),
                from_session: None,
                session_secret: None,
            },
            Some(&super::bound(&coord_id)),
        )
        .await
        .unwrap();
    let revoke_awareness = revoked
        .caller_awareness
        .as_ref()
        .expect("revoke must attach updated caller_awareness");
    assert_eq!(revoke_awareness.pending_outbound_total, 3);
    assert_eq!(revoke_awareness.pending_outbound_aged_total, Some(2));
    assert_eq!(revoke_awareness.pending_inbound_count, 1);
    assert_eq!(
        revoke_awareness
            .pending_outbound
            .iter()
            .map(|item| (item.message_id, item.recipient_status))
            .collect::<Vec<_>>(),
        vec![
            (m2, Some(RecipientStatus::Idle)),
            (m3, Some(RecipientStatus::Stale)),
        ]
    );
    let revoke_footer = format_caller_awareness_footer(revoke_awareness, &display).unwrap();
    assert!(
        revoked
            .data
            .rendered
            .as_deref()
            .unwrap()
            .ends_with(&format!("\n\n{revoke_footer}"))
    );

    // 6. `wait_for_message` drains `coord`'s inbound message -> `pending_inbound_count` drops to 0
    //    while pending outbound awareness remains visible and appended to `rendered`.
    let (_, waited) = broker
        .wait_for_message(
            WaitForMessageParams {
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&super::bound(&coord_id)),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(waited.data.messages.len(), 1);
    assert_eq!(waited.data.messages[0].id, inbound_for_coord);
    let wait_awareness = waited
        .caller_awareness
        .as_ref()
        .expect("wait_for_message must keep outbound awareness");
    assert_eq!(wait_awareness.pending_outbound_total, 3);
    assert_eq!(wait_awareness.pending_outbound_aged_total, Some(2));
    assert_eq!(wait_awareness.pending_inbound_count, 0);
    let wait_footer_ir = build_caller_awareness_footer(wait_awareness, &display).unwrap();
    assert_eq!(wait_footer_ir.pending_inbound_count, None);
    let wait_outbound = wait_footer_ir.outbound.as_ref().unwrap();
    assert_eq!(wait_outbound.total_count, 2);
    assert_eq!(wait_outbound.overflow_count, 0);
    assert_eq!(
        wait_outbound.items,
        vec![
            OutboundAwarenessItem {
                message_id: m2,
                to_session: idle_id.clone(),
                thread_id: Some("beta".to_owned()),
                delivery_state: DeliveryState::Pending,
                recipient_status: Some(RecipientStatus::Idle),
                age_seconds: 30,
                unread_alert_in_seconds: Some(270),
            },
            OutboundAwarenessItem {
                message_id: m3,
                to_session: SessionId::parse("peer-stale").unwrap(),
                thread_id: None,
                delivery_state: DeliveryState::Pending,
                recipient_status: Some(RecipientStatus::Stale),
                age_seconds: 15,
                unread_alert_in_seconds: Some(285),
            },
        ]
    );
    let wait_footer = format_caller_awareness_footer(wait_awareness, &display).unwrap();
    assert!(
        waited
            .data
            .rendered
            .as_deref()
            .unwrap()
            .ends_with(&format!("\n\n{wait_footer}"))
    );

    // 7. `ack_message` attaches `caller_awareness` to the acknowledging recipient's envelope.
    let acked = broker
        .ack_message(
            AckMessageParams {
                message_id: inbound_for_coord.as_i64(),
                status: AckStatus::Accepted,
                note: Some("on it".to_owned()),
                session_id: None,
                session_secret: None,
            },
            Some(&super::bound(&coord_id)),
        )
        .await
        .unwrap();
    assert_eq!(acked.caller_awareness.as_ref(), Some(wait_awareness));

    // 8. Programmatic harness (`claude-code`, `echo_rendered == false`) gets structured
    //    `caller_awareness` while keeping `rendered: None`.
    broker
        .send_message(
            SendMessageParams {
                to_session: Some("prog".to_owned()),
                body: "for programmatic peer".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&coord_id)),
        )
        .await
        .unwrap();
    let prog_send = broker
        .send_message(
            SendMessageParams {
                to_session: Some("peer-idle".to_owned()),
                body: "from prog".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&prog_id)),
        )
        .await
        .unwrap();
    assert!(!prog_send.data.echo_rendered);
    assert_eq!(prog_send.data.rendered, None);
    let prog_awareness = prog_send
        .caller_awareness
        .as_ref()
        .expect("programmatic peer must receive immediate caller_awareness JSON");
    assert_eq!(prog_awareness.pending_inbound_count, 1);
    assert_eq!(prog_awareness.pending_outbound_total, 1);
    assert_eq!(prog_awareness.pending_outbound.len(), 1);
    assert_eq!(prog_awareness.pending_outbound[0].age_seconds, 0);
    // Human footer suppresses the 0s outbound item under min_age_seconds = 10 while keeping inbound.
    let prog_footer = build_caller_awareness_footer(prog_awareness, &display).unwrap();
    assert_eq!(prog_footer.outbound, None);
    assert_eq!(prog_footer.pending_inbound_count, Some(1));

    // 9. Disabling footers via DisplayFormat suppresses disabled channels and collapses cleanly to None.
    for (outbound_on, inbound_on, expect_outbound, expect_inbound) in [
        (false, false, false, false),
        (false, true, false, true),
        (true, false, true, false),
    ] {
        let cfg_clock = ManualClock::from_millis(100_000).unwrap();
        let cfg_display = DisplayFormat {
            outbound_unread_footer: outbound_on,
            inbound_unread_footer: inbound_on,
            outbound_unread_min_age_seconds: 0,
            ..shipped_display_format()
        };
        let cfg_broker = sqlite_broker(
            &cfg_clock,
            60,
            cfg_display,
            PolicyConfig::default(),
            BTreeMap::new(),
        );
        let (a_id, _) = register_peer(
            &cfg_broker,
            "a",
            "codex",
            "/repo",
            RegisterMode::OnDemand,
            None,
        )
        .await;
        let (b_id, _) = register_peer(
            &cfg_broker,
            "b",
            "codex",
            "/repo",
            RegisterMode::OnDemand,
            None,
        )
        .await;
        cfg_broker
            .send_message(
                SendMessageParams {
                    to_session: Some("b".to_owned()),
                    body: "out".to_owned(),
                    ..SendMessageParams::default()
                },
                Some(&super::bound(&a_id)),
            )
            .await
            .unwrap();
        cfg_broker
            .send_message(
                SendMessageParams {
                    to_session: Some("a".to_owned()),
                    body: "in".to_owned(),
                    ..SendMessageParams::default()
                },
                Some(&super::bound(&b_id)),
            )
            .await
            .unwrap();

        let awareness = cfg_broker
            .compute_caller_awareness(&a_id, cfg_clock.current())
            .await
            .unwrap();
        if !expect_outbound && !expect_inbound {
            assert_eq!(awareness, None);
        } else {
            let a = awareness.expect("enabled channel must populate awareness");
            assert_eq!(a.pending_outbound_total > 0, expect_outbound);
            assert_eq!(a.pending_inbound_count > 0, expect_inbound);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn health_metrics_uses_summary_queries_for_active_sessions_and_pending_messages() {
    let clock = ManualClock::from_millis(1_000_000).unwrap();
    let broker = sqlite_broker(
        &clock,
        60,
        shipped_display_format(),
        PolicyConfig::default(),
        BTreeMap::new(),
    );

    let initial = broker.health_metrics().await.unwrap();
    assert_eq!(initial.active_sessions, 0);
    assert_eq!(initial.pending_messages, 0);
    assert_eq!(initial.channel_subscribers, 0);

    // Register one session that will expire and one older session that stays active via PushDriver.
    let (_expired_id, _) = register_peer(
        &broker,
        "expired-peer",
        "opencode",
        "/repo",
        RegisterMode::OnDemand,
        None,
    )
    .await;
    let (push_old_id, _) = register_peer(
        &broker,
        "push-old",
        "claude-code",
        "/repo",
        RegisterMode::Listen,
        None,
    )
    .await;
    let (tx, _rx) = mpsc::channel(4);
    broker
        .push_channels()
        .register(push_old_id, PushDriver::LocalEventBridge(tx));

    clock.advance_secs(120);
    let (codex_id, _) = register_peer(
        &broker,
        "codex-active",
        "codex",
        "/repo",
        RegisterMode::OnDemand,
        None,
    )
    .await;
    let (agy_id, _) = register_peer(
        &broker,
        "agy-active",
        "antigravity",
        "/repo",
        RegisterMode::OnDemand,
        None,
    )
    .await;
    let (exited_id, _) = register_peer(
        &broker,
        "exited-peer",
        "codex",
        "/repo",
        RegisterMode::Listen,
        None,
    )
    .await;
    broker
        .cancel_waiter_and_mark_exited(&exited_id)
        .await
        .unwrap();

    // Queue 3 messages: leave 1 pending, deliver 1, revoke 1.
    broker
        .send_message(
            SendMessageParams {
                to_session: Some("agy-active".to_owned()),
                body: "stays pending".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&codex_id)),
        )
        .await
        .unwrap();
    broker
        .send_message(
            SendMessageParams {
                to_session: Some("codex-active".to_owned()),
                body: "gets delivered".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&agy_id)),
        )
        .await
        .unwrap();
    broker
        .wait_for_message(
            WaitForMessageParams {
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&super::bound(&codex_id)),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let to_revoke = broker
        .send_message(
            SendMessageParams {
                to_session: Some("agy-active".to_owned()),
                body: "gets revoked".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&codex_id)),
        )
        .await
        .unwrap()
        .data
        .message
        .unwrap()
        .id;
    broker
        .revoke_message(
            RevokeMessageParams {
                message_id: to_revoke.as_i64(),
                from_session: None,
                session_secret: None,
            },
            Some(&super::bound(&codex_id)),
        )
        .await
        .unwrap();

    // Active sessions: `push-old` (live listener), `codex-active`, `agy-active` = 3
    // (`expired-peer` and `exited-peer` excluded). Pending messages: 1.
    let metrics = broker.health_metrics().await.unwrap();
    assert_eq!(metrics.active_sessions, 3);
    assert_eq!(metrics.pending_messages, 1);
    assert_eq!(metrics.channel_subscribers, 1);
}

#[tokio::test]
async fn send_message_three_way_unread_alert_semantics_and_awareness_countdown() {
    use crate::config::{MessagesConfig, load_shipped_defaults};
    use crate::core::{MessageId, SessionFilter, TimestampMs};

    let ts = |ms: i64| TimestampMs::new(ms).unwrap();
    let clock = ManualClock::new(ts(1_000_000));
    let config = load_shipped_defaults().unwrap().config;
    let mut display = config.display.clone();
    display.outbound_unread_min_age_seconds = 0;

    // Broker with configured default_unread_alert_after_seconds = 120.
    let messages_cfg = MessagesConfig {
        default_unread_alert_after_seconds: 120,
        ..MessagesConfig::default()
    };
    let broker = BrokerService::with_options(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        BrokerOptions::new(config.sessions.clone(), display.clone())
            .with_messages_config(messages_cfg)
            .with_clock(Arc::new(clock.clone()))
            .with_timing_dir(None),
    );

    for (id, vendor) in [
        ("sender", "codex"),
        ("peer-a", "codex"),
        ("peer-b", "codex"),
    ] {
        broker
            .register(
                RegisterParams {
                    session_id: Some(id.to_owned()),
                    vendor: vendor.to_owned(),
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
    }
    let sender_id = SessionId::parse("sender").unwrap();

    // 1. Omitted (None) uses broker default (120s -> 1_120_000).
    let m_default = broker
        .send_message(
            SendMessageParams {
                to_session: Some("peer-a".to_owned()),
                body: "uses default".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&sender_id)),
        )
        .await
        .unwrap()
        .data
        .message
        .unwrap();
    assert_eq!(m_default.unread_alert_at, Some(ts(1_120_000)));

    // 2. Explicit 0 disables alert even when broker default is 120s.
    let m_disabled = broker
        .send_message(
            SendMessageParams {
                to_session: Some("peer-a".to_owned()),
                body: "fire and forget".to_owned(),
                notify_if_unread_after_seconds: Some(0),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&sender_id)),
        )
        .await
        .unwrap()
        .data
        .message
        .unwrap();
    assert_eq!(m_disabled.unread_alert_at, None);

    // 3. Explicit positive override (30s) overrides broker default on both single and filtered sends.
    let m_override = broker
        .send_message(
            SendMessageParams {
                to_session: Some("peer-a".to_owned()),
                body: "urgent".to_owned(),
                notify_if_unread_after_seconds: Some(30),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&sender_id)),
        )
        .await
        .unwrap()
        .data
        .message
        .unwrap();
    assert_eq!(m_override.unread_alert_at, Some(ts(1_030_000)));

    let filtered_resp = broker
        .send_message(
            SendMessageParams {
                to_filter: Some(SessionFilter {
                    session_id: Some("peer-*".to_owned()),
                    ..SessionFilter::default()
                }),
                max_recipients: Some(2),
                body: "broadcast urgent".to_owned(),
                notify_if_unread_after_seconds: Some(45),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&sender_id)),
        )
        .await
        .unwrap()
        .data;
    let deliveries = filtered_resp.deliveries.unwrap();
    assert_eq!(deliveries.len(), 2);
    assert!(
        deliveries
            .iter()
            .all(|d| d.message.unread_alert_at == Some(ts(1_045_000)))
    );

    // 4. Advance clock 35s (now = 1_035_000):
    //    - m_default (1_120_000) -> 85s left
    //    - m_disabled (None)     -> None
    //    - m_override (1_030_000)-> 0s left (due)
    //    - filtered (1_045_000)  -> 10s left
    clock.advance_secs(35);
    let q_env = broker
        .query(Query::default(), Some(&sender_id))
        .await
        .unwrap();
    let awareness = q_env.caller_awareness.unwrap();
    let by_id: BTreeMap<MessageId, Option<u64>> = awareness
        .pending_outbound
        .iter()
        .map(|item| (item.message_id, item.unread_alert_in_seconds))
        .collect();
    assert_eq!(by_id[&m_default.id], Some(85));
    assert_eq!(by_id[&m_disabled.id], None);
    assert_eq!(by_id[&m_override.id], Some(0));

    // 5. Claim due alert (m_override) directly in store -> its countdown clears to None in awareness.
    let claimed = {
        let mut store = broker.store.lock().await;
        store.claim_due_unread_alerts(ts(1_035_000), 10).unwrap()
    };
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].id, m_override.id);

    let after_claim_env = broker
        .query(Query::default(), Some(&sender_id))
        .await
        .unwrap();
    let after_by_id: BTreeMap<MessageId, Option<u64>> = after_claim_env
        .caller_awareness
        .unwrap()
        .pending_outbound
        .iter()
        .map(|item| (item.message_id, item.unread_alert_in_seconds))
        .collect();
    assert_eq!(after_by_id[&m_override.id], None);
    assert_eq!(after_by_id[&m_default.id], Some(85));

    // 6. Broker with default_unread_alert_after_seconds = 0 disables omitted sends while still honoring Some(n).
    let zero_default_broker = BrokerService::with_options(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        BrokerOptions::new(config.sessions, display)
            .with_messages_config(MessagesConfig {
                default_unread_alert_after_seconds: 0,
                ..MessagesConfig::default()
            })
            .with_clock(Arc::new(clock))
            .with_timing_dir(None),
    );
    for id in ["s1", "r1"] {
        zero_default_broker
            .register(
                RegisterParams {
                    session_id: Some(id.to_owned()),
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
    }
    let s1 = SessionId::parse("s1").unwrap();
    let omitted = zero_default_broker
        .send_message(
            SendMessageParams {
                to_session: Some("r1".to_owned()),
                body: "no default alert".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&s1)),
        )
        .await
        .unwrap()
        .data
        .message
        .unwrap();
    assert_eq!(omitted.unread_alert_at, None);

    let explicit = zero_default_broker
        .send_message(
            SendMessageParams {
                to_session: Some("r1".to_owned()),
                body: "explicit opt-in".to_owned(),
                notify_if_unread_after_seconds: Some(60),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&s1)),
        )
        .await
        .unwrap()
        .data
        .message
        .unwrap();
    assert_eq!(explicit.unread_alert_at, Some(ts(1_095_000)));
}

#[tokio::test]
async fn overflow_aged_pending_outbound_does_not_leak_fresh_send_into_footer_totals() {
    let clock = ManualClock::from_millis(6_000_000).unwrap();
    let display = shipped_display_format();
    assert_eq!(display.outbound_unread_min_age_seconds, 30);
    assert_eq!(display.outbound_unread_max_items, 5);
    let broker = sqlite_broker(
        &clock,
        300,
        display.clone(),
        PolicyConfig::default(),
        BTreeMap::new(),
    );

    let (sender_id, _) = register_peer(
        &broker,
        "sender",
        "codex",
        "/repo",
        RegisterMode::OnDemand,
        None,
    )
    .await;
    let (_idle_id, _) = register_peer(
        &broker,
        "peer-idle",
        "codex",
        "/repo",
        RegisterMode::OnDemand,
        None,
    )
    .await;

    // Seed 5 pending outbound messages (exact `outbound_unread_max_items` cap) and age them to 30s.
    for i in 1..=5 {
        broker
            .send_message(
                SendMessageParams {
                    to_session: Some("peer-idle".to_owned()),
                    body: format!("aged-{i}"),
                    ..SendMessageParams::default()
                },
                Some(&super::bound(&sender_id)),
            )
            .await
            .unwrap();
    }
    clock.advance_secs(30);

    // Sending a 6th brand-new (0s) message to an idle peer must surface total=6 immediately in
    // structured JSON while keeping the rendered human footer at (5) with zero `+1 more` leak.
    let sixth = broker
        .send_message(
            SendMessageParams {
                to_session: Some("peer-idle".to_owned()),
                body: "fresh-6".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&sender_id)),
        )
        .await
        .unwrap();
    let awareness = sixth
        .caller_awareness
        .as_ref()
        .expect("6th send must attach caller_awareness");
    assert_eq!(awareness.pending_outbound.len(), 5);
    assert_eq!(awareness.pending_outbound_total, 6);
    assert_eq!(awareness.pending_outbound_aged_total, Some(5));

    let footer_ir = build_caller_awareness_footer(awareness, &display).unwrap();
    let outbound = footer_ir.outbound.as_ref().unwrap();
    assert_eq!(outbound.total_count, 5);
    assert_eq!(outbound.items.len(), 5);
    assert_eq!(outbound.overflow_count, 0);

    let rendered = sixth.data.rendered.as_deref().unwrap();
    assert!(
        rendered.contains("⏳ Unread outbound (5):"),
        "expected aged total (5) without fresh message leak, got: {rendered:?}"
    );
    assert!(
        !rendered.contains("+1 more"),
        "fresh 0s send must not leak into +1 more overflow: {rendered:?}"
    );

    // Once the 6th message also ages to 30s, all 6 are aged so `pending_outbound_aged_total`
    // is omitted (`None`) and the rendered footer reports `(6)` with `+1 more`.
    clock.advance_secs(30);
    let q_after = broker
        .query(Query::default(), Some(&sender_id))
        .await
        .unwrap();
    let aged_all = q_after.caller_awareness.as_ref().unwrap();
    assert_eq!(aged_all.pending_outbound_total, 6);
    assert_eq!(aged_all.pending_outbound_aged_total, None);
    let aged_footer = build_caller_awareness_footer(aged_all, &display).unwrap();
    let aged_outbound = aged_footer.outbound.as_ref().unwrap();
    assert_eq!(aged_outbound.total_count, 6);
    assert_eq!(aged_outbound.overflow_count, 1);
}

#[tokio::test]
async fn closed_loop_unread_resolution_end_to_end_across_footers_alerts_and_restart() {
    use crate::config::{MessagesConfig, SqliteSynchronous};
    use crate::core::{
        RenderTarget, ResolvedOutboundState, ResolvedOutboundSummary, format_tool_result_card,
    };

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("closed_loop_resolution.sqlite3");
    let clock = ManualClock::from_millis(8_000_000).unwrap();

    let display = DisplayFormat {
        outbound_unread_footer: true,
        outbound_unread_min_age_seconds: 30,
        outbound_unread_max_items: 2,
        inbound_unread_footer: true,
        ..shipped_display_format()
    };

    let open_broker = |display_cfg: DisplayFormat| -> BrokerService {
        let store = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full).unwrap();
        BrokerService::with_options(
            Box::new(store),
            BrokerOptions::new(
                SessionsConfig {
                    ttl_seconds: 600,
                    max_wait_seconds: 0,
                    identities: BTreeMap::new(),
                },
                display_cfg,
            )
            .with_messages_config(MessagesConfig {
                default_unread_alert_after_seconds: 300,
                ..MessagesConfig::default()
            })
            .with_clock(Arc::new(clock.clone()))
            .with_timing_dir(None),
        )
    };

    let broker = open_broker(display.clone());
    let (alice_id, _) = register_peer(
        &broker,
        "alice",
        "codex",
        "/repo/app",
        RegisterMode::Listen,
        None,
    )
    .await;
    let (bob_id, _) = register_peer(
        &broker,
        "bob",
        "codex",
        "/repo/app",
        RegisterMode::Listen,
        None,
    )
    .await;
    let (claude_id, _) = register_peer(
        &broker,
        "claude-peer",
        "claude-code",
        "/repo/app",
        RegisterMode::OnDemand,
        None,
    )
    .await;
    let (send_only_id, _) = register_peer(
        &broker,
        "sender-only",
        "codex",
        "/repo/app",
        RegisterMode::SendOnly,
        None,
    )
    .await;

    // 1. Fast in-broker waiter handoff delivers silently -> NEVER emits `✅ Read`.
    let bob_wait_broker = broker.clone();
    let bob_wait_id = bob_id.clone();
    let bob_wait_task = tokio::spawn(async move {
        bob_wait_broker
            .wait_for_message(
                WaitForMessageParams {
                    timeout_seconds: Some(-1),
                    ..WaitForMessageParams::default()
                },
                Some(&super::bound(&bob_wait_id)),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap()
    });
    tokio::time::timeout(Duration::from_secs(1), async {
        while !broker.active_listeners().contains(&bob_id) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("bob must park in WakeupHub");

    let fast_send = broker
        .send_message(
            SendMessageParams {
                to_session: Some("bob".to_owned()),
                thread_id: Some("fast".to_owned()),
                body: "instant handoff".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&alice_id)),
        )
        .await
        .unwrap();
    assert_eq!(
        fast_send.data.message.as_ref().unwrap().status.state(),
        DeliveryState::Delivered
    );
    assert_eq!(fast_send.caller_awareness, None);
    let _ = bob_wait_task.await.unwrap();

    // 2. Young idle send (< 30s min_age) read before 30s -> NEVER emits `✅ Read`.
    let young_send = broker
        .send_message(
            SendMessageParams {
                to_session: Some("bob".to_owned()),
                thread_id: Some("young".to_owned()),
                body: "read before min_age".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&alice_id)),
        )
        .await
        .unwrap();
    assert!(
        !young_send
            .data
            .rendered
            .as_deref()
            .unwrap()
            .contains("Unread outbound")
    );
    clock.advance_secs(10);
    broker
        .wait_for_message(
            WaitForMessageParams {
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&super::bound(&bob_id)),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let after_silent = broker
        .query(Query::default(), Some(&alice_id))
        .await
        .unwrap();
    assert_eq!(after_silent.caller_awareness, None);

    // 3. Seed 3 outbound messages from alice (m1, m2, m3) with max_items = 2.
    //    Age all three to >= 30s, verify unauthenticated query stays strictly read-only,
    //    then trigger one authenticated command so ONLY m1 and m2 are surfaced (m3 is hidden
    //    behind `+1 more`).
    let m1 = broker
        .send_message(
            SendMessageParams {
                to_session: Some("bob".to_owned()),
                thread_id: Some("github-config".to_owned()),
                body: "first aged".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&alice_id)),
        )
        .await
        .unwrap()
        .data
        .message
        .unwrap()
        .id;
    clock.advance_secs(2);
    let m2 = broker
        .send_message(
            SendMessageParams {
                to_session: Some("bob".to_owned()),
                thread_id: Some("to-revoke".to_owned()),
                body: "second aged".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&alice_id)),
        )
        .await
        .unwrap()
        .data
        .message
        .unwrap()
        .id;
    clock.advance_secs(2);
    let m3_overflow = broker
        .send_message(
            SendMessageParams {
                to_session: Some("claude-peer".to_owned()),
                thread_id: Some("overflow".to_owned()),
                body: "hidden behind +1 more".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&alice_id)),
        )
        .await
        .unwrap()
        .data
        .message
        .unwrap()
        .id;
    clock.advance_secs(30);

    // Unauthenticated read-only query (status/unread path) never marks surfaced.
    let unauth_q = broker.query(Query::default(), None).await.unwrap();
    assert_eq!(unauth_q.caller_awareness, None);
    assert_eq!(
        broker
            .get_message(None, None, m1.as_i64(), Some(&super::bound(&alice_id)))
            .await
            .unwrap()
            .message
            .unread_surfaced_at,
        None
    );

    // Authenticated send renders `⏳ Unread outbound (3): #m1 · #m2 · +1 more`, marking ONLY m1 & m2.
    let surface_trigger = broker
        .send_message(
            SendMessageParams {
                to_session: Some("claude-peer".to_owned()),
                body: "trigger footer".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&alice_id)),
        )
        .await
        .unwrap();
    let surface_rendered = surface_trigger.data.rendered.as_deref().unwrap();
    assert!(
        surface_rendered.contains(&format!("#{} → bob: github-config", m1))
            && surface_rendered.contains(&format!("#{} → bob: to-revoke", m2))
            && surface_rendered.contains("+1 more"),
        "expected m1, m2 and +1 more in footer: {surface_rendered:?}"
    );
    assert!(
        broker
            .get_message(None, None, m1.as_i64(), Some(&super::bound(&alice_id)))
            .await
            .unwrap()
            .message
            .unread_surfaced_at
            .is_some()
    );
    assert!(
        broker
            .get_message(None, None, m2.as_i64(), Some(&super::bound(&alice_id)))
            .await
            .unwrap()
            .message
            .unread_surfaced_at
            .is_some()
    );
    assert_eq!(
        broker
            .get_message(
                None,
                None,
                m3_overflow.as_i64(),
                Some(&super::bound(&alice_id)),
            )
            .await
            .unwrap()
            .message
            .unread_surfaced_at,
        None,
        "+1 more overflow message must NOT be marked surfaced"
    );

    // Drain m3_overflow at claude-peer -> never surfaced, so alice gets ZERO `✅ Read` for m3.
    broker
        .wait_for_message(
            WaitForMessageParams {
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&super::bound(&claude_id)),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let after_overflow_read = broker
        .query(Query::default(), Some(&alice_id))
        .await
        .unwrap();
    assert!(
        after_overflow_read
            .caller_awareness
            .as_ref()
            .unwrap()
            .resolved_outbound
            .is_empty(),
        "overflow message that was never rendered must not resolve"
    );

    // 4. Revoke surfaced m2 -> emits `↩️ Revoked: #m2 → bob: to-revoke` exactly once.
    let revoked_m2 = broker
        .revoke_message(
            RevokeMessageParams {
                message_id: m2.as_i64(),
                from_session: None,
                session_secret: None,
            },
            Some(&super::bound(&alice_id)),
        )
        .await
        .unwrap();
    let revoke_awareness = revoked_m2.caller_awareness.as_ref().unwrap();
    assert_eq!(
        revoke_awareness.resolved_outbound,
        vec![ResolvedOutboundSummary {
            message_id: m2,
            to_session: bob_id.clone(),
            thread_id: Some("to-revoke".to_owned()),
            state: ResolvedOutboundState::Revoked,
            waited_seconds: None,
        }]
    );
    assert!(
        revoked_m2
            .data
            .rendered
            .as_deref()
            .unwrap()
            .contains(&format!("↩️ Revoked: #{} → bob: to-revoke", m2))
    );

    // 5. Advance 68s (m1 total wait = 102s = 1m 42s), bob reads m1, then RESTART broker
    //    against the same SQLite file!
    clock.advance_secs(68);
    broker
        .wait_for_message(
            WaitForMessageParams {
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&super::bound(&bob_id)),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    drop(broker);

    let restarted = open_broker(display.clone());
    // Unauthenticated query after restart does NOT consume alice's pending resolution.
    let _ = restarted.query(Query::default(), None).await.unwrap();

    // Alice's first command after restart emits `✅ Read: #m1 → bob: github-config (after 1m 42s)`
    // even though pending_outbound is now empty and pending_inbound_count == 0.
    let after_restart_send = restarted
        .send_message(
            SendMessageParams {
                to_session: Some("bob".to_owned()),
                body: "next turn after restart".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&alice_id)),
        )
        .await
        .unwrap();
    let restart_awareness = after_restart_send.caller_awareness.as_ref().unwrap();
    assert_eq!(
        restart_awareness.resolved_outbound,
        vec![ResolvedOutboundSummary {
            message_id: m1,
            to_session: bob_id.clone(),
            thread_id: Some("github-config".to_owned()),
            state: ResolvedOutboundState::Delivered,
            waited_seconds: Some(102),
        }]
    );
    let restart_rendered = after_restart_send.data.rendered.as_deref().unwrap();
    assert!(
        restart_rendered.contains(&format!(
            "✅ Read: #{} → bob: github-config (after 1m 42s)",
            m1
        )),
        "expected exact ✅ Read line after restart, got: {restart_rendered:?}"
    );

    // Subsequent command emits ZERO duplicate resolution lines.
    let followup = restarted
        .query(Query::default(), Some(&alice_id))
        .await
        .unwrap();
    assert!(
        followup
            .caller_awareness
            .as_ref()
            .unwrap()
            .resolved_outbound
            .is_empty(),
        "subsequent command must emit zero duplicate resolutions"
    );

    // Drain alice's new message so bob's queue is clean, then drop restarted broker.
    restarted
        .wait_for_message(
            WaitForMessageParams {
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&super::bound(&bob_id)),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    drop(restarted);

    // 6. `⏳ ❯` unread-timeout alert surfacing works even when BOTH `outbound_unread_footer: false`
    //    and `inbound_unread_footer: false`, while suppressed alerts (send-only) never emit `✅ Read`.
    let footers_off_display = DisplayFormat {
        outbound_unread_footer: false,
        inbound_unread_footer: false,
        ..display.clone()
    };
    let alert_broker = open_broker(footers_off_display.clone());
    let m_alerted = alert_broker
        .send_message(
            SendMessageParams {
                to_session: Some("bob".to_owned()),
                thread_id: Some("timeout-alert".to_owned()),
                body: "fires timeout alert".to_owned(),
                notify_if_unread_after_seconds: Some(60),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&alice_id)),
        )
        .await
        .unwrap()
        .data
        .message
        .unwrap()
        .id;
    let _m_suppressed = alert_broker
        .send_message(
            SendMessageParams {
                to_session: Some("bob".to_owned()),
                body: "send-only suppressed".to_owned(),
                notify_if_unread_after_seconds: Some(60),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&send_only_id)),
        )
        .await
        .unwrap();

    clock.advance_secs(60);
    let enqueued = alert_broker
        .process_due_unread_alerts(clock.current())
        .await
        .unwrap();
    assert_eq!(enqueued, 1);

    // Advance another 45s (total 105s = 1m 45s) and let bob drain both messages.
    clock.advance_secs(45);
    alert_broker
        .wait_for_message(
            WaitForMessageParams {
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&super::bound(&bob_id)),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();

    // Even with BOTH footers disabled, alice's next command emits `✅ Read: #m_alerted` once!
    let alert_resolved = alert_broker
        .send_message(
            SendMessageParams {
                to_session: Some("bob".to_owned()),
                body: "checking resolution".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&alice_id)),
        )
        .await
        .unwrap();
    assert_eq!(
        alert_resolved
            .caller_awareness
            .as_ref()
            .unwrap()
            .resolved_outbound,
        vec![ResolvedOutboundSummary {
            message_id: m_alerted,
            to_session: bob_id.clone(),
            thread_id: Some("timeout-alert".to_owned()),
            state: ResolvedOutboundState::Delivered,
            waited_seconds: Some(105),
        }]
    );
    assert!(
        alert_resolved
            .data
            .rendered
            .as_deref()
            .unwrap()
            .contains(&format!(
                "✅ Read: #{} → bob: timeout-alert (after 1m 45s)",
                m_alerted
            ))
    );
    // Second call with footers off collapses cleanly to `caller_awareness: None`.
    assert_eq!(
        alert_broker
            .query(Query::default(), Some(&alice_id))
            .await
            .unwrap()
            .caller_awareness,
        None
    );
    // Suppressed send-only sender gets ZERO `✅ Read` resolutions.
    assert_eq!(
        alert_broker
            .query(Query::default(), Some(&send_only_id))
            .await
            .unwrap()
            .caller_awareness,
        None
    );
    drop(alert_broker);

    // 7. Programmatic harness (`claude-code`, `echo_rendered: false`) surfaces via footer
    //    eligibility and receives `resolved_outbound` rendered by `format_tool_result_card`.
    let prog_broker = open_broker(display.clone());
    let m_prog = prog_broker
        .send_message(
            SendMessageParams {
                to_session: Some("bob".to_owned()),
                thread_id: Some("prog-track".to_owned()),
                body: "from programmatic harness".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&claude_id)),
        )
        .await
        .unwrap()
        .data
        .message
        .unwrap()
        .id;
    clock.advance_secs(30);
    let prog_surfaced = prog_broker
        .query(Query::default(), Some(&claude_id))
        .await
        .unwrap();
    assert!(prog_surfaced.caller_awareness.is_some());

    clock.advance_secs(15);
    prog_broker
        .wait_for_message(
            WaitForMessageParams {
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&super::bound(&bob_id)),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();

    let prog_next = prog_broker
        .query(Query::default(), Some(&claude_id))
        .await
        .unwrap();
    let prog_next_json = serde_json::to_value(&prog_next).unwrap();
    let card = format_tool_result_card(
        "query",
        &prog_next_json,
        &display,
        RenderTarget::Plain,
        clock.current().as_i64(),
    )
    .unwrap();
    assert!(
        card.contains(&format!(
            "✅ Read: #{} → bob: prog-track (after 45s)",
            m_prog
        )),
        "programmatic tool_card must render ✅ Read footer: {card:?}"
    );
}

#[tokio::test]
async fn unrendered_wait_timeout_recovery_and_cancelled_send_preserve_resolved_outbound() {
    use crate::core::{ResolvedOutboundState, ResolvedOutboundSummary};

    let clock = ManualClock::from_millis(9_000_000).unwrap();
    let display = DisplayFormat {
        outbound_unread_footer: true,
        outbound_unread_min_age_seconds: 30,
        outbound_unread_max_items: 5,
        inbound_unread_footer: true,
        ..shipped_display_format()
    };
    let broker = sqlite_broker(
        &clock,
        60,
        display.clone(),
        PolicyConfig::default(),
        BTreeMap::new(),
    );

    let (alice_id, alice_secret) = register_peer(
        &broker,
        "alice",
        "codex",
        "/repo/app",
        RegisterMode::Listen,
        None,
    )
    .await;
    let (bob_id, _) = register_peer(
        &broker,
        "bob",
        "codex",
        "/repo/app",
        RegisterMode::OnDemand,
        None,
    )
    .await;

    // 1. Blocking Finding 1 (`WaitOutcome::TimedOut`):
    //    Surface m1, let bob read m1, and also have an aged unsurfaced m2 pending.
    let m1 = broker
        .send_message(
            SendMessageParams {
                to_session: Some("bob".to_owned()),
                thread_id: Some("timeout-check".to_owned()),
                body: "surfaced before timeout".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&alice_id)),
        )
        .await
        .unwrap()
        .data
        .message
        .unwrap()
        .id;
    clock.advance_secs(30);
    // Render footer once so m1 is marked surfaced.
    let _ = broker
        .query(Query::default(), Some(&alice_id))
        .await
        .unwrap();
    assert!(
        broker
            .get_message(None, None, m1.as_i64(), Some(&super::bound(&alice_id)))
            .await
            .unwrap()
            .message
            .unread_surfaced_at
            .is_some()
    );

    // Bob drains m1 (total wait = 40s), then alice sends m2 and ages it to 30s without rendering it.
    clock.advance_secs(10);
    broker
        .wait_for_message(
            WaitForMessageParams {
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&super::bound(&bob_id)),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let m2 = {
        let mut store = broker.store.lock().await;
        store
            .send_message(crate::core::SendMessageInput {
                from_session: alice_id.clone(),
                to_session: bob_id.clone(),
                thread_id: Some("unsurfaced-aged".to_owned()),
                idempotency_key: None,
                body: "aged without footer".to_owned(),
                metadata: BTreeMap::new(),
                require_ack: false,
                ack_timeout_seconds: None,
                unread_alert_at: None,
                now: clock.current(),
            })
            .unwrap()
            .message
            .id
    };
    clock.advance_secs(30);

    // Routine non-blocking `wait(timeout_seconds: 0)` times out on empty inbox:
    // keeps read-only `pending_outbound` JSON visibility for m2 while neither consuming
    // `resolved_outbound` for m1 nor stamping `unread_surfaced_at` on m2.
    let (_, timed_out_env) = broker
        .wait_for_message(
            WaitForMessageParams {
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&super::bound(&alice_id)),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(timed_out_env.data.timed_out);
    let timed_out_awareness = timed_out_env
        .caller_awareness
        .as_ref()
        .expect("timed_out wait keeps read-only pending_outbound JSON");
    assert_eq!(timed_out_awareness.pending_outbound_total, 1);
    assert!(
        timed_out_awareness.resolved_outbound.is_empty(),
        "TimedOut wait must not claim resolved_outbound"
    );
    assert_eq!(
        broker
            .get_message(None, None, m1.as_i64(), Some(&super::bound(&alice_id)))
            .await
            .unwrap()
            .message
            .unread_resolved_notified_at,
        None,
        "TimedOut wait must leave m1 unclaimed"
    );
    assert_eq!(
        broker
            .get_message(None, None, m2.as_i64(), Some(&super::bound(&alice_id)))
            .await
            .unwrap()
            .message
            .unread_surfaced_at,
        None,
        "TimedOut wait must not stamp m2 as surfaced"
    );

    // 2. Blocking Finding 3 (Cancelled `send(wait_reply_seconds)` and pre-cancelled filtered `send`):
    //    Cancelling while waiting for a reply must attach `caller_awareness: None` and leave
    //    both m1 (resolved) and m2 (unsurfaced aged) completely untouched.
    let send_cancel = CancellationToken::new();
    let cancel_trigger = send_cancel.clone();
    let cancel_task = tokio::spawn(async move {
        tokio::task::yield_now().await;
        cancel_trigger.cancel();
    });
    let cancelled_send = broker
        .send_message_with_cancel(
            SendMessageParams {
                to_session: Some("bob".to_owned()),
                body: "cancelled sync ask".to_owned(),
                wait_reply_seconds: Some(30),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&alice_id)),
            send_cancel,
        )
        .await
        .unwrap();
    cancel_task.await.unwrap();
    assert_eq!(
        cancelled_send.caller_awareness, None,
        "cancelled send(wait_reply_seconds) must skip caller_awareness"
    );
    assert_eq!(
        broker
            .get_message(None, None, m1.as_i64(), Some(&super::bound(&alice_id)))
            .await
            .unwrap()
            .message
            .unread_resolved_notified_at,
        None
    );
    assert_eq!(
        broker
            .get_message(None, None, m2.as_i64(), Some(&super::bound(&alice_id)))
            .await
            .unwrap()
            .message
            .unread_surfaced_at,
        None
    );

    let pre_cancelled = CancellationToken::new();
    pre_cancelled.cancel();
    let cancelled_filtered = broker
        .send_message_with_cancel(
            SendMessageParams {
                to_filter: Some(SessionFilter {
                    session_id: Some("bob".to_owned()),
                    ..SessionFilter::default()
                }),
                max_recipients: Some(5),
                body: "cancelled broadcast".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&alice_id)),
            pre_cancelled,
        )
        .await
        .unwrap();
    assert_eq!(
        cancelled_filtered.caller_awareness, None,
        "cancelled filtered send must skip caller_awareness"
    );
    assert_eq!(
        broker
            .get_message(None, None, m1.as_i64(), Some(&super::bound(&alice_id)))
            .await
            .unwrap()
            .message
            .unread_resolved_notified_at,
        None
    );

    // 3. Blocking Finding 2 (`WaitAuthPlan::AuthenticateOrRecover`):
    //    Expire and prune `alice`'s session row (keeping `bob` active so alice's outbound
    //    messages to `bob` remain in SQLite), then recover `alice` via unbound `wait`
    //    carrying `session_secret`, `vendor`, `workspace` and `timeout_seconds: 0`.
    clock.advance_secs(70);
    // Keep bob fresh so pruning only deletes expired `alice`.
    let _ = broker
        .wait_for_message(
            WaitForMessageParams {
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&super::bound(&bob_id)),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let pruned = {
        let mut store = broker.store.lock().await;
        store.prune_expired(clock.current(), 60).unwrap()
    };
    assert_eq!(
        pruned, 1,
        "expected only expired alice session to be pruned"
    );

    let (_, recovered_timeout) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("alice".to_owned()),
                session_secret: Some(alice_secret.clone()),
                vendor: Some("codex".to_owned()),
                workspace: Some("/repo/app".to_owned()),
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(recovered_timeout.data.timed_out);
    assert!(
        recovered_timeout
            .caller_awareness
            .as_ref()
            .is_none_or(|a| a.resolved_outbound.is_empty()),
        "WaitAuthPlan::AuthenticateOrRecover + TimedOut must not consume resolved_outbound"
    );

    // 4. Now alice's very next rendered command (`send`) claims and renders `✅ Read: #m1`
    //    exactly once!
    let final_send = broker
        .send_message(
            SendMessageParams {
                to_session: Some("bob".to_owned()),
                body: "next rendered turn".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&alice_id)),
        )
        .await
        .unwrap();
    let final_awareness = final_send
        .caller_awareness
        .as_ref()
        .expect("next rendered command must deliver preserved resolution");
    assert_eq!(
        final_awareness.resolved_outbound,
        vec![ResolvedOutboundSummary {
            message_id: m1,
            to_session: bob_id.clone(),
            thread_id: Some("timeout-check".to_owned()),
            state: ResolvedOutboundState::Delivered,
            waited_seconds: Some(40),
        }]
    );
    assert!(
        final_send
            .data
            .rendered
            .as_deref()
            .unwrap()
            .contains(&format!(
                "✅ Read: #{} → bob: timeout-check (after 40s)",
                m1
            ))
    );
}

#[tokio::test]
async fn broker_query_and_caller_awareness_surface_queued_for_peer_without_false_stale() {
    use crate::broker::{ResolvedFederationConfig, ResolvedFederationPeer};
    use crate::config::FederationMode;
    use crate::core::{
        DeliveryStatus, NodeId, ResolvedOutboundState, ResolvedOutboundSummary, TimestampMs,
    };
    use url::Url;

    let laptop1 = NodeId::parse("laptop-1").unwrap();
    let laptop2 = NodeId::parse("laptop-2").unwrap();
    let mut peers = BTreeMap::new();
    peers.insert(
        laptop2.clone(),
        ResolvedFederationPeer {
            node_id: laptop2.clone(),
            url: Url::parse("http://10.99.0.2:7337").unwrap(),
            secret: SessionSecret::parse("peer-secret").unwrap(),
            secret_env: None,
            via: None,
            trusted_relay: false,
            relay_for_nodes: BTreeSet::new(),
        },
    );
    let federation = ResolvedFederationConfig {
        local_node: laptop1,
        mode: FederationMode::Peer,
        peers,
        default_relay: None,
        max_concurrent_peers: 4,
        request_timeout_ms: 5_000,
        initial_backoff_ms: 500,
        max_backoff_ms: 30_000,
        relay_pull_interval_seconds: 30,
    };

    let clock = ManualClock::new(TimestampMs::new(1_700_000_000_000).unwrap());
    let display = DisplayFormat {
        outbound_unread_footer: true,
        outbound_unread_min_age_seconds: 0,
        outbound_unread_max_items: 5,
        inbound_unread_footer: true,
        ..shipped_display_format()
    };
    let broker = BrokerService::with_options(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        BrokerOptions::new(
            SessionsConfig {
                ttl_seconds: 300,
                max_wait_seconds: 0,
                identities: BTreeMap::new(),
            },
            display.clone(),
        )
        .with_clock(Arc::new(clock.clone()))
        .with_timing_dir(None)
        .with_federation(federation),
    );

    let (hank_id, _) = register_peer(
        &broker,
        "hank",
        "codex",
        "/repos/app",
        RegisterMode::Listen,
        None,
    )
    .await;
    let (_bob_id, _) = register_peer(
        &broker,
        "bob",
        "codex",
        "/repos/app",
        RegisterMode::OnDemand,
        None,
    )
    .await;

    let remote_env = broker
        .send_message(
            SendMessageParams {
                to_session: Some("agnes@laptop-2".to_owned()),
                thread_id: Some("partition-sync".to_owned()),
                body: "queued while laptop-2 sleeps".to_owned(),
                notify_if_unread_after_seconds: Some(300),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&hank_id)),
        )
        .await
        .unwrap();
    let remote_msg = remote_env.data.message.as_ref().unwrap();
    assert_eq!(remote_msg.status, DeliveryStatus::QueuedForPeer);
    assert_eq!(remote_env.data.recipient_status, None);
    assert_eq!(remote_env.data.recipient_warning, None);

    // Advance 2 minutes so the awareness footer prints `2m ago`.
    clock.advance_secs(120);

    // Query Messages, Threads, and Summary all reflect `queued_for_peer` honestly.
    let msgs_env = broker
        .query(
            Query {
                view: QueryView::Messages,
                messages: Some(MessageFilter {
                    state: vec![DeliveryState::QueuedForPeer],
                    ..MessageFilter::default()
                }),
                include_body: false,
                ..Query::default()
            },
            Some(&hank_id),
        )
        .await
        .unwrap();
    let QueryResponse::Messages(rows) = msgs_env.data else {
        panic!("expected Messages");
    };
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, remote_msg.id);
    assert_eq!(rows[0].state, DeliveryState::QueuedForPeer);
    assert_eq!(rows[0].recipient_status, None);
    assert_eq!(rows[0].sender_status, Some(RecipientStatus::Idle));

    let awareness = msgs_env
        .caller_awareness
        .as_ref()
        .expect("queued_for_peer outbound message must surface in caller_awareness");
    assert_eq!(awareness.pending_outbound_total, 1);
    assert_eq!(
        awareness.pending_outbound[0].delivery_state,
        DeliveryState::QueuedForPeer
    );
    assert_eq!(awareness.pending_outbound[0].recipient_status, None);
    let rendered_footer = format_caller_awareness_footer(awareness, &display).unwrap();
    assert!(
        !rendered_footer.contains("stale"),
        "remote queued_for_peer footer must never say stale: {rendered_footer}"
    );
    assert_eq!(
        rendered_footer,
        format!(
            "⏳ Unread outbound (1): #{} → agnes@laptop-2: partition-sync (queued_for_peer, 2m ago, alert in 3m)",
            remote_msg.id
        )
    );

    let threads_env = broker
        .query(Query::threads(MessageFilter::default()), None)
        .await
        .unwrap();
    let QueryResponse::Threads(threads) = threads_env.data else {
        panic!("expected Threads");
    };
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0].queued_for_peer_count, 1);
    assert_eq!(threads[0].pending_count, 0);
    assert_eq!(threads[0].latest_state, DeliveryState::QueuedForPeer);

    let summary_env = broker
        .query(Query::summary(SummaryGroupBy::CountsByState), None)
        .await
        .unwrap();
    assert_eq!(
        summary_env.data,
        QueryResponse::Summary(vec![SummaryBucket {
            key: "queued_for_peer".to_owned(),
            count: 1,
        }])
    );

    // Revoking the surfaced `queued_for_peer` message removes it from pending_outbound and
    // closes the loop with a one-time `↩️ Revoked` resolution.
    let revoked_env = broker
        .revoke_message(
            RevokeMessageParams {
                message_id: remote_msg.id.as_i64(),
                from_session: None,
                session_secret: None,
            },
            Some(&super::bound(&hank_id)),
        )
        .await
        .unwrap();
    let revoke_awareness = revoked_env.caller_awareness.as_ref().unwrap();
    assert_eq!(revoke_awareness.pending_outbound_total, 0);
    assert_eq!(
        revoke_awareness.resolved_outbound,
        vec![ResolvedOutboundSummary {
            message_id: remote_msg.id,
            to_session: SessionId::parse("agnes@laptop-2").unwrap(),
            thread_id: Some("partition-sync".to_owned()),
            state: ResolvedOutboundState::Revoked,
            waited_seconds: None,
        }]
    );
}
