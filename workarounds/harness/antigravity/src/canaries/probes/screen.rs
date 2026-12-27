use anstyle_parse::{Parser, Perform};

use crate::cli::{AGY_EXIT_BANNER, CANARY_PING_TOOL};
use crate::report::AntigravityHostSurface;

struct ScreenSink<'a> {
    out: &'a mut String,
}

impl Perform for ScreenSink<'_> {
    fn print(&mut self, c: char) {
        self.out.push(c);
    }

    fn execute(&mut self, byte: u8) {
        if byte != b'\r' {
            self.out.push(char::from(byte));
        }
    }
}

pub(crate) fn strip_ansi(raw: &str) -> String {
    if !raw.contains('\x1b') && !raw.contains('\r') {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let mut parser: Parser = Parser::default();
    let mut sink = ScreenSink { out: &mut out };
    for &byte in raw.as_bytes() {
        parser.advance(&mut sink, byte);
    }
    out
}

pub(crate) fn detect_exit_banner(screen_text: &str) -> bool {
    strip_ansi(screen_text).contains(AGY_EXIT_BANNER)
}

pub(crate) fn detect_auth_or_network_error(screen_text: &str) -> Option<&'static str> {
    let lower = strip_ansi(screen_text).to_ascii_lowercase();
    const PATTERNS: &[(&str, &[&str])] = &[
        (
            "oauth-login-required",
            &[
                "sign in",
                "log in",
                "authenticate",
                "oauth",
                "accounts.google",
            ],
        ),
        (
            "network-or-tls-error",
            &[
                "econnrefused",
                "enotfound",
                "etimedout",
                "getaddrinfo",
                "fetch failed",
                "network error",
            ],
        ),
        (
            "quota-or-rate-limit",
            &["rate limit", "quota exceeded", "resource_exhausted"],
        ),
    ];
    PATTERNS
        .iter()
        .find(|(_, needles)| needles.iter().any(|needle| lower.contains(needle)))
        .map(|(label, _)| *label)
}

pub(crate) fn detect_tool_missing_response(screen_text: &str) -> bool {
    let cleaned = strip_ansi(screen_text);
    if cleaned.contains("CANARY_TOOL_MISSING") {
        return true;
    }
    let lower = cleaned.to_ascii_lowercase();
    let mentions_missing = [
        "not available",
        "unavailable",
        "cannot find",
        "don't have",
        "do not have",
        "no mcp tool",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    mentions_missing && (lower.contains(CANARY_PING_TOOL) || lower.contains("mcp"))
}

pub(crate) fn detect_protobuf_panic_or_hook_error(screen_text: &str) -> bool {
    let lower = strip_ansi(screen_text).to_ascii_lowercase();
    const PATTERNS: &[&str] = &[
        "panic:",
        "panicked:",
        "panicked at",
        "cannot convert string to message",
        "scrubinternalfields",
        "protobuf",
        "protojson",
        "scrubbing",
        "runtime error:",
        "failed to execute hook",
        "hook error",
        "internal error",
    ];
    PATTERNS.iter().any(|needle| lower.contains(needle))
}

pub(crate) fn detect_tool_timeout_error(screen_text: &str) -> bool {
    let lower = strip_ansi(screen_text).to_ascii_lowercase();
    const PATTERNS: &[&str] = &[
        "tool call timed out",
        "request timed out",
        "mcp error -32001",
        "deadline exceeded",
        "context deadline exceeded",
    ];
    PATTERNS.iter().any(|needle| lower.contains(needle))
}

pub(crate) fn detect_sidecar_cli_help(help_text: &str) -> bool {
    let lower = help_text.to_ascii_lowercase();
    lower.contains("sidecar")
}

pub(crate) fn detect_agentapi_send_message_help(help_text: &str) -> bool {
    let lower = help_text.to_ascii_lowercase();
    lower.contains("send-message")
}

pub(crate) const fn classify_host_surface(
    agy_help_inspected: bool,
    agentapi_on_path: bool,
    agentapi_send_message_supported: bool,
) -> AntigravityHostSurface {
    if agentapi_on_path && agentapi_send_message_supported {
        AntigravityHostSurface::AntigravityApp
    } else if agy_help_inspected {
        AntigravityHostSurface::AgyCli
    } else {
        AntigravityHostSurface::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_ansi_removes_csi_osc_control_strings_and_cr() {
        let raw = concat!(
            "\x1b[2K\x1b[38;5;245mResume ",
            "\x1b(B\x1b[1mwith -c\x1b[22m ",
            "\x1b]0;🚀 title\x07(or ",
            "\x1b]2;other\x1b\\below):\x1b[0m\r\n",
            "\x1bP>|dcs\x1b\\\x1b_apc\x1b\\\x1b^pm\x1b\\\x1bXsos\x1b\\ok",
        );
        assert_eq!(strip_ansi(raw), "Resume with -c (or below):\nok");
    }

    #[test]
    fn strip_ansi_preserves_plain_unicode_text() {
        let plain = "Hello 中文 ✅ ⚠️\nnext line";
        assert_eq!(strip_ansi(plain), plain);
    }
}
