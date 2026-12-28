//! Claude Code `PostToolUse` register and `wait` hook handler.

use std::path::Path;

use serde_json::Value;

use crate::core::{DisplayFormat, Harness};
use crate::hooks::lifecycle::{StandardPostRegisterInput, evaluate_standard_post_register};
use crate::util::xdg::non_empty_trimmed;

use super::pre_register::read_transcript_title;
use super::{ClaudeHookEnv, ClaudePostToolUsePayload};

/// Outcome of evaluating a Claude Code `PostToolUse` payload for `register` or `wait`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostRegisterOutcome {
    pub registered_session_id: String,
    pub hook_output: Option<Value>,
}

/// Evaluates a Claude Code `PostToolUse` JSON payload for `register` or `wait`.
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
    let runtime_env = env.to_runtime_env();

    let outcome = evaluate_standard_post_register(
        Harness::ClaudeCode,
        &runtime_env,
        StandardPostRegisterInput {
            native_session_id: payload.session_id.as_deref(),
            tool_name: &payload.tool_name,
            tool_input: &payload.tool_input,
            tool_response: &payload.tool_response,
            workspace: None,
        },
        fmt,
        || {
            let path = non_empty_trimmed(payload.transcript_path.as_deref())?;
            read_transcript_title(Path::new(path)).ok().flatten()
        },
    )?;

    let registered_session_id = outcome.registered_session_id.clone();
    Some(PostRegisterOutcome {
        registered_session_id,
        hook_output: outcome.into_system_message_json(),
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
    use super::super::secrets::load_cached_secret;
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
    fn post_register_caches_secret_from_wait_and_ignores_secretless_wait() {
        let state_dir = tempfile::tempdir().unwrap();
        let env = ClaudeHookEnv {
            launch_mode: Some("listen".to_owned()),
            launch_name: None,
            secrets_dir: Some(state_dir.path().to_path_buf()),
            broker_base_url: None,
            ..ClaudeHookEnv::default()
        };

        // 1. Auto-registering wait with tool_input.session_id caches secret.
        let wait_payload = serde_json::json!({
            "session_id": "claude-uuid-789",
            "tool_name": "mcp__agentelegraph__wait",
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

        // 2. wait omitting tool_input resolves session_id from messages[0].to_session.
        let wait_msg_payload = serde_json::json!({
            "session_id": "claude-uuid-790",
            "tool_name": "mcp__agentelegraph__wait",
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

        // 3. Normal wait response without session_secret is ignored.
        let no_secret_payload = serde_json::json!({
            "session_id": "claude-uuid-789",
            "tool_name": "mcp__agentelegraph__wait",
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
