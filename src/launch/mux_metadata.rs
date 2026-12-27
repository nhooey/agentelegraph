//! Safe multiplexer pane metadata extraction and launch environment propagation.
//!
//! Strictly allowlists non-sensitive `tmux` pane identifiers so hooks and
//! launchers never copy control sockets (`TMUX`), session secrets,
//! or auth tokens into session `metadata` or child process overrides.

use std::collections::BTreeMap;

use crate::core::env::ENV_TMUX_PANE;
use crate::core::normalize_safe_metadata_value;

/// Allowlisted multiplexer environment variables mapped to session `metadata` keys.
///
/// Excludes control sockets (`TMUX`) and any auth/API secrets.
pub const MUX_PANE_METADATA_ENV_MAP: &[(&str, &str)] = &[(ENV_TMUX_PANE, "tmux_pane")];

/// Collects safe multiplexer pane metadata (`tmux_pane`)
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
            let value = normalize_safe_metadata_value(raw.as_deref())?;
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
            let value = normalize_safe_metadata_value(raw.as_deref())?;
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
    fn collects_allowlisted_tmux_pane_metadata_and_ignores_secrets() {
        let env = BTreeMap::from([
            (ENV_TMUX_PANE, "  %4  ".to_owned()),
            ("TMUX", "/tmp/tmux-1000/default,123,0".to_owned()),
            ("ANTIGRAVITY_CSRF_TOKEN", "csrf-secret-xyz".to_owned()),
            ("AGENTELEGRAPH_SESSION_SECRET", "sec-secret-123".to_owned()),
        ]);

        let metadata = collect_mux_pane_metadata_with(|k| env.get(k).cloned());
        assert_eq!(
            metadata,
            BTreeMap::from([("tmux_pane".to_owned(), "%4".to_owned())])
        );

        let overrides = mux_pane_env_overrides_with(|k| env.get(k).cloned());
        assert_eq!(overrides, vec![(ENV_TMUX_PANE.to_owned(), "%4".to_owned())]);
    }

    #[test]
    fn omits_blank_control_char_and_oversized_pane_values() {
        let oversized = "x".repeat(crate::core::MAX_SESSION_METADATA_VALUE_BYTES + 1);
        for invalid in ["   ".to_owned(), "%4\ninjected".to_owned(), oversized] {
            let env = BTreeMap::from([(ENV_TMUX_PANE, invalid)]);
            assert!(collect_mux_pane_metadata_with(|k| env.get(k).cloned()).is_empty());
            assert!(mux_pane_env_overrides_with(|k| env.get(k).cloned()).is_empty());
        }
        assert!(collect_mux_pane_metadata_with(|_| None).is_empty());
    }
}
