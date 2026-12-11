//! Claude Code `PostToolUse` `wait_for_message` hook handler.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::core::{
    DisplayFormat, InboundMessageSummary, TimestampMs,
    format_inbound_batch_plain_summaries_with_style,
};
use crate::hooks::is_wait_for_message_tool_name;

use super::{ClaudePostToolUsePayload, unwrap_tool_response_json_matching};

#[derive(Debug, Deserialize)]
struct InboundMessageWire {
    id: i64,
    from_session: String,
    #[serde(default)]
    thread_id: Option<String>,
    body: String,
    #[serde(default)]
    created_at: Option<i64>,
    #[serde(default)]
    delivered_at: Option<i64>,
}

/// Evaluates a Claude Code `PostToolUse` JSON payload for `wait_for_message` using `fmt`.
///
/// Returns `Some({"systemMessage": "..."})` when one or more messages were returned,
/// or `None` for timeouts, empty batches, other tools, or unparseable payloads so the
/// hook never fails a tool call.
pub fn evaluate_post_wait_for_message_with_style(
    raw_json: &str,
    fmt: &DisplayFormat,
) -> Option<Value> {
    let payload: ClaudePostToolUsePayload = serde_json::from_str(raw_json).ok()?;
    if !payload.tool_name.is_empty() && !is_wait_for_message_tool_name(&payload.tool_name) {
        return None;
    }

    let messages = extract_wait_for_message_records(&payload.tool_response)?;
    let summaries: Vec<InboundMessageSummary<'_>> = messages
        .iter()
        .map(|msg| InboundMessageSummary {
            id: msg.id,
            from_session: msg.from_session.as_str(),
            thread_id: msg.thread_id.as_deref(),
            body: msg.body.as_str(),
            created_at: msg.created_at.and_then(|ts| TimestampMs::new(ts).ok()),
            delivered_at: msg.delivered_at.and_then(|ts| TimestampMs::new(ts).ok()),
        })
        .collect();

    let formatted = format_inbound_batch_plain_summaries_with_style(&summaries, fmt)?;
    Some(json!({ "systemMessage": formatted }))
}

fn extract_wait_for_message_records(tool_response: &Value) -> Option<Vec<InboundMessageWire>> {
    let envelope =
        unwrap_tool_response_json_matching(tool_response, |map| map.contains_key("messages"))?;
    let raw_messages = envelope.get("messages")?.as_array()?;
    let parsed: Vec<InboundMessageWire> = raw_messages
        .iter()
        .filter_map(|entry| serde_json::from_value::<InboundMessageWire>(entry.clone()).ok())
        .collect();
    if parsed.is_empty() {
        None
    } else {
        Some(parsed)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn post_wait_for_message_formats_direct_object_and_thread_id() {
        let payload = serde_json::json!({
            "tool_name": "mcp__agentelegraph__wait_for_message",
            "tool_response": {
                "timed_out": false,
                "messages": [
                    {
                        "id": 3,
                        "from_session": "agy-main",
                        "thread_id": "pr-42",
                        "body": "Checks passed"
                    },
                    {
                        "id": 4,
                        "from_session": "codex-1",
                        "thread_id": null,
                        "body": "Second note"
                    }
                ]
            }
        })
        .to_string();

        let default_fmt = crate::config::load_shipped_defaults()
            .unwrap()
            .config
            .display;
        let out = evaluate_post_wait_for_message_with_style(&payload, &default_fmt).unwrap();
        assert_eq!(
            out["systemMessage"],
            "📩 ❮❮❮ 🤖·agy-main  🧵·\"pr-42\"  🔖·3\nChecks passed\n📩 ❮❮❮ 🤖·codex-1  🔖·4\nSecond note"
        );

        let custom_fmt = DisplayFormat {
            inbound_prefix: "IN".to_owned(),
            field_connector: ":".to_owned(),
            group_separator: " | ".to_owned(),
            quote_thread: false,
            ..default_fmt
        };
        let custom_out = evaluate_post_wait_for_message_with_style(&payload, &custom_fmt).unwrap();
        assert_eq!(
            custom_out["systemMessage"],
            "IN 🤖:agy-main | 🧵:pr-42 | 🔖:3\nChecks passed\nIN 🤖:codex-1 | 🔖:4\nSecond note"
        );
    }

    #[test]
    fn post_wait_for_message_handles_mcp_content_array_and_stringified_text() {
        let inner = serde_json::json!({
            "timed_out": false,
            "messages": [
                {
                    "id": 11,
                    "from_session": "opencode-1",
                    "body": "Hello via MCP content block"
                }
            ]
        })
        .to_string();

        let default_fmt = crate::config::load_shipped_defaults()
            .unwrap()
            .config
            .display;
        let wrapped_object = serde_json::json!({
            "tool_name": "mcp__agentelegraph__wait_for_message",
            "tool_response": {
                "content": [
                    { "type": "text", "text": inner }
                ]
            }
        })
        .to_string();
        assert_eq!(
            evaluate_post_wait_for_message_with_style(&wrapped_object, &default_fmt).unwrap()["systemMessage"],
            "📩 ❮❮❮ 🤖·opencode-1  🔖·11\nHello via MCP content block"
        );

        let wrapped_array = serde_json::json!({
            "tool_name": "mcp__agentelegraph__wait_for_message",
            "tool_response": [
                { "type": "text", "text": inner }
            ]
        })
        .to_string();
        assert_eq!(
            evaluate_post_wait_for_message_with_style(&wrapped_array, &default_fmt).unwrap()["systemMessage"],
            "📩 ❮❮❮ 🤖·opencode-1  🔖·11\nHello via MCP content block"
        );
    }

    #[test]
    fn post_wait_for_message_ignores_empty_timed_out_other_tools_and_invalid_json() {
        let default_fmt = crate::config::load_shipped_defaults()
            .unwrap()
            .config
            .display;
        let timed_out = serde_json::json!({
            "tool_name": "mcp__agentelegraph__wait_for_message",
            "tool_response": {
                "timed_out": true,
                "messages": []
            }
        })
        .to_string();
        assert_eq!(
            evaluate_post_wait_for_message_with_style(&timed_out, &default_fmt),
            None
        );

        let other_tool = serde_json::json!({
            "tool_name": "mcp__agentelegraph__list_sessions",
            "tool_response": {
                "messages": [{ "id": 1, "from_session": "a", "body": "b" }]
            }
        })
        .to_string();
        assert_eq!(
            evaluate_post_wait_for_message_with_style(&other_tool, &default_fmt),
            None
        );

        assert_eq!(
            evaluate_post_wait_for_message_with_style("not valid json", &default_fmt),
            None
        );
    }

    #[test]
    fn post_wait_for_message_handles_lean_broker_wait_response() {
        use std::collections::BTreeMap;

        use crate::broker::WaitOutcome;
        use crate::core::{DeliveryStatus, MessageId, MessageRecord, SessionId};

        let default_fmt = crate::config::load_shipped_defaults()
            .unwrap()
            .config
            .display;
        let now = TimestampMs::new(1_700_000_000_000).unwrap();
        let record = MessageRecord {
            id: MessageId::new(19).unwrap(),
            from_session: SessionId::parse("agy-main").unwrap(),
            to_session: SessionId::parse("claude-1").unwrap(),
            thread_id: Some("Lean wire".to_owned()),
            body: "Single copy body".to_owned(),
            metadata: BTreeMap::new(),
            status: DeliveryStatus::Delivered { at: now },
            created_at: now,
        };

        let response =
            WaitOutcome::Delivered(vec![record]).into_response(&default_fmt, false, None, now);
        let wire_json = serde_json::to_value(&response).unwrap();
        assert!(wire_json.get("rendered").is_none());
        assert!(wire_json.get("rendered_plain").is_none());
        assert_eq!(wire_json["messages"][0]["body"], "Single copy body");

        let payload = serde_json::json!({
            "tool_name": "mcp__agentelegraph__wait_for_message",
            "tool_response": {
                "content": [
                    { "type": "text", "text": serde_json::to_string(&response).unwrap() }
                ]
            }
        })
        .to_string();

        let out = evaluate_post_wait_for_message_with_style(&payload, &default_fmt).unwrap();
        assert_eq!(
            out["systemMessage"],
            "📩 ❮❮❮ 🤖·agy-main  🧵·\"Lean wire\"  🔖·19  🕒·just now\nSingle copy body"
        );
    }
}
