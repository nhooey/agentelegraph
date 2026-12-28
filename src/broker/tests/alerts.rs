//! Deterministic tests for unread-timeout alert sweeping, anti-loop invariants, and sweeper lifecycle.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tempfile::tempdir;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::broker::{BrokerOptions, BrokerService, ManualClock};
use crate::channels::PushDriver;
use crate::config::{MessagesConfig, PolicyConfig, PolicyGrant, SessionsConfig, SqliteSynchronous};
use crate::core::{
    ALERT_KIND_UNREAD_TIMEOUT, ALERT_META_KIND_KEY, ALERT_META_ORIGINAL_MESSAGE_ID_KEY,
    ALERT_META_ORIGINAL_TO_SESSION_KEY, ALERT_META_RECIPIENT_STATUS_KEY,
    ALERT_META_WAITED_SECONDS_KEY, AckMessageInput, AlertSweepKind, AlertSweepOutcome,
    BROKER_SYSTEM_SESSION_ID, DeliveryState, MessageHistoryQuery, MessageId, MessageRecord,
    PeerSummary, RecipientStatus, RedeliveryPolicy, RegisterInput, RegisterMode, SendMessageInput,
    SessionId, SessionRecord, SessionSecret, TimestampMs, UnreadTimeoutAlertMeta,
    is_unread_timeout_alert,
};
use crate::protocol::mcp::{
    RegisterParams, RevokeMessageParams, SendMessageParams, WaitForMessageParams,
};
use crate::storage::sqlite::SqliteStore;
use crate::storage::{
    AlertSweepContext, BrokerStore, InMemoryStore, StorageError, StoredMcpSession, StoredMessage,
    StoredRegistration,
};

use super::shipped_display_format;

fn ts(ms: i64) -> TimestampMs {
    TimestampMs::new(ms).unwrap()
}

fn sid(raw: &str) -> SessionId {
    SessionId::parse(raw).unwrap()
}

fn build_broker(
    store: Box<dyn BrokerStore>,
    clock: ManualClock,
    ttl_seconds: u64,
    messages_config: MessagesConfig,
    policy: PolicyConfig,
) -> BrokerService {
    let options = BrokerOptions::new(
        SessionsConfig {
            ttl_seconds,
            max_wait_seconds: 0,
            identities: BTreeMap::new(),
        },
        shipped_display_format(),
    )
    .with_messages_config(messages_config)
    .with_clock(Arc::new(clock))
    .with_timing_dir(None)
    .with_policy(policy);
    BrokerService::with_options(store, options)
}

async fn register_session(broker: &BrokerService, id: &str, mode: Option<RegisterMode>) -> String {
    broker
        .register(
            RegisterParams {
                session_id: Some(id.to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo/app".to_owned(),
                description: None,
                conversation_id: None,
                metadata: BTreeMap::new(),
                supports_claude_channel: Some(false),
                session_secret: None,
                mode,
                include_recent_messages: None,
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data
        .session_secret
}

struct DirectSend<'a> {
    from: &'a str,
    from_secret: &'a str,
    to: &'a str,
    thread_id: Option<&'a str>,
    body: &'a str,
    notify_after: Option<u64>,
    idempotency_key: Option<&'a str>,
}

async fn send_direct(broker: &BrokerService, req: DirectSend<'_>) -> MessageId {
    broker
        .send_message(
            SendMessageParams {
                from_session: Some(req.from.to_owned()),
                session_secret: Some(req.from_secret.to_owned()),
                to_session: Some(req.to.to_owned()),
                to_filter: None,
                min_recipients: None,
                max_recipients: None,
                dry_run: false,
                thread_id: req.thread_id.map(str::to_owned),
                idempotency_key: req.idempotency_key.map(str::to_owned),
                body: req.body.to_owned(),
                metadata: BTreeMap::new(),
                wait_reply_seconds: None,
                require_ack: None,
                ack_timeout_seconds: None,
                notify_if_unread_after_seconds: req.notify_after,
            },
            None,
        )
        .await
        .unwrap()
        .data
        .message
        .unwrap()
        .id
}

async fn drain_inbox(broker: &BrokerService, session: &str, secret: &str) -> Vec<MessageRecord> {
    let (_sid, envelope) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some(session.to_owned()),
                session_secret: Some(secret.to_owned()),
                timeout_seconds: Some(0),
                vendor: None,
                workspace: None,
                description: None,
                mode: None,
            },
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();

    // Fetch full records via get_message for complete field assertions.
    let ids: Vec<MessageId> = envelope.data.messages.iter().map(|m| m.id).collect();
    let mut records = Vec::with_capacity(ids.len());
    for id in ids {
        let resp = broker
            .get_message(Some(session), Some(secret), id.as_i64(), None)
            .await
            .unwrap();
        records.push(resp.message);
    }
    records
}

#[test]
fn unread_timeout_alert_meta_round_trips_and_rejects_malformed_entries() {
    for status in [
        RecipientStatus::Listening,
        RecipientStatus::Idle,
        RecipientStatus::Stale,
    ] {
        let meta = UnreadTimeoutAlertMeta {
            original_message_id: MessageId::new(42).unwrap(),
            original_to_session: sid("claude-1"),
            delivery_state: DeliveryState::Pending,
            recipient_status: Some(status),
            waited_seconds: 300,
        };
        let encoded = meta.to_metadata();
        assert_eq!(
            encoded.get(ALERT_META_KIND_KEY).map(String::as_str),
            Some(ALERT_KIND_UNREAD_TIMEOUT)
        );
        assert_eq!(
            encoded
                .get(ALERT_META_ORIGINAL_MESSAGE_ID_KEY)
                .map(String::as_str),
            Some("42")
        );
        assert_eq!(
            encoded
                .get(ALERT_META_ORIGINAL_TO_SESSION_KEY)
                .map(String::as_str),
            Some("claude-1")
        );
        assert_eq!(
            encoded
                .get(ALERT_META_RECIPIENT_STATUS_KEY)
                .map(String::as_str),
            Some(status.as_str())
        );
        assert_eq!(
            encoded
                .get(ALERT_META_WAITED_SECONDS_KEY)
                .map(String::as_str),
            Some("300")
        );
        assert_eq!(UnreadTimeoutAlertMeta::from_metadata(&encoded), Some(meta));
    }

    let mut wrong_kind = BTreeMap::new();
    wrong_kind.insert(ALERT_META_KIND_KEY.to_owned(), "other".to_owned());
    assert_eq!(UnreadTimeoutAlertMeta::from_metadata(&wrong_kind), None);

    let mut bad_status = UnreadTimeoutAlertMeta {
        original_message_id: MessageId::new(1).unwrap(),
        original_to_session: sid("bob"),
        delivery_state: DeliveryState::Pending,
        recipient_status: Some(RecipientStatus::Idle),
        waited_seconds: 10,
    }
    .to_metadata();
    bad_status.insert(
        ALERT_META_RECIPIENT_STATUS_KEY.to_owned(),
        "unknown".to_owned(),
    );
    assert_eq!(UnreadTimeoutAlertMeta::from_metadata(&bad_status), None);
}

async fn run_at_most_once_and_anti_loop_suite(store_factory: impl Fn() -> Box<dyn BrokerStore>) {
    let clock = ManualClock::from_millis(100_000).unwrap();
    let messages_config = MessagesConfig {
        default_unread_alert_after_seconds: 30,
        unread_alert_poll_interval_ms: 100,
        ..MessagesConfig::default()
    };
    let broker = build_broker(
        store_factory(),
        clock.clone(),
        3600,
        messages_config,
        PolicyConfig::default(),
    );

    let alice_secret = register_session(&broker, "alice", Some(RegisterMode::Listen)).await;
    let _bob_secret = register_session(&broker, "bob", Some(RegisterMode::Listen)).await;

    let original_id = send_direct(
        &broker,
        DirectSend {
            from: "alice",
            from_secret: &alice_secret,
            to: "bob",
            thread_id: Some("deploy-check"),
            body: "Please review PR #42",
            notify_after: None, // uses default 30s -> deadline 130_000
            idempotency_key: None,
        },
    )
    .await;

    // Before deadline: zero alerts fired.
    assert_eq!(
        broker.process_due_unread_alerts(ts(129_999)).await.unwrap(),
        0
    );

    // At deadline: exactly one synthetic alert enqueued to alice.
    assert_eq!(
        broker.process_due_unread_alerts(ts(130_000)).await.unwrap(),
        1
    );

    // Repeated ticks at the same or later timestamps fire zero additional alerts (at-most-once).
    assert_eq!(
        broker.process_due_unread_alerts(ts(130_000)).await.unwrap(),
        0
    );
    assert_eq!(
        broker.process_due_unread_alerts(ts(160_000)).await.unwrap(),
        0
    );

    // Anti-loop: even when the synthetic alert sits unread past `default_unread_alert_after_seconds`
    // (30s -> 160_000, and far beyond -> 1_000_000), it NEVER schedules or triggers a follow-up alert.
    assert_eq!(
        broker
            .process_due_unread_alerts(ts(1_000_000))
            .await
            .unwrap(),
        0
    );

    // Inspect original record's persisted unread_alert_sent_at.
    let original_record = broker
        .get_message(
            Some("alice"),
            Some(&alice_secret),
            original_id.as_i64(),
            None,
        )
        .await
        .unwrap()
        .message;
    assert_eq!(original_record.unread_alert_at, Some(ts(130_000)));
    assert_eq!(original_record.unread_alert_sent_at, Some(ts(130_000)));

    // Drain alice's inbox and verify every field of the synthetic alert.
    let alerts = drain_inbox(&broker, "alice", &alice_secret).await;
    assert_eq!(alerts.len(), 1);
    let alert = &alerts[0];
    assert_eq!(alert.from_session, sid(BROKER_SYSTEM_SESSION_ID));
    assert_eq!(alert.to_session, sid("alice"));
    assert_eq!(alert.thread_id.as_deref(), Some("deploy-check"));
    assert_eq!(alert.unread_alert_at, None);
    assert_eq!(alert.unread_alert_sent_at, None);
    assert_eq!(alert.idempotency_key, None);
    assert!(!alert.require_ack);
    assert!(is_unread_timeout_alert(alert));
    assert_eq!(
        UnreadTimeoutAlertMeta::from_metadata(&alert.metadata),
        Some(UnreadTimeoutAlertMeta {
            original_message_id: original_id,
            original_to_session: sid("bob"),
            delivery_state: DeliveryState::Pending,
            recipient_status: Some(RecipientStatus::Idle),
            waited_seconds: 30,
        })
    );
    assert!(alert.body.contains("30s"));
    assert!(alert.body.contains(&format!("#{original_id}")));
    assert!(alert.body.contains("\"bob\""));
    assert!(alert.body.contains("idle"));
}

#[tokio::test]
async fn at_most_once_and_anti_loop_work_in_memory() {
    run_at_most_once_and_anti_loop_suite(|| Box::new(InMemoryStore::new())).await;
}

#[tokio::test]
async fn at_most_once_and_anti_loop_work_in_sqlite() {
    run_at_most_once_and_anti_loop_suite(|| Box::new(SqliteStore::open_in_memory().unwrap())).await;
}

#[tokio::test]
async fn sqlite_restart_preserves_at_most_once_alert_claims() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("alerts-restart.sqlite3");

    let clock1 = ManualClock::from_millis(50_000).unwrap();
    let (alice_secret, m1, m2) = {
        let store = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full).unwrap();
        let broker = build_broker(
            Box::new(store),
            clock1.clone(),
            3600,
            MessagesConfig::default(),
            PolicyConfig::default(),
        );
        let alice_secret = register_session(&broker, "alice", Some(RegisterMode::Listen)).await;
        let _bob_secret = register_session(&broker, "bob", Some(RegisterMode::Listen)).await;

        let m1 = send_direct(
            &broker,
            DirectSend {
                from: "alice",
                from_secret: &alice_secret,
                to: "bob",
                thread_id: Some("t1"),
                body: "first",
                notify_after: Some(30), // due at 80_000
                idempotency_key: None,
            },
        )
        .await;
        let m2 = send_direct(
            &broker,
            DirectSend {
                from: "alice",
                from_secret: &alice_secret,
                to: "bob",
                thread_id: Some("t2"),
                body: "second",
                notify_after: Some(60), // due at 110_000
                idempotency_key: None,
            },
        )
        .await;

        // Fire m1 before restart.
        assert_eq!(
            broker.process_due_unread_alerts(ts(85_000)).await.unwrap(),
            1
        );
        (alice_secret, m1, m2)
    };

    // Simulate broker restart by reopening the same SQLite file.
    let clock2 = ManualClock::from_millis(85_000).unwrap();
    let reopened_store = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full).unwrap();
    let broker2 = build_broker(
        Box::new(reopened_store),
        clock2,
        3600,
        MessagesConfig::default(),
        PolicyConfig::default(),
    );

    // m1 must NOT fire again after restart.
    assert_eq!(
        broker2.process_due_unread_alerts(ts(85_000)).await.unwrap(),
        0
    );

    // m2 fires exactly once once its deadline arrives.
    assert_eq!(
        broker2
            .process_due_unread_alerts(ts(115_000))
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        broker2
            .process_due_unread_alerts(ts(115_000))
            .await
            .unwrap(),
        0
    );

    let alerts = drain_inbox(&broker2, "alice", &alice_secret).await;
    assert_eq!(alerts.len(), 2);
    let alerted_ids: Vec<MessageId> = alerts
        .iter()
        .map(|a| {
            UnreadTimeoutAlertMeta::from_metadata(&a.metadata)
                .unwrap()
                .original_message_id
        })
        .collect();
    assert_eq!(alerted_ids, vec![m1, m2]);
}

async fn run_delivery_and_revoke_suppression_suite(
    store_factory: impl Fn() -> Box<dyn BrokerStore>,
) {
    let clock = ManualClock::from_millis(10_000).unwrap();
    let broker = build_broker(
        store_factory(),
        clock.clone(),
        3600,
        MessagesConfig::default(),
        PolicyConfig::default(),
    );

    let alice_secret = register_session(&broker, "alice", Some(RegisterMode::Listen)).await;
    let bob_secret = register_session(&broker, "bob", Some(RegisterMode::Listen)).await;

    let delivered_id = send_direct(
        &broker,
        DirectSend {
            from: "alice",
            from_secret: &alice_secret,
            to: "bob",
            thread_id: None,
            body: "will be delivered",
            notify_after: Some(20),
            idempotency_key: None,
        },
    )
    .await;
    // Bob drains `delivered_id` before deadline.
    let drained = drain_inbox(&broker, "bob", &bob_secret).await;
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].id, delivered_id);

    let revoked_id = send_direct(
        &broker,
        DirectSend {
            from: "alice",
            from_secret: &alice_secret,
            to: "bob",
            thread_id: None,
            body: "will be revoked",
            notify_after: Some(20),
            idempotency_key: None,
        },
    )
    .await;
    broker
        .revoke_message(
            RevokeMessageParams {
                from_session: Some("alice".to_owned()),
                session_secret: Some(alice_secret.clone()),
                message_id: revoked_id.as_i64(),
            },
            None,
        )
        .await
        .unwrap();

    let pending_id = send_direct(
        &broker,
        DirectSend {
            from: "alice",
            from_secret: &alice_secret,
            to: "bob",
            thread_id: None,
            body: "stays pending",
            notify_after: Some(20),
            idempotency_key: None,
        },
    )
    .await;

    // Advance past deadline: only `pending_id` triggers an alert.
    assert_eq!(
        broker.process_due_unread_alerts(ts(35_000)).await.unwrap(),
        1
    );

    let alerts = drain_inbox(&broker, "alice", &alice_secret).await;
    assert_eq!(alerts.len(), 1);
    assert_eq!(
        UnreadTimeoutAlertMeta::from_metadata(&alerts[0].metadata)
            .unwrap()
            .original_message_id,
        pending_id
    );

    // Delivered and revoked messages keep `unread_alert_sent_at == None`.
    let delivered_rec = broker
        .get_message(
            Some("alice"),
            Some(&alice_secret),
            delivered_id.as_i64(),
            None,
        )
        .await
        .unwrap()
        .message;
    assert_eq!(delivered_rec.unread_alert_sent_at, None);

    let revoked_rec = broker
        .get_message(
            Some("alice"),
            Some(&alice_secret),
            revoked_id.as_i64(),
            None,
        )
        .await
        .unwrap()
        .message;
    assert_eq!(revoked_rec.unread_alert_sent_at, None);
}

#[tokio::test]
async fn delivery_and_revoke_cancel_pending_alerts_in_memory() {
    run_delivery_and_revoke_suppression_suite(|| Box::new(InMemoryStore::new())).await;
}

#[tokio::test]
async fn delivery_and_revoke_cancel_pending_alerts_in_sqlite() {
    run_delivery_and_revoke_suppression_suite(|| Box::new(SqliteStore::open_in_memory().unwrap()))
        .await;
}

async fn run_send_only_suppression_suite(store_factory: impl Fn() -> Box<dyn BrokerStore>) {
    let clock = ManualClock::from_millis(10_000).unwrap();
    let broker = build_broker(
        store_factory(),
        clock.clone(),
        3600,
        MessagesConfig::default(),
        PolicyConfig::default(),
    );

    let sender_secret = register_session(&broker, "sender", Some(RegisterMode::SendOnly)).await;
    let _bob_secret = register_session(&broker, "bob", Some(RegisterMode::Listen)).await;

    let msg_id = send_direct(
        &broker,
        DirectSend {
            from: "sender",
            from_secret: &sender_secret,
            to: "bob",
            thread_id: None,
            body: "one-way update",
            notify_after: Some(15),
            idempotency_key: None,
        },
    )
    .await;

    // Alert is claimed (`unread_alert_sent_at = Some(now)`) and suppressed without enqueuing.
    assert_eq!(
        broker.process_due_unread_alerts(ts(30_000)).await.unwrap(),
        0
    );

    let record = broker
        .get_message(Some("sender"), Some(&sender_secret), msg_id.as_i64(), None)
        .await
        .unwrap()
        .message;
    assert_eq!(record.unread_alert_sent_at, Some(ts(30_000)));
    assert!(
        drain_inbox(&broker, "sender", &sender_secret)
            .await
            .is_empty()
    );

    // Even if the sender later re-registers in Listen mode, the claimed message is never retried.
    let _ = broker
        .register(
            RegisterParams {
                session_id: Some("sender".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo/app".to_owned(),
                description: None,
                conversation_id: None,
                metadata: BTreeMap::new(),
                supports_claude_channel: Some(false),
                session_secret: Some(sender_secret.clone()),
                mode: Some(RegisterMode::Listen),
                include_recent_messages: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        broker.process_due_unread_alerts(ts(40_000)).await.unwrap(),
        0
    );
    assert!(
        drain_inbox(&broker, "sender", &sender_secret)
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn send_only_sender_is_suppressed_and_marked_claimed_in_memory() {
    run_send_only_suppression_suite(|| Box::new(InMemoryStore::new())).await;
}

#[tokio::test]
async fn send_only_sender_is_suppressed_and_marked_claimed_in_sqlite() {
    run_send_only_suppression_suite(|| Box::new(SqliteStore::open_in_memory().unwrap())).await;
}

async fn run_inactive_and_unregistered_sender_suppression_suite(
    store_factory: impl Fn() -> Box<dyn BrokerStore>,
) {
    let clock = ManualClock::from_millis(10_000).unwrap();
    // 60s TTL
    let broker = build_broker(
        store_factory(),
        clock.clone(),
        60,
        MessagesConfig::default(),
        PolicyConfig::default(),
    );

    let expired_secret = register_session(&broker, "expired", Some(RegisterMode::Listen)).await;
    let exited_secret = register_session(&broker, "exited", Some(RegisterMode::Listen)).await;
    let _bob_secret = register_session(&broker, "bob", Some(RegisterMode::Listen)).await;

    // 1. Expired sender: sends at t=10_000 with deadline t=90_000 (> 60s TTL past last_seen_at=10_000).
    let expired_msg = send_direct(
        &broker,
        DirectSend {
            from: "expired",
            from_secret: &expired_secret,
            to: "bob",
            thread_id: None,
            body: "from expired sender",
            notify_after: Some(80),
            idempotency_key: None,
        },
    )
    .await;

    // 2. Cleanly exited sender: sends at t=10_000 with deadline t=25_000 (within TTL), then exits cleanly.
    let exited_msg = send_direct(
        &broker,
        DirectSend {
            from: "exited",
            from_secret: &exited_secret,
            to: "bob",
            thread_id: None,
            body: "from exited sender",
            notify_after: Some(15),
            idempotency_key: None,
        },
    )
    .await;
    clock.set(ts(15_000));
    broker
        .cancel_waiter_and_mark_exited(&sid("exited"))
        .await
        .unwrap();

    // 3. Unregistered sender: insert directly into store with `from_session = "ghost"`.
    let ghost_msg = {
        let mut store = broker.store.lock().await;
        store
            .send_message(SendMessageInput {
                from_session: sid("ghost"),
                to_session: sid("bob"),
                thread_id: None,
                idempotency_key: None,
                body: "from unregistered sender".to_owned(),
                metadata: BTreeMap::new(),
                require_ack: false,
                ack_timeout_seconds: None,
                unread_alert_at: Some(ts(25_000)),
                now: ts(10_000),
            })
            .unwrap()
            .message
            .id
    };

    // At t=25_000: exited and ghost are both due and suppressed; expired is not due yet.
    assert_eq!(
        broker.process_due_unread_alerts(ts(25_000)).await.unwrap(),
        0
    );
    // At t=90_000: expired is now due and past 60s TTL with no listener -> suppressed.
    assert_eq!(
        broker.process_due_unread_alerts(ts(90_000)).await.unwrap(),
        0
    );

    // All three messages were claimed (`unread_alert_sent_at` set) and zero alerts were enqueued.
    let expired_rec = broker
        .get_message(
            Some("expired"),
            Some(&expired_secret),
            expired_msg.as_i64(),
            None,
        )
        .await
        .unwrap()
        .message;
    assert_eq!(expired_rec.unread_alert_sent_at, Some(ts(90_000)));
    assert!(
        drain_inbox(&broker, "expired", &expired_secret)
            .await
            .is_empty()
    );

    let exited_rec = broker
        .get_message(
            Some("exited"),
            Some(&exited_secret),
            exited_msg.as_i64(),
            None,
        )
        .await
        .unwrap()
        .message;
    assert_eq!(exited_rec.unread_alert_sent_at, Some(ts(25_000)));
    assert!(
        drain_inbox(&broker, "exited", &exited_secret)
            .await
            .is_empty()
    );

    let ghost_rec = {
        let store = broker.store.lock().await;
        store.get_message(&sid("bob"), ghost_msg).unwrap()
    };
    assert_eq!(ghost_rec.unread_alert_sent_at, Some(ts(25_000)));
}

#[tokio::test]
async fn inactive_exited_and_unregistered_senders_are_suppressed_in_memory() {
    run_inactive_and_unregistered_sender_suppression_suite(|| Box::new(InMemoryStore::new())).await;
}

#[tokio::test]
async fn inactive_exited_and_unregistered_senders_are_suppressed_in_sqlite() {
    run_inactive_and_unregistered_sender_suppression_suite(|| {
        Box::new(SqliteStore::open_in_memory().unwrap())
    })
    .await;
}

#[tokio::test]
async fn active_wakeup_waiter_keeps_sender_eligible_past_ttl_and_receives_wakeup() {
    let clock = ManualClock::from_millis(10_000).unwrap();
    // Short 60s TTL; alert fires at +120s while sender has a parked wait listener.
    let broker = build_broker(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        clock.clone(),
        60,
        MessagesConfig::default(),
        PolicyConfig::default(),
    );

    let alice_secret = register_session(&broker, "alice", Some(RegisterMode::Listen)).await;
    let _bob_secret = register_session(&broker, "bob", Some(RegisterMode::Listen)).await;

    let msg_id = send_direct(
        &broker,
        DirectSend {
            from: "alice",
            from_secret: &alice_secret,
            to: "bob",
            thread_id: Some("urgent"),
            body: "ping",
            notify_after: Some(120), // due at 130_000 (> 60s TTL past last_seen_at=10_000)
            idempotency_key: None,
        },
    )
    .await;

    // Park a blocking `wait_for_message` listener for alice.
    let waiter_broker = broker.clone();
    let waiter_secret = alice_secret.clone();
    let waiter_cancel = CancellationToken::new();
    let waiter_handle = tokio::spawn(async move {
        waiter_broker
            .wait_for_message(
                WaitForMessageParams {
                    session_id: Some("alice".to_owned()),
                    session_secret: Some(waiter_secret),
                    timeout_seconds: Some(-1),
                    vendor: None,
                    workspace: None,
                    description: None,
                    mode: None,
                },
                None,
                None,
                waiter_cancel,
            )
            .await
            .unwrap()
    });

    // Yield until alice's waiter is registered in WakeupHub.
    while !broker.has_active_listener(&sid("alice")) {
        tokio::task::yield_now().await;
    }

    // Advance clock past both TTL (60s) and alert deadline (120s); bob is now Stale too.
    clock.set(ts(130_000));
    assert_eq!(
        broker.process_due_unread_alerts(ts(130_000)).await.unwrap(),
        1
    );

    let (_sid, envelope) = tokio::time::timeout(Duration::from_secs(2), waiter_handle)
        .await
        .expect("parked waiter must wake immediately on unread alert")
        .unwrap();

    assert!(!envelope.data.timed_out);
    assert!(!envelope.data.cancelled);
    assert_eq!(envelope.data.messages.len(), 1);
    let item = &envelope.data.messages[0];
    assert_eq!(item.from_session, sid(BROKER_SYSTEM_SESSION_ID));
    assert_eq!(item.thread_id.as_deref(), Some("urgent"));
    assert_eq!(
        UnreadTimeoutAlertMeta::from_metadata(&item.metadata),
        Some(UnreadTimeoutAlertMeta {
            original_message_id: msg_id,
            original_to_session: sid("bob"),
            delivery_state: DeliveryState::Pending,
            recipient_status: Some(RecipientStatus::Stale),
            waited_seconds: 120,
        })
    );
}

#[tokio::test]
async fn active_push_channel_subscriber_keeps_sender_eligible_past_ttl_and_receives_push() {
    let clock = ManualClock::from_millis(10_000).unwrap();
    let broker = build_broker(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        clock.clone(),
        60,
        MessagesConfig::default(),
        PolicyConfig::default(),
    );

    let alice_secret = register_session(&broker, "alice", Some(RegisterMode::Listen)).await;
    let _bob_secret = register_session(&broker, "bob", Some(RegisterMode::Listen)).await;

    // Register a LocalEventBridge push subscriber for alice, and another for bob so bob reports Listening.
    let (alice_tx, mut alice_rx) = mpsc::channel(4);
    broker
        .push_channels()
        .register(sid("alice"), PushDriver::LocalEventBridge(alice_tx));
    let (bob_tx, _bob_rx) = mpsc::channel(4);
    broker
        .push_channels()
        .register(sid("bob"), PushDriver::LocalEventBridge(bob_tx));

    let msg_id = send_direct(
        &broker,
        DirectSend {
            from: "alice",
            from_secret: &alice_secret,
            to: "bob",
            thread_id: Some("channel-test"),
            body: "hello via push",
            notify_after: Some(120), // due at 130_000 (> 60s TTL)
            idempotency_key: None,
        },
    )
    .await;

    clock.set(ts(130_000));
    assert_eq!(
        broker.process_due_unread_alerts(ts(130_000)).await.unwrap(),
        1
    );

    let event = tokio::time::timeout(Duration::from_secs(2), alice_rx.recv())
        .await
        .expect("push channel must receive unread alert immediately")
        .expect("push channel must stay open");

    assert_eq!(event.message.from_session, sid(BROKER_SYSTEM_SESSION_ID));
    assert_eq!(event.message.to_session, sid("alice"));
    assert_eq!(event.message.unread_alert_at, None);
    assert_eq!(
        UnreadTimeoutAlertMeta::from_metadata(&event.message.metadata),
        Some(UnreadTimeoutAlertMeta {
            original_message_id: msg_id,
            original_to_session: sid("bob"),
            delivery_state: DeliveryState::Pending,
            recipient_status: Some(RecipientStatus::Listening),
            waited_seconds: 120,
        })
    );
}

#[tokio::test]
async fn defense_in_depth_suppresses_manually_tagged_alert_message() {
    let clock = ManualClock::from_millis(10_000).unwrap();
    let broker = build_broker(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        clock,
        3600,
        MessagesConfig::default(),
        PolicyConfig::default(),
    );

    let alice_secret = register_session(&broker, "alice", Some(RegisterMode::Listen)).await;
    let _bob_secret = register_session(&broker, "bob", Some(RegisterMode::Listen)).await;

    // Manually insert a pending broker-system row carrying `agentelegraph.kind = "unread_timeout_alert"` AND a due deadline.
    let tagged_id = {
        let mut store = broker.store.lock().await;
        store
            .send_message(SendMessageInput {
                from_session: sid(BROKER_SYSTEM_SESSION_ID),
                to_session: sid("bob"),
                thread_id: None,
                idempotency_key: None,
                body: "manually tagged alert".to_owned(),
                metadata: BTreeMap::from([(
                    ALERT_META_KIND_KEY.to_owned(),
                    ALERT_KIND_UNREAD_TIMEOUT.to_owned(),
                )]),
                require_ack: false,
                ack_timeout_seconds: None,
                unread_alert_at: Some(ts(20_000)),
                now: ts(10_000),
            })
            .unwrap()
            .message
            .id
    };

    // Sweeper claims it (prevents retry) and suppresses without enqueuing a synthetic alert.
    assert_eq!(
        broker.process_due_unread_alerts(ts(25_000)).await.unwrap(),
        0
    );
    let rec = broker
        .get_message(Some("bob"), Some(&_bob_secret), tagged_id.as_i64(), None)
        .await
        .unwrap()
        .message;
    assert_eq!(rec.unread_alert_sent_at, Some(ts(25_000)));
    assert!(
        drain_inbox(&broker, "alice", &alice_secret)
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn synthetic_alerts_bypass_strict_acl_policy_and_avoid_idempotency_collision() {
    let clock = ManualClock::from_millis(10_000).unwrap();
    // Strict policy allowing ONLY alice -> bob (denies bob -> alice and has no grant for "agentelegraph").
    let policy = PolicyConfig {
        enforce: true,
        grants: vec![PolicyGrant {
            from: vec!["alice".to_owned()],
            to: vec!["bob".to_owned()],
            broadcast: false,
        }],
    };
    let broker = build_broker(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        clock,
        3600,
        MessagesConfig::default(),
        policy,
    );

    let alice_secret = register_session(&broker, "alice", Some(RegisterMode::Listen)).await;
    let _bob_secret = register_session(&broker, "bob", Some(RegisterMode::Listen)).await;

    let msg_id = send_direct(
        &broker,
        DirectSend {
            from: "alice",
            from_secret: &alice_secret,
            to: "bob",
            thread_id: Some("restricted"),
            body: "policy-gated message",
            notify_after: Some(10),
            idempotency_key: Some("req-1"),
        },
    )
    .await;

    assert_eq!(
        broker.process_due_unread_alerts(ts(25_000)).await.unwrap(),
        1
    );
    let alerts = drain_inbox(&broker, "alice", &alice_secret).await;
    assert_eq!(alerts.len(), 1);
    assert_eq!(
        UnreadTimeoutAlertMeta::from_metadata(&alerts[0].metadata)
            .unwrap()
            .original_message_id,
        msg_id
    );
}

#[tokio::test]
async fn multi_batch_claiming_drains_all_due_alerts_without_starvation() {
    let clock = ManualClock::from_millis(10_000).unwrap();
    let broker = build_broker(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        clock,
        3600,
        MessagesConfig::default(),
        PolicyConfig::default(),
    );

    let alice_secret = register_session(&broker, "alice", Some(RegisterMode::Listen)).await;
    let _bob_secret = register_session(&broker, "bob", Some(RegisterMode::Listen)).await;

    let mut sent_ids = Vec::new();
    for idx in 0..5 {
        let body = format!("msg-{idx}");
        let id = send_direct(
            &broker,
            DirectSend {
                from: "alice",
                from_secret: &alice_secret,
                to: "bob",
                thread_id: None,
                body: &body,
                notify_after: Some(10),
                idempotency_key: None,
            },
        )
        .await;
        sent_ids.push(id);
    }

    // Batch limit 2 across 5 due messages executes 3 batches (2 + 2 + 1) and delivers all 5.
    assert_eq!(
        broker
            .process_due_unread_alerts_with_batch_limit(ts(20_000), 2)
            .await
            .unwrap(),
        5
    );
    assert_eq!(
        broker
            .process_due_unread_alerts_with_batch_limit(ts(20_000), 2)
            .await
            .unwrap(),
        0
    );

    let alerts = drain_inbox(&broker, "alice", &alice_secret).await;
    let alerted_ids: Vec<MessageId> = alerts
        .iter()
        .map(|a| {
            UnreadTimeoutAlertMeta::from_metadata(&a.metadata)
                .unwrap()
                .original_message_id
        })
        .collect();
    assert_eq!(alerted_ids, sent_ids);
}

#[tokio::test(start_paused = true)]
async fn background_sweeper_ticks_delivers_alert_and_stops_cleanly_on_cancel() {
    let clock = ManualClock::from_millis(10_000).unwrap();
    let messages_config = MessagesConfig {
        default_unread_alert_after_seconds: 30,
        unread_alert_poll_interval_ms: 500,
        ..MessagesConfig::default()
    };
    let broker = build_broker(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        clock.clone(),
        3600,
        messages_config,
        PolicyConfig::default(),
    );

    let alice_secret = register_session(&broker, "alice", Some(RegisterMode::Listen)).await;
    let _bob_secret = register_session(&broker, "bob", Some(RegisterMode::Listen)).await;

    let (alice_tx, mut alice_rx) = mpsc::channel(4);
    broker
        .push_channels()
        .register(sid("alice"), PushDriver::LocalEventBridge(alice_tx));

    let msg_id = send_direct(
        &broker,
        DirectSend {
            from: "alice",
            from_secret: &alice_secret,
            to: "bob",
            thread_id: Some("bg-sweep"),
            body: "please check",
            notify_after: Some(30), // due at 40_000
            idempotency_key: None,
        },
    )
    .await;

    let cancel = CancellationToken::new();
    let sweeper = broker.spawn_unread_alert_sweeper(cancel.clone());

    // Initial tick runs at t=10_000 (not due yet) -> no push event.
    tokio::task::yield_now().await;
    assert!(alice_rx.try_recv().is_err());

    // Advance ManualClock past deadline, then advance paused Tokio time by one poll interval.
    clock.set(ts(40_000));
    tokio::time::advance(Duration::from_millis(500)).await;

    let event = alice_rx
        .recv()
        .await
        .expect("background sweeper must push due alert on next poll tick");
    assert_eq!(
        UnreadTimeoutAlertMeta::from_metadata(&event.message.metadata)
            .unwrap()
            .original_message_id,
        msg_id
    );

    // Advance another poll interval: no duplicate push.
    tokio::time::advance(Duration::from_millis(500)).await;
    tokio::task::yield_now().await;
    assert!(alice_rx.try_recv().is_err());

    // Cancelling the token terminates the sweeper task cleanly.
    cancel.cancel();
    sweeper.await.unwrap();
}

/// Test double injecting one transient storage failure on `claim_due_unread_alerts` before
/// delegating to `InMemoryStore`.
struct FailOnceClaimStore {
    inner: InMemoryStore,
    fail_next_claim: Arc<AtomicBool>,
}

impl BrokerStore for FailOnceClaimStore {
    fn health_check(&self) -> Result<(), StorageError> {
        self.inner.health_check()
    }

    fn list_sessions(
        &self,
        now: TimestampMs,
        ttl_seconds: u64,
    ) -> Result<Vec<PeerSummary>, StorageError> {
        self.inner.list_sessions(now, ttl_seconds)
    }

    fn get_session(&self, session_id: &SessionId) -> Result<Option<SessionRecord>, StorageError> {
        self.inner.get_session(session_id)
    }

    fn verify_session_secret(
        &self,
        session_id: &SessionId,
        secret: &SessionSecret,
    ) -> Result<bool, StorageError> {
        self.inner.verify_session_secret(session_id, secret)
    }

    fn list_messages(
        &self,
        query: &MessageHistoryQuery,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        self.inner.list_messages(query)
    }

    fn get_message(
        &self,
        caller_session: &SessionId,
        message_id: MessageId,
    ) -> Result<MessageRecord, StorageError> {
        self.inner.get_message(caller_session, message_id)
    }

    fn query(
        &self,
        query: &crate::core::Query,
        ctx: &crate::storage::StorageQueryContext<'_>,
    ) -> Result<crate::core::QueryResponse, StorageError> {
        self.inner.query(query, ctx)
    }

    fn caller_awareness(
        &self,
        request: &crate::storage::CallerAwarenessRequest<'_>,
    ) -> Result<crate::storage::RawCallerAwareness, StorageError> {
        self.inner.caller_awareness(request)
    }

    fn mark_outbound_unread_surfaced(
        &mut self,
        from_session: &SessionId,
        message_ids: &[MessageId],
        now: TimestampMs,
    ) -> Result<usize, StorageError> {
        self.inner
            .mark_outbound_unread_surfaced(from_session, message_ids, now)
    }

    fn claim_resolved_outbound_unreads(
        &mut self,
        from_session: &SessionId,
        now: TimestampMs,
    ) -> Result<Vec<crate::core::ResolvedOutboundSummary>, StorageError> {
        self.inner
            .claim_resolved_outbound_unreads(from_session, now)
    }

    fn ack_message(&mut self, input: AckMessageInput) -> Result<MessageRecord, StorageError> {
        self.inner.ack_message(input)
    }

    fn ack_message_with_reverse_sync(
        &mut self,
        input: AckMessageInput,
        reverse_sync: Option<&crate::core::ReverseSyncContext>,
    ) -> Result<crate::storage::StoredAck, StorageError> {
        self.inner
            .ack_message_with_reverse_sync(input, reverse_sync)
    }

    fn register(&mut self, input: RegisterInput) -> Result<StoredRegistration, StorageError> {
        self.inner.register(input)
    }

    fn mark_session_exited(
        &mut self,
        session_id: &SessionId,
        exited_at: TimestampMs,
    ) -> Result<bool, StorageError> {
        self.inner.mark_session_exited(session_id, exited_at)
    }

    fn send_message(&mut self, input: SendMessageInput) -> Result<StoredMessage, StorageError> {
        self.inner.send_message(input)
    }

    fn send_messages_batch(
        &mut self,
        inputs: Vec<SendMessageInput>,
    ) -> Result<Vec<StoredMessage>, StorageError> {
        self.inner.send_messages_batch(inputs)
    }

    fn enqueue_federated_send(
        &mut self,
        input: crate::core::EnqueueFederatedSendInput,
    ) -> Result<crate::storage::StoredFederatedSend, StorageError> {
        self.inner.enqueue_federated_send(input)
    }

    fn ingest_federated_message(
        &mut self,
        input: crate::core::IngestFederatedMessageInput,
    ) -> Result<StoredMessage, StorageError> {
        self.inner.ingest_federated_message(input)
    }

    fn enqueue_relay_envelope(
        &mut self,
        input: crate::core::EnqueueRelayEnvelopeInput,
    ) -> Result<crate::storage::StoredOutboxEntry, StorageError> {
        self.inner.enqueue_relay_envelope(input)
    }

    fn claim_due_outbox_entries(
        &mut self,
        input: &crate::core::ClaimOutboxEntriesInput,
    ) -> Result<Vec<crate::core::FederationOutboxEntry>, StorageError> {
        self.inner.claim_due_outbox_entries(input)
    }

    fn mark_outbox_delivered(
        &mut self,
        input: crate::core::MarkOutboxDeliveredInput,
    ) -> Result<crate::storage::OutboxDeliveryOutcome, StorageError> {
        self.inner.mark_outbox_delivered(input)
    }

    fn mark_outbox_retry(
        &mut self,
        input: crate::core::MarkOutboxRetryInput,
    ) -> Result<crate::core::FederationOutboxEntry, StorageError> {
        self.inner.mark_outbox_retry(input)
    }

    fn mark_outbox_failed(
        &mut self,
        input: crate::core::MarkOutboxFailedInput,
    ) -> Result<crate::core::FederationOutboxEntry, StorageError> {
        self.inner.mark_outbox_failed(input)
    }

    fn pull_relay_envelopes(
        &self,
        input: &crate::core::PullRelayEnvelopesInput,
    ) -> Result<Vec<crate::core::FederationOutboxEntry>, StorageError> {
        self.inner.pull_relay_envelopes(input)
    }

    fn ack_relay_envelopes(
        &mut self,
        input: crate::core::AckRelayEnvelopesInput,
    ) -> Result<usize, StorageError> {
        self.inner.ack_relay_envelopes(input)
    }

    fn get_outbox_entry(
        &self,
        outbox_id: crate::core::OutboxId,
    ) -> Result<Option<crate::core::FederationOutboxEntry>, StorageError> {
        self.inner.get_outbox_entry(outbox_id)
    }

    fn list_outbox_entries(
        &self,
        state: Option<crate::core::FederationOutboxState>,
        limit: usize,
    ) -> Result<Vec<crate::core::FederationOutboxEntry>, StorageError> {
        self.inner.list_outbox_entries(state, limit)
    }

    fn apply_federated_delivery_receipt(
        &mut self,
        input: crate::core::ApplyDeliveryReceiptInput,
    ) -> Result<crate::core::ApplyDeliveryReceiptStatus, StorageError> {
        self.inner.apply_federated_delivery_receipt(input)
    }

    fn apply_federated_ack(
        &mut self,
        input: crate::core::ApplyFederatedAckInput,
    ) -> Result<crate::core::ApplyFederatedAckStatus, StorageError> {
        self.inner.apply_federated_ack(input)
    }

    fn apply_remote_revoke_request(
        &mut self,
        input: crate::core::ApplyRemoteRevokeRequestInput,
    ) -> Result<crate::core::ApplyRemoteRevokeStatus, StorageError> {
        self.inner.apply_remote_revoke_request(input)
    }

    fn reconcile_origin_revoke(
        &mut self,
        input: crate::core::ReconcileOriginRevokeInput,
    ) -> Result<crate::core::ReconcileOriginRevokeStatus, StorageError> {
        self.inner.reconcile_origin_revoke(input)
    }

    fn cancel_relay_message_or_enqueue_revoke(
        &mut self,
        input: crate::core::RelayRevokeInput,
    ) -> Result<crate::core::RelayRevokeStatus, StorageError> {
        self.inner.cancel_relay_message_or_enqueue_revoke(input)
    }

    fn settle_aborted_send_with_queued_revoke(
        &mut self,
        message_outbox_id: crate::core::OutboxId,
        now: TimestampMs,
    ) -> Result<Option<MessageRecord>, StorageError> {
        self.inner
            .settle_aborted_send_with_queued_revoke(message_outbox_id, now)
    }

    fn drain_unread(
        &mut self,
        session_id: &SessionId,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        self.inner.drain_unread(session_id, now, redelivery)
    }

    fn drain_unread_with_reverse_sync(
        &mut self,
        session_id: &SessionId,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
        reverse_sync: Option<&crate::core::ReverseSyncContext>,
    ) -> Result<crate::storage::StoredDrainUnread, StorageError> {
        self.inner
            .drain_unread_with_reverse_sync(session_id, now, redelivery, reverse_sync)
    }

    fn drain_matching_reply(
        &mut self,
        to_session: &SessionId,
        from_session: &SessionId,
        thread_id: Option<&str>,
        since: TimestampMs,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
    ) -> Result<Option<MessageRecord>, StorageError> {
        self.inner
            .drain_matching_reply(to_session, from_session, thread_id, since, now, redelivery)
    }

    fn drain_matching_reply_with_reverse_sync(
        &mut self,
        to_session: &SessionId,
        from_session: &SessionId,
        thread_id: Option<&str>,
        since: TimestampMs,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
        reverse_sync: Option<&crate::core::ReverseSyncContext>,
    ) -> Result<crate::storage::StoredDrainReply, StorageError> {
        self.inner.drain_matching_reply_with_reverse_sync(
            to_session,
            from_session,
            thread_id,
            since,
            now,
            redelivery,
            reverse_sync,
        )
    }

    fn revoke_message(
        &mut self,
        from_session: &SessionId,
        message_id: MessageId,
        now: TimestampMs,
    ) -> Result<MessageRecord, StorageError> {
        self.inner.revoke_message(from_session, message_id, now)
    }

    fn revoke_message_with_routing(
        &mut self,
        input: crate::core::RevokeMessageInput,
    ) -> Result<crate::storage::StoredRevoke, StorageError> {
        self.inner.revoke_message_with_routing(input)
    }

    fn claim_due_unread_alerts(
        &mut self,
        now: TimestampMs,
        limit: usize,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        if self.fail_next_claim.swap(false, Ordering::AcqRel) {
            return Err(StorageError::Io {
                path: "simulated.db".to_owned(),
                message: "transient busy failure".to_owned(),
            });
        }
        self.inner.claim_due_unread_alerts(now, limit)
    }

    fn claim_due_ack_expiry_alerts(
        &mut self,
        now: TimestampMs,
        limit: usize,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        self.inner.claim_due_ack_expiry_alerts(now, limit)
    }

    fn claim_and_enqueue_due_alerts(
        &mut self,
        kind: AlertSweepKind,
        ctx: &AlertSweepContext<'_>,
    ) -> Result<AlertSweepOutcome, StorageError> {
        if kind == AlertSweepKind::UnreadTimeout
            && self.fail_next_claim.swap(false, Ordering::AcqRel)
        {
            return Err(StorageError::Io {
                path: "simulated.db".to_owned(),
                message: "transient busy failure".to_owned(),
            });
        }
        self.inner.claim_and_enqueue_due_alerts(kind, ctx)
    }

    fn prune_expired(&mut self, now: TimestampMs, ttl_seconds: u64) -> Result<usize, StorageError> {
        self.inner.prune_expired(now, ttl_seconds)
    }

    fn load_mcp_session(
        &self,
        mcp_session_id: &str,
    ) -> Result<Option<StoredMcpSession>, StorageError> {
        self.inner.load_mcp_session(mcp_session_id)
    }

    fn save_mcp_session(&mut self, session: &StoredMcpSession) -> Result<(), StorageError> {
        self.inner.save_mcp_session(session)
    }

    fn bind_mcp_session(
        &mut self,
        mcp_session_id: &str,
        bound_session_id: &SessionId,
        session_epoch: u64,
        updated_at_ms: TimestampMs,
    ) -> Result<(), StorageError> {
        self.inner.bind_mcp_session(
            mcp_session_id,
            bound_session_id,
            session_epoch,
            updated_at_ms,
        )
    }

    fn delete_mcp_session(&mut self, mcp_session_id: &str) -> Result<(), StorageError> {
        self.inner.delete_mcp_session(mcp_session_id)
    }

    fn count_mcp_sessions_for_binding(
        &self,
        session_id: &SessionId,
        session_epoch: u64,
    ) -> Result<usize, StorageError> {
        self.inner
            .count_mcp_sessions_for_binding(session_id, session_epoch)
    }

    fn prune_detached_mcp_sessions(
        &mut self,
        now: TimestampMs,
        ttl_seconds: u64,
        max_detached: usize,
    ) -> Result<usize, StorageError> {
        self.inner
            .prune_detached_mcp_sessions(now, ttl_seconds, max_detached)
    }
}

#[tokio::test(start_paused = true)]
async fn background_sweeper_survives_transient_storage_errors() {
    let clock = ManualClock::from_millis(10_000).unwrap();
    let fail_flag = Arc::new(AtomicBool::new(true));
    let store = FailOnceClaimStore {
        inner: InMemoryStore::new(),
        fail_next_claim: fail_flag.clone(),
    };
    let messages_config = MessagesConfig {
        default_unread_alert_after_seconds: 10,
        unread_alert_poll_interval_ms: 250,
        ..MessagesConfig::default()
    };
    let broker = build_broker(
        Box::new(store),
        clock.clone(),
        3600,
        messages_config,
        PolicyConfig::default(),
    );

    let alice_secret = register_session(&broker, "alice", Some(RegisterMode::Listen)).await;
    let _bob_secret = register_session(&broker, "bob", Some(RegisterMode::Listen)).await;
    let (alice_tx, mut alice_rx) = mpsc::channel(4);
    broker
        .push_channels()
        .register(sid("alice"), PushDriver::LocalEventBridge(alice_tx));

    let msg_id = send_direct(
        &broker,
        DirectSend {
            from: "alice",
            from_secret: &alice_secret,
            to: "bob",
            thread_id: None,
            body: "recover after transient error",
            notify_after: Some(10),
            idempotency_key: None,
        },
    )
    .await;

    // Make the message immediately due before the first (failing) tick.
    clock.set(ts(25_000));
    let cancel = CancellationToken::new();
    let sweeper = broker.spawn_unread_alert_sweeper(cancel.clone());

    // First tick fails transiently; sweeper must stay alive.
    tokio::task::yield_now().await;
    assert!(!fail_flag.load(Ordering::Acquire));
    assert!(alice_rx.try_recv().is_err());

    // Second tick succeeds and pushes the due alert.
    tokio::time::advance(Duration::from_millis(250)).await;
    let event = alice_rx
        .recv()
        .await
        .expect("sweeper must recover on next tick after transient storage error");
    assert_eq!(
        UnreadTimeoutAlertMeta::from_metadata(&event.message.metadata)
            .unwrap()
            .original_message_id,
        msg_id
    );

    cancel.cancel();
    sweeper.await.unwrap();
}

#[tokio::test]
async fn concurrent_sweeper_ticks_fire_each_due_message_at_most_once() {
    let clock = ManualClock::from_millis(10_000).unwrap();
    let broker = build_broker(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        clock,
        3600,
        MessagesConfig::default(),
        PolicyConfig::default(),
    );

    let alice_secret = register_session(&broker, "alice", Some(RegisterMode::Listen)).await;
    let _bob_secret = register_session(&broker, "bob", Some(RegisterMode::Listen)).await;

    for idx in 0..4 {
        let body = format!("concurrent-{idx}");
        let _ = send_direct(
            &broker,
            DirectSend {
                from: "alice",
                from_secret: &alice_secret,
                to: "bob",
                thread_id: None,
                body: &body,
                notify_after: Some(10),
                idempotency_key: None,
            },
        )
        .await;
    }

    let (r1, r2, r3, r4) = tokio::join!(
        broker.process_due_unread_alerts(ts(25_000)),
        broker.process_due_unread_alerts(ts(25_000)),
        broker.process_due_unread_alerts(ts(25_000)),
        broker.process_due_unread_alerts(ts(25_000)),
    );
    let total = r1.unwrap() + r2.unwrap() + r3.unwrap() + r4.unwrap();
    assert_eq!(total, 4);

    let alerts = drain_inbox(&broker, "alice", &alice_secret).await;
    assert_eq!(alerts.len(), 4);
}

#[tokio::test(start_paused = true)]
async fn background_sweeper_stops_cleanly_on_broker_begin_shutdown() {
    let clock = ManualClock::from_millis(10_000).unwrap();
    let broker = build_broker(
        Box::new(InMemoryStore::new()),
        clock,
        3600,
        MessagesConfig::default(),
        PolicyConfig::default(),
    );

    let cancel = CancellationToken::new();
    let sweeper = broker.spawn_unread_alert_sweeper(cancel);
    tokio::task::yield_now().await;

    let _ = broker.begin_shutdown();
    sweeper.await.unwrap();
}

#[tokio::test]
async fn wait_for_message_renders_synthetic_unread_timeout_alert_with_compact_alert_formatter() {
    let clock = ManualClock::from_millis(10_000).unwrap();
    let broker = build_broker(
        Box::new(InMemoryStore::new()),
        clock.clone(),
        3600,
        MessagesConfig::default(),
        PolicyConfig::default(),
    );

    // Codex sessions have `echo_rendered: true`, exercising `WaitOutcome::into_response`.
    let alice_secret = register_session(&broker, "alice", Some(RegisterMode::Listen)).await;
    let _bob_secret = register_session(&broker, "bob", Some(RegisterMode::Listen)).await;

    let orig_id = send_direct(
        &broker,
        DirectSend {
            from: "alice",
            from_secret: &alice_secret,
            to: "bob",
            thread_id: Some("Release check"),
            body: "Ready to deploy?",
            notify_after: Some(300),
            idempotency_key: None,
        },
    )
    .await;

    // Advance 5 minutes so the unread-timeout alert becomes due and fires.
    clock.set_millis(310_000).unwrap();
    let enqueued = broker.process_due_unread_alerts(ts(310_000)).await.unwrap();
    assert_eq!(enqueued, 1);

    let (_sid, envelope) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("alice".to_owned()),
                session_secret: Some(alice_secret),
                timeout_seconds: Some(0),
                vendor: None,
                workspace: None,
                description: None,
                mode: None,
            },
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();

    assert!(envelope.data.echo_rendered);
    let rendered = envelope.data.rendered.as_deref().unwrap();
    let expected_header = format!(
        "⏳ ❯ Unread after 5m: 🤖·`bob`  🧵·`\"Release check\"`  🔖·`{orig_id}` (still pending, idle)"
    );
    assert!(
        rendered.starts_with(&expected_header),
        "expected compact unread alert card, got: {rendered:?}"
    );
    assert!(
        !rendered.contains("📩 ❮❮❮"),
        "synthetic unread alert must not use generic inbound peer header: {rendered:?}"
    );
}

#[tokio::test]
async fn started_ack_lease_expiry_emits_single_alert_respects_suppression_and_rearms_on_heartbeat()
{
    use crate::core::{AckState, AckStatus, AckTimeoutAlertMeta};
    use crate::protocol::mcp::AckMessageParams;

    let clock = ManualClock::from_millis(10_000).unwrap();
    let broker = build_broker(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        clock.clone(),
        60,
        MessagesConfig {
            default_ack_timeout_seconds: 10,
            redeliver_on_ack_timeout: true,
            max_delivery_attempts: 3,
            default_unread_alert_after_seconds: 0,
            ..MessagesConfig::default()
        },
        PolicyConfig::default(),
    );

    let alice_secret = register_session(&broker, "alice", Some(RegisterMode::Listen)).await;
    let send_only_secret =
        register_session(&broker, "sender-only", Some(RegisterMode::SendOnly)).await;
    let bob_secret = register_session(&broker, "bob", Some(RegisterMode::Listen)).await;

    // 1. Send require_ack messages from alice and send-only sender to bob.
    let m_started = broker
        .send_message(
            SendMessageParams {
                from_session: Some("alice".to_owned()),
                session_secret: Some(alice_secret.clone()),
                to_session: Some("bob".to_owned()),
                thread_id: Some("Deploy".to_owned()),
                body: "deploy v2".to_owned(),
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
        .unwrap()
        .id;

    let m_accepted = broker
        .send_message(
            SendMessageParams {
                from_session: Some("alice".to_owned()),
                session_secret: Some(alice_secret.clone()),
                to_session: Some("bob".to_owned()),
                body: "pre-start only".to_owned(),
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
        .unwrap()
        .id;

    let m_send_only = broker
        .send_message(
            SendMessageParams {
                from_session: Some("sender-only".to_owned()),
                session_secret: Some(send_only_secret),
                to_session: Some("bob".to_owned()),
                body: "from send-only".to_owned(),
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
        .unwrap()
        .id;

    // Bob drains all three at t = 10_000.
    let drained = drain_inbox(&broker, "bob", &bob_secret).await;
    assert_eq!(drained.len(), 3);

    // At t = 12_000: bob starts m_started & m_send_only, and only accepts m_accepted.
    clock.set_millis(12_000).unwrap();
    for (id, status) in [
        (m_started, AckStatus::Started),
        (m_send_only, AckStatus::Started),
        (m_accepted, AckStatus::Accepted),
    ] {
        broker
            .ack_message(
                AckMessageParams {
                    message_id: id.as_i64(),
                    status,
                    note: None,
                    session_id: Some("bob".to_owned()),
                    session_secret: Some(bob_secret.clone()),
                },
                None,
            )
            .await
            .unwrap();
    }

    // Before renewed deadline (22_000): zero alerts due.
    assert_eq!(
        broker
            .process_due_ack_expiry_alerts(ts(21_999))
            .await
            .unwrap(),
        0
    );

    // At t = 22_000: m_started emits 1 alert to alice; m_send_only is claimed & suppressed; m_accepted is ignored.
    clock.set_millis(22_000).unwrap();
    assert_eq!(
        broker
            .process_due_ack_expiry_alerts(ts(22_000))
            .await
            .unwrap(),
        1
    );
    // Repeated tick at t = 23_000 emits 0 (at-most-once per lease).
    assert_eq!(
        broker
            .process_due_ack_expiry_alerts(ts(23_000))
            .await
            .unwrap(),
        0
    );

    let alice_alerts = drain_inbox(&broker, "alice", &alice_secret).await;
    assert_eq!(alice_alerts.len(), 1);
    let alert = &alice_alerts[0];
    assert_eq!(alert.from_session, sid(BROKER_SYSTEM_SESSION_ID));
    assert!(!alert.require_ack);
    assert_eq!(alert.unread_alert_at, None);
    assert_eq!(
        AckTimeoutAlertMeta::from_metadata(&alert.metadata),
        Some(AckTimeoutAlertMeta {
            original_message_id: m_started,
            original_to_session: sid("bob"),
            ack_state: AckState::Started,
            recipient_status: Some(RecipientStatus::Idle),
            waited_seconds: 10,
        })
    );

    // Heartbeating `started -> started` at t = 25_000 renews deadline to 35_000 and re-arms alerting.
    clock.set_millis(25_000).unwrap();
    broker
        .ack_message(
            AckMessageParams {
                message_id: m_started.as_i64(),
                status: AckStatus::Started,
                note: Some("resumed".to_owned()),
                session_id: Some("bob".to_owned()),
                session_secret: Some(bob_secret),
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        broker
            .process_due_ack_expiry_alerts(ts(34_999))
            .await
            .unwrap(),
        0
    );
    clock.set_millis(35_000).unwrap();
    assert_eq!(
        broker
            .process_due_ack_expiry_alerts(ts(35_000))
            .await
            .unwrap(),
        1
    );
    let second_alerts = drain_inbox(&broker, "alice", &alice_secret).await;
    assert_eq!(second_alerts.len(), 1);
    assert_eq!(
        AckTimeoutAlertMeta::from_metadata(&second_alerts[0].metadata)
            .unwrap()
            .original_message_id,
        m_started
    );
}

#[tokio::test]
async fn ack_timeout_alert_covers_wait_render_suppression_anti_loop_and_multi_batch() {
    use crate::core::{ALERT_KIND_ACK_TIMEOUT, AckStatus};
    use crate::protocol::mcp::AckMessageParams;

    let clock = ManualClock::from_millis(10_000).unwrap();
    let broker = build_broker(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        clock.clone(),
        30,
        MessagesConfig {
            default_ack_timeout_seconds: 10,
            redeliver_on_ack_timeout: false,
            max_delivery_attempts: 3,
            default_unread_alert_after_seconds: 0,
            ..MessagesConfig::default()
        },
        PolicyConfig::default(),
    );

    let alice_secret = register_session(&broker, "alice", Some(RegisterMode::Listen)).await;
    let exited_secret =
        register_session(&broker, "exited-sender", Some(RegisterMode::Listen)).await;
    let bob_secret = register_session(&broker, "bob", Some(RegisterMode::Listen)).await;

    // 5 started messages from alice to exercise multi-batch claiming (batch_limit = 2).
    let mut alice_ids = Vec::new();
    for i in 0..5_i64 {
        let id = broker
            .send_message(
                SendMessageParams {
                    from_session: Some("alice".to_owned()),
                    session_secret: Some(alice_secret.clone()),
                    to_session: Some("bob".to_owned()),
                    thread_id: Some(format!("Batch-{i}")),
                    body: format!("job {i}"),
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
            .unwrap()
            .id;
        alice_ids.push(id);
    }

    // Message from a sender who will exit before the lease lapses (SenderInactive).
    let exited_msg = broker
        .send_message(
            SendMessageParams {
                from_session: Some("exited-sender".to_owned()),
                session_secret: Some(exited_secret),
                to_session: Some("bob".to_owned()),
                body: "from exited".to_owned(),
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
        .unwrap()
        .id;

    // Manually injected started messages for SenderUnregistered and SyntheticAlert anti-loop.
    let (ghost_msg, synthetic_msg) = {
        let mut store = broker.store.lock().await;
        let ghost = store
            .send_message(SendMessageInput {
                from_session: sid("ghost-sender"),
                to_session: sid("bob"),
                thread_id: None,
                idempotency_key: None,
                body: "from unregistered".to_owned(),
                metadata: BTreeMap::new(),
                require_ack: true,
                ack_timeout_seconds: Some(10),
                unread_alert_at: None,
                now: ts(10_000),
            })
            .unwrap()
            .message
            .id;
        let synthetic = store
            .send_message(SendMessageInput {
                from_session: sid(BROKER_SYSTEM_SESSION_ID),
                to_session: sid("bob"),
                thread_id: None,
                idempotency_key: None,
                body: "manually tagged ack alert".to_owned(),
                metadata: BTreeMap::from([(
                    ALERT_META_KIND_KEY.to_owned(),
                    ALERT_KIND_ACK_TIMEOUT.to_owned(),
                )]),
                require_ack: true,
                ack_timeout_seconds: Some(10),
                unread_alert_at: None,
                now: ts(10_000),
            })
            .unwrap()
            .message
            .id;
        (ghost, synthetic)
    };

    // Bob drains and starts all 8 messages at t = 11_000 (deadline = 21_000).
    let _ = drain_inbox(&broker, "bob", &bob_secret).await;
    clock.set_millis(11_000).unwrap();
    for id in alice_ids
        .iter()
        .copied()
        .chain([exited_msg, ghost_msg, synthetic_msg])
    {
        broker
            .ack_message(
                AckMessageParams {
                    message_id: id.as_i64(),
                    status: AckStatus::Started,
                    note: None,
                    session_id: Some("bob".to_owned()),
                    session_secret: Some(bob_secret.clone()),
                },
                None,
            )
            .await
            .unwrap();
    }

    // Mark exited-sender as exited before sweep.
    {
        let mut store = broker.store.lock().await;
        store
            .mark_session_exited(&sid("exited-sender"), ts(12_000))
            .unwrap();
    }

    // Sweep at t = 21_000 with batch_limit = 2 -> enqueues 5 alerts for alice, suppresses exited/ghost/synthetic.
    clock.set_millis(21_000).unwrap();
    let enqueued = broker
        .process_due_ack_expiry_alerts_with_batch_limit(ts(21_000), 2)
        .await
        .unwrap();
    assert_eq!(enqueued, 5);

    // WaitOutcome::into_response renders synthetic ack_timeout_alert via compact alert banner (echo_rendered: true).
    let (_sid, envelope) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("alice".to_owned()),
                session_secret: Some(alice_secret),
                timeout_seconds: Some(0),
                vendor: None,
                workspace: None,
                description: None,
                mode: None,
            },
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(envelope.data.messages.len(), 5);
    assert!(envelope.data.echo_rendered);
    let rendered = envelope.data.rendered.as_deref().unwrap();
    let expected_first = format!(
        "⏳ ❯ Ack lease expired after 10s: 🤖·`bob`  🧵·`\"Batch-0\"`  🔖·`{}` (still started, idle)",
        alice_ids[0]
    );
    assert!(
        rendered.contains(&expected_first),
        "expected compact ack alert card in rendered wait response, got: {rendered:?}"
    );
    assert!(
        !rendered.contains("📩 ❮❮❮"),
        "synthetic ack alert must not use generic inbound peer header: {rendered:?}"
    );
}

#[tokio::test]
async fn alert_sweep_rolls_back_atomically_and_skips_wakeups_on_mid_batch_storage_failure() {
    use crate::core::AckStatus;
    use crate::protocol::mcp::AckMessageParams;

    let clock = ManualClock::from_millis(10_000).unwrap();
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("broker-alerts-atomic.sqlite3");

    let store = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full).unwrap();
    let broker = build_broker(
        Box::new(store),
        clock.clone(),
        3_600,
        MessagesConfig::default(),
        PolicyConfig::default(),
    );

    let alice_secret = register_session(&broker, "alice", Some(RegisterMode::Listen)).await;
    let bob_secret = register_session(&broker, "bob", Some(RegisterMode::Listen)).await;

    // Register a push channel subscriber for alice so any leaked wakeup/push is caught immediately.
    let (push_tx, mut push_rx) = mpsc::channel(16);
    broker
        .channels
        .register(sid("alice"), PushDriver::LocalEventBridge(push_tx));

    let u1 = send_direct(
        &broker,
        DirectSend {
            from: "alice",
            from_secret: &alice_secret,
            to: "bob",
            thread_id: Some("u-ok"),
            body: "first unread",
            notify_after: Some(10),
            idempotency_key: None,
        },
    )
    .await;
    let u2 = send_direct(
        &broker,
        DirectSend {
            from: "alice",
            from_secret: &alice_secret,
            to: "bob",
            thread_id: Some("u-fail"),
            body: "second unread",
            notify_after: Some(10),
            idempotency_key: None,
        },
    )
    .await;

    let a1 = broker
        .send_message(
            SendMessageParams {
                from_session: Some("alice".to_owned()),
                session_secret: Some(alice_secret.clone()),
                to_session: Some("bob".to_owned()),
                thread_id: Some("a-ok".to_owned()),
                body: "first ack".to_owned(),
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
        .unwrap()
        .id;
    let a2 = broker
        .send_message(
            SendMessageParams {
                from_session: Some("alice".to_owned()),
                session_secret: Some(alice_secret.clone()),
                to_session: Some("bob".to_owned()),
                thread_id: Some("a-fail".to_owned()),
                body: "second ack".to_owned(),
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
        .unwrap()
        .id;

    clock.set_millis(11_000).unwrap();
    for id in [a1, a2] {
        broker
            .ack_message(
                AckMessageParams {
                    message_id: id.as_i64(),
                    status: AckStatus::Started,
                    note: None,
                    session_id: Some("bob".to_owned()),
                    session_secret: Some(bob_secret.clone()),
                },
                None,
            )
            .await
            .unwrap();
    }

    // Install a persistent trigger on the database that aborts on the 2nd synthetic alert.
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER fail_second_alert
             BEFORE INSERT ON messages
             WHEN NEW.from_session = '_broker' AND NEW.thread_id IN ('u-fail', 'a-fail')
             BEGIN
                 SELECT RAISE(ABORT, 'injected broker alert failure');
             END;",
        )
        .unwrap();
    }

    // Both sweeps must fail atomically with zero pushes and zero persisted stamps.
    assert!(broker.process_due_unread_alerts(ts(25_000)).await.is_err());
    assert!(
        broker
            .process_due_ack_expiry_alerts(ts(25_000))
            .await
            .is_err()
    );
    assert!(
        push_rx.try_recv().is_err(),
        "rolled-back alert sweeps must not push or wake recipients"
    );

    for id in [u1, u2] {
        let rec = broker
            .get_message(Some("alice"), Some(&alice_secret), id.as_i64(), None)
            .await
            .unwrap()
            .message;
        assert_eq!(rec.unread_alert_sent_at, None);
    }
    for id in [a1, a2] {
        let rec = broker
            .get_message(Some("alice"), Some(&alice_secret), id.as_i64(), None)
            .await
            .unwrap()
            .message;
        assert_eq!(rec.ack_expiry_alert_sent_at, None);
    }

    // Dropping the trigger allows both sweeps to succeed cleanly on retry.
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch("DROP TRIGGER fail_second_alert;")
            .unwrap();
    }
    assert_eq!(
        broker.process_due_unread_alerts(ts(25_000)).await.unwrap(),
        2
    );
    assert_eq!(
        broker
            .process_due_ack_expiry_alerts(ts(25_000))
            .await
            .unwrap(),
        2
    );

    let mut pushed = 0usize;
    while push_rx.try_recv().is_ok() {
        pushed += 1;
    }
    assert_eq!(pushed, 4);
}

async fn run_queued_for_peer_unread_alert_and_deferred_ack_deadline_suite(
    store_factory: impl Fn() -> Box<dyn BrokerStore>,
) {
    use crate::broker::{ResolvedFederationConfig, ResolvedFederationPeer};
    use crate::config::FederationMode;
    use crate::core::{
        ALERT_META_DELIVERY_STATE_KEY, DeliveryStatus, MarkOutboxDeliveredInput, NodeId,
        RenderTarget, format_unread_alert,
    };
    use std::collections::BTreeSet;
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

    let clock = ManualClock::from_millis(100_000).unwrap();
    let broker = BrokerService::with_options(
        store_factory(),
        BrokerOptions::new(
            SessionsConfig {
                ttl_seconds: 3600,
                max_wait_seconds: 0,
                identities: BTreeMap::new(),
            },
            shipped_display_format(),
        )
        .with_messages_config(MessagesConfig {
            default_unread_alert_after_seconds: 60,
            unread_alert_poll_interval_ms: 100,
            ..MessagesConfig::default()
        })
        .with_clock(Arc::new(clock.clone()))
        .with_timing_dir(None)
        .with_federation(federation),
    );

    let hank_secret = register_session(&broker, "hank", Some(RegisterMode::Listen)).await;

    // 1. Outbound `queued_for_peer` message with BOTH `require_ack` (10s timeout) and unread alert (30s).
    let queued_resp = broker
        .send_message(
            SendMessageParams {
                from_session: Some("hank".to_owned()),
                session_secret: Some(hank_secret.clone()),
                to_session: Some("agnes@laptop-2".to_owned()),
                thread_id: Some("offline-handoff".to_owned()),
                body: "sync when laptop-2 wakes".to_owned(),
                require_ack: Some(true),
                ack_timeout_seconds: Some(10),
                notify_if_unread_after_seconds: Some(30),
                ..SendMessageParams::default()
            },
            None,
        )
        .await
        .unwrap()
        .data;
    let queued_id = queued_resp.message.as_ref().unwrap().id;
    assert_eq!(
        queued_resp.message.as_ref().unwrap().status,
        DeliveryStatus::QueuedForPeer
    );

    // 2. Second `queued_for_peer` message that gets revoked before deadline (must never fire alert).
    let revoked_id = broker
        .send_message(
            SendMessageParams {
                from_session: Some("hank".to_owned()),
                session_secret: Some(hank_secret.clone()),
                to_session: Some("agnes@laptop-2".to_owned()),
                body: "cancelled before reconnect".to_owned(),
                notify_if_unread_after_seconds: Some(30),
                ..SendMessageParams::default()
            },
            None,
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
                from_session: Some("hank".to_owned()),
                session_secret: Some(hank_secret.clone()),
                message_id: revoked_id.as_i64(),
            },
            None,
        )
        .await
        .unwrap();

    // 3. `ack_deadline_at_ms` stays `None` while `queued_for_peer` and ack-expiry sweeper never
    //    claims or expires it even far past `created_at + ack_timeout_seconds` (110_000).
    let before_record = broker
        .get_message(Some("hank"), Some(&hank_secret), queued_id.as_i64(), None)
        .await
        .unwrap()
        .message;
    assert_eq!(before_record.ack_deadline_at_ms, None);
    assert!(!before_record.is_ack_expired(ts(500_000)));
    assert_eq!(
        broker
            .process_due_ack_expiry_alerts(ts(500_000))
            .await
            .unwrap(),
        0
    );

    // 4. Before unread-alert deadline (129_999): zero alerts fire.
    assert_eq!(
        broker.process_due_unread_alerts(ts(129_999)).await.unwrap(),
        0
    );

    // 5. At deadline (130_000): fires ONCE with honest partition-aware body, metadata, and card.
    assert_eq!(
        broker.process_due_unread_alerts(ts(130_000)).await.unwrap(),
        1
    );
    assert_eq!(
        broker.process_due_unread_alerts(ts(180_000)).await.unwrap(),
        0
    );

    let alerts = drain_inbox(&broker, "hank", &hank_secret).await;
    assert_eq!(alerts.len(), 1);
    let alert = &alerts[0];
    assert_eq!(alert.from_session, sid(BROKER_SYSTEM_SESSION_ID));
    assert_eq!(alert.to_session, sid("hank"));
    assert_eq!(alert.thread_id.as_deref(), Some("offline-handoff"));
    assert!(
        alert
            .body
            .contains("still queued_for_peer; peer laptop-2 unreachable or buffered"),
        "unexpected partition alert body: {}",
        alert.body
    );
    assert!(
        !alert.body.contains("stale"),
        "partition alert body must never claim remote peer is locally stale: {}",
        alert.body
    );
    assert_eq!(
        alert
            .metadata
            .get(ALERT_META_DELIVERY_STATE_KEY)
            .map(String::as_str),
        Some("queued_for_peer")
    );
    assert!(
        !alert.metadata.contains_key(ALERT_META_RECIPIENT_STATUS_KEY),
        "partition alert metadata must omit local recipient_status"
    );
    assert_eq!(
        UnreadTimeoutAlertMeta::from_metadata(&alert.metadata),
        Some(UnreadTimeoutAlertMeta {
            original_message_id: queued_id,
            original_to_session: sid("agnes@laptop-2"),
            delivery_state: DeliveryState::QueuedForPeer,
            recipient_status: None,
            waited_seconds: 30,
        })
    );
    let rendered = format_unread_alert(alert, &shipped_display_format(), RenderTarget::Plain);
    assert_eq!(
        rendered,
        format!(
            "⏳ ❯ Unread after 30s: 🤖·agnes@laptop-2  🧵·\"offline-handoff\"  🔖·{queued_id} (still queued_for_peer; peer laptop-2 unreachable or buffered)"
        )
    );

    // 6. After destination confirms ingest (`queued_for_peer` -> `pending`), `ack_deadline_at_ms`
    //    STILL stays `None` until remote recipient actually receives/drains the message.
    {
        let mut store = broker.store.lock().await;
        let outbox = store.list_outbox_entries(None, 10).unwrap();
        let entry = outbox
            .iter()
            .find(|e| e.local_message_id == Some(queued_id))
            .unwrap();
        let outcome = store
            .mark_outbox_delivered(MarkOutboxDeliveredInput {
                outbox_id: entry.id,
                destination_confirmed: true,
                next_hop_node: None,
                now: ts(200_000),
            })
            .unwrap();
        let promoted = outcome.local_message.unwrap();
        assert_eq!(promoted.status, DeliveryStatus::Pending);
        assert_eq!(promoted.ack_deadline_at_ms, None);
        assert!(!promoted.is_ack_expired(ts(500_000)));
    }
    assert_eq!(
        broker
            .process_due_ack_expiry_alerts(ts(500_000))
            .await
            .unwrap(),
        0
    );

    // 7. Once reverse `delivery_receipt` confirms remote recipient drain at t=600_000 and
    //    reverse `ack (started)` arrives at t=602_000, `ack_deadline_at_ms` activates (610_000)
    //    then renews (612_000), and ack-expiry sweeper emits an honest remote `AckTimeoutAlertMeta`
    //    with `recipient_status: None` (never forging local `stale`).
    let queued_env_id = broker
        .get_message(Some("hank"), Some(&hank_secret), queued_id.as_i64(), None)
        .await
        .unwrap()
        .message
        .envelope_id
        .expect("federated send carries envelope_id");
    {
        let mut store = broker.store.lock().await;
        let receipt_status = store
            .apply_federated_delivery_receipt(crate::core::ApplyDeliveryReceiptInput {
                local_node: NodeId::parse("laptop-1").unwrap(),
                reporting_node: NodeId::parse("laptop-2").unwrap(),
                original_envelope_id: queued_env_id.clone(),
                revoke_outbox_id: None,
                delivered_at: ts(600_000),
                now: ts(600_000),
            })
            .unwrap();
        assert!(matches!(
            receipt_status,
            crate::core::ApplyDeliveryReceiptStatus::Applied(ref msg)
                if msg.ack_deadline_at_ms == Some(ts(610_000))
        ));
        let ack_status = store
            .apply_federated_ack(crate::core::ApplyFederatedAckInput {
                local_node: NodeId::parse("laptop-1").unwrap(),
                reporting_node: NodeId::parse("laptop-2").unwrap(),
                original_envelope_id: queued_env_id,
                ack_status: crate::core::AckStatus::Started,
                ack_note: Some("working remotely".to_owned()),
                updated_at: ts(602_000),
                delivered_at: Some(ts(600_000)),
                now: ts(602_000),
            })
            .unwrap();
        assert!(matches!(
            ack_status,
            crate::core::ApplyFederatedAckStatus::Applied(ref msg)
                if msg.ack_deadline_at_ms == Some(ts(612_000))
        ));
    }
    assert_eq!(
        broker
            .process_due_ack_expiry_alerts(ts(611_999))
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        broker
            .process_due_ack_expiry_alerts(ts(612_000))
            .await
            .unwrap(),
        1
    );
    let ack_alerts = drain_inbox(&broker, "hank", &hank_secret).await;
    assert_eq!(ack_alerts.len(), 1);
    let ack_alert = &ack_alerts[0];
    assert!(
        !ack_alert
            .metadata
            .contains_key(ALERT_META_RECIPIENT_STATUS_KEY),
        "remote ack-expiry alert must omit local recipient_status"
    );
    assert!(
        !ack_alert.body.contains("stale"),
        "remote ack-expiry alert must never claim remote peer is locally stale: {}",
        ack_alert.body
    );
    assert_eq!(
        crate::core::AckTimeoutAlertMeta::from_metadata(&ack_alert.metadata),
        Some(crate::core::AckTimeoutAlertMeta {
            original_message_id: queued_id,
            original_to_session: sid("agnes@laptop-2"),
            ack_state: crate::core::AckState::Started,
            recipient_status: None,
            waited_seconds: 10,
        })
    );
    assert_eq!(
        crate::core::display::format_broker_alert_plain_with_style(
            ack_alert,
            &shipped_display_format(),
        ),
        format!(
            "⏳ ❯ Ack lease expired after 10s: 🤖·agnes@laptop-2  🧵·\"offline-handoff\"  🔖·{queued_id} (still started on peer laptop-2)"
        )
    );
}

#[tokio::test]
async fn queued_for_peer_unread_alerts_and_deferred_ack_deadlines_work_in_memory() {
    run_queued_for_peer_unread_alert_and_deferred_ack_deadline_suite(|| {
        Box::new(InMemoryStore::new())
    })
    .await;
}

#[tokio::test]
async fn queued_for_peer_unread_alerts_and_deferred_ack_deadlines_work_in_sqlite() {
    run_queued_for_peer_unread_alert_and_deferred_ack_deadline_suite(|| {
        Box::new(SqliteStore::open_in_memory().unwrap())
    })
    .await;
}
