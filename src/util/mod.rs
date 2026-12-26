//! Shared low-level utilities (ANSI stripping, atomic filesystem writes, ephemeral
//! loopback port allocation, `PATH` executable lookup, wall-clock timestamps,
//! `shlex`-backed POSIX shell quoting, `sse-stream`-backed SSE decoding, and XDG paths).

pub mod ansi;
pub mod fs;
pub mod path;
pub mod shell;
pub mod sse;
pub mod xdg;

pub use shell::{
    InvalidEnvVarNameError, format_shell_command, format_shell_command_with_env,
    is_valid_posix_env_name, shell_quote,
};

use std::time::{SystemTime, UNIX_EPOCH};

/// Returns the current wall-clock time as milliseconds since the Unix epoch.
// Canonical wall-clock seam for production code; all other call sites should use
// `now_unix_ms` or `BrokerService`'s injectable `Clock`.
#[allow(clippy::disallowed_methods)]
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

/// Binds an ephemeral TCP listener on loopback (`127.0.0.1:0`) and returns the
/// OS-assigned port number.
///
/// The listener is dropped before returning, so callers should bind the returned
/// port promptly; this matches standard local test harness port allocation.
pub fn pick_ephemeral_loopback_port() -> Result<u16, std::io::Error> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn now_unix_ms_is_non_negative() {
        assert!(now_unix_ms() >= 0);
    }

    #[test]
    fn pick_ephemeral_loopback_port_returns_non_zero_port() -> Result<(), std::io::Error> {
        let port = pick_ephemeral_loopback_port()?;
        assert_ne!(port, 0);
        Ok(())
    }
}
