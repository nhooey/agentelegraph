//! Claude Code `PostToolUse` programmatic display hook handler (`wait`, `send`,
//! `revoke`, `query`, and `ack`).

use serde_json::{Value, json};

use crate::core::{DisplayFormat, ProgrammaticRenderPolicy, RenderTarget, format_tool_result_card};
use crate::hooks::{is_wait_tool_name, matches_mcp_tool_name, unwrap_tool_response_json_matching};
use crate::util::now_unix_ms;

use super::ClaudePostToolUsePayload;

/// Evaluates a Claude Code `PostToolUse` JSON payload for `wait`, `send`, `revoke`,
/// `query`, or `ack` using `fmt`.
///
/// Returns `Some({"systemMessage": "..."})` when a programmatic confirmation or inbound
/// message card should be displayed (including any piggybacked `caller_awareness` footer),
/// or `None` for timeouts, empty batches, `echo_rendered: true`, unknown tools, or
/// unparseable payloads so the hook never fails a tool call.
pub fn evaluate_post_wait_for_message_with_style(
    raw_json: &str,
    fmt: &DisplayFormat,
) -> Option<Value> {
    let payload: ClaudePostToolUsePayload = serde_json::from_str(raw_json).ok()?;
    let tool = payload.tool_name.as_str();

    if tool.is_empty() || is_wait_tool_name(tool) {
        let envelope = unwrap_tool_response_json_matching(&payload.tool_response, |map| {
            map.contains_key("messages")
        })?;
        if envelope.get("echo_rendered").and_then(Value::as_bool) == Some(true) {
            return None;
        }
        let formatted =
            format_tool_result_card("wait", &envelope, fmt, RenderTarget::Plain, now_unix_ms())?;
        return Some(json!({ "systemMessage": formatted }));
    }

    let is_send = matches_mcp_tool_name(tool, "send");
    let is_revoke = matches_mcp_tool_name(tool, "revoke");
    let is_query = matches_mcp_tool_name(tool, "query");
    let is_ack = matches_mcp_tool_name(tool, "ack");
    if !is_send && !is_revoke && !is_query && !is_ack {
        return None;
    }

    let envelope = unwrap_tool_response_json_matching(&payload.tool_response, |map| {
        if is_send {
            map.contains_key("message")
                || map.contains_key("deliveries")
                || map.contains_key("matched_sessions")
        } else if is_revoke || is_ack {
            map.contains_key("message")
        } else {
            map.contains_key("view") && map.contains_key("items")
        }
    })?;

    let echo_rendered = envelope.get("echo_rendered").and_then(Value::as_bool);
    if is_send || is_revoke {
        if echo_rendered != Some(false) {
            return None;
        }
    } else if fmt.programmatic_render == ProgrammaticRenderPolicy::Never
        || echo_rendered == Some(true)
    {
        return None;
    }

    let formatted =
        format_tool_result_card(tool, &envelope, fmt, RenderTarget::Plain, now_unix_ms())?;
    Some(json!({ "systemMessage": formatted }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use crate::core::TimestampMs;

    use super::*;

    #[test]
    fn post_wait_for_message_formats_direct_object_and_thread_id() {
        let payload = serde_json::json!({
            "tool_name": "mcp__agentelegraph__wait",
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
            "tool_name": "mcp__agentelegraph__wait",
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
            "tool_name": "mcp__agentelegraph__wait",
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
            "tool_name": "mcp__agentelegraph__wait",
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
            "tool_name": "mcp__other__wait",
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
        use crate::core::{AckState, DeliveryStatus, MessageId, MessageRecord, SessionId};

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
            idempotency_key: None,
            body: "Single copy body".to_owned(),
            metadata: BTreeMap::new(),
            status: DeliveryStatus::Delivered { at: now },
            created_at: now,
            ack_state: AckState::Unacked,
            ack_updated_at_ms: None,
            ack_note: None,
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

        let response =
            WaitOutcome::Delivered(vec![record]).into_response(&default_fmt, false, None, now);
        let wire_json = serde_json::to_value(&response).unwrap();
        assert!(wire_json.get("rendered").is_none());
        assert!(wire_json.get("rendered_plain").is_none());
        assert_eq!(wire_json["messages"][0]["body"], "Single copy body");

        let payload = serde_json::json!({
            "tool_name": "mcp__agentelegraph__wait",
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

    #[test]
    fn post_tool_display_formats_send_revoke_and_list_when_echo_rendered_is_false() {
        let default_fmt = crate::config::load_shipped_defaults()
            .unwrap()
            .config
            .display;

        let send_payload = serde_json::json!({
            "tool_name": "mcp__agentelegraph__send",
            "tool_response": {
                "message": {
                    "id": 5,
                    "from_session": "claude-1",
                    "to_session": "agy-1",
                    "thread_id": "Status",
                    "state": "pending",
                    "created_at": 1_000
                },
                "echo_rendered": false
            }
        })
        .to_string();
        let send_out = evaluate_post_wait_for_message_with_style(&send_payload, &default_fmt)
            .unwrap()["systemMessage"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(send_out, "📤 ❯❯❯ 🤖·agy-1  🧵·\"Status\"  🔖·5");

        let revoke_payload = serde_json::json!({
            "tool_name": "mcp__agentelegraph__revoke",
            "tool_response": {
                "message": {
                    "id": 5,
                    "from_session": "claude-1",
                    "to_session": "agy-1",
                    "body": "cancelled",
                    "state": "revoked",
                    "created_at": 1_000
                },
                "echo_rendered": false
            }
        })
        .to_string();
        let revoke_out = evaluate_post_wait_for_message_with_style(&revoke_payload, &default_fmt)
            .unwrap()["systemMessage"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(revoke_out, "↩️ ❯ 🤖·agy-1  🔖·5 revoked");

        // Real QueryResponse wire payload (no fabricated `echo_rendered` field).
        let now = TimestampMs::new(1_700_000_000_000).unwrap();
        let query_response =
            crate::core::QueryResponse::Sessions(vec![crate::core::SessionQueryRow {
                session_id: crate::core::SessionId::parse("agy-1").unwrap(),
                vendor: crate::core::ClientVendor::parse("antigravity").unwrap(),
                workspace: "/repo".to_owned(),
                description: None,
                conversation_id: None,
                metadata: std::collections::BTreeMap::new(),
                supports_claude_channel: false,
                mode: crate::core::RegisterMode::Listen,
                status: crate::core::RecipientStatus::Idle,
                registered_at: now,
                last_seen_at: now,
                unread_count: 0,
            }]);
        let mut query_wire = serde_json::to_value(&query_response).unwrap();
        assert!(query_wire.get("echo_rendered").is_none());
        query_wire["caller_awareness"] = serde_json::json!({
            "pending_outbound_total": 0,
            "pending_inbound_count": 2
        });
        let list_payload = serde_json::json!({
            "tool_name": "mcp__agentelegraph__query",
            "tool_response": {
                "content": [
                    { "type": "text", "text": serde_json::to_string(&query_wire).unwrap() }
                ]
            }
        })
        .to_string();
        let list_out = evaluate_post_wait_for_message_with_style(&list_payload, &default_fmt)
            .unwrap()["systemMessage"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(list_out.contains("📋 ❯ 🤖·1"), "got: {list_out}");
        assert!(list_out.contains("agy-1"), "got: {list_out}");
        assert!(
            list_out.contains("2 unread"),
            "expected caller_awareness footer, got: {list_out}"
        );

        // Real AckMessageResponse wire payload (no fabricated `echo_rendered` field).
        let ack_response = crate::protocol::mcp::AckMessageResponse {
            message: crate::core::MessageRecord {
                id: crate::core::MessageId::new(9).unwrap(),
                from_session: crate::core::SessionId::parse("agy-1").unwrap(),
                to_session: crate::core::SessionId::parse("claude-1").unwrap(),
                thread_id: None,
                idempotency_key: None,
                body: "task".to_owned(),
                metadata: std::collections::BTreeMap::new(),
                status: crate::core::DeliveryStatus::Delivered { at: now },
                created_at: now,
                ack_state: crate::core::AckState::Finished,
                ack_updated_at_ms: Some(now),
                ack_note: Some("done".to_owned()),
                require_ack: true,
                ack_timeout_seconds: Some(60),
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
            },
        };
        let ack_wire = serde_json::to_value(&ack_response).unwrap();
        assert!(ack_wire.get("echo_rendered").is_none());
        let ack_payload = serde_json::json!({
            "tool_name": "mcp__agentelegraph__ack",
            "tool_response": {
                "content": [
                    { "type": "text", "text": serde_json::to_string(&ack_response).unwrap() }
                ]
            }
        })
        .to_string();
        let ack_out = evaluate_post_wait_for_message_with_style(&ack_payload, &default_fmt)
            .unwrap()["systemMessage"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(ack_out, "✅ ❯ 🔖·9 finished (done)");

        // programmatic_render == Never suppresses query and ack cards.
        let never_fmt = DisplayFormat {
            programmatic_render: ProgrammaticRenderPolicy::Never,
            ..default_fmt.clone()
        };
        assert_eq!(
            evaluate_post_wait_for_message_with_style(&list_payload, &never_fmt),
            None
        );
        assert_eq!(
            evaluate_post_wait_for_message_with_style(&ack_payload, &never_fmt),
            None
        );

        // echo_rendered: true suppresses duplicate hook systemMessage.
        let echo_true_send = serde_json::json!({
            "tool_name": "mcp__agentelegraph__send",
            "tool_response": {
                "message": {
                    "id": 6,
                    "from_session": "claude-1",
                    "to_session": "agy-1",
                    "state": "pending",
                    "created_at": 1_000
                },
                "echo_rendered": true,
                "rendered": "📤 ❯❯❯ 🤖·`agy-1`  🔖·`6`"
            }
        })
        .to_string();
        assert_eq!(
            evaluate_post_wait_for_message_with_style(&echo_true_send, &default_fmt),
            None
        );
    }
}
