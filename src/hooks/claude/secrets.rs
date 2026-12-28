//! Per-session secret cache lookup and owner-only persistence for Claude Code hooks,
//! backed by [`crate::hooks::state_store`].

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::Harness;
#[cfg(test)]
use crate::hooks::state_store::{CredentialUpdate, now_unix_ms, save_credential_in_dir};
use crate::hooks::state_store::{
    SessionCredentialRecord, default_harness_state_dir, find_credential_in_dir_by_session_id,
    load_credential_in_dir,
};

/// Resolves `$XDG_STATE_HOME/agentelegraph/secrets` (falling back to `~/.local/state/agentelegraph/secrets`).
pub fn default_secrets_dir() -> Option<PathBuf> {
    default_harness_state_dir(Harness::ClaudeCode)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedSessionState {
    pub session_id: String,
    pub session_secret: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

fn record_to_cached_state(record: SessionCredentialRecord) -> Option<CachedSessionState> {
    Some(CachedSessionState {
        session_id: record.session_id?,
        session_secret: record.session_secret?,
        mode: record.mode,
    })
}

pub fn load_cached_secret(
    secrets_dir: &Path,
    claude_session_id: &str,
) -> Option<CachedSessionState> {
    load_credential_in_dir(secrets_dir, claude_session_id).and_then(record_to_cached_state)
}

/// Scans `secrets_dir` for the most recently updated cached Claude session entry matching
/// `session_id` with a non-empty `session_secret`.
pub fn find_cached_secret_by_session_id(
    secrets_dir: &Path,
    session_id: &str,
) -> Option<CachedSessionState> {
    find_credential_in_dir_by_session_id(secrets_dir, Harness::ClaudeCode, session_id)
        .and_then(record_to_cached_state)
}

#[cfg(test)]
pub(super) fn save_cached_secret(
    secrets_dir: &Path,
    claude_session_id: &str,
    state: &CachedSessionState,
) -> Result<(), std::io::Error> {
    let update = CredentialUpdate {
        session_id: Some(state.session_id.as_str()),
        session_secret: Some(state.session_secret.as_str()),
        vendor: Some(Harness::ClaudeCode.adapter().canonical_vendor_label()),
        mode: state.mode.as_deref(),
        workspace: None,
    };
    save_credential_in_dir(
        secrets_dir,
        Harness::ClaudeCode,
        claude_session_id,
        update,
        now_unix_ms(),
    )?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use crate::hooks::state_store::entry_path;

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

        let json_entries: Vec<String> = std::fs::read_dir(&secrets_dir)
            .unwrap()
            .flatten()
            .filter(|e| e.path().is_file())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        let expected_path = entry_path(&secrets_dir, "../session/abc:1").unwrap();
        let expected_name = expected_path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(expected_name.starts_with("___session_abc_1-"));
        assert!(expected_name.ends_with(".json"));
        assert_eq!(json_entries, vec![expected_name]);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = std::fs::metadata(&secrets_dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
            let file_mode = std::fs::metadata(&expected_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(file_mode, 0o600);
        }
    }
}
