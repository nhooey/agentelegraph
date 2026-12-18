#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use std::collections::BTreeMap;

use crate::config::load_shipped_defaults;
use crate::core::harness::Harness;
use crate::core::model::{
    AckState, DeliveryStatus, MessageId, PeerSummary, SessionId, TimestampMs,
};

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
    }
}

#[test]
fn capability_maps_known_and_unknown_vendors() {
    assert_eq!(
        inbound_display_capability("claude-code"),
        InboundDisplayCapability::ProgrammaticChannelAndHook
    );
    assert_eq!(
        inbound_display_capability("Claude"),
        InboundDisplayCapability::ProgrammaticChannelAndHook
    );
    assert!(inbound_display_capability("claude-code").is_programmatic());

    assert_eq!(
        inbound_display_capability("opencode"),
        InboundDisplayCapability::ProgrammaticTuiToast
    );
    assert_eq!(
        inbound_display_capability("open-code"),
        InboundDisplayCapability::ProgrammaticTuiToast
    );
    assert!(inbound_display_capability("opencode").is_programmatic());

    assert_eq!(
        display_capability("antigravity"),
        DisplayCapability::ProgrammaticInlineMarkdown
    );
    assert_eq!(
        display_capability("agy"),
        DisplayCapability::ProgrammaticInlineMarkdown
    );
    assert!(display_capability("antigravity").is_programmatic());
    assert_eq!(display_capability("codex"), DisplayCapability::SkillEcho);
    assert_eq!(
        display_capability("custom-agent"),
        DisplayCapability::SkillEcho
    );
    assert_eq!(display_capability("   "), DisplayCapability::SkillEcho);
    assert!(!display_capability("codex").is_programmatic());
    assert!(!display_capability("unknown").is_programmatic());

    assert_eq!(
        ClientVendor::Known(Harness::Antigravity).display_capability(),
        DisplayCapability::ProgrammaticInlineMarkdown
    );
    assert_eq!(
        ClientVendor::Known(Harness::ClaudeCode).display_capability(),
        DisplayCapability::ProgrammaticChannelAndHook
    );
    assert_eq!(
        ClientVendor::Known(Harness::OpenCode).display_capability(),
        DisplayCapability::ProgrammaticTuiToast
    );
    assert_eq!(
        ClientVendor::Known(Harness::Codex).display_capability(),
        DisplayCapability::SkillEcho
    );

    // ProgrammaticRenderPolicy resolution across capabilities.
    assert!(
        !DisplayCapability::ProgrammaticInlineMarkdown
            .should_echo_rendered(ProgrammaticRenderPolicy::Auto)
    );
    assert!(
        DisplayCapability::ProgrammaticInlineMarkdown
            .should_echo_rendered(ProgrammaticRenderPolicy::Never)
    );
    assert!(DisplayCapability::SkillEcho.should_echo_rendered(ProgrammaticRenderPolicy::Auto));
    assert!(!DisplayCapability::SkillEcho.should_echo_rendered(ProgrammaticRenderPolicy::Always));
    assert!(
        DisplayCapability::ProgrammaticChannelAndHook
            .should_echo_rendered(ProgrammaticRenderPolicy::Never)
    );
}

#[test]
fn format_markdown_handles_single_line_multiline_and_thread_id() {
    let fmt = shipped_display_format();
    let single = sample_message(4, "agy-1", None, "Ready for review");
    let single_expected_header = "📩 ❮❮❮ 🤖·`agy-1`  🔖·`4`";
    let single_divider = "┄".repeat(strip_ansi_and_backticks_width(single_expected_header));
    assert_eq!(
        format_message_with_style(
            &fmt.inbound_prefix,
            single.from_session.as_str(),
            single.thread_id.as_deref(),
            single.id.as_i64(),
            &single.body,
            &fmt,
            RenderTarget::Markdown,
        ),
        format!("> {single_expected_header}\n> {single_divider}\n> Ready for review")
    );

    let threaded_multiline = sample_message(
        12,
        "claude-reviewer",
        Some("PR review"),
        "Line one\n\nLine three",
    );
    let threaded_header = "📩 ❮❮❮ 🤖·`claude-reviewer`  🧵·`\"PR review\"`  🔖·`12`";
    let threaded_divider = "┄".repeat(strip_ansi_and_backticks_width(threaded_header));
    assert_eq!(
        format_message_with_style(
            &fmt.inbound_prefix,
            threaded_multiline.from_session.as_str(),
            threaded_multiline.thread_id.as_deref(),
            threaded_multiline.id.as_i64(),
            &threaded_multiline.body,
            &fmt,
            RenderTarget::Markdown,
        ),
        format!("> {threaded_header}\n> {threaded_divider}\n> Line one\n>\n> Line three")
    );
}

#[test]
fn format_preserves_long_lines_newlines_empty_and_trailing_newlines_with_capped_rules() {
    let fmt = shipped_display_format();
    let long_line = "This single sentence is intentionally well over eighty characters long so we can verify that agentelegraph never hard-wraps or breaks sender lines.";
    assert!(long_line.len() > 80);
    let body = format!(
        "{long_line}\n\n  indented line\r\n- Bullet item staying on one line even past sixty columns\n```rust\nlet x = 1;\n```\n\n"
    );

    // Markdown emits pure `> ` blockquote cards with an inner divider and zero hard-wrapping.
    let rendered_markdown = format_message_with_style(
        &fmt.inbound_prefix,
        "ops",
        None,
        7,
        &body,
        &fmt,
        RenderTarget::Markdown,
    );
    let lines: Vec<&str> = rendered_markdown.lines().collect();
    let expected_md_header = "📩 ❮❮❮ 🤖·`ops`  🔖·`7`";
    let expected_ops_divider = "┄".repeat(strip_ansi_and_backticks_width(expected_md_header));
    assert_eq!(
        lines.len(),
        9,
        "must not invent stray trailing lines: {lines:?}"
    );
    assert_eq!(lines[0], format!("> {expected_md_header}"));
    assert_eq!(lines[1], format!("> {expected_ops_divider}"));
    assert_eq!(lines[2], format!("> {long_line}"));
    assert_eq!(lines[3], ">");
    assert_eq!(lines[4], ">   indented line");
    assert_eq!(
        lines[5],
        "> - Bullet item staying on one line even past sixty columns"
    );
    assert_eq!(lines[6], "> ```rust");
    assert_eq!(lines[7], "> let x = 1;");
    assert_eq!(lines[8], "> ```");
    assert!(!rendered_markdown.contains('╭'));
    assert!(!rendered_markdown.contains('├'));
    assert!(!rendered_markdown.contains('╰'));
    assert!(!rendered_markdown.contains('╮'));

    let ops_card = MessageCard {
        prefix: &fmt.inbound_prefix,
        peer_session: "ops",
        thread_id: None,
        id: 7,
        sent_age: None,
        body: long_line,
    };

    // Wide known terminal (>= 120) caps closed box width at rule_max_width (120 columns) and wraps body lines.
    let rendered_wide = format_message_card(
        &ops_card,
        &CardRenderContext {
            fmt: &fmt,
            target: RenderTarget::Terminal { color: false },
            terminal_width: Some(160),
        },
    );
    let wide_lines: Vec<&str> = rendered_wide.lines().collect();
    assert_eq!(wide_lines[0], format!("╭{}╮", "─".repeat(118)));
    assert!(wide_lines[1].starts_with("│ 📩 ❮❮❮ 🤖·ops  🔖·7"));
    assert_eq!(wide_lines[2], format!("├{}┤", "─".repeat(118)));
    assert_eq!(
        wide_lines.last().copied(),
        Some(format!("╰{}╯", "─".repeat(118))).as_deref()
    );
    assert!(
        wide_lines.len() >= 6,
        "long line must wrap inside 120-col box: {wide_lines:?}"
    );
    for box_line in &wide_lines {
        assert_eq!(
            display_width_str(box_line),
            120,
            "misaligned row: {box_line:?}"
        );
    }

    // Known terminal width between 80 and 120 (e.g. 95) renders a 95-col closed box.
    let rendered_medium = format_message_card(
        &ops_card,
        &CardRenderContext {
            fmt: &fmt,
            target: RenderTarget::Terminal { color: false },
            terminal_width: Some(95),
        },
    );
    let medium_lines: Vec<&str> = rendered_medium.lines().collect();
    assert_eq!(medium_lines[0], format!("╭{}╮", "─".repeat(93)));
    assert_eq!(medium_lines[2], format!("├{}┤", "─".repeat(93)));
    assert_eq!(
        medium_lines.last().copied(),
        Some(format!("╰{}╯", "─".repeat(93))).as_deref()
    );
    for box_line in &medium_lines {
        assert_eq!(
            display_width_str(box_line),
            95,
            "misaligned row: {box_line:?}"
        );
    }

    // Narrow known terminal (< 80) shrinks closed box to detected_width so lines never overflow.
    let rendered_narrow = format_message_card(
        &ops_card,
        &CardRenderContext {
            fmt: &fmt,
            target: RenderTarget::Terminal { color: false },
            terminal_width: Some(46),
        },
    );
    let narrow_lines: Vec<&str> = rendered_narrow.lines().collect();
    assert_eq!(narrow_lines[0], format!("╭{}╮", "─".repeat(44)));
    assert_eq!(narrow_lines[2], format!("├{}┤", "─".repeat(44)));
    assert_eq!(
        narrow_lines.last().copied(),
        Some(format!("╰{}╯", "─".repeat(44))).as_deref()
    );
    for box_line in &narrow_lines {
        assert_eq!(
            display_width_str(box_line),
            46,
            "misaligned row: {box_line:?}"
        );
    }

    // Unframed header underline also respects unknown (80), max (120), and narrow detected widths.
    let unframed = DisplayFormat {
        frame_body: false,
        underline_headers: true,
        ..fmt.clone()
    };
    let unframed_unknown = format_message_card(
        &MessageCard {
            prefix: &unframed.inbound_prefix,
            peer_session: "ops",
            thread_id: None,
            id: 7,
            sent_age: None,
            body: "Body\n",
        },
        &CardRenderContext {
            fmt: &unframed,
            target: RenderTarget::Terminal { color: false },
            terminal_width: None,
        },
    );
    assert_eq!(
        unframed_unknown,
        format!("📩 ❮❮❮ 🤖·ops  🔖·7\n{}\nBody", "─".repeat(80))
    );
    let unframed_body_card = MessageCard {
        prefix: &unframed.inbound_prefix,
        peer_session: "ops",
        thread_id: None,
        id: 7,
        sent_age: None,
        body: "Body",
    };
    let unframed_wide = format_message_card(
        &unframed_body_card,
        &CardRenderContext {
            fmt: &unframed,
            target: RenderTarget::Terminal { color: false },
            terminal_width: Some(160),
        },
    );
    assert_eq!(
        unframed_wide,
        format!("📩 ❮❮❮ 🤖·ops  🔖·7\n{}\nBody", "─".repeat(120))
    );
    let unframed_narrow = format_message_card(
        &unframed_body_card,
        &CardRenderContext {
            fmt: &unframed,
            target: RenderTarget::Markdown,
            terminal_width: Some(52),
        },
    );
    assert_eq!(
        unframed_narrow,
        format!("📩 ❮❮❮ 🤖·`ops`  🔖·`7`  \n{}  \nBody", "─".repeat(52))
    );

    // Empty or whitespace-only bodies produce header/underline only without inventing card frames.
    assert_eq!(
        format_message_with_style(
            &fmt.inbound_prefix,
            "ops",
            None,
            7,
            "",
            &fmt,
            RenderTarget::Terminal { color: false },
        ),
        format!("📩 ❮❮❮ 🤖·ops  🔖·7\n{}", "─".repeat(80))
    );
    assert_eq!(
        format_message_with_style(
            &fmt.inbound_prefix,
            "ops",
            None,
            7,
            "  \n\t\n",
            &fmt,
            RenderTarget::Plain,
        ),
        "📩 ❮❮❮ 🤖·ops  🔖·7"
    );
}

#[test]
fn format_terminal_closed_box_wraps_words_paragraphs_and_long_urls_with_right_alignment() {
    let fmt = shipped_display_format();
    let url = "https://example.com/very/long/unbroken/path/segment/that/exceeds/forty/columns";
    let body = format!(
        "First paragraph has several words that wrap cleanly at the terminal width.\n\n{url}\n\nShort line."
    );

    for width in [40u16, 80u16] {
        let rendered = format_message_card(
            &MessageCard {
                prefix: &fmt.outbound_prefix,
                peer_session: "reviewer-agy",
                thread_id: Some("Wrap test"),
                id: 21,
                sent_age: None,
                body: &body,
            },
            &CardRenderContext {
                fmt: &fmt,
                target: RenderTarget::Terminal { color: false },
                terminal_width: Some(width),
            },
        );
        let lines: Vec<&str> = rendered.lines().collect();
        let expected_width = usize::from(width);
        assert_eq!(lines[0], format!("╭{}╮", "─".repeat(expected_width - 2)));
        assert_eq!(
            lines.last().copied(),
            Some(format!("╰{}╯", "─".repeat(expected_width - 2))).as_deref()
        );

        let divider_line = format!("├{}┤", "─".repeat(expected_width - 2));
        let divider_idx = lines
            .iter()
            .position(|&row| row == divider_line)
            .expect("terminal closed box must include header/body divider");
        assert!(divider_idx >= 2, "header must occupy at least one row");

        for row in &lines {
            assert_eq!(
                display_width_str(row),
                expected_width,
                "right border misaligned for width {width}: {row:?}"
            );
        }

        let body_rows = &lines[divider_idx + 1..lines.len() - 1];
        for row in body_rows {
            assert!(row.starts_with("│ "), "missing left border: {row:?}");
            assert!(row.ends_with(" │"), "missing right border: {row:?}");
        }

        // Blank lines between paragraphs must be preserved as empty padded rows.
        let empty_row = format!("│{}│", " ".repeat(expected_width - 2));
        let empty_count = body_rows.iter().filter(|&&row| row == empty_row).count();
        assert_eq!(
            empty_count, 2,
            "expected two preserved blank paragraph rows for width {width}: {body_rows:?}"
        );

        // Reassembling non-blank rows must preserve the full broken URL with zero data loss.
        let joined_inner: String = body_rows
            .iter()
            .map(|row| {
                row.trim_start_matches("│ ")
                    .trim_end_matches(" │")
                    .trim_end()
            })
            .collect::<Vec<_>>()
            .join("");
        assert!(
            joined_inner.contains(url),
            "broken URL must preserve every character: {joined_inner:?}"
        );
    }

    // ANSI-colored terminal boxes align identically (including wrapped colored headers) once ANSI escapes are stripped.
    let colored = format_message_card(
        &MessageCard {
            prefix: &fmt.outbound_prefix,
            peer_session: "reviewer-agy",
            thread_id: Some("Wrap test with long colored thread"),
            id: 22,
            sent_age: None,
            body: &body,
        },
        &CardRenderContext {
            fmt: &fmt,
            target: RenderTarget::Terminal { color: true },
            terminal_width: Some(40),
        },
    );
    let colored_lines: Vec<&str> = colored.lines().collect();
    assert_eq!(
        colored_lines[0],
        format!("\x1b[2m╭{}╮\x1b[0m", "─".repeat(38))
    );
    assert!(
        colored_lines
            .iter()
            .any(|&line| line == format!("\x1b[2m├{}┤\x1b[0m", "─".repeat(38))),
        "colored box must include dimmed divider: {colored_lines:?}"
    );
    for box_line in &colored_lines {
        assert_eq!(
            visible_width_ansi(box_line),
            40,
            "colored box row misaligned: {box_line:?}"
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
fn format_outbound_registration_and_sessions_markdown_match_canonical_templates() {
    let fmt = shipped_display_format();
    let single = sample_message(4, "agy-1", None, "Ready for review");
    let single_header = "📤 ❯❯❯ 🤖·`receiver`  🔖·`4`";
    let single_divider = "┄".repeat(strip_ansi_and_backticks_width(single_header));
    assert_eq!(
        format_message_with_style(
            &fmt.outbound_prefix,
            single.to_session.as_str(),
            single.thread_id.as_deref(),
            single.id.as_i64(),
            &single.body,
            &fmt,
            RenderTarget::Markdown,
        ),
        format!("> {single_header}\n> {single_divider}\n> Ready for review")
    );

    let threaded = sample_message(12, "agy-1", Some("PR review"), "Line one\nLine two");
    let threaded_header = "📤 ❯❯❯ 🤖·`receiver`  🧵·`\"PR review\"`  🔖·`12`";
    let threaded_divider = "┄".repeat(strip_ansi_and_backticks_width(threaded_header));
    assert_eq!(
        format_message_with_style(
            &fmt.outbound_prefix,
            threaded.to_session.as_str(),
            threaded.thread_id.as_deref(),
            threaded.id.as_i64(),
            &threaded.body,
            &fmt,
            RenderTarget::Markdown,
        ),
        format!("> {threaded_header}\n> {threaded_divider}\n> Line one\n> Line two")
    );

    assert_eq!(
        format_registration_with_style(
            "agy-main",
            RegisterMode::Listen,
            &fmt,
            RenderTarget::Markdown
        ),
        "📡 ❯ 🤖·`agy-main` listening for inbound messages"
    );
    assert_eq!(
        format_registration_with_style(
            "agy-main",
            RegisterMode::OnDemand,
            &fmt,
            RenderTarget::Markdown
        ),
        "📡 ❯ 🤖·`agy-main` registered, check inbox on demand"
    );
    assert_eq!(
        format_registration_with_style(
            "agy-main",
            RegisterMode::SendOnly,
            &fmt,
            RenderTarget::Markdown
        ),
        "📡 ❯ 🤖·`agy-main` registered, send-only"
    );
    assert_eq!(
        format_registration_with_style_and_duration(
            "agentelegraph",
            RegisterMode::Listen,
            Some(4_200),
            &fmt,
            RenderTarget::Markdown
        ),
        "📡 ❯ 🤖·`agentelegraph` listening for inbound messages (4s)"
    );
    assert_eq!(
        format_registration_with_style_and_duration(
            "agentelegraph",
            RegisterMode::Listen,
            None,
            &fmt,
            RenderTarget::Markdown
        ),
        "📡 ❯ 🤖·`agentelegraph` listening for inbound messages"
    );

    assert_eq!(
        format_sessions_with_style(&[], &fmt, RenderTarget::Markdown),
        "📋 ❯ 🤖·`0`"
    );

    let peer = PeerSummary {
        session_id: SessionId::parse("claude-1").unwrap(),
        vendor: ClientVendor::Known(Harness::ClaudeCode),
        workspace: "agentelegraph".to_owned(),
        description: Some("reviewer".to_owned()),
        supports_claude_channel: true,
        mode: RegisterMode::Listen,
        registered_at: TimestampMs::new(1000).unwrap(),
        last_seen_at: TimestampMs::new(2000).unwrap(),
        unread_count: 2,
    };
    let rows = [SessionRow::from(&peer)];
    assert_eq!(
        format_sessions_with_style(&rows, &fmt, RenderTarget::Markdown),
        "📋 ❯ 🤖·`1`\n\n| Session | Vendor | Unread | Workspace |\n| --- | --- | ---: | --- |\n| `claude-1` | `claude-code` | 2 | `agentelegraph` |"
    );
}

#[test]
fn format_plain_handles_optional_thread_id_and_multiline_body() {
    let fmt = shipped_display_format();
    let simple = sample_message(5, "codex-1", None, "Build succeeded");
    assert_eq!(
        format_inbound_plain_with_style(&simple, &fmt),
        "📩 ❮❮❮ 🤖·codex-1  🔖·5\nBuild succeeded"
    );

    let threaded = sample_message(9, "agy-main", Some("CI run"), "Checks green\nAll 42 passed");
    assert_eq!(
        format_inbound_plain_with_style(&threaded, &fmt),
        "📩 ❮❮❮ 🤖·agy-main  🧵·\"CI run\"  🔖·9\nChecks green\nAll 42 passed"
    );

    let blank_thread = sample_message(10, "agy-main", Some("   "), "Blank thread ignored");
    assert_eq!(
        format_inbound_plain_with_style(&blank_thread, &fmt),
        "📩 ❮❮❮ 🤖·agy-main  🔖·10\nBlank thread ignored"
    );
}

#[test]
fn format_batch_plain_summaries_returns_none_for_empty_and_joins_multiple() {
    let fmt = shipped_display_format();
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
        format_inbound_batch_plain_summaries_with_style(&summaries, &fmt),
        Some(
            "📩 ❮❮❮ 🤖·agy-1  🔖·1\nFirst\n📩 ❮❮❮ 🤖·codex-1  🧵·\"Round-trip check\"  🔖·2\nSecond"
                .to_owned()
        )
    );

    let custom_fmt = DisplayFormat {
        inbound_prefix: "IN".to_owned(),
        session_emoji: "@".to_owned(),
        thread_emoji: "#".to_owned(),
        sequence_emoji: "id=".to_owned(),
        field_connector: "".to_owned(),
        group_separator: " | ".to_owned(),
        quote_thread: false,
        frame_body: true,
        ..fmt
    };
    assert_eq!(
        format_inbound_plain_with_style(&m2, &custom_fmt),
        "IN @codex-1 | #Round-trip check | id=2\nSecond"
    );
}

#[test]
fn detect_render_target_respects_mode_tty_agent_context_and_no_color() {
    assert_eq!(
        detect_render_target(PreviewMode::Markdown, true, false, false),
        RenderTarget::Markdown
    );
    assert_eq!(
        detect_render_target(PreviewMode::Terminal, false, true, false),
        RenderTarget::Terminal { color: true }
    );
    assert_eq!(
        detect_render_target(PreviewMode::Terminal, true, false, true),
        RenderTarget::Terminal { color: false }
    );
    assert_eq!(
        detect_render_target(PreviewMode::Auto, true, true, false),
        RenderTarget::Markdown
    );
    assert_eq!(
        detect_render_target(PreviewMode::Auto, false, false, false),
        RenderTarget::Markdown
    );
    assert_eq!(
        detect_render_target(PreviewMode::Auto, true, false, false),
        RenderTarget::Terminal { color: true }
    );
    assert_eq!(
        detect_render_target(PreviewMode::Auto, true, false, true),
        RenderTarget::Terminal { color: false }
    );
}

#[test]
fn style_formatters_and_example_exchange_cover_markdown_and_terminal_targets() {
    let fmt = shipped_display_format();

    let unframed = DisplayFormat {
        underline_headers: false,
        frame_body: false,
        quote_thread: false,
        ..fmt.clone()
    };
    let unframed_header = "📩 ❮❮❮ 🤖·`agy-1`  🧵·`PR review`  🔖·`7`";
    assert_eq!(
        format_message_with_style(
            &unframed.inbound_prefix,
            "agy-1",
            Some("PR review"),
            7,
            "Line one\nLine two",
            &unframed,
            RenderTarget::Markdown,
        ),
        format!("{unframed_header}\n\nLine one\nLine two")
    );

    let md_preview = render_example_exchange(&fmt, RenderTarget::Markdown);
    assert!(md_preview.contains("### 🧭 1. Registering & parking listener"));
    assert!(md_preview.contains("📡 ❯ 🤖·`agentelegraph` listening for inbound messages"));
    assert!(
        md_preview.contains("> 📤 ❯❯❯ 🤖·`reviewer-agy`  🧵·`\"Round-trip check\"`  🔖·`12`\n> ┄")
    );
    assert!(md_preview.contains(
        "> 📩 ❮❮❮ 🤖·`reviewer-agy`  🧵·`\"Round-trip check\"`  🔖·`13`  🕒·`just now`\n> ┄"
    ));
    assert!(md_preview.contains("> 📩 ❮❮❮ 🤖·`ops-agent`  🔖·`14`  🕒·`2m 15s ago`\n> ┄"));
    assert!(!md_preview.contains("╭─"));
    assert!(!md_preview.contains("├─"));
    assert!(!md_preview.contains("╰─"));
    assert!(!md_preview.contains('▁'));
    assert!(md_preview.contains("📋 ❯ 🤖·`3`"));
    assert!(!md_preview.contains('\x1b'));

    let term_color = render_example_exchange(&fmt, RenderTarget::Terminal { color: true });
    assert!(term_color.contains("\x1b[36m\"Round-trip check\"\x1b[0m"));
    assert!(term_color.contains("┌"));
    assert!(term_color.contains("┘"));

    let term_plain = render_example_exchange(&fmt, RenderTarget::Terminal { color: false });
    assert!(!term_plain.contains('\x1b'));
    assert!(term_plain.contains("┌"));
    assert!(term_plain.contains("┘"));
    assert!(term_plain.contains(&format!("╭{}╮", "─".repeat(78))));
    assert!(term_plain.contains(&format!("├{}┤", "─".repeat(78))));
    assert!(term_plain.contains(&format!("╰{}╯", "─".repeat(78))));

    let term_narrow =
        render_example_exchange_with_width(&fmt, RenderTarget::Terminal { color: false }, Some(54));
    assert!(term_narrow.contains(&format!("╭{}╮", "─".repeat(52))));
    assert!(term_narrow.contains(&format!("├{}┤", "─".repeat(52))));
    assert!(term_narrow.contains(&format!("╰{}╯", "─".repeat(52))));

    let term_wide = render_example_exchange_with_width(
        &fmt,
        RenderTarget::Terminal { color: false },
        Some(160),
    );
    assert!(term_wide.contains(&format!("╭{}╮", "─".repeat(118))));
    assert!(term_wide.contains(&format!("├{}┤", "─".repeat(118))));
    assert!(term_wide.contains(&format!("╰{}╯", "─".repeat(118))));
}

#[test]
fn format_inbound_message_includes_relative_send_age_across_targets() {
    let fmt = shipped_display_format();
    let created = TimestampMs::new(1_796_574_000_000).unwrap();

    let cases = [
        (0_i64, "just now"),
        (45_000, "45s ago"),
        ((5 * 60 + 10) * 1000, "5m 10s ago"),
        ((2 * 3600 + 3 * 60) * 1000, "2h 3m ago"),
    ];

    for (delta_ms, expected_age) in cases {
        let delivered = TimestampMs::new(created.as_i64() + delta_ms).unwrap();
        let mut msg = sample_message(57, "claude-reviewer", Some("PR review"), "Looks good.");
        msg.created_at = created;
        msg.status = DeliveryStatus::Delivered { at: delivered };

        let expected_md_header = format!(
            "📩 ❮❮❮ 🤖·`claude-reviewer`  🧵·`\"PR review\"`  🔖·`57`  🕒·`{expected_age}`"
        );
        let expected_md_divider = "┄".repeat(strip_ansi_and_backticks_width(&expected_md_header));
        assert_eq!(
            format_inbound_message_with_style(&msg, delivered, &fmt, RenderTarget::Markdown, None,),
            format!("> {expected_md_header}\n> {expected_md_divider}\n> Looks good.")
        );

        let terminal = format_inbound_message_with_style(
            &msg,
            delivered,
            &fmt,
            RenderTarget::Terminal { color: false },
            Some(40),
        );
        let term_lines: Vec<&str> = terminal.lines().collect();
        assert_eq!(term_lines[0], format!("╭{}╮", "─".repeat(38)));
        assert!(
            terminal.contains(expected_age),
            "terminal box must contain send age {expected_age}: {terminal:?}"
        );
        assert!(
            term_lines.contains(&format!("├{}┤", "─".repeat(38)).as_str()),
            "terminal box must contain divider: {term_lines:?}"
        );
        for row in &term_lines {
            assert_eq!(display_width_str(row), 40, "misaligned row: {row:?}");
        }

        assert_eq!(
            format_inbound_plain_with_style(&msg, &fmt),
            format!(
                "📩 ❮❮❮ 🤖·claude-reviewer  🧵·\"PR review\"  🔖·57  🕒·{expected_age}\nLooks good."
            )
        );
    }

    // When delivered_at is None, format_inbound_message_with_style falls back to `now`.
    let mut pending = sample_message(58, "ops-agent", None, "Pending delivery");
    pending.created_at = created;
    pending.status = DeliveryStatus::Pending;
    let now = TimestampMs::new(created.as_i64() + 12_000).unwrap();
    let pending_header = "📩 ❮❮❮ 🤖·`ops-agent`  🔖·`58`  🕒·`12s ago`";
    let pending_divider = "┄".repeat(strip_ansi_and_backticks_width(pending_header));
    assert_eq!(
        format_inbound_message_with_style(&pending, now, &fmt, RenderTarget::Markdown, None),
        format!("> {pending_header}\n> {pending_divider}\n> Pending delivery")
    );
}

#[test]
fn format_relative_age_and_utc_timestamp_match_known_values() {
    assert_eq!(
        format_utc_timestamp(TimestampMs::new(0).unwrap()),
        "1970-01-01 00:00:00 UTC"
    );
    assert_eq!(
        format_utc_timestamp(TimestampMs::new(1_704_067_199_999).unwrap()),
        "2023-12-31 23:59:59 UTC"
    );
    assert_eq!(
        format_utc_timestamp(TimestampMs::new(1_704_067_200_000).unwrap()),
        "2024-01-01 00:00:00 UTC"
    );
    assert_eq!(
        format_utc_timestamp(TimestampMs::new(1_709_251_199_000).unwrap()),
        "2024-02-29 23:59:59 UTC"
    );
    assert_eq!(
        format_utc_timestamp(TimestampMs::new(1_709_251_199_999).unwrap()),
        "2024-02-29 23:59:59 UTC"
    );
    assert_eq!(
        format_utc_timestamp(TimestampMs::new(1_796_574_000_000).unwrap()),
        "2026-12-06 16:20:00 UTC"
    );

    let base = TimestampMs::new(1_796_574_000_000).unwrap();
    assert_eq!(
        format_relative_age(TimestampMs::new(base.as_i64() + 3_000).unwrap(), base),
        "just now"
    );
    assert_eq!(
        format_relative_age(TimestampMs::new(base.as_i64() + 45_000).unwrap(), base),
        "45s ago"
    );
    assert_eq!(
        format_relative_age(TimestampMs::new(base.as_i64() + 180_000).unwrap(), base),
        "3m ago"
    );
    assert_eq!(
        format_relative_age(TimestampMs::new(base.as_i64() + 192_000).unwrap(), base),
        "3m 12s ago"
    );
    assert_eq!(
        format_relative_age(
            TimestampMs::new(base.as_i64() + (2 * 3600 + 14 * 60) * 1000).unwrap(),
            base
        ),
        "2h 14m ago"
    );
    assert_eq!(
        format_relative_age(
            TimestampMs::new(base.as_i64() + (3 * 86_400 + 5 * 3600) * 1000).unwrap(),
            base
        ),
        "3d 5h ago"
    );
}

#[test]
fn format_recipient_warning_and_revoke_match_expected_templates() {
    let fmt = shipped_display_format();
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
            "⚠️ 🤖·peer-a is not active (last seen 2h 14m ago · 2026-12-06 16:20:00 UTC) — message queued; call revoke_message to cancel."
                .to_owned()
        )
    );
    assert_eq!(
        format_revoke_with_style("peer-a", 42, &fmt, RenderTarget::Markdown),
        "↩️ ❯ 🤖·`peer-a`  🔖·`42` revoked"
    );
}

#[test]
fn format_multi_message_preserves_newlines_bounds_rules_and_supports_dry_run() {
    let fmt = shipped_display_format();
    let long_line = "This line is intentionally longer than eighty characters to verify multi-recipient cards preserve newlines verbatim without hard wrapping.";
    let body = format!("{long_line}\n\n- second line\n");
    let items = [
        MultiRecipientItem {
            session_id: "worker-1",
            message_id: Some(10),
        },
        MultiRecipientItem {
            session_id: "worker-2",
            message_id: Some(11),
        },
    ];

    let rendered = format_multi_message_with_style(
        &fmt.outbound_prefix,
        &items,
        Some("Deploy sync"),
        &body,
        false,
        &fmt,
        RenderTarget::Markdown,
    );
    let lines: Vec<&str> = rendered.lines().collect();
    let multi_header = "📤 ❯❯❯ 🤖·`2 recipients`  🧵·`\"Deploy sync\"`  🔖·`10, 11`";
    let multi_recipients = "Recipients: `worker-1` (#10), `worker-2` (#11)";
    let multi_divider_width = strip_ansi_and_backticks_width(multi_header)
        .max(strip_ansi_and_backticks_width(multi_recipients));
    let multi_divider = "┄".repeat(multi_divider_width);
    assert_eq!(lines[0], format!("> {multi_header}"));
    assert_eq!(lines[1], format!("> {multi_recipients}"));
    assert_eq!(lines[2], format!("> {multi_divider}"));
    assert_eq!(lines[3], format!("> {long_line}"));
    assert_eq!(lines[4], ">");
    assert_eq!(lines[5], "> - second line");

    let term_multi = format_multi_message_card(
        &MultiMessageCard {
            prefix: &fmt.outbound_prefix,
            recipients: &items,
            thread_id: Some("Deploy sync"),
            body: &body,
            dry_run: false,
        },
        &CardRenderContext {
            fmt: &fmt,
            target: RenderTarget::Terminal { color: false },
            terminal_width: Some(50),
        },
    );
    let term_lines: Vec<&str> = term_multi.lines().collect();
    assert_eq!(term_lines[0], format!("╭{}╮", "─".repeat(48)));
    assert!(term_lines.contains(&format!("├{}┤", "─".repeat(48)).as_str()));
    assert_eq!(
        term_lines.last().copied(),
        Some(format!("╰{}╯", "─".repeat(48))).as_deref()
    );
    for box_line in &term_lines {
        assert_eq!(display_width_str(box_line), 50);
    }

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
    let dry_rendered = format_multi_message_with_style(
        &fmt.outbound_prefix,
        &dry_items,
        None,
        "Preview only",
        true,
        &fmt,
        RenderTarget::Markdown,
    );
    let dry_header = "📤 ❯❯❯ [dry-run] 🤖·`2 recipients`";
    let dry_matched = "Matched: `worker-1`, `worker-2`";
    let dry_divider = "┄".repeat(
        strip_ansi_and_backticks_width(dry_header).max(strip_ansi_and_backticks_width(dry_matched)),
    );
    assert_eq!(
        dry_rendered,
        format!("> {dry_header}\n> {dry_matched}\n> {dry_divider}\n> Preview only")
    );
}

#[test]
fn markdown_blockquote_card_divider_aligns_with_header_and_respects_caps() {
    let fmt = shipped_display_format();

    let md = format_message_with_style(
        &fmt.outbound_prefix,
        "reviewer-agy",
        Some("PR #42"),
        19,
        "Ready",
        &fmt,
        RenderTarget::Markdown,
    );
    let term_plain = format_message_with_style(
        &fmt.outbound_prefix,
        "reviewer-agy",
        Some("PR #42"),
        19,
        "Ready",
        &fmt,
        RenderTarget::Terminal { color: false },
    );
    let term_color = format_message_with_style(
        &fmt.outbound_prefix,
        "reviewer-agy",
        Some("PR #42"),
        19,
        "Ready",
        &fmt,
        RenderTarget::Terminal { color: true },
    );
    let plain = format_message_with_style(
        &fmt.outbound_prefix,
        "reviewer-agy",
        Some("PR #42"),
        19,
        "Ready",
        &fmt,
        RenderTarget::Plain,
    );

    let md_lines: Vec<&str> = md.lines().collect();
    let header_body = md_lines[0]
        .strip_prefix("> ")
        .expect("header must be inside blockquote");
    let divider_body = md_lines[1]
        .strip_prefix("> ")
        .expect("divider must be inside blockquote");
    let header_width = strip_ansi_and_backticks_width(header_body);
    assert_eq!(divider_body, "┄".repeat(header_width));
    assert_eq!(display_width_str(divider_body), header_width);
    assert_eq!(md_lines[2], "> Ready");
    assert!(!md.contains('╭') && !md.contains('├') && !md.contains('╰'));

    // Terminal boxes contain header + divider + body inside closed borders; Plain stays compact.
    assert!(term_plain.starts_with('╭') && term_plain.contains("\n├"));
    assert!(term_color.starts_with("\x1b[2m╭") && term_color.contains("\n\x1b[2m├"));
    assert!(!plain.contains('╭') && !plain.contains('├') && !plain.contains('▁'));

    // Narrow terminal width shrinks the closed terminal box and wraps the header cleanly.
    let narrow = format_message_card(
        &MessageCard {
            prefix: &fmt.outbound_prefix,
            peer_session: "reviewer-agy",
            thread_id: Some("PR #42"),
            id: 19,
            sent_age: None,
            body: "Ready",
        },
        &CardRenderContext {
            fmt: &fmt,
            target: RenderTarget::Terminal { color: false },
            terminal_width: Some(24),
        },
    );
    assert_eq!(
        narrow.lines().next(),
        Some(format!("╭{}╮", "─".repeat(22)).as_str())
    );
    for row in narrow.lines() {
        assert_eq!(display_width_str(row), 24, "misaligned narrow row: {row:?}");
    }

    // Header wider than rule_fallback_width (80) but narrower than rule_max_width - 2 (118)
    // matches its full visible width, and caps at rule_max_width - 2 (118).
    let medium_thread = "a".repeat(70);
    let medium_md = format_message_with_style(
        &fmt.outbound_prefix,
        "reviewer-agy",
        Some(&medium_thread),
        19,
        "Ready",
        &fmt,
        RenderTarget::Markdown,
    );
    let medium_lines: Vec<&str> = medium_md.lines().collect();
    let medium_width = strip_ansi_and_backticks_width(medium_lines[0].strip_prefix("> ").unwrap());
    assert!(medium_width > 80 && medium_width < 118);
    assert_eq!(medium_lines[1], format!("> {}", "┄".repeat(medium_width)));

    let huge_thread = "b".repeat(140);
    let capped_md = format_message_with_style(
        &fmt.outbound_prefix,
        "reviewer-agy",
        Some(&huge_thread),
        19,
        "Ready",
        &fmt,
        RenderTarget::Markdown,
    );
    let capped_lines: Vec<&str> = capped_md.lines().collect();
    assert_eq!(capped_lines[1], format!("> {}", "┄".repeat(118)));

    let tight = DisplayFormat {
        rule_max_width: 45,
        ..fmt
    };
    let tight_md = format_message_with_style(
        &tight.outbound_prefix,
        "reviewer-agy",
        Some(&huge_thread),
        19,
        "Ready",
        &tight,
        RenderTarget::Markdown,
    );
    let tight_md_lines: Vec<&str> = tight_md.lines().collect();
    assert_eq!(tight_md_lines[1], format!("> {}", "┄".repeat(43)));

    let tight_term = format_message_card(
        &MessageCard {
            prefix: &tight.outbound_prefix,
            peer_session: "reviewer-agy",
            thread_id: Some(&huge_thread),
            id: 19,
            sent_age: None,
            body: "Ready",
        },
        &CardRenderContext {
            fmt: &tight,
            target: RenderTarget::Terminal { color: false },
            terminal_width: Some(100),
        },
    );
    assert_eq!(
        tight_term.lines().next(),
        Some(format!("╭{}╮", "─".repeat(43)).as_str())
    );
}

#[test]
fn format_humantime_ms_formats_milliseconds_whole_seconds_minutes_and_hours() {
    assert_eq!(format_humantime_ms(0), "0ms");
    assert_eq!(format_humantime_ms(420), "420ms");
    assert_eq!(format_humantime_ms(999), "999ms");
    assert_eq!(format_humantime_ms(1_000), "1s");
    assert_eq!(format_humantime_ms(1_499), "1s");
    assert_eq!(format_humantime_ms(1_500), "2s");
    assert_eq!(format_humantime_ms(4_200), "4s");
    assert_eq!(format_humantime_ms(4_499), "4s");
    assert_eq!(format_humantime_ms(4_500), "5s");
    assert_eq!(format_humantime_ms(59_499), "59s");
    assert_eq!(format_humantime_ms(59_500), "1m");
    assert_eq!(format_humantime_ms(60_000), "1m");
    assert_eq!(format_humantime_ms(72_000), "1m 12s");
    assert_eq!(format_humantime_ms(72_500), "1m 13s");
    assert_eq!(format_humantime_ms(3_600_000), "1h");
    assert_eq!(format_humantime_ms(3_720_000), "1h 2m");
    assert_eq!(format_humantime_ms(3_725_000), "1h 2m 5s");
    assert_eq!(format_humantime_ms(86_400_000), "1day");

    let expected_max_secs = (u64::MAX / 1_000) + 1;
    assert_eq!(
        format_humantime_ms(u64::MAX),
        humantime::format_duration(std::time::Duration::from_secs(expected_max_secs)).to_string()
    );
}

#[test]
fn unicode_width_handles_cjk_combining_marks_and_bmp_emoji() {
    assert_eq!(display_width_str("中文测试"), 8);
    assert_eq!(display_width_str("cafe\u{0301}"), 4);
    assert_eq!(display_width_str("✅"), 2);
    assert_eq!(display_width_str("⚠️"), 2);
    assert_eq!(display_width_str("⏳"), 2);
    assert_eq!(display_width_str("✨"), 2);
    assert_eq!(display_width_str("✅ ⚠️ ⏳ ✨"), 11);
}

#[test]
fn terminal_box_borders_align_with_cjk_combining_marks_and_bmp_emoji() {
    let fmt = shipped_display_format();
    let body = "中文测试 cafe\u{0301} ✅ ⚠️ ⏳ ✨ status ok";
    for color in [false, true] {
        let rendered = format_message_card(
            &MessageCard {
                prefix: &fmt.outbound_prefix,
                peer_session: "peer-日本語",
                thread_id: Some("✨ release"),
                id: 7,
                sent_age: None,
                body,
            },
            &CardRenderContext {
                fmt: &fmt,
                target: RenderTarget::Terminal { color },
                terminal_width: Some(44),
            },
        );
        let lines: Vec<&str> = rendered.lines().collect();
        assert!(lines.len() >= 5, "expected bordered card: {rendered:?}");
        let expected_width = visible_width_ansi(lines[0]);
        assert_eq!(expected_width, 44);
        for line in &lines {
            assert_eq!(
                visible_width_ansi(line),
                expected_width,
                "misaligned terminal card row (color={color}): {line:?}"
            );
        }
    }
}

#[test]
fn ansi_width_helpers_strip_csi_and_osc_sequences_consistently() {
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
fn format_sessions_aligns_unicode_cjk_emoji_and_styles_color_targets() {
    let fmt = shipped_display_format();
    let rows = [
        SessionRow {
            session_id: "peer-日本語",
            vendor: "antigravity",
            unread_count: 0,
            workspace: "🚀/repo-✨",
        },
        SessionRow {
            session_id: "cafe\u{0301}-ops",
            vendor: "claude-code",
            unread_count: 42,
            workspace: "中文/workspace",
        },
        SessionRow {
            session_id: "plain-ascii",
            vendor: "codex",
            unread_count: 3,
            workspace: "agentelegraph",
        },
    ];

    for target in [
        RenderTarget::Plain,
        RenderTarget::Terminal { color: false },
        RenderTarget::Terminal { color: true },
    ] {
        let rendered = format_sessions_with_style(&rows, &fmt, target);
        let all_lines: Vec<&str> = rendered.lines().collect();
        assert!(
            all_lines.len() >= 8,
            "expected full UTF8_FULL table: {rendered:?}"
        );
        let table_lines = &all_lines[2..];
        assert!(table_lines[0].starts_with('┌') && table_lines[0].ends_with('┐'));
        assert!(table_lines[2].starts_with('╞') && table_lines[2].ends_with('╡'));
        assert!(
            table_lines
                .last()
                .is_some_and(|line| line.starts_with('└') && line.ends_with('┘'))
        );

        let expected_width = visible_width_ansi(table_lines[0]);
        for row in table_lines {
            assert_eq!(
                visible_width_ansi(row),
                expected_width,
                "misaligned session table row for {target:?}: {row:?}"
            );
        }

        let unread_row = table_lines
            .iter()
            .find(|line| line.contains("cafe\u{0301}-ops"))
            .expect("missing cafe-ops row");
        assert!(
            unread_row.contains(" 42 "),
            "expected right-aligned unread value in row: {unread_row:?}"
        );
        let zero_row = table_lines
            .iter()
            .find(|line| line.contains("peer-日本語"))
            .expect("missing CJK row");
        assert!(
            zero_row.contains("      0 "),
            "expected right-aligned zero unread value in row: {zero_row:?}"
        );

        match target {
            RenderTarget::Terminal { color: true } => {
                assert!(
                    table_lines[1].contains("\x1b[1m"),
                    "expected bold header styling: {:?}",
                    table_lines[1]
                );
                assert!(
                    zero_row.contains("\x1b[38;5;14m") || zero_row.contains("\x1b[36m"),
                    "expected cyan session styling: {zero_row:?}"
                );
            }
            RenderTarget::Plain | RenderTarget::Terminal { color: false } => {
                assert!(
                    !rendered.contains('\x1b'),
                    "non-color target {target:?} must not emit ANSI escapes: {rendered:?}"
                );
            }
            RenderTarget::Markdown => unreachable!(),
        }
    }
}

#[test]
fn wrap_ansi_line_preserves_sgr_carryover_breaks_long_words_and_aligns_vs16_boundaries() {
    // Compound SGR sequences reset cleanly before card borders and reopen on continuation lines.
    let styled = "\x1b[1m\x1b[36malpha beta gamma delta epsilon\x1b[0m tail";
    let wrapped = wrap_ansi_line_to_width(styled, 14);
    assert!(wrapped.len() >= 3, "expected multi-line wrap: {wrapped:?}");
    assert!(
        wrapped[0].ends_with("\x1b[0m"),
        "first line must reset active SGR: {:?}",
        wrapped[0]
    );
    assert!(
        wrapped[1].starts_with("\x1b[1m\x1b[36m"),
        "continuation line must reopen active SGR: {:?}",
        wrapped[1]
    );
    for line in &wrapped {
        assert!(
            visible_width_ansi(line) <= 14,
            "wrapped ANSI line exceeded width 14: {line:?}"
        );
    }

    // Long unbroken colored word breaks cleanly with SGR carryover and zero character loss.
    let long_colored = "\x1b[36mabcdefghijklmnopqrstuvwxyz0123456789\x1b[0m";
    let broken = wrap_ansi_line_to_width(long_colored, 10);
    assert_eq!(broken.len(), 4, "expected 4 broken chunks: {broken:?}");
    for chunk in &broken {
        assert!(visible_width_ansi(chunk) <= 10);
        assert!(chunk.starts_with("\x1b[36m"));
        assert!(chunk.ends_with("\x1b[0m"));
    }
    let reassembled: String = broken
        .iter()
        .map(|s| crate::util::ansi::strip_ansi(s))
        .collect();
    assert_eq!(reassembled, "abcdefghijklmnopqrstuvwxyz0123456789");

    // VS16 emoji right at the line boundary must not overflow card inner width.
    let vs16_boundary = format!("{} ⚠️", "a".repeat(38));
    let vs16_wrapped = wrap_ansi_line_to_width(&vs16_boundary, 40);
    for line in &vs16_wrapped {
        assert!(
            visible_width_ansi(line) <= 40,
            "VS16 boundary line overflowed width 40: {line:?}"
        );
    }

    // Dense VS16 sequences stay within max_width as well.
    let dense_vs16 = "⚠️".repeat(30);
    let dense_wrapped = wrap_ansi_line_to_width(&dense_vs16, 20);
    for line in &dense_wrapped {
        assert!(
            visible_width_ansi(line) <= 20,
            "dense VS16 line overflowed width 20: {line:?}"
        );
    }

    // Clustered VS16 followed by ASCII (both spaced and unbroken) must converge within max_width.
    let clustered_spaced = format!("{} {}", "⚠️".repeat(11), "a".repeat(8));
    let clustered_spaced_wrapped = wrap_ansi_line_to_width(&clustered_spaced, 20);
    for line in &clustered_spaced_wrapped {
        assert!(
            visible_width_ansi(line) <= 20,
            "clustered spaced VS16+ASCII line overflowed width 20: {line:?}"
        );
    }
    assert_eq!(
        clustered_spaced_wrapped.join(""),
        format!("{}{}", "⚠️".repeat(11), "a".repeat(8))
    );

    let clustered_unbroken = format!("{}{}", "⚠️".repeat(11), "a".repeat(9));
    let clustered_unbroken_wrapped = wrap_ansi_line_to_width(&clustered_unbroken, 20);
    for line in &clustered_unbroken_wrapped {
        assert!(
            visible_width_ansi(line) <= 20,
            "clustered unbroken VS16+ASCII line overflowed width 20: {line:?}"
        );
    }
    assert_eq!(clustered_unbroken_wrapped.join(""), clustered_unbroken);

    // Zero max_width clamps to 1, and ANSI-only / unclosed-SGR short lines close cleanly.
    assert_eq!(wrap_ansi_line_to_width("abc", 0), vec!["a", "b", "c"]);
    assert_eq!(
        wrap_ansi_line_to_width("\x1b[36m", 20),
        vec!["\x1b[36m\x1b[0m"]
    );
    assert_eq!(
        wrap_ansi_line_to_width("\x1b[36mshort", 20),
        vec!["\x1b[36mshort\x1b[0m"]
    );

    // Blank lines and tab expansion behave consistently.
    assert_eq!(wrap_ansi_line_to_width("   \t  ", 20), vec![String::new()]);
    assert_eq!(wrap_ansi_line_to_width("\thello", 20), vec!["    hello"]);
}
