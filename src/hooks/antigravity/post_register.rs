//! Antigravity `PostToolUse` register hook handler.

use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::hooks::is_register_tool_name;
use crate::util::now_unix_ms;
use crate::util::xdg::non_empty_trimmed;

use super::state_cache::{record_registration_credentials, record_surface_conversation_state};
use super::{AntigravityToolCall, is_broker_server_name};

#[derive(Debug, Deserialize)]
struct AntigravityPostToolUsePayload {
    #[serde(default, rename = "conversationId", alias = "conversation_id")]
    conversation_id: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default, rename = "workspacePaths", alias = "workspace_paths")]
    workspace_paths: Vec<String>,
    #[serde(default, rename = "toolCall", alias = "tool_call")]
    tool_call: Option<AntigravityToolCall>,
    #[serde(default, alias = "toolName")]
    tool_name: String,
    #[serde(default, rename = "toolResponse", alias = "tool_response")]
    tool_response: Value,
    #[serde(default, rename = "toolOutput", alias = "tool_output")]
    tool_output: Value,
    #[serde(default)]
    result: Value,
    #[serde(default, rename = "toolResult", alias = "tool_result")]
    tool_result: Value,
    #[serde(default)]
    output: Value,
    #[serde(default)]
    response: Value,
}

/// Outcome of evaluating an Antigravity `PostToolUse` payload for `register`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityPostRegisterOutcome {
    pub registered_session_id: String,
    pub cached: bool,
    pub hook_output: Value,
}

/// Evaluates an Antigravity `PostToolUse` payload for `register` at timestamp `now_ms`,
/// extracting `session.session_id` and `session_secret` and persisting them under
/// `conversationId` (falling back to `fallback_conversation_id`), and — when `surface_key`
/// and a workspace path are present — updating the per-surface last-conversation mapping.
pub fn evaluate_post_register_with_surface(
    raw_json: &str,
    state_dir: Option<&Path>,
    fallback_conversation_id: Option<&str>,
    surface_key: Option<&str>,
    fallback_cwd: Option<&Path>,
    now_ms: i64,
) -> Option<AntigravityPostRegisterOutcome> {
    let payload: AntigravityPostToolUsePayload = serde_json::from_str(raw_json).ok()?;
    if !is_post_register_tool(&payload) {
        return None;
    }

    let envelope = [
        &payload.tool_response,
        &payload.tool_output,
        &payload.result,
        &payload.tool_result,
        &payload.output,
        &payload.response,
    ]
    .into_iter()
    .find_map(|candidate| unwrap_register_response_json(candidate, 0))?;
    let registered_id = extract_registered_session_id(&envelope)?;
    let session_secret = extract_session_secret(&envelope)?;

    let conv_id = non_empty_trimmed(payload.conversation_id.as_deref())
        .or_else(|| non_empty_trimmed(fallback_conversation_id));

    let cached = match (state_dir, conv_id) {
        (Some(dir), Some(cid)) => {
            record_registration_credentials(dir, cid, registered_id, session_secret, now_ms)
                .ok()
                .flatten()
                .is_some()
        }
        _ => false,
    };

    let effective_cwd = non_empty_trimmed(payload.cwd.as_deref())
        .or_else(|| {
            payload
                .workspace_paths
                .iter()
                .find_map(|p| non_empty_trimmed(Some(p.as_str())))
        })
        .map(Path::new)
        .or(fallback_cwd);

    if let (Some(dir), Some(skey), Some(cwd), Some(cid)) =
        (state_dir, surface_key, effective_cwd, conv_id)
    {
        let _ = record_surface_conversation_state(dir, skey, cwd, cid, Some(registered_id), now_ms);
    }

    Some(AntigravityPostRegisterOutcome {
        registered_session_id: registered_id.to_owned(),
        cached,
        hook_output: json!({}),
    })
}

/// Evaluates an Antigravity `PostToolUse` payload for `register` at timestamp `now_ms`,
/// extracting `session.session_id` and `session_secret` and persisting them under
/// `conversationId` (falling back to `fallback_conversation_id`).
pub fn evaluate_post_register_with_state(
    raw_json: &str,
    state_dir: Option<&Path>,
    fallback_conversation_id: Option<&str>,
    now_ms: i64,
) -> Option<AntigravityPostRegisterOutcome> {
    evaluate_post_register_with_surface(
        raw_json,
        state_dir,
        fallback_conversation_id,
        None,
        None,
        now_ms,
    )
}

/// Evaluates an Antigravity `PostToolUse` payload for `register` using the current timestamp.
pub fn evaluate_post_register(
    raw_json: &str,
    state_dir: Option<&Path>,
    fallback_conversation_id: Option<&str>,
) -> Option<AntigravityPostRegisterOutcome> {
    evaluate_post_register_with_state(raw_json, state_dir, fallback_conversation_id, now_unix_ms())
}

fn is_post_register_tool(payload: &AntigravityPostToolUsePayload) -> bool {
    if let Some(tc) = &payload.tool_call {
        if tc.name == "call_mcp_tool" {
            let server = tc
                .args
                .get("ServerName")
                .or_else(|| tc.args.get("serverName"))
                .or_else(|| tc.args.get("server_name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let tool = tc
                .args
                .get("ToolName")
                .or_else(|| tc.args.get("toolName"))
                .or_else(|| tc.args.get("tool_name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            return is_broker_server_name(server) && tool == "register";
        }
        return is_register_tool_name(&tc.name);
    }
    payload.tool_name.is_empty() || is_register_tool_name(&payload.tool_name)
}

const MAX_UNWRAP_DEPTH: u8 = 6;
const RESPONSE_WRAPPER_KEYS: &[&str] = &[
    "structuredContent",
    "structured_content",
    "content",
    "result",
    "output",
    "toolOutput",
    "tool_output",
    "toolResponse",
    "tool_response",
    "toolResult",
    "tool_result",
    "response",
    "data",
    "payload",
    "text",
    "value",
    "body",
];

fn extract_registered_session_id(value: &Value) -> Option<&str> {
    value
        .get("session")
        .and_then(|s| s.get("session_id"))
        .or_else(|| value.get("session_id"))
        .and_then(Value::as_str)
        .and_then(|s| non_empty_trimmed(Some(s)))
}

fn extract_session_secret(value: &Value) -> Option<&str> {
    value
        .get("session_secret")
        .and_then(Value::as_str)
        .and_then(|s| non_empty_trimmed(Some(s)))
}

fn unwrap_register_response_json(value: &Value, depth: u8) -> Option<Value> {
    if depth > MAX_UNWRAP_DEPTH {
        return None;
    }
    match value {
        Value::Object(map) => {
            if extract_registered_session_id(value).is_some()
                && extract_session_secret(value).is_some()
            {
                return Some(value.clone());
            }
            for key in RESPONSE_WRAPPER_KEYS {
                if let Some(inner) = map.get(*key)
                    && let Some(found) = unwrap_register_response_json(inner, depth + 1)
                {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(blocks) => blocks
            .iter()
            .find_map(|block| unwrap_register_response_json(block, depth + 1)),
        Value::String(raw) => {
            let parsed = serde_json::from_str::<Value>(raw).ok()?;
            unwrap_register_response_json(&parsed, depth + 1)
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::super::state_cache::{load_conversation_state, record_conversation_title};
    use super::*;

    #[test]
    fn antigravity_post_register_caches_credentials_and_preserves_title() {
        let state_dir = tempfile::tempdir().unwrap();
        record_conversation_title(state_dir.path(), "conv-post", "agy-worker", 1_000).unwrap();

        // call_mcp_tool envelope with content-block JSON string.
        let post_payload = json!({
            "conversationId": "conv-post",
            "toolCall": {
                "name": "call_mcp_tool",
                "args": {
                    "ServerName": "agentelegraph_broker",
                    "ToolName": "register",
                    "Arguments": { "session_id": "agy-worker" }
                }
            },
            "toolResponse": {
                "content": [{
                    "type": "text",
                    "text": json!({
                        "session": { "session_id": "agy-worker" },
                        "session_secret": "sec-post-123",
                        "mode": "listen"
                    }).to_string()
                }]
            }
        })
        .to_string();

        let outcome =
            evaluate_post_register_with_state(&post_payload, Some(state_dir.path()), None, 2_000)
                .unwrap();
        assert_eq!(outcome.registered_session_id, "agy-worker");
        assert!(outcome.cached);
        assert_eq!(outcome.hook_output, json!({}));

        let cached = load_conversation_state(state_dir.path(), "conv-post").unwrap();
        assert_eq!(cached.title.as_deref(), Some("agy-worker"));
        assert_eq!(cached.session_id.as_deref(), Some("agy-worker"));
        assert_eq!(cached.session_secret.as_deref(), Some("sec-post-123"));
        assert_eq!(cached.updated_at_ms, 2_000);

        // Falls back to ANTIGRAVITY_CONVERSATION_ID when stdin omits conversationId.
        let fallback_payload = json!({
            "tool_name": "mcp_agentelegraph_broker_register",
            "tool_response": {
                "session": { "session_id": "agy-fallback" },
                "session_secret": "sec-fallback-456"
            }
        })
        .to_string();
        let fallback_out = evaluate_post_register_with_state(
            &fallback_payload,
            Some(state_dir.path()),
            Some("conv-env-fallback"),
            3_000,
        )
        .unwrap();
        assert_eq!(fallback_out.registered_session_id, "agy-fallback");
        assert!(fallback_out.cached);
        let cached_fallback =
            load_conversation_state(state_dir.path(), "conv-env-fallback").unwrap();
        assert_eq!(
            cached_fallback.session_secret.as_deref(),
            Some("sec-fallback-456")
        );

        // Non-register tools are ignored cleanly.
        let other_payload = json!({
            "conversationId": "conv-post",
            "toolCall": {
                "name": "call_mcp_tool",
                "args": {
                    "ServerName": "agentelegraph_broker",
                    "ToolName": "list_sessions",
                    "Arguments": {}
                }
            },
            "toolResponse": {
                "session": { "session_id": "ignored" },
                "session_secret": "ignored"
            }
        })
        .to_string();
        assert_eq!(
            evaluate_post_register_with_state(&other_payload, Some(state_dir.path()), None, 4_000),
            None
        );
    }

    #[test]
    fn antigravity_post_register_records_surface_mapping() {
        use super::super::state_cache::load_surface_conversation_state;

        let state_dir = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let payload = json!({
            "conversationId": "conv-post-surf",
            "tool_name": "mcp_agentelegraph_broker_register",
            "tool_response": {
                "session": { "session_id": "agy-surf-peer" },
                "session_secret": "sec-surf-123"
            }
        })
        .to_string();

        let outcome = evaluate_post_register_with_surface(
            &payload,
            Some(state_dir.path()),
            None,
            Some("cmux:surface:99"),
            Some(ws.path()),
            5_000,
        )
        .unwrap();
        assert_eq!(outcome.registered_session_id, "agy-surf-peer");
        assert!(outcome.cached);

        let surface =
            load_surface_conversation_state(state_dir.path(), "cmux:surface:99", ws.path())
                .unwrap();
        assert_eq!(surface.conversation_id, "conv-post-surf");
        assert_eq!(surface.session_id.as_deref(), Some("agy-surf-peer"));
        assert_eq!(surface.updated_at_ms, 5_000);
    }

    #[test]
    fn antigravity_post_register_unwraps_alternate_envelope_shapes_and_caches_with_0600() {
        let state_dir = tempfile::tempdir().unwrap();
        record_conversation_title(state_dir.path(), "conv-alt", "initial-title", 500).unwrap();

        let inner_register = json!({
            "session": { "session_id": "agy-alt-peer" },
            "session_secret": "sec-alt-999"
        });

        let cases = [
            // 1. `toolOutput` carrying a double-encoded JSON string with `content` blocks,
            //    while `toolResponse` is an empty object that must fall through.
            json!({
                "conversationId": "conv-alt",
                "toolName": "mcp_agentelegraph_broker_register",
                "toolResponse": {},
                "toolOutput": json!({
                    "content": [{
                        "type": "text",
                        "text": inner_register.to_string()
                    }]
                }).to_string()
            }),
            // 2. `structuredContent` inside `tool_output` with camelCase `toolCall.args`.
            json!({
                "conversation_id": "conv-alt",
                "toolCall": {
                    "name": "call_mcp_tool",
                    "args": {
                        "serverName": "agentelegraph_broker",
                        "toolName": "register"
                    }
                },
                "tool_output": {
                    "structuredContent": inner_register
                }
            }),
            // 3. Top-level array of JSON strings in `tool_result`.
            json!({
                "conversationId": "conv-alt",
                "tool_name": "mcp_agentelegraph_broker_register",
                "tool_result": [inner_register.to_string()]
            }),
            // 4. Flat `{ session_id, session_secret }` inside `output.data`.
            json!({
                "conversationId": "conv-alt",
                "tool_name": "mcp_agentelegraph_broker_register",
                "output": {
                    "data": {
                        "session_id": "agy-alt-peer",
                        "session_secret": "sec-alt-999"
                    }
                }
            }),
            // 5. `response` wrapper with nested `content` block containing object directly.
            json!({
                "conversationId": "conv-alt",
                "tool_name": "mcp_agentelegraph_broker_register",
                "response": {
                    "content": [{
                        "type": "text",
                        "text": inner_register
                    }]
                }
            }),
        ];

        for (idx, payload) in cases.iter().enumerate() {
            let now_ms = 10_000 + i64::try_from(idx).unwrap();
            let outcome = evaluate_post_register_with_state(
                &payload.to_string(),
                Some(state_dir.path()),
                None,
                now_ms,
            )
            .unwrap_or_else(|| panic!("case {idx} failed to unwrap register payload: {payload}"));
            assert_eq!(outcome.registered_session_id, "agy-alt-peer");
            assert!(outcome.cached);

            let cached = load_conversation_state(state_dir.path(), "conv-alt").unwrap();
            assert_eq!(cached.title.as_deref(), Some("initial-title"));
            assert_eq!(cached.session_id.as_deref(), Some("agy-alt-peer"));
            assert_eq!(cached.session_secret.as_deref(), Some("sec-alt-999"));
            assert_eq!(cached.updated_at_ms, now_ms);
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file_mode = std::fs::metadata(state_dir.path().join("conv-alt.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(file_mode, 0o600);
        }
    }
}
