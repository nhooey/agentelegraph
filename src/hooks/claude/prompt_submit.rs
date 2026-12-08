//! Claude Code `UserPromptSubmit` hook handler.

use std::path::Path;

use serde::Deserialize;

use crate::hooks::timing::{RegisterTimingRecord, parse_register_prompt, record_register_timing};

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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use tempfile::tempdir;

    use super::*;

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
}
