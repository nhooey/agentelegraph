#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;

use crate::core::filter::{SendTarget, check_recipient_count_guard, resolve_send_target};
use crate::core::harness::Harness;
use crate::core::model::{
    AckState, ClientVendor, DeliveryState, DeliveryStatus, DomainError, IdempotencyKey, MessageId,
    MessageRecord, PeerSummary, RecipientStatus, RegisterMode, SessionId, TimestampMs,
};

use super::*;

fn ts(ms: i64) -> TimestampMs {
    TimestampMs::new(ms).unwrap()
}

fn sid(raw: &str) -> SessionId {
    SessionId::parse(raw).unwrap()
}

fn peer(
    id: &str,
    vendor: ClientVendor,
    workspace: &str,
    mode: RegisterMode,
    last_seen_at_ms: i64,
) -> PeerSummary {
    PeerSummary {
        session_id: sid(id),
        vendor,
        workspace: workspace.to_owned(),
        description: None,
        conversation_id: None,
        metadata: BTreeMap::new(),
        supports_claude_channel: false,
        mode,
        registered_at: ts(1_000),
        last_seen_at: ts(last_seen_at_ms),
        unread_count: 0,
    }
}

#[test]
fn query_defaults_and_validation_reject_contradictory_bounds_and_invalid_limits() {
    let default_q = Query::default();
    assert_eq!(default_q.view, QueryView::Sessions);
    assert!(default_q.include_body);
    assert_eq!(default_q.effective_limit(), DEFAULT_QUERY_LIMIT);
    assert!(!default_q.effective_include_body());
    assert!(default_q.validate().is_ok());

    let parsed_empty: Query = serde_json::from_str("{}").unwrap();
    assert_eq!(parsed_empty, default_q);
    assert!(Query::messages(MessageFilter::default()).effective_include_body());

    // Equal bounds and boundary limits are valid.
    let edge_valid = Query {
        view: QueryView::Messages,
        messages: Some(MessageFilter {
            created_after_ms: Some(ts(5_000)),
            created_before_ms: Some(ts(5_000)),
            delivered_after_ms: Some(ts(6_000)),
            delivered_before_ms: Some(ts(6_000)),
            min_age_seconds: Some(10),
            max_age_seconds: Some(10),
            ..MessageFilter::default()
        }),
        limit: Some(MAX_QUERY_LIMIT),
        ..Query::default()
    };
    assert!(edge_valid.validate().is_ok());

    assert_eq!(
        Query::messages(MessageFilter {
            created_after_ms: Some(ts(10_000)),
            created_before_ms: Some(ts(9_999)),
            ..MessageFilter::default()
        })
        .validate(),
        Err(DomainError::InvalidQueryTimeBounds {
            field: "created",
            after_ms: ts(10_000),
            before_ms: ts(9_999),
        })
    );

    assert_eq!(
        Query::messages(MessageFilter {
            delivered_after_ms: Some(ts(20_000)),
            delivered_before_ms: Some(ts(15_000)),
            ..MessageFilter::default()
        })
        .validate(),
        Err(DomainError::InvalidQueryTimeBounds {
            field: "delivered",
            after_ms: ts(20_000),
            before_ms: ts(15_000),
        })
    );

    assert_eq!(
        Query::messages(MessageFilter {
            min_age_seconds: Some(60),
            max_age_seconds: Some(30),
            ..MessageFilter::default()
        })
        .validate(),
        Err(DomainError::InvalidQueryAgeBounds {
            min_age_seconds: 60,
            max_age_seconds: 30,
        })
    );

    let zero_limit = Query {
        limit: Some(0),
        ..Query::default()
    };
    assert_eq!(
        zero_limit.validate(),
        Err(DomainError::InvalidQueryLimit {
            limit: 0,
            max_limit: MAX_QUERY_LIMIT,
        })
    );
    assert!(
        zero_limit
            .validate()
            .unwrap_err()
            .to_string()
            .contains("must be >= 1")
    );

    let over_limit = Query {
        limit: Some(MAX_QUERY_LIMIT + 1),
        ..Query::default()
    };
    assert_eq!(
        over_limit.validate(),
        Err(DomainError::InvalidQueryLimit {
            limit: MAX_QUERY_LIMIT + 1,
            max_limit: MAX_QUERY_LIMIT,
        })
    );

    let bad_group_by = Query {
        view: QueryView::Sessions,
        group_by: Some(SummaryGroupBy::CountsByVendor),
        ..Query::default()
    };
    assert_eq!(
        bad_group_by.validate(),
        Err(DomainError::InvalidQueryGroupBy { view: "sessions" })
    );
}

#[test]
fn query_and_response_round_trip_json_and_generate_schemas() {
    let query = Query {
        view: QueryView::Messages,
        messages: Some(MessageFilter {
            from_session: Some("coord*".to_owned()),
            state: vec![DeliveryState::Pending],
            ack_state: vec![AckState::Unacked],
            ack_expired: Some(false),
            min_age_seconds: Some(5),
            ..MessageFilter::default()
        }),
        sort: Some(QuerySort::CreatedAsc),
        limit: Some(25),
        include_body: false,
        ..Query::default()
    };
    let encoded = serde_json::to_string(&query).unwrap();
    let decoded: Query = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, query);

    let record = MessageRecord {
        id: MessageId::new(7).unwrap(),
        from_session: sid("sender-1"),
        to_session: sid("worker-1"),
        thread_id: Some("deploy".to_owned()),
        idempotency_key: Some(IdempotencyKey::parse("idem-7").unwrap()),
        body: "secret body".to_owned(),
        metadata: BTreeMap::new(),
        status: DeliveryStatus::Delivered { at: ts(175_000) },
        created_at: ts(170_000),
        ack_state: AckState::Unacked,
        ack_updated_at_ms: None,
        ack_note: None,
        require_ack: true,
        ack_timeout_seconds: Some(15),
        ack_deadline_at_ms: Some(ts(190_000)),
        delivery_attempts: 2,
        ack_expired: false,
        unread_alert_at: Some(ts(470_000)),
        unread_alert_sent_at: None,
        ack_expiry_alert_sent_at: None,
        unread_surfaced_at: None,
        unread_resolved_notified_at: None,
        origin_node: None,
        origin_message_id: None,
        envelope_id: None,
    };
    let redacted = MessageQueryRow::from_record(
        &record,
        ts(200_000),
        Some(RecipientStatus::Listening),
        Some(RecipientStatus::Idle),
        false,
    );
    assert_eq!(redacted.body, None);
    assert_eq!(redacted.age_seconds, 30);
    assert_eq!(redacted.unread_alert_at, Some(ts(470_000)));
    assert_eq!(redacted.unread_alert_sent_at, None);
    let redacted_json = serde_json::to_value(&redacted).unwrap();
    assert_eq!(redacted_json["unread_alert_at"], 470_000);
    assert!(redacted_json.get("unread_alert_sent_at").is_none());
    assert!(redacted.ack_expired);
    assert_eq!(redacted.delivery_attempts, 2);

    let response = QueryResponse::Messages(vec![redacted]);
    let resp_json = serde_json::to_value(&response).unwrap();
    assert_eq!(resp_json["view"], "messages");
    assert!(resp_json["items"][0].get("body").is_none());
    let decoded_resp: QueryResponse = serde_json::from_value(resp_json).unwrap();
    assert_eq!(decoded_resp, response);
    assert_eq!(decoded_resp.view(), QueryView::Messages);
    assert_eq!(decoded_resp.len(), 1);
    assert!(!decoded_resp.is_empty());

    let delivery_schema = serde_json::to_value(schemars::schema_for!(DeliveryState)).unwrap();
    assert_eq!(
        delivery_schema["enum"],
        serde_json::json!(["queued_for_peer", "pending", "delivered", "revoked"])
    );
    let ack_schema = serde_json::to_value(schemars::schema_for!(AckState)).unwrap();
    assert_eq!(
        ack_schema["enum"],
        serde_json::json!(["unacked", "accepted", "started", "finished", "failed"])
    );
    let _query_schema = schemars::schema_for!(Query);
    let _response_schema = schemars::schema_for!(QueryResponse);
}

#[test]
fn session_selector_matches_recency_stale_and_send_target_count_guards() {
    let now = ts(100_000);
    let fresh = peer(
        "worker-1",
        ClientVendor::Known(Harness::Codex),
        "/repos/agentelegraph",
        RegisterMode::Listen,
        90_000, // 10s ago
    );
    let older = peer(
        "worker-2",
        ClientVendor::Known(Harness::Codex),
        "/repos/agentelegraph",
        RegisterMode::OnDemand,
        70_000, // 30s ago
    );

    // Empty status excludes Stale unless explicitly requested.
    let default_selector = SessionSelector::default();
    assert!(default_selector.matches_at(&fresh, RecipientStatus::Listening, now, None, false));
    assert!(!default_selector.matches_at(&fresh, RecipientStatus::Stale, now, None, false));
    let stale_selector = SessionSelector {
        status: vec![RecipientStatus::Stale],
        ..SessionSelector::default()
    };
    assert!(stale_selector.includes_stale());
    assert!(stale_selector.matches_at(&fresh, RecipientStatus::Stale, now, None, false));

    // SendTarget embeds SessionSelector directly and enforces recency + count guards.
    let selector = SessionSelector {
        session_id: Some("worker-*".to_owned()),
        workspace: Some("*/agentelegraph".to_owned()),
        last_seen_within_seconds: Some(15),
        ..SessionSelector::default()
    };
    let target = resolve_send_target(None, Some(selector), Some(1), Some(2), false).unwrap();
    let SendTarget::Filtered {
        filter,
        min_recipients,
        max_recipients,
        dry_run,
    } = target
    else {
        panic!("expected SendTarget::Filtered");
    };
    assert!(!dry_run);

    let caller = sid("coord");
    let matched: Vec<SessionId> = [
        (&fresh, RecipientStatus::Listening),
        (&older, RecipientStatus::Idle),
    ]
    .into_iter()
    .filter(|(p, status)| filter.matches_at(p, *status, now, Some(&caller), true))
    .map(|(p, _)| p.session_id.clone())
    .collect();
    assert_eq!(matched, vec![sid("worker-1")]);
    assert!(check_recipient_count_guard(&matched, min_recipients, max_recipients).is_ok());
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
struct SamplePayload {
    ok: bool,
    count: usize,
}

#[test]
fn command_envelope_omits_empty_awareness_and_round_trips_populated_awareness() {
    let empty = CallerAwareness::default();
    assert!(empty.is_empty());

    let plain = CommandEnvelope::new(SamplePayload { ok: true, count: 2 });
    let plain_json = serde_json::to_value(&plain).unwrap();
    assert_eq!(plain_json, serde_json::json!({ "ok": true, "count": 2 }));
    assert!(plain_json.get("caller_awareness").is_none());
    let decoded_plain: CommandEnvelope<SamplePayload> = serde_json::from_value(plain_json).unwrap();
    assert_eq!(decoded_plain, plain);

    // Passing empty awareness through `with_awareness` collapses it to `None`.
    let collapsed_owned =
        CommandEnvelope::with_awareness(SamplePayload { ok: true, count: 2 }, empty.clone());
    assert_eq!(collapsed_owned.caller_awareness, None);
    let collapsed_opt =
        CommandEnvelope::with_awareness(SamplePayload { ok: true, count: 2 }, Some(empty));
    assert_eq!(collapsed_opt.caller_awareness, None);
    assert!(
        serde_json::to_value(&collapsed_owned)
            .unwrap()
            .get("caller_awareness")
            .is_none()
    );

    // Populated awareness serializes cleanly and omits optional None fields (`thread_id`, `unread_alert_in_seconds`).
    let awareness = CallerAwareness {
        pending_outbound: vec![
            PendingOutboundSummary {
                message_id: MessageId::new(225).unwrap(),
                to_session: sid("peer-a"),
                thread_id: Some("research".to_owned()),
                delivery_state: DeliveryState::Pending,
                age_seconds: 42,
                recipient_status: Some(RecipientStatus::Idle),
                unread_alert_in_seconds: Some(138),
            },
            PendingOutboundSummary {
                message_id: MessageId::new(228).unwrap(),
                to_session: sid("peer-b"),
                thread_id: None,
                delivery_state: DeliveryState::Pending,
                age_seconds: 5,
                recipient_status: Some(RecipientStatus::Listening),
                unread_alert_in_seconds: None,
            },
        ],
        pending_outbound_total: 2,
        pending_outbound_aged_total: None,
        pending_inbound_count: 1,
        resolved_outbound: Vec::new(),
    };
    assert!(!awareness.is_empty());

    let enriched = CommandEnvelope::with_awareness(SamplePayload { ok: true, count: 3 }, awareness);
    let enriched_json = serde_json::to_value(&enriched).unwrap();
    assert_eq!(enriched_json["ok"], true);
    assert_eq!(enriched_json["count"], 3);
    assert_eq!(
        enriched_json["caller_awareness"]["pending_outbound_total"],
        2
    );
    assert!(
        enriched_json["caller_awareness"]
            .get("pending_outbound_aged_total")
            .is_none()
    );
    assert_eq!(
        enriched_json["caller_awareness"]["pending_inbound_count"],
        1
    );
    assert_eq!(
        enriched_json["caller_awareness"]["pending_outbound"][0]["unread_alert_in_seconds"],
        138
    );
    assert!(
        enriched_json["caller_awareness"]["pending_outbound"][1]
            .get("thread_id")
            .is_none()
    );
    assert!(
        enriched_json["caller_awareness"]["pending_outbound"][1]
            .get("unread_alert_in_seconds")
            .is_none()
    );

    let decoded_enriched: CommandEnvelope<SamplePayload> =
        serde_json::from_value(enriched_json.clone()).unwrap();
    assert_eq!(decoded_enriched, enriched);
    assert!(
        enriched_json["caller_awareness"]
            .get("resolved_outbound")
            .is_none(),
        "empty resolved_outbound must be omitted from JSON"
    );

    // CallerAwareness with ONLY resolved_outbound is non-empty and survives `with_awareness`.
    let resolved_only = CallerAwareness {
        resolved_outbound: vec![
            ResolvedOutboundSummary {
                message_id: MessageId::new(3023).unwrap(),
                to_session: sid("github-config"),
                thread_id: Some("sync".to_owned()),
                state: ResolvedOutboundState::Delivered,
                waited_seconds: Some(102),
            },
            ResolvedOutboundSummary {
                message_id: MessageId::new(3024).unwrap(),
                to_session: sid("peer-b"),
                thread_id: None,
                state: ResolvedOutboundState::Revoked,
                waited_seconds: None,
            },
        ],
        ..CallerAwareness::default()
    };
    assert!(!resolved_only.is_empty());
    let resolved_env =
        CommandEnvelope::with_awareness(SamplePayload { ok: true, count: 4 }, resolved_only);
    let resolved_json = serde_json::to_value(&resolved_env).unwrap();
    assert_eq!(
        resolved_json["caller_awareness"]["resolved_outbound"][0]["state"],
        "delivered"
    );
    assert_eq!(
        resolved_json["caller_awareness"]["resolved_outbound"][0]["waited_seconds"],
        102
    );
    assert_eq!(
        resolved_json["caller_awareness"]["resolved_outbound"][1]["state"],
        "revoked"
    );
    assert!(
        resolved_json["caller_awareness"]["resolved_outbound"][1]
            .get("waited_seconds")
            .is_none()
    );
    let decoded_resolved: CommandEnvelope<SamplePayload> =
        serde_json::from_value(resolved_json).unwrap();
    assert_eq!(decoded_resolved, resolved_env);

    let _envelope_schema = schemars::schema_for!(CommandEnvelope<SamplePayload>);
    let _awareness_schema = schemars::schema_for!(CallerAwareness);
    let _resolved_schema = schemars::schema_for!(ResolvedOutboundSummary);
}

#[test]
fn session_selector_conversation_id_exact_and_glob_matching_excludes_none() {
    let now = ts(100_000);
    let mut with_conv = peer(
        "peer-a",
        ClientVendor::Known(Harness::Antigravity),
        "/repos/agentelegraph",
        RegisterMode::Listen,
        95_000,
    );
    with_conv.conversation_id = Some("conv-alpha-[1]".to_owned());
    with_conv.metadata = BTreeMap::from([("tmux_pane".to_owned(), "%1".to_owned())]);

    let mut other_conv = peer(
        "peer-b",
        ClientVendor::Known(Harness::Codex),
        "/repos/agentelegraph",
        RegisterMode::Listen,
        95_000,
    );
    other_conv.conversation_id = Some("conv-beta-2".to_owned());

    let no_conv = peer(
        "peer-none",
        ClientVendor::Known(Harness::ClaudeCode),
        "/repos/agentelegraph",
        RegisterMode::Listen,
        95_000,
    );

    // Exact match.
    let exact = SessionSelector {
        conversation_id: Some("conv-alpha-[1]".to_owned()),
        ..SessionSelector::default()
    };
    assert!(exact.matches(&with_conv, RecipientStatus::Listening, None, false));
    assert!(!exact.matches(&other_conv, RecipientStatus::Listening, None, false));
    assert!(!exact.matches(&no_conv, RecipientStatus::Listening, None, false));

    // Case-sensitive glob match (`*` and `?`) never matches `None`.
    let wildcard = SessionSelector {
        conversation_id: Some("conv-beta-?".to_owned()),
        ..SessionSelector::default()
    };
    assert!(!wildcard.matches_at(&with_conv, RecipientStatus::Idle, now, None, false));
    assert!(wildcard.matches_at(&other_conv, RecipientStatus::Idle, now, None, false));
    assert!(!wildcard.matches_at(&no_conv, RecipientStatus::Idle, now, None, false));

    let star = SessionSelector {
        conversation_id: Some("*".to_owned()),
        ..SessionSelector::default()
    };
    assert!(star.matches(&with_conv, RecipientStatus::Idle, None, false));
    assert!(star.matches(&other_conv, RecipientStatus::Idle, None, false));
    assert!(!star.matches(&no_conv, RecipientStatus::Idle, None, false));

    let wrong_case = SessionSelector {
        conversation_id: Some("CONV-beta-*".to_owned()),
        ..SessionSelector::default()
    };
    assert!(!wrong_case.matches(&other_conv, RecipientStatus::Idle, None, false));

    // SessionQueryRow projection preserves conversation_id + metadata and matches_row enforces filter.
    let row_with = SessionQueryRow::from_peer(with_conv.clone(), RecipientStatus::Listening);
    let row_none = SessionQueryRow::from_peer(no_conv.clone(), RecipientStatus::Listening);
    assert_eq!(row_with.conversation_id.as_deref(), Some("conv-alpha-[1]"));
    assert_eq!(
        row_with.metadata.get("tmux_pane").map(String::as_str),
        Some("%1")
    );
    assert!(exact.matches_row(&row_with, Some(now), None, false));
    assert!(!star.matches_row(&row_none, Some(now), None, false));

    // Empty conversation_id / metadata are omitted from SessionQueryRow JSON wire payload.
    let none_json = serde_json::to_value(&row_none).unwrap();
    assert!(none_json.get("conversation_id").is_none());
    assert!(none_json.get("metadata").is_none());
    let with_json = serde_json::to_value(&row_with).unwrap();
    assert_eq!(with_json["conversation_id"], "conv-alpha-[1]");
    assert_eq!(with_json["metadata"]["tmux_pane"], "%1");
}

#[test]
fn validating_serde_newtypes_and_metadata_validators_reject_invalid_inputs() {
    use crate::core::model::{
        SessionSecret, validate_session_metadata, validate_user_message_metadata,
    };

    // Validating serde deserialization rejects negative timestamps, non-positive IDs, and control chars.
    assert!(serde_json::from_str::<TimestampMs>("-1").is_err());
    assert_eq!(serde_json::from_str::<TimestampMs>("0").unwrap(), ts(0));

    assert!(serde_json::from_str::<MessageId>("0").is_err());
    assert!(serde_json::from_str::<MessageId>("-7").is_err());
    assert_eq!(
        serde_json::from_str::<MessageId>("42").unwrap(),
        MessageId::new(42).unwrap()
    );

    assert!(serde_json::from_str::<SessionId>("\"\"").is_err());
    assert!(serde_json::from_str::<SessionId>("\"bad\\nid\"").is_err());
    assert_eq!(
        serde_json::from_str::<SessionId>("\"alice\"").unwrap(),
        sid("alice")
    );

    assert!(serde_json::from_str::<SessionSecret>("\"\"").is_err());
    assert!(serde_json::from_str::<SessionSecret>("\"sec\\u0000ret\"").is_err());

    assert!(serde_json::from_str::<IdempotencyKey>("\"\"").is_err());
    assert!(serde_json::from_str::<IdempotencyKey>("\"key\\r\\nbad\"").is_err());

    // validate_session_metadata rejects control characters in values.
    for bad_val in ["line1\nline2", "esc\x1b[31m", "nul\0byte"] {
        let meta = BTreeMap::from([("pane".to_owned(), bad_val.to_owned())]);
        assert!(
            matches!(
                validate_session_metadata(&meta),
                Err(DomainError::InvalidSessionMetadata { .. })
            ),
            "expected control-char metadata value {bad_val:?} to fail"
        );
    }

    // validate_user_message_metadata rejects reserved prefixes and envelope keys.
    for reserved in [
        "agentelegraph.kind",
        "agentelegraph.custom",
        "from_session",
        "to_session",
        "message_id",
        "thread_id",
        "created_at_ms",
    ] {
        let meta = BTreeMap::from([(reserved.to_owned(), "spoof".to_owned())]);
        assert!(
            matches!(
                validate_user_message_metadata(&meta),
                Err(DomainError::InvalidMessageMetadata { .. })
            ),
            "expected reserved metadata key {reserved:?} to fail"
        );
    }
    let ok_meta = BTreeMap::from([("repo".to_owned(), "agentelegraph".to_owned())]);
    assert!(validate_user_message_metadata(&ok_meta).is_ok());
}

#[test]
fn since_id_defaults_to_id_asc_rejects_incompatible_sorts_and_redacts_row_fields() {
    let m1 = MessageId::new(10).unwrap();
    let default_since = Query::messages(MessageFilter {
        since_id: Some(m1),
        ..MessageFilter::default()
    });
    assert_eq!(default_since.effective_sort(), QuerySort::IdAsc);
    assert!(default_since.validate().is_ok());

    let explicit_id_asc = Query {
        sort: Some(QuerySort::IdAsc),
        ..default_since.clone()
    };
    assert!(explicit_id_asc.validate().is_ok());

    for bad_sort in [
        QuerySort::CreatedDesc,
        QuerySort::CreatedAsc,
        QuerySort::AgeDesc,
        QuerySort::SessionIdAsc,
        QuerySort::LastSeenDesc,
    ] {
        let q = Query {
            sort: Some(bad_sort),
            ..default_since.clone()
        };
        assert!(
            matches!(q.validate(), Err(DomainError::InvalidQuerySort { .. })),
            "expected since_id + {bad_sort:?} to fail validation"
        );
    }

    // MessageQueryRow::from_record redacts body, ack_note, idempotency_key, and metadata when !include_body.
    let record = MessageRecord {
        id: m1,
        from_session: sid("alice"),
        to_session: sid("bob"),
        thread_id: Some("t".to_owned()),
        idempotency_key: Some(IdempotencyKey::parse("secret-idem").unwrap()),
        body: "secret body".to_owned(),
        metadata: BTreeMap::from([("tag".to_owned(), "private".to_owned())]),
        status: DeliveryStatus::Delivered { at: ts(2_000) },
        created_at: ts(1_000),
        ack_state: AckState::Accepted,
        ack_updated_at_ms: Some(ts(2_500)),
        ack_note: Some("private ack note".to_owned()),
        require_ack: false,
        ack_timeout_seconds: None,
        ack_deadline_at_ms: None,
        delivery_attempts: 1,
        ack_expired: false,
        unread_alert_at: None,
        unread_alert_sent_at: None,
        ack_expiry_alert_sent_at: None,
        unread_surfaced_at: None,
        unread_resolved_notified_at: None,
        origin_node: None,
        origin_message_id: None,
        envelope_id: None,
    };
    let redacted = MessageQueryRow::from_record(&record, ts(3_000), None, None, false);
    assert_eq!(redacted.body, None);
    assert_eq!(redacted.ack_note, None);
    assert_eq!(redacted.idempotency_key, None);
    assert!(redacted.metadata.is_empty());

    let full = MessageQueryRow::from_record(&record, ts(3_000), None, None, true);
    assert_eq!(full.body.as_deref(), Some("secret body"));
    assert_eq!(full.ack_note.as_deref(), Some("private ack note"));
    assert_eq!(
        full.idempotency_key.as_ref().map(IdempotencyKey::as_str),
        Some("secret-idem")
    );
    assert_eq!(
        full.metadata.get("tag").map(String::as_str),
        Some("private")
    );
}

#[test]
fn query_validate_rejects_nul_bytes_oversized_patterns_and_oversized_facet_arrays() {
    let nul_queries = [
        Query::sessions(SessionSelector {
            session_id: Some("alice\0bob".to_owned()),
            ..SessionSelector::default()
        }),
        Query::sessions(SessionSelector {
            conversation_id: Some("conv\0x".to_owned()),
            ..SessionSelector::default()
        }),
        Query::sessions(SessionSelector {
            workspace: Some("/repo/\0x".to_owned()),
            ..SessionSelector::default()
        }),
        Query::sessions(SessionSelector {
            exclude_sessions: vec!["bad\0peer".to_owned()],
            ..SessionSelector::default()
        }),
        Query::messages(MessageFilter {
            from_session: Some("a\0b".to_owned()),
            ..MessageFilter::default()
        }),
        Query::messages(MessageFilter {
            to_session: Some("a\0b".to_owned()),
            ..MessageFilter::default()
        }),
        Query::messages(MessageFilter {
            peer: Some("a\0b".to_owned()),
            ..MessageFilter::default()
        }),
        Query::messages(MessageFilter {
            thread_id: Some("t\0x".to_owned()),
            ..MessageFilter::default()
        }),
    ];
    for q in nul_queries {
        assert!(
            matches!(q.validate(), Err(DomainError::InvalidQueryFilter { .. })),
            "expected NUL rejection for {q:?}"
        );
    }

    let oversized = "a".repeat(MAX_QUERY_PATTERN_BYTES + 1);
    let exact_max = "a".repeat(MAX_QUERY_PATTERN_BYTES);
    assert!(
        Query::messages(MessageFilter {
            peer: Some(exact_max),
            ..MessageFilter::default()
        })
        .validate()
        .is_ok()
    );
    assert!(matches!(
        Query::messages(MessageFilter {
            peer: Some(oversized.clone()),
            ..MessageFilter::default()
        })
        .validate(),
        Err(DomainError::InvalidQueryFilter {
            field: "messages.peer",
            ..
        })
    ));
    assert!(matches!(
        Query::sessions(SessionSelector {
            workspace: Some(oversized),
            ..SessionSelector::default()
        })
        .validate(),
        Err(DomainError::InvalidQueryFilter {
            field: "sessions.workspace",
            ..
        })
    ));

    let too_many_exclusions: Vec<String> = (0..=MAX_QUERY_FACET_ITEMS)
        .map(|i| format!("peer-{i}"))
        .collect();
    assert!(matches!(
        Query::sessions(SessionSelector {
            exclude_sessions: too_many_exclusions,
            ..SessionSelector::default()
        })
        .validate(),
        Err(DomainError::InvalidQueryFilter {
            field: "sessions.exclude_sessions",
            ..
        })
    ));

    let too_many_states = vec![DeliveryState::Pending; MAX_QUERY_FACET_ITEMS + 1];
    assert!(matches!(
        Query::messages(MessageFilter {
            state: too_many_states,
            ..MessageFilter::default()
        })
        .validate(),
        Err(DomainError::InvalidQueryFilter {
            field: "messages.state",
            ..
        })
    ));
}

#[test]
fn partition_aware_query_dtos_and_remote_party_classifiers_preserve_backward_compat() {
    // 1. Remote `queued_for_peer` PendingOutboundSummary omits `recipient_status` and serializes `delivery_state`.
    let queued = PendingOutboundSummary {
        message_id: MessageId::new(42).unwrap(),
        to_session: sid("agnes@laptop-2"),
        thread_id: Some("sync".to_owned()),
        delivery_state: DeliveryState::QueuedForPeer,
        age_seconds: 120,
        recipient_status: None,
        unread_alert_in_seconds: Some(180),
    };
    let queued_json = serde_json::to_value(&queued).unwrap();
    assert_eq!(queued_json["delivery_state"], "queued_for_peer");
    assert!(queued_json.get("recipient_status").is_none());
    assert_eq!(
        serde_json::from_value::<PendingOutboundSummary>(queued_json).unwrap(),
        queued
    );

    // 2. Local `pending` PendingOutboundSummary omits `delivery_state` on the wire to preserve
    //    O(metadata) single-host wire compatibility, and legacy JSON defaults cleanly to `pending`.
    let local_pending = PendingOutboundSummary {
        message_id: MessageId::new(7).unwrap(),
        to_session: sid("peer-a"),
        thread_id: None,
        delivery_state: DeliveryState::Pending,
        age_seconds: 15,
        recipient_status: Some(RecipientStatus::Idle),
        unread_alert_in_seconds: None,
    };
    let local_pending_json = serde_json::to_value(&local_pending).unwrap();
    assert!(local_pending_json.get("delivery_state").is_none());
    let legacy_pending: PendingOutboundSummary = serde_json::from_value(serde_json::json!({
        "message_id": 7,
        "to_session": "peer-a",
        "age_seconds": 15,
        "recipient_status": "idle"
    }))
    .unwrap();
    assert_eq!(legacy_pending, local_pending);
    assert_eq!(legacy_pending.delivery_state, DeliveryState::Pending);
    assert_eq!(legacy_pending.recipient_status, Some(RecipientStatus::Idle));

    // 3. ThreadSummaryRow round-trips `queued_for_peer_count` and defaults missing field to 0.
    let legacy_thread: ThreadSummaryRow = serde_json::from_value(serde_json::json!({
        "thread_id": "deploy",
        "participants": ["hank", "agnes@laptop-2"],
        "message_count": 2,
        "pending_count": 1,
        "delivered_count": 1,
        "revoked_count": 0,
        "ack_expired_count": 0,
        "latest_message_id": 10,
        "latest_from_session": "hank",
        "latest_to_session": "agnes@laptop-2",
        "latest_state": "pending",
        "latest_ack_state": "unacked",
        "first_activity_at": 1000,
        "last_activity_at": 2000,
        "idle_seconds": 5
    }))
    .unwrap();
    assert_eq!(legacy_thread.queued_for_peer_count, 0);

    // 4. Remote recipient/sender classifiers omit local status for remote targets without
    //    misclassifying registered legacy `@` sessions or unregistered bare local senders.
    assert!(is_remote_recipient_session(
        &sid("agnes@laptop-2"),
        DeliveryState::QueuedForPeer,
        false,
    ));
    assert!(is_remote_recipient_session(
        &sid("agnes@laptop-2"),
        DeliveryState::Pending,
        false,
    ));
    assert!(!is_remote_recipient_session(
        &sid("legacy@host"),
        DeliveryState::Pending,
        true,
    ));
    assert!(!is_remote_recipient_session(
        &sid("bob"),
        DeliveryState::Pending,
        false,
    ));

    assert!(is_remote_sender_session(&sid("hank@laptop-1"), true, false));
    assert!(!is_remote_sender_session(&sid("legacy@host"), false, false));
    assert!(!is_remote_sender_session(&sid("hank"), true, false));
    assert!(!is_remote_sender_session(&sid("legacy@host"), true, true));
}
