//! Pure canonical view builder and renderer for broker MCP tool response JSON envelopes.
//!
//! Shared by `agentelegraph mcp-proxy` (rendering Markdown cards into Antigravity's
//! pending-display queue) and Claude Code `PostToolUse` hooks (rendering plain-text
//! `systemMessage` confirmations) so every harness formats identical cards from
//! structured responses when `echo_rendered` is `false`.

use serde_json::Value;

use crate::core::model::{RegisterMode, TimestampMs};

use super::InboundMessageSummary;
use super::card::{
    CardRenderContext, MessageCard, MultiMessageCard, MultiRecipientItem, build_message_card,
    build_multi_message_card, build_outbound_confirmation_card, build_registration_card,
    build_revoke_card, render_card,
};
use super::format::{DisplayFormat, RenderTarget, format_relative_age};
use super::ir::{DisplayCard, DisplayView};
use super::table::{SessionRow, build_sessions_table, render_table};

/// Builds a pure [`DisplayView`] IR from a broker MCP tool response JSON envelope.
///
/// `tool_name` may be either the bare tool name (`"send_message"`) or a harness-prefixed
/// name (`"mcp__agentelegraph__send_message"`). Returns `None` for empty `wait_for_message`
/// timeouts/cancellations, unknown tools, or malformed envelopes.
#[must_use]
pub fn build_tool_result_view(
    tool_name: &str,
    envelope: &Value,
    fmt: &DisplayFormat,
    fallback_now_ms: Option<i64>,
) -> Option<DisplayView> {
    let canonical = canonical_tool_name(tool_name)?;
    match canonical {
        "register" => build_register_view(envelope, fmt),
        "list_sessions" => build_list_sessions_view(envelope, fmt),
        "send_message" => build_send_message_view(envelope, fmt, fallback_now_ms),
        "revoke_message" => build_revoke_message_view(envelope, fmt),
        "wait_for_message" => build_wait_for_message_view(envelope, fmt, fallback_now_ms),
        _ => None,
    }
}

/// Projects a [`DisplayView`] IR to a formatted string for `target`.
#[must_use]
pub fn render_view(
    view: &DisplayView,
    fmt: &DisplayFormat,
    target: RenderTarget,
    terminal_width: Option<u16>,
) -> String {
    let ctx = CardRenderContext {
        fmt,
        target,
        terminal_width,
    };
    match view {
        DisplayView::Card(card) => render_card(card, &ctx),
        DisplayView::CardBatch {
            cards,
            plain_compact,
        } => {
            let sep = if *plain_compact && matches!(target, RenderTarget::Plain) {
                "\n"
            } else {
                "\n\n"
            };
            cards
                .iter()
                .map(|card| render_card(card, &ctx))
                .collect::<Vec<_>>()
                .join(sep)
        }
        DisplayView::Table(table) => render_table(table, fmt, target),
    }
}

/// Formats a structured broker MCP tool response JSON envelope into a human-readable
/// card for `target` using `fmt`.
///
/// `tool_name` may be either the bare tool name (`"send_message"`) or a harness-prefixed
/// name (`"mcp__agentelegraph__send_message"`). Returns `None` for empty `wait_for_message`
/// timeouts/cancellations, unknown tools, or malformed envelopes.
#[must_use]
pub fn format_tool_result_card(
    tool_name: &str,
    envelope: &Value,
    fmt: &DisplayFormat,
    target: RenderTarget,
    now_ms: i64,
) -> Option<String> {
    let fallback_now = if matches!(target, RenderTarget::Plain)
        && canonical_tool_name(tool_name) == Some("wait_for_message")
    {
        None
    } else {
        Some(now_ms)
    };
    let view = build_tool_result_view(tool_name, envelope, fmt, fallback_now)?;
    Some(render_view(&view, fmt, target, None))
}

fn canonical_tool_name(tool_name: &str) -> Option<&'static str> {
    const KNOWN: [&str; 5] = [
        "register",
        "list_sessions",
        "send_message",
        "revoke_message",
        "wait_for_message",
    ];
    KNOWN.into_iter().find(|&canonical| {
        tool_name == canonical
            || tool_name
                .strip_suffix(canonical)
                .is_some_and(|prefix| prefix.ends_with(['_', ':', '/']))
    })
}

fn non_empty_str(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn build_register_view(envelope: &Value, fmt: &DisplayFormat) -> Option<DisplayView> {
    let session_id = non_empty_str(
        envelope
            .get("session")
            .and_then(|s| s.get("session_id"))
            .or_else(|| envelope.get("session_id")),
    )?;
    let mode = non_empty_str(envelope.get("mode"))
        .and_then(|raw| RegisterMode::parse(raw).ok())
        .unwrap_or_default();
    Some(DisplayView::Card(build_registration_card(
        session_id, mode, None, fmt,
    )))
}

fn build_list_sessions_view(envelope: &Value, fmt: &DisplayFormat) -> Option<DisplayView> {
    let sessions = envelope.get("sessions")?.as_array()?;
    let rows: Vec<SessionRow<'_>> = sessions
        .iter()
        .filter_map(|entry| {
            let session_id = non_empty_str(entry.get("session_id"))?;
            let vendor = non_empty_str(entry.get("vendor")).unwrap_or("unknown");
            let unread_count = entry
                .get("unread_count")
                .and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or(0);
            let workspace = non_empty_str(entry.get("workspace")).unwrap_or("");
            Some(SessionRow {
                session_id,
                vendor,
                unread_count,
                workspace,
            })
        })
        .collect();
    Some(DisplayView::Table(build_sessions_table(&rows, fmt)))
}

fn build_send_message_view(
    envelope: &Value,
    fmt: &DisplayFormat,
    fallback_now_ms: Option<i64>,
) -> Option<DisplayView> {
    let mut outbound = if let Some(msg) = envelope.get("message").and_then(Value::as_object) {
        let to_session = non_empty_str(msg.get("to_session"))?;
        let id = msg.get("id").and_then(Value::as_i64)?;
        let thread_id = non_empty_str(msg.get("thread_id"));
        let mut card =
            build_outbound_confirmation_card(&fmt.outbound_prefix, to_session, thread_id, id, fmt);
        if let Some(warning) = non_empty_str(envelope.get("recipient_warning")) {
            card.warnings.push(warning.to_owned());
        }
        card
    } else if envelope.get("dry_run").and_then(Value::as_bool) == Some(true) {
        let matched = envelope.get("matched_sessions")?.as_array()?;
        let items: Vec<MultiRecipientItem<'_>> = matched
            .iter()
            .filter_map(|v| {
                let sid = non_empty_str(Some(v))?;
                Some(MultiRecipientItem {
                    session_id: sid,
                    message_id: None,
                })
            })
            .collect();
        build_multi_message_card(
            &MultiMessageCard {
                prefix: &fmt.outbound_prefix,
                recipients: &items,
                thread_id: None,
                body: "",
                dry_run: true,
            },
            fmt,
        )
    } else {
        let deliveries = envelope.get("deliveries").and_then(Value::as_array)?;
        let mut items = Vec::with_capacity(deliveries.len());
        let mut thread_id: Option<&str> = None;
        let mut warnings = Vec::new();
        for delivery in deliveries {
            if let Some(msg) = delivery.get("message").and_then(Value::as_object)
                && let Some(to_session) = non_empty_str(msg.get("to_session"))
            {
                let id = msg.get("id").and_then(Value::as_i64);
                if thread_id.is_none() {
                    thread_id = non_empty_str(msg.get("thread_id"));
                }
                items.push(MultiRecipientItem {
                    session_id: to_session,
                    message_id: id,
                });
            }
            if let Some(warning) = non_empty_str(delivery.get("recipient_warning")) {
                warnings.push(warning.to_owned());
            }
        }
        if items.is_empty() {
            return None;
        }
        let mut card = build_multi_message_card(
            &MultiMessageCard {
                prefix: &fmt.outbound_prefix,
                recipients: &items,
                thread_id,
                body: "",
                dry_run: false,
            },
            fmt,
        );
        card.warnings = warnings;
        card
    };

    if let Some(reply_val) = envelope.get("reply")
        && let Some(reply_card) = build_inbound_card(reply_val, fmt, fallback_now_ms)
    {
        return Some(DisplayView::CardBatch {
            cards: vec![outbound, reply_card],
            plain_compact: false,
        });
    }

    // Ensure non-empty warnings stay attached on the single card.
    outbound.warnings.retain(|w| !w.is_empty());
    Some(DisplayView::Card(outbound))
}

fn build_revoke_message_view(envelope: &Value, fmt: &DisplayFormat) -> Option<DisplayView> {
    let msg = envelope.get("message")?.as_object()?;
    let to_session = non_empty_str(msg.get("to_session"))?;
    let id = msg.get("id").and_then(Value::as_i64)?;
    Some(DisplayView::Card(build_revoke_card(to_session, id, fmt)))
}

fn build_wait_for_message_view(
    envelope: &Value,
    fmt: &DisplayFormat,
    fallback_now_ms: Option<i64>,
) -> Option<DisplayView> {
    let raw_messages = envelope.get("messages")?.as_array()?;
    if raw_messages.is_empty() {
        return None;
    }

    let cards: Vec<DisplayCard> = raw_messages
        .iter()
        .filter_map(|msg| build_inbound_card(msg, fmt, fallback_now_ms))
        .collect();
    if cards.is_empty() {
        None
    } else {
        Some(DisplayView::CardBatch {
            cards,
            plain_compact: true,
        })
    }
}

fn parse_inbound_summary(value: &Value) -> Option<InboundMessageSummary<'_>> {
    let obj = value.as_object()?;
    let id = obj.get("id").and_then(Value::as_i64)?;
    let from_session = non_empty_str(obj.get("from_session"))?;
    let body = obj.get("body").and_then(Value::as_str)?;
    let thread_id = non_empty_str(obj.get("thread_id"));
    let created_at = obj
        .get("created_at")
        .and_then(Value::as_i64)
        .and_then(|ts| TimestampMs::new(ts).ok());
    let delivered_at = obj
        .get("delivered_at")
        .and_then(Value::as_i64)
        .and_then(|ts| TimestampMs::new(ts).ok());
    Some(InboundMessageSummary {
        id,
        from_session,
        thread_id,
        body,
        created_at,
        delivered_at,
    })
}

fn build_inbound_card(
    value: &Value,
    fmt: &DisplayFormat,
    fallback_now_ms: Option<i64>,
) -> Option<DisplayCard> {
    let summary = parse_inbound_summary(value)?;
    let sent_age = summary.created_at.and_then(|created| {
        let end = summary
            .delivered_at
            .or_else(|| fallback_now_ms.and_then(|ms| TimestampMs::new(ms).ok()))?;
        Some(format_relative_age(end, created))
    });
    Some(build_message_card(
        &MessageCard {
            prefix: &fmt.inbound_prefix,
            peer_session: summary.from_session,
            thread_id: summary.thread_id,
            id: summary.id,
            sent_age: sent_age.as_deref(),
            body: summary.body,
        },
        fmt,
    ))
}
