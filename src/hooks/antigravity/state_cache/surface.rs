//! Per-surface, per-workspace Antigravity conversation mapping persistence.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::SessionId;
use crate::core::env::{ENV_CMUX_SURFACE_ID, ENV_TMUX_PANE};
use crate::util::xdg::{non_empty_trimmed, sanitize_filename_component};

use super::conversation::ConversationId;
use super::{deserialize_optional_session_id, fnv1a_128, write_owner_only_json};

const SURFACE_STATE_SUBDIR: &str = "surfaces";
const MAX_SURFACE_PREFIX_LEN: usize = 64;

/// Typed multiplexer surface identifier persisted as `"cmux:<id>"` or `"tmux:<pane>"`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SurfaceKey {
    Cmux(String),
    Tmux(String),
}

impl SurfaceKey {
    /// Parses a canonical `"cmux:<id>"` or `"tmux:<pane>"` surface key.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = non_empty_trimmed(Some(raw))?;
        if let Some(id) = trimmed
            .strip_prefix("cmux:")
            .and_then(|v| non_empty_trimmed(Some(v)))
        {
            return Some(Self::Cmux(id.to_owned()));
        }
        if let Some(pane) = trimmed
            .strip_prefix("tmux:")
            .and_then(|v| non_empty_trimmed(Some(v)))
        {
            return Some(Self::Tmux(pane.to_owned()));
        }
        None
    }

    /// Formats this surface key in its canonical wire string representation.
    #[must_use]
    pub fn to_wire_string(&self) -> String {
        match self {
            Self::Cmux(id) => format!("cmux:{id}"),
            Self::Tmux(pane) => format!("tmux:{pane}"),
        }
    }

    /// Maps this surface key to its safe session `metadata` `(key, value)` pair
    /// (`cmux_pane` or `tmux_pane`).
    #[must_use]
    pub fn metadata_entry(&self) -> (&'static str, &str) {
        match self {
            Self::Cmux(id) => ("cmux_pane", id.as_str()),
            Self::Tmux(pane) => ("tmux_pane", pane.as_str()),
        }
    }

    /// Returns a single-entry safe session `metadata` map for this surface key.
    #[must_use]
    pub fn to_metadata(&self) -> BTreeMap<String, String> {
        let (key, value) = self.metadata_entry();
        BTreeMap::from([(key.to_owned(), value.to_owned())])
    }
}

impl fmt::Display for SurfaceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cmux(id) => write!(f, "cmux:{id}"),
            Self::Tmux(pane) => write!(f, "tmux:{pane}"),
        }
    }
}

impl Serialize for SurfaceKey {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.to_wire_string())
    }
}

impl<'de> Deserialize<'de> for SurfaceKey {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).ok_or_else(|| {
            serde::de::Error::custom(format!(
                "invalid surface_key {raw:?}: expected `cmux:<id>` or `tmux:<pane>`"
            ))
        })
    }
}

/// Per-surface, per-workspace last Antigravity conversation mapping persisted under
/// `$XDG_STATE_HOME/agentelegraph/antigravity/surfaces/<sanitized-key>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AntigravitySurfaceState {
    pub conversation_id: ConversationId,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_session_id"
    )]
    pub session_id: Option<SessionId>,
    pub cwd: String,
    pub surface_key: SurfaceKey,
    pub updated_at_ms: i64,
}

/// Resolves a typed multiplexer surface key via an injectable env lookup:
/// - `SurfaceKey::Cmux(<CMUX_SURFACE_ID>)` when `CMUX_SURFACE_ID` is non-empty
/// - else `SurfaceKey::Tmux(<TMUX_PANE>)` when `TMUX_PANE` is non-empty
/// - else `None`
#[must_use]
pub fn resolve_surface_key_with<F>(lookup: F) -> Option<SurfaceKey>
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(surface_id) = lookup(ENV_CMUX_SURFACE_ID)
        .as_deref()
        .and_then(|v| non_empty_trimmed(Some(v)))
    {
        return Some(SurfaceKey::Cmux(surface_id.to_owned()));
    }
    if let Some(pane) = lookup(ENV_TMUX_PANE)
        .as_deref()
        .and_then(|v| non_empty_trimmed(Some(v)))
    {
        return Some(SurfaceKey::Tmux(pane.to_owned()));
    }
    None
}

/// Resolves the active multiplexer surface key from the process environment.
#[must_use]
pub fn resolve_surface_key_from_env() -> Option<SurfaceKey> {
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

/// Resolves the deterministic, sanitized per-surface state file path under
/// `<state_dir>/surfaces/<sanitized-surface>-<hash>.json`.
#[must_use]
pub fn surface_state_path(
    state_dir: &Path,
    surface_key: &SurfaceKey,
    cwd: &Path,
) -> Option<PathBuf> {
    let wire_surface = surface_key.to_wire_string();
    let canonical_cwd = canonicalize_workspace_path(cwd)?;
    let prefix_full = sanitize_filename_component(&wire_surface)?;
    let prefix = if prefix_full.len() > MAX_SURFACE_PREFIX_LEN {
        &prefix_full[..MAX_SURFACE_PREFIX_LEN]
    } else {
        prefix_full.as_str()
    };
    let digest = fnv1a_128(&[wire_surface.as_bytes(), canonical_cwd.as_bytes()]);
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
    surface_key: &SurfaceKey,
    cwd: &Path,
) -> Option<AntigravitySurfaceState> {
    let canonical_cwd = canonicalize_workspace_path(cwd)?;
    let path = surface_state_path(state_dir, surface_key, cwd)?;
    let contents = std::fs::read_to_string(path).ok()?;
    let state = serde_json::from_str::<AntigravitySurfaceState>(&contents).ok()?;
    if &state.surface_key != surface_key || state.cwd != canonical_cwd {
        return None;
    }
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
    surface_key: &SurfaceKey,
    cwd: &Path,
    conversation_id: &str,
    session_id: Option<&str>,
    now_ms: i64,
) -> Result<Option<AntigravitySurfaceState>, std::io::Error> {
    let (Some(canonical_cwd), Some(clean_conv_id)) = (
        canonicalize_workspace_path(cwd),
        ConversationId::parse(conversation_id),
    ) else {
        return Ok(None);
    };
    let Some(path) = surface_state_path(state_dir, surface_key, cwd) else {
        return Ok(None);
    };
    let existing = load_surface_conversation_state(state_dir, surface_key, cwd);
    let merged_session_id = session_id
        .and_then(|raw| SessionId::parse(raw).ok())
        .or_else(|| {
            existing
                .filter(|prev| prev.conversation_id == clean_conv_id)
                .and_then(|prev| prev.session_id)
        });

    let record = AntigravitySurfaceState {
        conversation_id: clean_conv_id,
        session_id: merged_session_id,
        cwd: canonical_cwd,
        surface_key: surface_key.clone(),
        updated_at_ms: now_ms,
    };

    let surfaces_dir = state_dir.join(SURFACE_STATE_SUBDIR);
    write_owner_only_json(&[state_dir, &surfaces_dir], &path, &record)?;
    Ok(Some(record))
}
