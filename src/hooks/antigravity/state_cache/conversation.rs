//! Per-conversation Antigravity state cache persistence.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::{SessionId, SessionSecret};
use crate::util::xdg::{non_empty_trimmed, sanitize_filename_component};

use super::{
    AntigravityHostRuntime, deserialize_optional_session_id, deserialize_optional_session_secret,
    write_owner_only_json,
};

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
