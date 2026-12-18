//! Shared low-level utilities (ANSI stripping, atomic filesystem writes, `PATH` executable
//! lookup, wall-clock timestamps, POSIX shell quoting, and XDG paths).
//!
//! # Library boundary
//!
//! POSIX shell quoting (`shell_quote`) is intentionally kept as a tiny `std`-only helper
//! rather than adding an external shell-escaping crate.

pub mod ansi;
pub mod fs;
pub mod path;
pub mod xdg;

use std::time::{SystemTime, UNIX_EPOCH};

/// Returns the current wall-clock time as milliseconds since the Unix epoch.
pub fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Detects the active terminal column width from `$COLUMNS` or attached TTYs.
///
/// Checks `$COLUMNS` first (ignoring empty/`0`/invalid values), then `stdout`, and
/// finally `stderr` when `allow_stderr_fallback` is `true` (so piped human CLI output
/// still respects the user's terminal while agent subshells avoid inherited TTYs).
pub fn detect_terminal_width(allow_stderr_fallback: bool) -> Option<u16> {
    if let Some(cols) = crate::core::parse_columns_env(std::env::var("COLUMNS").ok().as_deref()) {
        return Some(cols);
    }
    if let Some((terminal_size::Width(width), _)) =
        terminal_size::terminal_size_of(std::io::stdout())
        && width > 0
    {
        return Some(width);
    }
    if allow_stderr_fallback
        && let Some((terminal_size::Width(width), _)) =
            terminal_size::terminal_size_of(std::io::stderr())
        && width > 0
    {
        return Some(width);
    }
    None
}

/// Quotes a single POSIX shell argument when it contains characters outside the safe unquoted set.
pub fn shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'-' | b'_' | b'.' | b'/' | b':' | b'=' | b',' | b'+' | b'@'
                )
        })
    {
        return arg.to_owned();
    }
    let escaped = arg.replace('\'', "'\"'\"'");
    format!("'{escaped}'")
}

/// Formats a command and its arguments as a copy-pastable POSIX shell command line.
pub fn format_shell_command(program: &str, args: &[String]) -> String {
    format_shell_command_with_env(&[], program, args)
}

/// Formats leading `KEY=VALUE` environment assignments, a command, and its arguments
/// as a copy-pastable POSIX shell command line.
pub fn format_shell_command_with_env(
    env: &[(String, String)],
    program: &str,
    args: &[String],
) -> String {
    env.iter()
        .map(|(key, value)| format!("{key}={}", shell_quote(value)))
        .chain(std::iter::once(shell_quote(program)))
        .chain(args.iter().map(|arg| shell_quote(arg)))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn now_unix_ms_is_non_negative() {
        assert!(now_unix_ms() >= 0);
    }

    #[test]
    fn shell_quote_preserves_safe_tokens_and_quotes_multiline_or_apostrophes() {
        assert_eq!(shell_quote("claude"), "claude");
        assert_eq!(shell_quote("--name"), "--name");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(
            shell_quote("line 1\nline 2 with 'quotes'"),
            "'line 1\nline 2 with '\"'\"'quotes'\"'\"''"
        );
        assert_eq!(
            format_shell_command(
                "agy",
                &["--prompt".to_owned(), "hello world\nsecond line".to_owned()]
            ),
            "agy --prompt 'hello world\nsecond line'"
        );
    }
}
