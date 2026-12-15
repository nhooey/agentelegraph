//! Claude Code `PostToolUse` register and `wait_for_message` hook handler.

use std::path::Path;

use serde_json::{Value, json};

use crate::config::load_shipped_defaults;
use crate::core::{DisplayFormat, RenderTarget, format_tool_result_card};
use crate::hooks::{is_register_tool_name, is_wait_for_message_tool_name};
use crate::util::xdg::non_empty_trimmed;

use super::pre_register::read_transcript_title;
use super::secrets::{CachedSessionState, load_cached_secret, save_cached_secret};
use super::{
    ClaudeHookEnv, ClaudePostToolUsePayload, normalize_register_mode,
    unwrap_tool_response_json_matching,
};

/// Outcome of evaluating a Claude Code `PostToolUse` payload for `register` or `wait_for_message`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostRegisterOutcome {
    pub registered_session_id: String,
    pub hook_output: Option<Value>,
}

/// Evaluates a Claude Code `PostToolUse` JSON payload for `register` or `wait_for_message`.
///
/// Caches any returned `session_secret` keyed by Claude's internal `session_id` (when available),
/// returns the resolved `registered_session_id` so the CLI shell can synchronize multiplexer
/// tab titles, and populates `hook_output` with `{"systemMessage": "..."}` when `echo_rendered`
/// is `false` on `register` or when `unread_count > 0`.
pub fn evaluate_post_register_outcome(
    raw_json: &str,
    env: &ClaudeHookEnv,
) -> Option<PostRegisterOutcome> {
    evaluate_post_register_outcome_with_style(raw_json, env, None)
}

/// Style-aware variant of [`evaluate_post_register_outcome`] formatting programmatic
/// registration confirmations with `fmt` (falling back to shipped defaults when `None`).
pub fn evaluate_post_register_outcome_with_style(
    raw_json: &str,
    env: &ClaudeHookEnv,
    fmt: Option<&DisplayFormat>,
) -> Option<PostRegisterOutcome> {
    let payload: ClaudePostToolUsePayload = serde_json::from_str(raw_json).ok()?;
    if !payload.tool_name.is_empty()
        && !is_register_tool_name(&payload.tool_name)
        && !is_wait_for_message_tool_name(&payload.tool_name)
    {
        return None;
    }

    let envelope = unwrap_tool_response_json_matching(&payload.tool_response, |map| {
        map.get("session_secret")
            .and_then(Value::as_str)
            .and_then(|s| non_empty_trimmed(Some(s)))
            .is_some()
    })?;

    let session_secret = envelope
        .get("session_secret")
        .and_then(Value::as_str)
        .and_then(|s| non_empty_trimmed(Some(s)))?;

    let existing_cached = env
        .secrets_dir
        .as_deref()
        .zip(payload.session_id.as_deref())
        .and_then(|(secrets_dir, claude_sid)| load_cached_secret(secrets_dir, claude_sid));

    let registered_id =
        resolve_registered_session_id(&envelope, &payload, env, existing_cached.as_ref())?;

    let mode = envelope
        .get("mode")
        .and_then(Value::as_str)
        .and_then(normalize_register_mode)
        .or_else(|| {
            payload
                .tool_input
                .get("mode")
                .and_then(Value::as_str)
                .and_then(normalize_register_mode)
        })
        .or_else(|| env.launch_mode.as_deref().and_then(normalize_register_mode))
        .map(ToOwned::to_owned)
        .or_else(|| existing_cached.and_then(|c| c.mode));

    if let (Some(secrets_dir), Some(claude_sid)) =
        (env.secrets_dir.as_deref(), payload.session_id.as_deref())
    {
        let cached = CachedSessionState {
            session_id: registered_id.clone(),
            session_secret: session_secret.to_owned(),
            mode,
        };
        let _ = save_cached_secret(secrets_dir, claude_sid, &cached);
    }

    let is_register =
        is_register_tool_name(&payload.tool_name) || envelope.get("session").is_some();
    let echo_rendered = envelope.get("echo_rendered").and_then(Value::as_bool);
    let mut parts: Vec<String> = Vec::new();
    if is_register && echo_rendered == Some(false) {
        let owned_default;
        let effective_fmt = match fmt {
            Some(f) => Some(f),
            None => {
                owned_default = load_shipped_defaults().ok().map(|e| e.config.display);
                owned_default.as_ref()
            }
        };
        if let Some(style) = effective_fmt
            && let Some(card) =
                format_tool_result_card("register", &envelope, style, RenderTarget::Plain, 0)
        {
            parts.push(card);
        }
    }

    let unread_count = envelope
        .get("unread_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if unread_count > 0 {
        let noun = if unread_count == 1 {
            "message"
        } else {
            "messages"
        };
        parts.push(format!(
            "agentelegraph: {unread_count} unread {noun} waiting for \"{registered_id}\" — call `wait_for_message(timeout_seconds: 0)` to drain."
        ));
    }

    let hook_output = if parts.is_empty() {
        None
    } else {
        Some(json!({
            "systemMessage": parts.join("\n")
        }))
    };

    Some(PostRegisterOutcome {
        registered_session_id: registered_id,
        hook_output,
    })
}

fn resolve_registered_session_id(
    envelope: &Value,
    payload: &ClaudePostToolUsePayload,
    env: &ClaudeHookEnv,
    existing_cached: Option<&CachedSessionState>,
) -> Option<String> {
    let from_envelope = envelope
        .get("session")
        .and_then(|s| s.get("session_id"))
        .or_else(|| envelope.get("session_id"))
        .and_then(Value::as_str)
        .and_then(|s| non_empty_trimmed(Some(s)));
    if let Some(id) = from_envelope {
        return Some(id.to_owned());
    }

    if let Some(id) = payload
        .tool_input
        .get("session_id")
        .and_then(Value::as_str)
        .and_then(|s| non_empty_trimmed(Some(s)))
    {
        return Some(id.to_owned());
    }

    if let Some(id) = envelope
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|msgs| msgs.first())
        .and_then(|msg| msg.get("to_session"))
        .and_then(Value::as_str)
        .and_then(|s| non_empty_trimmed(Some(s)))
    {
        return Some(id.to_owned());
    }

    if let Some(path) = payload
        .transcript_path
        .as_deref()
        .and_then(|p| non_empty_trimmed(Some(p)))
        && let Ok(Some(title)) = read_transcript_title(Path::new(path))
    {
        return Some(title);
    }

    existing_cached
        .and_then(|c| non_empty_trimmed(Some(c.session_id.as_str())))
        .or_else(|| non_empty_trimmed(env.launch_name.as_deref()))
        .map(ToOwned::to_owned)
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

    #[test]
    fn post_register_caches_secret_from_wait_for_message_and_ignores_secretless_wait() {
        let state_dir = tempfile::tempdir().unwrap();
        let env = ClaudeHookEnv {
            launch_mode: Some("listen".to_owned()),
            launch_name: None,
            secrets_dir: Some(state_dir.path().to_path_buf()),
            broker_base_url: None,
        };

        // 1. Auto-registering wait_for_message with tool_input.session_id caches secret.
        let wait_payload = serde_json::json!({
            "session_id": "claude-uuid-789",
            "tool_name": "mcp__agentelegraph__wait_for_message",
            "tool_input": {
                "session_id": "claude-auto",
                "vendor": "claude-code",
                "workspace": "/work/repo",
                "timeout_seconds": 0
            },
            "tool_response": {
                "content": [{
                    "type": "text",
                    "text": serde_json::json!({
                        "messages": [],
                        "timed_out": true,
                        "echo_rendered": false,
                        "session_secret": "sec-c1"
                    }).to_string()
                }]
            }
        })
        .to_string();

        let outcome = evaluate_post_register_outcome(&wait_payload, &env).unwrap();
        assert_eq!(outcome.registered_session_id, "claude-auto");
        assert_eq!(outcome.hook_output, None);

        let cached = load_cached_secret(state_dir.path(), "claude-uuid-789").unwrap();
        assert_eq!(cached.session_id, "claude-auto");
        assert_eq!(cached.session_secret, "sec-c1");
        assert_eq!(cached.mode.as_deref(), Some("listen"));

        // 2. wait_for_message omitting tool_input resolves session_id from messages[0].to_session.
        let wait_msg_payload = serde_json::json!({
            "session_id": "claude-uuid-790",
            "tool_name": "mcp__agentelegraph__wait_for_message",
            "tool_response": {
                "messages": [{
                    "id": 9,
                    "from_session": "agy-main",
                    "to_session": "claude-from-msg",
                    "body": "hi"
                }],
                "timed_out": false,
                "echo_rendered": false,
                "session_secret": "sec-c2"
            }
        })
        .to_string();
        let msg_outcome = evaluate_post_register_outcome(&wait_msg_payload, &env).unwrap();
        assert_eq!(msg_outcome.registered_session_id, "claude-from-msg");
        let cached_msg = load_cached_secret(state_dir.path(), "claude-uuid-790").unwrap();
        assert_eq!(cached_msg.session_secret, "sec-c2");

        // 3. Normal wait_for_message response without session_secret is ignored.
        let no_secret_payload = serde_json::json!({
            "session_id": "claude-uuid-789",
            "tool_name": "mcp__agentelegraph__wait_for_message",
            "tool_response": {
                "messages": [],
                "timed_out": true,
                "echo_rendered": false
            }
        })
        .to_string();
        assert_eq!(
            evaluate_post_register_outcome(&no_secret_payload, &env),
            None
        );
    }

    #[test]
    fn post_register_emits_programmatic_confirmation_when_echo_rendered_is_false() {
        let env = ClaudeHookEnv::default();
        let payload = serde_json::json!({
            "session_id": "claude-uuid-900",
            "tool_name": "mcp__agentelegraph__register",
            "tool_response": {
                "content": [{
                    "type": "text",
                    "text": serde_json::json!({
                        "session": { "session_id": "claude-zero-echo" },
                        "session_secret": "sec-zero",
                        "mode": "listen",
                        "echo_rendered": false,
                        "unread_count": 0
                    }).to_string()
                }]
            }
        })
        .to_string();

        let outcome = evaluate_post_register_outcome(&payload, &env).unwrap();
        assert_eq!(outcome.registered_session_id, "claude-zero-echo");
        let msg = outcome.hook_output.unwrap()["systemMessage"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            msg,
            "📡 ❯ 🤖·claude-zero-echo listening for inbound messages"
        );
    }
}
