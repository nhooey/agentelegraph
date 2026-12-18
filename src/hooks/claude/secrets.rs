//! Per-session secret cache lookup and owner-only persistence for Claude Code hooks.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::util::fs::{ensure_owner_only_dir, write_owner_only_atomic};
use crate::util::xdg::{app_state_dir, sanitize_filename_component};

/// Resolves `$XDG_STATE_HOME/agentelegraph/secrets` (falling back to `~/.local/state/agentelegraph/secrets`).
pub fn default_secrets_dir() -> Option<PathBuf> {
    app_state_dir().map(|dir| dir.join("secrets"))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedSessionState {
    pub session_id: String,
    pub session_secret: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

fn secret_cache_path(secrets_dir: &Path, claude_session_id: &str) -> Option<PathBuf> {
    sanitize_filename_component(claude_session_id)
        .map(|stem| secrets_dir.join(format!("{stem}.json")))
}

pub fn load_cached_secret(
    secrets_dir: &Path,
    claude_session_id: &str,
) -> Option<CachedSessionState> {
    let path = secret_cache_path(secrets_dir, claude_session_id)?;
    let contents = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<CachedSessionState>(&contents).ok()
}

/// Scans `secrets_dir` for the most recently modified cached Claude session entry matching
/// `session_id` with a non-empty `session_secret`.
pub fn find_cached_secret_by_session_id(
    secrets_dir: &Path,
    session_id: &str,
) -> Option<CachedSessionState> {
    let target = session_id.trim();
    if target.is_empty() {
        return None;
    }
    let entries = std::fs::read_dir(secrets_dir).ok()?;
    let mut best: Option<(std::time::SystemTime, CachedSessionState)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Ok(contents) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(state) = serde_json::from_str::<CachedSessionState>(&contents) else {
            continue;
        };
        if state.session_id.trim() != target || state.session_secret.trim().is_empty() {
            continue;
        }
        let mtime = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        if best
            .as_ref()
            .is_none_or(|(best_mtime, _)| mtime >= *best_mtime)
        {
            best = Some((mtime, state));
        }
    }
    best.map(|(_, state)| state)
}

pub(super) fn save_cached_secret(
    secrets_dir: &Path,
    claude_session_id: &str,
    state: &CachedSessionState,
) -> Result<(), std::io::Error> {
    let Some(path) = secret_cache_path(secrets_dir, claude_session_id) else {
        return Ok(());
    };
    ensure_owner_only_dir(secrets_dir)?;
    let payload = serde_json::to_string_pretty(state)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    write_owner_only_atomic(&path, payload.as_bytes())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn save_cached_secret_writes_owner_only_atomically_and_sanitizes_ids() {
        let dir = tempfile::tempdir().unwrap();
        let secrets_dir = dir.path().join("secrets");

        let first = CachedSessionState {
            session_id: "claude-main".to_owned(),
            session_secret: "secret-1".to_owned(),
            mode: Some("listen".to_owned()),
        };
        save_cached_secret(&secrets_dir, "../session/abc:1", &first).unwrap();
        assert_eq!(
            load_cached_secret(&secrets_dir, "../session/abc:1"),
            Some(first)
        );

        let updated = CachedSessionState {
            session_id: "claude-main".to_owned(),
            session_secret: "secret-2".to_owned(),
            mode: Some("on-demand".to_owned()),
        };
        save_cached_secret(&secrets_dir, "../session/abc:1", &updated).unwrap();
        assert_eq!(
            load_cached_secret(&secrets_dir, "../session/abc:1"),
            Some(updated)
        );

        // Blank or all-separator session IDs are ignored safely without writing.
        save_cached_secret(
            &secrets_dir,
            "///",
            &CachedSessionState {
                session_id: "ignored".to_owned(),
                session_secret: "ignored".to_owned(),
                mode: None,
            },
        )
        .unwrap();

        let entries: Vec<String> = std::fs::read_dir(&secrets_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["___session_abc_1.json".to_owned()]);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = std::fs::metadata(&secrets_dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
            let file_mode = std::fs::metadata(secrets_dir.join("___session_abc_1.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(file_mode, 0o600);
        }
    }
}
