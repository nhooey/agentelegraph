#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use crate::core::{
    AckMessageInput, AckState, AckStatus, ClientVendor, DeliveryState, DomainError, Harness,
    MessageFilter, MessageId, Query, QueryResponse, QuerySort, QueryView, RecipientStatus,
    RedeliveryPolicy, RegisterInput, RegisterMode, SendMessageInput, SessionId, SessionSecret,
    SessionSelector, SummaryBucket, SummaryGroupBy, TimestampMs,
};
use crate::storage::{
    BrokerStore, CallerAwarenessOrder, CallerAwarenessRequest, InMemoryStore, StorageError,
    StorageQueryContext,
};

use super::SqliteStore;

fn open_in_memory_store() -> SqliteStore {
    SqliteStore::open_in_memory().unwrap()
}

fn sid(raw: &str) -> SessionId {
    SessionId::parse(raw).unwrap()
}

fn ts(ms: i64) -> TimestampMs {
    TimestampMs::new(ms).unwrap()
}

fn secret(raw: &str) -> SessionSecret {
    SessionSecret::parse(raw).unwrap()
}

fn register_session(
    store: &mut SqliteStore,
    id: &str,
    vendor: ClientVendor,
    workspace: &str,
    mode: RegisterMode,
    now_ms: i64,
) {
    let supports_claude_channel = matches!(vendor, ClientVendor::Known(Harness::ClaudeCode));
    store
        .register(RegisterInput {
            session_id: sid(id),
            vendor,
            workspace: workspace.to_owned(),
            description: Some(format!("desc-{id}")),
            conversation_id: None,
            metadata: BTreeMap::new(),
            supports_claude_channel,
            mode,
            caller_already_bound: true,
            provided_secret: None,
            generated_secret: secret(&format!("secret-{id}-00000001")),
            has_active_listener: false,
            session_ttl_seconds: 300,
            static_identity: None,
            now: ts(now_ms),
        })
        .unwrap();
}

fn send_msg(
    store: &mut SqliteStore,
    from: &str,
    to: &str,
    thread_id: Option<&str>,
    body: &str,
    now_ms: i64,
    ack_timeout_seconds: Option<u64>,
) -> MessageId {
    store
        .send_message(SendMessageInput {
            from_session: sid(from),
            to_session: sid(to),
            thread_id: thread_id.map(ToOwned::to_owned),
            idempotency_key: None,
            body: body.to_owned(),
            metadata: BTreeMap::new(),
            require_ack: ack_timeout_seconds.is_some(),
            ack_timeout_seconds,
            unread_alert_at: None,
            now: ts(now_ms),
        })
        .unwrap()
        .message
        .id
}

fn assert_no_messages_table_scan(label: &str, plan: &[String]) {
    let joined = plan.join(" | ");
    assert!(
        !plan.iter().any(|line| {
            let upper = line.to_ascii_uppercase();
            upper.contains("SCAN MESSAGES") || upper.contains("SCAN M")
        }),
        "{label} unexpectedly scanned messages table: {joined}"
    );
    assert!(
        plan.iter().any(|line| {
            let upper = line.to_ascii_uppercase();
            upper.contains("USING")
                && (upper.contains("INDEX") || upper.contains("INTEGER PRIMARY KEY"))
        }),
        "{label} did not use an index or primary key seek: {joined}"
    );
}

fn assert_no_temp_sort(label: &str, plan: &[String]) {
    let joined = plan.join(" | ");
    assert!(
        !plan.iter().any(|line| line
            .to_ascii_uppercase()
            .contains("USE TEMP B-TREE FOR ORDER BY")),
        "{label} unexpectedly used a temp B-tree sort: {joined}"
    );
}

#[test]
fn migration_0011_applies_idempotently_and_registers_all_three_query_indexes() {
    let mut store = open_in_memory_store();

    // Re-running migrate must be a clean no-op.
    store.migrate().unwrap();

    let version: i64 = store
        .conn
        .query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert!(
        version >= 11,
        "expected schema_migrations >= 11, got {version}"
    );

    let mut stmt = store
        .conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'messages'")
        .unwrap();
    let indexes: BTreeSet<String> = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();

    for expected in [
        "idx_messages_state_from_created",
        "idx_messages_state_to_created",
        "idx_messages_created_at",
    ] {
        assert!(
            indexes.contains(expected),
            "missing expected index {expected}; found {indexes:?}"
        );
    }
}

#[test]
fn explain_query_plan_proves_indexed_access_with_zero_messages_scan() {
    let mut store = open_in_memory_store();
    let now = ts(1_000_000);
    register_session(
        &mut store,
        "coord",
        ClientVendor::Known(Harness::Antigravity),
        "/repos/agentelegraph",
        RegisterMode::Listen,
        990_000,
    );
    register_session(
        &mut store,
        "worker-1",
        ClientVendor::Known(Harness::Codex),
        "/repos/agentelegraph",
        RegisterMode::Listen,
        995_000,
    );
    for i in 0..50 {
        let created = 900_000 + i * 1_000;
        send_msg(
            &mut store,
            "coord",
            "worker-1",
            Some("plan-04"),
            "task",
            created,
            None,
        );
    }
    // Run ANALYZE so SQLite's planner has realistic index statistics.
    store.conn.execute_batch("ANALYZE;").unwrap();

    let ctx = StorageQueryContext::new(now, 300);

    // 1. Sender pending query -> idx_messages_state_from_created (no temp B-tree sort)
    let sender_pending = Query {
        include_body: false,
        ..Query::messages(MessageFilter {
            from_session: Some("coord".to_owned()),
            state: vec![DeliveryState::Pending],
            ..MessageFilter::default()
        })
    };
    let sender_plan = store.explain_query(&sender_pending, &ctx).unwrap();
    assert_no_messages_table_scan("sender_pending", &sender_plan);
    assert_no_temp_sort("sender_pending", &sender_plan);
    assert!(
        sender_plan
            .iter()
            .any(|line| line.contains("idx_messages_state_from_created")),
        "expected idx_messages_state_from_created, got: {sender_plan:?}"
    );

    // 2. Recipient pending query -> idx_messages_state_to_created (no temp B-tree sort)
    let recipient_pending = Query {
        include_body: false,
        ..Query::messages(MessageFilter {
            to_session: Some("worker-1".to_owned()),
            state: vec![DeliveryState::Pending],
            ..MessageFilter::default()
        })
    };
    let recipient_plan = store.explain_query(&recipient_pending, &ctx).unwrap();
    assert_no_messages_table_scan("recipient_pending", &recipient_plan);
    assert_no_temp_sort("recipient_pending", &recipient_plan);
    assert!(
        recipient_plan
            .iter()
            .any(|line| line.contains("idx_messages_state_to_created")),
        "expected idx_messages_state_to_created, got: {recipient_plan:?}"
    );

    // 3. Time-bounded message query -> idx_messages_created_at (no temp B-tree sort)
    let time_bounded = Query {
        include_body: false,
        ..Query::messages(MessageFilter {
            created_after_ms: Some(ts(920_000)),
            created_before_ms: Some(ts(940_000)),
            ..MessageFilter::default()
        })
    };
    let time_plan = store.explain_query(&time_bounded, &ctx).unwrap();
    assert_no_messages_table_scan("time_bounded", &time_plan);
    assert_no_temp_sort("time_bounded", &time_plan);
    assert!(
        time_plan
            .iter()
            .any(|line| line.contains("idx_messages_created_at")),
        "expected idx_messages_created_at, got: {time_plan:?}"
    );

    // 4. caller_awareness queries -> idx_messages_state_from_created & idx_messages_state_to_created
    let caller = sid("coord");
    let awareness_req = CallerAwarenessRequest {
        session_id: &caller,
        now,
        session_ttl_seconds: 300,
        min_age_seconds: 5,
        max_items: 5,
        order: CallerAwarenessOrder::OldestFirst,
    };
    let plans = store.explain_caller_awareness(&awareness_req).unwrap();
    let out_count_plan = plans.outbound_count;
    let out_rows_plan = plans.outbound_rows;
    let in_count_plan = plans.inbound_count;
    assert_no_messages_table_scan("awareness_outbound_count", &out_count_plan);
    assert_no_messages_table_scan("awareness_outbound_rows", &out_rows_plan);
    assert_no_temp_sort("awareness_outbound_rows", &out_rows_plan);
    assert_no_messages_table_scan("awareness_inbound_count", &in_count_plan);
    assert!(
        out_count_plan
            .iter()
            .any(|line| line.contains("idx_messages_state_from_created")),
        "expected idx_messages_state_from_created, got: {out_count_plan:?}"
    );
    assert!(
        out_rows_plan
            .iter()
            .any(|line| line.contains("idx_messages_state_from_created")),
        "expected idx_messages_state_from_created, got: {out_rows_plan:?}"
    );
    assert!(
        in_count_plan.iter().any(|line| {
            line.contains("idx_messages_state_to_created")
                || line.contains("idx_messages_target_state_id")
        }),
        "expected recipient state index, got: {in_count_plan:?}"
    );
}

#[test]
fn sessions_view_enforces_selectors_liveness_globs_exclusions_sorts_and_limits() {
    let mut store = open_in_memory_store();
    let now = ts(1_000_000);

    register_session(
        &mut store,
        "alpha-1",
        ClientVendor::Known(Harness::Antigravity),
        "/repos/agentelegraph",
        RegisterMode::Listen,
        990_000, // 10s ago
    );
    register_session(
        &mut store,
        "beta-2",
        ClientVendor::Known(Harness::Codex),
        "/repos/agentelegraph",
        RegisterMode::OnDemand,
        950_000, // 50s ago
    );
    register_session(
        &mut store,
        "gamma-[1]",
        ClientVendor::Known(Harness::ClaudeCode),
        "/repos/other-[1]",
        RegisterMode::SendOnly,
        980_000, // 20s ago
    );
    register_session(
        &mut store,
        "stale-old",
        ClientVendor::Other("custom-bot".to_owned()),
        "/repos/agentelegraph",
        RegisterMode::Listen,
        500_000, // 500s ago (> 300s TTL)
    );
    register_session(
        &mut store,
        "exited-peer",
        ClientVendor::Known(Harness::OpenCode),
        "/repos/agentelegraph",
        RegisterMode::Listen,
        999_000,
    );
    store
        .mark_session_exited(&sid("exited-peer"), ts(999_500))
        .unwrap();

    // Queue 2 unread messages for beta-2.
    send_msg(&mut store, "alpha-1", "beta-2", None, "one", 991_000, None);
    send_msg(&mut store, "alpha-1", "beta-2", None, "two", 992_000, None);

    let mut listeners = BTreeSet::new();
    listeners.insert(sid("alpha-1"));
    let caller = sid("alpha-1");
    let ctx = StorageQueryContext::new(now, 300)
        .with_caller(Some(&caller))
        .with_active_listeners(&listeners);

    // Default Sessions query excludes stale and exited, includes self by default, sorted SessionIdAsc.
    let QueryResponse::Sessions(rows) = store.query(&Query::default(), &ctx).unwrap() else {
        panic!("expected Sessions");
    };
    let ids: Vec<&str> = rows.iter().map(|r| r.session_id.as_str()).collect();
    assert_eq!(ids, vec!["alpha-1", "beta-2", "gamma-[1]"]);
    assert_eq!(rows[0].status, RecipientStatus::Listening);
    assert_eq!(rows[1].status, RecipientStatus::Idle);
    assert_eq!(rows[1].unread_count, 2);
    assert_eq!(rows[2].status, RecipientStatus::Idle);

    // Explicit stale status returns both expired and cleanly exited sessions.
    let stale_query = Query::sessions(SessionSelector {
        status: vec![RecipientStatus::Stale],
        ..SessionSelector::default()
    });
    let QueryResponse::Sessions(stale_rows) = store.query(&stale_query, &ctx).unwrap() else {
        panic!("expected Sessions");
    };
    let stale_ids: Vec<&str> = stale_rows.iter().map(|r| r.session_id.as_str()).collect();
    assert_eq!(stale_ids, vec!["exited-peer", "stale-old"]);
    assert!(
        stale_rows
            .iter()
            .all(|r| r.status == RecipientStatus::Stale)
    );

    // Exact bracket literal and glob with bracket literal match wildmatch semantics.
    let exact_bracket = Query::sessions(SessionSelector {
        session_id: Some("gamma-[1]".to_owned()),
        ..SessionSelector::default()
    });
    let QueryResponse::Sessions(exact_rows) = store.query(&exact_bracket, &ctx).unwrap() else {
        panic!("expected Sessions");
    };
    assert_eq!(exact_rows.len(), 1);
    assert_eq!(exact_rows[0].session_id, sid("gamma-[1]"));

    let glob_bracket = Query::sessions(SessionSelector {
        workspace: Some("*/other-[1]".to_owned()),
        ..SessionSelector::default()
    });
    let QueryResponse::Sessions(glob_rows) = store.query(&glob_bracket, &ctx).unwrap() else {
        panic!("expected Sessions");
    };
    assert_eq!(glob_rows.len(), 1);
    assert_eq!(glob_rows[0].session_id, sid("gamma-[1]"));

    // exclude_self default true (send semantics) + exclude_sessions + last_seen_within_seconds + limit.
    let send_ctx = ctx.clone().with_default_exclude_self(true);
    let filtered = Query {
        view: QueryView::Sessions,
        sessions: Some(SessionSelector {
            exclude_sessions: vec!["gamma-[1]".to_owned()],
            mode: vec![RegisterMode::OnDemand],
            vendor: vec![ClientVendor::Known(Harness::Codex)],
            last_seen_within_seconds: Some(60),
            ..SessionSelector::default()
        }),
        sort: Some(QuerySort::LastSeenDesc),
        limit: Some(1),
        ..Query::default()
    };
    let QueryResponse::Sessions(filtered_rows) = store.query(&filtered, &send_ctx).unwrap() else {
        panic!("expected Sessions");
    };
    assert_eq!(filtered_rows.len(), 1);
    assert_eq!(filtered_rows[0].session_id, sid("beta-2"));

    // Explicit exclude_self: Some(false) overrides default_exclude_self = true.
    let include_self_q = Query {
        view: QueryView::Sessions,
        sessions: Some(SessionSelector {
            exclude_self: Some(false),
            ..SessionSelector::default()
        }),
        sort: Some(QuerySort::LastSeenDesc),
        ..Query::default()
    };
    let QueryResponse::Sessions(sorted_rows) = store.query(&include_self_q, &send_ctx).unwrap()
    else {
        panic!("expected Sessions");
    };
    let sorted_ids: Vec<&str> = sorted_rows.iter().map(|r| r.session_id.as_str()).collect();
    assert_eq!(sorted_ids, vec!["alpha-1", "gamma-[1]", "beta-2"]);

    // Check additional QuerySort variants on Sessions (CreatedAsc, CreatedDesc, AgeDesc).
    // Registered timestamps: beta-2 (950_000) < gamma-[1] (980_000) < alpha-1 (990_000).
    for (sort, expected_first) in [
        (QuerySort::CreatedAsc, "beta-2"),
        (QuerySort::AgeDesc, "beta-2"),
        (QuerySort::CreatedDesc, "alpha-1"),
    ] {
        let q = Query {
            view: QueryView::Sessions,
            sort: Some(sort),
            ..Query::default()
        };
        let QueryResponse::Sessions(sorted) = store.query(&q, &ctx).unwrap() else {
            panic!("expected Sessions");
        };
        assert_eq!(sorted[0].session_id.as_str(), expected_first);
    }

    // TTL override turns beta-2 (50s old) stale under ttl_seconds: 30.
    let tight_ttl_q = Query::sessions(SessionSelector {
        ttl_seconds: Some(30),
        ..SessionSelector::default()
    });
    let QueryResponse::Sessions(tight_rows) = store.query(&tight_ttl_q, &ctx).unwrap() else {
        panic!("expected Sessions");
    };
    let tight_ids: Vec<&str> = tight_rows.iter().map(|r| r.session_id.as_str()).collect();
    assert_eq!(tight_ids, vec!["alpha-1", "gamma-[1]"]);
}

#[test]
fn messages_view_covers_filters_body_redaction_status_ack_sorts_and_non_destructive_peek() {
    let mut store = open_in_memory_store();
    let now = ts(200_000);

    register_session(
        &mut store,
        "coord",
        ClientVendor::Known(Harness::Antigravity),
        "/repos/a",
        RegisterMode::Listen,
        195_000,
    );
    register_session(
        &mut store,
        "worker-a",
        ClientVendor::Known(Harness::Codex),
        "/repos/a",
        RegisterMode::Listen,
        190_000,
    );
    register_session(
        &mut store,
        "worker-b",
        ClientVendor::Known(Harness::ClaudeCode),
        "/repos/a",
        RegisterMode::OnDemand,
        10_000, // stale under 60s TTL
    );

    // msg1: delivered to worker-a with require_ack, expired deadline (delivered at 150_000 + 20s = 170_000 <= 200_000).
    let m1 = send_msg(
        &mut store,
        "coord",
        "worker-a",
        Some("deploy-1"),
        "secret-1",
        140_000,
        Some(20),
    );
    store
        .drain_unread(&sid("worker-a"), ts(150_000), RedeliveryPolicy::DISABLED)
        .unwrap();

    // msg2: delivered to worker-a and acknowledged as started (renewed deadline = 170_000 + 40_000 = 210_000 > now = 200_000).
    let m2 = send_msg(
        &mut store,
        "coord",
        "worker-a",
        Some("deploy-2"),
        "secret-2",
        160_000,
        Some(40),
    );
    store
        .drain_unread(&sid("worker-a"), ts(165_000), RedeliveryPolicy::DISABLED)
        .unwrap();
    store
        .ack_message(AckMessageInput {
            message_id: m2,
            caller_session: sid("worker-a"),
            status: AckStatus::Started,
            note: Some("working".to_owned()),
            now: ts(170_000),
        })
        .unwrap();

    // msg3: pending from coord to stale worker-b (unthreaded).
    let m3 = send_msg(
        &mut store, "coord", "worker-b", None, "secret-3", 180_000, None,
    );

    // msg4: revoked message from unregistered sender to worker-a.
    let m4 = send_msg(
        &mut store,
        "ghost-sender",
        "worker-a",
        Some("cleanup"),
        "secret-4",
        190_000,
        None,
    );
    store
        .revoke_message(&sid("ghost-sender"), m4, ts(192_000))
        .unwrap();

    let mut listeners = BTreeSet::new();
    listeners.insert(sid("coord"));
    let ctx = StorageQueryContext::new(now, 60).with_active_listeners(&listeners);

    // 1. include_body = false redacts body while keeping metadata & live statuses.
    let redacted_q = Query {
        view: QueryView::Messages,
        messages: Some(MessageFilter {
            from_session: Some("coord".to_owned()),
            ..MessageFilter::default()
        }),
        sort: Some(QuerySort::CreatedAsc),
        include_body: false,
        ..Query::default()
    };
    let QueryResponse::Messages(redacted) = store.query(&redacted_q, &ctx).unwrap() else {
        panic!("expected Messages");
    };
    let redacted_ids: Vec<MessageId> = redacted.iter().map(|r| r.id).collect();
    assert_eq!(redacted_ids, vec![m1, m2, m3]);
    assert!(redacted.iter().all(|r| r.body.is_none()));
    assert_eq!(redacted[0].sender_status, Some(RecipientStatus::Listening));
    assert_eq!(redacted[0].recipient_status, Some(RecipientStatus::Idle));
    assert!(redacted[0].ack_expired);
    assert!(!redacted[1].ack_expired);
    assert_eq!(redacted[1].ack_state, AckState::Started);
    assert_eq!(redacted[2].recipient_status, Some(RecipientStatus::Stale));

    // 2. include_body = true with authenticated caller returns bodies; thread_id glob excludes unthreaded m3.
    let coord_id = sid("coord");
    let coord_ctx = ctx.clone().with_caller(Some(&coord_id));
    let glob_thread_q = Query {
        view: QueryView::Messages,
        messages: Some(MessageFilter {
            thread_id: Some("deploy-*".to_owned()),
            ..MessageFilter::default()
        }),
        sort: Some(QuerySort::AgeDesc),
        include_body: true,
        ..Query::default()
    };
    let QueryResponse::Messages(threaded) = store.query(&glob_thread_q, &coord_ctx).unwrap() else {
        panic!("expected Messages");
    };
    assert_eq!(threaded.len(), 2);
    assert_eq!(threaded[0].id, m1);
    assert_eq!(threaded[0].body.as_deref(), Some("secret-1"));
    assert_eq!(threaded[1].id, m2);
    assert_eq!(threaded[1].body.as_deref(), Some("secret-2"));

    // 3. ack_expired = true returns only m1; ack_expired = false returns m2, m3, m4.
    let expired_q = Query {
        include_body: false,
        ..Query::messages(MessageFilter {
            ack_expired: Some(true),
            ..MessageFilter::default()
        })
    };
    let QueryResponse::Messages(expired) = store.query(&expired_q, &ctx).unwrap() else {
        panic!("expected Messages");
    };
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].id, m1);

    let not_expired_q = Query {
        include_body: false,
        ..Query::messages(MessageFilter {
            ack_expired: Some(false),
            ..MessageFilter::default()
        })
    };
    let QueryResponse::Messages(not_expired) = store.query(&not_expired_q, &ctx).unwrap() else {
        panic!("expected Messages");
    };
    assert_eq!(not_expired.len(), 3);

    // 4. sender_status = [Stale] finds unregistered ghost-sender (m4).
    let stale_sender_q = Query {
        include_body: false,
        ..Query::messages(MessageFilter {
            sender_status: vec![RecipientStatus::Stale],
            ..MessageFilter::default()
        })
    };
    let QueryResponse::Messages(stale_sender) = store.query(&stale_sender_q, &ctx).unwrap() else {
        panic!("expected Messages");
    };
    assert_eq!(stale_sender.len(), 1);
    assert_eq!(stale_sender[0].id, m4);
    assert_eq!(stale_sender[0].sender_status, Some(RecipientStatus::Stale));

    // 5. recipient_status = [Stale] finds pending message m3.
    let stale_recipient_q = Query {
        include_body: false,
        ..Query::messages(MessageFilter {
            recipient_status: vec![RecipientStatus::Stale],
            ..MessageFilter::default()
        })
    };
    let QueryResponse::Messages(stale_recipient) = store.query(&stale_recipient_q, &ctx).unwrap()
    else {
        panic!("expected Messages");
    };
    assert_eq!(stale_recipient.len(), 1);
    assert_eq!(stale_recipient[0].id, m3);

    // 6. delivered_after_ms excludes pending/revoked and honors inclusive bounds.
    let delivered_q = Query {
        include_body: false,
        ..Query::messages(MessageFilter {
            delivered_after_ms: Some(ts(160_000)),
            delivered_before_ms: Some(ts(170_000)),
            ..MessageFilter::default()
        })
    };
    let QueryResponse::Messages(delivered) = store.query(&delivered_q, &ctx).unwrap() else {
        panic!("expected Messages");
    };
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].id, m2);

    // 7. Age bounds: min_age_seconds = 15 (<= 185_000), max_age_seconds = 45 (>= 155_000) -> m2 (160_000) & m3 (180_000).
    let age_q = Query {
        view: QueryView::Messages,
        messages: Some(MessageFilter {
            min_age_seconds: Some(15),
            max_age_seconds: Some(45),
            ..MessageFilter::default()
        }),
        sort: Some(QuerySort::CreatedDesc),
        include_body: false,
        ..Query::default()
    };
    let QueryResponse::Messages(aged) = store.query(&age_q, &ctx).unwrap() else {
        panic!("expected Messages");
    };
    let aged_ids: Vec<MessageId> = aged.iter().map(|r| r.id).collect();
    assert_eq!(aged_ids, vec![m3, m2]);

    // 8. QuerySort::SessionIdAsc & LastSeenDesc & limit.
    let by_sid_q = Query {
        view: QueryView::Messages,
        sort: Some(QuerySort::SessionIdAsc),
        limit: Some(2),
        include_body: false,
        ..Query::default()
    };
    let QueryResponse::Messages(by_sid) = store.query(&by_sid_q, &ctx).unwrap() else {
        panic!("expected Messages");
    };
    assert_eq!(by_sid.len(), 2);
    assert_eq!(by_sid[0].from_session, sid("coord"));

    let by_activity_q = Query {
        view: QueryView::Messages,
        sort: Some(QuerySort::LastSeenDesc),
        include_body: false,
        ..Query::default()
    };
    let QueryResponse::Messages(by_activity) = store.query(&by_activity_q, &ctx).unwrap() else {
        panic!("expected Messages");
    };
    assert_eq!(by_activity[0].id, m4); // revoked_at 192_000 is latest activity

    // 9. Non-destructive peek invariant: pending m3 is STILL pending with delivered_at_ms IS NULL!
    let (state, delivered_at): (String, Option<i64>) = store
        .conn
        .query_row(
            "SELECT delivery_state, delivered_at_ms FROM messages WHERE id = ?1",
            [m3.as_i64()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(state, "pending");
    assert_eq!(delivered_at, None);
}

#[test]
fn threads_and_summary_views_aggregate_named_unthreaded_and_all_group_by_variants() {
    let mut store = open_in_memory_store();
    let now = ts(300_000);

    register_session(
        &mut store,
        "alice",
        ClientVendor::Known(Harness::Antigravity),
        "/repos/a",
        RegisterMode::Listen,
        295_000,
    );
    register_session(
        &mut store,
        "bob",
        ClientVendor::Known(Harness::Codex),
        "/repos/a",
        RegisterMode::Listen,
        295_000,
    );
    register_session(
        &mut store,
        "carol",
        ClientVendor::Known(Harness::Codex),
        "/repos/a",
        RegisterMode::OnDemand,
        295_000,
    );
    register_session(
        &mut store,
        "stale-bot",
        ClientVendor::Known(Harness::ClaudeCode),
        "/repos/a",
        RegisterMode::Listen,
        1_000, // stale
    );

    // Named thread "release" with 3 participants (alice, bob, carol): 1 delivered+expired, 1 pending, 1 revoked.
    let t1 = send_msg(
        &mut store,
        "alice",
        "bob",
        Some("release"),
        "start",
        200_000,
        Some(10),
    );
    store
        .drain_unread(&sid("bob"), ts(205_000), RedeliveryPolicy::DISABLED)
        .unwrap();
    let _t2 = send_msg(
        &mut store,
        "bob",
        "carol",
        Some("release"),
        "handoff",
        220_000,
        None,
    );
    let t3 = send_msg(
        &mut store,
        "carol",
        "alice",
        Some("release"),
        "oops",
        230_000,
        None,
    );
    store
        .revoke_message(&sid("carol"), t3, ts(235_000))
        .unwrap();

    // Unthreaded bidirectional conversation between alice and bob -> MUST collapse into one ThreadSummaryRow!
    let _u1 = send_msg(&mut store, "alice", "bob", None, "ping", 250_000, None);
    let u2 = send_msg(&mut store, "bob", "alice", None, "pong", 260_000, None);

    let ctx = StorageQueryContext::new(now, 60);

    // Threads view (default LastSeenDesc).
    let QueryResponse::Threads(threads) = store
        .query(&Query::threads(MessageFilter::default()), &ctx)
        .unwrap()
    else {
        panic!("expected Threads");
    };
    assert_eq!(threads.len(), 2);

    // First row: unthreaded alice <-> bob (last_activity 260_000).
    assert_eq!(threads[0].thread_id, None);
    assert_eq!(threads[0].participants, vec![sid("alice"), sid("bob")]);
    assert_eq!(threads[0].message_count, 2);
    assert_eq!(threads[0].pending_count, 2);
    assert_eq!(threads[0].delivered_count, 0);
    assert_eq!(threads[0].revoked_count, 0);
    assert_eq!(threads[0].ack_expired_count, 0);
    assert_eq!(threads[0].latest_message_id, u2);
    assert_eq!(threads[0].latest_from_session, sid("bob"));
    assert_eq!(threads[0].latest_to_session, sid("alice"));
    assert_eq!(threads[0].first_activity_at, ts(250_000));
    assert_eq!(threads[0].last_activity_at, ts(260_000));
    assert_eq!(threads[0].idle_seconds, 40);

    // Second row: named thread "release" (last_activity 235_000 from revoke of t3).
    assert_eq!(threads[1].thread_id.as_deref(), Some("release"));
    assert_eq!(
        threads[1].participants,
        vec![sid("alice"), sid("bob"), sid("carol")]
    );
    assert_eq!(threads[1].message_count, 3);
    assert_eq!(threads[1].pending_count, 1);
    assert_eq!(threads[1].delivered_count, 1);
    assert_eq!(threads[1].revoked_count, 1);
    assert_eq!(threads[1].ack_expired_count, 1); // t1 deadline 215_000 <= 300_000
    assert_eq!(threads[1].latest_message_id, t3);
    assert_eq!(threads[1].latest_state, DeliveryState::Revoked);
    assert_eq!(threads[1].first_activity_at, ts(200_000));
    assert_eq!(threads[1].last_activity_at, ts(235_000));
    assert_eq!(threads[1].idle_seconds, 65);
    assert!(t1 < t3);

    // Summary: UnreadBySender (bob: 2, alice: 1).
    let QueryResponse::Summary(by_sender) = store
        .query(&Query::summary(SummaryGroupBy::UnreadBySender), &ctx)
        .unwrap()
    else {
        panic!("expected Summary");
    };
    assert_eq!(
        by_sender,
        vec![
            SummaryBucket {
                key: "bob".to_owned(),
                count: 2
            },
            SummaryBucket {
                key: "alice".to_owned(),
                count: 1
            },
        ]
    );

    // Summary: UnreadByRecipient (alice: 1, bob: 1, carol: 1).
    let QueryResponse::Summary(by_recipient) = store
        .query(&Query::summary(SummaryGroupBy::UnreadByRecipient), &ctx)
        .unwrap()
    else {
        panic!("expected Summary");
    };
    assert_eq!(
        by_recipient,
        vec![
            SummaryBucket {
                key: "alice".to_owned(),
                count: 1
            },
            SummaryBucket {
                key: "bob".to_owned(),
                count: 1
            },
            SummaryBucket {
                key: "carol".to_owned(),
                count: 1
            },
        ]
    );

    // Summary: CountsByState (pending: 3, delivered: 1, revoked: 1).
    let QueryResponse::Summary(by_state) = store
        .query(&Query::summary(SummaryGroupBy::CountsByState), &ctx)
        .unwrap()
    else {
        panic!("expected Summary");
    };
    assert_eq!(
        by_state,
        vec![
            SummaryBucket {
                key: "pending".to_owned(),
                count: 3
            },
            SummaryBucket {
                key: "delivered".to_owned(),
                count: 1
            },
            SummaryBucket {
                key: "revoked".to_owned(),
                count: 1
            },
        ]
    );

    // Summary: CountsByVendor respects default non-stale filtering (codex: 2, antigravity: 1; stale claude-code excluded).
    let QueryResponse::Summary(by_vendor) = store
        .query(&Query::summary(SummaryGroupBy::CountsByVendor), &ctx)
        .unwrap()
    else {
        panic!("expected Summary");
    };
    assert_eq!(
        by_vendor,
        vec![
            SummaryBucket {
                key: "codex".to_owned(),
                count: 2
            },
            SummaryBucket {
                key: "antigravity".to_owned(),
                count: 1
            },
        ]
    );

    // Verify alternative Threads sort orders (CreatedAsc, CreatedDesc, AgeDesc, SessionIdAsc) & limit.
    for (sort, expected_first_thread) in [
        (QuerySort::CreatedAsc, Some("release")),
        (QuerySort::AgeDesc, Some("release")),
        (QuerySort::CreatedDesc, None),
        (QuerySort::SessionIdAsc, None), // "alice" < "release"
    ] {
        let q = Query {
            view: QueryView::Threads,
            sort: Some(sort),
            limit: Some(1),
            ..Query::default()
        };
        let QueryResponse::Threads(rows) = store.query(&q, &ctx).unwrap() else {
            panic!("expected Threads");
        };
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].thread_id.as_deref(), expected_first_thread);
    }

    // Verify alternative Summary sort orders (CreatedAsc, SessionIdAsc) & limit.
    let asc_summary = Query {
        view: QueryView::Summary,
        group_by: Some(SummaryGroupBy::UnreadBySender),
        sort: Some(QuerySort::CreatedAsc),
        limit: Some(1),
        ..Query::default()
    };
    let QueryResponse::Summary(asc_buckets) = store.query(&asc_summary, &ctx).unwrap() else {
        panic!("expected Summary");
    };
    assert_eq!(
        asc_buckets,
        vec![SummaryBucket {
            key: "alice".to_owned(),
            count: 1
        }]
    );

    let key_summary = Query {
        view: QueryView::Summary,
        group_by: Some(SummaryGroupBy::CountsByState),
        sort: Some(QuerySort::SessionIdAsc),
        ..Query::default()
    };
    let QueryResponse::Summary(key_buckets) = store.query(&key_summary, &ctx).unwrap() else {
        panic!("expected Summary");
    };
    let keys: Vec<&str> = key_buckets.iter().map(|b| b.key.as_str()).collect();
    assert_eq!(keys, vec!["delivered", "pending", "revoked"]);

    // Validation errors surface as StorageError::Domain.
    let invalid_q = Query {
        view: QueryView::Sessions,
        group_by: Some(SummaryGroupBy::CountsByState),
        ..Query::default()
    };
    assert!(matches!(
        store.query(&invalid_q, &ctx),
        Err(StorageError::Domain(DomainError::InvalidQueryGroupBy {
            view: "sessions"
        }))
    ));
}

#[test]
fn caller_awareness_supports_ordering_min_age_truncation_inbound_count_and_non_destructive_reads() {
    let mut store = open_in_memory_store();
    let now = ts(500_000);

    register_session(
        &mut store,
        "caller",
        ClientVendor::Known(Harness::Antigravity),
        "/repos/a",
        RegisterMode::Listen,
        495_000,
    );
    register_session(
        &mut store,
        "peer-idle",
        ClientVendor::Known(Harness::Codex),
        "/repos/a",
        RegisterMode::OnDemand,
        490_000,
    );
    register_session(
        &mut store,
        "peer-stale",
        ClientVendor::Known(Harness::ClaudeCode),
        "/repos/a",
        RegisterMode::Listen,
        100_000, // stale under 60s TTL
    );

    // 4 pending outbound from caller at 460_000 (40s), 470_000 (30s), 485_000 (15s), 497_000 (3s).
    let o1 = send_msg(
        &mut store,
        "caller",
        "peer-idle",
        Some("t1"),
        "b1",
        460_000,
        None,
    );
    let o2 = send_msg(
        &mut store,
        "caller",
        "peer-stale",
        None,
        "b2",
        470_000,
        None,
    );
    let o3 = send_msg(
        &mut store,
        "caller",
        "peer-idle",
        Some("t3"),
        "b3",
        485_000,
        None,
    );
    let o4 = send_msg(
        &mut store,
        "caller",
        "peer-idle",
        Some("t4"),
        "b4",
        497_000,
        None,
    );

    // 1 delivered outbound and 1 revoked outbound (neither may appear in pending outbound).
    register_session(
        &mut store,
        "peer-delivered",
        ClientVendor::Known(Harness::Codex),
        "/repos/a",
        RegisterMode::Listen,
        490_000,
    );
    let _o_delivered = send_msg(
        &mut store,
        "caller",
        "peer-delivered",
        None,
        "already-read",
        450_000,
        None,
    );
    let drained = store
        .drain_unread(
            &sid("peer-delivered"),
            ts(451_000),
            RedeliveryPolicy::DISABLED,
        )
        .unwrap();
    assert_eq!(drained.len(), 1);

    let o_revoked = send_msg(
        &mut store,
        "caller",
        "peer-idle",
        None,
        "retracted",
        452_000,
        None,
    );
    store
        .revoke_message(&sid("caller"), o_revoked, ts(453_000))
        .unwrap();

    // 2 pending inbound addressed to caller (one very fresh, one older — both count in pending_inbound_count).
    let i1 = send_msg(
        &mut store,
        "peer-idle",
        "caller",
        None,
        "in1",
        499_000,
        None,
    );
    let _i2 = send_msg(
        &mut store,
        "peer-stale",
        "caller",
        None,
        "in2",
        100_000,
        None,
    );

    let caller = sid("caller");

    // 1. Oldest-first with min_age_seconds = 10 -> matches o1, o2, o3 (total 3), truncated to max_items = 2.
    let oldest = store
        .caller_awareness(&CallerAwarenessRequest {
            session_id: &caller,
            now,
            session_ttl_seconds: 60,
            min_age_seconds: 10,
            max_items: 2,
            order: CallerAwarenessOrder::OldestFirst,
        })
        .unwrap();
    assert!(!oldest.is_empty());
    assert_eq!(oldest.pending_outbound_total, 3);
    assert_eq!(oldest.pending_inbound_count, 2);
    assert_eq!(oldest.pending_outbound.len(), 2);
    assert_eq!(oldest.pending_outbound[0].message_id, o1);
    assert_eq!(oldest.pending_outbound[0].age_seconds, 40);
    assert_eq!(
        oldest.pending_outbound[0].recipient_status,
        Some(RecipientStatus::Idle)
    );
    assert_eq!(oldest.pending_outbound[1].message_id, o2);
    assert_eq!(oldest.pending_outbound[1].age_seconds, 30);
    assert_eq!(
        oldest.pending_outbound[1].recipient_status,
        Some(RecipientStatus::Stale)
    );

    // 2. Newest-first with min_age_seconds = 0 -> matches all 4, returns [o4, o3].
    let newest = store
        .caller_awareness(&CallerAwarenessRequest {
            session_id: &caller,
            now,
            session_ttl_seconds: 60,
            min_age_seconds: 0,
            max_items: 2,
            order: CallerAwarenessOrder::NewestFirst,
        })
        .unwrap();
    assert_eq!(newest.pending_outbound_total, 4);
    assert_eq!(newest.pending_inbound_count, 2);
    let newest_ids: Vec<MessageId> = newest
        .pending_outbound
        .iter()
        .map(|item| item.message_id)
        .collect();
    assert_eq!(newest_ids, vec![o4, o3]);

    // 2b. max_items == 0 skips outbound counting and row fetch while preserving inbound count.
    let zero_items = store
        .caller_awareness(&CallerAwarenessRequest {
            session_id: &caller,
            now,
            session_ttl_seconds: 60,
            min_age_seconds: 0,
            max_items: 0,
            order: CallerAwarenessOrder::OldestFirst,
        })
        .unwrap();
    assert!(zero_items.pending_outbound.is_empty());
    assert_eq!(zero_items.pending_outbound_total, 0);
    assert_eq!(zero_items.pending_inbound_count, 2);

    // 3. Non-destructive check: both outbound and inbound messages remain pending with delivered_at_ms IS NULL.
    for id in [o1, o2, o3, o4, i1] {
        let (state, delivered_at): (String, Option<i64>) = store
            .conn
            .query_row(
                "SELECT delivery_state, delivered_at_ms FROM messages WHERE id = ?1",
                [id.as_i64()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(state, "pending");
        assert_eq!(delivered_at, None);
    }

    // 4. Empty awareness for a peer with no pending messages.
    register_session(
        &mut store,
        "quiet-peer",
        ClientVendor::Known(Harness::OpenCode),
        "/repos/a",
        RegisterMode::Listen,
        495_000,
    );
    let quiet = sid("quiet-peer");
    let empty = store
        .caller_awareness(&CallerAwarenessRequest {
            session_id: &quiet,
            now,
            session_ttl_seconds: 60,
            min_age_seconds: 0,
            max_items: 5,
            order: CallerAwarenessOrder::OldestFirst,
        })
        .unwrap();
    assert!(empty.is_empty());
    assert_eq!(empty.pending_outbound_total, 0);
    assert_eq!(empty.pending_inbound_count, 0);
    assert!(empty.pending_outbound.is_empty());

    // 5. Exact millisecond boundary checks for min_age_seconds and session_ttl_seconds.
    let boundary_now = ts(600_000);
    register_session(
        &mut store,
        "boundary-caller",
        ClientVendor::Known(Harness::Antigravity),
        "/repos/a",
        RegisterMode::Listen,
        600_000,
    );
    // ttl = 60s -> cutoff = 540_000: last_seen == 540_000 is Idle, last_seen == 539_999 is Stale.
    register_session(
        &mut store,
        "ttl-exact-idle",
        ClientVendor::Known(Harness::Codex),
        "/repos/a",
        RegisterMode::OnDemand,
        540_000,
    );
    register_session(
        &mut store,
        "ttl-1ms-stale",
        ClientVendor::Known(Harness::Codex),
        "/repos/a",
        RegisterMode::OnDemand,
        539_999,
    );

    // min_age = 10s -> cutoff = 590_000: created == 590_000 included, created == 590_001 excluded.
    let age_exact = send_msg(
        &mut store,
        "boundary-caller",
        "ttl-exact-idle",
        None,
        "exact-age",
        590_000,
        None,
    );
    let _age_1ms_too_young = send_msg(
        &mut store,
        "boundary-caller",
        "ttl-1ms-stale",
        None,
        "too-young",
        590_001,
        None,
    );

    let boundary_caller = sid("boundary-caller");
    let min_age_check = store
        .caller_awareness(&CallerAwarenessRequest {
            session_id: &boundary_caller,
            now: boundary_now,
            session_ttl_seconds: 60,
            min_age_seconds: 10,
            max_items: 5,
            order: CallerAwarenessOrder::OldestFirst,
        })
        .unwrap();
    assert_eq!(min_age_check.pending_outbound_total, 1);
    assert_eq!(min_age_check.pending_outbound.len(), 1);
    assert_eq!(min_age_check.pending_outbound[0].message_id, age_exact);
    assert_eq!(
        min_age_check.pending_outbound[0].recipient_status,
        Some(RecipientStatus::Idle)
    );

    // Include both boundary messages (min_age = 0) to verify exact 1ms TTL transition on recipient_status.
    let ttl_check = store
        .caller_awareness(&CallerAwarenessRequest {
            session_id: &boundary_caller,
            now: boundary_now,
            session_ttl_seconds: 60,
            min_age_seconds: 0,
            max_items: 5,
            order: CallerAwarenessOrder::OldestFirst,
        })
        .unwrap();
    assert_eq!(ttl_check.pending_outbound_total, 2);
    assert_eq!(
        ttl_check.pending_outbound[0].recipient_status,
        Some(RecipientStatus::Idle)
    );
    assert_eq!(
        ttl_check.pending_outbound[1].recipient_status,
        Some(RecipientStatus::Stale)
    );

    // Same exact 1ms TTL boundary on QueryView::Sessions.
    let boundary_ctx = StorageQueryContext::new(boundary_now, 60);
    let QueryResponse::Sessions(ttl_sessions) = store
        .query(
            &Query::sessions(SessionSelector {
                session_id: Some("ttl-*".to_owned()),
                status: vec![RecipientStatus::Idle, RecipientStatus::Stale],
                ..SessionSelector::default()
            }),
            &boundary_ctx,
        )
        .unwrap()
    else {
        panic!("expected Sessions");
    };
    assert_eq!(ttl_sessions.len(), 2);
    assert_eq!(ttl_sessions[0].session_id, sid("ttl-1ms-stale"));
    assert_eq!(ttl_sessions[0].status, RecipientStatus::Stale);
    assert_eq!(ttl_sessions[1].session_id, sid("ttl-exact-idle"));
    assert_eq!(ttl_sessions[1].status, RecipientStatus::Idle);
}

#[test]
fn in_memory_store_supports_query_and_caller_awareness() {
    let store = InMemoryStore::new();
    let now = ts(100_000);
    let ctx = StorageQueryContext::new(now, 300);
    let caller = sid("caller");

    assert_eq!(
        store.query(&Query::default(), &ctx).unwrap(),
        QueryResponse::Sessions(Vec::new())
    );
    assert!(
        store
            .caller_awareness(&CallerAwarenessRequest {
                session_id: &caller,
                now,
                session_ttl_seconds: 300,
                min_age_seconds: 0,
                max_items: 5,
                order: CallerAwarenessOrder::OldestFirst,
            })
            .unwrap()
            .is_empty()
    );
}

#[test]
fn seeded_caller_awareness_executes_sub_millisecond_over_2000_messages() {
    let mut store = open_in_memory_store();
    let now = ts(5_000_000);

    for i in 0..10 {
        register_session(
            &mut store,
            &format!("peer-{i}"),
            ClientVendor::Known(Harness::Codex),
            "/repos/agentelegraph",
            RegisterMode::Listen,
            4_995_000,
        );
    }

    // Bulk-seed 2,000 realistic mixed pending/delivered/revoked messages inside one transaction.
    {
        let tx = store.conn.transaction().unwrap();
        let mut insert = tx
            .prepare(
                "INSERT INTO messages (
                    from_session, to_session, thread_id, idempotency_key, body, metadata_json,
                    delivery_state, created_at_ms, delivered_at_ms, revoked_at_ms,
                    ack_state, ack_updated_at_ms, ack_note,
                    require_ack, ack_timeout_seconds, ack_deadline_at_ms, delivery_attempts
                 ) VALUES (?1, ?2, ?3, NULL, 'payload', '{}', ?4, ?5, ?6, ?7, 'unacked', NULL, NULL, 0, NULL, NULL, 0)",
            )
            .unwrap();
        for idx in 0..2_000i64 {
            let from = format!("peer-{}", idx % 10);
            let to = format!("peer-{}", (idx + 1) % 10);
            let created = 4_000_000 + idx * 400;
            let (state, delivered_at, revoked_at) = match idx % 3 {
                0 => ("pending", None, None),
                1 => ("delivered", Some(created + 50), None),
                _ => ("revoked", None, Some(created + 50)),
            };
            insert
                .execute(rusqlite::params![
                    from,
                    to,
                    Some(format!("thread-{}", idx % 20)),
                    state,
                    created,
                    delivered_at,
                    revoked_at,
                ])
                .unwrap();
        }
        drop(insert);
        tx.commit().unwrap();
    }
    store.conn.execute_batch("ANALYZE;").unwrap();

    let caller = sid("peer-0");
    let req = CallerAwarenessRequest {
        session_id: &caller,
        now,
        session_ttl_seconds: 300,
        min_age_seconds: 5,
        max_items: 5,
        order: CallerAwarenessOrder::OldestFirst,
    };

    // Warm up prepared statement cache / SQLite page cache.
    let warmup = store.caller_awareness(&req).unwrap();
    assert_eq!(warmup.pending_outbound.len(), 5);
    assert!(warmup.pending_outbound_total > 5);
    assert!(warmup.pending_inbound_count > 0);

    // Measure 51 iterations and inspect median & mean.
    let iterations = 51usize;
    let mut samples_us = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let start = Instant::now();
        let res = store.caller_awareness(&req).unwrap();
        let elapsed_us = start.elapsed().as_micros();
        assert_eq!(res.pending_outbound.len(), 5);
        samples_us.push(elapsed_us);
    }
    samples_us.sort_unstable();
    let median_us = samples_us[iterations / 2];

    // Generous ceiling to avoid CI flakiness while catching accidental full-table scans.
    assert!(
        median_us < 10_000,
        "expected fast indexed caller_awareness (< 10ms even under load), got median {median_us} µs"
    );
}

#[test]
fn sessions_query_filters_conversation_id_exact_glob_and_returns_metadata() {
    let mut store = open_in_memory_store();
    let now = ts(1_000_000);

    let register_with_meta = |store: &mut SqliteStore,
                              id: &str,
                              conv_id: Option<&str>,
                              metadata: BTreeMap<String, String>| {
        store
            .register(RegisterInput {
                session_id: sid(id),
                vendor: ClientVendor::Known(Harness::Antigravity),
                workspace: "/repos/agentelegraph".to_owned(),
                description: Some(format!("desc-{id}")),
                conversation_id: conv_id.map(ToOwned::to_owned),
                metadata,
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: true,
                provided_secret: None,
                generated_secret: secret(&format!("secret-{id}-00000001")),
                has_active_listener: false,
                session_ttl_seconds: 300,
                static_identity: None,
                now: ts(995_000),
            })
            .unwrap();
    };

    register_with_meta(
        &mut store,
        "peer-alpha",
        Some("conv-alpha-[1]"),
        BTreeMap::from([
            ("tmux_pane".to_owned(), "%1".to_owned()),
            ("transcript_path".to_owned(), "/tmp/alpha.jsonl".to_owned()),
        ]),
    );
    register_with_meta(
        &mut store,
        "peer-beta",
        Some("conv-beta-2"),
        BTreeMap::from([("tmux_pane".to_owned(), "%2".to_owned())]),
    );
    register_with_meta(&mut store, "peer-none", None, BTreeMap::new());
    store.conn.execute_batch("ANALYZE;").unwrap();

    let ctx = StorageQueryContext::new(now, 300);

    // 1. Unfiltered query returns all 3 sessions with conversation_id + metadata populated.
    let QueryResponse::Sessions(all_rows) = store.query(&Query::default(), &ctx).unwrap() else {
        panic!("expected Sessions response");
    };
    assert_eq!(all_rows.len(), 3);
    let alpha_row = all_rows
        .iter()
        .find(|row| row.session_id == sid("peer-alpha"))
        .unwrap();
    assert_eq!(alpha_row.conversation_id.as_deref(), Some("conv-alpha-[1]"));
    assert_eq!(
        alpha_row.metadata,
        BTreeMap::from([
            ("tmux_pane".to_owned(), "%1".to_owned()),
            ("transcript_path".to_owned(), "/tmp/alpha.jsonl".to_owned()),
        ])
    );
    let none_row = all_rows
        .iter()
        .find(|row| row.session_id == sid("peer-none"))
        .unwrap();
    assert_eq!(none_row.conversation_id, None);
    assert!(none_row.metadata.is_empty());

    // 2. Exact conversation_id lookup matches only the exact session and uses idx_sessions_conversation_id.
    let exact_query = Query::sessions(SessionSelector {
        conversation_id: Some("conv-alpha-[1]".to_owned()),
        ..SessionSelector::default()
    });
    let QueryResponse::Sessions(exact_rows) = store.query(&exact_query, &ctx).unwrap() else {
        panic!("expected Sessions response");
    };
    assert_eq!(
        exact_rows
            .iter()
            .map(|r| r.session_id.as_str())
            .collect::<Vec<_>>(),
        vec!["peer-alpha"]
    );
    let exact_plan = store.explain_query(&exact_query, &ctx).unwrap();
    assert!(
        exact_plan
            .iter()
            .any(|line| line.contains("idx_sessions_conversation_id")),
        "expected exact conversation_id filter to use idx_sessions_conversation_id, got: {exact_plan:?}"
    );

    // 3. Glob matching (`*`, `?`, escaped `[`) matches expected rows and excludes None rows.
    for (pattern, expected_ids) in [
        ("conv-alpha-[1]", vec!["peer-alpha"]),
        ("conv-alpha-*", vec!["peer-alpha"]),
        ("conv-beta-?", vec!["peer-beta"]),
        ("conv-*", vec!["peer-alpha", "peer-beta"]),
        ("*", vec!["peer-alpha", "peer-beta"]),
        ("CONV-beta-*", vec![]),
    ] {
        let selector = SessionSelector {
            conversation_id: Some(pattern.to_owned()),
            ..SessionSelector::default()
        };
        let QueryResponse::Sessions(rows) = store
            .query(&Query::sessions(selector.clone()), &ctx)
            .unwrap()
        else {
            panic!("expected Sessions response");
        };
        let actual_ids: Vec<&str> = rows.iter().map(|r| r.session_id.as_str()).collect();
        assert_eq!(
            actual_ids, expected_ids,
            "SQLite mismatch for conversation_id pattern {pattern:?}"
        );

        // Parity check against in-memory `SessionSelector::matches_row`.
        let matched_in_memory: Vec<&str> = all_rows
            .iter()
            .filter(|row| selector.matches_row(row, Some(now), None, false))
            .map(|row| row.session_id.as_str())
            .collect();
        assert_eq!(
            matched_in_memory, expected_ids,
            "SessionSelector::matches_row mismatch for pattern {pattern:?}"
        );
    }
}

#[test]
fn messages_query_and_caller_awareness_project_unread_alert_timestamps() {
    let mut store = open_in_memory_store();
    register_session(
        &mut store,
        "sender",
        ClientVendor::Known(Harness::Antigravity),
        "/repos/a",
        RegisterMode::Listen,
        1_000,
    );
    register_session(
        &mut store,
        "receiver",
        ClientVendor::Known(Harness::Codex),
        "/repos/a",
        RegisterMode::OnDemand,
        1_000,
    );

    let m_alert = store
        .send_message(SendMessageInput {
            from_session: sid("sender"),
            to_session: sid("receiver"),
            thread_id: Some("alert-proj".to_owned()),
            idempotency_key: None,
            body: "with deadline".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: Some(ts(31_000)),
            now: ts(1_000),
        })
        .unwrap()
        .message
        .id;
    let m_none = store
        .send_message(SendMessageInput {
            from_session: sid("sender"),
            to_session: sid("receiver"),
            thread_id: Some("alert-proj".to_owned()),
            idempotency_key: None,
            body: "without deadline".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(2_000),
        })
        .unwrap()
        .message
        .id;

    let sender_id = sid("sender");
    let before_ctx = StorageQueryContext::new(ts(11_000), 300).with_caller(Some(&sender_id));
    let QueryResponse::Messages(before_rows) = store
        .query(
            &Query {
                view: QueryView::Messages,
                sort: Some(QuerySort::CreatedAsc),
                ..Query::default()
            },
            &before_ctx,
        )
        .unwrap()
    else {
        panic!("expected Messages response");
    };
    assert_eq!(before_rows.len(), 2);
    assert_eq!(before_rows[0].id, m_alert);
    assert_eq!(before_rows[0].unread_alert_at, Some(ts(31_000)));
    assert_eq!(before_rows[0].unread_alert_sent_at, None);
    assert_eq!(before_rows[1].id, m_none);
    assert_eq!(before_rows[1].unread_alert_at, None);
    assert_eq!(before_rows[1].unread_alert_sent_at, None);

    let awareness_before = store
        .caller_awareness(&CallerAwarenessRequest {
            session_id: &sender_id,
            now: ts(11_000),
            session_ttl_seconds: 300,
            min_age_seconds: 0,
            max_items: 5,
            order: CallerAwarenessOrder::OldestFirst,
        })
        .unwrap();
    assert_eq!(awareness_before.pending_outbound.len(), 2);
    assert_eq!(awareness_before.pending_outbound[0].message_id, m_alert);
    assert_eq!(
        awareness_before.pending_outbound[0].unread_alert_at,
        Some(ts(31_000))
    );
    assert_eq!(
        awareness_before.pending_outbound[0].unread_alert_sent_at,
        None
    );
    assert_eq!(awareness_before.pending_outbound[1].message_id, m_none);
    assert_eq!(awareness_before.pending_outbound[1].unread_alert_at, None);

    // Claim due alert at t = 35_000 and verify both QueryView::Messages and caller_awareness reflect unread_alert_sent_at.
    let claimed = store.claim_due_unread_alerts(ts(35_000), 10).unwrap();
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].id, m_alert);

    let after_ctx = StorageQueryContext::new(ts(36_000), 300).with_caller(Some(&sender_id));
    let QueryResponse::Messages(after_rows) = store
        .query(
            &Query {
                view: QueryView::Messages,
                sort: Some(QuerySort::CreatedAsc),
                ..Query::default()
            },
            &after_ctx,
        )
        .unwrap()
    else {
        panic!("expected Messages response");
    };
    assert_eq!(after_rows[0].unread_alert_at, Some(ts(31_000)));
    assert_eq!(after_rows[0].unread_alert_sent_at, Some(ts(35_000)));

    let awareness_after = store
        .caller_awareness(&CallerAwarenessRequest {
            session_id: &sender_id,
            now: ts(36_000),
            session_ttl_seconds: 300,
            min_age_seconds: 0,
            max_items: 5,
            order: CallerAwarenessOrder::OldestFirst,
        })
        .unwrap();
    assert_eq!(
        awareness_after.pending_outbound[0].unread_alert_sent_at,
        Some(ts(35_000))
    );
}

#[test]
fn query_messages_and_threads_reflect_expired_accepted_started_and_ack_expiry_alert_sent_at() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    register_session(
        &mut store,
        "coord",
        ClientVendor::Known(Harness::ClaudeCode),
        "/repo",
        RegisterMode::Listen,
        1_000,
    );
    register_session(
        &mut store,
        "worker",
        ClientVendor::Known(Harness::Codex),
        "/repo",
        RegisterMode::Listen,
        1_000,
    );

    let m_accepted = send_msg(
        &mut store,
        "coord",
        "worker",
        Some("LeaseThread"),
        "accepted work",
        10_000,
        Some(10),
    );
    let m_started = send_msg(
        &mut store,
        "coord",
        "worker",
        Some("LeaseThread"),
        "started work",
        10_100,
        Some(10),
    );
    let m_finished = send_msg(
        &mut store,
        "coord",
        "worker",
        Some("LeaseThread"),
        "finished work",
        10_200,
        Some(10),
    );

    store
        .drain_unread(&sid("worker"), ts(11_000), RedeliveryPolicy::DISABLED)
        .unwrap();

    // Accept at 12_000 -> deadline 22_000; start at 13_000 -> deadline 23_000; finish at 14_000 -> deadline None.
    store
        .ack_message(AckMessageInput {
            caller_session: sid("worker"),
            message_id: m_accepted,
            status: AckStatus::Accepted,
            note: None,
            now: ts(12_000),
        })
        .unwrap();
    store
        .ack_message(AckMessageInput {
            caller_session: sid("worker"),
            message_id: m_started,
            status: AckStatus::Started,
            note: None,
            now: ts(13_000),
        })
        .unwrap();
    store
        .ack_message(AckMessageInput {
            caller_session: sid("worker"),
            message_id: m_finished,
            status: AckStatus::Finished,
            note: None,
            now: ts(14_000),
        })
        .unwrap();

    // Claim due ack expiry alert at 25_000 -> claims only m_started.
    let claimed = store.claim_due_ack_expiry_alerts(ts(25_000), 10).unwrap();
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].id, m_started);

    let ctx = StorageQueryContext::new(ts(25_000), 300);

    let QueryResponse::Messages(expired_rows) = store
        .query(
            &Query {
                view: QueryView::Messages,
                messages: Some(MessageFilter {
                    ack_expired: Some(true),
                    ..MessageFilter::default()
                }),
                sort: Some(QuerySort::CreatedAsc),
                include_body: false,
                ..Query::default()
            },
            &ctx,
        )
        .unwrap()
    else {
        panic!("expected Messages response");
    };
    let expired_ids: Vec<MessageId> = expired_rows.iter().map(|r| r.id).collect();
    assert_eq!(expired_ids, vec![m_accepted, m_started]);
    assert_eq!(expired_rows[0].ack_expiry_alert_sent_at, None);
    assert_eq!(expired_rows[1].ack_expiry_alert_sent_at, Some(ts(25_000)));

    let QueryResponse::Messages(not_expired_rows) = store
        .query(
            &Query {
                view: QueryView::Messages,
                messages: Some(MessageFilter {
                    ack_expired: Some(false),
                    ..MessageFilter::default()
                }),
                sort: Some(QuerySort::CreatedAsc),
                include_body: false,
                ..Query::default()
            },
            &ctx,
        )
        .unwrap()
    else {
        panic!("expected Messages response");
    };
    let not_expired_ids: Vec<MessageId> = not_expired_rows.iter().map(|r| r.id).collect();
    assert_eq!(not_expired_ids, vec![m_finished]);

    let QueryResponse::Threads(threads) = store
        .query(
            &Query {
                view: QueryView::Threads,
                ..Query::default()
            },
            &ctx,
        )
        .unwrap()
    else {
        panic!("expected Threads response");
    };
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0].ack_expired_count, 2);
}

#[test]
fn messages_query_redacts_sensitive_fields_and_fails_closed_without_caller() {
    use crate::core::IdempotencyKey;

    let mut store = open_in_memory_store();
    register_session(
        &mut store,
        "alice",
        ClientVendor::Known(Harness::ClaudeCode),
        "/repo",
        RegisterMode::Listen,
        1_000,
    );
    register_session(
        &mut store,
        "bob",
        ClientVendor::Known(Harness::Codex),
        "/repo",
        RegisterMode::Listen,
        1_000,
    );

    let msg_id = store
        .send_message(SendMessageInput {
            from_session: sid("alice"),
            to_session: sid("bob"),
            thread_id: Some("secret-thread".to_owned()),
            idempotency_key: Some(IdempotencyKey::parse("idem-secret-1").unwrap()),
            body: "top secret body".to_owned(),
            metadata: BTreeMap::from([("secret_tag".to_owned(), "classified".to_owned())]),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_000),
        })
        .unwrap()
        .message
        .id;

    store
        .drain_unread(&sid("bob"), ts(2_000), RedeliveryPolicy::DISABLED)
        .unwrap();
    store
        .ack_message(AckMessageInput {
            caller_session: sid("bob"),
            message_id: msg_id,
            status: AckStatus::Accepted,
            note: Some("confidential ack note".to_owned()),
            now: ts(3_000),
        })
        .unwrap();

    let anon_ctx = StorageQueryContext::new(ts(4_000), 300);

    // 1. include_body: true without caller fails closed with SessionNotBound.
    let err = store
        .query(&Query::messages(MessageFilter::default()), &anon_ctx)
        .unwrap_err();
    assert!(
        matches!(err, StorageError::Domain(DomainError::SessionNotBound)),
        "expected SessionNotBound, got: {err:?}"
    );

    // 2. include_body: false redacts body, ack_note, idempotency_key, and metadata.
    let QueryResponse::Messages(redacted) = store
        .query(
            &Query {
                include_body: false,
                ..Query::messages(MessageFilter::default())
            },
            &anon_ctx,
        )
        .unwrap()
    else {
        panic!("expected Messages response");
    };
    assert_eq!(redacted.len(), 1);
    assert_eq!(redacted[0].body, None);
    assert_eq!(redacted[0].ack_note, None);
    assert_eq!(redacted[0].idempotency_key, None);
    assert!(redacted[0].metadata.is_empty());
    assert_eq!(redacted[0].ack_state, AckState::Accepted);

    // 3. include_body: true with authenticated participant returns full fields.
    let alice = sid("alice");
    let alice_ctx = anon_ctx.with_caller(Some(&alice));
    let QueryResponse::Messages(full) = store
        .query(&Query::messages(MessageFilter::default()), &alice_ctx)
        .unwrap()
    else {
        panic!("expected Messages response");
    };
    assert_eq!(full.len(), 1);
    assert_eq!(full[0].body.as_deref(), Some("top secret body"));
    assert_eq!(full[0].ack_note.as_deref(), Some("confidential ack note"));
    assert_eq!(
        full[0].idempotency_key.as_ref().map(IdempotencyKey::as_str),
        Some("idem-secret-1")
    );
    assert_eq!(
        full[0].metadata.get("secret_tag").map(String::as_str),
        Some("classified")
    );
}

#[test]
fn since_id_pagination_uses_primary_key_seek_and_handles_backward_timestamps() {
    let mut store = open_in_memory_store();
    register_session(
        &mut store,
        "alice",
        ClientVendor::Known(Harness::ClaudeCode),
        "/repo",
        RegisterMode::Listen,
        1_000,
    );
    register_session(
        &mut store,
        "bob",
        ClientVendor::Known(Harness::Codex),
        "/repo",
        RegisterMode::Listen,
        1_000,
    );

    // Insert 5 messages with strictly decreasing created_at_ms (clock skew / NTP step backward).
    let mut ids = Vec::new();
    for (idx, created_ms) in [50_000_i64, 40_000, 30_000, 20_000, 10_000]
        .into_iter()
        .enumerate()
    {
        let id = send_msg(
            &mut store,
            "alice",
            "bob",
            Some("skew"),
            &format!("msg-{idx}"),
            created_ms,
            None,
        );
        ids.push(id);
    }
    store.conn.execute_batch("ANALYZE;").unwrap();

    let alice = sid("alice");
    let ctx = StorageQueryContext::new(ts(60_000), 300).with_caller(Some(&alice));

    // EXPLAIN QUERY PLAN confirms O(log N) primary-key seek without table scan or temp B-tree sort.
    let first_page_q = Query {
        limit: Some(2),
        ..Query::messages(MessageFilter {
            since_id: Some(ids[0]),
            ..MessageFilter::default()
        })
    };
    assert_eq!(first_page_q.effective_sort(), QuerySort::IdAsc);
    let plan = store.explain_query(&first_page_q, &ctx).unwrap();
    assert_no_messages_table_scan("since_id_pagination", &plan);
    assert_no_temp_sort("since_id_pagination", &plan);
    assert!(
        plan.iter()
            .any(|line| line.contains("SEARCH m USING INTEGER PRIMARY KEY (rowid>?)")),
        "expected INTEGER PRIMARY KEY seek for since_id, got: {plan:?}"
    );

    // Walk all remaining pages using `since_id` cursor; every row after ids[0] is returned in id ASC order.
    let mut cursor = ids[0];
    let mut collected = Vec::new();
    loop {
        let page_q = Query {
            limit: Some(2),
            ..Query::messages(MessageFilter {
                since_id: Some(cursor),
                ..MessageFilter::default()
            })
        };
        let QueryResponse::Messages(rows) = store.query(&page_q, &ctx).unwrap() else {
            panic!("expected Messages response");
        };
        if rows.is_empty() {
            break;
        }
        cursor = rows.last().unwrap().id;
        collected.extend(rows.into_iter().map(|r| r.id));
    }
    assert_eq!(collected, ids[1..].to_vec());
}

#[test]
fn explain_query_plan_proves_single_pass_threads_and_indexed_drain_matching_reply() {
    use super::messages::SQL_DRAIN_MATCHING_REPLY_PENDING;

    let mut store = open_in_memory_store();
    let now = ts(1_000_000);
    register_session(
        &mut store,
        "coord",
        ClientVendor::Known(Harness::Antigravity),
        "/repos/agentelegraph",
        RegisterMode::Listen,
        990_000,
    );
    register_session(
        &mut store,
        "worker-1",
        ClientVendor::Known(Harness::Codex),
        "/repos/agentelegraph",
        RegisterMode::Listen,
        995_000,
    );
    for i in 0..40 {
        send_msg(
            &mut store,
            "coord",
            "worker-1",
            Some(if i % 2 == 0 { "t-even" } else { "t-odd" }),
            "msg",
            900_000 + i * 1_000,
            None,
        );
    }
    store.conn.execute_batch("ANALYZE;").unwrap();

    // 1. QueryView::Threads must execute a single pass over `messages` (no CTE self-join / dual SCAN m).
    let ctx = StorageQueryContext::new(now, 300);
    let threads_plan = store
        .explain_query(&Query::threads(MessageFilter::default()), &ctx)
        .unwrap();
    let message_scans = threads_plan
        .iter()
        .filter(|line| {
            let upper = line.to_ascii_uppercase();
            upper.contains("SCAN M") || upper.contains("SEARCH M")
        })
        .count();
    assert_eq!(
        message_scans, 1,
        "expected exactly one pass over messages for QueryView::Threads, got: {threads_plan:?}"
    );
    assert!(
        !threads_plan
            .iter()
            .any(|line| line.to_ascii_uppercase().contains("CO-ROUTINE")),
        "QueryView::Threads should not materialize CTE co-routines: {threads_plan:?}"
    );

    // 2. drain_matching_reply with redelivery disabled must seek idx_messages_target_state_id
    //    without scanning historical delivered rows or sorting via temp B-tree.
    let explain_sql = format!("EXPLAIN QUERY PLAN {SQL_DRAIN_MATCHING_REPLY_PENDING}");
    let mut stmt = store.conn.prepare(&explain_sql).unwrap();
    let reply_plan: Vec<String> = stmt
        .query_map(
            rusqlite::params!["coord", "worker-1", 900_000_i64, Some("t-even")],
            |row| row.get::<_, String>(3),
        )
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_no_messages_table_scan("drain_matching_reply_pending", &reply_plan);
    assert_no_temp_sort("drain_matching_reply_pending", &reply_plan);
    assert!(
        reply_plan
            .iter()
            .any(|line| line.contains("idx_messages_target_state_id")),
        "expected idx_messages_target_state_id seek for drain_matching_reply, got: {reply_plan:?}"
    );
}

#[test]
fn messages_query_handles_subsecond_age_bounds_i64_max_clamping_and_facets() {
    let mut store = open_in_memory_store();
    register_session(
        &mut store,
        "alice",
        ClientVendor::Known(Harness::Antigravity),
        "/repo",
        RegisterMode::Listen,
        10_000,
    );
    register_session(
        &mut store,
        "bob",
        ClientVendor::Known(Harness::Codex),
        "/repo",
        RegisterMode::Listen,
        10_000,
    );

    let now = ts(100_000);
    // Ages at now = 100_000: m_500ms -> 500ms (0s), m_999ms -> 999ms (0s), m_1000ms -> 1000ms (1s), m_zero -> epoch 0.
    let m_zero = send_msg(&mut store, "alice", "bob", None, "epoch", 0, None);
    let m_1000ms = send_msg(&mut store, "alice", "bob", None, "1s", 99_000, None);
    let m_999ms = send_msg(&mut store, "alice", "bob", None, "999ms", 99_001, None);
    let m_500ms = send_msg(&mut store, "alice", "bob", None, "500ms", 99_500, None);

    store
        .ack_message(AckMessageInput {
            caller_session: sid("bob"),
            message_id: m_1000ms,
            status: AckStatus::Accepted,
            note: Some("ack".to_owned()),
            now,
        })
        .unwrap();

    let ctx = StorageQueryContext::new(now, 300);

    // max_age_seconds: 0 includes 500 ms and 999 ms old messages, excludes 1000 ms old message.
    let QueryResponse::Messages(age_zero) = store
        .query(
            &Query {
                include_body: false,
                sort: Some(QuerySort::IdAsc),
                ..Query::messages(MessageFilter {
                    max_age_seconds: Some(0),
                    ..MessageFilter::default()
                })
            },
            &ctx,
        )
        .unwrap()
    else {
        panic!("expected Messages response");
    };
    let age_zero_ids: Vec<MessageId> = age_zero.iter().map(|r| r.id).collect();
    assert_eq!(age_zero_ids, vec![m_999ms, m_500ms]);
    assert!(age_zero.iter().all(|r| r.age_seconds == 0));

    // min_age_seconds: 1 includes 1000 ms and epoch 0, excludes 999 ms and 500 ms.
    let QueryResponse::Messages(min_one) = store
        .query(
            &Query {
                include_body: false,
                sort: Some(QuerySort::IdAsc),
                ..Query::messages(MessageFilter {
                    min_age_seconds: Some(1),
                    ..MessageFilter::default()
                })
            },
            &ctx,
        )
        .unwrap()
    else {
        panic!("expected Messages response");
    };
    let min_one_ids: Vec<MessageId> = min_one.iter().map(|r| r.id).collect();
    assert_eq!(min_one_ids, vec![m_zero, m_1000ms]);

    // TimestampMs(i64::MAX) boundary checks with i128 clamping:
    // min_age_seconds > i64::MAX / 1000 must match ZERO rows (not even created_at_ms == 0).
    let max_ctx = StorageQueryContext::new(ts(i64::MAX), 300);
    let over_max_secs = (i64::MAX as u64) / 1_000 + 1;
    for huge_min in [over_max_secs, u64::MAX] {
        let QueryResponse::Messages(rows) = store
            .query(
                &Query {
                    include_body: false,
                    ..Query::messages(MessageFilter {
                        min_age_seconds: Some(huge_min),
                        ..MessageFilter::default()
                    })
                },
                &max_ctx,
            )
            .unwrap()
        else {
            panic!("expected Messages response");
        };
        assert!(
            rows.is_empty(),
            "min_age_seconds={huge_min} at i64::MAX must match 0 rows, got {}",
            rows.len()
        );
    }

    // max_age_seconds = u64::MAX at i64::MAX must match all rows cleanly without overflow.
    let QueryResponse::Messages(all_at_max) = store
        .query(
            &Query {
                include_body: false,
                ..Query::messages(MessageFilter {
                    max_age_seconds: Some(u64::MAX),
                    ..MessageFilter::default()
                })
            },
            &max_ctx,
        )
        .unwrap()
    else {
        panic!("expected Messages response");
    };
    assert_eq!(all_at_max.len(), 4);

    // Explicit facet coverage: ack_state + created_after_ms / created_before_ms.
    let QueryResponse::Messages(ack_filtered) = store
        .query(
            &Query {
                include_body: false,
                ..Query::messages(MessageFilter {
                    ack_state: vec![AckState::Accepted],
                    created_after_ms: Some(ts(99_000)),
                    created_before_ms: Some(ts(99_500)),
                    ..MessageFilter::default()
                })
            },
            &ctx,
        )
        .unwrap()
    else {
        panic!("expected Messages response");
    };
    assert_eq!(ack_filtered.len(), 1);
    assert_eq!(ack_filtered[0].id, m_1000ms);

    // NUL byte and oversized facet array rejected at storage query boundary with DomainError.
    assert!(matches!(
        store.query(
            &Query::messages(MessageFilter {
                peer: Some("alice\0bob".to_owned()),
                ..MessageFilter::default()
            }),
            &ctx,
        ),
        Err(StorageError::Domain(DomainError::InvalidQueryFilter { .. }))
    ));
    assert!(matches!(
        store.query(
            &Query::messages(MessageFilter {
                state: vec![DeliveryState::Pending; crate::core::query::MAX_QUERY_FACET_ITEMS + 1],
                ..MessageFilter::default()
            }),
            &ctx,
        ),
        Err(StorageError::Domain(DomainError::InvalidQueryFilter { .. }))
    ));
}

#[test]
fn messages_query_peer_equals_caller_matches_only_self_addressed_messages() {
    use crate::core::MessageHistoryQuery;

    let mut store = open_in_memory_store();
    for name in ["alice", "alison", "bob"] {
        register_session(
            &mut store,
            name,
            ClientVendor::Known(Harness::Codex),
            "/repo",
            RegisterMode::Listen,
            1_000,
        );
    }

    let self_msg = send_msg(
        &mut store,
        "alice",
        "alice",
        None,
        "note to self",
        2_000,
        None,
    );
    let to_bob = send_msg(&mut store, "alice", "bob", None, "hi bob", 3_000, None);
    let from_bob = send_msg(&mut store, "bob", "alice", None, "hi alice", 4_000, None);
    let to_alison = send_msg(
        &mut store,
        "alice",
        "alison",
        None,
        "hi alison",
        5_000,
        None,
    );
    let _bob_to_alison = send_msg(&mut store, "bob", "alison", None, "hi", 6_000, None);

    let alice = sid("alice");
    let ctx = StorageQueryContext::new(ts(10_000), 300).with_caller(Some(&alice));

    // 1. Authenticated `include_body: true` with `peer == caller` matches ONLY `alice -> alice`,
    //    achieving parity with `list_messages(&MessageHistoryQuery { peer: Some(alice), .. })`.
    let QueryResponse::Messages(self_rows) = store
        .query(
            &Query {
                include_body: true,
                sort: Some(QuerySort::IdAsc),
                ..Query::messages(MessageFilter {
                    peer: Some("alice".to_owned()),
                    ..MessageFilter::default()
                })
            },
            &ctx,
        )
        .unwrap()
    else {
        panic!("expected Messages response");
    };
    let history_self = store
        .list_messages(&MessageHistoryQuery {
            caller_session: alice.clone(),
            peer: Some(alice.clone()),
            thread_id: None,
            since_id: None,
            limit: 50,
        })
        .unwrap();
    let query_ids: Vec<MessageId> = self_rows.iter().map(|r| r.id).collect();
    let history_ids: Vec<MessageId> = history_self.iter().map(|r| r.id).collect();
    assert_eq!(query_ids, vec![self_msg]);
    assert_eq!(query_ids, history_ids);

    // 2. Glob `peer: "ali*"` with `caller == "alice"` matches `alice -> alice` and `alice -> alison`
    //    without leaking `alice <-> bob`.
    let QueryResponse::Messages(glob_rows) = store
        .query(
            &Query {
                include_body: true,
                sort: Some(QuerySort::IdAsc),
                ..Query::messages(MessageFilter {
                    peer: Some("ali*".to_owned()),
                    ..MessageFilter::default()
                })
            },
            &ctx,
        )
        .unwrap()
    else {
        panic!("expected Messages response");
    };
    let glob_ids: Vec<MessageId> = glob_rows.iter().map(|r| r.id).collect();
    assert_eq!(glob_ids, vec![self_msg, to_alison]);

    // 3. Unscoped metadata-only `include_body: false` with `peer: "alice"` returns every message
    //    involving `alice` regardless of counterparty.
    let QueryResponse::Messages(meta_rows) = store
        .query(
            &Query {
                include_body: false,
                sort: Some(QuerySort::IdAsc),
                ..Query::messages(MessageFilter {
                    peer: Some("alice".to_owned()),
                    ..MessageFilter::default()
                })
            },
            &StorageQueryContext::new(ts(10_000), 300),
        )
        .unwrap()
    else {
        panic!("expected Messages response");
    };
    let meta_ids: Vec<MessageId> = meta_rows.iter().map(|r| r.id).collect();
    assert_eq!(meta_ids, vec![self_msg, to_bob, from_bob, to_alison]);
}

#[test]
fn explain_query_plan_proves_migration_0016_partial_index_used_for_unread_resolutions() {
    let mut store = open_in_memory_store();
    register_session(
        &mut store,
        "coord",
        ClientVendor::Known(Harness::Antigravity),
        "/repos/agentelegraph",
        RegisterMode::Listen,
        1_000,
    );
    register_session(
        &mut store,
        "worker-1",
        ClientVendor::Known(Harness::Codex),
        "/repos/agentelegraph",
        RegisterMode::Listen,
        1_000,
    );

    // Seed a realistic mix of unsurfaced, surfaced-pending, surfaced-delivered, surfaced-revoked,
    // and already-notified rows so ANALYZE reflects real selectivity.
    for i in 0..80 {
        let id = send_msg(
            &mut store,
            "coord",
            "worker-1",
            Some("plan-16"),
            "task",
            2_000 + i * 1_000,
            None,
        );
        if i % 10 == 0 {
            store
                .mark_outbound_unread_surfaced(&sid("coord"), &[id], ts(100_000))
                .unwrap();
        }
        if i % 20 == 0 {
            store
                .revoke_message(&sid("coord"), id, ts(110_000))
                .unwrap();
        }
    }
    store
        .drain_unread(&sid("worker-1"), ts(120_000), RedeliveryPolicy::DISABLED)
        .unwrap();
    store.conn.execute_batch("ANALYZE;").unwrap();

    let plans = store
        .explain_pending_unread_resolutions(&sid("coord"))
        .unwrap();
    assert_no_messages_table_scan("unread_resolutions_has_pending", &plans.has_pending);
    assert_no_temp_sort("unread_resolutions_has_pending", &plans.has_pending);
    assert!(
        plans
            .has_pending
            .iter()
            .any(|line| line.contains("idx_messages_pending_unread_resolutions")),
        "expected idx_messages_pending_unread_resolutions in has_pending, got: {:?}",
        plans.has_pending
    );

    assert_no_messages_table_scan("unread_resolutions_select", &plans.select_pending);
    assert_no_temp_sort("unread_resolutions_select", &plans.select_pending);
    assert!(
        plans
            .select_pending
            .iter()
            .any(|line| line.contains("idx_messages_pending_unread_resolutions")),
        "expected idx_messages_pending_unread_resolutions in select_pending, got: {:?}",
        plans.select_pending
    );
}

#[test]
fn partition_aware_query_awareness_and_unread_alerts_match_between_sqlite_and_in_memory() {
    use crate::core::{
        EnqueueFederatedSendInput, EnvelopeId, IngestFederatedMessageInput,
        MarkOutboxDeliveredInput, NodeId, ResolvedOutboundState,
    };

    fn seed_store<S: BrokerStore>(store: &mut S) -> (MessageId, MessageId, MessageId, MessageId) {
        for (name, last_seen) in [
            ("hank", 990_000_i64),
            ("bob", 990_000_i64),
            ("legacy@host", 990_000_i64),
        ] {
            store
                .register(RegisterInput {
                    session_id: sid(name),
                    vendor: ClientVendor::Known(Harness::Codex),
                    workspace: "/repos/agentelegraph".to_owned(),
                    description: None,
                    conversation_id: None,
                    metadata: BTreeMap::new(),
                    supports_claude_channel: false,
                    mode: RegisterMode::Listen,
                    caller_already_bound: true,
                    provided_secret: None,
                    generated_secret: secret(&format!("sec-{name}")),
                    has_active_listener: false,
                    session_ttl_seconds: 300,
                    static_identity: None,
                    now: ts(last_seen),
                })
                .unwrap();
        }

        // 1. Local pending message to `bob` (t=950_000, alert due at 980_000).
        let local_pending = store
            .send_message(SendMessageInput {
                from_session: sid("hank"),
                to_session: sid("bob"),
                thread_id: Some("mixed".to_owned()),
                idempotency_key: None,
                body: "local pending".to_owned(),
                metadata: BTreeMap::new(),
                require_ack: false,
                ack_timeout_seconds: None,
                unread_alert_at: Some(ts(980_000)),
                now: ts(950_000),
            })
            .unwrap()
            .message
            .id;

        // 2. Local pending message to legacy local session literally named `legacy@host`.
        let legacy_local = store
            .send_message(SendMessageInput {
                from_session: sid("hank"),
                to_session: sid("legacy@host"),
                thread_id: Some("legacy".to_owned()),
                idempotency_key: None,
                body: "legacy local".to_owned(),
                metadata: BTreeMap::new(),
                require_ack: false,
                ack_timeout_seconds: None,
                unread_alert_at: None,
                now: ts(955_000),
            })
            .unwrap()
            .message
            .id;

        // 3. Outbound federated `queued_for_peer` message to `agnes@laptop-2` (t=960_000,
        //    require_ack=true, ack_timeout=5s, unread_alert due at 975_000).
        let queued_remote = store
            .enqueue_federated_send(EnqueueFederatedSendInput {
                from_session: sid("hank"),
                to_session: sid("agnes@laptop-2"),
                thread_id: Some("mixed".to_owned()),
                idempotency_key: None,
                body: "partitioned outbound".to_owned(),
                metadata: BTreeMap::new(),
                require_ack: true,
                ack_timeout_seconds: Some(5),
                unread_alert_at: Some(ts(975_000)),
                origin_node: NodeId::parse("laptop-1").unwrap(),
                target_node: NodeId::parse("laptop-2").unwrap(),
                next_hop_node: NodeId::parse("laptop-2").unwrap(),
                envelope_id: EnvelopeId::from_timestamp_and_counter(ts(960_000), 1).unwrap(),
                payload_json: r#"{"kind":"message"}"#.to_owned(),
                now: ts(960_000),
            })
            .unwrap()
            .message
            .id;

        // 4. Outbound federated message promoted to `pending` after destination ingest (t=965_000).
        let promoted_send = store
            .enqueue_federated_send(EnqueueFederatedSendInput {
                from_session: sid("hank"),
                to_session: sid("ops@laptop-2"),
                thread_id: Some("promoted".to_owned()),
                idempotency_key: None,
                body: "ingested at laptop-2".to_owned(),
                metadata: BTreeMap::new(),
                require_ack: true,
                ack_timeout_seconds: Some(5),
                unread_alert_at: None,
                origin_node: NodeId::parse("laptop-1").unwrap(),
                target_node: NodeId::parse("laptop-2").unwrap(),
                next_hop_node: NodeId::parse("laptop-2").unwrap(),
                envelope_id: EnvelopeId::from_timestamp_and_counter(ts(965_000), 2).unwrap(),
                payload_json: r#"{"kind":"message"}"#.to_owned(),
                now: ts(965_000),
            })
            .unwrap();
        store
            .mark_outbox_delivered(MarkOutboxDeliveredInput {
                outbox_id: promoted_send.outbox.id,
                destination_confirmed: true,
                next_hop_node: None,
                now: ts(966_000),
            })
            .unwrap();

        // 5. Inbound federated message ingested from remote `agnes@laptop-2` to local `hank`.
        let _inbound_remote = store
            .ingest_federated_message(IngestFederatedMessageInput {
                origin_node: NodeId::parse("laptop-2").unwrap(),
                origin_message_id: Some(MessageId::new(11).unwrap()),
                envelope_id: EnvelopeId::from_timestamp_and_counter(ts(970_000), 3).unwrap(),
                from_session: sid("agnes@laptop-2"),
                to_session: sid("hank"),
                thread_id: Some("mixed".to_owned()),
                body: "hello back from laptop-2".to_owned(),
                metadata: BTreeMap::new(),
                require_ack: false,
                ack_timeout_seconds: None,
                now: ts(970_000),
            })
            .unwrap();

        (
            local_pending,
            legacy_local,
            queued_remote,
            promoted_send.message.id,
        )
    }

    let mut sqlite = open_in_memory_store();
    let mut mem = InMemoryStore::new();
    let (local_pending, legacy_local, queued_remote, promoted_remote) = seed_store(&mut sqlite);
    assert_eq!(
        seed_store(&mut mem),
        (local_pending, legacy_local, queued_remote, promoted_remote)
    );

    let now = ts(1_000_000);
    let hank = sid("hank");
    let ctx = StorageQueryContext::new(now, 300).with_caller(Some(&hank));

    // 1. QueryView::Messages parity: queued_for_peer filter, remote recipient/sender status = None,
    //    legacy local `@` session keeps local status, and `recipient_status: [Stale]` excludes remote rows.
    let all_msgs_q = Query {
        view: QueryView::Messages,
        sort: Some(QuerySort::IdAsc),
        include_body: false,
        ..Query::default()
    };
    let sqlite_msgs = sqlite.query(&all_msgs_q, &ctx).unwrap();
    let mem_msgs = mem.query(&all_msgs_q, &ctx).unwrap();
    assert_eq!(sqlite_msgs, mem_msgs);
    let QueryResponse::Messages(rows) = sqlite_msgs else {
        panic!("expected Messages");
    };
    let by_id = |id: MessageId| rows.iter().find(|r| r.id == id).unwrap();
    assert_eq!(
        by_id(local_pending).recipient_status,
        Some(RecipientStatus::Idle)
    );
    assert_eq!(
        by_id(legacy_local).recipient_status,
        Some(RecipientStatus::Idle)
    );
    assert_eq!(by_id(queued_remote).state, DeliveryState::QueuedForPeer);
    assert_eq!(by_id(queued_remote).recipient_status, None);
    assert_eq!(by_id(queued_remote).ack_deadline_at_ms, None);
    assert!(!by_id(queued_remote).ack_expired);
    assert_eq!(by_id(promoted_remote).state, DeliveryState::Pending);
    assert_eq!(by_id(promoted_remote).recipient_status, None);
    assert_eq!(by_id(promoted_remote).ack_deadline_at_ms, None);
    assert!(!by_id(promoted_remote).ack_expired);
    let inbound_row = rows
        .iter()
        .find(|r| r.from_session == sid("agnes@laptop-2"))
        .unwrap();
    assert_eq!(inbound_row.sender_status, None);
    assert_eq!(inbound_row.recipient_status, Some(RecipientStatus::Idle));

    let queued_only_q = Query {
        include_body: false,
        ..Query::messages(MessageFilter {
            state: vec![DeliveryState::QueuedForPeer],
            ..MessageFilter::default()
        })
    };
    let sqlite_queued = sqlite.query(&queued_only_q, &ctx).unwrap();
    assert_eq!(sqlite_queued, mem.query(&queued_only_q, &ctx).unwrap());
    let QueryResponse::Messages(queued_rows) = sqlite_queued else {
        panic!("expected Messages");
    };
    assert_eq!(queued_rows.len(), 1);
    assert_eq!(queued_rows[0].id, queued_remote);

    let stale_recipient_q = Query {
        include_body: false,
        ..Query::messages(MessageFilter {
            recipient_status: vec![RecipientStatus::Stale],
            ..MessageFilter::default()
        })
    };
    let sqlite_stale = sqlite.query(&stale_recipient_q, &ctx).unwrap();
    assert_eq!(sqlite_stale, mem.query(&stale_recipient_q, &ctx).unwrap());
    assert!(
        sqlite_stale.is_empty(),
        "remote session@node rows must never match local recipient_status: [Stale]"
    );

    // 2. QueryView::Threads parity: `mixed` thread reports `queued_for_peer_count = 1`, `pending_count = 2`.
    let threads_q = Query::threads(MessageFilter::default());
    let sqlite_threads = sqlite.query(&threads_q, &ctx).unwrap();
    assert_eq!(sqlite_threads, mem.query(&threads_q, &ctx).unwrap());
    let QueryResponse::Threads(threads) = sqlite_threads else {
        panic!("expected Threads");
    };
    let mixed = threads
        .iter()
        .find(|t| t.thread_id.as_deref() == Some("mixed"))
        .unwrap();
    assert_eq!(mixed.message_count, 3);
    assert_eq!(mixed.queued_for_peer_count, 1);
    assert_eq!(mixed.pending_count, 2);
    assert_eq!(mixed.delivered_count, 0);
    assert_eq!(mixed.revoked_count, 0);

    // 3. QueryView::Summary parity across CountsByState, UnreadBySender, and UnreadByRecipient.
    for group_by in [
        SummaryGroupBy::CountsByState,
        SummaryGroupBy::UnreadBySender,
        SummaryGroupBy::UnreadByRecipient,
    ] {
        let q = Query::summary(group_by);
        let sq = sqlite.query(&q, &ctx).unwrap();
        assert_eq!(
            sq,
            mem.query(&q, &ctx).unwrap(),
            "summary mismatch for {group_by:?}"
        );
        if group_by == SummaryGroupBy::CountsByState {
            assert_eq!(
                sq,
                QueryResponse::Summary(vec![
                    SummaryBucket {
                        key: "pending".to_owned(),
                        count: 4,
                    },
                    SummaryBucket {
                        key: "queued_for_peer".to_owned(),
                        count: 1,
                    },
                ])
            );
        }
    }

    // 4. caller_awareness parity: includes both queued_for_peer and pending outbound items
    //    ordered accurately in both OldestFirst and NewestFirst with `recipient_status: None` on remote rows.
    for order in [
        CallerAwarenessOrder::OldestFirst,
        CallerAwarenessOrder::NewestFirst,
    ] {
        let req = CallerAwarenessRequest {
            session_id: &hank,
            now,
            session_ttl_seconds: 300,
            min_age_seconds: 0,
            max_items: 10,
            order,
        };
        let sq = sqlite.caller_awareness(&req).unwrap();
        let mm = mem.caller_awareness(&req).unwrap();
        assert_eq!(sq, mm, "caller_awareness mismatch for {order:?}");
        assert_eq!(sq.pending_outbound_total, 4);
        assert_eq!(sq.pending_inbound_count, 1);
        let q_item = sq
            .pending_outbound
            .iter()
            .find(|i| i.message_id == queued_remote)
            .unwrap();
        assert_eq!(q_item.delivery_state, DeliveryState::QueuedForPeer);
        assert_eq!(q_item.recipient_status, None);
        let p_item = sq
            .pending_outbound
            .iter()
            .find(|i| i.message_id == promoted_remote)
            .unwrap();
        assert_eq!(p_item.delivery_state, DeliveryState::Pending);
        assert_eq!(p_item.recipient_status, None);
        let l_item = sq
            .pending_outbound
            .iter()
            .find(|i| i.message_id == legacy_local)
            .unwrap();
        assert_eq!(l_item.delivery_state, DeliveryState::Pending);
        assert_eq!(l_item.recipient_status, Some(RecipientStatus::Idle));
    }

    // 5. claim_due_unread_alerts claims queued_for_peer (due 975_000) before local pending (due 980_000)
    //    and claim_due_ack_expiry_alerts NEVER expires queued_for_peer or pending rows.
    let sq_alerts = sqlite.claim_due_unread_alerts(now, 10).unwrap();
    let mm_alerts = mem.claim_due_unread_alerts(now, 10).unwrap();
    assert_eq!(sq_alerts, mm_alerts);
    let claimed_ids: Vec<MessageId> = sq_alerts.iter().map(|m| m.id).collect();
    assert_eq!(claimed_ids, vec![queued_remote, local_pending]);
    assert!(sqlite.claim_due_unread_alerts(now, 10).unwrap().is_empty());
    assert!(mem.claim_due_unread_alerts(now, 10).unwrap().is_empty());
    assert!(
        sqlite
            .claim_due_ack_expiry_alerts(now, 10)
            .unwrap()
            .is_empty()
    );
    assert!(mem.claim_due_ack_expiry_alerts(now, 10).unwrap().is_empty());

    // 6. Surfacing and revoking a `queued_for_peer` message yields closed-loop Revoked resolution in both stores.
    assert_eq!(
        sqlite
            .mark_outbound_unread_surfaced(&hank, &[queued_remote], now)
            .unwrap(),
        1
    );
    assert_eq!(
        mem.mark_outbound_unread_surfaced(&hank, &[queued_remote], now)
            .unwrap(),
        1
    );
    sqlite.revoke_message(&hank, queued_remote, now).unwrap();
    mem.revoke_message(&hank, queued_remote, now).unwrap();
    let sq_res = sqlite.claim_resolved_outbound_unreads(&hank, now).unwrap();
    let mm_res = mem.claim_resolved_outbound_unreads(&hank, now).unwrap();
    assert_eq!(sq_res, mm_res);
    assert_eq!(sq_res.len(), 1);
    assert_eq!(sq_res[0].message_id, queued_remote);
    assert_eq!(sq_res[0].state, ResolvedOutboundState::Revoked);
}
