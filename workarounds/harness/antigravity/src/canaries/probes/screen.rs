use crate::cli::{AGY_EXIT_BANNER, CANARY_PING_TOOL};
use crate::report::AntigravityHostSurface;

pub(crate) fn strip_ansi(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
        } else if ch != '\r' {
            out.push(ch);
        }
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
