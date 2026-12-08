//! Pure-`std` XDG Base Directory resolution and non-empty environment lookup helpers.
//!
//! Intentionally avoids the `dirs` crate so macOS preserves the `$XDG_CONFIG_HOME`,
//! `$XDG_CACHE_HOME`, `$XDG_STATE_HOME`, and `~/.config` / `~/.cache` / `~/.local/state`
//! contract rather than resolving to `~/Library/Application Support`.

use std::path::{Path, PathBuf};

/// Application subdirectory name under XDG base directories.
pub const APP_DIR_NAME: &str = "agentelegraph";

/// Trims an optional raw value, returning `None` when absent or whitespace-only.
pub fn non_empty_trimmed(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

/// Sanitizes an arbitrary identifier into a safe single-component filename stem.
///
/// Keeps ASCII alphanumerics, `-`, and `_`, replaces all other characters with `_`,
/// and returns `None` when the trimmed input is empty or sanitizes to only underscores.
pub fn sanitize_filename_component(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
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
    Some(sanitized)
}

/// Reads an environment variable via `lookup`, returning `None` when absent or whitespace-only.
pub fn read_non_empty_env_with<F>(name: &str, lookup: F) -> Option<String>
where
    F: FnOnce(&str) -> Option<String>,
{
    let raw = lookup(name)?;
    non_empty_trimmed(Some(raw.as_str())).map(ToOwned::to_owned)
}

/// Reads an environment variable from the process environment, returning `None` when absent
/// or whitespace-only.
pub fn read_non_empty_env(name: &str) -> Option<String> {
    read_non_empty_env_with(name, |key| std::env::var(key).ok())
}

fn resolve_xdg_base_dir(
    xdg_dir: Option<&str>,
    home_dir: Option<&Path>,
    home_fallback_segments: &[&str],
) -> Option<PathBuf> {
    if let Some(xdg) = non_empty_trimmed(xdg_dir) {
        return Some(PathBuf::from(xdg));
    }
    let home = home_dir
        .filter(|p| !p.as_os_str().is_empty() && p.to_str().is_none_or(|s| !s.trim().is_empty()))?;
    Some(
        home_fallback_segments
            .iter()
            .fold(home.to_path_buf(), |acc, seg| acc.join(seg)),
    )
}

/// Resolves `$XDG_CONFIG_HOME` (falling back to `$HOME/.config`).
pub fn resolve_config_dir(
    xdg_config_home: Option<&str>,
    home_dir: Option<&Path>,
) -> Option<PathBuf> {
    resolve_xdg_base_dir(xdg_config_home, home_dir, &[".config"])
}

/// Resolves `$XDG_CACHE_HOME` (falling back to `$HOME/.cache`).
pub fn resolve_cache_dir(xdg_cache_home: Option<&str>, home_dir: Option<&Path>) -> Option<PathBuf> {
    resolve_xdg_base_dir(xdg_cache_home, home_dir, &[".cache"])
}

/// Resolves `$XDG_STATE_HOME` (falling back to `$HOME/.local/state`).
pub fn resolve_state_dir(xdg_state_home: Option<&str>, home_dir: Option<&Path>) -> Option<PathBuf> {
    resolve_xdg_base_dir(xdg_state_home, home_dir, &[".local", "state"])
}

/// Resolves `$XDG_CONFIG_HOME/agentelegraph` (falling back to `$HOME/.config/agentelegraph`).
pub fn resolve_app_config_dir(
    xdg_config_home: Option<&str>,
    home_dir: Option<&Path>,
) -> Option<PathBuf> {
    resolve_config_dir(xdg_config_home, home_dir).map(|dir| dir.join(APP_DIR_NAME))
}

/// Resolves `$XDG_CACHE_HOME/agentelegraph` (falling back to `$HOME/.cache/agentelegraph`).
pub fn resolve_app_cache_dir(
    xdg_cache_home: Option<&str>,
    home_dir: Option<&Path>,
) -> Option<PathBuf> {
    resolve_cache_dir(xdg_cache_home, home_dir).map(|dir| dir.join(APP_DIR_NAME))
}

/// Resolves `$XDG_STATE_HOME/agentelegraph` (falling back to `$HOME/.local/state/agentelegraph`).
pub fn resolve_app_state_dir(
    xdg_state_home: Option<&str>,
    home_dir: Option<&Path>,
) -> Option<PathBuf> {
    resolve_state_dir(xdg_state_home, home_dir).map(|dir| dir.join(APP_DIR_NAME))
}

/// Resolves `$XDG_CONFIG_HOME/agentelegraph` from the process environment
/// (falling back to `$HOME/.config/agentelegraph`).
pub fn app_config_dir() -> Option<PathBuf> {
    let xdg = read_non_empty_env("XDG_CONFIG_HOME");
    let home = read_non_empty_env("HOME").map(PathBuf::from);
    resolve_app_config_dir(xdg.as_deref(), home.as_deref())
}

/// Resolves `$XDG_CACHE_HOME/agentelegraph` from the process environment
/// (falling back to `$HOME/.cache/agentelegraph`).
pub fn app_cache_dir() -> Option<PathBuf> {
    let xdg = read_non_empty_env("XDG_CACHE_HOME");
    let home = read_non_empty_env("HOME").map(PathBuf::from);
    resolve_app_cache_dir(xdg.as_deref(), home.as_deref())
}

/// Resolves `$XDG_STATE_HOME/agentelegraph` from the process environment
/// (falling back to `$HOME/.local/state/agentelegraph`).
pub fn app_state_dir() -> Option<PathBuf> {
    let xdg = read_non_empty_env("XDG_STATE_HOME");
    let home = read_non_empty_env("HOME").map(PathBuf::from);
    resolve_app_state_dir(xdg.as_deref(), home.as_deref())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn read_non_empty_env_with_handles_unset_empty_whitespace_and_explicit_values() {
        let env = BTreeMap::from([
            ("EMPTY".to_owned(), String::new()),
            ("WHITESPACE".to_owned(), "   \t\n  ".to_owned()),
            ("EXPLICIT".to_owned(), "  /custom/path  ".to_owned()),
        ]);
        let lookup = |key: &str| env.get(key).cloned();

        assert_eq!(read_non_empty_env_with("UNSET", lookup), None);
        assert_eq!(read_non_empty_env_with("EMPTY", lookup), None);
        assert_eq!(read_non_empty_env_with("WHITESPACE", lookup), None);
        assert_eq!(
            read_non_empty_env_with("EXPLICIT", lookup).as_deref(),
            Some("/custom/path")
        );
    }

    #[test]
    fn resolve_app_config_dir_prefers_explicit_xdg_and_falls_back_to_home() {
        let home = Path::new("/tmp/test-home");

        assert_eq!(
            resolve_app_config_dir(Some("/xdg/cfg"), Some(home)),
            Some(PathBuf::from("/xdg/cfg/agentelegraph"))
        );
        assert_eq!(
            resolve_app_config_dir(Some("  /xdg/cfg  "), Some(home)),
            Some(PathBuf::from("/xdg/cfg/agentelegraph"))
        );
        assert_eq!(
            resolve_app_config_dir(Some(""), Some(home)),
            Some(PathBuf::from("/tmp/test-home/.config/agentelegraph"))
        );
        assert_eq!(
            resolve_app_config_dir(Some("   "), Some(home)),
            Some(PathBuf::from("/tmp/test-home/.config/agentelegraph"))
        );
        assert_eq!(
            resolve_app_config_dir(None, Some(home)),
            Some(PathBuf::from("/tmp/test-home/.config/agentelegraph"))
        );
        assert_eq!(resolve_app_config_dir(None, None), None);
        assert_eq!(
            resolve_app_config_dir(Some("  "), Some(Path::new("  "))),
            None
        );
    }

    #[test]
    fn resolve_app_cache_dir_prefers_explicit_xdg_and_falls_back_to_home() {
        let home = Path::new("/tmp/test-home");

        assert_eq!(
            resolve_app_cache_dir(Some("/xdg/cache"), Some(home)),
            Some(PathBuf::from("/xdg/cache/agentelegraph"))
        );
        assert_eq!(
            resolve_app_cache_dir(Some(""), Some(home)),
            Some(PathBuf::from("/tmp/test-home/.cache/agentelegraph"))
        );
        assert_eq!(
            resolve_app_cache_dir(Some("   "), Some(home)),
            Some(PathBuf::from("/tmp/test-home/.cache/agentelegraph"))
        );
        assert_eq!(
            resolve_app_cache_dir(None, Some(home)),
            Some(PathBuf::from("/tmp/test-home/.cache/agentelegraph"))
        );
        assert_eq!(resolve_app_cache_dir(None, None), None);
    }

    #[test]
    fn resolve_app_state_dir_prefers_explicit_xdg_and_falls_back_to_home() {
        let home = Path::new("/tmp/test-home");

        assert_eq!(
            resolve_app_state_dir(Some("/xdg/state"), Some(home)),
            Some(PathBuf::from("/xdg/state/agentelegraph"))
        );
        assert_eq!(
            resolve_app_state_dir(Some(""), Some(home)),
            Some(PathBuf::from("/tmp/test-home/.local/state/agentelegraph"))
        );
        assert_eq!(
            resolve_app_state_dir(Some("   "), Some(home)),
            Some(PathBuf::from("/tmp/test-home/.local/state/agentelegraph"))
        );
        assert_eq!(
            resolve_app_state_dir(None, Some(home)),
            Some(PathBuf::from("/tmp/test-home/.local/state/agentelegraph"))
        );
        assert_eq!(resolve_app_state_dir(None, None), None);
    }

    #[test]
    fn sanitize_filename_component_rejects_empty_and_sanitizes_unsafe_chars() {
        assert_eq!(sanitize_filename_component(""), None);
        assert_eq!(sanitize_filename_component("   "), None);
        assert_eq!(sanitize_filename_component("../../../"), None);
        assert_eq!(sanitize_filename_component("___"), None);
        assert_eq!(
            sanitize_filename_component("  conv-123_abc  ").as_deref(),
            Some("conv-123_abc")
        );
        assert_eq!(
            sanitize_filename_component("../conv/123:test").as_deref(),
            Some("___conv_123_test")
        );
    }
}
