//! Codex session-name verification helper reading `$CODEX_HOME/sessions/`.

use std::path::Path;

use serde_json::Value;

use crate::core::Harness;
use crate::hooks::{HookDecision, validate_session_name_parity};

/// Extracts the latest session title from a Codex rollout JSONL file.
pub fn extract_codex_session_title(jsonl: &str) -> Option<String> {
    jsonl
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|entry| {
            let direct = entry
                .get("title")
                .or_else(|| entry.get("thread_name"))
                .and_then(Value::as_str);
            let nested = entry
                .get("payload")
                .and_then(|p| p.get("title").or_else(|| p.get("thread_name")))
                .and_then(Value::as_str);
            direct
                .or(nested)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        })
        .next_back()
}

/// Checks whether `requested_session_id` matches the title recorded in `rollout_path`.
pub fn check_rollout_file(rollout_path: &Path, requested_session_id: &str) -> HookDecision {
    let text = match std::fs::read_to_string(rollout_path) {
        Ok(text) => text,
        Err(err) => {
            return HookDecision::Deny {
                reason: format!(
                    "failed to read Codex rollout file \"{}\": {err}",
                    rollout_path.display()
                ),
            };
        }
    };
    let native_title = extract_codex_session_title(&text);
    validate_session_name_parity(
        Some(requested_session_id),
        native_title.as_deref(),
        Harness::Codex.adapter().rename_hint(),
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use tempfile::NamedTempFile;

    use super::*;

    #[test]
    fn verifies_codex_rollout_title() {
        let mut rollout = NamedTempFile::new().unwrap();
        std::io::Write::write_all(
            &mut rollout,
            b"{\"type\":\"session_meta\",\"payload\":{\"title\":\"codex-worker\"}}\n",
        )
        .unwrap();

        assert_eq!(
            check_rollout_file(rollout.path(), "codex-worker"),
            HookDecision::Allow
        );
        assert!(matches!(
            check_rollout_file(rollout.path(), "wrong"),
            HookDecision::Deny { .. }
        ));
    }

    #[test]
    fn check_rollout_file_surfaces_unreadable_path() {
        let missing = Path::new("/nonexistent/agentelegraph-missing-rollout.jsonl");
        match check_rollout_file(missing, "codex-worker") {
            HookDecision::Deny { reason } => {
                assert!(
                    reason.contains("/nonexistent/agentelegraph-missing-rollout.jsonl"),
                    "got: {reason}"
                );
                assert!(
                    !reason.contains("no native session name is set"),
                    "should not mislead with missing title message, got: {reason}"
                );
            }
            HookDecision::Allow | HookDecision::AllowWithUpdatedInput(_) => {
                panic!("expected deny for unreadable rollout path")
            }
        }
    }
}
