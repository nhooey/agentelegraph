//! Claude Code `PreToolUse` register hook handler.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::hooks::{HookDecision, HookError, is_register_tool_name, validate_session_name_parity};
use crate::util::xdg::non_empty_trimmed;

use super::secrets::load_cached_secret;
use super::{ClaudeHookEnv, normalize_register_mode};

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

pub(super) fn read_transcript_title(path: &Path) -> Result<Option<String>, std::io::Error> {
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
    use tempfile::{NamedTempFile, tempdir};

    use super::super::post_register::evaluate_post_register_with_env;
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
}
