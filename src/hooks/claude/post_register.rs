//! Claude Code `PostToolUse` register hook handler.

use serde_json::{Value, json};

use crate::hooks::is_register_tool_name;

use super::secrets::{CachedSessionState, save_cached_secret};
use super::{
    ClaudeHookEnv, ClaudePostToolUsePayload, normalize_register_mode,
    unwrap_tool_response_json_matching,
};

/// Outcome of evaluating a Claude Code `PostToolUse` payload for `register`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostRegisterOutcome {
    pub registered_session_id: String,
    pub hook_output: Option<Value>,
}

/// Evaluates a Claude Code `PostToolUse` JSON payload for `register`.
///
/// Caches the returned `session_secret` keyed by Claude's internal `session_id` (when available),
/// returns the resolved `registered_session_id` so the CLI shell can synchronize multiplexer
/// tab titles, and populates `hook_output` with `{"systemMessage": "..."}` when `unread_count > 0`.
pub fn evaluate_post_register_outcome(
    raw_json: &str,
    env: &ClaudeHookEnv,
) -> Option<PostRegisterOutcome> {
    let payload: ClaudePostToolUsePayload = serde_json::from_str(raw_json).ok()?;
    if !payload.tool_name.is_empty() && !is_register_tool_name(&payload.tool_name) {
        return None;
    }

    let envelope = unwrap_tool_response_json_matching(&payload.tool_response, |map| {
        map.contains_key("session_secret") && map.contains_key("session")
    })?;

    let registered_id = envelope
        .get("session")
        .and_then(|s| s.get("session_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let session_secret = envelope
        .get("session_secret")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let mode = envelope
        .get("mode")
        .and_then(Value::as_str)
        .and_then(normalize_register_mode)
        .map(ToOwned::to_owned);

    if let (Some(secrets_dir), Some(claude_sid)) =
        (env.secrets_dir.as_deref(), payload.session_id.as_deref())
    {
        let cached = CachedSessionState {
            session_id: registered_id.to_owned(),
            session_secret: session_secret.to_owned(),
            mode,
        };
        let _ = save_cached_secret(secrets_dir, claude_sid, &cached);
    }

    let unread_count = envelope
        .get("unread_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let hook_output = if unread_count == 0 {
        None
    } else {
        let noun = if unread_count == 1 {
            "message"
        } else {
            "messages"
        };
        Some(json!({
            "systemMessage": format!(
                "agentelegraph: {unread_count} unread {noun} waiting for \"{registered_id}\" — call `wait_for_message(timeout_seconds: 0)` to drain."
            )
        }))
    };

    Some(PostRegisterOutcome {
        registered_session_id: registered_id.to_owned(),
        hook_output,
    })
}

/// Evaluates a Claude Code `PostToolUse` JSON payload for `register`.
///
/// Caches the returned `session_secret` keyed by Claude's internal `session_id` (when available)
/// and returns `Some({"systemMessage": "..."})` when `unread_count > 0` so reconnecting sessions
/// immediately see missed messages.
pub fn evaluate_post_register_with_env(raw_json: &str, env: &ClaudeHookEnv) -> Option<Value> {
    evaluate_post_register_outcome(raw_json, env).and_then(|outcome| outcome.hook_output)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn post_register_outcome_returns_registered_id_even_when_unread_is_zero() {
        let env = ClaudeHookEnv::default();
        let payload = serde_json::json!({
            "session_id": "claude-uuid-456",
            "tool_name": "mcp__agentelegraph__register",
            "tool_response": {
                "content": [{
                    "type": "text",
                    "text": serde_json::json!({
                        "session": { "session_id": "agentelegraph: renamed" },
                        "session_secret": "sec-xyz",
                        "mode": "listen",
                        "unread_count": 0
                    }).to_string()
                }]
            }
        })
        .to_string();

        let outcome = evaluate_post_register_outcome(&payload, &env).unwrap();
        assert_eq!(outcome.registered_session_id, "agentelegraph: renamed");
        assert_eq!(outcome.hook_output, None);
    }
}
