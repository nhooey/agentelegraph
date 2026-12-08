//! Antigravity `PreInvocation` prompt-submit hook handler.

use std::path::Path;

use serde::Deserialize;

use crate::hooks::timing::{RegisterTimingRecord, parse_register_prompt, record_register_timing};

#[derive(Debug, Deserialize)]
struct AntigravityPreInvocationPayload {
    #[serde(default, rename = "conversationId")]
    conversation_id: Option<String>,
    #[serde(default, rename = "lastUserInput")]
    last_user_input: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default, rename = "workspacePaths")]
    workspace_paths: Vec<String>,
}

/// Handles an Antigravity `PreInvocation` hook payload, recording a start timestamp
/// when `lastUserInput` is a `/agentelegraph register` invocation.
///
/// Deduplicates by `conversationId` so subsequent `PreInvocation` steps within the same
/// turn preserve the original prompt-submit timestamp. Never blocks or fails.
pub fn handle_prompt_submit_with_dir(
    raw_json: &str,
    timing_dir: Option<&Path>,
    now_ms: i64,
) -> bool {
    let Some(dir) = timing_dir else {
        return false;
    };
    let Ok(payload) = serde_json::from_str::<AntigravityPreInvocationPayload>(raw_json) else {
        return false;
    };
    let Some(prompt) = payload
        .last_user_input
        .as_deref()
        .or(payload.prompt.as_deref())
    else {
        return false;
    };
    let Some(matched) = parse_register_prompt(prompt) else {
        return false;
    };
    let workspace = payload
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            payload
                .workspace_paths
                .iter()
                .map(String::as_str)
                .map(str::trim)
                .find(|s| !s.is_empty())
        });
    let Some(workspace) = workspace else {
        return false;
    };
    let record = RegisterTimingRecord {
        started_at_ms: now_ms,
        workspace: workspace.to_owned(),
        session_id: matched.session_id,
        conversation_id: payload.conversation_id,
    };
    record_register_timing(dir, &record, true).unwrap_or(false)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn antigravity_pre_invocation_records_once_per_conversation_and_ignores_other_prompts() {
        let dir = tempfile::tempdir().unwrap();

        let first_step = json!({
            "conversationId": "conv-99",
            "cwd": "/work/agentelegraph",
            "workspacePaths": ["/work/agentelegraph"],
            "lastUserInput": "/agentelegraph register as \"agentelegraph\"",
            "hookEventName": "PreInvocation",
            "invocationNum": 1
        })
        .to_string();
        assert!(handle_prompt_submit_with_dir(
            &first_step,
            Some(dir.path()),
            20_000
        ));

        // Second model step in the same turn must not reset the start timestamp.
        let second_step = json!({
            "conversationId": "conv-99",
            "cwd": "/work/agentelegraph",
            "lastUserInput": "/agentelegraph register as \"agentelegraph\"",
            "hookEventName": "PreInvocation",
            "invocationNum": 2
        })
        .to_string();
        assert!(!handle_prompt_submit_with_dir(
            &second_step,
            Some(dir.path()),
            22_500
        ));

        // Non-matching prompt is ignored cleanly.
        let other = json!({
            "conversationId": "conv-100",
            "workspacePaths": ["/work/agentelegraph"],
            "lastUserInput": "explain the broker architecture",
            "hookEventName": "PreInvocation"
        })
        .to_string();
        assert!(!handle_prompt_submit_with_dir(
            &other,
            Some(dir.path()),
            23_000
        ));
        assert!(!handle_prompt_submit_with_dir(
            "bad json",
            Some(dir.path()),
            23_500
        ));

        let elapsed = crate::hooks::timing::consume_register_timing(
            dir.path(),
            "/work/agentelegraph",
            "agentelegraph",
            24_200,
        );
        assert_eq!(elapsed, Some(4_200));
    }
}
