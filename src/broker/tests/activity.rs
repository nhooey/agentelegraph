use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::broker::{BrokerOptions, BrokerService, ManualClock};
use crate::config::SessionsConfig;
use crate::core::{
    DeliveryState, MessageFilter, Query, QueryResponse, QuerySort, RecipientStatus, TimestampMs,
};
use crate::protocol::mcp::{RegisterParams, SendMessageParams, WaitForMessageParams};
use crate::storage::InMemoryStore;

use super::shipped_display_format;

#[tokio::test(start_paused = true)]
async fn broker_activity_joins_live_listener_status_and_uses_manual_clock() {
    let t0 = 1_700_000_000_000_i64;
    let clock = Arc::new(ManualClock::new(TimestampMs::new(t0).unwrap()));
    let options = BrokerOptions::new(
        SessionsConfig {
            ttl_seconds: 60,
            max_wait_seconds: 0,
            identities: BTreeMap::new(),
        },
        shipped_display_format(),
    )
    .with_clock(clock.clone());
    let broker = BrokerService::with_options(Box::new(InMemoryStore::new()), options);

    for name in ["hank", "agnes", "ops"] {
        broker
            .register(
                RegisterParams {
                    session_id: Some(name.to_owned()),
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
            .unwrap();
    }

    // Send an unreplied threaded message to `ops`, drain it so `ops` can park on wait_for_message.
    let hank_to_ops = broker
        .send_message(
            SendMessageParams {
                from_session: Some("hank".to_owned()),
                to_session: Some("ops".to_owned()),
                thread_id: Some("LiveWait".to_owned()),
                body: "BROKER_UNIT_SECRET_1".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(
                &crate::core::SessionId::parse("hank").unwrap(),
            )),
        )
        .await
        .unwrap();
    let msg_ops_id = hank_to_ops.data.message.as_ref().unwrap().id;
    let ops_sid = crate::core::SessionId::parse("ops").unwrap();
    broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("ops".to_owned()),
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&super::bound(&ops_sid)),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();

    // Send a pending message to `agnes` (who stays idle, then becomes stale after 65s).
    clock.advance_ms(10_000);
    let hank_to_agnes = broker
        .send_message(
            SendMessageParams {
                from_session: Some("hank".to_owned()),
                to_session: Some("agnes".to_owned()),
                thread_id: Some("PendingTask".to_owned()),
                body: "BROKER_UNIT_SECRET_2".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(
                &crate::core::SessionId::parse("hank").unwrap(),
            )),
        )
        .await
        .unwrap();
    let msg_agnes_id = hank_to_agnes.data.message.as_ref().unwrap().id;

    // Park a live waiter for `ops` so WakeupHub marks `ops` as Listening.
    let cancel = CancellationToken::new();
    let waiter_broker = broker.clone();
    let waiter_cancel = cancel.clone();
    let waiter_sid = ops_sid.clone();
    let waiter_task = tokio::spawn(async move {
        let _ = waiter_broker
            .wait_for_message(
                WaitForMessageParams {
                    session_id: Some("ops".to_owned()),
                    timeout_seconds: Some(-1),
                    ..WaitForMessageParams::default()
                },
                Some(&super::bound(&waiter_sid)),
                None,
                waiter_cancel,
            )
            .await;
    });

    // Wait until `ops` has an active waiter registered.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while !broker.has_active_listener(&ops_sid) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "ops waiter must register in WakeupHub"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // At t0 + 22s: `ops` is Listening (age 22s), `agnes` is Idle (age 12s).
    clock.advance_ms(12_000);
    let metadata_query = Query {
        view: crate::core::QueryView::Messages,
        messages: Some(MessageFilter::default()),
        sort: Some(QuerySort::AgeDesc),
        include_body: false,
        ..Query::default()
    };
    let QueryResponse::Messages(rows_idle) = broker
        .query(metadata_query.clone(), None)
        .await
        .unwrap()
        .data
    else {
        panic!("expected messages response");
    };
    assert_eq!(rows_idle.len(), 2);
    assert_eq!(rows_idle[0].id, msg_ops_id);
    assert_eq!(rows_idle[0].age_seconds, 22);
    assert_eq!(
        rows_idle[0].recipient_status,
        Some(RecipientStatus::Listening)
    );
    assert_eq!(rows_idle[1].id, msg_agnes_id);
    assert_eq!(rows_idle[1].age_seconds, 12);
    assert_eq!(rows_idle[1].state, DeliveryState::Pending);
    assert_eq!(rows_idle[1].recipient_status, Some(RecipientStatus::Idle));

    // Advance past agnes's 60s TTL (to t0 + 70s): `ops` still Listening, `agnes` now Stale!
    clock.advance_ms(48_000);
    let QueryResponse::Messages(rows_stale) =
        broker.query(metadata_query, None).await.unwrap().data
    else {
        panic!("expected messages response");
    };
    assert_eq!(
        rows_stale[0].recipient_status,
        Some(RecipientStatus::Listening)
    );
    assert_eq!(rows_stale[0].age_seconds, 70);
    assert_eq!(rows_stale[1].recipient_status, Some(RecipientStatus::Stale));
    assert_eq!(rows_stale[1].age_seconds, 60);

    // Verify zero body leakage in JSON.
    let raw = serde_json::to_string(&rows_stale).unwrap();
    assert!(!raw.contains("BROKER_UNIT_SECRET_"));

    cancel.cancel();
    let _ = waiter_task.await;
}
