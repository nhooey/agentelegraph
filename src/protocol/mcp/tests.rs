#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use serde_json::{Value, json};

use crate::core::{
    AckState, CallerAwareness, CommandEnvelope, DisplayFormat, DomainError, PendingOutboundSummary,
    Query, QueryResponse, QuerySort, QueryView, SummaryBucket, SummaryGroupBy,
};

use super::*;

fn shipped_display_format() -> DisplayFormat {
    crate::config::load_shipped_defaults()
        .unwrap()
        .config
        .display
}

#[test]
fn tool_schemas_are_flat_draft_2020_12_without_defs_or_polymorphic_refs() {
    let tools = tool_definitions(&shipped_display_format());
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    assert_eq!(
        names,
        ["register", "query", "send", "revoke", "wait", "ack"]
    );

    for tool in &tools {
        let schema = tool.schema_as_json_value();
        assert_eq!(
            schema.get("$schema").and_then(Value::as_str),
            Some("https://json-schema.org/draft/2020-12/schema"),
            "tool {} must preserve Draft 2020-12 $schema",
            tool.name
        );
        assert_eq!(
            schema.get("type").and_then(Value::as_str),
            Some("object"),
            "tool {} root schema must be type: object",
            tool.name
        );

        let serialized_schema = serde_json::to_string(&schema).unwrap();
        for forbidden in [
            "$defs",
            "oneOf",
            "anyOf",
            "$ref",
            "\"default\"",
            "\"format\"",
            "\"minimum\"",
            "\"title\"",
            "\"additionalProperties\":false",
        ] {
            assert!(
                !serialized_schema.contains(forbidden),
                "tool {} schema unexpectedly contains {forbidden}: {serialized_schema}",
                tool.name
            );
        }
    }

    let register = tools.iter().find(|t| t.name == "register").unwrap();
    assert_eq!(
        register.input_schema.get("required"),
        Some(&json!(["vendor", "workspace"]))
    );
    assert_eq!(
        register.input_schema["properties"]["conversation_id"],
        json!({ "type": "string" })
    );
    assert_eq!(
        register.input_schema["properties"]["metadata"],
        json!({
            "additionalProperties": { "type": "string" },
            "type": "object",
        })
    );
    assert_eq!(
        register.input_schema["properties"]["mode"],
        json!({
            "description": "listen|on-demand|send-only",
            "type": "string",
        })
    );
    assert_eq!(
        register.input_schema["properties"]["include_recent_messages"],
        json!({ "type": "integer" })
    );

    let query = tools.iter().find(|t| t.name == "query").unwrap();
    assert!(query.input_schema.get("required").is_none());
    for field in [
        "view",
        "session_id",
        "conversation_id",
        "vendor",
        "workspace",
        "mode",
        "status",
        "exclude_self",
        "exclude_sessions",
        "ttl_seconds",
        "last_seen_within_seconds",
        "from_session",
        "to_session",
        "peer",
        "thread_id",
        "since_id",
        "state",
        "sender_status",
        "recipient_status",
        "ack_state",
        "ack_expired",
        "min_age_seconds",
        "max_age_seconds",
        "created_after_ms",
        "created_before_ms",
        "delivered_after_ms",
        "delivered_before_ms",
        "group_by",
        "sort",
        "limit",
        "include_body",
        "caller_session",
        "session_secret",
    ] {
        assert!(
            query.input_schema["properties"].get(field).is_some(),
            "query missing {field}"
        );
    }
    assert_eq!(
        query.input_schema["properties"]["state"],
        json!({
            "description": "pending|delivered|revoked",
            "items": { "type": "string" },
            "type": "array",
        })
    );

    let send = tools.iter().find(|t| t.name == "send").unwrap();
    assert_eq!(send.input_schema.get("required"), Some(&json!(["body"])));
    assert_eq!(
        send.input_schema["properties"]["metadata"],
        json!({
            "additionalProperties": { "type": "string" },
            "type": "object",
        })
    );
    assert_eq!(
        send.input_schema["properties"]["wait_reply_seconds"],
        json!({ "type": "integer" })
    );
    assert_eq!(
        send.input_schema["properties"]["idempotency_key"],
        json!({ "type": "string" })
    );
    assert_eq!(
        send.input_schema["properties"]["require_ack"],
        json!({ "type": "boolean" })
    );
    assert_eq!(
        send.input_schema["properties"]["ack_timeout_seconds"],
        json!({ "type": "integer" })
    );
    assert_eq!(
        send.input_schema["properties"]["notify_if_unread_after_seconds"],
        json!({
            "description": "Unread alert secs (0=off)",
            "type": "integer",
        })
    );
    assert!(
        send.input_schema["properties"]["to_filter"]
            .get("required")
            .is_none(),
        "send.to_filter must not mark optional Vec facets required"
    );
    for field in [
        "session_id",
        "conversation_id",
        "vendor",
        "workspace",
        "mode",
        "status",
        "exclude_self",
        "exclude_sessions",
        "ttl_seconds",
    ] {
        assert!(
            send.input_schema["properties"]["to_filter"]["properties"]
                .get(field)
                .is_some(),
            "send.to_filter missing {field}"
        );
    }

    let revoke = tools.iter().find(|t| t.name == "revoke").unwrap();
    assert_eq!(
        revoke.input_schema.get("required"),
        Some(&json!(["message_id"]))
    );

    let wait = tools.iter().find(|t| t.name == "wait").unwrap();
    assert!(wait.input_schema.get("required").is_none());
    assert_eq!(
        wait.input_schema["properties"]["mode"],
        json!({ "type": "string" })
    );

    let ack = tools.iter().find(|t| t.name == "ack").unwrap();
    assert_eq!(
        ack.input_schema.get("required"),
        Some(&json!(["message_id", "status"]))
    );
    assert_eq!(
        ack.input_schema["properties"]["status"],
        json!({
            "description": "accepted|started|finished|failed",
            "type": "string",
        })
    );
    assert_eq!(
        ack.input_schema["properties"]["note"],
        json!({ "type": "string" })
    );
}

#[test]
fn params_deserialize_wire_compatible_with_valid_null_omitted_and_invalid_modes() {
    let reg_omitted: RegisterParams = serde_json::from_value(json!({
        "vendor": "antigravity",
        "workspace": "agentelegraph",
    }))
    .unwrap();
    assert_eq!(reg_omitted.mode, None);
    assert_eq!(reg_omitted.session_id, None);
    assert_eq!(reg_omitted.conversation_id, None);
    assert!(reg_omitted.metadata.is_empty());
    assert_eq!(reg_omitted.supports_claude_channel, None);
    assert_eq!(reg_omitted.session_secret, None);
    assert_eq!(reg_omitted.include_recent_messages, None);

    let reg_with_meta: RegisterParams = serde_json::from_value(json!({
        "vendor": "antigravity",
        "workspace": "agentelegraph",
        "conversation_id": "conv-abc-123",
        "metadata": { "pane": "pane-1", "transcript": "/tmp/t.jsonl" },
    }))
    .unwrap();
    assert_eq!(
        reg_with_meta.conversation_id.as_deref(),
        Some("conv-abc-123")
    );
    assert_eq!(
        reg_with_meta.metadata,
        BTreeMap::from([
            ("pane".to_owned(), "pane-1".to_owned()),
            ("transcript".to_owned(), "/tmp/t.jsonl".to_owned()),
        ])
    );

    let reg_recent: RegisterParams = serde_json::from_value(json!({
        "vendor": "codex",
        "workspace": "agentelegraph",
        "include_recent_messages": 15,
    }))
    .unwrap();
    assert_eq!(reg_recent.include_recent_messages, Some(15));

    let reg_null: RegisterParams = serde_json::from_value(json!({
        "vendor": "antigravity",
        "workspace": "agentelegraph",
        "conversation_id": null,
        "metadata": null,
        "mode": null,
        "supports_claude_channel": null,
        "session_secret": null,
    }))
    .unwrap();
    assert_eq!(reg_null.conversation_id, None);
    assert!(reg_null.metadata.is_empty());
    assert_eq!(reg_null.mode, None);

    for (raw, expected) in [
        ("listen", RegisterMode::Listen),
        ("on-demand", RegisterMode::OnDemand),
        ("send-only", RegisterMode::SendOnly),
    ] {
        let parsed_reg: RegisterParams = serde_json::from_value(json!({
            "vendor": "codex",
            "workspace": "agentelegraph",
            "mode": raw,
        }))
        .unwrap();
        assert_eq!(parsed_reg.mode, Some(expected));

        let parsed_wait: WaitForMessageParams = serde_json::from_value(json!({
            "mode": raw,
        }))
        .unwrap();
        assert_eq!(parsed_wait.mode, Some(expected));
    }

    assert!(
        serde_json::from_value::<RegisterParams>(json!({
            "vendor": "antigravity",
            "workspace": "agentelegraph",
            "mode": "invalid-mode",
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<WaitForMessageParams>(json!({
            "mode": "invalid-mode",
        }))
        .is_err()
    );

    let wait_empty: WaitForMessageParams = serde_json::from_value(json!({})).unwrap();
    assert_eq!(wait_empty.mode, None);
    assert_eq!(wait_empty.timeout_seconds, None);

    let wait_null: WaitForMessageParams = serde_json::from_value(json!({
        "session_id": null,
        "timeout_seconds": null,
        "session_secret": null,
        "vendor": null,
        "workspace": null,
        "description": null,
        "mode": null,
    }))
    .unwrap();
    assert_eq!(wait_null.mode, None);

    let send_min: SendMessageParams = serde_json::from_value(json!({
        "to_session": "peer",
        "body": "hello",
    }))
    .unwrap();
    assert!(send_min.metadata.is_empty());
    assert_eq!(send_min.from_session, None);
    assert_eq!(send_min.wait_reply_seconds, None);
    assert_eq!(send_min.notify_if_unread_after_seconds, None);

    let send_wait_reply: SendMessageParams = serde_json::from_value(json!({
        "to_session": "peer",
        "body": "question?",
        "wait_reply_seconds": 15,
        "idempotency_key": "req-42",
        "require_ack": true,
        "ack_timeout_seconds": 30,
        "notify_if_unread_after_seconds": 120,
    }))
    .unwrap();
    assert_eq!(send_wait_reply.wait_reply_seconds, Some(15));
    assert_eq!(send_wait_reply.idempotency_key.as_deref(), Some("req-42"));
    assert_eq!(send_wait_reply.require_ack, Some(true));
    assert_eq!(send_wait_reply.ack_timeout_seconds, Some(30));
    assert_eq!(send_wait_reply.notify_if_unread_after_seconds, Some(120));

    let send_alert_off: SendMessageParams = serde_json::from_value(json!({
        "to_session": "peer",
        "body": "fire and forget",
        "notify_if_unread_after_seconds": 0,
    }))
    .unwrap();
    assert_eq!(send_alert_off.notify_if_unread_after_seconds, Some(0));

    let send_null_lease: SendMessageParams = serde_json::from_value(json!({
        "to_session": "peer",
        "body": "hello",
        "require_ack": null,
        "ack_timeout_seconds": null,
        "notify_if_unread_after_seconds": null,
    }))
    .unwrap();
    assert_eq!(send_null_lease.require_ack, None);
    assert_eq!(send_null_lease.ack_timeout_seconds, None);
    assert_eq!(send_null_lease.notify_if_unread_after_seconds, None);

    let revoke_min: RevokeMessageParams = serde_json::from_value(json!({
        "message_id": 42,
    }))
    .unwrap();
    assert_eq!(revoke_min.message_id, 42);
    assert_eq!(revoke_min.from_session, None);

    let ack_min: AckMessageParams = serde_json::from_value(json!({
        "message_id": 17,
        "status": "accepted",
    }))
    .unwrap();
    assert_eq!(ack_min.message_id, 17);
    assert_eq!(ack_min.status, AckStatus::Accepted);
    assert_eq!(ack_min.note, None);
    assert_eq!(ack_min.session_id, None);
    assert_eq!(ack_min.session_secret, None);

    let ack_full: AckMessageParams = serde_json::from_value(json!({
        "message_id": 18,
        "status": "failed",
        "note": "compile failed",
        "session_id": "agnes",
        "session_secret": "sec-agnes",
    }))
    .unwrap();
    assert_eq!(ack_full.status, AckStatus::Failed);
    assert_eq!(ack_full.note.as_deref(), Some("compile failed"));
    assert!(
        serde_json::from_value::<AckMessageParams>(json!({
            "message_id": 18,
            "status": "unacked",
        }))
        .is_err()
    );
}

#[test]
fn query_params_wire_deserialization_covers_all_views_filters_and_errors() {
    // Default empty object produces Query::default() (sessions view, include_body=true).
    let empty: QueryParams = serde_json::from_value(json!({})).unwrap();
    assert_eq!(empty.try_into_query().unwrap(), Query::default());

    // Null optional and array fields deserialize cleanly.
    let nulls: QueryParams = serde_json::from_value(json!({
        "view": null,
        "vendor": null,
        "mode": null,
        "status": null,
        "state": null,
        "ack_state": null,
        "limit": null,
        "include_body": null,
    }))
    .unwrap();
    assert_eq!(nulls.try_into_query().unwrap(), Query::default());

    // Sessions view with globs, facets, ttl_seconds, and sort.
    let sessions_params: QueryParams = serde_json::from_value(json!({
        "view": "sessions",
        "session_id": "worker-*",
        "conversation_id": "conv-*",
        "vendor": ["codex", "claude-code"],
        "workspace": "*/agentelegraph",
        "mode": ["listen", "on-demand"],
        "status": ["listening", "stale"],
        "exclude_self": true,
        "exclude_sessions": ["worker-0"],
        "ttl_seconds": 120,
        "last_seen_within_seconds": 60,
        "sort": "last_seen_desc",
        "limit": 25,
    }))
    .unwrap();
    let sessions_query = sessions_params.try_into_query().unwrap();
    assert_eq!(sessions_query.view, QueryView::Sessions);
    assert_eq!(sessions_query.sort, Some(QuerySort::LastSeenDesc));
    assert_eq!(sessions_query.limit, Some(25));
    assert!(sessions_query.messages.is_none());
    let sel = sessions_query.sessions.unwrap();
    assert_eq!(sel.session_id.as_deref(), Some("worker-*"));
    assert_eq!(sel.conversation_id.as_deref(), Some("conv-*"));

    // Conversation ID alone constructs a SessionSelector; whitespace collapses to None.
    let conv_only: QueryParams = serde_json::from_value(json!({
        "conversation_id": "  conv-exact  ",
    }))
    .unwrap();
    assert_eq!(
        conv_only
            .try_into_query()
            .unwrap()
            .sessions
            .unwrap()
            .conversation_id
            .as_deref(),
        Some("conv-exact")
    );
    let conv_blank: QueryParams = serde_json::from_value(json!({
        "conversation_id": "   ",
    }))
    .unwrap();
    assert_eq!(conv_blank.try_into_query().unwrap().sessions, None);
    assert_eq!(sel.vendor.len(), 2);
    assert_eq!(sel.workspace.as_deref(), Some("*/agentelegraph"));
    assert_eq!(sel.mode, vec![RegisterMode::Listen, RegisterMode::OnDemand]);
    assert_eq!(
        sel.status,
        vec![RecipientStatus::Listening, RecipientStatus::Stale]
    );
    assert_eq!(sel.exclude_self, Some(true));
    assert_eq!(sel.exclude_sessions, vec!["worker-0"]);
    assert_eq!(sel.ttl_seconds, Some(120));
    assert_eq!(sel.last_seen_within_seconds, Some(60));

    // Messages view with globs, delivery/ack facets, time/age bounds, and include_body=false.
    let messages_params: QueryParams = serde_json::from_value(json!({
        "view": "messages",
        "from_session": "coord*",
        "to_session": "worker-*",
        "thread_id": "plan-*",
        "state": ["pending", "delivered"],
        "sender_status": ["listening"],
        "recipient_status": ["idle", "stale"],
        "ack_state": ["unacked", "started"],
        "ack_expired": true,
        "min_age_seconds": 10,
        "max_age_seconds": 300,
        "created_after_ms": 1_000,
        "created_before_ms": 5_000,
        "delivered_after_ms": 2_000,
        "delivered_before_ms": 4_000,
        "ttl_seconds": 90,
        "sort": "age_desc",
        "limit": 50,
        "include_body": false,
    }))
    .unwrap();
    let messages_query = messages_params.try_into_query().unwrap();
    assert_eq!(messages_query.view, QueryView::Messages);
    assert!(!messages_query.include_body);
    assert!(!messages_query.effective_include_body());
    assert_eq!(messages_query.sort, Some(QuerySort::AgeDesc));
    assert_eq!(messages_query.limit, Some(50));
    assert_eq!(
        messages_query.sessions.as_ref().and_then(|s| s.ttl_seconds),
        Some(90)
    );
    let msg_filter = messages_query.messages.unwrap();
    assert_eq!(msg_filter.from_session.as_deref(), Some("coord*"));
    assert_eq!(msg_filter.to_session.as_deref(), Some("worker-*"));
    assert_eq!(msg_filter.thread_id.as_deref(), Some("plan-*"));
    assert_eq!(
        msg_filter.state,
        vec![DeliveryState::Pending, DeliveryState::Delivered]
    );
    assert_eq!(msg_filter.sender_status, vec![RecipientStatus::Listening]);
    assert_eq!(
        msg_filter.recipient_status,
        vec![RecipientStatus::Idle, RecipientStatus::Stale]
    );
    assert_eq!(
        msg_filter.ack_state,
        vec![AckState::Unacked, AckState::Started]
    );
    assert_eq!(msg_filter.ack_expired, Some(true));
    assert_eq!(msg_filter.min_age_seconds, Some(10));
    assert_eq!(msg_filter.max_age_seconds, Some(300));
    assert_eq!(
        msg_filter.created_after_ms,
        Some(TimestampMs::new(1_000).unwrap())
    );
    assert_eq!(
        msg_filter.created_before_ms,
        Some(TimestampMs::new(5_000).unwrap())
    );

    // Threads view.
    let threads_params: QueryParams = serde_json::from_value(json!({
        "view": "threads",
        "thread_id": "plan-04",
        "sort": "last_seen_desc",
    }))
    .unwrap();
    let threads_query = threads_params.try_into_query().unwrap();
    assert_eq!(threads_query.view, QueryView::Threads);
    assert_eq!(
        threads_query
            .messages
            .as_ref()
            .and_then(|m| m.thread_id.as_deref()),
        Some("plan-04")
    );

    // Summary view across all group_by variants.
    for (raw, expected) in [
        ("unread_by_sender", SummaryGroupBy::UnreadBySender),
        ("unread_by_recipient", SummaryGroupBy::UnreadByRecipient),
        ("counts_by_state", SummaryGroupBy::CountsByState),
        ("counts_by_vendor", SummaryGroupBy::CountsByVendor),
    ] {
        let summary_params: QueryParams = serde_json::from_value(json!({
            "view": "summary",
            "group_by": raw,
        }))
        .unwrap();
        let summary_query = summary_params.try_into_query().unwrap();
        assert_eq!(summary_query.view, QueryView::Summary);
        assert_eq!(summary_query.group_by, Some(expected));
    }

    // Typed validation errors on invalid enum strings and malformed bounds.
    assert!(matches!(
        serde_json::from_value::<QueryParams>(json!({ "view": "bogus" }))
            .unwrap()
            .try_into_query(),
        Err(QueryParamsError::InvalidView { .. })
    ));
    assert!(matches!(
        serde_json::from_value::<QueryParams>(json!({ "status": ["offline"] }))
            .unwrap()
            .try_into_query(),
        Err(QueryParamsError::Domain(
            DomainError::InvalidRecipientStatus { .. }
        ))
    ));
    assert!(matches!(
        serde_json::from_value::<QueryParams>(json!({
            "view": "summary",
            "group_by": "by_moon_phase"
        }))
        .unwrap()
        .try_into_query(),
        Err(QueryParamsError::InvalidGroupBy { .. })
    ));
    assert!(matches!(
        serde_json::from_value::<QueryParams>(json!({ "sort": "random" }))
            .unwrap()
            .try_into_query(),
        Err(QueryParamsError::InvalidSort { .. })
    ));
    assert!(matches!(
        serde_json::from_value::<QueryParams>(json!({ "state": ["queued"] }))
            .unwrap()
            .try_into_query(),
        Err(QueryParamsError::Domain(
            DomainError::InvalidDeliveryState { .. }
        ))
    ));
    assert!(matches!(
        serde_json::from_value::<QueryParams>(json!({ "ack_state": ["done"] }))
            .unwrap()
            .try_into_query(),
        Err(QueryParamsError::Domain(
            DomainError::InvalidAckState { .. }
        ))
    ));
    assert!(matches!(
        serde_json::from_value::<QueryParams>(json!({ "mode": ["passive"] }))
            .unwrap()
            .try_into_query(),
        Err(QueryParamsError::Domain(
            DomainError::InvalidRegisterMode { .. }
        ))
    ));
    assert!(matches!(
        serde_json::from_value::<QueryParams>(json!({
            "view": "messages",
            "min_age_seconds": 60,
            "max_age_seconds": 30,
        }))
        .unwrap()
        .try_into_query(),
        Err(QueryParamsError::Domain(
            DomainError::InvalidQueryAgeBounds { .. }
        ))
    ));
    assert!(matches!(
        serde_json::from_value::<QueryParams>(json!({
            "view": "messages",
            "created_after_ms": -5,
        }))
        .unwrap()
        .try_into_query(),
        Err(QueryParamsError::Domain(
            DomainError::InvalidTimestamp { .. }
        ))
    ));
    assert!(matches!(
        serde_json::from_value::<QueryParams>(json!({
            "view": "sessions",
            "group_by": "counts_by_state",
        }))
        .unwrap()
        .try_into_query(),
        Err(QueryParamsError::Domain(
            DomainError::InvalidQueryGroupBy { .. }
        ))
    ));
    assert!(matches!(
        serde_json::from_value::<QueryParams>(json!({ "limit": 0 }))
            .unwrap()
            .try_into_query(),
        Err(QueryParamsError::Domain(
            DomainError::InvalidQueryLimit { .. }
        ))
    ));
}

#[test]
fn command_envelope_flattens_query_response_and_omits_empty_awareness() {
    let bare = CommandEnvelope::with_awareness(
        QueryResponse::Summary(vec![SummaryBucket {
            key: "pending".to_owned(),
            count: 2,
        }]),
        Some(CallerAwareness::default()),
    );
    let bare_json = serde_json::to_value(&bare).unwrap();
    assert_eq!(bare_json["view"], "summary");
    assert_eq!(
        bare_json["items"],
        json!([{ "key": "pending", "count": 2 }])
    );
    assert!(bare_json.get("caller_awareness").is_none());

    let with_awareness = CommandEnvelope::with_awareness(
        QueryResponse::Sessions(Vec::new()),
        Some(CallerAwareness {
            pending_outbound: vec![PendingOutboundSummary {
                message_id: MessageId::new(7).unwrap(),
                to_session: SessionId::parse("peer-b").unwrap(),
                thread_id: Some("plan-04".to_owned()),
                delivery_state: crate::core::DeliveryState::Pending,
                age_seconds: 12,
                recipient_status: Some(RecipientStatus::Idle),
                unread_alert_in_seconds: None,
            }],
            pending_outbound_total: 1,
            pending_outbound_aged_total: None,
            pending_inbound_count: 3,
            resolved_outbound: Vec::new(),
        }),
    );
    let aware_json = serde_json::to_value(&with_awareness).unwrap();
    assert_eq!(aware_json["view"], "sessions");
    assert_eq!(aware_json["items"], json!([]));
    assert_eq!(aware_json["caller_awareness"]["pending_outbound_total"], 1);
    assert_eq!(aware_json["caller_awareness"]["pending_inbound_count"], 3);
}

#[test]
fn serialized_tool_catalog_stays_within_compact_byte_caps() {
    let tools = tool_definitions(&shipped_display_format());
    let sizes: BTreeMap<&str, usize> = tools
        .iter()
        .map(|tool| {
            (
                tool.name.as_ref(),
                serde_json::to_string(tool).unwrap().len(),
            )
        })
        .collect();
    let total: usize = sizes.values().sum();
    let serialized_catalog = serde_json::to_string(&tools).unwrap().len();

    assert!(
        sizes["register"] <= 715,
        "register={} all={sizes:?} total={total}",
        sizes["register"]
    );
    assert!(
        sizes["query"] <= 1_600,
        "query={} all={sizes:?} total={total}",
        sizes["query"]
    );
    assert!(
        sizes["send"] <= 1_280,
        "send={} all={sizes:?} total={total}",
        sizes["send"]
    );
    assert!(
        sizes["revoke"] <= 360,
        "revoke={} all={sizes:?} total={total}",
        sizes["revoke"]
    );
    assert!(
        sizes["wait"] <= 540,
        "wait={} all={sizes:?} total={total}",
        sizes["wait"]
    );
    assert!(
        sizes["ack"] <= 480,
        "ack={} all={sizes:?} total={total}",
        sizes["ack"]
    );
    // Baseline was 4,438 B before exposing the 9 missing QueryParams fields (+394 B = 4,832 B).
    assert!(
        total <= 4_900 && serialized_catalog <= 4_900,
        "catalog must stay <= 4900B: serialized_catalog={serialized_catalog} total={total} all={sizes:?}"
    );
}

#[test]
fn tool_catalog_matches_golden_json_snapshot() {
    let tools = tool_definitions(&shipped_display_format());
    insta::with_settings!({ sort_maps => true, snapshot_path => "../snapshots" }, {
        insta::assert_json_snapshot!("mcp_tool_catalog", tools);
    });
}

#[test]
fn tool_descriptions_reflect_custom_display_prefixes_and_quoted_summaries() {
    let display = DisplayFormat {
        register_prefix: "REG >".to_owned(),
        inbound_prefix: "IN <".to_owned(),
        outbound_prefix: "OUT >".to_owned(),
        sessions_prefix: "LIST >".to_owned(),
        ..shipped_display_format()
    };
    let tools = tool_definitions(&display);
    let by_name: BTreeMap<&str, &str> = tools
        .iter()
        .map(|t| (t.name.as_ref(), t.description.as_deref().unwrap()))
        .collect();

    assert!(by_name["register"].contains(
        "REG > agentelegraph: Registering \"<session_id>\" (mode=\"<mode>\", vendor=\"<vendor>\")"
    ));
    assert!(by_name["query"].contains("LIST > agentelegraph: Querying \"<view>\""));
    assert!(
        by_name["send"]
            .contains("OUT > agentelegraph: Sending to \"<to_session>\" (thread=\"<thread_id>\")")
    );
    assert!(by_name["revoke"].contains("agentelegraph: Revoking message \"<message_id>\""));
    assert!(by_name["wait"].contains("REG > agentelegraph: Listening as \"<session_id>\""));
    assert!(by_name["wait"].contains("IN < agentelegraph: Checking inbox for \"<session_id>\""));
    assert!(
        by_name["ack"]
            .contains("agentelegraph: Acknowledging message \"<message_id>\" (\"<status>\")")
    );
}

#[test]
fn query_params_routes_status_by_view_and_maps_peer_and_since_id() {
    // On messages view, `status` routes to `messages.recipient_status` and does not create a SessionSelector.
    let msg_params: QueryParams = serde_json::from_value(json!({
        "view": "messages",
        "status": ["idle", "stale"],
        "peer": "agnes",
        "since_id": 42,
        "include_body": false,
    }))
    .unwrap();
    let msg_query = msg_params.try_into_query().unwrap();
    assert!(msg_query.sessions.is_none());
    let mf = msg_query.messages.unwrap();
    assert_eq!(
        mf.recipient_status,
        vec![RecipientStatus::Idle, RecipientStatus::Stale]
    );
    assert_eq!(mf.peer.as_deref(), Some("agnes"));
    assert_eq!(mf.since_id, Some(MessageId::new(42).unwrap()));

    // On threads view, `status` merges cleanly with explicit `recipient_status` without duplicates.
    let thread_params: QueryParams = serde_json::from_value(json!({
        "view": "threads",
        "status": ["idle", "stale"],
        "recipient_status": ["stale", "listening"],
    }))
    .unwrap();
    let thread_query = thread_params.try_into_query().unwrap();
    assert!(thread_query.sessions.is_none());
    assert_eq!(
        thread_query.messages.unwrap().recipient_status,
        vec![
            RecipientStatus::Stale,
            RecipientStatus::Listening,
            RecipientStatus::Idle
        ]
    );

    // On summary(counts_by_vendor), `status` targets sessions; on summary(counts_by_state), it targets recipient_status.
    let vendor_summary: QueryParams = serde_json::from_value(json!({
        "view": "summary",
        "group_by": "counts_by_vendor",
        "status": ["listening"],
    }))
    .unwrap();
    let vendor_query = vendor_summary.try_into_query().unwrap();
    assert_eq!(
        vendor_query.sessions.unwrap().status,
        vec![RecipientStatus::Listening]
    );
    assert!(vendor_query.messages.is_none());

    let state_summary: QueryParams = serde_json::from_value(json!({
        "view": "summary",
        "group_by": "counts_by_state",
        "status": ["stale"],
    }))
    .unwrap();
    let state_query = state_summary.try_into_query().unwrap();
    assert!(state_query.sessions.is_none());
    assert_eq!(
        state_query.messages.unwrap().recipient_status,
        vec![RecipientStatus::Stale]
    );
}

#[test]
fn mcp_wire_dtos_redact_session_secret_in_debug_output() {
    let secret = "super-secret-token-xyz-999";
    let now = TimestampMs::new(1_700_000_000_000).unwrap();
    let session = SessionRecord {
        session_id: SessionId::parse("hank").unwrap(),
        vendor: crate::core::ClientVendor::parse("codex").unwrap(),
        workspace: "/repo".to_owned(),
        description: None,
        conversation_id: None,
        metadata: BTreeMap::new(),
        supports_claude_channel: false,
        mode: RegisterMode::Listen,
        registered_at: now,
        last_seen_at: now,
        exited_at: None,
        session_epoch: 1,
    };

    let outputs = [
        format!(
            "{:?}",
            RegisterParams {
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                session_secret: Some(secret.to_owned()),
                ..RegisterParams::default()
            }
        ),
        format!(
            "{:?}",
            RegisterResponse {
                session,
                session_secret: secret.to_owned(),
                created: true,
                mode: RegisterMode::Listen,
                echo_rendered: false,
                rendered: None,
                echo_inbound_rendered: false,
                unread_count: 0,
                active_peers: Vec::new(),
                duration_ms: None,
                recent_messages: None,
            }
        ),
        format!(
            "{:?}",
            SendMessageParams {
                body: "hi".to_owned(),
                session_secret: Some(secret.to_owned()),
                ..SendMessageParams::default()
            }
        ),
        format!(
            "{:?}",
            RevokeMessageParams {
                message_id: 1,
                from_session: Some("hank".to_owned()),
                session_secret: Some(secret.to_owned()),
            }
        ),
        format!(
            "{:?}",
            AckMessageParams {
                message_id: 1,
                status: AckStatus::Accepted,
                note: None,
                session_id: Some("hank".to_owned()),
                session_secret: Some(secret.to_owned()),
            }
        ),
        format!(
            "{:?}",
            WaitForMessageParams {
                session_secret: Some(secret.to_owned()),
                ..WaitForMessageParams::default()
            }
        ),
        format!(
            "{:?}",
            WaitForMessageResponse {
                messages: Vec::new(),
                timed_out: true,
                cancelled: false,
                broker_restarting: false,
                echo_rendered: false,
                rendered: None,
                session_secret: Some(secret.to_owned()),
            }
        ),
        format!(
            "{:?}",
            QueryParams {
                session_secret: Some(secret.to_owned()),
                ..QueryParams::default()
            }
        ),
    ];

    for rendered in outputs {
        assert!(
            !rendered.contains(secret),
            "Debug output leaked session_secret: {rendered}"
        );
        assert!(
            rendered.contains("<redacted>"),
            "Debug output should mark secret redacted: {rendered}"
        );
    }
}
