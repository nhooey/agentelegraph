//! Pure canonical formatter for broker MCP tool response JSON envelopes.
//!
//! Shared by `agentelegraph mcp-proxy` (rendering Markdown cards into Antigravity's
//! pending-display queue) and Claude Code `PostToolUse` hooks (rendering plain-text
//! `systemMessage` confirmations) so every harness formats identical cards from
//! structured responses when `echo_rendered` is `false`.

use serde_json::Value;

use crate::core::model::{RegisterMode, TimestampMs};

use super::card::{
    CardRenderContext, MessageCard, MultiRecipientItem, format_message_card,
    format_multi_message_with_style, format_outbound_confirmation_with_style,
};
use super::format::{DisplayFormat, RenderTarget, format_relative_age};
use super::table::{SessionRow, format_sessions_with_style};
use super::{
    InboundMessageSummary, format_inbound_batch_plain_summaries_with_style,
    format_registration_with_style_and_duration, format_revoke_with_style,
};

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
    let canonical = canonical_tool_name(tool_name)?;
    match canonical {
        "register" => format_register_envelope(envelope, fmt, target),
        "list_sessions" => format_list_sessions_envelope(envelope, fmt, target),
        "send_message" => format_send_message_envelope(envelope, fmt, target, now_ms),
        "revoke_message" => format_revoke_message_envelope(envelope, fmt, target),
        "wait_for_message" => format_wait_for_message_envelope(envelope, fmt, target, now_ms),
        _ => None,
    }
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

fn format_register_envelope(
    envelope: &Value,
    fmt: &DisplayFormat,
    target: RenderTarget,
) -> Option<String> {
    let session_id = non_empty_str(
        envelope
            .get("session")
            .and_then(|s| s.get("session_id"))
            .or_else(|| envelope.get("session_id")),
    )?;
    let mode = non_empty_str(envelope.get("mode"))
        .and_then(|raw| RegisterMode::parse(raw).ok())
        .unwrap_or_default();
    let duration_ms = envelope.get("duration_ms").and_then(Value::as_u64);
    Some(format_registration_with_style_and_duration(
        session_id,
        mode,
        duration_ms,
        fmt,
        target,
    ))
}

fn format_list_sessions_envelope(
    envelope: &Value,
    fmt: &DisplayFormat,
    target: RenderTarget,
) -> Option<String> {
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
    Some(format_sessions_with_style(&rows, fmt, target))
}

fn format_send_message_envelope(
    envelope: &Value,
    fmt: &DisplayFormat,
    target: RenderTarget,
    now_ms: i64,
) -> Option<String> {
    let outbound = if let Some(msg) = envelope.get("message").and_then(Value::as_object) {
        let to_session = non_empty_str(msg.get("to_session"))?;
        let id = msg.get("id").and_then(Value::as_i64)?;
        let thread_id = non_empty_str(msg.get("thread_id"));
        let base = format_outbound_confirmation_with_style(
            &fmt.outbound_prefix,
            to_session,
            thread_id,
            id,
            fmt,
            target,
        );
        match non_empty_str(envelope.get("recipient_warning")) {
            Some(warning) => format!("{base}\n\n{warning}"),
            None => base,
        }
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
        format_multi_message_with_style(&fmt.outbound_prefix, &items, None, "", true, fmt, target)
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
                warnings.push(warning);
            }
        }
        if items.is_empty() {
            return None;
        }
        let base = format_multi_message_with_style(
            &fmt.outbound_prefix,
            &items,
            thread_id,
            "",
            false,
            fmt,
            target,
        );
        if warnings.is_empty() {
            base
        } else {
            format!("{base}\n\n{}", warnings.join("\n"))
        }
    };

    if let Some(reply_val) = envelope.get("reply")
        && let Some(reply_card) = format_inbound_value(reply_val, fmt, target, now_ms)
    {
        return Some(format!("{outbound}\n\n{reply_card}"));
    }

    Some(outbound)
}

fn format_revoke_message_envelope(
    envelope: &Value,
    fmt: &DisplayFormat,
    target: RenderTarget,
) -> Option<String> {
    let msg = envelope.get("message")?.as_object()?;
    let to_session = non_empty_str(msg.get("to_session"))?;
    let id = msg.get("id").and_then(Value::as_i64)?;
    Some(format_revoke_with_style(to_session, id, fmt, target))
}

fn format_wait_for_message_envelope(
    envelope: &Value,
    fmt: &DisplayFormat,
    target: RenderTarget,
    now_ms: i64,
) -> Option<String> {
    let raw_messages = envelope.get("messages")?.as_array()?;
    if raw_messages.is_empty() {
        return None;
    }

    if matches!(target, RenderTarget::Plain) {
        let summaries: Vec<InboundMessageSummary<'_>> = raw_messages
            .iter()
            .filter_map(parse_inbound_summary)
            .collect();
        return format_inbound_batch_plain_summaries_with_style(&summaries, fmt);
    }

    let cards: Vec<String> = raw_messages
        .iter()
        .filter_map(|msg| format_inbound_value(msg, fmt, target, now_ms))
        .collect();
    if cards.is_empty() {
        None
    } else {
        Some(cards.join("\n\n"))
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

fn format_inbound_value(
    value: &Value,
    fmt: &DisplayFormat,
    target: RenderTarget,
    now_ms: i64,
) -> Option<String> {
    let summary = parse_inbound_summary(value)?;
    let sent_age = summary.created_at.map(|created| {
        let end = summary
            .delivered_at
            .or_else(|| TimestampMs::new(now_ms).ok())
            .unwrap_or(created);
        format_relative_age(end, created)
    });
    Some(format_message_card(
        &MessageCard {
            prefix: &fmt.inbound_prefix,
            peer_session: summary.from_session,
            thread_id: summary.thread_id,
            id: summary.id,
            sent_age: sent_age.as_deref(),
            body: summary.body,
        },
        &CardRenderContext {
            fmt,
            target,
            terminal_width: None,
        },
    ))
}
