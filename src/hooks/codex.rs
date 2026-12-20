//! Codex session-name verification and rollout/conversation identity helpers reading `$CODEX_HOME/sessions/`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

use crate::core::Harness;
use crate::core::env::{ENV_CODEX_HOME, ENV_CODEX_THREAD_ID};
use crate::hooks::{
    HookDecision, normalize_injectable_conversation_id, sanitize_safe_metadata,
    validate_session_name_parity,
};
use crate::util::xdg::non_empty_trimmed;

const MAX_ROLLOUT_SCAN_DEPTH: usize = 4;
const MAX_ROLLOUT_CONTENT_FALLBACK_FILES: usize = 128;

/// Resolved local Codex conversation identity and optional rollout file path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodexSessionIdentity {
    pub conversation_id: Option<String>,
    pub rollout_path: Option<PathBuf>,
}

impl CodexSessionIdentity {
    /// Returns safe session `metadata` containing `rollout_path` when resolved locally.
    #[must_use]
    pub fn to_metadata(&self) -> BTreeMap<String, String> {
        let Some(path) = self.rollout_path.as_deref() else {
            return BTreeMap::new();
        };
        let raw = BTreeMap::from([(
            "rollout_path".to_owned(),
            path.to_string_lossy().into_owned(),
        )]);
        sanitize_safe_metadata(&raw)
    }
}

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

fn extract_id_from_value<'a>(entry: &'a Value, keys: &[&str]) -> Option<&'a str> {
    let payload = entry.get("payload");
    keys.iter().find_map(|&key| {
        payload
            .and_then(|p| p.get(key))
            .or_else(|| entry.get(key))
            .and_then(Value::as_str)
            .and_then(|s| non_empty_trimmed(Some(s)))
    })
}

/// Extracts the Codex conversation/session ID from a Codex rollout JSONL payload.
///
/// Prefers `session_meta` records (`payload.id`, `payload.thread_id`, `payload.session_id`,
/// or top-level `thread_id`/`session_id`/`id`) and falls back to explicit `thread_id` or
/// `session_id` fields on other records. Returns `None` when absent, blank, or invalid.
#[must_use]
pub fn extract_codex_conversation_id(jsonl: &str) -> Option<String> {
    let mut fallback: Option<String> = None;
    for entry in jsonl
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
    {
        let is_session_meta = entry.get("type").and_then(Value::as_str) == Some("session_meta");
        if is_session_meta {
            let raw = extract_id_from_value(&entry, &["thread_id", "session_id", "id"]);
            if let Some(valid) = normalize_injectable_conversation_id(raw) {
                return Some(valid);
            }
        } else if fallback.is_none() {
            let raw = extract_id_from_value(&entry, &["thread_id", "session_id"]);
            fallback = normalize_injectable_conversation_id(raw);
        }
    }
    fallback
}

/// Resolves the Codex sessions directory (`$CODEX_HOME/sessions`, falling back to
/// `$HOME/.codex/sessions`) using an injectable environment lookup.
#[must_use]
pub fn resolve_codex_sessions_dir_with<F>(lookup: F) -> Option<PathBuf>
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(codex_home) = lookup(ENV_CODEX_HOME)
        .as_deref()
        .and_then(|v| non_empty_trimmed(Some(v)))
    {
        return Some(PathBuf::from(codex_home).join("sessions"));
    }
    lookup("HOME")
        .as_deref()
        .and_then(|v| non_empty_trimmed(Some(v)))
        .map(|home| PathBuf::from(home).join(".codex").join("sessions"))
}

/// Reads `rollout_path` and extracts its [`CodexSessionIdentity`], returning `None` if the
/// file cannot be read.
#[must_use]
pub fn extract_codex_rollout_identity(rollout_path: &Path) -> Option<CodexSessionIdentity> {
    let text = std::fs::read_to_string(rollout_path).ok()?;
    let conversation_id = extract_codex_conversation_id(&text);
    Some(CodexSessionIdentity {
        conversation_id,
        rollout_path: Some(rollout_path.to_path_buf()),
    })
}

fn collect_rollout_jsonl_files(dir: &Path, depth: usize, out: &mut Vec<(SystemTime, PathBuf)>) {
    if depth > MAX_ROLLOUT_SCAN_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        if file_type.is_dir() {
            collect_rollout_jsonl_files(&path, depth + 1, out);
        } else if file_type.is_file()
            && path.extension().and_then(|ext| ext.to_str()) == Some("jsonl")
        {
            let mtime = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            out.push((mtime, path));
        }
    }
}

/// Locates the local rollout `.jsonl` file under `sessions_dir` matching `thread_id`.
///
/// Checks filenames containing `thread_id` first (newest mtime wins, tie-breaking by path),
/// then falls back to scanning the newest rollout files' `session_meta` IDs when needed.
#[must_use]
pub fn find_rollout_file_for_thread(sessions_dir: &Path, thread_id: &str) -> Option<PathBuf> {
    let clean_thread = normalize_injectable_conversation_id(Some(thread_id))?;
    if !sessions_dir.is_dir() {
        return None;
    }

    let mut files = Vec::new();
    collect_rollout_jsonl_files(sessions_dir, 0, &mut files);
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

    if let Some((_, matched)) = files.iter().find(|(_, path)| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.contains(clean_thread.as_str()))
    }) {
        return Some(matched.clone());
    }

    files
        .into_iter()
        .take(MAX_ROLLOUT_CONTENT_FALLBACK_FILES)
        .find_map(|(_, path)| {
            let text = std::fs::read_to_string(&path).ok()?;
            (extract_codex_conversation_id(&text).as_deref() == Some(clean_thread.as_str()))
                .then_some(path)
        })
}

/// Resolves Codex `conversation_id` (`CODEX_THREAD_ID` or local rollout session ID) and
/// optional `rollout_path` from `$CODEX_HOME/sessions/`, degrading gracefully to `None`
/// when neither `CODEX_THREAD_ID` nor a readable `explicit_rollout_path` is available.
#[must_use]
pub fn resolve_codex_identity_with<F>(
    lookup: F,
    explicit_rollout_path: Option<&Path>,
) -> Option<CodexSessionIdentity>
where
    F: Fn(&str) -> Option<String>,
{
    let env_thread_id = lookup(ENV_CODEX_THREAD_ID)
        .as_deref()
        .and_then(|v| normalize_injectable_conversation_id(Some(v)));

    if let Some(rollout_path) = explicit_rollout_path {
        let from_file = extract_codex_rollout_identity(rollout_path);
        let conversation_id =
            env_thread_id.or_else(|| from_file.as_ref().and_then(|id| id.conversation_id.clone()));
        let resolved_path = from_file.and_then(|id| id.rollout_path);
        if conversation_id.is_some() || resolved_path.is_some() {
            return Some(CodexSessionIdentity {
                conversation_id,
                rollout_path: resolved_path,
            });
        }
        return None;
    }

    let thread_id = env_thread_id?;
    let rollout_path = resolve_codex_sessions_dir_with(&lookup)
        .and_then(|dir| find_rollout_file_for_thread(&dir, &thread_id));
    Some(CodexSessionIdentity {
        conversation_id: Some(thread_id),
        rollout_path,
    })
}

/// Resolves Codex conversation identity from the current process environment.
#[must_use]
pub fn resolve_codex_identity_from_env() -> Option<CodexSessionIdentity> {
    resolve_codex_identity_with(|key| std::env::var(key).ok(), None)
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
    use tempfile::{NamedTempFile, tempdir};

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

    #[test]
    fn extracts_codex_conversation_id_from_session_meta_and_fallback_records() {
        let session_meta = concat!(
            "{\"type\":\"event\",\"id\":\"msg-1\"}\n",
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"019a-codex-uuid\",\"cwd\":\"/work/repo\"}}\n"
        );
        assert_eq!(
            extract_codex_conversation_id(session_meta).as_deref(),
            Some("019a-codex-uuid")
        );

        let thread_fallback = "{\"type\":\"turn\",\"payload\":{\"thread_id\":\"  thr-42  \"}}\n";
        assert_eq!(
            extract_codex_conversation_id(thread_fallback).as_deref(),
            Some("thr-42")
        );

        // Blank, control-character, or message-only IDs degrade to None.
        let invalid = concat!(
            "{\"type\":\"event\",\"id\":\"msg-only\"}\n",
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"bad\\nnewline\"}}\n"
        );
        assert_eq!(extract_codex_conversation_id(invalid), None);
        assert_eq!(extract_codex_conversation_id(""), None);
    }

    #[test]
    fn resolves_codex_identity_from_thread_env_rollout_tree_and_degrades_when_absent() {
        let codex_home = tempdir().unwrap();
        let nested_dir = codex_home.path().join("sessions/2026/12/20");
        std::fs::create_dir_all(&nested_dir).unwrap();

        let thread_id = "019a7777-8888-7999-aaaa-bbbbbbbbbbbb";
        let rollout_by_name =
            nested_dir.join(format!("rollout-2026-12-20T10-00-00-{thread_id}.jsonl"));
        crate::util::fs::write_atomic(
            &rollout_by_name,
            format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{thread_id}\"}}}}\n")
                .as_bytes(),
        )
        .unwrap();

        // 1. CODEX_THREAD_ID resolves both conversation_id and matching rollout_path.
        let env_map = BTreeMap::from([
            (ENV_CODEX_THREAD_ID, format!("  {thread_id}  ")),
            (
                ENV_CODEX_HOME,
                codex_home.path().to_string_lossy().into_owned(),
            ),
        ]);
        let resolved = resolve_codex_identity_with(|k| env_map.get(k).cloned(), None).unwrap();
        assert_eq!(resolved.conversation_id.as_deref(), Some(thread_id));
        assert_eq!(
            resolved.rollout_path.as_deref(),
            Some(rollout_by_name.as_path())
        );
        assert_eq!(
            resolved.to_metadata(),
            BTreeMap::from([(
                "rollout_path".to_owned(),
                rollout_by_name.to_string_lossy().into_owned(),
            )])
        );

        // 2. Falls back to content scan when filename does not contain thread_id.
        let content_thread = "thr-content-only";
        let unnamed_rollout = nested_dir.join("rollout-custom.jsonl");
        crate::util::fs::write_atomic(
            &unnamed_rollout,
            format!(
                "{{\"type\":\"session_meta\",\"payload\":{{\"thread_id\":\"{content_thread}\"}}}}\n"
            )
            .as_bytes(),
        )
        .unwrap();
        let env_content = BTreeMap::from([
            (ENV_CODEX_THREAD_ID, content_thread.to_owned()),
            (
                ENV_CODEX_HOME,
                codex_home.path().to_string_lossy().into_owned(),
            ),
        ]);
        let from_content =
            resolve_codex_identity_with(|k| env_content.get(k).cloned(), None).unwrap();
        assert_eq!(
            from_content.conversation_id.as_deref(),
            Some(content_thread)
        );
        assert_eq!(
            from_content.rollout_path.as_deref(),
            Some(unnamed_rollout.as_path())
        );

        // 3. Explicit rollout path resolves session ID even without CODEX_THREAD_ID.
        let explicit = resolve_codex_identity_with(|_| None, Some(&rollout_by_name)).unwrap();
        assert_eq!(explicit.conversation_id.as_deref(), Some(thread_id));
        assert_eq!(
            explicit.rollout_path.as_deref(),
            Some(rollout_by_name.as_path())
        );

        // 4. CODEX_THREAD_ID without a matching rollout file still returns conversation_id and empty metadata.
        let env_only = BTreeMap::from([(ENV_CODEX_THREAD_ID, "thr-no-file".to_owned())]);
        let no_file = resolve_codex_identity_with(|k| env_only.get(k).cloned(), None).unwrap();
        assert_eq!(no_file.conversation_id.as_deref(), Some("thr-no-file"));
        assert_eq!(no_file.rollout_path, None);
        assert!(no_file.to_metadata().is_empty());

        // 5. Absent/blank env and no explicit rollout degrades gracefully to None.
        assert_eq!(resolve_codex_identity_with(|_| None, None), None);
        let blank_env = BTreeMap::from([(ENV_CODEX_THREAD_ID, "   ".to_owned())]);
        assert_eq!(
            resolve_codex_identity_with(|k| blank_env.get(k).cloned(), None),
            None
        );
    }
}
