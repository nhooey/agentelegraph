//! Claude Code `SessionStart`, `PreToolUse`, and `PostToolUse` hooks for `agentelegraph`.
//!
//! - `SessionStart` (`claude-session-start`): emits resolved `{ session_id, mode, vendor, workspace }` context.
//! - `PreToolUse` (`claude-pre-register`): enforces `custom-title` parity on `register` and
//!   `wait_for_message` and auto-populates missing `session_id`, `vendor`, `workspace`, `mode`,
//!   and cached `session_secret` via `updatedInput`.
//! - `PostToolUse` (`claude-post-register`): caches `session_secret` from `register` and
//!   auto-registering `wait_for_message` responses in owner-only local state and surfaces
//!   reconnect `unread_count > 0` via `systemMessage`.
//! - `PostToolUse` (`claude-post-wait-for-message`): surfaces inbound messages via `systemMessage`.

mod post_register;
mod post_wait;
mod pre_register;
mod prompt_submit;
mod secrets;

use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::launch::{ENV_LAUNCH_MODE, ENV_LAUNCH_NAME};
use crate::util::xdg::read_non_empty_env;

pub use post_register::{
    PostRegisterOutcome, evaluate_post_register_outcome, evaluate_post_register_with_env,
};
pub use post_wait::evaluate_post_wait_for_message_with_style;
pub use pre_register::{
    RegisterPatchContext, compute_register_patch, evaluate_payload, evaluate_pre_register_with_env,
    extract_latest_custom_title,
};
pub use prompt_submit::handle_prompt_submit_with_dir;
pub use secrets::default_secrets_dir;

use pre_register::read_transcript_title;

/// Environment inputs read by Claude Code hooks (injectable for hermetic tests).
#[derive(Debug, Clone, Default)]
pub struct ClaudeHookEnv {
    pub launch_mode: Option<String>,
    pub launch_name: Option<String>,
    pub secrets_dir: Option<PathBuf>,
}

impl ClaudeHookEnv {
    /// Reads `AGENTELEGRAPH_LAUNCH_*` and the XDG state directory from the process environment.
    pub fn from_env() -> Self {
        let launch_mode = read_non_empty_env(ENV_LAUNCH_MODE);
        let launch_name = read_non_empty_env(ENV_LAUNCH_NAME);
        let secrets_dir = default_secrets_dir();
        Self {
            launch_mode,
            launch_name,
            secrets_dir,
        }
    }

    fn normalized_launch_mode(&self) -> Option<&'static str> {
        normalize_register_mode(self.launch_mode.as_deref()?)
    }

    fn normalized_launch_name(&self) -> Option<&str> {
        self.launch_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
}

pub(super) fn normalize_register_mode(raw: &str) -> Option<&'static str> {
    match raw.trim() {
        "listen" => Some("listen"),
        "on-demand" => Some("on-demand"),
        "send-only" => Some("send-only"),
        _ => None,
    }
}

#[derive(Debug, Deserialize)]
struct ClaudeSessionStartPayload {
    #[serde(default)]
    transcript_path: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
}

/// Evaluates a Claude Code `SessionStart` JSON payload, emitting compact `additionalContext`
/// with resolved `{ session_id, mode, vendor, workspace }` when available.
pub fn evaluate_session_start_with_env(raw_json: &str, env: &ClaudeHookEnv) -> Option<Value> {
    let payload: ClaudeSessionStartPayload = serde_json::from_str(raw_json).ok()?;

    let transcript_title = payload
        .transcript_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|path| read_transcript_title(Path::new(path)).ok().flatten());

    let session_id =
        transcript_title.or_else(|| env.normalized_launch_name().map(ToOwned::to_owned));
    let mode = env.normalized_launch_mode();
    let workspace = payload
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if session_id.is_none() && mode.is_none() && workspace.is_none() {
        return None;
    }

    let mut ctx = Map::new();
    ctx.insert("vendor".to_owned(), Value::String("claude-code".to_owned()));
    if let Some(id) = session_id {
        ctx.insert("session_id".to_owned(), Value::String(id));
    }
    if let Some(m) = mode {
        ctx.insert("mode".to_owned(), Value::String(m.to_owned()));
    }
    if let Some(ws) = workspace {
        ctx.insert("workspace".to_owned(), Value::String(ws.to_owned()));
    }

    let summary = serde_json::to_string(&Value::Object(ctx)).ok()?;
    Some(json!({
        "hookSpecificOutput": {
            "hookEventName": "SessionStart",
            "additionalContext": format!("agentelegraph session context: {summary}"),
        }
    }))
}

#[derive(Debug, Deserialize)]
pub(super) struct ClaudePostToolUsePayload {
    #[serde(default)]
    pub(super) session_id: Option<String>,
    #[serde(default)]
    pub(super) tool_name: String,
    #[serde(default)]
    pub(super) tool_input: Value,
    #[serde(default)]
    pub(super) tool_response: Value,
    #[serde(default)]
    pub(super) transcript_path: Option<String>,
}

pub(super) fn unwrap_tool_response_json_matching<F>(value: &Value, matches: F) -> Option<Value>
where
    F: Fn(&Map<String, Value>) -> bool + Copy,
{
    match value {
        Value::Object(map) => {
            if matches(map) {
                return Some(value.clone());
            }
            if let Some(Value::Array(blocks)) = map.get("content") {
                return extract_from_content_blocks(blocks, matches);
            }
            None
        }
        Value::Array(blocks) => extract_from_content_blocks(blocks, matches),
        Value::String(raw) => {
            let parsed = serde_json::from_str::<Value>(raw).ok()?;
            match parsed {
                Value::Object(ref map) if matches(map) => Some(parsed),
                Value::Object(ref map) => map
                    .get("content")
                    .and_then(Value::as_array)
                    .and_then(|blocks| extract_from_content_blocks(blocks, matches)),
                Value::Array(ref blocks) => extract_from_content_blocks(blocks, matches),
                Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => None,
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => None,
    }
}

fn extract_from_content_blocks<F>(blocks: &[Value], matches: F) -> Option<Value>
where
    F: Fn(&Map<String, Value>) -> bool + Copy,
{
    blocks.iter().find_map(|block| {
        let text = block.get("text").and_then(Value::as_str)?;
        let parsed = serde_json::from_str::<Value>(text).ok()?;
        let ok = parsed.as_object().is_some_and(matches);
        ok.then_some(parsed)
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use tempfile::NamedTempFile;

    use super::*;

    #[test]
    fn session_start_emits_compact_context_from_transcript_cwd_and_env() {
        let mut transcript = NamedTempFile::new().unwrap();
        std::io::Write::write_all(
            &mut transcript,
            b"{\"type\":\"custom-title\",\"customTitle\":\"resumed-claude\"}\n",
        )
        .unwrap();
        let env = ClaudeHookEnv {
            launch_mode: Some("listen".to_owned()),
            launch_name: Some("fallback-name".to_owned()),
            secrets_dir: None,
        };
        let payload = serde_json::json!({
            "transcript_path": transcript.path().display().to_string(),
            "cwd": "/work/agentelegraph"
        })
        .to_string();

        let out = evaluate_session_start_with_env(&payload, &env).unwrap();
        assert_eq!(out["hookSpecificOutput"]["hookEventName"], "SessionStart");
        let ctx = out["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(
            ctx.contains("\"session_id\":\"resumed-claude\""),
            "got: {ctx}"
        );
        assert!(ctx.contains("\"mode\":\"listen\""), "got: {ctx}");
        assert!(ctx.contains("\"vendor\":\"claude-code\""), "got: {ctx}");
        assert!(
            ctx.contains("\"workspace\":\"/work/agentelegraph\""),
            "got: {ctx}"
        );
    }
}
