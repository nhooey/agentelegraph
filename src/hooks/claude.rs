//! Claude Code `SessionStart`, `PreToolUse`, and `PostToolUse` hooks for `agentelegraph`.
//!
//! - `SessionStart` (`claude-session-start`): emits resolved `{ session_id, mode, vendor, workspace }` context.
//! - `PreToolUse` (`claude-pre-register`): enforces `custom-title` parity and auto-populates missing
//!   `session_id`, `vendor`, `workspace`, `mode`, and cached `session_secret` via `updatedInput`.
//! - `PostToolUse` (`claude-post-register`): caches `session_secret` in owner-only local state and
//!   surfaces reconnect `unread_count > 0` via `systemMessage`.
//! - `PostToolUse` (`claude-post-wait-for-message`): surfaces inbound messages via `systemMessage`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::core::{
    DisplayFormat, InboundMessageSummary, TimestampMs,
    format_inbound_batch_plain_summaries_with_style,
};
use crate::hooks::timing::{RegisterTimingRecord, parse_register_prompt, record_register_timing};
use crate::hooks::{
    HookDecision, HookError, is_register_tool_name, is_wait_for_message_tool_name,
    validate_session_name_parity,
};
use crate::launch::{ENV_LAUNCH_MODE, ENV_LAUNCH_NAME};
use crate::util::xdg::{app_state_dir, non_empty_trimmed, read_non_empty_env};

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

fn normalize_register_mode(raw: &str) -> Option<&'static str> {
    match raw.trim() {
        "listen" => Some("listen"),
        "on-demand" => Some("on-demand"),
        "send-only" => Some("send-only"),
        _ => None,
    }
}

/// Resolves `$XDG_STATE_HOME/agentelegraph/secrets` (falling back to `~/.local/state/agentelegraph/secrets`).
pub fn default_secrets_dir() -> Option<PathBuf> {
    app_state_dir().map(|dir| dir.join("secrets"))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct CachedSessionState {
    session_id: String,
    session_secret: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mode: Option<String>,
}

fn secret_cache_path(secrets_dir: &Path, claude_session_id: &str) -> Option<PathBuf> {
    let trimmed = claude_session_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    let sanitized: String = trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if sanitized.is_empty() || sanitized.chars().all(|c| c == '_') {
        return None;
    }
    Some(secrets_dir.join(format!("{sanitized}.json")))
}

fn load_cached_secret(secrets_dir: &Path, claude_session_id: &str) -> Option<CachedSessionState> {
    let path = secret_cache_path(secrets_dir, claude_session_id)?;
    let contents = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<CachedSessionState>(&contents).ok()
}

fn save_cached_secret(
    secrets_dir: &Path,
    claude_session_id: &str,
    state: &CachedSessionState,
) -> Result<(), std::io::Error> {
    let Some(path) = secret_cache_path(secrets_dir, claude_session_id) else {
        return Ok(());
    };
    std::fs::create_dir_all(secrets_dir)?;
    restrict_dir_permissions(secrets_dir)?;
    let payload = serde_json::to_string_pretty(state)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    write_owner_only_file(&path, payload.as_bytes())
}

#[cfg(unix)]
fn restrict_dir_permissions(dir: &Path) -> Result<(), std::io::Error> {
    use std::os::unix::fs::PermissionsExt;
    // u=rwx,go= (owner-only directory access)
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn restrict_dir_permissions(_dir: &Path) -> Result<(), std::io::Error> {
    Ok(())
}

#[cfg(unix)]
fn write_owner_only_file(path: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    // u=rw,go= (owner-only secret cache file)
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn write_owner_only_file(path: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    std::fs::write(path, bytes)
}

#[derive(Debug, Deserialize)]
struct ClaudePreToolUsePayload {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    tool_name: String,
    #[serde(default)]
    tool_input: Value,
    #[serde(default)]
    transcript_path: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
}

/// Evaluates a Claude Code `PreToolUse` JSON payload against the transcript file on disk
/// with an empty [`ClaudeHookEnv`] (used by tests and callers without env overrides).
pub fn evaluate_payload(raw_json: &str) -> Result<HookDecision, HookError> {
    evaluate_pre_register_with_env(raw_json, &ClaudeHookEnv::default())
}

/// Evaluates a Claude Code `PreToolUse` JSON payload for `register`, enforcing `custom-title`
/// parity while auto-populating missing `session_id`, `vendor`, `workspace`, `mode`, and
/// cached `session_secret` via `updatedInput`.
pub fn evaluate_pre_register_with_env(
    raw_json: &str,
    env: &ClaudeHookEnv,
) -> Result<HookDecision, HookError> {
    let payload: ClaudePreToolUsePayload = serde_json::from_str(raw_json)?;
    if !is_register_tool_name(&payload.tool_name) {
        return Ok(HookDecision::Allow);
    }

    let requested = payload
        .tool_input
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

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

    let Some(title) = native_title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(validate_session_name_parity(
            requested,
            None,
            "run `/rename <name>`",
        ));
    };

    if let Some(req) = requested
        && req != title
    {
        return Ok(validate_session_name_parity(
            Some(req),
            Some(title),
            "run `/rename <name>`",
        ));
    }

    let base_input = payload
        .tool_input
        .as_object()
        .cloned()
        .unwrap_or_else(Map::new);

    let cached_secret = if is_missing_string_field(&base_input, "session_secret") {
        env.secrets_dir
            .as_deref()
            .zip(payload.session_id.as_deref())
            .and_then(|(secrets_dir, claude_sid)| load_cached_secret(secrets_dir, claude_sid))
            .filter(|cached| cached.session_id == title)
            .and_then(|cached| {
                non_empty_trimmed(Some(&cached.session_secret)).map(ToOwned::to_owned)
            })
    } else {
        None
    };

    let context = RegisterPatchContext {
        title,
        cwd: payload.cwd.as_deref(),
        launch_mode: env.launch_mode.as_deref(),
        cached_secret: cached_secret.as_deref(),
    };
    let patch = compute_register_patch(&base_input, &context);
    if patch.is_empty() {
        return Ok(HookDecision::Allow);
    }

    let updated: Map<String, Value> = base_input
        .into_iter()
        .chain(patch.into_iter().map(|(k, v)| (k.to_owned(), v)))
        .collect();
    Ok(HookDecision::AllowWithUpdatedInput(Value::Object(updated)))
}

/// Resolved context inputs used to derive missing fields for a Claude Code `register` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisterPatchContext<'a> {
    pub title: &'a str,
    pub cwd: Option<&'a str>,
    pub launch_mode: Option<&'a str>,
    pub cached_secret: Option<&'a str>,
}

/// Computes the deterministic set of missing `register` fields to populate via `updatedInput`.
///
/// Returns an empty map when every applicable field is already populated on `tool_input`.
pub fn compute_register_patch(
    tool_input: &Map<String, Value>,
    context: &RegisterPatchContext<'_>,
) -> BTreeMap<&'static str, Value> {
    let candidates: [(&'static str, Option<&str>); 5] = [
        ("session_id", non_empty_trimmed(Some(context.title))),
        ("vendor", Some("claude-code")),
        ("workspace", non_empty_trimmed(context.cwd)),
        (
            "mode",
            context.launch_mode.and_then(normalize_register_mode),
        ),
        ("session_secret", non_empty_trimmed(context.cached_secret)),
    ];

    candidates
        .into_iter()
        .filter(|(key, _)| is_missing_string_field(tool_input, key))
        .filter_map(|(key, value)| value.map(|v| (key, Value::String(v.to_owned()))))
        .collect()
}

fn is_missing_string_field(map: &Map<String, Value>, key: &str) -> bool {
    map.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .is_none_or(str::is_empty)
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
struct ClaudePromptSubmitPayload {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
}

/// Handles a Claude Code `UserPromptSubmit` hook payload, recording a start timestamp
/// when the submitted prompt is a `/agentelegraph register` invocation.
///
/// Never blocks or returns an error: invalid JSON, non-matching prompts, missing `cwd`,
/// or unwritable directories return `false` silently.
pub fn handle_prompt_submit_with_dir(
    raw_json: &str,
    timing_dir: Option<&Path>,
    now_ms: i64,
) -> bool {
    let Some(dir) = timing_dir else {
        return false;
    };
    let Ok(payload) = serde_json::from_str::<ClaudePromptSubmitPayload>(raw_json) else {
        return false;
    };
    let Some(prompt) = payload.prompt.as_deref() else {
        return false;
    };
    let Some(matched) = parse_register_prompt(prompt) else {
        return false;
    };
    let Some(workspace) = payload
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    let record = RegisterTimingRecord {
        started_at_ms: now_ms,
        workspace: workspace.to_owned(),
        session_id: matched.session_id,
        conversation_id: payload.session_id,
    };
    record_register_timing(dir, &record, false).unwrap_or(false)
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
struct ClaudePostToolUsePayload {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    tool_name: String,
    #[serde(default)]
    tool_response: Value,
}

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

fn unwrap_tool_response_json_matching<F>(value: &Value, matches: F) -> Option<Value>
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
    use tempfile::{NamedTempFile, tempdir};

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
            "tool_input": {
                "session_id": "claude-reviewer",
                "vendor": "claude-code",
                "workspace": "/repo"
            },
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
    fn pre_register_auto_populates_missing_fields_and_cached_secret() {
        let mut transcript = NamedTempFile::new().unwrap();
        std::io::Write::write_all(
            &mut transcript,
            b"{\"type\":\"custom-title\",\"customTitle\":\"claude-reviewer\"}\n",
        )
        .unwrap();
        let state_dir = tempdir().unwrap();
        let env = ClaudeHookEnv {
            launch_mode: Some("on-demand".to_owned()),
            launch_name: Some("claude-reviewer".to_owned()),
            secrets_dir: Some(state_dir.path().to_path_buf()),
        };

        // PostToolUse caches the secret and surfaces unread_count > 0.
        let post_payload = serde_json::json!({
            "session_id": "claude-uuid-123",
            "tool_name": "mcp__agentelegraph__register",
            "tool_response": {
                "content": [{
                    "type": "text",
                    "text": serde_json::json!({
                        "session": { "session_id": "claude-reviewer" },
                        "session_secret": "sec-abc-999",
                        "mode": "on-demand",
                        "unread_count": 2
                    }).to_string()
                }]
            }
        })
        .to_string();
        let post_out = evaluate_post_register_with_env(&post_payload, &env).unwrap();
        assert!(
            post_out["systemMessage"]
                .as_str()
                .unwrap()
                .contains("2 unread messages")
        );

        // PreToolUse after compaction/resume auto-populates all missing fields including cached secret.
        let pre_payload = serde_json::json!({
            "session_id": "claude-uuid-123",
            "cwd": "/work/agentelegraph",
            "tool_name": "mcp__agentelegraph__register",
            "tool_input": {},
            "transcript_path": transcript.path().display().to_string(),
        })
        .to_string();
        let decision = evaluate_pre_register_with_env(&pre_payload, &env).unwrap();
        assert_eq!(
            decision,
            HookDecision::AllowWithUpdatedInput(serde_json::json!({
                "session_id": "claude-reviewer",
                "vendor": "claude-code",
                "workspace": "/work/agentelegraph",
                "mode": "on-demand",
                "session_secret": "sec-abc-999",
            }))
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let secret_file = state_dir.path().join("claude-uuid-123.json");
            let file_mode = std::fs::metadata(&secret_file)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(file_mode, 0o600);
            let dir_mode = std::fs::metadata(state_dir.path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
        }
    }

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
            HookDecision::Allow | HookDecision::AllowWithUpdatedInput(_) => {
                panic!("expected deny for unreadable transcript path")
            }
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
    fn prompt_submit_records_register_prompts_and_ignores_others() {
        let dir = tempdir().unwrap();

        let matched = serde_json::json!({
            "session_id": "claude-uuid-1",
            "cwd": "/work/agentelegraph",
            "hook_event_name": "UserPromptSubmit",
            "prompt": "/agentelegraph register as \"claude-main\""
        })
        .to_string();
        assert!(handle_prompt_submit_with_dir(
            &matched,
            Some(dir.path()),
            10_000
        ));

        let ignored = serde_json::json!({
            "session_id": "claude-uuid-1",
            "cwd": "/work/agentelegraph",
            "hook_event_name": "UserPromptSubmit",
            "prompt": "fix the failing test"
        })
        .to_string();
        assert!(!handle_prompt_submit_with_dir(
            &ignored,
            Some(dir.path()),
            11_000
        ));
        assert!(!handle_prompt_submit_with_dir(
            "not json",
            Some(dir.path()),
            12_000
        ));

        let elapsed = crate::hooks::timing::consume_register_timing(
            dir.path(),
            "/work/agentelegraph",
            "claude-main",
            14_200,
        );
        assert_eq!(elapsed, Some(4_200));
    }

    #[test]
    fn compute_register_patch_populates_only_missing_or_blank_fields() {
        let context = RegisterPatchContext {
            title: "claude-reviewer",
            cwd: Some("  /work/repo  "),
            launch_mode: Some("on-demand"),
            cached_secret: Some("sec-123"),
        };

        // Empty tool_input gets every available field populated.
        let empty_input = Map::new();
        let full_patch = compute_register_patch(&empty_input, &context);
        assert_eq!(
            full_patch,
            BTreeMap::from([
                ("mode", Value::String("on-demand".to_owned())),
                ("session_id", Value::String("claude-reviewer".to_owned())),
                ("session_secret", Value::String("sec-123".to_owned())),
                ("vendor", Value::String("claude-code".to_owned())),
                ("workspace", Value::String("/work/repo".to_owned())),
            ])
        );

        // Already-populated fields are preserved (not patched), while blank fields are patched.
        let partial_input = serde_json::json!({
            "session_id": "claude-reviewer",
            "vendor": "claude-code",
            "workspace": "   ",
            "mode": "listen",
            "session_secret": "existing-secret"
        })
        .as_object()
        .unwrap()
        .clone();
        let partial_patch = compute_register_patch(&partial_input, &context);
        assert_eq!(
            partial_patch,
            BTreeMap::from([("workspace", Value::String("/work/repo".to_owned()))])
        );

        // Complete tool_input produces an empty patch.
        let complete_input = serde_json::json!({
            "session_id": "claude-reviewer",
            "vendor": "claude-code",
            "workspace": "/work/repo",
            "mode": "listen",
            "session_secret": "existing-secret"
        })
        .as_object()
        .unwrap()
        .clone();
        assert!(compute_register_patch(&complete_input, &context).is_empty());

        // Blank optional context values and invalid launch modes are omitted.
        let sparse_context = RegisterPatchContext {
            title: "claude-reviewer",
            cwd: Some("   "),
            launch_mode: Some("invalid-mode"),
            cached_secret: Some(""),
        };
        assert_eq!(
            compute_register_patch(&empty_input, &sparse_context),
            BTreeMap::from([
                ("session_id", Value::String("claude-reviewer".to_owned())),
                ("vendor", Value::String("claude-code".to_owned())),
            ])
        );
    }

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
