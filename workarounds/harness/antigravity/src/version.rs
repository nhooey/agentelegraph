//! Antigravity CLI version detection and capability gates.
//!
//! `agy` CLI versions before `1.5.29` panic inside `utils.ScrubInternalFields`
//! (`type mismatch: cannot convert string to message`) whenever any hook emits a
//! non-empty `injectSteps[*].systemMessage.metadata` map (including
//! `metadata.user_markdown`). Reading `ANTIGRAVITY_LS_VERSION` (injected into
//! every hook and stdio MCP subprocess by `agy`, e.g. `"cli-1.5.26"`) lets hooks
//! and `mcp-proxy` gate `metadata.user_markdown` in zero milliseconds without
//! spawning a subprocess.

fn non_empty_trimmed(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|value| !value.is_empty())
}

fn read_non_empty_env(key: &str) -> Option<String> {
    let raw = std::env::var(key).ok()?;
    non_empty_trimmed(Some(raw.as_str())).map(ToOwned::to_owned)
}

/// Environment variable set by `agy` on hook and MCP child processes (for example `"cli-1.5.26"`).
pub const ENV_ANTIGRAVITY_LS_VERSION: &str = "ANTIGRAVITY_LS_VERSION";

/// Minimum `agy` CLI version known to handle `systemMessage.metadata.user_markdown`
/// without protobuf `ScrubInternalFields` panics.
pub const MIN_SAFE_USER_MARKDOWN_AGY_VERSION: (u64, u64, u64) = (1, 5, 29);

/// Minimum `agy` CLI version known to handle `PreInvocation` `terminationBehavior: "terminate"`
/// paired with `systemMessage.metadata.user_markdown` without protobuf scrubbing panics.
pub const MIN_SAFE_TERMINATE_AGY_VERSION: (u64, u64, u64) = MIN_SAFE_USER_MARKDOWN_AGY_VERSION;

/// Parses a `MAJOR.MINOR.PATCH` semver triple from an `ANTIGRAVITY_LS_VERSION` value
/// (e.g. `"cli-1.5.26"`) or an `agy --version` output string (e.g. `"1.5.29"`, `"agy 1.5.29 (abc)"`).
#[must_use]
pub fn parse_semver_triple(raw: &str) -> Option<(u64, u64, u64)> {
    for token in raw.split_whitespace() {
        for segment in token.split(['-', '+', ',']) {
            let candidate = segment
                .trim_start_matches(|c: char| !c.is_ascii_digit())
                .trim_end_matches(|c: char| !c.is_ascii_digit());
            if candidate.is_empty() {
                continue;
            }
            let mut parts = candidate.split('.');
            let (Some(major), Some(minor), Some(patch), None) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            if let (Ok(maj), Ok(min), Ok(pat)) = (
                major.parse::<u64>(),
                minor.parse::<u64>(),
                patch.parse::<u64>(),
            ) {
                return Some((maj, min, pat));
            }
        }
    }
    None
}

/// Returns `true` when `agy_version` is parseable and `>= 1.5.29` (safe to emit
/// `systemMessage.metadata.user_markdown` in Antigravity hook responses).
#[must_use]
pub fn is_user_markdown_safe(agy_version: Option<&str>) -> bool {
    agy_version
        .and_then(parse_semver_triple)
        .is_some_and(|version| version >= MIN_SAFE_USER_MARKDOWN_AGY_VERSION)
}

/// Resolves the `agy` CLI version from an injectable env lookup (`ANTIGRAVITY_LS_VERSION`).
#[must_use]
pub fn detect_agy_version_with<F>(lookup: F) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    let raw = lookup(ENV_ANTIGRAVITY_LS_VERSION);
    non_empty_trimmed(raw.as_deref()).map(ToOwned::to_owned)
}

/// Resolves the `agy` CLI version from the process environment (`ANTIGRAVITY_LS_VERSION`)
/// without spawning any subprocess.
#[must_use]
pub fn detect_agy_version_from_env() -> Option<String> {
    read_non_empty_env(ENV_ANTIGRAVITY_LS_VERSION)
}

/// Resolves the `agy` CLI version, preferring `ANTIGRAVITY_LS_VERSION` (zero-cost)
/// and falling back to running `agy --version` only when the env var is absent.
#[must_use]
pub fn detect_agy_version() -> Option<String> {
    if let Some(from_env) = detect_agy_version_from_env() {
        return Some(from_env);
    }
    let output = std::process::Command::new("agy")
        .arg("--version")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    if let Some(trimmed) = non_empty_trimmed(Some(stdout.as_ref())) {
        return Some(trimmed.to_owned());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    non_empty_trimmed(Some(stderr.as_ref())).map(ToOwned::to_owned)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn parse_semver_triple_handles_cli_env_and_version_output_formats() {
        assert_eq!(parse_semver_triple("1.5.26"), Some((1, 5, 26)));
        assert_eq!(parse_semver_triple("cli-1.5.26"), Some((1, 5, 26)));
        assert_eq!(parse_semver_triple("cli-1.5.29-rc.1"), Some((1, 5, 29)));
        assert_eq!(parse_semver_triple("1.5.29"), Some((1, 5, 29)));
        assert_eq!(parse_semver_triple("agy 1.5.29 (abc123)"), Some((1, 5, 29)));
        assert_eq!(parse_semver_triple("v1.6.0-rc.1"), Some((1, 6, 0)));
        assert_eq!(
            parse_semver_triple("1.5.26,5842117080252416"),
            Some((1, 5, 26))
        );
        assert_eq!(parse_semver_triple("1.5"), None);
        assert_eq!(parse_semver_triple("unknown"), None);
        assert_eq!(parse_semver_triple(""), None);
    }

    #[test]
    fn is_user_markdown_safe_gates_pre_1_5_29_and_unknown_versions() {
        assert!(!is_user_markdown_safe(None));
        assert!(!is_user_markdown_safe(Some("unknown")));
        assert!(!is_user_markdown_safe(Some("cli-1.5.26")));
        assert!(!is_user_markdown_safe(Some("1.5.28")));
        assert!(is_user_markdown_safe(Some("cli-1.5.29")));
        assert!(is_user_markdown_safe(Some("1.5.29")));
        assert!(is_user_markdown_safe(Some("1.6.0")));
        assert!(is_user_markdown_safe(Some("2.0.0")));
    }

    #[test]
    fn detect_agy_version_with_reads_antigravity_ls_version() {
        assert_eq!(
            detect_agy_version_with(
                |k| (k == ENV_ANTIGRAVITY_LS_VERSION).then(|| "  cli-1.5.26  ".to_owned())
            ),
            Some("cli-1.5.26".to_owned())
        );
        assert_eq!(detect_agy_version_with(|_| Some("   ".to_owned())), None);
        assert_eq!(detect_agy_version_with(|_| None), None);
    }
}
