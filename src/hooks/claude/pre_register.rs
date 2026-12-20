//! Claude Code `PreToolUse` register and `wait` hook handler.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::core::{Harness, RegisterMode};
use crate::hooks::{
    HookDecision, HookError, is_register_tool_name, is_wait_tool_name, merge_missing_metadata,
    normalize_injectable_conversation_id, validate_session_name_parity,
};
use crate::util::xdg::non_empty_trimmed;

use super::ClaudeHookEnv;
use super::secrets::load_cached_secret;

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

/// Evaluates a Claude Code `PreToolUse` JSON payload for `register` or `wait`,
/// enforcing `custom-title` parity while auto-populating missing `session_id`, `vendor`,
/// `workspace`, `mode`, and cached `session_secret` via `updatedInput`.
pub fn evaluate_pre_register_with_env(
    raw_json: &str,
    env: &ClaudeHookEnv,
) -> Result<HookDecision, HookError> {
    let payload: ClaudePreToolUsePayload = serde_json::from_str(raw_json)?;
    let is_register = is_register_tool_name(&payload.tool_name);
    let is_wait = is_wait_tool_name(&payload.tool_name);
    if !is_register && !is_wait {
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

    let base_input = payload
        .tool_input
        .as_object()
        .cloned()
        .unwrap_or_else(Map::new);

    let cached_state = env
        .secrets_dir
        .as_deref()
        .zip(payload.session_id.as_deref())
        .and_then(|(secrets_dir, claude_sid)| load_cached_secret(secrets_dir, claude_sid));

    let claude = Harness::ClaudeCode.adapter();
    let effective_title: String = if let Some(title) = native_title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(req) = requested
            && req != title
        {
            return Ok(validate_session_name_parity(
                Some(req),
                Some(title),
                claude.rename_hint(),
            ));
        }
        title.to_owned()
    } else if is_register || has_registration_metadata(&base_input) {
        return Ok(validate_session_name_parity(
            requested,
            None,
            claude.rename_hint(),
        ));
    } else {
        let Some(cached) = cached_state.as_ref() else {
            return Ok(HookDecision::Allow);
        };
        let Some(cached_sid) = non_empty_trimmed(Some(cached.session_id.as_str())) else {
            return Ok(HookDecision::Allow);
        };
        if let Some(req) = requested
            && req != cached_sid
        {
            return Ok(HookDecision::Allow);
        }
        cached_sid.to_owned()
    };

    let cached_secret = if is_missing_string_field(&base_input, "session_secret") {
        cached_state
            .as_ref()
            .filter(|cached| cached.session_id == effective_title)
            .and_then(|cached| non_empty_trimmed(Some(&cached.session_secret)))
    } else {
        None
    };

    let launch_mode = env.launch_mode.as_deref().or_else(|| {
        cached_state
            .as_ref()
            .filter(|cached| cached.session_id == effective_title)
            .and_then(|cached| cached.mode.as_deref())
    });

    let context = RegisterPatchContext {
        title: effective_title.as_str(),
        cwd: payload.cwd.as_deref(),
        launch_mode,
        cached_secret,
        conversation_id: is_register
            .then_some(payload.session_id.as_deref())
            .flatten(),
        transcript_path: is_register
            .then_some(payload.transcript_path.as_deref())
            .flatten(),
        metadata: if is_register {
            env.mux_metadata.clone()
        } else {
            BTreeMap::new()
        },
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

fn has_registration_metadata(map: &Map<String, Value>) -> bool {
    ["vendor", "workspace"]
        .into_iter()
        .any(|key| !is_missing_string_field(map, key))
}

/// Resolved context inputs used to derive missing fields for a Claude Code `register` call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegisterPatchContext<'a> {
    pub title: &'a str,
    pub cwd: Option<&'a str>,
    pub launch_mode: Option<&'a str>,
    pub cached_secret: Option<&'a str>,
    /// Native Claude Code session UUID mapped to broker `conversation_id`.
    pub conversation_id: Option<&'a str>,
    /// Local Claude Code JSONL transcript path mapped to `metadata.transcript_path`.
    pub transcript_path: Option<&'a str>,
    /// Additional safe local metadata keys (for example `cmux_pane`, `tmux_pane`).
    pub metadata: BTreeMap<String, String>,
}

/// Computes the deterministic set of missing `register` fields to populate via `updatedInput`.
///
/// Returns an empty map when every applicable field is already populated on `tool_input`.
pub fn compute_register_patch(
    tool_input: &Map<String, Value>,
    context: &RegisterPatchContext<'_>,
) -> BTreeMap<&'static str, Value> {
    let conversation_id = normalize_injectable_conversation_id(context.conversation_id);
    let candidates: [(&'static str, Option<&str>); 6] = [
        ("session_id", non_empty_trimmed(Some(context.title))),
        (
            "vendor",
            Some(Harness::ClaudeCode.adapter().canonical_vendor_label()),
        ),
        ("workspace", non_empty_trimmed(context.cwd)),
        (
            "mode",
            context
                .launch_mode
                .and_then(|raw| RegisterMode::parse(raw).ok())
                .map(RegisterMode::as_str),
        ),
        ("session_secret", non_empty_trimmed(context.cached_secret)),
        ("conversation_id", conversation_id.as_deref()),
    ];

    let mut patch: BTreeMap<&'static str, Value> = candidates
        .into_iter()
        .filter(|(key, _)| is_missing_string_field(tool_input, key))
        .filter_map(|(key, value)| value.map(|v| (key, Value::String(v.to_owned()))))
        .collect();

    let mut metadata_candidates = context.metadata.clone();
    if let Some(clean_path) = non_empty_trimmed(context.transcript_path) {
        metadata_candidates
            .entry("transcript_path".to_owned())
            .or_insert_with(|| clean_path.to_owned());
    }
    if let Some(merged_metadata) = merge_missing_metadata(tool_input, &metadata_candidates) {
        patch.insert("metadata", merged_metadata);
    }

    patch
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
        assert_eq!(
            evaluate_payload(&ok_payload).unwrap(),
            HookDecision::AllowWithUpdatedInput(serde_json::json!({
                "session_id": "claude-reviewer",
                "vendor": "claude-code",
                "workspace": "/repo",
                "metadata": {
                    "transcript_path": transcript.path().display().to_string(),
                }
            }))
        );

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
            broker_base_url: None,
            ..ClaudeHookEnv::default()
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
                "conversation_id": "claude-uuid-123",
                "metadata": {
                    "transcript_path": transcript.path().display().to_string(),
                },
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
            ..RegisterPatchContext::default()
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
            ..RegisterPatchContext::default()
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
    fn pre_register_handles_wait_parity_and_field_injection() {
        let mut transcript = NamedTempFile::new().unwrap();
        std::io::Write::write_all(
            &mut transcript,
            b"{\"type\":\"custom-title\",\"customTitle\":\"claude-listener\"}\n",
        )
        .unwrap();
        let state_dir = tempdir().unwrap();
        let env = ClaudeHookEnv {
            launch_mode: Some("listen".to_owned()),
            launch_name: Some("claude-listener".to_owned()),
            secrets_dir: Some(state_dir.path().to_path_buf()),
            broker_base_url: None,
            ..ClaudeHookEnv::default()
        };

        // Cache secret via PostToolUse on an auto-registering wait response.
        let post_wait_payload = serde_json::json!({
            "session_id": "claude-uuid-wait",
            "tool_name": "mcp__agentelegraph__wait",
            "tool_input": {
                "session_id": "claude-listener",
                "vendor": "claude-code",
                "workspace": "/work/repo",
                "mode": "listen",
                "timeout_seconds": -1
            },
            "tool_response": {
                "content": [{
                    "type": "text",
                    "text": serde_json::json!({
                        "messages": [],
                        "timed_out": true,
                        "echo_rendered": false,
                        "session_secret": "sec-wait-777"
                    }).to_string()
                }]
            }
        })
        .to_string();
        assert_eq!(
            evaluate_post_register_with_env(&post_wait_payload, &env),
            None
        );

        // 1. Minimal wait(timeout_seconds: -1) injects session_id, vendor, workspace, mode, session_secret.
        let pre_wait = serde_json::json!({
            "session_id": "claude-uuid-wait",
            "cwd": "/work/repo",
            "tool_name": "mcp__agentelegraph__wait",
            "tool_input": { "timeout_seconds": -1 },
            "transcript_path": transcript.path().display().to_string(),
        })
        .to_string();
        let decision = evaluate_pre_register_with_env(&pre_wait, &env).unwrap();
        assert_eq!(
            decision,
            HookDecision::AllowWithUpdatedInput(serde_json::json!({
                "timeout_seconds": -1,
                "session_id": "claude-listener",
                "vendor": "claude-code",
                "workspace": "/work/repo",
                "mode": "listen",
                "session_secret": "sec-wait-777",
            }))
        );

        // 2. Divergent session_id on wait is denied against transcript title.
        let bad_wait = serde_json::json!({
            "session_id": "claude-uuid-wait",
            "tool_name": "mcp__agentelegraph__wait",
            "tool_input": { "session_id": "wrong-peer", "timeout_seconds": 0 },
            "transcript_path": transcript.path().display().to_string(),
        })
        .to_string();
        assert!(matches!(
            evaluate_pre_register_with_env(&bad_wait, &env).unwrap(),
            HookDecision::Deny { .. }
        ));

        // 3. Auto-registering wait without a native transcript title is denied.
        let untitled_auto_wait = serde_json::json!({
            "session_id": "claude-uuid-new",
            "tool_name": "mcp__agentelegraph__wait",
            "tool_input": {
                "session_id": "claude-new",
                "vendor": "claude-code",
                "workspace": "/work/repo",
                "timeout_seconds": -1
            }
        })
        .to_string();
        assert!(matches!(
            evaluate_pre_register_with_env(&untitled_auto_wait, &env).unwrap(),
            HookDecision::Deny { .. }
        ));

        // 4. Plain wait without transcript_path injects cached secret when session matches
        //    and allows without leaking when targeting another session.
        let no_transcript_cached = serde_json::json!({
            "session_id": "claude-uuid-wait",
            "cwd": "/work/repo",
            "tool_name": "mcp__agentelegraph__wait",
            "tool_input": { "timeout_seconds": 0 }
        })
        .to_string();
        assert_eq!(
            evaluate_pre_register_with_env(&no_transcript_cached, &env).unwrap(),
            HookDecision::AllowWithUpdatedInput(serde_json::json!({
                "timeout_seconds": 0,
                "session_id": "claude-listener",
                "vendor": "claude-code",
                "workspace": "/work/repo",
                "mode": "listen",
                "session_secret": "sec-wait-777",
            }))
        );

        let no_transcript_other = serde_json::json!({
            "session_id": "claude-uuid-wait",
            "tool_name": "mcp__agentelegraph__wait",
            "tool_input": { "session_id": "other-peer", "timeout_seconds": 0 }
        })
        .to_string();
        assert_eq!(
            evaluate_pre_register_with_env(&no_transcript_other, &env).unwrap(),
            HookDecision::Allow
        );
    }

    #[test]
    fn compute_register_patch_injects_conversation_id_and_merges_safe_metadata_without_clobbering()
    {
        let context = RegisterPatchContext {
            title: "claude-reviewer",
            cwd: Some("/work/repo"),
            launch_mode: Some("listen"),
            cached_secret: Some("sec-123"),
            conversation_id: Some("  claude-uuid-42  "),
            transcript_path: Some("  /tmp/claude/uuid-42.jsonl  "),
            metadata: BTreeMap::from([
                ("cmux_pane".to_owned(), "surface:9".to_owned()),
                // Secret-like keys must never be copied into session metadata.
                ("session_secret".to_owned(), "sec-123".to_owned()),
                (
                    "ANTIGRAVITY_CSRF_TOKEN".to_owned(),
                    "csrf-secret".to_owned(),
                ),
            ]),
        };

        // 1. Missing conversation_id and partial caller metadata merge cleanly.
        let partial_meta = serde_json::json!({
            "session_id": "claude-reviewer",
            "vendor": "claude-code",
            "workspace": "/work/repo",
            "mode": "listen",
            "session_secret": "sec-123",
            "metadata": {
                "role": "reviewer"
            }
        })
        .as_object()
        .unwrap()
        .clone();
        assert_eq!(
            compute_register_patch(&partial_meta, &context),
            BTreeMap::from([
                (
                    "conversation_id",
                    Value::String("claude-uuid-42".to_owned())
                ),
                (
                    "metadata",
                    serde_json::json!({
                        "role": "reviewer",
                        "cmux_pane": "surface:9",
                        "transcript_path": "/tmp/claude/uuid-42.jsonl"
                    })
                ),
            ])
        );

        // 2. Explicit non-empty conversation_id and metadata keys are preserved verbatim.
        let explicit_all = serde_json::json!({
            "session_id": "claude-reviewer",
            "vendor": "claude-code",
            "workspace": "/work/repo",
            "mode": "listen",
            "session_secret": "sec-123",
            "conversation_id": "explicit-conv-id",
            "metadata": {
                "cmux_pane": "surface:explicit",
                "transcript_path": "/explicit/transcript.jsonl"
            }
        })
        .as_object()
        .unwrap()
        .clone();
        assert!(compute_register_patch(&explicit_all, &context).is_empty());

        // 3. Blank conversation_id and transcript_path degrade gracefully without injecting empty fields.
        let blank_context = RegisterPatchContext {
            title: "claude-reviewer",
            cwd: Some("/work/repo"),
            launch_mode: None,
            cached_secret: None,
            conversation_id: Some("   "),
            transcript_path: Some("   "),
            metadata: BTreeMap::from([("session_secret".to_owned(), "sec-hidden".to_owned())]),
        };
        let minimal_input = serde_json::json!({
            "session_id": "claude-reviewer",
            "vendor": "claude-code",
            "workspace": "/work/repo"
        })
        .as_object()
        .unwrap()
        .clone();
        assert!(compute_register_patch(&minimal_input, &blank_context).is_empty());
    }
}
