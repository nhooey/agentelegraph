//! Local per-conversation state cache persistence for Antigravity hooks.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::launch::{ENV_CMUX_SURFACE_ID, ENV_TMUX_PANE};
use crate::util::xdg::{app_state_dir, non_empty_trimmed, sanitize_filename_component};

static STATE_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

const SURFACE_STATE_SUBDIR: &str = "surfaces";
const PRE_INVOCATION_DEDUPE_SUBDIR: &str = "pre-invocation";
const DISPLAY_QUEUE_SUBDIR: &str = "display";
/// Per-turn deduplication window in milliseconds for identical `(conversationId, prompt)` pairs.
pub const PRE_INVOCATION_DEDUPE_WINDOW_MS: i64 = 60_000;
const MAX_SURFACE_PREFIX_LEN: usize = 64;
const FNV1A_128_OFFSET_BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
const FNV1A_128_PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_resume_token: Option<String>,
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

    let last_resume_token = existing.as_ref().and_then(|s| s.last_resume_token.clone());

    Some(AntigravityConversationState {
        conversation_id: conv_id.to_owned(),
        title,
        session_id,
        session_secret,
        last_resume_token,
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

/// Scans `state_dir` for the most recently updated [`AntigravityConversationState`] matching
/// `session_id` with a non-empty `session_secret`.
pub fn find_conversation_state_by_session_id(
    state_dir: &Path,
    session_id: &str,
) -> Option<AntigravityConversationState> {
    let target = non_empty_trimmed(Some(session_id))?;
    let entries = std::fs::read_dir(state_dir).ok()?;
    let mut best: Option<AntigravityConversationState> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() || path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Ok(contents) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(state) = serde_json::from_str::<AntigravityConversationState>(&contents) else {
            continue;
        };
        let matches_id = state.session_id.as_deref().map(str::trim) == Some(target);
        let has_secret = non_empty_trimmed(state.session_secret.as_deref()).is_some();
        if !matches_id || !has_secret {
            continue;
        }
        if best
            .as_ref()
            .is_none_or(|prev| state.updated_at_ms >= prev.updated_at_ms)
        {
            best = Some(state);
        }
    }
    best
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

/// Persists `session_id` and `session_secret` from an explicit rename pre-registration,
/// clearing any cached `title` that differs from `session_id` so parallel `wait_for_message`
/// `PreToolUse` hooks do not enforce a stale previous title before `session-title --set` runs.
pub fn record_registration_credentials_clearing_stale_title(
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
    let Some(path) = conversation_state_path(state_dir, conversation_id) else {
        return Ok(None);
    };
    let mut existing = load_conversation_state(state_dir, conversation_id);
    if let Some(ref mut prev) = existing
        && non_empty_trimmed(prev.title.as_deref()) != Some(clean_sid)
    {
        prev.title = None;
    }
    let Some(merged) = merge_conversation_state(
        existing,
        conversation_id,
        ConversationStateUpdate {
            title: None,
            session_id: Some(clean_sid),
            session_secret: Some(clean_secret),
        },
        now_ms,
    ) else {
        return Ok(None);
    };
    std::fs::create_dir_all(state_dir)?;
    restrict_dir_permissions(state_dir)?;
    let payload = serde_json::to_string_pretty(&merged)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    write_owner_only_atomic(state_dir, &path, payload.as_bytes())?;
    Ok(Some(merged))
}

/// Records `resume_token` on the per-conversation state so a resumed launch only
/// triggers `PreInvocation` auto-pre-registration once per `agentelegraph launch --continue`.
pub fn record_resume_token_handled(
    state_dir: &Path,
    conversation_id: &str,
    resume_token: &str,
    now_ms: i64,
) -> Result<Option<AntigravityConversationState>, std::io::Error> {
    let (Some(clean_conv_id), Some(clean_token)) = (
        non_empty_trimmed(Some(conversation_id)),
        non_empty_trimmed(Some(resume_token)),
    ) else {
        return Ok(None);
    };
    let Some(path) = conversation_state_path(state_dir, clean_conv_id) else {
        return Ok(None);
    };
    let mut merged = merge_conversation_state(
        load_conversation_state(state_dir, clean_conv_id),
        clean_conv_id,
        ConversationStateUpdate::default(),
        now_ms,
    )
    .ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "empty conversation id")
    })?;
    merged.last_resume_token = Some(clean_token.to_owned());
    std::fs::create_dir_all(state_dir)?;
    restrict_dir_permissions(state_dir)?;
    let payload = serde_json::to_string_pretty(&merged)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    write_owner_only_atomic(state_dir, &path, payload.as_bytes())?;
    Ok(Some(merged))
}

/// Per-surface, per-workspace last Antigravity conversation mapping persisted under
/// `$XDG_STATE_HOME/agentelegraph/antigravity/surfaces/<sanitized-key>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AntigravitySurfaceState {
    pub conversation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub cwd: String,
    pub surface_key: String,
    pub updated_at_ms: i64,
}

/// Resolves a namespaced multiplexer surface key via an injectable env lookup:
/// - `cmux:<CMUX_SURFACE_ID>` when `CMUX_SURFACE_ID` is non-empty
/// - else `tmux:<TMUX_PANE>` when `TMUX_PANE` is non-empty
/// - else `None`
#[must_use]
pub fn resolve_surface_key_with<F>(lookup: F) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(surface_id) = lookup(ENV_CMUX_SURFACE_ID)
        .as_deref()
        .and_then(|v| non_empty_trimmed(Some(v)))
    {
        return Some(format!("cmux:{surface_id}"));
    }
    if let Some(pane) = lookup(ENV_TMUX_PANE)
        .as_deref()
        .and_then(|v| non_empty_trimmed(Some(v)))
    {
        return Some(format!("tmux:{pane}"));
    }
    None
}

/// Resolves the active multiplexer surface key from the process environment.
#[must_use]
pub fn resolve_surface_key_from_env() -> Option<String> {
    resolve_surface_key_with(|key| std::env::var(key).ok())
}

/// Normalizes a workspace path to its canonical form when it exists on disk,
/// falling back to the trimmed path string otherwise.
#[must_use]
pub fn canonicalize_workspace_path(cwd: &Path) -> Option<String> {
    if cwd.as_os_str().is_empty() {
        return None;
    }
    if let Some(raw) = cwd.to_str()
        && raw.trim().is_empty()
    {
        return None;
    }
    let resolved = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    Some(resolved.to_string_lossy().into_owned())
}

fn fnv1a_128(parts: &[&[u8]]) -> u128 {
    let mut hash = FNV1A_128_OFFSET_BASIS;
    for (idx, part) in parts.iter().enumerate() {
        if idx > 0 {
            hash ^= 0u128;
            hash = hash.wrapping_mul(FNV1A_128_PRIME);
        }
        for &byte in *part {
            hash ^= u128::from(byte);
            hash = hash.wrapping_mul(FNV1A_128_PRIME);
        }
    }
    hash
}

/// Resolves the deterministic, sanitized per-surface state file path under
/// `<state_dir>/surfaces/<sanitized-surface>-<hash>.json`.
#[must_use]
pub fn surface_state_path(state_dir: &Path, surface_key: &str, cwd: &Path) -> Option<PathBuf> {
    let clean_surface = non_empty_trimmed(Some(surface_key))?;
    let canonical_cwd = canonicalize_workspace_path(cwd)?;
    let prefix_full = sanitize_filename_component(clean_surface)?;
    let prefix = if prefix_full.len() > MAX_SURFACE_PREFIX_LEN {
        &prefix_full[..MAX_SURFACE_PREFIX_LEN]
    } else {
        prefix_full.as_str()
    };
    let digest = fnv1a_128(&[clean_surface.as_bytes(), canonical_cwd.as_bytes()]);
    Some(
        state_dir
            .join(SURFACE_STATE_SUBDIR)
            .join(format!("{prefix}-{digest:032x}.json")),
    )
}

/// Loads the persisted [`AntigravitySurfaceState`] for `(surface_key, cwd)`, if present
/// and matching the exact `(surface_key, canonical_cwd)` pair.
#[must_use]
pub fn load_surface_conversation_state(
    state_dir: &Path,
    surface_key: &str,
    cwd: &Path,
) -> Option<AntigravitySurfaceState> {
    let clean_surface = non_empty_trimmed(Some(surface_key))?;
    let canonical_cwd = canonicalize_workspace_path(cwd)?;
    let path = surface_state_path(state_dir, clean_surface, cwd)?;
    let contents = std::fs::read_to_string(path).ok()?;
    let state = serde_json::from_str::<AntigravitySurfaceState>(&contents).ok()?;
    if state.surface_key != clean_surface || state.cwd != canonical_cwd {
        return None;
    }
    non_empty_trimmed(Some(state.conversation_id.as_str()))?;
    Some(state)
}

/// Atomically persists the last Antigravity conversation ID for `(surface_key, cwd)` under
/// `<state_dir>/surfaces/<sanitized-key>.json` with owner-only (`0o600`) file permissions
/// inside a `0o700` directory.
///
/// When updating the same `conversation_id`, any previously recorded `session_id` is
/// preserved if `session_id` is `None`. When switching to a different `conversation_id`,
/// `session_id` is replaced with the new value.
pub fn record_surface_conversation_state(
    state_dir: &Path,
    surface_key: &str,
    cwd: &Path,
    conversation_id: &str,
    session_id: Option<&str>,
    now_ms: i64,
) -> Result<Option<AntigravitySurfaceState>, std::io::Error> {
    let (Some(clean_surface), Some(canonical_cwd), Some(clean_conv_id)) = (
        non_empty_trimmed(Some(surface_key)),
        canonicalize_workspace_path(cwd),
        non_empty_trimmed(Some(conversation_id)),
    ) else {
        return Ok(None);
    };
    let Some(path) = surface_state_path(state_dir, clean_surface, cwd) else {
        return Ok(None);
    };
    let existing = load_surface_conversation_state(state_dir, clean_surface, cwd);
    let merged_session_id = non_empty_trimmed(session_id)
        .map(ToOwned::to_owned)
        .or_else(|| {
            existing
                .filter(|prev| prev.conversation_id == clean_conv_id)
                .and_then(|prev| prev.session_id)
        });

    let record = AntigravitySurfaceState {
        conversation_id: clean_conv_id.to_owned(),
        session_id: merged_session_id,
        cwd: canonical_cwd,
        surface_key: clean_surface.to_owned(),
        updated_at_ms: now_ms,
    };

    let surfaces_dir = state_dir.join(SURFACE_STATE_SUBDIR);
    std::fs::create_dir_all(&surfaces_dir)?;
    restrict_dir_permissions(state_dir)?;
    restrict_dir_permissions(&surfaces_dir)?;
    let payload = serde_json::to_string_pretty(&record)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    write_owner_only_atomic(&surfaces_dir, &path, payload.as_bytes())?;
    Ok(Some(record))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PreInvocationDedupeRecord {
    prompt_hash: String,
    handled_at_ms: i64,
}

/// Checks whether `(conversation_id, prompt)` was already handled within
/// [`PRE_INVOCATION_DEDUPE_WINDOW_MS`], and records the new `(prompt_hash, now_ms)` pair when
/// not a duplicate.
///
/// Returns `true` when this invocation is a duplicate and should be skipped, or `false` when
/// the caller should proceed. I/O failures fail open (`false`) so hooks never block.
pub fn is_duplicate_pre_invocation_and_record(
    state_dir: &Path,
    conversation_id: &str,
    prompt: &str,
    now_ms: i64,
) -> bool {
    let Some(clean_conv_id) = non_empty_trimmed(Some(conversation_id)) else {
        return false;
    };
    let Some(stem) = sanitize_filename_component(clean_conv_id) else {
        return false;
    };
    let dedupe_dir = state_dir.join(PRE_INVOCATION_DEDUPE_SUBDIR);
    let path = dedupe_dir.join(format!("{stem}.json"));
    let prompt_hash = format!("{:032x}", fnv1a_128(&[prompt.trim().as_bytes()]));

    if let Ok(contents) = std::fs::read_to_string(&path)
        && let Ok(existing) = serde_json::from_str::<PreInvocationDedupeRecord>(&contents)
    {
        let age_ms = now_ms.saturating_sub(existing.handled_at_ms);
        if existing.prompt_hash == prompt_hash
            && (0..=PRE_INVOCATION_DEDUPE_WINDOW_MS).contains(&age_ms)
        {
            return true;
        }
    }

    let record = PreInvocationDedupeRecord {
        prompt_hash,
        handled_at_ms: now_ms,
    };
    if std::fs::create_dir_all(&dedupe_dir).is_ok()
        && restrict_dir_permissions(state_dir).is_ok()
        && restrict_dir_permissions(&dedupe_dir).is_ok()
        && let Ok(payload) = serde_json::to_vec(&record)
    {
        let _ = write_owner_only_atomic(&dedupe_dir, &path, &payload);
    }
    false
}

/// Resolves the per-conversation pending-display queue directory under
/// `$XDG_STATE_HOME/agentelegraph/antigravity/display/<sanitized_conversation_id>`.
#[must_use]
pub fn display_queue_dir(state_dir: &Path, conversation_id: &str) -> Option<PathBuf> {
    let clean_conv_id = non_empty_trimmed(Some(conversation_id))?;
    let stem = sanitize_filename_component(clean_conv_id)?;
    Some(state_dir.join(DISPLAY_QUEUE_SUBDIR).join(stem))
}

/// Atomically appends a formatted Markdown card into the owner-only (`0o600`)
/// per-conversation pending-display queue under `<state_dir>/display/<conversation_id>/`.
///
/// Each card is written as an independent atomic `.md` file so concurrent writers
/// (`mcp-proxy`, `SessionStart`, `PreInvocation`) never lose updates and concurrent
/// drainers never render duplicates.
pub fn enqueue_display_card(
    state_dir: &Path,
    conversation_id: &str,
    markdown: &str,
    now_ms: i64,
) -> Result<bool, std::io::Error> {
    let trimmed = markdown.trim();
    if trimmed.is_empty() {
        return Ok(false);
    }
    let Some(queue_dir) = display_queue_dir(state_dir, conversation_id) else {
        return Ok(false);
    };
    let display_root = state_dir.join(DISPLAY_QUEUE_SUBDIR);
    std::fs::create_dir_all(&queue_dir)?;
    restrict_dir_permissions(state_dir)?;
    restrict_dir_permissions(&display_root)?;
    restrict_dir_permissions(&queue_dir)?;

    let seq = STATE_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let ts = u64::try_from(now_ms.max(0)).unwrap_or(0);
    let filename = format!("{ts:016}-{:08}-{seq:06}.md", std::process::id());
    let final_path = queue_dir.join(filename);
    write_owner_only_atomic(&queue_dir, &final_path, trimmed.as_bytes())?;
    Ok(true)
}

/// Atomically drains all pending Markdown display cards for `conversation_id` in
/// chronological order, returning them joined by `\n\n` (or `None` if empty).
///
/// Each card file is claimed via POSIX atomic `rename` before reading and deleting,
/// guaranteeing at-most-once rendering even if `PreInvocation` and `PostInvocation`
/// race concurrently.
#[must_use]
pub fn drain_display_cards(state_dir: &Path, conversation_id: &str) -> Option<String> {
    let queue_dir = display_queue_dir(state_dir, conversation_id)?;
    let entries = std::fs::read_dir(&queue_dir).ok()?;

    let mut card_paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| !name.starts_with('.') && name.ends_with(".md"))
        })
        .collect();
    card_paths.sort();

    let mut cards = Vec::with_capacity(card_paths.len());
    for path in card_paths {
        let seq = STATE_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("card");
        let claim_path = queue_dir.join(format!(".{stem}.{}.{seq}.claiming", std::process::id()));
        if std::fs::rename(&path, &claim_path).is_err() {
            // Another concurrent drainer already claimed this card.
            continue;
        }
        let content = std::fs::read_to_string(&claim_path).ok();
        let _ = std::fs::remove_file(&claim_path);
        if let Some(raw) = content {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                cards.push(trimmed.to_owned());
            }
        }
    }

    if cards.is_empty() {
        None
    } else {
        Some(cards.join("\n\n"))
    }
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
                last_resume_token: None,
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

    #[test]
    fn resolve_surface_key_prefers_cmux_over_tmux_and_ignores_blank_values() {
        use std::collections::BTreeMap;

        let both = BTreeMap::from([
            (ENV_CMUX_SURFACE_ID, "  surface:7  ".to_owned()),
            (ENV_TMUX_PANE, "%42".to_owned()),
        ]);
        assert_eq!(
            resolve_surface_key_with(|k| both.get(k).cloned()).as_deref(),
            Some("cmux:surface:7")
        );

        let tmux_only = BTreeMap::from([
            (ENV_CMUX_SURFACE_ID, "   ".to_owned()),
            (ENV_TMUX_PANE, " %42 ".to_owned()),
        ]);
        assert_eq!(
            resolve_surface_key_with(|k| tmux_only.get(k).cloned()).as_deref(),
            Some("tmux:%42")
        );

        let none: BTreeMap<&str, String> = BTreeMap::new();
        assert_eq!(resolve_surface_key_with(|k| none.get(k).cloned()), None);
    }

    #[test]
    fn surface_state_persists_with_owner_only_permissions_and_scopes_by_surface_and_cwd() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("antigravity");
        let ws_a = tempfile::tempdir().unwrap();
        let ws_b = tempfile::tempdir().unwrap();

        let rec_a = record_surface_conversation_state(
            &state_dir,
            "cmux:surface:1",
            ws_a.path(),
            "conv-a-1",
            Some("sess-a"),
            1_000,
        )
        .unwrap()
        .unwrap();
        assert_eq!(rec_a.conversation_id, "conv-a-1");
        assert_eq!(rec_a.session_id.as_deref(), Some("sess-a"));
        assert_eq!(rec_a.surface_key, "cmux:surface:1");
        assert_eq!(
            rec_a.cwd,
            std::fs::canonicalize(ws_a.path())
                .unwrap()
                .to_string_lossy()
        );
        assert_eq!(rec_a.updated_at_ms, 1_000);

        // Same surface + same cwd loads back; different cwd in same surface does NOT match;
        // different surface in same cwd does NOT match.
        assert_eq!(
            load_surface_conversation_state(&state_dir, "cmux:surface:1", ws_a.path()),
            Some(rec_a.clone())
        );
        assert_eq!(
            load_surface_conversation_state(&state_dir, "cmux:surface:1", ws_b.path()),
            None
        );
        assert_eq!(
            load_surface_conversation_state(&state_dir, "tmux:%1", ws_a.path()),
            None
        );

        // Updating the same conversation without a session_id preserves the previous session_id.
        let updated_same = record_surface_conversation_state(
            &state_dir,
            "cmux:surface:1",
            ws_a.path(),
            "conv-a-1",
            None,
            2_000,
        )
        .unwrap()
        .unwrap();
        assert_eq!(updated_same.session_id.as_deref(), Some("sess-a"));
        assert_eq!(updated_same.updated_at_ms, 2_000);

        // Switching to a new conversation clears stale session_id when none is provided.
        let switched = record_surface_conversation_state(
            &state_dir,
            "cmux:surface:1",
            ws_a.path(),
            "conv-a-2",
            None,
            3_000,
        )
        .unwrap()
        .unwrap();
        assert_eq!(switched.conversation_id, "conv-a-2");
        assert_eq!(switched.session_id, None);
        assert_eq!(switched.updated_at_ms, 3_000);

        // Verify directory layout, permissions, and absence of temp files.
        let surfaces_dir = state_dir.join("surfaces");
        let entries: Vec<String> = std::fs::read_dir(&surfaces_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].starts_with("cmux_surface_1-"));
        assert!(entries[0].ends_with(".json"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = std::fs::metadata(&surfaces_dir)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
            let file_mode = std::fs::metadata(surfaces_dir.join(&entries[0]))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(file_mode, 0o600);
        }
    }

    #[test]
    fn display_queue_enqueues_owner_only_and_drains_atomically_without_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("antigravity");

        assert!(!enqueue_display_card(&state_dir, "conv-q", "   ", 1_000).unwrap());
        assert!(enqueue_display_card(&state_dir, "conv-q", "card-1", 1_000).unwrap());
        assert!(enqueue_display_card(&state_dir, "conv-q", "card-2", 1_010).unwrap());

        let qdir = display_queue_dir(&state_dir, "conv-q").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = std::fs::metadata(&qdir).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
            for entry in std::fs::read_dir(&qdir).unwrap().flatten() {
                let file_mode = std::fs::metadata(entry.path())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777;
                assert_eq!(file_mode, 0o600);
            }
        }

        let drained = drain_display_cards(&state_dir, "conv-q").unwrap();
        assert_eq!(drained, "card-1\n\ncard-2");
        assert_eq!(drain_display_cards(&state_dir, "conv-q"), None);
    }

    #[test]
    fn record_registration_credentials_clearing_stale_title_drops_mismatched_title_only() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("antigravity");

        record_conversation_title(&state_dir, "conv-rename", "old-name", 1_000).unwrap();
        record_registration_credentials(&state_dir, "conv-rename", "old-name", "sec-old", 1_050)
            .unwrap();

        // Matching name keeps cached title intact.
        let same = record_registration_credentials_clearing_stale_title(
            &state_dir,
            "conv-rename",
            "old-name",
            "sec-old-2",
            1_100,
        )
        .unwrap()
        .unwrap();
        assert_eq!(same.title.as_deref(), Some("old-name"));
        assert_eq!(same.session_id.as_deref(), Some("old-name"));
        assert_eq!(same.session_secret.as_deref(), Some("sec-old-2"));

        // Explicit rename clears stale title while saving new credentials.
        let renamed = record_registration_credentials_clearing_stale_title(
            &state_dir,
            "conv-rename",
            "new-name",
            "sec-new",
            1_200,
        )
        .unwrap()
        .unwrap();
        assert_eq!(renamed.title, None);
        assert_eq!(renamed.session_id.as_deref(), Some("new-name"));
        assert_eq!(renamed.session_secret.as_deref(), Some("sec-new"));
    }
}
