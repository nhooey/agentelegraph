//! Local per-conversation state cache persistence for Antigravity hooks.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::env::{
    ENV_AGY_WRAPPED, ENV_ANTIGRAVITY_APP_DATA_DIR as CORE_ENV_ANTIGRAVITY_APP_DATA_DIR,
    ENV_ANTIGRAVITY_LS_VERSION, ENV_CMUX_SURFACE_ID, ENV_LAUNCH_MODE, ENV_TMUX_PANE,
};
use crate::core::{SessionId, SessionSecret};
use crate::util::fs::{ensure_owner_only_dir, write_owner_only_atomic};
use crate::util::xdg::{app_state_dir, non_empty_trimmed, sanitize_filename_component};

const SURFACE_STATE_SUBDIR: &str = "surfaces";
const PRE_INVOCATION_DEDUPE_SUBDIR: &str = "pre-invocation";
const DISPLAY_QUEUE_SUBDIR: &str = "display";
/// Environment variable naming the Antigravity product app-data directory
/// (for example `~/.gemini/antigravity-cli` vs `~/.gemini/antigravity`).
pub const ENV_ANTIGRAVITY_APP_DATA_DIR: &str = CORE_ENV_ANTIGRAVITY_APP_DATA_DIR;
/// Per-turn deduplication window in milliseconds for identical `(conversationId, prompt)` pairs
/// when transcript step indices are unavailable.
pub const PRE_INVOCATION_DEDUPE_WINDOW_MS: i64 = 60_000;
const TRANSCRIPT_TAIL_WINDOWS: [u64; 3] = [65_536, 262_144, 1_048_576];
const MAX_SURFACE_PREFIX_LEN: usize = 64;
const FNV1A_128_OFFSET_BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
const FNV1A_128_PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;

/// Identifies which Antigravity host runtime owns a persisted conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AntigravityHostRuntime {
    Cli,
    App,
    Ide,
}

fn path_has_segment(path: &str, segment: &str) -> bool {
    Path::new(path)
        .components()
        .any(|component| component.as_os_str().to_str() == Some(segment))
}

/// Classifies the active Antigravity host runtime (`cli`, `app`, or `ide`) from
/// environment variables and/or hook payload `transcriptPath`.
#[must_use]
pub fn detect_antigravity_host_runtime(
    ls_version: Option<&str>,
    app_data_dir: Option<&str>,
    transcript_path: Option<&str>,
    agy_wrapped: Option<&str>,
    launch_mode: Option<&str>,
) -> Option<AntigravityHostRuntime> {
    let clean_version = non_empty_trimmed(ls_version);
    let clean_app_data = non_empty_trimmed(app_data_dir);
    let clean_transcript = non_empty_trimmed(transcript_path);
    let is_cli = clean_version
        .is_some_and(|v| v.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("cli-")))
        || clean_app_data.is_some_and(|p| path_has_segment(p, "antigravity-cli"))
        || clean_transcript.is_some_and(|p| path_has_segment(p, "antigravity-cli"))
        || non_empty_trimmed(agy_wrapped) == Some("1")
        || non_empty_trimmed(launch_mode).is_some();
    if is_cli {
        return Some(AntigravityHostRuntime::Cli);
    }

    let is_ide = clean_app_data.is_some_and(|p| path_has_segment(p, "antigravity-ide"))
        || clean_transcript.is_some_and(|p| path_has_segment(p, "antigravity-ide"));
    if is_ide {
        return Some(AntigravityHostRuntime::Ide);
    }

    let is_app = clean_app_data.is_some_and(|p| path_has_segment(p, "antigravity"))
        || clean_transcript.is_some_and(|p| path_has_segment(p, "antigravity"))
        || clean_version.is_some();
    if is_app {
        return Some(AntigravityHostRuntime::App);
    }

    None
}

/// Resolves [`AntigravityHostRuntime`] using an injectable environment lookup and
/// optional hook payload `transcript_path`.
#[must_use]
pub fn detect_antigravity_host_runtime_with<F>(
    lookup: F,
    transcript_path: Option<&str>,
) -> Option<AntigravityHostRuntime>
where
    F: Fn(&str) -> Option<String>,
{
    let ls_version = lookup(ENV_ANTIGRAVITY_LS_VERSION);
    let app_data_dir = lookup(ENV_ANTIGRAVITY_APP_DATA_DIR);
    let agy_wrapped = lookup(ENV_AGY_WRAPPED);
    let launch_mode = lookup(ENV_LAUNCH_MODE);
    detect_antigravity_host_runtime(
        ls_version.as_deref(),
        app_data_dir.as_deref(),
        transcript_path,
        agy_wrapped.as_deref(),
        launch_mode.as_deref(),
    )
}

/// Resolves [`AntigravityHostRuntime`] from the current process environment and
/// optional hook payload `transcript_path`.
#[must_use]
pub fn detect_antigravity_host_runtime_from_env(
    transcript_path: Option<&str>,
) -> Option<AntigravityHostRuntime> {
    detect_antigravity_host_runtime_with(|key| std::env::var(key).ok(), transcript_path)
}

/// Reads `ANTIGRAVITY_APP_DATA_DIR` from the current process environment when non-empty.
#[must_use]
pub fn antigravity_app_data_dir_from_env() -> Option<String> {
    let raw = std::env::var(ENV_ANTIGRAVITY_APP_DATA_DIR).ok();
    non_empty_trimmed(raw.as_deref()).map(ToOwned::to_owned)
}

/// Resolves `$XDG_STATE_HOME/agentelegraph/antigravity`
/// (falling back to `$HOME/.local/state/agentelegraph/antigravity`).
pub fn default_state_dir() -> Option<PathBuf> {
    app_state_dir().map(|dir| dir.join("antigravity"))
}

/// Validated non-empty Antigravity conversation identifier.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct ConversationId(String);

impl ConversationId {
    /// Parses a non-empty trimmed Antigravity conversation identifier.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = non_empty_trimmed(Some(raw))?;
        if trimmed.chars().any(char::is_control) {
            return None;
        }
        Some(Self(trimmed.to_owned()))
    }

    /// Returns the canonical string slice for this conversation ID.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ConversationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for ConversationId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl PartialEq<str> for ConversationId {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl PartialEq<&str> for ConversationId {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl<'de> Deserialize<'de> for ConversationId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).ok_or_else(|| {
            serde::de::Error::custom("conversation_id must be non-empty without control characters")
        })
    }
}

fn deserialize_optional_session_id<'de, D>(deserializer: D) -> Result<Option<SessionId>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(deserializer)?;
    match raw.as_deref().and_then(|s| non_empty_trimmed(Some(s))) {
        Some(clean) => SessionId::parse(clean)
            .map(Some)
            .map_err(serde::de::Error::custom),
        None => Ok(None),
    }
}

fn deserialize_optional_session_secret<'de, D>(
    deserializer: D,
) -> Result<Option<SessionSecret>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(deserializer)?;
    match raw.as_deref().and_then(|s| non_empty_trimmed(Some(s))) {
        Some(clean) => SessionSecret::parse(clean)
            .map(Some)
            .map_err(serde::de::Error::custom),
        None => Ok(None),
    }
}

/// Per-conversation local state persisted under
/// `$XDG_STATE_HOME/agentelegraph/antigravity/<conversation_id>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AntigravityConversationState {
    pub conversation_id: ConversationId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_session_id"
    )]
    pub session_id: Option<SessionId>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_session_secret"
    )]
    pub session_secret: Option<SessionSecret>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_resume_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_runtime: Option<AntigravityHostRuntime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_data_dir: Option<String>,
    pub updated_at_ms: i64,
}

/// Partial update merged into an existing [`AntigravityConversationState`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConversationStateUpdate<'a> {
    pub title: Option<&'a str>,
    pub session_id: Option<&'a str>,
    pub session_secret: Option<&'a str>,
    pub host_runtime: Option<AntigravityHostRuntime>,
    pub app_data_dir: Option<&'a str>,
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
    let conv_id = ConversationId::parse(conversation_id)?;
    let title = non_empty_trimmed(update.title)
        .map(ToOwned::to_owned)
        .or_else(|| existing.as_ref().and_then(|s| s.title.clone()));
    let session_id = update
        .session_id
        .and_then(|raw| SessionId::parse(raw).ok())
        .or_else(|| existing.as_ref().and_then(|s| s.session_id.clone()));
    let session_secret = update
        .session_secret
        .and_then(|raw| SessionSecret::parse(raw).ok())
        .or_else(|| existing.as_ref().and_then(|s| s.session_secret.clone()));

    let last_resume_token = existing.as_ref().and_then(|s| s.last_resume_token.clone());
    let host_runtime = update
        .host_runtime
        .or_else(|| existing.as_ref().and_then(|s| s.host_runtime));
    let app_data_dir = non_empty_trimmed(update.app_data_dir)
        .map(ToOwned::to_owned)
        .or_else(|| existing.as_ref().and_then(|s| s.app_data_dir.clone()));

    Some(AntigravityConversationState {
        conversation_id: conv_id,
        title,
        session_id,
        session_secret,
        last_resume_token,
        host_runtime,
        app_data_dir,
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
        let matches_id = state.session_id.as_ref().map(SessionId::as_str) == Some(target);
        let has_secret = state.session_secret.is_some();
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
    write_owner_only_json(&[state_dir], &path, &merged)?;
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
            ..ConversationStateUpdate::default()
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
    record_registration_credentials_with_provenance(
        state_dir,
        conversation_id,
        session_id,
        session_secret,
        None,
        None,
        now_ms,
    )
}

/// Persists `session_id`, `session_secret`, and optional host runtime provenance
/// (`host_runtime`, `app_data_dir`) in one atomic update.
pub fn record_registration_credentials_with_provenance(
    state_dir: &Path,
    conversation_id: &str,
    session_id: &str,
    session_secret: &str,
    host_runtime: Option<AntigravityHostRuntime>,
    app_data_dir: Option<&str>,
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
            host_runtime,
            app_data_dir,
        },
        now_ms,
    )
}

/// Persists `session_id` and `session_secret` from an explicit rename pre-registration,
/// clearing any cached `title` that differs from `session_id` so parallel `wait`
/// `PreToolUse` hooks do not enforce a stale previous title before `session-title --set` runs.
pub fn record_registration_credentials_clearing_stale_title(
    state_dir: &Path,
    conversation_id: &str,
    session_id: &str,
    session_secret: &str,
    now_ms: i64,
) -> Result<Option<AntigravityConversationState>, std::io::Error> {
    record_registration_credentials_clearing_stale_title_with_provenance(
        state_dir,
        conversation_id,
        session_id,
        session_secret,
        None,
        None,
        now_ms,
    )
}

/// Variant of [`record_registration_credentials_clearing_stale_title`] that also
/// records `host_runtime` and `app_data_dir` in the same atomic write.
pub fn record_registration_credentials_clearing_stale_title_with_provenance(
    state_dir: &Path,
    conversation_id: &str,
    session_id: &str,
    session_secret: &str,
    host_runtime: Option<AntigravityHostRuntime>,
    app_data_dir: Option<&str>,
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
            host_runtime,
            app_data_dir,
        },
        now_ms,
    ) else {
        return Ok(None);
    };
    write_owner_only_json(&[state_dir], &path, &merged)?;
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
    write_owner_only_json(&[state_dir], &path, &merged)?;
    Ok(Some(merged))
}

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

/// Summary extracted from the tail of an Antigravity `transcript.jsonl` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptTail {
    /// Highest `step_index` observed in the transcript tail.
    pub last_step_index: u64,
    /// `type` of the most recent step whose `source` is not `"SYSTEM_SDK"`
    /// (skipping hook-injected steps).
    pub last_non_sdk_type: Option<String>,
    /// `step_index` of the most recent `"USER_INPUT"` step visible in the tail.
    pub last_user_step_index: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct TranscriptStepHeader {
    step_index: u64,
    #[serde(default)]
    source: Option<String>,
    #[serde(default, rename = "type")]
    step_type: Option<String>,
}

/// Parses complete JSONL step records from the tail of a `transcript.jsonl` byte slice.
///
/// When `started_at_bof` is `false`, the leading slice before the first `\n` is skipped
/// because seeking into the middle of a file lands inside a partial line.
#[must_use]
pub fn parse_transcript_tail_lines(
    tail_bytes: &[u8],
    started_at_bof: bool,
) -> Option<TranscriptTail> {
    let slice = if started_at_bof {
        tail_bytes
    } else {
        let first_nl = tail_bytes.iter().position(|&b| b == b'\n')?;
        tail_bytes.get(first_nl + 1..)?
    };

    let mut last_step_index: Option<u64> = None;
    let mut last_non_sdk_type: Option<String> = None;
    let mut last_user_step_index: Option<u64> = None;

    for raw_line in slice.split(|&b| b == b'\n') {
        let trimmed = raw_line.trim_ascii();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(header) = serde_json::from_slice::<TranscriptStepHeader>(trimmed) else {
            continue;
        };
        last_step_index = Some(header.step_index);
        if header.source.as_deref() != Some("SYSTEM_SDK") {
            last_non_sdk_type = header.step_type.clone();
        }
        if header.step_type.as_deref() == Some("USER_INPUT") {
            last_user_step_index = Some(header.step_index);
        }
    }

    Some(TranscriptTail {
        last_step_index: last_step_index?,
        last_non_sdk_type,
        last_user_step_index,
    })
}

/// Reads the tail of an Antigravity `transcript.jsonl` file using bounded backward
/// seeks (up to 1 MiB) and extracts [`TranscriptTail`] metadata.
#[must_use]
pub fn inspect_transcript_tail(path: &Path) -> Option<TranscriptTail> {
    let mut file = std::fs::File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    if file_len == 0 {
        return None;
    }

    for window in TRANSCRIPT_TAIL_WINDOWS {
        let offset = file_len.saturating_sub(window);
        if file.seek(SeekFrom::Start(offset)).is_err() {
            return None;
        }
        let mut buf = Vec::new();
        if file.read_to_end(&mut buf).is_err() {
            return None;
        }
        if let Some(tail) = parse_transcript_tail_lines(&buf, offset == 0) {
            return Some(tail);
        }
        if offset == 0 {
            break;
        }
    }
    None
}

/// Returns `true` when `tail` proves the current `PreInvocation` turn was woken by a
/// non-user event (such as a completed background `wait` task or scheduled
/// timer) rather than a new `USER_INPUT` step.
#[must_use]
pub fn is_non_user_wakeup(tail: &TranscriptTail, initial_num_steps: Option<u64>) -> bool {
    tail.last_non_sdk_type
        .as_deref()
        .is_some_and(|step_type| step_type != "USER_INPUT")
        && initial_num_steps.is_none_or(|steps| tail.last_step_index.saturating_add(1) >= steps)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PreInvocationDedupeRecord {
    prompt_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    user_step_index: Option<u64>,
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
    is_duplicate_pre_invocation_with_step_and_record(
        state_dir,
        conversation_id,
        prompt,
        None,
        now_ms,
    )
}

/// Step-aware variant of [`is_duplicate_pre_invocation_and_record`].
///
/// - When both the persisted record and the current invocation supply a `user_step_index`,
///   matching indices always deduplicate (regardless of elapsed wall-clock time) and distinct
///   indices always proceed (even within 60 seconds, such as after `/rename`).
/// - When either side lacks `user_step_index`, falls back to the `(prompt_hash, 60s)` window
///   and backfills `user_step_index` when available so later wakeups remain deduplicated.
pub fn is_duplicate_pre_invocation_with_step_and_record(
    state_dir: &Path,
    conversation_id: &str,
    prompt: &str,
    user_step_index: Option<u64>,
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

    let write_record = |record: &PreInvocationDedupeRecord| {
        if ensure_owner_only_dir(state_dir).is_ok()
            && ensure_owner_only_dir(&dedupe_dir).is_ok()
            && let Ok(payload) = serde_json::to_vec(record)
        {
            let _ = write_owner_only_atomic(&path, &payload);
        }
    };

    if let Ok(contents) = std::fs::read_to_string(&path)
        && let Ok(existing) = serde_json::from_str::<PreInvocationDedupeRecord>(&contents)
    {
        match (existing.user_step_index, user_step_index) {
            (Some(prev_step), Some(curr_step)) => {
                if prev_step == curr_step {
                    return true;
                }
            }
            _ => {
                let age_ms = now_ms.saturating_sub(existing.handled_at_ms);
                if existing.prompt_hash == prompt_hash
                    && (0..=PRE_INVOCATION_DEDUPE_WINDOW_MS).contains(&age_ms)
                {
                    if existing.user_step_index.is_none() && user_step_index.is_some() {
                        write_record(&PreInvocationDedupeRecord {
                            prompt_hash,
                            user_step_index,
                            handled_at_ms: existing.handled_at_ms,
                        });
                    }
                    return true;
                }
            }
        }
    }

    write_record(&PreInvocationDedupeRecord {
        prompt_hash,
        user_step_index,
        handled_at_ms: now_ms,
    });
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
    for dir in [state_dir, display_root.as_path(), queue_dir.as_path()] {
        ensure_owner_only_dir(dir)?;
    }

    let ts = u64::try_from(now_ms.max(0)).unwrap_or(0);
    let filename = format!("{ts:016}-{}.md", uuid::Uuid::new_v4().simple());
    let final_path = queue_dir.join(filename);
    write_owner_only_atomic(&final_path, trimmed.as_bytes())?;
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
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("card");
        let claim_path = queue_dir.join(format!(
            ".{stem}.{}.claiming",
            uuid::Uuid::new_v4().simple()
        ));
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

fn write_owner_only_json<T: Serialize>(
    dirs: &[&Path],
    path: &Path,
    value: &T,
) -> Result<(), std::io::Error> {
    for dir in dirs {
        ensure_owner_only_dir(dir)?;
    }
    let payload = serde_json::to_string_pretty(value)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    write_owner_only_atomic(path, payload.as_bytes())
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
                conversation_id: ConversationId::parse("conv-abc-123").unwrap(),
                title: Some("agy-main".to_owned()),
                session_id: None,
                session_secret: None,
                last_resume_token: None,
                host_runtime: None,
                app_data_dir: None,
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
        assert_eq!(
            second.session_id.as_ref().map(SessionId::as_str),
            Some("agy-main")
        );
        assert_eq!(
            second.session_secret.as_ref().map(SessionSecret::as_str),
            Some("sec-top-secret")
        );
        assert_eq!(second.updated_at_ms, 2_000);

        // 3. Subsequent title rename preserves cached session_id and session_secret.
        let third = record_conversation_title(&state_dir, "conv-abc-123", "agy-renamed", 3_000)
            .unwrap()
            .unwrap();
        assert_eq!(third.title.as_deref(), Some("agy-renamed"));
        assert_eq!(
            third.session_id.as_ref().map(SessionId::as_str),
            Some("agy-main")
        );
        assert_eq!(
            third.session_secret.as_ref().map(SessionSecret::as_str),
            Some("sec-top-secret")
        );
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
            resolve_surface_key_with(|k| both.get(k).cloned()),
            Some(SurfaceKey::Cmux("surface:7".to_owned()))
        );

        let tmux_only = BTreeMap::from([
            (ENV_CMUX_SURFACE_ID, "   ".to_owned()),
            (ENV_TMUX_PANE, " %42 ".to_owned()),
        ]);
        assert_eq!(
            resolve_surface_key_with(|k| tmux_only.get(k).cloned()),
            Some(SurfaceKey::Tmux("%42".to_owned()))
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
        let cmux_1 = SurfaceKey::Cmux("surface:1".to_owned());
        let tmux_1 = SurfaceKey::Tmux("%1".to_owned());

        let rec_a = record_surface_conversation_state(
            &state_dir,
            &cmux_1,
            ws_a.path(),
            "conv-a-1",
            Some("sess-a"),
            1_000,
        )
        .unwrap()
        .unwrap();
        assert_eq!(rec_a.conversation_id, "conv-a-1");
        assert_eq!(
            rec_a.session_id.as_ref().map(SessionId::as_str),
            Some("sess-a")
        );
        assert_eq!(rec_a.surface_key, cmux_1);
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
            load_surface_conversation_state(&state_dir, &cmux_1, ws_a.path()),
            Some(rec_a.clone())
        );
        assert_eq!(
            load_surface_conversation_state(&state_dir, &cmux_1, ws_b.path()),
            None
        );
        assert_eq!(
            load_surface_conversation_state(&state_dir, &tmux_1, ws_a.path()),
            None
        );

        // Updating the same conversation without a session_id preserves the previous session_id.
        let updated_same = record_surface_conversation_state(
            &state_dir,
            &cmux_1,
            ws_a.path(),
            "conv-a-1",
            None,
            2_000,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            updated_same.session_id.as_ref().map(SessionId::as_str),
            Some("sess-a")
        );
        assert_eq!(updated_same.updated_at_ms, 2_000);

        // Switching to a new conversation clears stale session_id when none is provided.
        let switched = record_surface_conversation_state(
            &state_dir,
            &cmux_1,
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
        assert_eq!(
            same.session_id.as_ref().map(SessionId::as_str),
            Some("old-name")
        );
        assert_eq!(
            same.session_secret.as_ref().map(SessionSecret::as_str),
            Some("sec-old-2")
        );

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
        assert_eq!(
            renamed.session_id.as_ref().map(SessionId::as_str),
            Some("new-name")
        );
        assert_eq!(
            renamed.session_secret.as_ref().map(SessionSecret::as_str),
            Some("sec-new")
        );
    }

    #[test]
    fn conversation_and_surface_state_preserve_legacy_json_compatibility() {
        let legacy_conv_json = r#"{
            "conversation_id": "conv-legacy-1",
            "title": "agy-legacy",
            "session_id": "agy-legacy",
            "session_secret": "sec-legacy",
            "host_runtime": "cli",
            "updated_at_ms": 4200
        }"#;
        let parsed_conv: AntigravityConversationState =
            serde_json::from_str(legacy_conv_json).unwrap();
        assert_eq!(parsed_conv.conversation_id, "conv-legacy-1");
        assert_eq!(
            parsed_conv.session_id.as_ref().map(SessionId::as_str),
            Some("agy-legacy")
        );
        assert_eq!(
            parsed_conv
                .session_secret
                .as_ref()
                .map(SessionSecret::as_str),
            Some("sec-legacy")
        );
        let round_tripped_conv: serde_json::Value = serde_json::to_value(&parsed_conv).unwrap();
        assert_eq!(round_tripped_conv["conversation_id"], "conv-legacy-1");
        assert_eq!(round_tripped_conv["session_id"], "agy-legacy");
        assert_eq!(round_tripped_conv["session_secret"], "sec-legacy");

        // Blank optional session_id/session_secret in legacy JSON normalize cleanly to None.
        let blank_optional_json = r#"{
            "conversation_id": "conv-blank-opt",
            "session_id": "   ",
            "session_secret": "",
            "updated_at_ms": 4300
        }"#;
        let parsed_blank: AntigravityConversationState =
            serde_json::from_str(blank_optional_json).unwrap();
        assert_eq!(parsed_blank.session_id, None);
        assert_eq!(parsed_blank.session_secret, None);

        // SurfaceKey preserves exact "cmux:..." / "tmux:..." wire representation.
        let legacy_surface_json = r#"{
            "conversation_id": "conv-surf-1",
            "session_id": "agy-surf",
            "cwd": "/repo",
            "surface_key": "cmux:surface:42",
            "updated_at_ms": 5000
        }"#;
        let parsed_surface: AntigravitySurfaceState =
            serde_json::from_str(legacy_surface_json).unwrap();
        assert_eq!(
            parsed_surface.surface_key,
            SurfaceKey::Cmux("surface:42".to_owned())
        );
        let serialized_surface: serde_json::Value = serde_json::to_value(&parsed_surface).unwrap();
        assert_eq!(serialized_surface["surface_key"], "cmux:surface:42");

        let tmux_key = SurfaceKey::Tmux("%7".to_owned());
        assert_eq!(serde_json::to_string(&tmux_key).unwrap(), "\"tmux:%7\"");
        assert_eq!(
            serde_json::from_str::<SurfaceKey>("\"tmux:%7\"").unwrap(),
            tmux_key
        );
        assert!(serde_json::from_str::<SurfaceKey>("\"unknown:1\"").is_err());
        assert!(serde_json::from_str::<SurfaceKey>("\"cmux:   \"").is_err());
    }

    #[test]
    fn detect_antigravity_host_runtime_distinguishes_cli_app_and_ide() {
        assert_eq!(
            detect_antigravity_host_runtime(Some("cli-1.5.26"), None, None, None, None),
            Some(AntigravityHostRuntime::Cli)
        );
        assert_eq!(
            detect_antigravity_host_runtime(
                None,
                Some("/Users/dev/.gemini/antigravity-cli"),
                None,
                None,
                None,
            ),
            Some(AntigravityHostRuntime::Cli)
        );
        assert_eq!(
            detect_antigravity_host_runtime(
                None,
                None,
                Some(
                    "/Users/dev/.gemini/antigravity-cli/brain/c1/.system_generated/logs/transcript.jsonl"
                ),
                None,
                None,
            ),
            Some(AntigravityHostRuntime::Cli)
        );
        assert_eq!(
            detect_antigravity_host_runtime(None, None, None, Some("1"), None),
            Some(AntigravityHostRuntime::Cli)
        );
        assert_eq!(
            detect_antigravity_host_runtime(
                None,
                Some("/Users/dev/.gemini/antigravity-ide"),
                None,
                None,
                None,
            ),
            Some(AntigravityHostRuntime::Ide)
        );
        assert_eq!(
            detect_antigravity_host_runtime(
                Some("1.5.26"),
                Some("/Users/dev/.gemini/antigravity"),
                None,
                None,
                None,
            ),
            Some(AntigravityHostRuntime::App)
        );
        assert_eq!(
            detect_antigravity_host_runtime(None, None, None, None, None),
            None
        );
    }

    #[test]
    fn transcript_tail_and_step_dedupe_suppress_non_user_wakeups_and_allow_new_user_turns() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("antigravity");
        let transcript = dir.path().join("transcript.jsonl");

        // 1. Fresh USER_INPUT step 0 -> not a non-user wakeup; first call proceeds, repeat deduplicates.
        crate::util::fs::write_atomic(
            &transcript,
            b"{\"step_index\":0,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\"}\n",
        )
        .unwrap();
        let tail0 = inspect_transcript_tail(&transcript).unwrap();
        assert_eq!(tail0.last_step_index, 0);
        assert_eq!(tail0.last_non_sdk_type.as_deref(), Some("USER_INPUT"));
        assert_eq!(tail0.last_user_step_index, Some(0));
        assert!(!is_non_user_wakeup(&tail0, Some(1)));

        // SessionStart before transcript flush (user_step_index = None) followed by PreInvocation (Some(0)).
        assert!(!is_duplicate_pre_invocation_with_step_and_record(
            &state_dir,
            "conv-wake",
            "/agentelegraph register",
            None,
            1_000,
        ));
        assert!(is_duplicate_pre_invocation_with_step_and_record(
            &state_dir,
            "conv-wake",
            "/agentelegraph register",
            Some(0),
            1_050,
        ));
        // Even 15 minutes later (> 60s window), same user_step_index = 0 still deduplicates.
        assert!(is_duplicate_pre_invocation_with_step_and_record(
            &state_dir,
            "conv-wake",
            "/agentelegraph register",
            Some(0),
            1_000_000,
        ));

        // 2. After PLANNER_RESPONSE (step 5), a timer or task wakeup at initialNumSteps=6 is detected.
        crate::util::fs::write_atomic(
            &transcript,
            concat!(
                "{\"step_index\":0,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\"}\n",
                "{\"step_index\":1,\"source\":\"SYSTEM_SDK\",\"type\":\"SYSTEM_MESSAGE\"}\n",
                "{\"step_index\":5,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\"}\n",
            )
            .as_bytes(),
        )
        .unwrap();
        let tail5 = inspect_transcript_tail(&transcript).unwrap();
        assert_eq!(tail5.last_step_index, 5);
        assert_eq!(tail5.last_non_sdk_type.as_deref(), Some("PLANNER_RESPONSE"));
        assert_eq!(tail5.last_user_step_index, Some(0));
        assert!(is_non_user_wakeup(&tail5, Some(6)));

        // 3. A brand-new USER_INPUT at step 10 (even within 5s, with identical prompt) proceeds!
        crate::util::fs::write_atomic(
            &transcript,
            concat!(
                "{\"step_index\":5,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\"}\n",
                "{\"step_index\":10,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\"}\n",
                "{\"step_index\":11,\"source\":\"SYSTEM_SDK\",\"type\":\"SYSTEM_MESSAGE\"}\n",
            )
            .as_bytes(),
        )
        .unwrap();
        let tail10 = inspect_transcript_tail(&transcript).unwrap();
        assert_eq!(tail10.last_non_sdk_type.as_deref(), Some("USER_INPUT"));
        assert_eq!(tail10.last_user_step_index, Some(10));
        assert!(!is_non_user_wakeup(&tail10, Some(12)));
        assert!(!is_duplicate_pre_invocation_with_step_and_record(
            &state_dir,
            "conv-wake",
            "/agentelegraph register",
            Some(10),
            2_000,
        ));
    }

    #[test]
    fn surface_key_maps_to_safe_pane_metadata_entries() {
        let cmux = SurfaceKey::Cmux("surface:42".to_owned());
        assert_eq!(cmux.metadata_entry(), ("cmux_pane", "surface:42"));
        assert_eq!(
            cmux.to_metadata(),
            BTreeMap::from([("cmux_pane".to_owned(), "surface:42".to_owned())])
        );

        let tmux = SurfaceKey::Tmux("%7".to_owned());
        assert_eq!(tmux.metadata_entry(), ("tmux_pane", "%7"));
        assert_eq!(
            tmux.to_metadata(),
            BTreeMap::from([("tmux_pane".to_owned(), "%7".to_owned())])
        );
    }
}
