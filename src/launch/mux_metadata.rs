//! Safe multiplexer pane metadata extraction and launch environment propagation.
//!
//! Strictly allowlists non-sensitive `cmux` and `tmux` pane identifiers so hooks and
//! launchers never copy control sockets (`CMUX_SOCKET_PATH`, `TMUX`), session secrets,
//! or auth tokens into session `metadata` or child process overrides.

use std::collections::BTreeMap;

use crate::core::MAX_SESSION_METADATA_VALUE_BYTES;
use crate::core::env::{ENV_CMUX_SURFACE_ID, ENV_CMUX_WORKSPACE_ID, ENV_TMUX_PANE};
use crate::util::xdg::non_empty_trimmed;

/// Allowlisted multiplexer environment variables mapped to session `metadata` keys.
///
/// Excludes control sockets (`CMUX_SOCKET_PATH`, `TMUX`) and any auth/API secrets.
pub const MUX_PANE_METADATA_ENV_MAP: &[(&str, &str)] = &[
    (ENV_CMUX_SURFACE_ID, "cmux_pane"),
    (ENV_CMUX_WORKSPACE_ID, "cmux_workspace"),
    (ENV_TMUX_PANE, "tmux_pane"),
];

fn normalize_safe_mux_value(raw: Option<&str>) -> Option<String> {
    let trimmed = non_empty_trimmed(raw)?;
    if trimmed.len() > MAX_SESSION_METADATA_VALUE_BYTES || trimmed.chars().any(char::is_control) {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Collects safe multiplexer pane metadata (`cmux_pane`, `cmux_workspace`, `tmux_pane`)
/// using an injectable environment lookup.
///
/// Blank values, values with control characters, oversized values, and non-allowlisted
/// environment variables (including `session_secret`, `ANTIGRAVITY_CSRF_TOKEN`, and
/// multiplexer socket paths) are omitted.
#[must_use]
pub fn collect_mux_pane_metadata_with<F>(lookup: F) -> BTreeMap<String, String>
where
    F: Fn(&str) -> Option<String>,
{
    MUX_PANE_METADATA_ENV_MAP
        .iter()
        .filter_map(|&(env_key, meta_key)| {
            let raw = lookup(env_key);
            let value = normalize_safe_mux_value(raw.as_deref())?;
            Some((meta_key.to_owned(), value))
        })
        .collect()
}

/// Collects safe multiplexer pane metadata from the current process environment.
#[must_use]
pub fn collect_mux_pane_metadata_from_env() -> BTreeMap<String, String> {
    collect_mux_pane_metadata_with(|key| std::env::var(key).ok())
}

/// Collects explicit `(ENV_VAR, value)` overrides for safe multiplexer pane identifiers
/// using an injectable environment lookup so `agentelegraph launch` can propagate pane
/// identity deterministically without copying unrelated secrets.
#[must_use]
pub fn mux_pane_env_overrides_with<F>(lookup: F) -> Vec<(String, String)>
where
    F: Fn(&str) -> Option<String>,
{
    MUX_PANE_METADATA_ENV_MAP
        .iter()
        .filter_map(|&(env_key, _)| {
            let raw = lookup(env_key);
            let value = normalize_safe_mux_value(raw.as_deref())?;
            Some((env_key.to_owned(), value))
        })
        .collect()
}

/// Collects safe multiplexer pane environment overrides from the current process environment.
#[must_use]
pub fn mux_pane_env_overrides_from_env() -> Vec<(String, String)> {
    mux_pane_env_overrides_with(|key| std::env::var(key).ok())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn collects_allowlisted_cmux_and_tmux_pane_metadata_and_ignores_secrets() {
        let env = BTreeMap::from([
            (ENV_CMUX_SURFACE_ID, "  surface:12  ".to_owned()),
            (ENV_CMUX_WORKSPACE_ID, "ws-alpha".to_owned()),
            (ENV_TMUX_PANE, "%4".to_owned()),
            ("CMUX_SOCKET_PATH", "/tmp/cmux.sock".to_owned()),
            ("TMUX", "/tmp/tmux-1000/default,123,0".to_owned()),
            ("ANTIGRAVITY_CSRF_TOKEN", "csrf-secret-xyz".to_owned()),
            ("AGENTELEGRAPH_SESSION_SECRET", "sec-secret-123".to_owned()),
        ]);

        let metadata = collect_mux_pane_metadata_with(|k| env.get(k).cloned());
        assert_eq!(
            metadata,
            BTreeMap::from([
                ("cmux_pane".to_owned(), "surface:12".to_owned()),
                ("cmux_workspace".to_owned(), "ws-alpha".to_owned()),
                ("tmux_pane".to_owned(), "%4".to_owned()),
            ])
        );

        let overrides = mux_pane_env_overrides_with(|k| env.get(k).cloned());
        assert_eq!(
            overrides,
            vec![
                (ENV_CMUX_SURFACE_ID.to_owned(), "surface:12".to_owned()),
                (ENV_CMUX_WORKSPACE_ID.to_owned(), "ws-alpha".to_owned()),
                (ENV_TMUX_PANE.to_owned(), "%4".to_owned()),
            ]
        );
    }

    #[test]
    fn omits_blank_control_char_and_oversized_pane_values() {
        let oversized = "x".repeat(MAX_SESSION_METADATA_VALUE_BYTES + 1);
        let env = BTreeMap::from([
            (ENV_CMUX_SURFACE_ID, "   ".to_owned()),
            (ENV_CMUX_WORKSPACE_ID, "ws\ninjected".to_owned()),
            (ENV_TMUX_PANE, oversized),
        ]);

        assert!(collect_mux_pane_metadata_with(|k| env.get(k).cloned()).is_empty());
        assert!(mux_pane_env_overrides_with(|k| env.get(k).cloned()).is_empty());
        assert!(collect_mux_pane_metadata_with(|_| None).is_empty());
    }
}
