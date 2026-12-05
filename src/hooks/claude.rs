//! Claude Code `PreToolUse` hook enforcing that `register` uses the session's `custom-title`.

use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

use crate::hooks::{HookDecision, HookError, is_register_tool_name, validate_session_name_parity};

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
}
