#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;

use agentelegraph::core::{
    CallerAwareness, Harness, MessageId, MessageQueryRow, PendingOutboundSummary, SessionId,
    SessionQueryRow, SummaryBucket, ThreadSummaryRow,
};

use super::table::CellTone;
use super::*;

fn sid(raw: &str) -> SessionId {
    SessionId::parse(raw).unwrap()
}

fn mid(id: i64) -> MessageId {
    MessageId::new(id).unwrap()
}

fn ts(ms: i64) -> TimestampMs {
    TimestampMs::new(ms).unwrap()
}

fn shipped_display() -> DisplayFormat {
    agentelegraph::config::load_shipped_defaults()
        .unwrap()
        .config
        .display
}

#[test]
fn parse_duration_seconds_accepts_plain_seconds_and_humantime_and_rejects_invalid() {
    assert_eq!(parse_duration_seconds("0", "--min-age").unwrap(), 0);
    assert_eq!(parse_duration_seconds("30", "--min-age").unwrap(), 30);
    assert_eq!(parse_duration_seconds("30s", "--min-age").unwrap(), 30);
    assert_eq!(parse_duration_seconds("5m", "--min-age").unwrap(), 300);
    assert_eq!(
        parse_duration_seconds("1h 30m", "--last-seen-within").unwrap(),
        5_400
    );

    assert!(parse_duration_seconds("", "--min-age").is_err());
    assert!(parse_duration_seconds("500ms", "--min-age").is_err());
    assert!(parse_duration_seconds("bogus", "--min-age").is_err());
}

#[test]
fn parse_timestamp_ms_accepts_unix_ms_and_rfc3339_and_rejects_invalid() {
    assert_eq!(
        parse_timestamp_ms("1700000000000", "--created-after").unwrap(),
        ts(1_700_000_000_000)
    );
    assert_eq!(
        parse_timestamp_ms("2026-01-01T00:00:00Z", "--created-after").unwrap(),
        ts(1_767_225_600_000)
    );
    assert_eq!(
        parse_timestamp_ms("2026-01-01T01:00:00+01:00", "--created-before").unwrap(),
        ts(1_767_225_600_000)
    );

    assert!(parse_timestamp_ms("", "--created-after").is_err());
    assert!(parse_timestamp_ms("-1", "--created-after").is_err());
    assert!(parse_timestamp_ms("not-a-timestamp", "--created-after").is_err());
}

#[test]
fn build_query_maps_all_session_and_message_flags_and_validates_bounds() {
    let session_query = build_query(&QueryCliArgs {
        view: QueryView::Sessions,
        session: Some("agy-*".to_owned()),
        conversation_id: Some("  conv-abc-*  ".to_owned()),
        vendor: vec!["antigravity".to_owned(), "custom-bot".to_owned()],
        workspace: Some("*/agentelegraph".to_owned()),
        mode: vec![RegisterMode::Listen, RegisterMode::OnDemand],
        status: vec![RecipientStatus::Listening, RecipientStatus::Idle],
        last_seen_within: Some("5m".to_owned()),
        exclude_self: true,
        exclude_sessions: vec!["me".to_owned()],
        sort: Some(QuerySort::LastSeenDesc),
        limit: Some(25),
        ..QueryCliArgs::default()
    })
    .unwrap();

    assert_eq!(session_query.view, QueryView::Sessions);
    assert!(session_query.messages.is_none());
    assert_eq!(session_query.sort, Some(QuerySort::LastSeenDesc));
    assert_eq!(session_query.limit, Some(25));
    let sel = session_query.sessions.unwrap();
    assert_eq!(sel.session_id.as_deref(), Some("agy-*"));
    assert_eq!(sel.conversation_id.as_deref(), Some("conv-abc-*"));
    assert_eq!(
        sel.vendor,
        vec![
            ClientVendor::Known(Harness::Antigravity),
            ClientVendor::Other("custom-bot".to_owned()),
        ]
    );
    assert_eq!(sel.workspace.as_deref(), Some("*/agentelegraph"));
    assert_eq!(sel.mode, vec![RegisterMode::Listen, RegisterMode::OnDemand]);
    assert_eq!(
        sel.status,
        vec![RecipientStatus::Listening, RecipientStatus::Idle]
    );
    assert_eq!(sel.last_seen_within_seconds, Some(300));
    assert_eq!(sel.exclude_self, Some(true));
    assert_eq!(sel.exclude_sessions, vec!["me".to_owned()]);

    let msg_query = build_query(&QueryCliArgs {
        view: QueryView::Messages,
        from: Some("hank".to_owned()),
        to: Some("agnes*".to_owned()),
        thread: Some("Deploy*".to_owned()),
        state: vec![DeliveryState::Pending],
        status: vec![RecipientStatus::Idle, RecipientStatus::Stale],
        sender_status: vec![RecipientStatus::Listening],
        ack_state: vec![AckState::Unacked, AckState::Started],
        ack_expired: Some(true),
        min_age: Some("30s".to_owned()),
        max_age: Some("1h".to_owned()),
        created_after: Some("2026-01-01T00:00:00Z".to_owned()),
        created_before: Some("2026-01-02T00:00:00Z".to_owned()),
        sort: Some(QuerySort::AgeDesc),
        limit: Some(50),
        no_body: true,
        ..QueryCliArgs::default()
    })
    .unwrap();

    assert_eq!(msg_query.view, QueryView::Messages);
    assert!(!msg_query.include_body);
    assert!(msg_query.sessions.is_none());
    let filter = msg_query.messages.unwrap();
    assert_eq!(filter.from_session.as_deref(), Some("hank"));
    assert_eq!(filter.to_session.as_deref(), Some("agnes*"));
    assert_eq!(filter.thread_id.as_deref(), Some("Deploy*"));
    assert_eq!(filter.state, vec![DeliveryState::Pending]);
    assert_eq!(
        filter.recipient_status,
        vec![RecipientStatus::Idle, RecipientStatus::Stale]
    );
    assert_eq!(filter.sender_status, vec![RecipientStatus::Listening]);
    assert_eq!(filter.ack_state, vec![AckState::Unacked, AckState::Started]);
    assert_eq!(filter.ack_expired, Some(true));
    assert_eq!(filter.min_age_seconds, Some(30));
    assert_eq!(filter.max_age_seconds, Some(3_600));
    assert_eq!(filter.created_after_ms, Some(ts(1_767_225_600_000)));
    assert_eq!(filter.created_before_ms, Some(ts(1_767_312_000_000)));

    // Summary routes --status to sessions for counts_by_vendor, and to messages otherwise.
    let vendor_summary = build_query(&QueryCliArgs {
        view: QueryView::Summary,
        group_by: Some(SummaryGroupBy::CountsByVendor),
        status: vec![RecipientStatus::Listening],
        ..QueryCliArgs::default()
    })
    .unwrap();
    assert_eq!(
        vendor_summary.sessions.unwrap().status,
        vec![RecipientStatus::Listening]
    );
    assert!(vendor_summary.messages.is_none());

    let state_summary = build_query(&QueryCliArgs {
        view: QueryView::Summary,
        group_by: Some(SummaryGroupBy::UnreadByRecipient),
        status: vec![RecipientStatus::Stale],
        ..QueryCliArgs::default()
    })
    .unwrap();
    assert!(state_summary.sessions.is_none());
    assert_eq!(
        state_summary.messages.unwrap().recipient_status,
        vec![RecipientStatus::Stale]
    );

    // Domain validation failures surface cleanly before any network call.
    assert!(
        build_query(&QueryCliArgs {
            view: QueryView::Sessions,
            group_by: Some(SummaryGroupBy::CountsByState),
            ..QueryCliArgs::default()
        })
        .is_err()
    );
    assert!(
        build_query(&QueryCliArgs {
            view: QueryView::Messages,
            min_age: Some("10m".to_owned()),
            max_age: Some("5m".to_owned()),
            ..QueryCliArgs::default()
        })
        .is_err()
    );
    assert!(
        build_query(&QueryCliArgs {
            view: QueryView::Sessions,
            limit: Some(0),
            ..QueryCliArgs::default()
        })
        .is_err()
    );
}

#[test]
fn build_query_table_handles_empty_states_for_all_four_views() {
    let cases = [
        (QueryResponse::Sessions(Vec::new()), "No matching sessions."),
        (QueryResponse::Messages(Vec::new()), "No matching messages."),
        (QueryResponse::Threads(Vec::new()), "No matching threads."),
        (
            QueryResponse::Summary(Vec::new()),
            "No matching summary buckets.",
        ),
    ];
    for (response, expected_msg) in cases {
        let ir = build_query_table(&response, false);
        assert!(ir.rows.is_empty());
        assert_eq!(ir.empty_message, expected_msg);
        assert_eq!(render_query_table(&ir, false), expected_msg);
    }
}

#[test]
fn build_query_table_projects_sessions_messages_threads_and_summary_ir() {
    // 1. Sessions
    let sessions_ir = build_query_table(
        &QueryResponse::Sessions(vec![
            SessionQueryRow {
                session_id: sid("agy-main"),
                vendor: ClientVendor::Known(Harness::Antigravity),
                workspace: "/repo/agentelegraph".to_owned(),
                description: Some("broker work".to_owned()),
                conversation_id: None,
                metadata: std::collections::BTreeMap::new(),
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                status: RecipientStatus::Listening,
                registered_at: ts(1_000),
                last_seen_at: ts(2_000),
                unread_count: 2,
            },
            SessionQueryRow {
                session_id: sid("codex-idle"),
                vendor: ClientVendor::Known(Harness::Codex),
                workspace: "/repo/api".to_owned(),
                description: Some("   ".to_owned()),
                conversation_id: None,
                metadata: std::collections::BTreeMap::new(),
                supports_claude_channel: false,
                mode: RegisterMode::OnDemand,
                status: RecipientStatus::Idle,
                registered_at: ts(1_000),
                last_seen_at: ts(1_500),
                unread_count: 0,
            },
        ]),
        false,
    );
    assert_eq!(
        sessions_ir
            .columns
            .iter()
            .map(|c| c.label)
            .collect::<Vec<_>>(),
        vec![
            "SESSION",
            "STATUS",
            "MODE",
            "VENDOR",
            "UNREAD",
            "WORKSPACE",
            "DESCRIPTION"
        ]
    );
    assert_eq!(sessions_ir.rows[0][0].text, "agy-main");
    assert_eq!(sessions_ir.rows[0][1].text, "listening");
    assert_eq!(sessions_ir.rows[0][1].tone, CellTone::Good);
    assert_eq!(sessions_ir.rows[0][2].text, "listen");
    assert_eq!(sessions_ir.rows[0][4].text, "2");
    assert_eq!(sessions_ir.rows[0][4].tone, CellTone::Warn);
    assert_eq!(sessions_ir.rows[0][6].text, "broker work");
    assert_eq!(sessions_ir.rows[1][1].tone, CellTone::Warn);
    assert_eq!(sessions_ir.rows[1][6].text, "-");

    // 2. Messages (metadata-only omits BODY; body-populated adds BODY preview and ack status)
    let meta_row = MessageQueryRow {
        id: mid(42),
        from_session: sid("hank"),
        to_session: sid("agnes"),
        thread_id: Some("Deploy".to_owned()),
        idempotency_key: None,
        body: None,
        metadata: BTreeMap::new(),
        state: DeliveryState::Pending,
        created_at: ts(1_000),
        delivered_at: None,
        revoked_at: None,
        age_seconds: 125,
        sender_status: Some(RecipientStatus::Listening),
        recipient_status: Some(RecipientStatus::Stale),
        ack_state: AckState::Unacked,
        ack_updated_at_ms: None,
        ack_note: None,
        require_ack: true,
        ack_timeout_seconds: Some(60),
        ack_deadline_at_ms: Some(ts(61_000)),
        delivery_attempts: 1,
        ack_expired: true,
        unread_alert_at: None,
        unread_alert_sent_at: None,
        ack_expiry_alert_sent_at: None,
        unread_surfaced_at: None,
        unread_resolved_notified_at: None,
    };
    let meta_ir = build_query_table(&QueryResponse::Messages(vec![meta_row.clone()]), false);
    assert_eq!(
        meta_ir.columns.iter().map(|c| c.label).collect::<Vec<_>>(),
        vec!["ID", "STATE", "FROM", "TO", "THREAD", "AGE", "STATUS"]
    );
    assert_eq!(meta_ir.rows[0][0].text, "42");
    assert_eq!(meta_ir.rows[0][1].text, "pending");
    assert_eq!(meta_ir.rows[0][5].text, "2m 5s");
    assert_eq!(meta_ir.rows[0][6].text, "stale / unacked (EXPIRED)");
    assert_eq!(meta_ir.rows[0][6].tone, CellTone::Danger);

    let body_row = MessageQueryRow {
        body: Some("line one\nline two with a very long body payload that exceeds sixty visible characters cleanly".to_owned()),
        ack_expired: false,
        ack_state: AckState::Started,
        recipient_status: Some(RecipientStatus::Listening),
        ..meta_row
    };
    let body_ir = build_query_table(&QueryResponse::Messages(vec![body_row]), false);
    assert_eq!(body_ir.columns.last().unwrap().label, "BODY");
    assert_eq!(body_ir.rows[0][6].text, "listening / started");
    assert!(body_ir.rows[0][7].text.starts_with("line one line two"));
    assert!(body_ir.rows[0][7].text.ends_with('…'));

    // 3. Threads
    let threads_ir = build_query_table(
        &QueryResponse::Threads(vec![
            ThreadSummaryRow {
                thread_id: Some("Release".to_owned()),
                participants: vec![sid("agnes"), sid("hank")],
                message_count: 4,
                queued_for_peer_count: 0,
                pending_count: 1,
                delivered_count: 3,
                revoked_count: 0,
                ack_expired_count: 1,
                latest_message_id: mid(9),
                latest_from_session: sid("hank"),
                latest_to_session: sid("agnes"),
                latest_state: DeliveryState::Pending,
                latest_ack_state: AckState::Unacked,
                first_activity_at: ts(1_000),
                last_activity_at: ts(5_000),
                idle_seconds: 90,
            },
            ThreadSummaryRow {
                thread_id: None,
                participants: vec![sid("ops"), sid("hank")],
                message_count: 2,
                queued_for_peer_count: 0,
                pending_count: 0,
                delivered_count: 2,
                revoked_count: 0,
                ack_expired_count: 0,
                latest_message_id: mid(10),
                latest_from_session: sid("ops"),
                latest_to_session: sid("hank"),
                latest_state: DeliveryState::Delivered,
                latest_ack_state: AckState::Finished,
                first_activity_at: ts(2_000),
                last_activity_at: ts(6_000),
                idle_seconds: 0,
            },
        ]),
        false,
    );
    assert_eq!(threads_ir.rows[0][0].text, "Release");
    assert_eq!(threads_ir.rows[0][1].text, "agnes, hank");
    assert_eq!(threads_ir.rows[0][3].text, "1");
    assert_eq!(threads_ir.rows[0][4].text, "pending (1 ack expired)");
    assert_eq!(threads_ir.rows[0][4].tone, CellTone::Danger);
    assert_eq!(threads_ir.rows[0][5].text, "1m 30s");
    assert_eq!(threads_ir.rows[1][0].text, "(unthreaded)");
    assert_eq!(threads_ir.rows[1][5].text, "0s");

    // 4. Summary
    let summary_ir = build_query_table(
        &QueryResponse::Summary(vec![
            SummaryBucket {
                key: "pending".to_owned(),
                count: 3,
            },
            SummaryBucket {
                key: "delivered".to_owned(),
                count: 11,
            },
        ]),
        false,
    );
    assert_eq!(summary_ir.columns[0].label, "KEY");
    assert_eq!(summary_ir.columns[1].label, "COUNT");
    assert_eq!(summary_ir.rows[0][0].text, "pending");
    assert_eq!(summary_ir.rows[0][1].text, "3");
}

#[test]
fn format_query_envelope_renders_table_awareness_footer_and_pretty_json() {
    let display = shipped_display();
    let response = QueryResponse::Summary(vec![SummaryBucket {
        key: "pending".to_owned(),
        count: 2,
    }]);
    let awareness = CallerAwareness {
        pending_outbound: vec![PendingOutboundSummary {
            message_id: mid(7),
            to_session: sid("peer-a"),
            thread_id: Some("Check".to_owned()),
            delivery_state: DeliveryState::Pending,
            age_seconds: 42,
            recipient_status: Some(RecipientStatus::Idle),
            unread_alert_in_seconds: None,
        }],
        pending_outbound_total: 1,
        pending_outbound_aged_total: None,
        pending_inbound_count: 2,
        resolved_outbound: Vec::new(),
    };
    let envelope = CommandEnvelope::with_awareness(response, Some(awareness));

    let plain = format_query_envelope(&envelope, &display, false, false);
    assert!(!plain.contains('\x1b'));
    assert!(plain.contains('┌'));
    assert!(plain.contains("KEY"));
    assert!(plain.contains("pending"));
    assert!(plain.contains("⏳ Unread outbound (1)"));
    assert!(plain.contains("📬 2 unread inbound waiting"));

    let colored = format_query_envelope(&envelope, &display, true, false);
    assert!(colored.contains('\x1b'));

    let json_out = format_query_json(&envelope).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&json_out).unwrap();
    assert_eq!(parsed["view"], "summary");
    assert_eq!(parsed["items"][0]["key"], "pending");
    assert_eq!(parsed["items"][0]["count"], 2);
    assert_eq!(parsed["caller_awareness"]["pending_inbound_count"], 2);
}

#[test]
fn sessions_table_ir_keeps_default_compact_and_surfaces_conversation_and_metadata_when_verbose() {
    let rows = vec![
        SessionQueryRow {
            session_id: sid("agy-main"),
            vendor: ClientVendor::Known(Harness::Antigravity),
            workspace: "/repo/agentelegraph".to_owned(),
            description: Some("broker work".to_owned()),
            conversation_id: Some("de56e7bd-6214-466f-809d-acc370b21fc8".to_owned()),
            metadata: BTreeMap::from([
                ("pane".to_owned(), "surface-1".to_owned()),
                ("role".to_owned(), "worker".to_owned()),
            ]),
            supports_claude_channel: false,
            mode: RegisterMode::Listen,
            status: RecipientStatus::Listening,
            registered_at: ts(1_000),
            last_seen_at: ts(2_000),
            unread_count: 0,
        },
        SessionQueryRow {
            session_id: sid("codex-plain"),
            vendor: ClientVendor::Known(Harness::Codex),
            workspace: "/repo/api".to_owned(),
            description: None,
            conversation_id: None,
            metadata: BTreeMap::new(),
            supports_claude_channel: false,
            mode: RegisterMode::OnDemand,
            status: RecipientStatus::Idle,
            registered_at: ts(1_000),
            last_seen_at: ts(1_500),
            unread_count: 1,
        },
    ];
    let response = QueryResponse::Sessions(rows.clone());

    // Compact mode omits CONVERSATION and METADATA so narrow terminals do not wrap long IDs.
    let compact_ir = build_query_table(&response, false);
    assert_eq!(
        compact_ir
            .columns
            .iter()
            .map(|c| c.label)
            .collect::<Vec<_>>(),
        vec![
            "SESSION",
            "STATUS",
            "MODE",
            "VENDOR",
            "UNREAD",
            "WORKSPACE",
            "DESCRIPTION"
        ]
    );
    assert_eq!(compact_ir.rows[0].len(), 7);
    let compact_rendered = render_query_table(&compact_ir, false);
    assert!(!compact_rendered.contains("de56e7bd-6214-466f-809d-acc370b21fc8"));

    // Verbose mode exposes CONVERSATION and (when any row carries metadata) METADATA.
    let verbose_ir = build_query_table(&response, true);
    assert_eq!(
        verbose_ir
            .columns
            .iter()
            .map(|c| c.label)
            .collect::<Vec<_>>(),
        vec![
            "SESSION",
            "STATUS",
            "MODE",
            "VENDOR",
            "UNREAD",
            "WORKSPACE",
            "DESCRIPTION",
            "CONVERSATION",
            "METADATA"
        ]
    );
    assert_eq!(
        verbose_ir.rows[0][7].text,
        "de56e7bd-6214-466f-809d-acc370b21fc8"
    );
    assert_eq!(verbose_ir.rows[0][8].text, "pane=surface-1, role=worker");
    assert_eq!(verbose_ir.rows[1][7].text, "-");
    assert_eq!(verbose_ir.rows[1][8].text, "-");

    // Verbose mode omits METADATA column when no row has metadata.
    let no_meta_response = QueryResponse::Sessions(vec![rows[1].clone()]);
    let verbose_no_meta = build_query_table(&no_meta_response, true);
    assert_eq!(
        verbose_no_meta
            .columns
            .iter()
            .map(|c| c.label)
            .collect::<Vec<_>>(),
        vec![
            "SESSION",
            "STATUS",
            "MODE",
            "VENDOR",
            "UNREAD",
            "WORKSPACE",
            "DESCRIPTION",
            "CONVERSATION"
        ]
    );
    assert_eq!(verbose_no_meta.rows[0][7].text, "-");

    // JSON mode serializes conversation_id and metadata when present and omits both when unset/empty.
    let envelope = CommandEnvelope::new(response);
    let json_out = format_query_json(&envelope).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&json_out).unwrap();
    assert_eq!(
        parsed["items"][0]["conversation_id"],
        "de56e7bd-6214-466f-809d-acc370b21fc8"
    );
    assert_eq!(
        parsed["items"][0]["metadata"],
        serde_json::json!({ "pane": "surface-1", "role": "worker" })
    );
    assert!(parsed["items"][1].get("conversation_id").is_none());
    assert!(parsed["items"][1].get("metadata").is_none());
}

#[test]
fn validate_query_auth_rejects_exclude_self_without_credentials() {
    use super::super::credentials::ResolvedCredentials;

    let exclude_args = QueryCliArgs {
        exclude_self: true,
        ..QueryCliArgs::default()
    };
    let empty_creds = ResolvedCredentials::default();
    let err = validate_query_auth(&exclude_args, &empty_creds).unwrap_err();
    assert!(err.contains("--exclude-self"), "unexpected error: {err}");

    let partial_creds = ResolvedCredentials {
        session_id: Some("hank".to_owned()),
        session_secret: None,
    };
    assert!(validate_query_auth(&exclude_args, &partial_creds).is_err());

    let full_creds = ResolvedCredentials {
        session_id: Some("hank".to_owned()),
        session_secret: Some("sec-hank".to_owned()),
    };
    assert!(validate_query_auth(&exclude_args, &full_creds).is_ok());
    assert!(validate_query_auth(&QueryCliArgs::default(), &empty_creds).is_ok());
}
