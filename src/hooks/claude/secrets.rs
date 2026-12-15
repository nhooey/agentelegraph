//! Per-session secret cache lookup and owner-only persistence for Claude Code hooks.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::util::xdg::app_state_dir;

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
