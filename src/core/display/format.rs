//! Display formatting configuration, render targets, and pure timestamp/field helpers.

use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::core::model::TimestampMs;
use crate::util::ansi::strip_ansi;

use super::wrap::display_width_char;

pub(super) const AGE_EMOJI: &str = "🕒";

/// Policy controlling whether the broker suppresses verbatim `rendered` Markdown
/// echoing when a harness can display broker cards programmatically.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ProgrammaticRenderPolicy {
    /// Suppress verbatim `rendered` echoes automatically for harnesses with programmatic display support.
    #[default]
    Auto,
    /// Always suppress verbatim `rendered` echoes across all harnesses (`echo_rendered: false`).
    Always,
    /// Never suppress verbatim `rendered` echoes (`echo_rendered: true` with `rendered` populated).
    Never,
}

impl ProgrammaticRenderPolicy {
    /// Returns the lowercase string representation of this programmatic render policy.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Always => "always",
            Self::Never => "never",
        }
    }
}

impl std::fmt::Display for ProgrammaticRenderPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Message and session list display formatting configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DisplayFormat {
    /// Non-empty prefix rendered before session registration status lines.
    #[schemars(length(min = 1))]
    pub register_prefix: String,
    /// Non-empty prefix rendered before inbound (received) peer messages.
    #[schemars(length(min = 1))]
    pub inbound_prefix: String,
    /// Non-empty prefix rendered before outbound (sent) peer messages.
    #[schemars(length(min = 1))]
    pub outbound_prefix: String,
    /// Non-empty prefix rendered before active session listings.
    #[schemars(length(min = 1))]
    pub sessions_prefix: String,
    /// Non-empty prefix rendered before unread-timeout alert banners.
    #[schemars(length(min = 1))]
    pub unread_alert_prefix: String,
    /// Emoji denoter placed before session identifiers and session counts (empty disables the denoter).
    pub session_emoji: String,
    /// Emoji denoter placed before thread subjects (empty disables the denoter).
    pub thread_emoji: String,
    /// Emoji denoter placed before message sequence IDs (empty disables the denoter).
    pub sequence_emoji: String,
    /// Light connector placed between an emoji denoter and its value (e.g. "·", " ", or "").
    pub field_connector: String,
    /// Separator placed between metadata groups in a message header (e.g. "  " or " · ").
    pub group_separator: String,
    /// Wrap thread subjects in double quotes (styled as inline code in Markdown).
    pub quote_thread: bool,
    /// Render a decorative underline beneath message headers when `display.frame_body` is false or the body is empty.
    pub underline_headers: bool,
    /// Single character repeated to draw header underlines and card rules.
    pub underline_char: String,
    /// Frame message cards using unified Markdown blockquotes (`> `) with an inner header divider in Markdown output and wrapped rounded box cards (`╭─╮`, `├─┤`, `╰─╯`) in terminal output.
    pub frame_body: bool,
    /// Maximum visible width in columns for horizontal rule, border, and underline lines when terminal width is known (>= 20).
    #[schemars(range(min = 20))]
    pub rule_max_width: u16,
    /// Fallback width in columns for horizontal rule, border, and underline lines when terminal width is unknown (>= 20; clamped to `rule_max_width`).
    #[schemars(range(min = 20))]
    pub rule_fallback_width: u16,
    /// Controls whether harnesses with programmatic display support suppress verbatim `rendered` Markdown echoes (`auto`, `always`, or `never`).
    pub programmatic_render: ProgrammaticRenderPolicy,
    /// Appends a compact unread-outbound awareness footer below rendered tool output when the caller has still-pending outbound messages.
    pub outbound_unread_footer: bool,
    /// Minimum age in whole seconds before a still-pending outbound message appears in the caller awareness footer (`0` includes all immediately).
    pub outbound_unread_min_age_seconds: u64,
    /// Maximum number of individual pending outbound messages shown in the caller awareness footer before collapsing the remainder into `+N more` (>= 1).
    #[schemars(range(min = 1))]
    pub outbound_unread_max_items: usize,
    /// Appends a compact unread-inbound awareness count below rendered tool output when the caller has waiting inbound messages.
    pub inbound_unread_footer: bool,
}

impl DisplayFormat {
    /// Resolves the horizontal rule, card border, and header underline width in columns.
    ///
    /// When `terminal_width` is known (`Some(w)` with `w > 0`), returns `min(rule_max_width, w)`
    /// so rules never wrap on narrower terminals or grow past the configured maximum.
    /// When `terminal_width` is unknown (`None` or `Some(0)`), falls back to
    /// `rule_fallback_width` (capped by `rule_max_width`).
    pub fn effective_rule_width(&self, terminal_width: Option<u16>) -> usize {
        let max_width = usize::from(self.rule_max_width).max(1);
        let width = match terminal_width.filter(|&w| w > 0) {
            Some(detected) => usize::from(detected).min(max_width),
            None => usize::from(self.rule_fallback_width).min(max_width),
        };
        width.max(1)
    }
}

/// Parses an optional `COLUMNS` environment value into a positive terminal column width.
///
/// Empty, `"0"`, or non-numeric strings return `None` so callers fall back to TTY detection
/// or `display.rule_fallback_width`.
pub fn parse_columns_env(raw: Option<&str>) -> Option<u16> {
    let parsed = raw?.trim().parse::<u32>().ok()?;
    if parsed == 0 {
        None
    } else {
        Some(u16::try_from(parsed).unwrap_or(u16::MAX))
    }
}

/// Output target selected for rendering formatted output and example previews.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderTarget {
    /// Compact plain text with zero backticks, underlines, blockquotes, or ANSI escapes
    /// (used for MCP Channels, `PostToolUse` `systemMessage`, and TUI toasts).
    Plain,
    /// Clean GFM Markdown for Antigravity CLI / agent chat surfaces (zero ANSI escapes).
    Markdown,
    /// Direct terminal output with Unicode box-drawn tables and optional ANSI styling.
    Terminal { color: bool },
}

impl RenderTarget {
    /// Returns `true` when this target permits ANSI color/styling escapes.
    #[must_use]
    pub const fn uses_color(self) -> bool {
        matches!(self, Self::Terminal { color: true })
    }
}

/// CLI / caller preference for selecting a [`RenderTarget`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewMode {
    Auto,
    Terminal,
    Markdown,
}

/// Pure execution-context detector choosing between [`RenderTarget::Markdown`] and
/// [`RenderTarget::Terminal`].
pub const fn detect_render_target(
    mode: PreviewMode,
    is_tty: bool,
    in_agent_context: bool,
    no_color: bool,
) -> RenderTarget {
    match mode {
        PreviewMode::Markdown => RenderTarget::Markdown,
        PreviewMode::Terminal => RenderTarget::Terminal { color: !no_color },
        PreviewMode::Auto => {
            if in_agent_context || !is_tty {
                RenderTarget::Markdown
            } else {
                RenderTarget::Terminal { color: !no_color }
            }
        }
    }
}

/// Pure execution-context detector for terminal table commands (`activity`, `query`)
/// that always render box-drawn tables and enable color only on TTY stdout without `NO_COLOR`.
#[must_use]
pub const fn detect_terminal_table_target(is_tty: bool, no_color: bool) -> RenderTarget {
    RenderTarget::Terminal {
        color: is_tty && !no_color,
    }
}

pub(super) fn collapse_newlines(value: &str) -> String {
    if !value.contains(['\n', '\r']) {
        return value.to_owned();
    }
    value.replace("\r\n", " ").replace(['\n', '\r'], " ")
}

fn max_backtick_run(value: &str) -> usize {
    let mut max_run = 0usize;
    let mut current = 0usize;
    for ch in value.chars() {
        if ch == '`' {
            current += 1;
            max_run = max_run.max(current);
        } else {
            current = 0;
        }
    }
    max_run
}

/// Formats `value` as a single-line CommonMark/GFM inline code span, stripping ANSI escapes,
/// collapsing newlines, and sizing the backtick fence above any interior backtick run.
pub(super) fn format_markdown_code_span(value: &str) -> String {
    let clean = collapse_newlines(&strip_ansi(value));
    let fence = "`".repeat(max_backtick_run(&clean) + 1);
    let needs_padding = clean.starts_with('`')
        || clean.ends_with('`')
        || (clean.starts_with(' ') && clean.ends_with(' ') && clean.chars().any(|c| c != ' '));
    if needs_padding {
        format!("{fence} {clean} {fence}")
    } else {
        format!("{fence}{clean}{fence}")
    }
}

/// Formats `value` as a GFM table cell inline code span, stripping ANSI escapes,
/// collapsing newlines, escaping pipe delimiters (`\|`), and fencing interior backticks.
pub(super) fn format_markdown_table_code_cell(value: &str) -> String {
    let clean = collapse_newlines(&strip_ansi(value));
    let pipe_escaped = clean.replace('|', "\\|");
    format_markdown_code_span(&pipe_escaped)
}

pub(super) fn normalized_thread_id(thread_id: Option<&str>) -> Option<&str> {
    thread_id.map(str::trim).filter(|t| !t.is_empty())
}

pub(super) fn normalized_body_lines(body: &str) -> Vec<&str> {
    if body.trim().is_empty() {
        return Vec::new();
    }
    let lines: Vec<&str> = body.lines().collect();
    let end = lines
        .iter()
        .rposition(|line| !line.trim().is_empty())
        .map_or(0, |idx| idx + 1);
    lines.into_iter().take(end).collect()
}

pub(super) fn format_denoted_field(
    emoji: &str,
    connector: &str,
    value: &str,
    as_code: bool,
    as_quoted: bool,
    target: RenderTarget,
) -> String {
    let styled_value = match target {
        RenderTarget::Plain => {
            let clean = collapse_newlines(&strip_ansi(value));
            if as_quoted {
                format!("\"{clean}\"")
            } else {
                clean
            }
        }
        RenderTarget::Markdown => {
            let clean = collapse_newlines(&strip_ansi(value));
            if as_quoted {
                format_markdown_code_span(&format!("\"{clean}\""))
            } else if as_code {
                format_markdown_code_span(&clean)
            } else {
                clean
            }
        }
        RenderTarget::Terminal { color } => {
            let raw = if color {
                if as_quoted {
                    format!("\"{value}\"")
                } else {
                    value.to_owned()
                }
            } else {
                let clean = collapse_newlines(&strip_ansi(value));
                if as_quoted {
                    format!("\"{clean}\"")
                } else {
                    clean
                }
            };
            if !color {
                raw
            } else if as_quoted || as_code {
                format!("\x1b[36m{raw}\x1b[0m")
            } else {
                raw
            }
        }
    };

    if emoji.is_empty() {
        styled_value
    } else {
        format!("{emoji}{connector}{styled_value}")
    }
}

pub(super) fn repeat_rule_chars(ch: char, columns: usize) -> String {
    let ch_width = display_width_char(ch).max(1);
    let count = columns / ch_width;
    std::iter::repeat_n(ch, count).collect()
}

pub(super) fn format_optional_underline(
    header: &str,
    fmt: &DisplayFormat,
    target: RenderTarget,
    terminal_width: Option<u16>,
) -> String {
    if matches!(target, RenderTarget::Plain) || !fmt.underline_headers {
        return header.to_owned();
    }
    let ch = fmt.underline_char.chars().next().unwrap_or('─');
    let rule_width = fmt.effective_rule_width(terminal_width);
    let bar = repeat_rule_chars(ch, rule_width);
    match target {
        RenderTarget::Plain => header.to_owned(),
        RenderTarget::Markdown => format!("{header}  \n{bar}  "),
        RenderTarget::Terminal { color: true } => format!("{header}\n\x1b[2m{bar}\x1b[0m"),
        RenderTarget::Terminal { color: false } => format!("{header}\n{bar}"),
    }
}

/// Formats a human-readable relative age between `now` and `then` (pure `std`).
pub fn format_relative_age(now: TimestampMs, then: TimestampMs) -> String {
    let diff_ms = now.as_i64().saturating_sub(then.as_i64()).max(0);
    let secs = diff_ms / 1000;
    if secs < 5 {
        "just now".to_owned()
    } else if secs < 60 {
        format!("{secs}s ago")
    } else if secs < 3600 {
        let mins = secs / 60;
        let rem_secs = secs % 60;
        if rem_secs == 0 {
            format!("{mins}m ago")
        } else {
            format!("{mins}m {rem_secs}s ago")
        }
    } else if secs < 86_400 {
        let hours = secs / 3600;
        let mins = (secs % 3600) / 60;
        if mins == 0 {
            format!("{hours}h ago")
        } else {
            format!("{hours}h {mins}m ago")
        }
    } else {
        let days = secs / 86_400;
        let hours = (secs % 86_400) / 3600;
        if hours == 0 {
            format!("{days}d ago")
        } else {
            format!("{days}d {hours}h ago")
        }
    }
}

/// Formats a Unix millisecond timestamp as `YYYY-MM-DD HH:MM:SS UTC`.
pub fn format_utc_timestamp(ts: TimestampMs) -> String {
    let total_secs = ts.as_i64().div_euclid(1000);
    chrono::DateTime::from_timestamp_secs(total_secs)
        .map(|dt| dt.format("%Y-%m-%d %H:%M:%S UTC").to_string())
        .unwrap_or_else(|| format!("{total_secs}s UTC"))
}

/// Formats a millisecond duration into a compact human-readable string via `humantime`.
///
/// - `< 1s` → whole milliseconds (`"0ms"`, `"420ms"`, `"999ms"`)
/// - `>= 1s` → rounded to whole seconds via `humantime::format_duration`
///   (`"1s"`, `"4s"`, `"1m"`, `"1m 12s"`, `"1h 2m"`)
pub fn format_humantime_ms(ms: u64) -> String {
    if ms == 0 {
        return "0ms".to_owned();
    }
    let duration = if ms < 1_000 {
        Duration::from_millis(ms)
    } else {
        let rounded_secs = (ms / 1_000).saturating_add(u64::from(ms % 1_000 >= 500));
        Duration::from_secs(rounded_secs)
    };
    humantime::format_duration(duration).to_string()
}

/// Formats a whole-second duration into a compact human-readable string via `humantime`
/// (for example `0` → `"0s"`, `45` → `"45s"`, `90` → `"1m 30s"`, `300` → `"5m"`, `3600` → `"1h"`).
#[must_use]
pub fn format_duration_seconds(seconds: u64) -> String {
    if seconds == 0 {
        "0s".to_owned()
    } else {
        humantime::format_duration(Duration::from_secs(seconds)).to_string()
    }
}
