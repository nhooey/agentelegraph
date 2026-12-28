#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;

use insta::assert_snapshot;
use serde_json::json;

use crate::config::load_shipped_defaults;
use crate::core::harness::Harness;
use crate::core::model::{
    ALERT_KIND_UNREAD_TIMEOUT, ALERT_META_KIND_KEY, ALERT_META_ORIGINAL_MESSAGE_ID_KEY,
    ALERT_META_ORIGINAL_TO_SESSION_KEY, AckState, BROKER_SYSTEM_SESSION_ID, DeliveryState,
    DeliveryStatus, MessageId, PeerSummary, SessionId, TimestampMs, UnreadTimeoutAlertMeta,
};
use crate::util::ansi::strip_ansi;

use super::format::normalized_body_lines;
use super::wrap::{
    display_width_str, strip_ansi_and_backticks_width, visible_width_ansi, wrap_ansi_line_to_width,
};
use super::*;

fn shipped_display_format() -> DisplayFormat {
    load_shipped_defaults().unwrap().config.display
}

fn sample_message(id: i64, from: &str, thread_id: Option<&str>, body: &str) -> MessageRecord {
    MessageRecord {
        id: MessageId::new(id).unwrap(),
        from_session: SessionId::parse(from).unwrap(),
        to_session: SessionId::parse("receiver").unwrap(),
        thread_id: thread_id.map(ToOwned::to_owned),
        idempotency_key: None,
        body: body.to_owned(),
        metadata: BTreeMap::new(),
        status: DeliveryStatus::Pending,
        created_at: TimestampMs::new(1000).unwrap(),
        ack_state: AckState::Unacked,
        ack_updated_at_ms: None,
        ack_note: None,
        require_ack: false,
        ack_timeout_seconds: None,
        ack_deadline_at_ms: None,
        delivery_attempts: 0,
        ack_expired: false,
        unread_alert_at: None,
        unread_alert_sent_at: None,
        ack_expiry_alert_sent_at: None,
        unread_surfaced_at: None,
        unread_resolved_notified_at: None,
        origin_node: None,
        origin_message_id: None,
        envelope_id: None,
    }
}

fn badge(emoji: &str, value: &str, style: BadgeStyle) -> DisplayBadge {
    DisplayBadge {
        emoji: emoji.to_owned(),
        value: value.to_owned(),
        style,
    }
}

// ---------------------------------------------------------------------------
// Structured display IR tests (semantic, content, and edge cases)
// ---------------------------------------------------------------------------

#[test]
fn build_message_card_populates_badges_and_normalizes_multiline_bodies() {
    let fmt = shipped_display_format();

    let single = build_message_card(
        &MessageCard {
            prefix: &fmt.inbound_prefix,
            peer_session: "agy-1",
            thread_id: Some("   "),
            id: 4,
            sent_age: Some("   "),
            body: "Ready for review\n\n",
        },
        &fmt,
    );
    assert_eq!(single.prefix, fmt.inbound_prefix);
    assert_eq!(
        single.badges,
        vec![
            badge(&fmt.session_emoji, "agy-1", BadgeStyle::Code),
            badge(&fmt.sequence_emoji, "4", BadgeStyle::Code),
        ]
    );
    assert_eq!(single.body_lines, vec!["Ready for review"]);
    assert!(single.underline_when_empty);
    assert!(single.suffix.is_none());
    assert!(single.recipients.is_none());
    assert!(single.warnings.is_empty());

    let multiline_body = "Long unwrapped sentence\n\n  indented\r\n```rust\nlet x = 1;\n```\n\n";
    let threaded = build_message_card(
        &MessageCard {
            prefix: &fmt.inbound_prefix,
            peer_session: "claude-reviewer",
            thread_id: Some(" PR review "),
            id: 12,
            sent_age: Some("5m 10s ago"),
            body: multiline_body,
        },
        &fmt,
    );
    assert_eq!(
        threaded.badges,
        vec![
            badge(&fmt.session_emoji, "claude-reviewer", BadgeStyle::Code),
            badge(&fmt.thread_emoji, "PR review", BadgeStyle::Quoted),
            badge(&fmt.sequence_emoji, "12", BadgeStyle::Code),
            badge("🕒", "5m 10s ago", BadgeStyle::Code),
        ]
    );
    assert_eq!(
        threaded.body_lines,
        vec![
            "Long unwrapped sentence",
            "",
            "  indented",
            "```rust",
            "let x = 1;",
            "```",
        ]
    );

    // Unquoted thread policy switches thread badge style from Quoted to Code.
    let unquoted_fmt = DisplayFormat {
        quote_thread: false,
        ..fmt.clone()
    };
    let unquoted = build_message_card(
        &MessageCard {
            prefix: &unquoted_fmt.inbound_prefix,
            peer_session: "agy-1",
            thread_id: Some("PR review"),
            id: 7,
            sent_age: None,
            body: "  \n\t\n",
        },
        &unquoted_fmt,
    );
    assert_eq!(unquoted.badges[1].style, BadgeStyle::Code);
    assert!(unquoted.body_lines.is_empty());
}

#[test]
fn build_outbound_multi_revoke_and_registration_cards_capture_semantics() {
    let fmt = shipped_display_format();

    let confirmation = build_outbound_confirmation_card(
        &fmt.outbound_prefix,
        "receiver",
        Some("PR review"),
        12,
        &fmt,
    );
    assert_eq!(confirmation.prefix, fmt.outbound_prefix);
    assert_eq!(confirmation.badges.len(), 3);
    assert!(confirmation.body_lines.is_empty());
    assert!(!confirmation.underline_when_empty);

    // Multi-recipient ID summarization: single, pair, triple, and range (4+).
    let one = [MultiRecipientItem {
        session_id: "worker-1",
        message_id: Some(10),
    }];
    let one_card = build_multi_message_card(
        &MultiMessageCard {
            prefix: &fmt.outbound_prefix,
            recipients: &one,
            thread_id: None,
            body: "Ping",
            dry_run: false,
        },
        &fmt,
    );
    assert_eq!(one_card.badges[0].value, "1 recipient");
    assert_eq!(one_card.badges[1].value, "10");

    let four = [
        MultiRecipientItem {
            session_id: "w1",
            message_id: Some(10),
        },
        MultiRecipientItem {
            session_id: "w2",
            message_id: Some(11),
        },
        MultiRecipientItem {
            session_id: "w3",
            message_id: Some(12),
        },
        MultiRecipientItem {
            session_id: "w4",
            message_id: Some(13),
        },
    ];
    let four_card = build_multi_message_card(
        &MultiMessageCard {
            prefix: &fmt.outbound_prefix,
            recipients: &four,
            thread_id: Some("Deploy sync"),
            body: "Rolling out\n\n- step 1\n",
            dry_run: false,
        },
        &fmt,
    );
    assert_eq!(four_card.badges[0].value, "4 recipients");
    assert_eq!(four_card.badges[1].value, "Deploy sync");
    assert_eq!(four_card.badges[2].value, "10..=13");
    let recipients = four_card.recipients.as_ref().unwrap();
    assert_eq!(recipients.label, "Recipients");
    assert_eq!(recipients.entries.len(), 4);
    assert_eq!(four_card.body_lines, vec!["Rolling out", "", "- step 1"]);

    // Dry-run omits sequence badge and marks header/recipients accordingly.
    let dry_items = [
        MultiRecipientItem {
            session_id: "worker-1",
            message_id: None,
        },
        MultiRecipientItem {
            session_id: "worker-2",
            message_id: None,
        },
    ];
    let dry_card = build_multi_message_card(
        &MultiMessageCard {
            prefix: &fmt.outbound_prefix,
            recipients: &dry_items,
            thread_id: None,
            body: "Preview only",
            dry_run: true,
        },
        &fmt,
    );
    assert_eq!(
        dry_card.prefix,
        format!("{} [dry-run]", fmt.outbound_prefix)
    );
    assert_eq!(dry_card.badges.len(), 1);
    assert_eq!(dry_card.recipients.as_ref().unwrap().label, "Matched");

    let revoke = build_revoke_card("peer-a", 42, &fmt);
    assert_eq!(revoke.prefix, "↩️ ❯");
    assert_eq!(
        revoke.badges,
        vec![
            badge(&fmt.session_emoji, "peer-a", BadgeStyle::Code),
            badge(&fmt.sequence_emoji, "42", BadgeStyle::Code),
        ]
    );
    assert_eq!(revoke.suffix.as_deref(), Some("revoked"));

    let reg_cases = [
        (RegisterMode::Listen, None, "listening for inbound messages"),
        (
            RegisterMode::OnDemand,
            None,
            "registered, check inbox on demand",
        ),
        (RegisterMode::SendOnly, None, "registered, send-only"),
        (
            RegisterMode::Listen,
            Some(4_200),
            "listening for inbound messages (4s)",
        ),
    ];
    for (mode, duration_ms, expected_suffix) in reg_cases {
        let reg = build_registration_card("agentelegraph", mode, duration_ms, &fmt);
        assert_eq!(reg.prefix, fmt.register_prefix);
        assert_eq!(reg.badges[0].value, "agentelegraph");
        assert_eq!(reg.suffix.as_deref(), Some(expected_suffix));
    }
}

#[test]
fn build_unread_alert_card_handles_structured_metadata_custom_prefix_and_fallbacks() {
    let fmt = shipped_display_format();

    let make_alert = |meta: UnreadTimeoutAlertMeta, thread_id: Option<&str>, body: &str| {
        let mut msg = sample_message(99, BROKER_SYSTEM_SESSION_ID, thread_id, body);
        msg.metadata = meta.to_metadata();
        msg
    };

    // Structured metadata across all recipient statuses and duration shapes.
    let status_cases = [
        (RecipientStatus::Listening, 0_u64, "0s", "listening"),
        (RecipientStatus::Idle, 300, "5m", "idle"),
        (RecipientStatus::Stale, 90, "1m 30s", "stale"),
        (RecipientStatus::Idle, 3_600, "1h", "idle"),
    ];
    for (status, waited_seconds, expected_dur, expected_status) in status_cases {
        let meta = UnreadTimeoutAlertMeta {
            original_message_id: MessageId::new(42).unwrap(),
            original_to_session: SessionId::parse("reviewer").unwrap(),
            delivery_state: DeliveryState::Pending,
            recipient_status: Some(status),
            waited_seconds,
        };
        let msg = make_alert(
            meta,
            Some("  PR review  "),
            "Unread after 5m: message #42 to \"reviewer\" is still pending (recipient status: idle).",
        );
        let card = build_unread_alert_card(&msg, &fmt);
        assert_eq!(
            card.prefix,
            format!("{} Unread after {expected_dur}:", fmt.unread_alert_prefix)
        );
        assert_eq!(
            card.badges,
            vec![
                badge(&fmt.session_emoji, "reviewer", BadgeStyle::Code),
                badge(&fmt.thread_emoji, "PR review", BadgeStyle::Quoted),
                badge(&fmt.sequence_emoji, "42", BadgeStyle::Code),
            ]
        );
        assert_eq!(
            card.suffix.as_deref(),
            Some(format!("(still pending, {expected_status})").as_str())
        );
        assert!(card.body_lines.is_empty());
        assert!(!card.underline_when_empty);
    }

    // Custom unread_alert_prefix and blank thread omission.
    let custom_fmt = DisplayFormat {
        unread_alert_prefix: "ALERT >".to_owned(),
        quote_thread: false,
        ..fmt.clone()
    };
    let structured = make_alert(
        UnreadTimeoutAlertMeta {
            original_message_id: MessageId::new(15).unwrap(),
            original_to_session: SessionId::parse("ops").unwrap(),
            delivery_state: DeliveryState::Pending,
            recipient_status: Some(RecipientStatus::Idle),
            waited_seconds: 300,
        },
        Some("   "),
        "Single-line summary",
    );
    let custom_card = build_unread_alert_card(&structured, &custom_fmt);
    assert_eq!(custom_card.prefix, "ALERT > Unread after 5m:");
    assert_eq!(
        custom_card.badges,
        vec![
            badge(&custom_fmt.session_emoji, "ops", BadgeStyle::Code),
            badge(&custom_fmt.sequence_emoji, "15", BadgeStyle::Code),
        ]
    );
    assert!(custom_card.body_lines.is_empty());

    // Explicit multiline body on a structured alert preserves newlines verbatim.
    let multiline_structured = make_alert(
        UnreadTimeoutAlertMeta {
            original_message_id: MessageId::new(16).unwrap(),
            original_to_session: SessionId::parse("ops").unwrap(),
            delivery_state: DeliveryState::Pending,
            recipient_status: Some(RecipientStatus::Stale),
            waited_seconds: 120,
        },
        None,
        "First detail line\n\nSecond detail line\n",
    );
    let multiline_card = build_unread_alert_card(&multiline_structured, &fmt);
    assert_eq!(
        multiline_card.body_lines,
        vec!["First detail line", "", "Second detail line"]
    );

    // Partial/legacy synthetic alert metadata degrades gracefully and preserves body lines.
    let mut legacy = sample_message(
        88,
        BROKER_SYSTEM_SESSION_ID,
        Some("Deploy"),
        "Message #7 is still unread.\n\nCall revoke to cancel.\n",
    );
    legacy.metadata = BTreeMap::from([(
        ALERT_META_KIND_KEY.to_owned(),
        ALERT_KIND_UNREAD_TIMEOUT.to_owned(),
    )]);
    let legacy_card = build_unread_alert_card(&legacy, &fmt);
    assert_eq!(legacy_card.prefix, fmt.unread_alert_prefix);
    assert_eq!(
        legacy_card.badges,
        vec![
            badge(&fmt.thread_emoji, "Deploy", BadgeStyle::Quoted),
            badge(&fmt.sequence_emoji, "88", BadgeStyle::Code),
        ]
    );
    assert_eq!(legacy_card.suffix, None);
    assert_eq!(
        legacy_card.body_lines,
        vec!["Message #7 is still unread.", "", "Call revoke to cancel."]
    );

    // Partial metadata with original recipient and message ID lifts valid badges.
    let mut partial = sample_message(89, BROKER_SYSTEM_SESSION_ID, None, "Still waiting.");
    partial.metadata = BTreeMap::from([
        (
            ALERT_META_KIND_KEY.to_owned(),
            ALERT_KIND_UNREAD_TIMEOUT.to_owned(),
        ),
        (
            ALERT_META_ORIGINAL_TO_SESSION_KEY.to_owned(),
            "backend".to_owned(),
        ),
        (
            ALERT_META_ORIGINAL_MESSAGE_ID_KEY.to_owned(),
            "7".to_owned(),
        ),
    ]);
    let partial_card = build_unread_alert_card(&partial, &fmt);
    assert_eq!(partial_card.prefix, fmt.unread_alert_prefix);
    assert_eq!(
        partial_card.badges,
        vec![
            badge(&fmt.session_emoji, "backend", BadgeStyle::Code),
            badge(&fmt.sequence_emoji, "7", BadgeStyle::Code),
        ]
    );
    assert_eq!(partial_card.body_lines, vec!["Still waiting."]);
}

#[test]
fn format_unread_alert_projects_markdown_plain_terminal_rule_cap_and_inbound_routing() {
    let fmt = shipped_display_format();
    let now = TimestampMs::new(1_796_574_012_000).unwrap();

    let mut alert = sample_message(
        99,
        BROKER_SYSTEM_SESSION_ID,
        None,
        "Unread after 5m: message #42 to \"reviewer\" is still pending (recipient status: idle).",
    );
    alert.metadata = UnreadTimeoutAlertMeta {
        original_message_id: MessageId::new(42).unwrap(),
        original_to_session: SessionId::parse("reviewer").unwrap(),
        delivery_state: DeliveryState::Pending,
        recipient_status: Some(RecipientStatus::Idle),
        waited_seconds: 300,
    }
    .to_metadata();

    // Compact Markdown and Plain projections.
    assert_eq!(
        format_unread_alert(&alert, &fmt, RenderTarget::Plain),
        "⏳ ❯ Unread after 5m: 🤖·reviewer  🔖·42 (still pending, idle)"
    );
    assert_eq!(
        format_unread_alert(&alert, &fmt, RenderTarget::Markdown),
        "⏳ ❯ Unread after 5m: 🤖·`reviewer`  🔖·`42` (still pending, idle)"
    );
    assert_eq!(
        format_unread_alert_plain_with_style(&alert, &fmt),
        "⏳ ❯ Unread after 5m: 🤖·reviewer  🔖·42 (still pending, idle)"
    );

    // Inbound helpers automatically dispatch synthetic unread-timeout alerts.
    assert_eq!(
        format_inbound_message_with_style(&alert, now, &fmt, RenderTarget::Markdown, None),
        "⏳ ❯ Unread after 5m: 🤖·`reviewer`  🔖·`42` (still pending, idle)"
    );
    assert_eq!(
        format_inbound_plain_with_style(&alert, &fmt),
        "⏳ ❯ Unread after 5m: 🤖·reviewer  🔖·42 (still pending, idle)"
    );
    let peer_msg = sample_message(100, "ops", None, "Build green");
    assert_eq!(
        format_inbound_batch_plain_with_style(&[alert.clone(), peer_msg], &fmt).unwrap(),
        "⏳ ❯ Unread after 5m: 🤖·reviewer  🔖·42 (still pending, idle)\n📩 ❮❮❮ 🤖·ops  🔖·100\nBuild green"
    );

    // Multiline fallback alert honors 80-column fallback rule cap and preserves newlines verbatim.
    let mut legacy_multiline = sample_message(
        101,
        BROKER_SYSTEM_SESSION_ID,
        None,
        "Line one stays intact\n\n  Indented line three\n",
    );
    legacy_multiline.metadata = BTreeMap::from([(
        ALERT_META_KIND_KEY.to_owned(),
        ALERT_KIND_UNREAD_TIMEOUT.to_owned(),
    )]);

    let unframed_fmt = DisplayFormat {
        frame_body: false,
        underline_headers: true,
        ..fmt.clone()
    };
    let unframed_md = format_unread_alert_with_style(
        &legacy_multiline,
        &unframed_fmt,
        RenderTarget::Markdown,
        None,
    );
    let unframed_lines: Vec<&str> = unframed_md.lines().collect();
    assert_eq!(unframed_lines[1].trim_end(), "─".repeat(80));
    assert_eq!(
        &unframed_lines[2..],
        &["Line one stays intact", "", "  Indented line three"]
    );

    let framed_term = format_unread_alert_with_style(
        &legacy_multiline,
        &fmt,
        RenderTarget::Terminal { color: false },
        None,
    );
    for line in framed_term.lines() {
        assert_eq!(
            visible_width_ansi(line),
            80,
            "expected 80-col fallback box: {line:?}"
        );
    }
    assert!(framed_term.contains("Line one stays intact"));
    assert!(framed_term.contains("  Indented line three"));

    // Plain target preserves newlines without backticks, underlines, or ANSI escapes.
    let plain_multiline = format_unread_alert_plain_with_style(&legacy_multiline, &fmt);
    assert_eq!(
        plain_multiline,
        "⏳ ❯ 🔖·101\nLine one stays intact\n\n  Indented line three"
    );
}

#[test]
fn build_tool_result_view_handles_envelopes_warnings_replies_and_errors() {
    let fmt = shipped_display_format();
    let now_ms = 1_796_574_012_000_i64;

    // Register (nested session object + prefixed tool name).
    let reg_view = build_tool_result_view(
        "mcp__agentelegraph__register",
        &json!({ "session": { "session_id": "agy-main" }, "mode": "on-demand" }),
        &fmt,
        Some(now_ms),
    )
    .unwrap();
    assert!(matches!(
        reg_view,
        DisplayView::Card(ref card)
            if card.badges[0].value == "agy-main"
                && card.suffix.as_deref() == Some("registered, check inbox on demand")
    ));

    // Query sessions -> Table view.
    let list_view = build_tool_result_view(
        "query",
        &json!({
            "view": "sessions",
            "items": [
                { "session_id": "peer-日本語", "vendor": "antigravity", "unread_count": 3, "workspace": "🚀/repo" }
            ]
        }),
        &fmt,
        Some(now_ms),
    )
    .unwrap();
    assert!(matches!(
        list_view,
        DisplayView::Table(ref table)
            if table.count_badge.value == "1"
                && table.rows[0].session_id == "peer-日本語"
                && table.rows[0].unread_count == 3
    ));

    // Send message with stale recipient warning and synchronous reply -> CardBatch.
    let warning = "⚠️ 🤖·peer-a is not active — message queued.";
    let send_view = build_tool_result_view(
        "send",
        &json!({
            "message": { "id": 43, "to_session": "peer-a", "thread_id": "Deploy check" },
            "recipient_warning": warning,
            "reply": {
                "id": 44,
                "from_session": "peer-a",
                "thread_id": "Deploy check",
                "body": "Acknowledged",
                "created_at": now_ms - 5_000,
                "delivered_at": now_ms,
            }
        }),
        &fmt,
        Some(now_ms),
    )
    .unwrap();
    match send_view {
        DisplayView::CardBatch {
            cards,
            plain_compact,
        } => {
            assert!(!plain_compact);
            assert_eq!(cards.len(), 2);
            assert_eq!(cards[0].warnings, vec![warning]);
            assert_eq!(cards[1].body_lines, vec!["Acknowledged"]);
            assert_eq!(cards[1].badges.last().unwrap().value, "5s ago");
        }
        other @ (DisplayView::Card(_) | DisplayView::Table(_)) => {
            panic!("expected CardBatch, got {other:?}")
        }
    }

    // Revoke envelope.
    let revoke_view = build_tool_result_view(
        "mcp__agentelegraph__revoke",
        &json!({ "message": { "id": 42, "to_session": "peer-a" } }),
        &fmt,
        Some(now_ms),
    )
    .unwrap();
    assert!(matches!(
        revoke_view,
        DisplayView::Card(ref card)
            if card.prefix == "↩️ ❯" && card.suffix.as_deref() == Some("revoked")
    ));

    // Ack envelope.
    let ack_view = build_tool_result_view(
        "mcp__agentelegraph__ack",
        &json!({ "message": { "id": 42, "ack_state": "started", "ack_note": "running tests" } }),
        &fmt,
        Some(now_ms),
    )
    .unwrap();
    assert!(matches!(
        ack_view,
        DisplayView::Card(ref card)
            if card.prefix == "✅ ❯" && card.suffix.as_deref() == Some("started (running tests)")
    ));

    // Wait batch uses compact plain joining and respects fallback_now_ms.
    let wait_envelope = json!({
        "messages": [
            { "id": 1, "from_session": "ops", "body": "Pending", "created_at": now_ms - 12_000 }
        ]
    });
    let with_fallback = build_tool_result_view("wait", &wait_envelope, &fmt, Some(now_ms)).unwrap();
    let without_fallback = build_tool_result_view("wait", &wait_envelope, &fmt, None).unwrap();
    assert!(matches!(
        with_fallback,
        DisplayView::CardBatch { ref cards, plain_compact: true }
            if cards[0].badges.last().unwrap().value == "12s ago"
    ));
    assert!(matches!(
        without_fallback,
        DisplayView::CardBatch { ref cards, plain_compact: true }
            if cards[0].badges.len() == 2
    ));

    // Wait batch routes synthetic unread-timeout alerts through the unread-alert DisplayCard IR.
    let alert_wait_envelope = json!({
        "messages": [
            {
                "id": 99,
                "from_session": BROKER_SYSTEM_SESSION_ID,
                "thread_id": "Release",
                "body": "Unread after 5m: message #42 to \"reviewer\" is still pending (recipient status: stale).",
                "metadata": {
                    "agentelegraph.kind": "unread_timeout_alert",
                    "agentelegraph.original_message_id": "42",
                    "agentelegraph.original_to_session": "reviewer",
                    "agentelegraph.recipient_status": "stale",
                    "agentelegraph.waited_seconds": "300"
                },
                "created_at": now_ms - 5_000
            }
        ]
    });
    let alert_wait_view =
        build_tool_result_view("wait", &alert_wait_envelope, &fmt, Some(now_ms)).unwrap();
    match alert_wait_view {
        DisplayView::CardBatch {
            cards,
            plain_compact,
        } => {
            assert!(plain_compact);
            assert_eq!(cards.len(), 1);
            assert_eq!(cards[0].prefix, "⏳ ❯ Unread after 5m:");
            assert_eq!(cards[0].badges[0].value, "reviewer");
            assert_eq!(cards[0].badges[1].value, "Release");
            assert_eq!(cards[0].badges[2].value, "42");
            assert_eq!(cards[0].suffix.as_deref(), Some("(still pending, stale)"));
            assert!(cards[0].body_lines.is_empty());
        }
        other @ (DisplayView::Card(_) | DisplayView::Table(_)) => {
            panic!("expected CardBatch for unread alert wait view, got {other:?}")
        }
    }

    // Unknown tool, malformed/error envelopes, and empty wait timeouts suppress rendering.
    for (tool, env) in [
        ("unknown_tool", json!({ "error": "unknown tool" })),
        ("revoke", json!({ "error": "message already delivered" })),
        ("wait", json!({ "messages": [], "timed_out": true })),
        ("send", json!({ "deliveries": [] })),
    ] {
        assert_eq!(
            build_tool_result_view(tool, &env, &fmt, Some(now_ms)),
            None,
            "expected None for {tool}: {env}"
        );
    }
}

#[test]
fn build_sessions_table_maps_empty_ascii_and_unicode_rows() {
    let fmt = shipped_display_format();

    let empty = build_sessions_table(&[], &fmt);
    assert_eq!(empty.prefix, fmt.sessions_prefix);
    assert_eq!(empty.count_badge.value, "0");
    assert!(empty.rows.is_empty());
    assert_eq!(
        empty.columns,
        vec![
            TableColumn {
                label: "Session",
                align: ColumnAlign::Left,
            },
            TableColumn {
                label: "Vendor",
                align: ColumnAlign::Left,
            },
            TableColumn {
                label: "Unread",
                align: ColumnAlign::Right,
            },
            TableColumn {
                label: "Workspace",
                align: ColumnAlign::Left,
            },
        ]
    );

    let peer = PeerSummary {
        session_id: SessionId::parse("claude-1").unwrap(),
        vendor: ClientVendor::Known(Harness::ClaudeCode),
        workspace: "agentelegraph".to_owned(),
        description: Some("reviewer".to_owned()),
        conversation_id: None,
        metadata: std::collections::BTreeMap::new(),
        supports_claude_channel: true,
        mode: RegisterMode::Listen,
        registered_at: TimestampMs::new(1000).unwrap(),
        last_seen_at: TimestampMs::new(2000).unwrap(),
        unread_count: 2,
    };
    let rows = [
        SessionRow::from(&peer),
        SessionRow {
            session_id: "peer-日本語",
            vendor: "antigravity",
            unread_count: 0,
            workspace: "🚀/repo-✨",
            conversation_id: None,
        },
        SessionRow {
            session_id: "cafe\u{0301}-ops",
            vendor: "codex",
            unread_count: 42,
            workspace: "中文/workspace",
            conversation_id: None,
        },
    ];
    let table = build_sessions_table(&rows, &fmt);
    assert_eq!(table.count_badge.value, "3");
    assert_eq!(table.rows.len(), 3);
    assert_eq!(table.rows[0].session_id, "claude-1");
    assert_eq!(table.rows[0].vendor, "claude-code");
    assert_eq!(table.rows[0].unread_count, 2);
    assert_eq!(table.rows[0].conversation_id, None);
    assert_eq!(table.rows[1].session_id, "peer-日本語");
    assert_eq!(table.rows[2].workspace, "中文/workspace");

    // Verbose SessionsTable IR adds Conversation column while compact mode preserves 4 columns.
    let peer_with_conv = PeerSummary {
        conversation_id: Some("conv-uuid-42".to_owned()),
        ..peer
    };
    let verbose_rows = [
        SessionRow::from(&peer_with_conv),
        SessionRow {
            session_id: "plain-peer",
            vendor: "codex",
            unread_count: 0,
            workspace: "repo",
            conversation_id: Some("   "),
        },
    ];
    let compact = build_sessions_table(&verbose_rows, &fmt);
    assert_eq!(compact.columns.len(), 4);
    assert_eq!(
        compact.rows[0].conversation_id.as_deref(),
        Some("conv-uuid-42")
    );
    assert_eq!(compact.rows[1].conversation_id, None);
    assert!(!render_table(&compact, &fmt, RenderTarget::Plain).contains("conv-uuid-42"));

    let verbose = build_sessions_table_with_options(&verbose_rows, &fmt, true);
    assert_eq!(
        verbose.columns.iter().map(|c| c.label).collect::<Vec<_>>(),
        vec!["Session", "Vendor", "Unread", "Workspace", "Conversation"]
    );
    let verbose_md = render_table(&verbose, &fmt, RenderTarget::Markdown);
    assert!(verbose_md.contains("| Session | Vendor | Unread | Workspace | Conversation |"));
    assert!(
        verbose_md
            .contains("| `claude-1` | `claude-code` | 2 | `agentelegraph` | `conv-uuid-42` |")
    );
    assert!(verbose_md.contains("| `plain-peer` | `codex` | 0 | `repo` | - |"));
    let verbose_plain = render_table(&verbose, &fmt, RenderTarget::Plain);
    assert!(verbose_plain.contains("Conversation"));
    assert!(verbose_plain.contains("conv-uuid-42"));
}

// ---------------------------------------------------------------------------
// Minimal renderer projection golden snapshots (3 snapshots total)
// ---------------------------------------------------------------------------

#[test]
fn render_markdown_card_matches_golden_snapshot() {
    let fmt = shipped_display_format();
    let card = build_message_card(
        &MessageCard {
            prefix: &fmt.inbound_prefix,
            peer_session: "claude-reviewer",
            thread_id: Some("PR review"),
            id: 57,
            sent_age: Some("5m 10s ago"),
            body: "Looks good — one quick note:\n\n```rust\nlet ready = true;\n```\n\n",
        },
        &fmt,
    );

    let rendered = render_markdown(&card, &fmt, None);
    assert!(!rendered.contains('\x1b'));
    assert!(!rendered.contains('╭') && !rendered.contains('├') && !rendered.contains('╰'));
    assert_snapshot!("render_markdown_card", rendered);
}

#[test]
fn render_terminal_box_card_matches_golden_snapshot() {
    let fmt = shipped_display_format();
    let card = build_message_card(
        &MessageCard {
            prefix: &fmt.outbound_prefix,
            peer_session: "peer-日本語",
            thread_id: Some("✨ release"),
            id: 7,
            sent_age: None,
            body: "中文测试 cafe\u{0301} ✅ ⚠️ ⏳ ✨ status ok\n\nWrapping long paragraph cleanly inside a narrow terminal box.",
        },
        &fmt,
    );

    let plain = render_terminal(&card, &fmt, false, Some(44));
    assert!(!plain.contains('\x1b'));
    assert_snapshot!("render_terminal_box_card", plain);

    // Colored terminal box emits ANSI escapes while preserving exact visible width and plain parity.
    let colored = render_terminal(&card, &fmt, true, Some(44));
    assert!(colored.starts_with("\x1b[2m╭"));
    assert_eq!(strip_ansi(&colored), plain);
    for line in colored.lines() {
        assert_eq!(
            visible_width_ansi(line),
            44,
            "misaligned colored row: {line:?}"
        );
    }
}

#[test]
fn render_sessions_table_unicode_matches_golden_snapshot() {
    let fmt = shipped_display_format();
    let rows = [
        SessionRow {
            session_id: "peer-日本語",
            vendor: "antigravity",
            unread_count: 0,
            workspace: "🚀/repo-✨",
            conversation_id: None,
        },
        SessionRow {
            session_id: "cafe\u{0301}-ops",
            vendor: "claude-code",
            unread_count: 42,
            workspace: "中文/workspace",
            conversation_id: None,
        },
        SessionRow {
            session_id: "plain-ascii",
            vendor: "codex",
            unread_count: 3,
            workspace: "agentelegraph",
            conversation_id: None,
        },
    ];
    let table = build_sessions_table(&rows, &fmt);

    let plain = render_table(&table, &fmt, RenderTarget::Plain);
    let term_no_color = render_table(&table, &fmt, RenderTarget::Terminal { color: false });
    assert_eq!(plain, term_no_color);
    assert!(!term_no_color.contains('\x1b'));
    assert_snapshot!("render_sessions_table_unicode", term_no_color);

    // Color target adds bold headers and cyan session styling without shifting column widths.
    let term_color = render_table(&table, &fmt, RenderTarget::Terminal { color: true });
    let table_lines: Vec<&str> = term_color.lines().skip(2).collect();
    let expected_width = visible_width_ansi(table_lines[0]);
    for row in &table_lines {
        assert_eq!(
            visible_width_ansi(row),
            expected_width,
            "misaligned colored table row: {row:?}"
        );
    }
    assert!(table_lines[1].contains("\x1b[1m"));
    assert!(term_color.contains("\x1b[38;5;14m") || term_color.contains("\x1b[36m"));
    assert_eq!(strip_ansi(&term_color), term_no_color);

    // Empty table omits box borders; Markdown target renders GFM pipe table.
    let empty_table = build_sessions_table(&[], &fmt);
    assert_eq!(
        render_table(&empty_table, &fmt, RenderTarget::Markdown),
        "📋 ❯ 🤖·`0`"
    );
    assert_eq!(
        render_table(&empty_table, &fmt, RenderTarget::Terminal { color: false }),
        "📋 ❯ 🤖·0"
    );
    let md_table = render_table(&table, &fmt, RenderTarget::Markdown);
    assert!(md_table.contains("| Session | Vendor | Unread | Workspace |"));
    assert!(md_table.contains("| `cafe\u{0301}-ops` | `claude-code` | 42 | `中文/workspace` |"));
}

#[test]
fn renderer_wrappers_preserve_plain_unframed_warning_and_example_exchange_contracts() {
    let fmt = shipped_display_format();

    // Recipient warning templates (Listening suppresses warning; Idle/Stale include relative + UTC age).
    let last_seen = TimestampMs::new(1_796_574_000_000).unwrap();
    let now = TimestampMs::new(last_seen.as_i64() + (2 * 3600 + 14 * 60) * 1000).unwrap();
    assert_eq!(
        format_recipient_warning("peer-a", RecipientStatus::Listening, last_seen, now, &fmt),
        None
    );
    assert_eq!(
        format_recipient_warning("peer-a", RecipientStatus::Idle, last_seen, now, &fmt),
        Some(
            "ℹ️ 🤖·peer-a is not currently listening (last seen 2h 14m ago · 2026-12-06 16:20:00 UTC) — message queued."
                .to_owned()
        )
    );
    assert_eq!(
        format_recipient_warning("peer-a", RecipientStatus::Stale, last_seen, now, &fmt),
        Some(
            "⚠️ 🤖·peer-a is not active (last seen 2h 14m ago · 2026-12-06 16:20:00 UTC) — message queued; call revoke to cancel."
                .to_owned()
        )
    );

    // Plain batch wrapper returns None on empty and joins multiple cards with single newline.
    assert_eq!(
        format_inbound_batch_plain_summaries_with_style(&[], &fmt),
        None
    );
    let m1 = sample_message(1, "agy-1", None, "First");
    let m2 = sample_message(2, "codex-1", Some("Round-trip check"), "Second");
    let summaries = [
        InboundMessageSummary::from(&m1),
        InboundMessageSummary::from(&m2),
    ];
    assert_eq!(
        format_inbound_batch_plain_summaries_with_style(&summaries, &fmt).unwrap(),
        "📩 ❮❮❮ 🤖·agy-1  🔖·1\nFirst\n📩 ❮❮❮ 🤖·codex-1  🧵·\"Round-trip check\"  🔖·2\nSecond"
    );

    // Unframed Markdown respects underline_headers and terminal_width.
    let unframed = DisplayFormat {
        frame_body: false,
        underline_headers: true,
        ..fmt.clone()
    };
    let unframed_rendered = format_message_card(
        &MessageCard {
            prefix: &unframed.inbound_prefix,
            peer_session: "ops",
            thread_id: None,
            id: 7,
            sent_age: None,
            body: "Body",
        },
        &CardRenderContext {
            fmt: &unframed,
            target: RenderTarget::Markdown,
            terminal_width: Some(52),
        },
    );
    assert_eq!(
        unframed_rendered,
        format!("📩 ❮❮❮ 🤖·`ops`  🔖·`7`  \n{}  \nBody", "─".repeat(52))
    );

    // Thin tool-card wrapper composes IR builder and renderer cleanly.
    assert_eq!(
        format_tool_result_card(
            "revoke",
            &json!({ "message": { "id": 42, "to_session": "peer-a" } }),
            &fmt,
            RenderTarget::Markdown,
            now.as_i64(),
        ),
        Some("↩️ ❯ 🤖·`peer-a`  🔖·`42` revoked".to_owned())
    );

    // Example exchange smoke parity between Markdown, plain terminal, and colored terminal,
    // including quoted-metadata toolSummary templates.
    let md_preview = render_example_exchange(&fmt, RenderTarget::Markdown);
    assert!(!md_preview.contains('\x1b'));
    assert!(!md_preview.contains('╭') && !md_preview.contains('├') && !md_preview.contains('╰'));
    assert!(
        md_preview
            .contains("Registering \"agentelegraph\" (mode=\"listen\", vendor=\"antigravity\")")
    );
    assert!(md_preview.contains("Listening as \"agentelegraph\""));
    assert!(md_preview.contains("Sending to \"reviewer-agy\" (thread=\"Round-trip check\")"));
    assert!(md_preview.contains("Querying \"sessions\""));

    let term_plain = render_example_exchange(&fmt, RenderTarget::Terminal { color: false });
    let term_color = render_example_exchange(&fmt, RenderTarget::Terminal { color: true });
    assert!(!term_plain.contains('\x1b'));
    assert!(term_color.contains("\x1b[36m\"Round-trip check\"\x1b[0m"));
    assert_eq!(strip_ansi(&term_color), term_plain);
}

// ---------------------------------------------------------------------------
// Pure unit tests: capabilities, target detection, width/time/wrap helpers
// ---------------------------------------------------------------------------

#[test]
fn capability_maps_known_and_unknown_vendors() {
    let raw_cases = [
        (
            "claude-code",
            DisplayCapability::ProgrammaticChannelAndHook,
            true,
        ),
        (
            "Claude",
            DisplayCapability::ProgrammaticChannelAndHook,
            true,
        ),
        ("opencode", DisplayCapability::ProgrammaticTuiToast, true),
        ("open-code", DisplayCapability::ProgrammaticTuiToast, true),
        (
            "antigravity",
            DisplayCapability::ProgrammaticInlineMarkdown,
            true,
        ),
        ("agy", DisplayCapability::ProgrammaticInlineMarkdown, true),
        ("codex", DisplayCapability::SkillEcho, false),
        ("custom-agent", DisplayCapability::SkillEcho, false),
        ("   ", DisplayCapability::SkillEcho, false),
    ];
    for (vendor, expected, expected_programmatic) in raw_cases {
        assert_eq!(display_capability(vendor), expected, "vendor={vendor}");
        assert_eq!(
            inbound_display_capability(vendor),
            expected,
            "alias vendor={vendor}"
        );
        assert_eq!(
            display_capability(vendor).is_programmatic(),
            expected_programmatic,
            "programmatic vendor={vendor}"
        );
    }

    let typed_cases = [
        (
            Harness::Antigravity,
            DisplayCapability::ProgrammaticInlineMarkdown,
        ),
        (
            Harness::ClaudeCode,
            DisplayCapability::ProgrammaticChannelAndHook,
        ),
        (Harness::OpenCode, DisplayCapability::ProgrammaticTuiToast),
        (Harness::Codex, DisplayCapability::SkillEcho),
        (Harness::Grok, DisplayCapability::SkillEcho),
    ];
    for (harness, expected) in typed_cases {
        assert_eq!(ClientVendor::Known(harness).display_capability(), expected);
    }

    let policy_cases = [
        (
            DisplayCapability::ProgrammaticInlineMarkdown,
            ProgrammaticRenderPolicy::Auto,
            false,
        ),
        (
            DisplayCapability::ProgrammaticInlineMarkdown,
            ProgrammaticRenderPolicy::Never,
            true,
        ),
        (
            DisplayCapability::SkillEcho,
            ProgrammaticRenderPolicy::Auto,
            true,
        ),
        (
            DisplayCapability::SkillEcho,
            ProgrammaticRenderPolicy::Always,
            false,
        ),
        (
            DisplayCapability::ProgrammaticChannelAndHook,
            ProgrammaticRenderPolicy::Never,
            true,
        ),
    ];
    for (capability, policy, expected_echo) in policy_cases {
        assert_eq!(capability.should_echo_rendered(policy), expected_echo);
    }
}

#[test]
fn detect_render_target_respects_mode_tty_agent_context_and_no_color() {
    let cases = [
        (
            PreviewMode::Markdown,
            true,
            false,
            false,
            RenderTarget::Markdown,
        ),
        (
            PreviewMode::Terminal,
            false,
            true,
            false,
            RenderTarget::Terminal { color: true },
        ),
        (
            PreviewMode::Terminal,
            true,
            false,
            true,
            RenderTarget::Terminal { color: false },
        ),
        (PreviewMode::Auto, true, true, false, RenderTarget::Markdown),
        (
            PreviewMode::Auto,
            false,
            false,
            false,
            RenderTarget::Markdown,
        ),
        (
            PreviewMode::Auto,
            true,
            false,
            false,
            RenderTarget::Terminal { color: true },
        ),
        (
            PreviewMode::Auto,
            true,
            false,
            true,
            RenderTarget::Terminal { color: false },
        ),
    ];
    for (mode, is_tty, in_agent_context, no_color, expected) in cases {
        assert_eq!(
            detect_render_target(mode, is_tty, in_agent_context, no_color),
            expected
        );
    }
}

#[test]
fn parse_columns_env_and_effective_rule_width_handle_edge_cases() {
    assert_eq!(parse_columns_env(None), None);
    assert_eq!(parse_columns_env(Some("")), None);
    assert_eq!(parse_columns_env(Some("  ")), None);
    assert_eq!(parse_columns_env(Some("0")), None);
    assert_eq!(parse_columns_env(Some("invalid")), None);
    assert_eq!(parse_columns_env(Some(" 72 ")), Some(72));
    assert_eq!(parse_columns_env(Some("999999")), Some(u16::MAX));

    let fmt = shipped_display_format();
    assert_eq!(fmt.effective_rule_width(None), 80);
    assert_eq!(fmt.effective_rule_width(Some(0)), 80);
    assert_eq!(fmt.effective_rule_width(Some(42)), 42);
    assert_eq!(fmt.effective_rule_width(Some(95)), 95);
    assert_eq!(fmt.effective_rule_width(Some(120)), 120);
    assert_eq!(fmt.effective_rule_width(Some(160)), 120);

    let tight_max = DisplayFormat {
        rule_max_width: 50,
        ..fmt
    };
    assert_eq!(tight_max.effective_rule_width(None), 50);
    assert_eq!(tight_max.effective_rule_width(Some(72)), 50);
    assert_eq!(tight_max.effective_rule_width(Some(35)), 35);
}

#[test]
fn format_relative_age_and_utc_timestamp_match_known_values() {
    let utc_cases = [
        (0_i64, "1970-01-01 00:00:00 UTC"),
        (1_704_067_199_999, "2023-12-31 23:59:59 UTC"),
        (1_704_067_200_000, "2024-01-01 00:00:00 UTC"),
        (1_709_251_199_000, "2024-02-29 23:59:59 UTC"),
        (1_709_251_199_999, "2024-02-29 23:59:59 UTC"),
        (1_796_574_000_000, "2026-12-06 16:20:00 UTC"),
    ];
    for (ms, expected) in utc_cases {
        assert_eq!(
            format_utc_timestamp(TimestampMs::new(ms).unwrap()),
            expected
        );
    }

    let base = TimestampMs::new(1_796_574_000_000).unwrap();
    let age_cases = [
        (3_000_i64, "just now"),
        (45_000, "45s ago"),
        (180_000, "3m ago"),
        (192_000, "3m 12s ago"),
        ((2 * 3600 + 14 * 60) * 1000, "2h 14m ago"),
        ((3 * 86_400 + 5 * 3600) * 1000, "3d 5h ago"),
    ];
    for (delta_ms, expected) in age_cases {
        let now = TimestampMs::new(base.as_i64() + delta_ms).unwrap();
        assert_eq!(format_relative_age(now, base), expected);
    }
}

#[test]
fn format_humantime_ms_formats_milliseconds_whole_seconds_minutes_and_hours() {
    let cases = [
        (0_u64, "0ms"),
        (420, "420ms"),
        (999, "999ms"),
        (1_000, "1s"),
        (1_499, "1s"),
        (1_500, "2s"),
        (4_200, "4s"),
        (4_499, "4s"),
        (4_500, "5s"),
        (59_499, "59s"),
        (59_500, "1m"),
        (60_000, "1m"),
        (72_000, "1m 12s"),
        (72_500, "1m 13s"),
        (3_600_000, "1h"),
        (3_720_000, "1h 2m"),
        (3_725_000, "1h 2m 5s"),
        (86_400_000, "1day"),
    ];
    for (ms, expected) in cases {
        assert_eq!(format_humantime_ms(ms), expected, "ms={ms}");
    }

    let expected_max_secs = (u64::MAX / 1_000) + 1;
    assert_eq!(
        format_humantime_ms(u64::MAX),
        humantime::format_duration(std::time::Duration::from_secs(expected_max_secs)).to_string()
    );

    let sec_cases = [
        (0_u64, "0s"),
        (45, "45s"),
        (60, "1m"),
        (90, "1m 30s"),
        (300, "5m"),
        (3_600, "1h"),
        (3_725, "1h 2m 5s"),
    ];
    for (secs, expected) in sec_cases {
        assert_eq!(format_duration_seconds(secs), expected, "secs={secs}");
    }
}

#[test]
fn unicode_width_and_ansi_helpers_handle_cjk_combining_marks_and_escapes() {
    assert_eq!(display_width_str("中文测试"), 8);
    assert_eq!(display_width_str("cafe\u{0301}"), 4);
    assert_eq!(display_width_str("✅ ⚠️ ⏳ ✨"), 11);

    let with_csi_and_osc = concat!(
        "\x1b[1;36m`peer`\x1b[0m ",
        "\x1b]8;;https://example.com\x1b\\✅\x1b]8;;\x1b\\ ",
        "\x1b]0;title\x07中文 cafe\u{0301} ⚠️ ⏳ ✨",
    );
    assert_eq!(
        visible_width_ansi(with_csi_and_osc),
        display_width_str("`peer` ✅ 中文 cafe\u{0301} ⚠️ ⏳ ✨")
    );
    assert_eq!(
        strip_ansi_and_backticks_width(with_csi_and_osc),
        display_width_str("peer ✅ 中文 cafe\u{0301} ⚠️ ⏳ ✨")
    );
}

#[test]
fn wrap_ansi_line_preserves_sgr_carryover_breaks_long_words_and_aligns_vs16_boundaries() {
    let styled = "\x1b[1m\x1b[36malpha beta gamma delta epsilon\x1b[0m tail";
    let wrapped = wrap_ansi_line_to_width(styled, 14, true);
    assert!(wrapped.len() >= 3, "expected multi-line wrap: {wrapped:?}");
    assert!(wrapped[0].ends_with("\x1b[0m"));
    assert!(wrapped[1].starts_with("\x1b[1m\x1b[36m"));
    for line in &wrapped {
        assert!(visible_width_ansi(line) <= 14, "overflowed: {line:?}");
    }

    let long_colored = "\x1b[36mabcdefghijklmnopqrstuvwxyz0123456789\x1b[0m";
    let broken = wrap_ansi_line_to_width(long_colored, 10, true);
    assert_eq!(broken.len(), 4);
    for chunk in &broken {
        assert!(visible_width_ansi(chunk) <= 10);
        assert!(chunk.starts_with("\x1b[36m") && chunk.ends_with("\x1b[0m"));
    }
    let reassembled: String = broken.iter().map(|s| strip_ansi(s)).collect();
    assert_eq!(reassembled, "abcdefghijklmnopqrstuvwxyz0123456789");

    // VS16 emoji sequences stay bounded at wrap widths without dropping characters.
    let clustered_unbroken = format!("{}{}", "⚠️".repeat(11), "a".repeat(9));
    let clustered_wrapped = wrap_ansi_line_to_width(&clustered_unbroken, 20, true);
    for line in &clustered_wrapped {
        assert!(visible_width_ansi(line) <= 20, "overflowed: {line:?}");
    }
    assert_eq!(clustered_wrapped.join(""), clustered_unbroken);

    // Zero max_width clamps to 1; unclosed SGR closes cleanly; blank/tab handling is deterministic.
    assert_eq!(wrap_ansi_line_to_width("abc", 0, true), vec!["a", "b", "c"]);
    assert_eq!(
        wrap_ansi_line_to_width("\x1b[36mshort", 20, true),
        vec!["\x1b[36mshort\x1b[0m"]
    );
    assert_eq!(
        wrap_ansi_line_to_width("   \t  ", 20, true),
        vec![String::new()]
    );
    assert_eq!(
        wrap_ansi_line_to_width("\thello", 20, true),
        vec!["    hello"]
    );
}

// ---------------------------------------------------------------------------
// Proptest layout invariants (our card-formatting boundaries)
// ---------------------------------------------------------------------------

mod layout_proptests {
    use proptest::prelude::*;

    use super::*;

    fn arb_token() -> impl Strategy<Value = &'static str> {
        prop_oneof![
            Just("alpha"),
            Just("reviewer-agy"),
            Just("https://example.com/very/long/path/segment"),
            Just("中文测试"),
            Just("日本語"),
            Just("cafe\u{0301}"),
            Just("✅"),
            Just("⚠️"),
            Just("✨"),
            Just("🚀"),
            Just("`code`"),
        ]
    }

    fn arb_non_blank_line() -> impl Strategy<Value = String> {
        prop::collection::vec(arb_token(), 1..=6).prop_map(|tokens| tokens.join(" "))
    }

    fn arb_maybe_blank_line() -> impl Strategy<Value = String> {
        prop_oneof![
            1 => Just(String::new()),
            1 => Just("   ".to_owned()),
            4 => arb_non_blank_line(),
        ]
    }

    fn arb_non_empty_body() -> impl Strategy<Value = String> {
        (
            arb_non_blank_line(),
            prop::collection::vec(arb_maybe_blank_line(), 0..=4),
        )
            .prop_map(|(first, rest)| {
                std::iter::once(first)
                    .chain(rest)
                    .collect::<Vec<_>>()
                    .join("\n")
            })
    }

    fn arb_peer_session() -> impl Strategy<Value = String> {
        prop::collection::vec(
            prop_oneof![
                Just("agy"),
                Just("claude"),
                Just("ops"),
                Just("日本語"),
                Just("worker-42"),
            ],
            1..=3,
        )
        .prop_map(|parts| parts.join("-"))
    }

    fn arb_thread_id() -> impl Strategy<Value = Option<String>> {
        prop::option::of(prop_oneof![
            arb_non_blank_line(),
            (1_usize..=160).prop_map(|n| "t".repeat(n)),
        ])
    }

    fn arb_terminal_width() -> impl Strategy<Value = Option<u16>> {
        prop_oneof![
            1 => Just(None),
            1 => Just(Some(0_u16)),
            2 => (1_u16..=30).prop_map(Some),
            3 => (31_u16..=120).prop_map(Some),
            2 => (121_u16..=220).prop_map(Some),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 64,
            ..ProptestConfig::default()
        })]

        #[test]
        fn terminal_box_card_maintains_uniform_border_width_across_arbitrary_inputs(
            peer_session in arb_peer_session(),
            thread_id in arb_thread_id(),
            body in arb_non_empty_body(),
            terminal_width in arb_terminal_width(),
            rule_max_width in 20_u16..=140,
            rule_fallback_width in 20_u16..=140,
            color in any::<bool>(),
        ) {
            let fmt = DisplayFormat {
                rule_max_width,
                rule_fallback_width,
                ..shipped_display_format()
            };
            let card = build_message_card(
                &MessageCard {
                    prefix: &fmt.inbound_prefix,
                    peer_session: &peer_session,
                    thread_id: thread_id.as_deref(),
                    id: 7,
                    sent_age: Some("12s ago"),
                    body: &body,
                },
                &fmt,
            );
            let rendered = render_terminal(&card, &fmt, color, terminal_width);

            let expected_width = fmt.effective_rule_width(terminal_width).max(20);
            let lines: Vec<&str> = rendered.lines().collect();
            prop_assert!(lines.len() >= 5, "expected closed box: {rendered:?}");
            if !color {
                prop_assert!(!rendered.contains('\x1b'));
            }

            let expected_top = format!("╭{}╮", "─".repeat(expected_width - 2));
            let expected_divider = format!("├{}┤", "─".repeat(expected_width - 2));
            let expected_bottom = format!("╰{}╯", "─".repeat(expected_width - 2));

            prop_assert_eq!(strip_ansi(lines[0]), expected_top);
            prop_assert_eq!(strip_ansi(lines[lines.len() - 1]), expected_bottom);

            let divider_count = lines
                .iter()
                .filter(|&&line| strip_ansi(line) == expected_divider)
                .count();
            prop_assert_eq!(divider_count, 1, "expected exactly one header/body divider");

            for line in &lines {
                prop_assert_eq!(
                    visible_width_ansi(line),
                    expected_width,
                    "row width drift on {:?}",
                    line
                );
            }
        }

        #[test]
        fn markdown_blockquote_card_preserves_prefix_and_bounded_divider_width(
            peer_session in arb_peer_session(),
            thread_id in arb_thread_id(),
            body in arb_non_empty_body(),
            terminal_width in arb_terminal_width(),
            rule_max_width in 20_u16..=140,
        ) {
            let fmt = DisplayFormat {
                rule_max_width,
                ..shipped_display_format()
            };
            let card = build_message_card(
                &MessageCard {
                    prefix: &fmt.outbound_prefix,
                    peer_session: &peer_session,
                    thread_id: thread_id.as_deref(),
                    id: 19,
                    sent_age: None,
                    body: &body,
                },
                &fmt,
            );
            let rendered = render_markdown(&card, &fmt, terminal_width);

            prop_assert!(!rendered.contains('\x1b'));
            prop_assert!(!rendered.contains('╭') && !rendered.contains('├') && !rendered.contains('╰'));

            let lines: Vec<&str> = rendered.lines().collect();
            let expected_body_lines = normalized_body_lines(&body);
            prop_assert_eq!(lines.len(), 2 + expected_body_lines.len());

            for line in &lines {
                prop_assert!(*line == ">" || line.starts_with("> "), "unquoted line: {line:?}");
            }

            let header = lines[0].strip_prefix("> ").unwrap();
            let divider = lines[1].strip_prefix("> ").unwrap();
            prop_assert!(divider.chars().all(|c| c == '┄'));

            let max_width = usize::from(rule_max_width).max(3);
            let cap = match terminal_width.filter(|&w| w > 0) {
                Some(detected) => usize::from(detected).min(max_width),
                None => max_width,
            };
            let expected_divider_width = strip_ansi_and_backticks_width(header)
                .min(cap.saturating_sub(2))
                .max(1);
            prop_assert_eq!(display_width_str(divider), expected_divider_width);
        }
    }
}

#[test]
fn ack_timeout_alert_ir_covers_structured_multiline_and_fallback_metadata() {
    use crate::core::model::{
        ALERT_KIND_ACK_TIMEOUT, ALERT_META_KIND_KEY, ALERT_META_ORIGINAL_TO_SESSION_KEY, AckState,
        AckTimeoutAlertMeta, RecipientStatus,
    };

    let fmt = shipped_display_format();
    let meta = AckTimeoutAlertMeta {
        original_message_id: MessageId::new(42).unwrap(),
        original_to_session: SessionId::parse("agnes").unwrap(),
        ack_state: AckState::Started,
        recipient_status: Some(RecipientStatus::Stale),
        waited_seconds: 120,
    };
    let mut msg = sample_message(
        99,
        BROKER_SYSTEM_SESSION_ID,
        Some("Deploy"),
        "Ack lease expired after 2m: message #42 to \"agnes\" is still started (recipient status: stale).",
    );
    msg.metadata = meta.to_metadata();

    let card = build_broker_alert_card(&msg, &fmt);
    assert_eq!(
        card.prefix,
        format!("{} Ack lease expired after 2m:", fmt.unread_alert_prefix)
    );
    assert_eq!(card.badges.len(), 3);
    assert_eq!(card.badges[0].value, "agnes");
    assert_eq!(card.badges[1].value, "Deploy");
    assert_eq!(card.badges[2].value, "42");
    assert_eq!(card.suffix.as_deref(), Some("(still started, stale)"));
    assert!(card.body_lines.is_empty());

    let plain = format_inbound_plain_with_style(&msg, &fmt);
    assert_eq!(
        plain,
        "⏳ ❯ Ack lease expired after 2m: 🤖·agnes  🧵·\"Deploy\"  🔖·42 (still started, stale)"
    );

    // Multiline detail preserves lines verbatim.
    msg.body = "line 1\nline 2".to_owned();
    let multiline_card = build_ack_timeout_alert_card(&msg, &fmt);
    assert_eq!(multiline_card.body_lines, vec!["line 1", "line 2"]);

    // Partial metadata falls back gracefully without panicking.
    let partial = BTreeMap::from([
        (
            ALERT_META_KIND_KEY.to_owned(),
            ALERT_KIND_ACK_TIMEOUT.to_owned(),
        ),
        (
            ALERT_META_ORIGINAL_TO_SESSION_KEY.to_owned(),
            "agnes".to_owned(),
        ),
    ]);
    let fallback = build_broker_alert_card_parts(77, None, "stalled worker", &partial, &fmt);
    assert_eq!(
        fallback.prefix,
        format!("{} Ack lease expired:", fmt.unread_alert_prefix)
    );
    assert_eq!(fallback.badges.len(), 2);
    assert_eq!(fallback.badges[0].value, "agnes");
    assert_eq!(fallback.badges[1].value, "77");
    assert_eq!(fallback.suffix, None);
    assert_eq!(fallback.body_lines, vec!["stalled worker"]);

    // Tool-card JSON envelope (`build_inbound_card`) renders ack_timeout_alert via alert IR.
    let wait_envelope = serde_json::json!({
        "messages": [{
            "id": 99,
            "from_session": BROKER_SYSTEM_SESSION_ID,
            "to_session": "hank",
            "thread_id": "Deploy",
            "body": "Ack lease expired after 2m: message #42 to \"agnes\" is still started (recipient status: stale).",
            "metadata": meta.to_metadata(),
            "created_at": 1_700_000_000_000_i64,
            "delivered_at": 1_700_000_001_000_i64,
        }],
        "timed_out": false,
        "cancelled": false
    });
    let tool_rendered = format_tool_result_card(
        "wait",
        &wait_envelope,
        &fmt,
        RenderTarget::Plain,
        1_700_000_002_000,
    )
    .expect("tool card must render ack_timeout_alert");
    assert_eq!(
        tool_rendered,
        "⏳ ❯ Ack lease expired after 2m: 🤖·agnes  🧵·\"Deploy\"  🔖·42 (still started, stale)"
    );
}

#[test]
fn non_color_renderers_strip_ansi_from_badges_body_and_warnings_and_emit_zero_resets() {
    let fmt = shipped_display_format();
    let card = DisplayCard {
        prefix: fmt.inbound_prefix.clone(),
        badges: vec![
            badge(
                &fmt.session_emoji,
                "\x1b[31mpeer-a\x1b[0m",
                BadgeStyle::Code,
            ),
            badge(
                &fmt.thread_emoji,
                "\x1b]0;evil\x07\x1b[1;33mDeploy\x1b[0m",
                BadgeStyle::Quoted,
            ),
            badge(&fmt.sequence_emoji, "42", BadgeStyle::Code),
        ],
        suffix: Some("\x1b[35m(deduplicated)\x1b[0m".to_owned()),
        recipients: Some(CardRecipients {
            label: "Recipients",
            entries: vec![CardRecipient {
                session_id: "\x1b[36mpeer-b\x1b[0m".to_owned(),
                message_id: Some(43),
            }],
        }),
        body_lines: vec![
            "\x1b[31mred alert\x1b[0m and \x1b[32munclosed green payload that wraps across lines"
                .to_owned(),
        ],
        warnings: vec!["⚠️ \x1b[1;33mstale peer\x1b[0m".to_owned()],
        underline_when_empty: false,
    };

    let md = render_markdown(&card, &fmt, Some(40));
    let plain = render_plain(&card, &fmt);
    let no_color_term = render_terminal(&card, &fmt, false, Some(40));

    for (label, output) in [
        ("markdown", &md),
        ("plain", &plain),
        ("terminal(color:false)", &no_color_term),
    ] {
        assert!(
            !output.contains('\x1b'),
            "{label} must emit zero ANSI escapes:\n{output}"
        );
        assert!(output.contains("peer-a"), "{label} missing session");
        assert!(output.contains("Deploy"), "{label} missing thread");
        assert!(output.contains("peer-b"), "{label} missing recipient");
        assert!(output.contains("red alert"), "{label} missing body");
        assert!(output.contains("stale peer"), "{label} missing warning");
        assert!(output.contains("(deduplicated)"), "{label} missing suffix");
    }

    // Direct wrap_ansi_line_to_width with color: false strips escapes and emits zero \x1b[0m.
    let no_color_wrapped =
        wrap_ansi_line_to_width("\x1b[36munclosed colored text that wraps", 12, false);
    assert!(no_color_wrapped.len() >= 2);
    for line in &no_color_wrapped {
        assert!(!line.contains('\x1b'), "unexpected escape in {line:?}");
    }
    assert_eq!(
        wrap_ansi_line_to_width("\x1b[36mshort", 20, false),
        vec!["short"]
    );
}

#[test]
fn wrap_ansi_line_handles_compound_sgr_resets_and_extended_color_zero_params() {
    // `\x1b[0;32m` resets bold `\x1b[1m` and leaves only `\x1b[32m` active on wrapped lines.
    let compound = "\x1b[1mbold \x1b[0;32mgreen alpha beta gamma delta\x1b[0m";
    let wrapped = wrap_ansi_line_to_width(compound, 12, true);
    assert!(wrapped.len() >= 3, "expected wrap: {wrapped:?}");
    assert!(
        wrapped[1].starts_with("\x1b[32m"),
        "bold should be cleared by 0;32m, got {:?}",
        wrapped[1]
    );
    assert!(
        !wrapped[1].contains("\x1b[1m"),
        "stale bold leaked past 0;32m: {:?}",
        wrapped[1]
    );

    // Trailing reset `\x1b[1;31;0m` clears active SGR so subsequent lines emit no reopen/close.
    let trailing_reset = "\x1b[1;31;0mplain words wrapping onto second line";
    let wrapped_plain = wrap_ansi_line_to_width(trailing_reset, 15, true);
    assert!(wrapped_plain.len() >= 2);
    assert!(
        !wrapped_plain[1].contains('\x1b'),
        "trailing 0 in compound SGR should clear active state: {:?}",
        wrapped_plain
    );

    // Extended 256-color `38;5;0` (color index 0) must NOT be misread as an SGR reset.
    let black_256 = "\x1b[38;5;0mblack foreground alpha beta gamma\x1b[0m";
    let wrapped_black = wrap_ansi_line_to_width(black_256, 14, true);
    assert!(wrapped_black.len() >= 2);
    assert!(
        wrapped_black[1].starts_with("\x1b[38;5;0m"),
        "38;5;0m should carry over, got {:?}",
        wrapped_black[1]
    );
}

#[test]
fn markdown_escaping_sanitizes_pipes_backticks_and_newlines_across_tables_activity_and_badges() {
    use crate::core::model::{
        AckState, ActivitySnapshot, ConversationActivityRow, DeliveryState, MessageId,
        RecipientStatus, SessionId, TimestampMs, WaitingRequestRow,
    };

    let fmt = shipped_display_format();

    // 1. Sessions table Markdown escaping for vendor, workspace, conversation_id.
    let sessions_ir = build_sessions_table_with_options(
        &[SessionRow {
            session_id: "peer-1",
            vendor: "custom|vendor`1\nv2",
            unread_count: 2,
            workspace: "/tmp/a|b/`code`\nline2",
            conversation_id: Some("conv|id`with`ticks\nnext"),
        }],
        &fmt,
        true,
    );
    let md_sessions = render_table(&sessions_ir, &fmt, RenderTarget::Markdown);
    let data_lines: Vec<&str> = md_sessions
        .lines()
        .filter(|line| line.starts_with("| `peer-1`"))
        .collect();
    assert_eq!(
        data_lines.len(),
        1,
        "newlines in cells must not split table row:\n{md_sessions}"
    );
    let row_line = data_lines[0];
    assert!(row_line.contains(r"``custom\|vendor`1 v2``"), "{row_line}");
    assert!(
        row_line.contains(r"``/tmp/a\|b/`code` line2``"),
        "{row_line}"
    );
    assert!(
        row_line.contains(r"``conv\|id`with`ticks next``"),
        "{row_line}"
    );

    // 2. Activity snapshot Markdown escaping for thread_id.
    let ts = TimestampMs::new(1_700_000_000_000).unwrap();
    let snapshot = ActivitySnapshot {
        generated_at: ts,
        window_seconds: 3_600,
        waiting_only: false,
        conversations: vec![ConversationActivityRow {
            from_session: SessionId::parse("hank").unwrap(),
            to_session: SessionId::parse("agnes").unwrap(),
            thread_id: Some("deploy|prod `v1`\npart2".to_owned()),
            message_count: 1,
            latest_status: DeliveryState::Pending,
            last_activity_at: ts,
            idle_ms: 5_000,
        }],
        waiting_requests: vec![WaitingRequestRow {
            message_id: MessageId::new(7).unwrap(),
            from_session: SessionId::parse("hank").unwrap(),
            to_session: SessionId::parse("agnes").unwrap(),
            thread_id: Some("deploy|prod `v1`\npart2".to_owned()),
            delivery_state: DeliveryState::Pending,
            ack_state: AckState::Unacked,
            ack_expired: false,
            delivery_attempts: 1,
            waiting_ms: 5_000,
            recipient_status: RecipientStatus::Idle,
        }],
    };
    let md_activity = format_activity_snapshot(&snapshot, RenderTarget::Markdown);
    assert!(
        md_activity.contains(r"``deploy\|prod `v1` part2``"),
        "activity Markdown must escape pipe, backticks, and newline:\n{md_activity}"
    );
    assert_eq!(
        md_activity
            .lines()
            .filter(|l| l.contains("deploy\\|prod"))
            .count(),
        2
    );

    // 3. Message card header inline code span for thread_id with backticks and newlines.
    let card_md = format_message_with_style(
        &fmt.inbound_prefix,
        "peer-a",
        Some("check `foo`\nbar"),
        9,
        "body",
        &fmt,
        RenderTarget::Markdown,
    );
    let header_line = card_md.lines().next().unwrap();
    assert!(
        header_line.contains("``\"check `foo` bar\"``"),
        "thread badge must fence backticks and collapse newlines: {header_line}"
    );
}

#[test]
fn awareness_footer_normalizes_multiline_and_wide_thread_ids_and_tool_card_surfaces_send_and_session_states()
 {
    use crate::core::model::{MessageId, RecipientStatus, SessionId};
    use crate::core::query::{CallerAwareness, PendingOutboundSummary};

    let fmt = shipped_display_format();

    // 1. Awareness footer collapses newlines, strips ANSI, and caps width on thread_id.
    let long_thread = format!("\x1b[31mline1\nline2\r\n{}\x1b[0m", "segment-".repeat(12));
    let awareness = CallerAwareness {
        pending_outbound: vec![PendingOutboundSummary {
            message_id: MessageId::new(15).unwrap(),
            to_session: SessionId::parse("peer-a").unwrap(),
            thread_id: Some(long_thread),
            delivery_state: DeliveryState::Pending,
            age_seconds: 60,
            recipient_status: Some(RecipientStatus::Idle),
            unread_alert_in_seconds: None,
        }],
        pending_outbound_total: 1,
        pending_outbound_aged_total: None,
        pending_inbound_count: 0,
        resolved_outbound: Vec::new(),
    };
    let footer_ir = build_caller_awareness_footer(&awareness, &fmt).unwrap();
    let thread = footer_ir.outbound.as_ref().unwrap().items[0]
        .thread_id
        .as_deref()
        .unwrap();
    assert!(!thread.contains('\n') && !thread.contains('\r'));
    assert!(!thread.contains('\x1b'));
    assert!(thread.starts_with("line1 line2 segment-"));
    assert!(thread.ends_with('…'));
    assert!(display_width_str(thread) <= MAX_AWARENESS_THREAD_WIDTH);

    let rendered_footer = render_caller_awareness_footer(&footer_ir);
    assert_eq!(rendered_footer.lines().count(), 1);

    // 2. tool_card surfaces deduplicated and reply_timed_out on send envelopes.
    let dedup_view = build_tool_result_view(
        "send",
        &json!({
            "message": { "id": 51, "to_session": "peer-a", "thread_id": "Retry" },
            "deduplicated": true,
            "reply_timed_out": true
        }),
        &fmt,
        Some(1_700_000_000_000),
    )
    .unwrap();
    match dedup_view {
        DisplayView::Card(ref card) => {
            assert_eq!(card.suffix.as_deref(), Some("(deduplicated)"));
            assert_eq!(card.warnings, vec!["Timed out waiting for a reply."]);
        }
        other @ (DisplayView::CardBatch { .. } | DisplayView::Table(_)) => {
            panic!("expected Card, got {other:?}")
        }
    }

    // 3. tool_card preserves the Conversation column when any queried session carries one.
    let sessions_with_conv = build_tool_result_view(
        "query",
        &json!({
            "view": "sessions",
            "items": [
                {
                    "session_id": "agy-1",
                    "vendor": "antigravity",
                    "unread_count": 1,
                    "workspace": "repo",
                    "conversation_id": "conv-abc-123"
                },
                {
                    "session_id": "claude-1",
                    "vendor": "claude-code",
                    "unread_count": 0,
                    "workspace": "repo"
                }
            ]
        }),
        &fmt,
        None,
    )
    .unwrap();
    match sessions_with_conv {
        DisplayView::Table(ref table) => {
            let labels: Vec<&str> = table.columns.iter().map(|c| c.label).collect();
            assert_eq!(
                labels,
                vec!["Session", "Vendor", "Unread", "Workspace", "Conversation"]
            );
            assert_eq!(
                table.rows[0].conversation_id.as_deref(),
                Some("conv-abc-123")
            );
            assert_eq!(table.rows[1].conversation_id, None);
        }
        other @ (DisplayView::Card(_) | DisplayView::CardBatch { .. }) => {
            panic!("expected Table, got {other:?}")
        }
    }

    // 4. detect_terminal_table_target + RenderTarget::uses_color contract.
    assert_eq!(
        detect_terminal_table_target(true, false),
        RenderTarget::Terminal { color: true }
    );
    assert!(detect_terminal_table_target(true, false).uses_color());
    assert!(!detect_terminal_table_target(true, true).uses_color());
    assert!(!detect_terminal_table_target(false, false).uses_color());
    assert!(!RenderTarget::Markdown.uses_color());
    assert!(!RenderTarget::Plain.uses_color());

    // 5. tool_card appends resolved_outbound footer even when pending_outbound is empty
    //    and outbound_unread_footer is disabled (e.g. after an `⏳ ❯` unread-timeout alert).
    let outbound_disabled = DisplayFormat {
        outbound_unread_footer: false,
        ..fmt.clone()
    };
    let card_with_resolved = format_tool_result_card(
        "send",
        &json!({
            "message": { "id": 60, "to_session": "peer-b" },
            "caller_awareness": {
                "pending_outbound": [],
                "pending_outbound_total": 0,
                "pending_inbound_count": 0,
                "resolved_outbound": [
                    {
                        "message_id": 51,
                        "to_session": "github-config",
                        "thread_id": "\x1b[32mline1\nline2\x1b[0m",
                        "state": "delivered",
                        "waited_seconds": 102
                    },
                    {
                        "message_id": 52,
                        "to_session": "peer-c",
                        "state": "revoked"
                    }
                ]
            }
        }),
        &outbound_disabled,
        RenderTarget::Plain,
        1_700_000_000_000,
    )
    .unwrap();
    assert!(
        card_with_resolved.ends_with(
            "\n\n✅ Read: #51 → github-config: line1 line2 (after 1m 42s) | ↩️ Revoked: #52 → peer-c"
        ),
        "unexpected rendered card: {card_with_resolved:?}"
    );
}

#[test]
fn partition_aware_send_confirmation_and_unread_alert_cards_omit_false_stale_warnings() {
    use crate::core::model::ALERT_META_DELIVERY_STATE_KEY;

    let fmt = shipped_display_format();
    let now_ms = 1_796_574_012_000_i64;

    // 1. Outbound confirmation card with DeliveryState::QueuedForPeer renders `(queued_for_peer)`
    //    cleanly with zero warnings, while local Pending stays byte-identical.
    let local_card = build_outbound_confirmation_card_with_state(
        &fmt.outbound_prefix,
        "agnes",
        Some("Deploy"),
        12,
        DeliveryState::Pending,
        &fmt,
    );
    assert_eq!(
        local_card,
        build_outbound_confirmation_card(&fmt.outbound_prefix, "agnes", Some("Deploy"), 12, &fmt)
    );
    assert_eq!(local_card.suffix, None);

    let remote_card = build_outbound_confirmation_card_with_state(
        &fmt.outbound_prefix,
        "agnes@laptop-2",
        Some("Deploy"),
        42,
        DeliveryState::QueuedForPeer,
        &fmt,
    );
    assert_eq!(remote_card.suffix.as_deref(), Some("(queued_for_peer)"));
    assert!(remote_card.warnings.is_empty());
    assert_eq!(
        format_outbound_confirmation_with_state(
            &fmt.outbound_prefix,
            "agnes@laptop-2",
            Some("Deploy"),
            42,
            DeliveryState::QueuedForPeer,
            &fmt,
            RenderTarget::Plain,
        ),
        "📤 ❯❯❯ 🤖·agnes@laptop-2  🧵·\"Deploy\"  🔖·42 (queued_for_peer)"
    );
    assert_eq!(
        format_outbound_confirmation_with_state(
            &fmt.outbound_prefix,
            "agnes@laptop-2",
            None,
            42,
            DeliveryState::QueuedForPeer,
            &fmt,
            RenderTarget::Markdown,
        ),
        "📤 ❯❯❯ 🤖·`agnes@laptop-2`  🔖·`42` (queued_for_peer)"
    );

    // 2. tool_card `send` view surfaces `(queued_for_peer)` and suppresses misleading local warnings.
    let queued_send_view = build_tool_result_view(
        "send",
        &json!({
            "message": {
                "id": 42,
                "to_session": "agnes@laptop-2",
                "thread_id": "Sync",
                "state": "queued_for_peer"
            },
            "recipient_warning": "⚠️ peer is stale"
        }),
        &fmt,
        Some(now_ms),
    )
    .unwrap();
    match queued_send_view {
        DisplayView::Card(ref card) => {
            assert_eq!(card.suffix.as_deref(), Some("(queued_for_peer)"));
            assert!(
                card.warnings.is_empty(),
                "queued_for_peer confirmation card must never print misleading local stale warnings"
            );
        }
        other @ (DisplayView::CardBatch { .. } | DisplayView::Table(_)) => {
            panic!("expected Card, got {other:?}")
        }
    }

    let queued_dedup_view = build_tool_result_view(
        "send",
        &json!({
            "message": {
                "id": 42,
                "to_session": "agnes@laptop-2",
                "state": "queued_for_peer"
            },
            "deduplicated": true
        }),
        &fmt,
        Some(now_ms),
    )
    .unwrap();
    assert!(matches!(
        queued_dedup_view,
        DisplayView::Card(ref card)
            if card.suffix.as_deref() == Some("(queued_for_peer, deduplicated)")
    ));

    // 3. Unread-timeout alert card for `queued_for_peer` renders honest peer-partition wording
    //    and omits `recipient_status` from structured metadata.
    let queued_meta = UnreadTimeoutAlertMeta {
        original_message_id: MessageId::new(42).unwrap(),
        original_to_session: SessionId::parse("agnes@laptop-2").unwrap(),
        delivery_state: DeliveryState::QueuedForPeer,
        recipient_status: None,
        waited_seconds: 300,
    };
    let encoded_meta = queued_meta.to_metadata();
    assert_eq!(
        encoded_meta
            .get(ALERT_META_DELIVERY_STATE_KEY)
            .map(String::as_str),
        Some("queued_for_peer")
    );
    assert!(
        !encoded_meta.contains_key("agentelegraph.recipient_status"),
        "queued_for_peer unread alert metadata must not forge local recipient_status"
    );
    assert_eq!(
        UnreadTimeoutAlertMeta::from_metadata(&encoded_meta),
        Some(queued_meta)
    );

    let mut queued_alert = sample_message(
        99,
        BROKER_SYSTEM_SESSION_ID,
        Some("Sync"),
        "Unread after 5m: message #42 to \"agnes@laptop-2\" is still queued_for_peer; peer laptop-2 unreachable or buffered.",
    );
    queued_alert.metadata = encoded_meta;
    let queued_card = build_unread_alert_card(&queued_alert, &fmt);
    assert_eq!(
        queued_card.suffix.as_deref(),
        Some("(still queued_for_peer; peer laptop-2 unreachable or buffered)")
    );
    assert!(queued_card.body_lines.is_empty());
    assert_eq!(
        format_unread_alert(&queued_alert, &fmt, RenderTarget::Plain),
        "⏳ ❯ Unread after 5m: 🤖·agnes@laptop-2  🧵·\"Sync\"  🔖·42 (still queued_for_peer; peer laptop-2 unreachable or buffered)"
    );

    // 4. Remote post-ingest `pending` alert renders `(still pending on peer <node>)` without `stale`.
    let remote_pending_meta = UnreadTimeoutAlertMeta {
        original_message_id: MessageId::new(43).unwrap(),
        original_to_session: SessionId::parse("agnes@laptop-2").unwrap(),
        delivery_state: DeliveryState::Pending,
        recipient_status: None,
        waited_seconds: 120,
    };
    let mut remote_pending_alert = sample_message(
        100,
        BROKER_SYSTEM_SESSION_ID,
        None,
        "Unread after 2m: message #43 to \"agnes@laptop-2\" is still pending on peer laptop-2.",
    );
    remote_pending_alert.metadata = remote_pending_meta.to_metadata();
    assert_eq!(
        format_unread_alert(&remote_pending_alert, &fmt, RenderTarget::Plain),
        "⏳ ❯ Unread after 2m: 🤖·agnes@laptop-2  🔖·43 (still pending on peer laptop-2)"
    );
}

#[test]
fn remote_ack_timeout_alert_and_best_effort_revoke_cards_render_honestly() {
    use crate::core::model::AckTimeoutAlertMeta;

    let fmt = shipped_display_format();
    let now_ms = 1_796_574_012_000_i64;

    // 1. Remote `AckTimeoutAlertMeta` omits `recipient_status` and renders peer-aware wording.
    let remote_ack_meta = AckTimeoutAlertMeta {
        original_message_id: MessageId::new(77).unwrap(),
        original_to_session: SessionId::parse("agnes@laptop-2").unwrap(),
        ack_state: AckState::Started,
        recipient_status: None,
        waited_seconds: 120,
    };
    let encoded = remote_ack_meta.to_metadata();
    assert!(!encoded.contains_key("agentelegraph.recipient_status"));
    assert_eq!(
        AckTimeoutAlertMeta::from_metadata(&encoded),
        Some(remote_ack_meta)
    );

    let mut alert_msg = sample_message(
        101,
        BROKER_SYSTEM_SESSION_ID,
        Some("Deploy"),
        "Ack lease expired after 2m: message #77 to \"agnes@laptop-2\" is still started on peer laptop-2.",
    );
    alert_msg.metadata = encoded;
    let ack_card = build_ack_timeout_alert_card(&alert_msg, &fmt);
    assert_eq!(
        ack_card.suffix.as_deref(),
        Some("(still started on peer laptop-2)")
    );
    assert_eq!(
        format_broker_alert_plain_with_style(&alert_msg, &fmt),
        "⏳ ❯ Ack lease expired after 2m: 🤖·agnes@laptop-2  🧵·\"Deploy\"  🔖·77 (still started on peer laptop-2)"
    );

    // 2. `revoke` cards distinguish guaranteed local revoke vs best-effort remote revoke queued.
    assert_eq!(
        format_revoke_with_remote_style("agnes", 42, false, &fmt, RenderTarget::Plain),
        "↩️ ❯ 🤖·agnes  🔖·42 revoked"
    );
    assert_eq!(
        format_revoke_with_remote_style("agnes@laptop-2", 42, true, &fmt, RenderTarget::Plain),
        "↩️ ❯ 🤖·agnes@laptop-2  🔖·42 remote revoke queued (best-effort)"
    );
    assert_eq!(
        format_tool_result_card(
            "revoke",
            &json!({
                "message": { "id": 42, "to_session": "agnes@laptop-2" },
                "remote_revoke_queued": true
            }),
            &fmt,
            RenderTarget::Markdown,
            now_ms,
        ),
        Some("↩️ ❯ 🤖·`agnes@laptop-2`  🔖·`42` remote revoke queued (best-effort)".to_owned())
    );
}
