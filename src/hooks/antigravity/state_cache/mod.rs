//! Local per-conversation state cache persistence for Antigravity hooks.

mod conversation;
mod display_queue;
mod surface;
#[cfg(test)]
mod tests;
mod transcript;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::env::{
    ENV_AGY_WRAPPED, ENV_ANTIGRAVITY_APP_DATA_DIR as CORE_ENV_ANTIGRAVITY_APP_DATA_DIR,
    ENV_ANTIGRAVITY_LS_VERSION, ENV_LAUNCH_MODE,
};
use crate::core::{Harness, SessionId, SessionSecret};
use crate::hooks::state_store::default_harness_state_dir;
use crate::util::fs::{ensure_owner_only_dir, write_owner_only_atomic};
use crate::util::xdg::non_empty_trimmed;

pub(crate) use self::conversation::record_registration_credentials_clearing_stale_title_with_mode;
pub use self::conversation::{
    AntigravityConversationState, ConversationId, ConversationStateUpdate, conversation_state_path,
    find_conversation_state_by_session_id, load_conversation_state, merge_conversation_state,
    record_conversation_title, record_registration_credentials,
    record_registration_credentials_clearing_stale_title,
    record_registration_credentials_clearing_stale_title_with_provenance,
    record_registration_credentials_with_provenance, record_resume_token_handled,
    update_conversation_state,
};
pub use self::display_queue::{display_queue_dir, drain_display_cards, enqueue_display_card};
pub use self::surface::{
    AntigravitySurfaceState, SurfaceKey, canonicalize_workspace_path,
    load_surface_conversation_state, record_surface_conversation_state,
    resolve_surface_key_from_env, resolve_surface_key_with, surface_state_path,
};
pub use self::transcript::{
    PRE_INVOCATION_DEDUPE_WINDOW_MS, TranscriptTail, inspect_transcript_tail,
    is_duplicate_pre_invocation_and_record, is_duplicate_pre_invocation_with_step_and_record,
    is_non_user_wakeup, parse_transcript_tail_lines,
};

/// Environment variable naming the Antigravity product app-data directory
/// (for example `~/.gemini/antigravity-cli` vs `~/.gemini/antigravity`).
pub const ENV_ANTIGRAVITY_APP_DATA_DIR: &str = CORE_ENV_ANTIGRAVITY_APP_DATA_DIR;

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
    default_harness_state_dir(Harness::Antigravity)
}

pub(super) fn deserialize_optional_session_id<'de, D>(
    deserializer: D,
) -> Result<Option<SessionId>, D::Error>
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

pub(super) fn deserialize_optional_session_secret<'de, D>(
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

pub(super) fn fnv1a_128(parts: &[&[u8]]) -> u128 {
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

pub(super) fn write_owner_only_json<T: Serialize>(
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
