//! Local per-conversation state cache persistence for Antigravity hooks.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::util::xdg::{app_state_dir, non_empty_trimmed, sanitize_filename_component};

static STATE_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Resolves `$XDG_STATE_HOME/agentelegraph/antigravity`
/// (falling back to `$HOME/.local/state/agentelegraph/antigravity`).
pub fn default_state_dir() -> Option<PathBuf> {
    app_state_dir().map(|dir| dir.join("antigravity"))
}

/// Per-conversation local state persisted under
/// `$XDG_STATE_HOME/agentelegraph/antigravity/<conversation_id>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AntigravityConversationState {
    pub conversation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_secret: Option<String>,
    pub updated_at_ms: i64,
}

/// Partial update merged into an existing [`AntigravityConversationState`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConversationStateUpdate<'a> {
    pub title: Option<&'a str>,
    pub session_id: Option<&'a str>,
    pub session_secret: Option<&'a str>,
}

/// Resolves the sanitized per-conversation state file path under `state_dir`.
pub fn conversation_state_path(state_dir: &Path, conversation_id: &str) -> Option<PathBuf> {
    sanitize_filename_component(conversation_id).map(|stem| state_dir.join(format!("{stem}.json")))
}

/// Pure read-modify-write merge of a partial [`ConversationStateUpdate`] into an
/// optional existing [`AntigravityConversationState`].
pub fn merge_conversation_state(
    existing: Option<AntigravityConversationState>,
    conversation_id: &str,
    update: ConversationStateUpdate<'_>,
    now_ms: i64,
) -> Option<AntigravityConversationState> {
    let conv_id = non_empty_trimmed(Some(conversation_id))?;
    let title = non_empty_trimmed(update.title)
        .map(ToOwned::to_owned)
        .or_else(|| existing.as_ref().and_then(|s| s.title.clone()));
    let session_id = non_empty_trimmed(update.session_id)
        .map(ToOwned::to_owned)
        .or_else(|| existing.as_ref().and_then(|s| s.session_id.clone()));
    let session_secret = non_empty_trimmed(update.session_secret)
        .map(ToOwned::to_owned)
        .or_else(|| existing.as_ref().and_then(|s| s.session_secret.clone()));

    Some(AntigravityConversationState {
        conversation_id: conv_id.to_owned(),
        title,
        session_id,
        session_secret,
        updated_at_ms: now_ms,
    })
}

/// Loads the cached [`AntigravityConversationState`] for `conversation_id`, if present and valid.
pub fn load_conversation_state(
    state_dir: &Path,
    conversation_id: &str,
) -> Option<AntigravityConversationState> {
    let path = conversation_state_path(state_dir, conversation_id)?;
    let contents = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<AntigravityConversationState>(&contents).ok()
}

/// Atomically merges `update` into `$XDG_STATE_HOME/agentelegraph/antigravity/<conversation_id>.json`
/// with owner-only (`0o600`) file permissions inside a `0o700` directory.
pub fn update_conversation_state(
    state_dir: &Path,
    conversation_id: &str,
    update: ConversationStateUpdate<'_>,
    now_ms: i64,
) -> Result<Option<AntigravityConversationState>, std::io::Error> {
    let Some(path) = conversation_state_path(state_dir, conversation_id) else {
        return Ok(None);
    };
    let existing = load_conversation_state(state_dir, conversation_id);
    let Some(merged) = merge_conversation_state(existing, conversation_id, update, now_ms) else {
        return Ok(None);
    };
    std::fs::create_dir_all(state_dir)?;
    restrict_dir_permissions(state_dir)?;
    let payload = serde_json::to_string_pretty(&merged)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    write_owner_only_atomic(state_dir, &path, payload.as_bytes())?;
    Ok(Some(merged))
}

/// Persists a resolved conversation `title` into the per-conversation state cache while
/// preserving any cached `session_id` and `session_secret`.
pub fn record_conversation_title(
    state_dir: &Path,
    conversation_id: &str,
    title: &str,
    now_ms: i64,
) -> Result<Option<AntigravityConversationState>, std::io::Error> {
    let Some(clean_title) = non_empty_trimmed(Some(title)) else {
        return Ok(None);
    };
    update_conversation_state(
        state_dir,
        conversation_id,
        ConversationStateUpdate {
            title: Some(clean_title),
            session_id: None,
            session_secret: None,
        },
        now_ms,
    )
}

/// Persists `session_id` and `session_secret` from a `register` response into the
/// per-conversation state cache while preserving any cached `title`.
pub fn record_registration_credentials(
    state_dir: &Path,
    conversation_id: &str,
    session_id: &str,
    session_secret: &str,
    now_ms: i64,
) -> Result<Option<AntigravityConversationState>, std::io::Error> {
    let (Some(clean_sid), Some(clean_secret)) = (
        non_empty_trimmed(Some(session_id)),
        non_empty_trimmed(Some(session_secret)),
    ) else {
        return Ok(None);
    };
    update_conversation_state(
        state_dir,
        conversation_id,
        ConversationStateUpdate {
            title: None,
            session_id: Some(clean_sid),
            session_secret: Some(clean_secret),
        },
        now_ms,
    )
}

#[cfg(unix)]
fn restrict_dir_permissions(dir: &Path) -> Result<(), std::io::Error> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn restrict_dir_permissions(_dir: &Path) -> Result<(), std::io::Error> {
    Ok(())
}

#[cfg(unix)]
fn write_owner_only_atomic(
    state_dir: &Path,
    final_path: &Path,
    bytes: &[u8],
) -> Result<(), std::io::Error> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let stem = final_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("state");
    let seq = STATE_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = state_dir.join(format!(".{stem}.{}.{seq}.tmp", std::process::id()));

    let write_res = (|| -> Result<(), std::io::Error> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o600))?;
        std::fs::rename(&tmp_path, final_path)?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    write_res
}

#[cfg(not(unix))]
fn write_owner_only_atomic(
    state_dir: &Path,
    final_path: &Path,
    bytes: &[u8],
) -> Result<(), std::io::Error> {
    let stem = final_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("state");
    let seq = STATE_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = state_dir.join(format!(".{stem}.{}.{seq}.tmp", std::process::id()));
    let write_res =
        std::fs::write(&tmp_path, bytes).and_then(|()| std::fs::rename(&tmp_path, final_path));
    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    write_res
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn conversation_state_atomic_write_permissions_and_merge() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("antigravity");

        // 1. Initial title write creates 0o700 dir and 0o600 file atomically.
        let first = record_conversation_title(&state_dir, "conv-abc-123", "agy-main", 1_000)
            .unwrap()
            .unwrap();
        assert_eq!(
            first,
            AntigravityConversationState {
                conversation_id: "conv-abc-123".to_owned(),
                title: Some("agy-main".to_owned()),
                session_id: None,
                session_secret: None,
                updated_at_ms: 1_000,
            }
        );

        // 2. Credential update preserves cached title.
        let second = record_registration_credentials(
            &state_dir,
            "conv-abc-123",
            "agy-main",
            "sec-top-secret",
            2_000,
        )
        .unwrap()
        .unwrap();
        assert_eq!(second.title.as_deref(), Some("agy-main"));
        assert_eq!(second.session_id.as_deref(), Some("agy-main"));
        assert_eq!(second.session_secret.as_deref(), Some("sec-top-secret"));
        assert_eq!(second.updated_at_ms, 2_000);

        // 3. Subsequent title rename preserves cached session_id and session_secret.
        let third = record_conversation_title(&state_dir, "conv-abc-123", "agy-renamed", 3_000)
            .unwrap()
            .unwrap();
        assert_eq!(third.title.as_deref(), Some("agy-renamed"));
        assert_eq!(third.session_id.as_deref(), Some("agy-main"));
        assert_eq!(third.session_secret.as_deref(), Some("sec-top-secret"));
        assert_eq!(third.updated_at_ms, 3_000);

        // No temporary files remain after atomic rename.
        let entries: Vec<String> = std::fs::read_dir(&state_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["conv-abc-123.json".to_owned()]);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = std::fs::metadata(&state_dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
            let file_mode = std::fs::metadata(state_dir.join("conv-abc-123.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(file_mode, 0o600);
        }

        // Unsafe characters in conversation_id are sanitized into a single filename inside state_dir.
        let sanitized_path = conversation_state_path(&state_dir, "../conv/1:2").unwrap();
        assert_eq!(sanitized_path.parent(), Some(state_dir.as_path()));
        assert_eq!(
            sanitized_path.file_name().and_then(|n| n.to_str()),
            Some("___conv_1_2.json")
        );
    }
}
