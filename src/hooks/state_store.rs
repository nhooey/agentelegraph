//! Unified locked local credential and session-state store shared across harnesses.
//!
//! Serializes concurrent read-modify-write operations via Rust standard-library
//! [`std::fs::File::lock`], [`std::fs::File::lock_shared`], and [`std::fs::File::unlock`]
//! against stable per-entry lock files under `<dir>/.locks/<stem>.lock`, while writing
//! owner-only (`0o600`) JSON payloads atomically inside `0o700` directories via
//! [`crate::util::fs::write_owner_only_atomic`].

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::core::{Harness, RegisterMode};
use crate::util::fs::{ensure_owner_only_dir, write_owner_only_atomic};
use crate::util::xdg::{
    app_state_dir, legacy_sanitize_filename_component, non_empty_trimmed,
    sanitize_filename_component,
};

/// Current schema version written into [`SessionCredentialRecord`] JSON files.
pub const STATE_RECORD_SCHEMA_VERSION: u32 = 1;

/// Default harness directory scan order when resolving credentials by `session_id`.
pub const DEFAULT_VENDOR_LOOKUP_ORDER: [Harness; 4] = [
    Harness::Antigravity,
    Harness::ClaudeCode,
    Harness::Codex,
    Harness::OpenCode,
];

const LOCKS_SUBDIR: &str = ".locks";
const MAX_LEGACY_FALLBACK_STEM_BYTES: usize = 240;

const fn default_schema_version() -> u32 {
    STATE_RECORD_SCHEMA_VERSION
}

/// Returns the state subdirectory name under `$XDG_STATE_HOME/agentelegraph/` for `harness`.
#[must_use]
pub const fn harness_state_subdir(harness: Harness) -> &'static str {
    match harness {
        Harness::Antigravity => "antigravity",
        Harness::ClaudeCode => "secrets",
        Harness::Codex => "codex",
        Harness::OpenCode => "opencode",
    }
}

/// Resolves `<state_root>/<harness_subdir>` for `harness`.
#[must_use]
pub fn harness_state_dir(state_root: &Path, harness: Harness) -> PathBuf {
    state_root.join(harness_state_subdir(harness))
}

/// Resolves `$XDG_STATE_HOME/agentelegraph/<harness_subdir>` from the process environment.
#[must_use]
pub fn default_harness_state_dir(harness: Harness) -> Option<PathBuf> {
    app_state_dir().map(|root| harness_state_dir(&root, harness))
}

/// Builds a 4-harness lookup priority order, placing `preferred` first when provided.
#[must_use]
pub fn vendor_lookup_order(preferred: Option<Harness>) -> [Harness; 4] {
    let Some(first) = preferred else {
        return DEFAULT_VENDOR_LOOKUP_ORDER;
    };
    let mut order = [first; 4];
    let mut idx = 1;
    for harness in DEFAULT_VENDOR_LOOKUP_ORDER {
        if harness != first && idx < order.len() {
            order[idx] = harness;
            idx += 1;
        }
    }
    order
}

/// Returns the current wall-clock Unix timestamp in milliseconds via [`crate::util::now_unix_ms`].
#[must_use]
pub fn now_unix_ms() -> i64 {
    crate::util::now_unix_ms()
}

/// Schema-versioned local session credential and state record shared across harnesses.
///
/// Backward-compatible with legacy JSON files written by Claude (`secrets/`),
/// Antigravity (`antigravity/`), Codex (`codex/`), and OpenCode (`opencode/`):
/// missing `schema_version`, `vendor`, `mode`, `workspace`, or `updated_at_ms` fields
/// default cleanly on read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCredentialRecord {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default)]
    pub updated_at_ms: i64,
}

impl Default for SessionCredentialRecord {
    fn default() -> Self {
        Self {
            schema_version: STATE_RECORD_SCHEMA_VERSION,
            session_id: None,
            session_secret: None,
            vendor: None,
            mode: None,
            workspace: None,
            updated_at_ms: 0,
        }
    }
}

/// Partial update merged into an existing [`SessionCredentialRecord`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CredentialUpdate<'a> {
    pub session_id: Option<&'a str>,
    pub session_secret: Option<&'a str>,
    pub vendor: Option<&'a str>,
    pub mode: Option<&'a str>,
    pub workspace: Option<&'a str>,
}

/// Pure merge of a partial [`CredentialUpdate`] into an optional existing [`SessionCredentialRecord`].
#[must_use]
pub fn merge_credential_record(
    existing: Option<SessionCredentialRecord>,
    harness: Harness,
    update: CredentialUpdate<'_>,
    now_ms: i64,
) -> SessionCredentialRecord {
    let session_id = non_empty_trimmed(update.session_id)
        .map(ToOwned::to_owned)
        .or_else(|| existing.as_ref().and_then(|rec| rec.session_id.clone()));
    let session_secret = non_empty_trimmed(update.session_secret)
        .map(ToOwned::to_owned)
        .or_else(|| existing.as_ref().and_then(|rec| rec.session_secret.clone()));
    let vendor = non_empty_trimmed(update.vendor)
        .map(ToOwned::to_owned)
        .or_else(|| existing.as_ref().and_then(|rec| rec.vendor.clone()))
        .or_else(|| Some(harness.adapter().canonical_vendor_label().to_owned()));
    let mode = update
        .mode
        .and_then(|raw| RegisterMode::parse(raw).ok().map(RegisterMode::as_str))
        .map(ToOwned::to_owned)
        .or_else(|| non_empty_trimmed(update.mode).map(ToOwned::to_owned))
        .or_else(|| existing.as_ref().and_then(|rec| rec.mode.clone()));
    let workspace = non_empty_trimmed(update.workspace)
        .map(ToOwned::to_owned)
        .or_else(|| existing.as_ref().and_then(|rec| rec.workspace.clone()));

    SessionCredentialRecord {
        schema_version: STATE_RECORD_SCHEMA_VERSION,
        session_id,
        session_secret,
        vendor,
        mode,
        workspace,
        updated_at_ms: now_ms,
    }
}

/// Resolves the canonical sanitized JSON entry path `<dir>/<stem>.json` for `key`.
#[must_use]
pub fn entry_path(dir: &Path, key: &str) -> Option<PathBuf> {
    sanitize_filename_component(key).map(|stem| dir.join(format!("{stem}.json")))
}

/// Resolves the legacy unsuffixed JSON path `<dir>/<legacy_stem>.json` when it differs
/// from [`entry_path`] and stays safely within filesystem filename limits.
#[must_use]
pub fn legacy_entry_path(dir: &Path, key: &str) -> Option<PathBuf> {
    let primary = sanitize_filename_component(key)?;
    let legacy = legacy_sanitize_filename_component(key)?;
    if legacy == primary || legacy.len() > MAX_LEGACY_FALLBACK_STEM_BYTES {
        return None;
    }
    Some(dir.join(format!("{legacy}.json")))
}

fn lock_file_path(dir: &Path, stem: &str) -> PathBuf {
    dir.join(LOCKS_SUBDIR).join(format!("{stem}.lock"))
}

struct FileLockGuard {
    file: File,
}

impl FileLockGuard {
    fn acquire_exclusive(dir: &Path, stem: &str) -> Result<Self, std::io::Error> {
        ensure_owner_only_dir(dir)?;
        let locks_dir = dir.join(LOCKS_SUBDIR);
        ensure_owner_only_dir(&locks_dir)?;

        let path = lock_file_path(dir, stem);
        let file = open_lock_file_exclusive(&path)?;
        file.lock()?;
        Ok(Self { file })
    }

    fn acquire_shared_if_exists(dir: &Path, stem: &str) -> Option<Self> {
        let path = lock_file_path(dir, stem);
        let file = OpenOptions::new().read(true).open(path).ok()?;
        file.lock_shared().ok()?;
        Some(Self { file })
    }
}

impl Drop for FileLockGuard {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

#[cfg(unix)]
fn open_lock_file_exclusive(path: &Path) -> Result<File, std::io::Error> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    Ok(file)
}

#[cfg(not(unix))]
fn open_lock_file_exclusive(path: &Path) -> Result<File, std::io::Error> {
    OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(path)
}

fn read_json_with_legacy_fallback<T: DeserializeOwned>(
    dir: &Path,
    stem: &str,
    key: &str,
) -> Option<T> {
    let primary = dir.join(format!("{stem}.json"));
    if let Ok(contents) = std::fs::read_to_string(&primary) {
        return serde_json::from_str::<T>(&contents).ok();
    }
    let legacy = legacy_entry_path(dir, key)?;
    let contents = std::fs::read_to_string(legacy).ok()?;
    serde_json::from_str::<T>(&contents).ok()
}

/// Reads a JSON state entry for `key` under `dir`, acquiring a shared advisory lock when
/// a lock file exists and falling back to pre-existing unsuffixed legacy filenames.
#[must_use]
pub fn read_locked_json<T: DeserializeOwned>(dir: &Path, key: &str) -> Option<T> {
    let stem = sanitize_filename_component(key)?;
    let _guard = FileLockGuard::acquire_shared_if_exists(dir, &stem);
    read_json_with_legacy_fallback(dir, &stem, key)
}

/// Atomically writes `value` as pretty JSON to `<dir>/<stem>.json` (`0o600` in `0o700` dir)
/// while holding an exclusive advisory lock via [`std::fs::File::lock`].
pub fn write_locked_json<T: Serialize>(
    dir: &Path,
    key: &str,
    value: &T,
) -> Result<Option<PathBuf>, std::io::Error> {
    let Some(stem) = sanitize_filename_component(key) else {
        return Ok(None);
    };
    let _guard = FileLockGuard::acquire_exclusive(dir, &stem)?;
    let path = dir.join(format!("{stem}.json"));
    let payload = serde_json::to_string_pretty(value)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    write_owner_only_atomic(&path, payload.as_bytes())?;
    Ok(Some(path))
}

/// Performs a locked read-modify-write transaction on `<dir>/<stem>.json` under an exclusive
/// [`std::fs::File::lock`], reading any existing primary or legacy entry, applying `mutate`,
/// and atomically persisting the updated record (`0o600`) when `mutate` returns `Some`.
pub fn update_locked_json<T, F>(
    dir: &Path,
    key: &str,
    mutate: F,
) -> Result<Option<T>, std::io::Error>
where
    T: Serialize + DeserializeOwned,
    F: FnOnce(Option<T>) -> Option<T>,
{
    let Some(stem) = sanitize_filename_component(key) else {
        return Ok(None);
    };
    let _guard = FileLockGuard::acquire_exclusive(dir, &stem)?;
    let existing = read_json_with_legacy_fallback(dir, &stem, key);
    let Some(updated) = mutate(existing) else {
        return Ok(None);
    };
    let path = dir.join(format!("{stem}.json"));
    let payload = serde_json::to_string_pretty(&updated)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    write_owner_only_atomic(&path, payload.as_bytes())?;
    Ok(Some(updated))
}

/// Scans `dir/*.json` and returns all successfully deserialized entries paired with their
/// filesystem path and modification time (acquiring a shared advisory lock per entry when
/// a corresponding lock file exists).
#[must_use]
pub fn scan_locked_json_dir<T: DeserializeOwned>(dir: &Path) -> Vec<(PathBuf, SystemTime, T)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut results = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() || path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let stem = path.file_stem().and_then(|s| s.to_str());
        let _guard = stem.and_then(|s| FileLockGuard::acquire_shared_if_exists(dir, s));
        let Ok(contents) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(parsed) = serde_json::from_str::<T>(&contents) else {
            continue;
        };
        let mtime = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .unwrap_or(UNIX_EPOCH);
        results.push((path, mtime, parsed));
    }
    results
}

/// Loads a [`SessionCredentialRecord`] for `key` from `dir` under a shared advisory lock.
#[must_use]
pub fn load_credential_in_dir(dir: &Path, key: &str) -> Option<SessionCredentialRecord> {
    read_locked_json(dir, key)
}

/// Loads a [`SessionCredentialRecord`] for `key` under `<state_root>/<harness_subdir>`.
#[must_use]
pub fn load_credential(
    state_root: &Path,
    harness: Harness,
    key: &str,
) -> Option<SessionCredentialRecord> {
    let dir = harness_state_dir(state_root, harness);
    load_credential_in_dir(&dir, key)
}

/// Atomically merges `update` into `<dir>/<key>.json` under an exclusive advisory lock,
/// enforcing `0o700` directory and `0o600` file permissions.
pub fn save_credential_in_dir(
    dir: &Path,
    harness: Harness,
    key: &str,
    update: CredentialUpdate<'_>,
    now_ms: i64,
) -> Result<Option<SessionCredentialRecord>, std::io::Error> {
    update_locked_json(dir, key, |existing| {
        Some(merge_credential_record(existing, harness, update, now_ms))
    })
}

/// Atomically merges `update` into `<state_root>/<harness_subdir>/<key>.json` under an
/// exclusive advisory lock.
pub fn save_credential(
    state_root: &Path,
    harness: Harness,
    key: &str,
    update: CredentialUpdate<'_>,
    now_ms: i64,
) -> Result<Option<SessionCredentialRecord>, std::io::Error> {
    let dir = harness_state_dir(state_root, harness);
    save_credential_in_dir(&dir, harness, key, update, now_ms)
}

fn effective_timestamp_ms(record: &SessionCredentialRecord, mtime: SystemTime) -> i64 {
    if record.updated_at_ms > 0 {
        return record.updated_at_ms;
    }
    mtime
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|dur| i64::try_from(dur.as_millis()).ok())
        .unwrap_or(0)
}

/// Scans `dir` for the most recently updated [`SessionCredentialRecord`] whose `session_id`
/// matches `session_id` and carries a non-empty `session_secret`.
#[must_use]
pub fn find_credential_in_dir_by_session_id(
    dir: &Path,
    harness: Harness,
    session_id: &str,
) -> Option<SessionCredentialRecord> {
    let target = non_empty_trimmed(Some(session_id))?;
    let mut best: Option<(i64, SessionCredentialRecord)> = None;
    for (_path, mtime, mut record) in scan_locked_json_dir::<SessionCredentialRecord>(dir) {
        let matches_id = record
            .session_id
            .as_deref()
            .and_then(|s| non_empty_trimmed(Some(s)))
            == Some(target);
        let has_secret = record
            .session_secret
            .as_deref()
            .and_then(|s| non_empty_trimmed(Some(s)))
            .is_some();
        if !matches_id || !has_secret {
            continue;
        }
        if record.vendor.is_none() {
            record.vendor = Some(harness.adapter().canonical_vendor_label().to_owned());
        }
        let ts = effective_timestamp_ms(&record, mtime);
        if best.as_ref().is_none_or(|(best_ts, _)| ts >= *best_ts) {
            best = Some((ts, record));
        }
    }
    best.map(|(_, record)| record)
}

/// Resolves a credential matching `session_id` across explicit `(Harness, &Path)` directories
/// in the exact order given.
#[must_use]
pub fn find_credential_across_dirs_by_session_id(
    dirs: &[(Harness, &Path)],
    session_id: &str,
) -> Option<SessionCredentialRecord> {
    let target = non_empty_trimmed(Some(session_id))?;
    dirs.iter()
        .find_map(|&(harness, dir)| find_credential_in_dir_by_session_id(dir, harness, target))
}

/// Resolves a credential matching `session_id` across `<state_root>/{antigravity,secrets,codex,opencode}/`
/// in `vendor_priority` order (defaulting to [`DEFAULT_VENDOR_LOOKUP_ORDER`] when empty).
#[must_use]
pub fn find_credential_by_session_id(
    state_root: &Path,
    session_id: &str,
    vendor_priority: &[Harness],
) -> Option<SessionCredentialRecord> {
    let target = non_empty_trimmed(Some(session_id))?;
    let order: &[Harness] = if vendor_priority.is_empty() {
        &DEFAULT_VENDOR_LOOKUP_ORDER
    } else {
        vendor_priority
    };
    order.iter().find_map(|&harness| {
        let dir = harness_state_dir(state_root, harness);
        find_credential_in_dir_by_session_id(&dir, harness, target)
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::sync::{Arc, Barrier};

    use super::*;

    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
    struct CounterState {
        count: usize,
        tags: Vec<String>,
    }

    #[test]
    fn concurrent_read_modify_write_under_file_lock_loses_zero_updates() {
        let dir = tempfile::tempdir().unwrap();
        let store_dir = Arc::new(dir.path().join("antigravity"));
        let threads = 8usize;
        let iters_per_thread = 25usize;
        let barrier = Arc::new(Barrier::new(threads));

        let handles: Vec<_> = (0..threads)
            .map(|tid| {
                let store_dir = Arc::clone(&store_dir);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    for iter in 0..iters_per_thread {
                        update_locked_json::<CounterState, _>(&store_dir, "shared-conv", |prev| {
                            let mut state = prev.unwrap_or_default();
                            state.count += 1;
                            state.tags.push(format!("t{tid}-{iter}"));
                            Some(state)
                        })
                        .unwrap();
                    }
                })
            })
            .collect();

        for handle in handles {
            handle.join().unwrap();
        }

        let final_state: CounterState = read_locked_json(&store_dir, "shared-conv").unwrap();
        assert_eq!(final_state.count, threads * iters_per_thread);
        assert_eq!(final_state.tags.len(), threads * iters_per_thread);
    }

    #[test]
    fn save_credential_writes_schema_versioned_record_with_0700_dirs_and_0600_files() {
        let dir = tempfile::tempdir().unwrap();
        let saved = save_credential(
            dir.path(),
            Harness::Codex,
            "codex-session-1",
            CredentialUpdate {
                session_id: Some("codex-worker"),
                session_secret: Some("sec-codex-1"),
                mode: Some("on-demand"),
                workspace: Some("/repo/app"),
                ..CredentialUpdate::default()
            },
            12_345,
        )
        .unwrap()
        .unwrap();

        assert_eq!(saved.schema_version, STATE_RECORD_SCHEMA_VERSION);
        assert_eq!(saved.session_id.as_deref(), Some("codex-worker"));
        assert_eq!(saved.session_secret.as_deref(), Some("sec-codex-1"));
        assert_eq!(saved.vendor.as_deref(), Some("codex"));
        assert_eq!(saved.mode.as_deref(), Some("on-demand"));
        assert_eq!(saved.workspace.as_deref(), Some("/repo/app"));
        assert_eq!(saved.updated_at_ms, 12_345);

        let loaded = load_credential(dir.path(), Harness::Codex, "codex-session-1").unwrap();
        assert_eq!(loaded, saved);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let codex_dir = harness_state_dir(dir.path(), Harness::Codex);
            let dir_mode = std::fs::metadata(&codex_dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);

            let file_path = entry_path(&codex_dir, "codex-session-1").unwrap();
            let file_mode = std::fs::metadata(&file_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o600);

            let lock_dir_mode = std::fs::metadata(codex_dir.join(LOCKS_SUBDIR))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(lock_dir_mode, 0o700);

            let lock_file_mode =
                std::fs::metadata(codex_dir.join(LOCKS_SUBDIR).join("codex-session-1.lock"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777;
            assert_eq!(lock_file_mode, 0o600);
        }
    }

    #[test]
    fn backward_compatible_reads_handle_legacy_json_and_unsuffixed_filenames() {
        let dir = tempfile::tempdir().unwrap();

        // 1. Legacy Claude JSON without schema_version, vendor, or updated_at_ms.
        let claude_dir = harness_state_dir(dir.path(), Harness::ClaudeCode);
        ensure_owner_only_dir(&claude_dir).unwrap();
        write_owner_only_atomic(
            &claude_dir.join("claude-legacy.json"),
            br#"{"session_id":"claude-main","session_secret":"sec-legacy-claude","mode":"listen"}"#,
        )
        .unwrap();
        let claude_rec = load_credential(dir.path(), Harness::ClaudeCode, "claude-legacy").unwrap();
        assert_eq!(claude_rec.schema_version, STATE_RECORD_SCHEMA_VERSION);
        assert_eq!(claude_rec.session_id.as_deref(), Some("claude-main"));
        assert_eq!(
            claude_rec.session_secret.as_deref(),
            Some("sec-legacy-claude")
        );
        assert_eq!(claude_rec.mode.as_deref(), Some("listen"));
        assert_eq!(claude_rec.updated_at_ms, 0);

        // 2. Legacy Codex JSON without schema_version, vendor, or updated_at_ms.
        let codex_dir = harness_state_dir(dir.path(), Harness::Codex);
        ensure_owner_only_dir(&codex_dir).unwrap();
        write_owner_only_atomic(
            &codex_dir.join("codex-legacy.json"),
            br#"{"session_id":"codex-main","session_secret":"sec-legacy-codex","mode":"send-only","workspace":"/repo"}"#,
        )
        .unwrap();
        let codex_rec = load_credential(dir.path(), Harness::Codex, "codex-legacy").unwrap();
        assert_eq!(codex_rec.session_id.as_deref(), Some("codex-main"));
        assert_eq!(
            codex_rec.session_secret.as_deref(),
            Some("sec-legacy-codex")
        );
        assert_eq!(codex_rec.mode.as_deref(), Some("send-only"));
        assert_eq!(codex_rec.workspace.as_deref(), Some("/repo"));

        // 3. Pre-existing unsuffixed filename fallback for lossy key "a/b" stored at legacy "a_b.json".
        let agy_dir = harness_state_dir(dir.path(), Harness::Antigravity);
        ensure_owner_only_dir(&agy_dir).unwrap();
        write_owner_only_atomic(
            &agy_dir.join("a_b.json"),
            br#"{"conversation_id":"a/b","session_id":"agy-slash","session_secret":"sec-slash","updated_at_ms":777}"#,
        )
        .unwrap();
        let migrated_read = load_credential(dir.path(), Harness::Antigravity, "a/b").unwrap();
        assert_eq!(migrated_read.session_id.as_deref(), Some("agy-slash"));
        assert_eq!(migrated_read.session_secret.as_deref(), Some("sec-slash"));
        assert_eq!(migrated_read.updated_at_ms, 777);
    }

    #[test]
    fn vendor_prioritized_lookup_resolves_across_all_four_harness_directories() {
        let dir = tempfile::tempdir().unwrap();

        save_credential(
            dir.path(),
            Harness::Antigravity,
            "conv-agy",
            CredentialUpdate {
                session_id: Some("shared-peer"),
                session_secret: Some("sec-agy"),
                mode: Some("listen"),
                ..CredentialUpdate::default()
            },
            1_000,
        )
        .unwrap();
        save_credential(
            dir.path(),
            Harness::ClaudeCode,
            "claude-uuid",
            CredentialUpdate {
                session_id: Some("shared-peer"),
                session_secret: Some("sec-claude"),
                mode: Some("on-demand"),
                ..CredentialUpdate::default()
            },
            2_000,
        )
        .unwrap();
        save_credential(
            dir.path(),
            Harness::Codex,
            "codex-shared",
            CredentialUpdate {
                session_id: Some("shared-peer"),
                session_secret: Some("sec-codex"),
                mode: Some("send-only"),
                ..CredentialUpdate::default()
            },
            3_000,
        )
        .unwrap();
        save_credential(
            dir.path(),
            Harness::OpenCode,
            "opencode-shared",
            CredentialUpdate {
                session_id: Some("shared-peer"),
                session_secret: Some("sec-opencode"),
                mode: Some("listen"),
                ..CredentialUpdate::default()
            },
            4_000,
        )
        .unwrap();

        // Default order prefers Antigravity first.
        let default_hit = find_credential_by_session_id(dir.path(), "shared-peer", &[]).unwrap();
        assert_eq!(default_hit.session_secret.as_deref(), Some("sec-agy"));
        assert_eq!(default_hit.vendor.as_deref(), Some("antigravity"));

        // Explicit vendor priority selects Codex, Claude, or OpenCode deterministically.
        let codex_first = find_credential_by_session_id(
            dir.path(),
            "shared-peer",
            &vendor_lookup_order(Some(Harness::Codex)),
        )
        .unwrap();
        assert_eq!(codex_first.session_secret.as_deref(), Some("sec-codex"));
        assert_eq!(codex_first.vendor.as_deref(), Some("codex"));

        let opencode_first = find_credential_by_session_id(
            dir.path(),
            "shared-peer",
            &vendor_lookup_order(Some(Harness::OpenCode)),
        )
        .unwrap();
        assert_eq!(
            opencode_first.session_secret.as_deref(),
            Some("sec-opencode")
        );
        assert_eq!(opencode_first.vendor.as_deref(), Some("opencode"));

        // A codex-only session is discovered cleanly under default lookup order.
        save_credential(
            dir.path(),
            Harness::Codex,
            "codex-only-1",
            CredentialUpdate {
                session_id: Some("codex-solo"),
                session_secret: Some("sec-codex-old"),
                ..CredentialUpdate::default()
            },
            1_000,
        )
        .unwrap();
        save_credential(
            dir.path(),
            Harness::Codex,
            "codex-only-2",
            CredentialUpdate {
                session_id: Some("codex-solo"),
                session_secret: Some("sec-codex-new"),
                ..CredentialUpdate::default()
            },
            5_000,
        )
        .unwrap();
        let codex_solo = find_credential_by_session_id(dir.path(), "codex-solo", &[]).unwrap();
        assert_eq!(codex_solo.session_secret.as_deref(), Some("sec-codex-new"));
        assert_eq!(codex_solo.vendor.as_deref(), Some("codex"));

        // An opencode-only session is discovered cleanly under default lookup order.
        save_credential(
            dir.path(),
            Harness::OpenCode,
            "oc-solo",
            CredentialUpdate {
                session_id: Some("opencode-solo"),
                session_secret: Some("sec-oc-solo"),
                ..CredentialUpdate::default()
            },
            6_000,
        )
        .unwrap();
        let oc_solo = find_credential_by_session_id(dir.path(), "opencode-solo", &[]).unwrap();
        assert_eq!(oc_solo.session_secret.as_deref(), Some("sec-oc-solo"));
        assert_eq!(oc_solo.vendor.as_deref(), Some("opencode"));
    }
}
