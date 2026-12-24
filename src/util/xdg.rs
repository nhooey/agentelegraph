//! XDG Base Directory resolution and non-empty environment lookup helpers.
//!
//! Process-environment resolution uses [`etcetera::base_strategy::Xdg`] explicitly
//! so macOS and Linux share the identical `$XDG_CACHE_HOME` / `$XDG_STATE_HOME`
//! and `~/.cache` / `~/.local/state` contract rather than resolving to macOS
//! `~/Library/...` paths.

use std::path::{Path, PathBuf};

use etcetera::base_strategy::{BaseStrategy, Xdg};

/// Application subdirectory name under XDG base directories.
pub const APP_DIR_NAME: &str = "agentelegraph";

/// Maximum byte length of a sanitized filename stem returned by [`sanitize_filename_component`],
/// leaving ample headroom below POSIX `NAME_MAX` (`255` bytes) for `.json` / `.lock` extensions.
pub const MAX_FILENAME_COMPONENT_BYTES: usize = 180;

const FNV1A_64_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A_64_PRIME: u64 = 0x0000_0100_0000_01b3;
const HASH_SUFFIX_BYTES: usize = 1 + 16; // '-' + 16 lowercase hex chars
const MAX_HASHED_PREFIX_BYTES: usize = MAX_FILENAME_COMPONENT_BYTES - HASH_SUFFIX_BYTES;

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = FNV1A_64_OFFSET_BASIS;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV1A_64_PRIME);
    }
    hash
}

/// Trims an optional raw value, returning `None` when absent or whitespace-only.
pub fn non_empty_trimmed(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

/// Legacy unsuffixed filename sanitization kept strictly for read-migration fallback
/// of pre-existing state files written before hash-suffixed sanitization.
pub fn legacy_sanitize_filename_component(raw: &str) -> Option<String> {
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

/// Sanitizes an arbitrary identifier into a safe, bounded single-component filename stem.
///
/// Keeps ASCII alphanumerics, `-`, and `_`, replaces all other characters with `_`,
/// and returns `None` when the trimmed input is empty or sanitizes to only underscores.
/// When any character was lossily replaced or the stem exceeds [`MAX_FILENAME_COMPONENT_BYTES`],
/// truncates the prefix and appends a deterministic 64-bit FNV-1a hex suffix (`-<16hex>`)
/// so inputs such as `a/b` vs `a_b` or long identifiers remain distinct and safely under `NAME_MAX`.
pub fn sanitize_filename_component(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut lossy = false;
    let sanitized: String = trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                lossy = true;
                '_'
            }
        })
        .collect();
    if sanitized.is_empty() || sanitized.chars().all(|c| c == '_') {
        return None;
    }
    if !lossy && sanitized.len() <= MAX_FILENAME_COMPONENT_BYTES {
        return Some(sanitized);
    }
    let prefix_len = sanitized.len().min(MAX_HASHED_PREFIX_BYTES);
    let prefix = &sanitized[..prefix_len];
    let digest = fnv1a_64(trimmed.as_bytes());
    Some(format!("{prefix}-{digest:016x}"))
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
    // Per the XDG Base Directory Specification, relative XDG_* paths are invalid and ignored.
    if let Some(xdg) = non_empty_trimmed(xdg_dir) {
        let path = PathBuf::from(xdg);
        if path.is_absolute() {
            return Some(path);
        }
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

/// Resolves `$XDG_CACHE_HOME/agentelegraph` from the process environment
/// (falling back to `$HOME/.cache/agentelegraph`) via [`etcetera::base_strategy::Xdg`].
pub fn app_cache_dir() -> Option<PathBuf> {
    Xdg::new()
        .ok()
        .map(|strategy| strategy.cache_dir().join(APP_DIR_NAME))
}

/// Resolves `$XDG_STATE_HOME/agentelegraph` from the process environment
/// (falling back to `$HOME/.local/state/agentelegraph`) via [`etcetera::base_strategy::Xdg`].
pub fn app_state_dir() -> Option<PathBuf> {
    Xdg::new()
        .ok()
        .and_then(|strategy| strategy.state_dir())
        .map(|dir| dir.join(APP_DIR_NAME))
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
    fn resolve_xdg_base_dirs_ignore_relative_paths_and_fall_back_to_home() {
        let home = Path::new("/tmp/test-home");

        for relative in ["relative/state", "./local/state", "../outside"] {
            assert_eq!(
                resolve_app_state_dir(Some(relative), Some(home)),
                Some(PathBuf::from("/tmp/test-home/.local/state/agentelegraph")),
                "relative XDG_STATE_HOME {relative:?} must fall back to home"
            );
            assert_eq!(
                resolve_app_config_dir(Some(relative), Some(home)),
                Some(PathBuf::from("/tmp/test-home/.config/agentelegraph")),
                "relative XDG_CONFIG_HOME {relative:?} must fall back to home"
            );
            assert_eq!(
                resolve_app_cache_dir(Some(relative), Some(home)),
                Some(PathBuf::from("/tmp/test-home/.cache/agentelegraph")),
                "relative XDG_CACHE_HOME {relative:?} must fall back to home"
            );
        }

        assert_eq!(
            resolve_app_config_dir(Some("/xdg/config"), Some(home)),
            Some(PathBuf::from("/xdg/config/agentelegraph"))
        );
        assert_eq!(resolve_app_state_dir(Some("relative/only"), None), None);
        assert_eq!(resolve_app_config_dir(Some("relative/only"), None), None);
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

        let sanitized = sanitize_filename_component("../conv/123:test").unwrap();
        assert!(
            sanitized.starts_with("___conv_123_test-"),
            "expected deterministic hash suffix, got: {sanitized}"
        );
        assert_eq!(
            legacy_sanitize_filename_component("../conv/123:test").as_deref(),
            Some("___conv_123_test")
        );
    }

    #[test]
    fn sanitize_filename_component_prevents_lossy_collisions_and_bounds_below_name_max() {
        let slash = sanitize_filename_component("a/b").unwrap();
        let underscore = sanitize_filename_component("a_b").unwrap();
        let colon = sanitize_filename_component("a:b").unwrap();
        assert_ne!(slash, underscore);
        assert_ne!(slash, colon);
        assert_ne!(underscore, colon);
        assert_eq!(underscore, "a_b");
        assert!(slash.starts_with("a_b-"));
        assert!(colon.starts_with("a_b-"));

        // 256-byte conversation IDs stay well below POSIX NAME_MAX (255 bytes) even with `.json`.
        let long_a = format!("{}a", "x".repeat(255));
        let long_b = format!("{}b", "x".repeat(255));
        assert_eq!(long_a.len(), 256);
        assert_eq!(long_b.len(), 256);

        let san_a = sanitize_filename_component(&long_a).unwrap();
        let san_b = sanitize_filename_component(&long_b).unwrap();
        assert!(
            san_a.len() + ".json".len() < 255,
            "sanitized filename too long: {}",
            san_a.len()
        );
        assert!(
            san_b.len() + ".json".len() < 255,
            "sanitized filename too long: {}",
            san_b.len()
        );
        assert_ne!(
            san_a, san_b,
            "long IDs sharing a 255-byte prefix must stay distinct"
        );
    }

    #[test]
    fn app_cache_and_state_dirs_delegate_to_xdg_strategy() {
        let Ok(strategy) = Xdg::new() else {
            return;
        };

        assert_eq!(
            app_cache_dir(),
            Some(strategy.cache_dir().join(APP_DIR_NAME))
        );
        assert_eq!(
            app_state_dir(),
            strategy.state_dir().map(|dir| dir.join(APP_DIR_NAME))
        );
    }
}
