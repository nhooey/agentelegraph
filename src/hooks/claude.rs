//! Claude Code `PreToolUse` and `PostToolUse` hooks for `agentelegraph`.
//!
//! - `PreToolUse` (`claude-pre-register`): enforces that `register` uses the session's `custom-title`.
//! - `PostToolUse` (`claude-post-wait-for-message`): surfaces inbound messages via `systemMessage`.

use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::core::{
    DisplayFormat, InboundMessageSummary, format_inbound_batch_plain_summaries_with_style,
};
use crate::hooks::{
    HookDecision, HookError, is_register_tool_name, is_wait_for_message_tool_name,
    validate_session_name_parity,
};

#[derive(Debug, Deserialize)]
struct ClaudePreToolUsePayload {
    #[serde(default)]
    tool_name: String,
    #[serde(default)]
    tool_input: Value,
    #[serde(default)]
    transcript_path: Option<String>,
}

/// Evaluates a Claude Code `PreToolUse` JSON payload against the transcript file on disk.
pub fn evaluate_payload(raw_json: &str) -> Result<HookDecision, HookError> {
    let payload: ClaudePreToolUsePayload = serde_json::from_str(raw_json)?;
    if !is_register_tool_name(&payload.tool_name) {
        return Ok(HookDecision::Allow);
    }

    let requested = payload.tool_input.get("session_id").and_then(Value::as_str);

    let native_title = match payload.transcript_path.as_deref() {
        Some(path) if !path.trim().is_empty() => match read_transcript_title(Path::new(path)) {
            Ok(title) => title,
            Err(err) => {
                return Ok(HookDecision::Deny {
                    reason: format!("failed to read Claude transcript file \"{path}\": {err}"),
                });
            }
        },
        _ => None,
    };

    Ok(validate_session_name_parity(
        requested,
        native_title.as_deref(),
        "run `/rename <name>`",
    ))
}

fn read_transcript_title(path: &Path) -> Result<Option<String>, std::io::Error> {
    let contents = std::fs::read_to_string(path)?;
    Ok(extract_latest_custom_title(&contents))
}

/// Extracts the most recent `custom-title` entry from a Claude Code JSONL transcript.
pub fn extract_latest_custom_title(jsonl: &str) -> Option<String> {
    jsonl
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|entry| entry.get("type").and_then(Value::as_str) == Some("custom-title"))
        .filter_map(|entry| {
            entry
                .get("customTitle")
                .or_else(|| entry.get("custom_title"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        })
        .next_back()
}

#[derive(Debug, Deserialize)]
struct ClaudePostToolUsePayload {
    #[serde(default)]
    tool_name: String,
    #[serde(default)]
    tool_response: Value,
}

#[derive(Debug, Deserialize)]
struct InboundMessageWire {
    id: i64,
    from_session: String,
    #[serde(default)]
    thread_id: Option<String>,
    body: String,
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
        })
        .collect();

    let formatted = format_inbound_batch_plain_summaries_with_style(&summaries, fmt)?;
    Some(json!({ "systemMessage": formatted }))
}

fn extract_wait_for_message_records(tool_response: &Value) -> Option<Vec<InboundMessageWire>> {
    let envelope = unwrap_tool_response_json(tool_response)?;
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

fn unwrap_tool_response_json(value: &Value) -> Option<Value> {
    match value {
        Value::Object(map) => {
            if map.contains_key("messages") {
                return Some(value.clone());
            }
            if let Some(Value::Array(blocks)) = map.get("content") {
                return extract_from_content_blocks(blocks);
            }
            None
        }
        Value::Array(blocks) => extract_from_content_blocks(blocks),
        Value::String(raw) => {
            let parsed = serde_json::from_str::<Value>(raw).ok()?;
            match parsed {
                Value::Object(ref map) if map.contains_key("messages") => Some(parsed),
                Value::Object(ref map) => map
                    .get("content")
                    .and_then(Value::as_array)
                    .and_then(|blocks| extract_from_content_blocks(blocks)),
                Value::Array(ref blocks) => extract_from_content_blocks(blocks),
                Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => None,
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => None,
    }
}

fn extract_from_content_blocks(blocks: &[Value]) -> Option<Value> {
    blocks.iter().find_map(|block| {
        let text = block.get("text").and_then(Value::as_str)?;
        let parsed = serde_json::from_str::<Value>(text).ok()?;
        let has_messages = parsed
            .as_object()
            .is_some_and(|map| map.contains_key("messages"));
        has_messages.then_some(parsed)
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use tempfile::NamedTempFile;

    use super::*;

    #[test]
    fn extracts_latest_custom_title_from_jsonl() {
        let jsonl = concat!(
            "{\"type\":\"user\",\"message\":\"hi\"}\n",
            "{\"type\":\"custom-title\",\"customTitle\":\"first-name\"}\n",
            "{\"type\":\"assistant\",\"message\":\"ok\"}\n",
            "{\"type\":\"custom-title\",\"customTitle\":\"final-name\"}\n"
        );
        assert_eq!(
            extract_latest_custom_title(jsonl).as_deref(),
            Some("final-name")
        );
    }

    #[test]
    fn evaluate_payload_enforces_transcript_title() {
        let mut transcript = NamedTempFile::new().unwrap();
        std::io::Write::write_all(
            &mut transcript,
            b"{\"type\":\"custom-title\",\"customTitle\":\"claude-reviewer\"}\n",
        )
        .unwrap();

        let ok_payload = serde_json::json!({
            "tool_name": "mcp__agentelegraph__register",
            "tool_input": { "session_id": "claude-reviewer" },
            "transcript_path": transcript.path().display().to_string(),
        })
        .to_string();
        assert_eq!(evaluate_payload(&ok_payload).unwrap(), HookDecision::Allow);

        let bad_payload = serde_json::json!({
            "tool_name": "mcp__agentelegraph__register",
            "tool_input": { "session_id": "different-name" },
            "transcript_path": transcript.path().display().to_string(),
        })
        .to_string();
        assert!(matches!(
            evaluate_payload(&bad_payload).unwrap(),
            HookDecision::Deny { .. }
        ));
    }

    #[test]
    fn evaluate_payload_surfaces_unreadable_transcript_path() {
        let missing_path = "/nonexistent/agentelegraph-missing-transcript.jsonl";
        let payload = serde_json::json!({
            "tool_name": "mcp__agentelegraph__register",
            "tool_input": { "session_id": "claude-reviewer" },
            "transcript_path": missing_path,
        })
        .to_string();

        match evaluate_payload(&payload).unwrap() {
            HookDecision::Deny { reason } => {
                assert!(reason.contains(missing_path), "got: {reason}");
                assert!(
                    !reason.contains("no native session name is set"),
                    "should not mislead with missing title message, got: {reason}"
                );
            }
            HookDecision::Allow => panic!("expected deny for unreadable transcript path"),
        }
    }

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

        let default_fmt = DisplayFormat::default();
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
            ..DisplayFormat::default()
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

        let default_fmt = DisplayFormat::default();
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
        let default_fmt = DisplayFormat::default();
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
}
