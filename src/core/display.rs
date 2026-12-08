//! Pure inbound message display capabilities and canonical message formatters.
//!
//! Uses immutable values and algebraic data types so every harness integration
//! (MCP Channels, hooks, TUI plugins, and skill fallback) shares one canonical
//! formatting contract.
//!
//! # Library boundary
//!
//! - Terminal column widths use `unicode-width` (`UnicodeWidthChar` / `UnicodeWidthStr`),
//!   and plain ANSI stripping uses [`crate::util::ansi::strip_ansi`], while the
//!   SGR-preserving terminal card wrapper stays tailored in this module.
//! - UTC timestamp and compact humantime formatting are intentionally kept as tiny
//!   `std`-only helpers rather than adding a datetime or duration-formatting crate.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::core::model::{
    ClientVendor, MessageRecord, PeerSummary, RecipientStatus, RegisterMode, TimestampMs,
};
use crate::util::ansi::strip_ansi;

/// How an interactive agent harness displays inbound `agentelegraph` messages
/// to the human user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InboundDisplayCapability {
    /// Harness receives programmatic push notifications via MCP Channels
    /// and/or PostToolUse `systemMessage` (e.g., Claude Code).
    ProgrammaticChannelAndHook,
    /// Harness plugin renders programmatic TUI toasts on `wait_for_message`
    /// completion (e.g., OpenCode).
    ProgrammaticTuiToast,
    /// Harness cannot programmatically display inbound messages in the chat UI;
    /// the agent echoes them via `SKILL.md` (e.g., Antigravity CLI, Codex).
    SkillEcho,
}

impl InboundDisplayCapability {
    /// Returns `true` when the harness displays inbound messages programmatically
    /// without requiring the agent to echo them manually in its reply.
    pub const fn is_programmatic(self) -> bool {
        match self {
            Self::ProgrammaticChannelAndHook | Self::ProgrammaticTuiToast => true,
            Self::SkillEcho => false,
        }
    }

    /// Resolves the inbound display capability for a parsed [`ClientVendor`].
    pub const fn for_vendor(vendor: &ClientVendor) -> Self {
        match vendor {
            ClientVendor::Known(harness) => harness.inbound_display_capability(),
            ClientVendor::Other(_) => Self::SkillEcho,
        }
    }
}

impl ClientVendor {
    /// Returns this vendor's inbound message display capability.
    pub const fn inbound_display_capability(&self) -> InboundDisplayCapability {
        InboundDisplayCapability::for_vendor(self)
    }
}

/// Resolves the inbound display capability for a raw vendor label (case-insensitive).
///
/// Unknown or empty vendor labels safely fall back to [`InboundDisplayCapability::SkillEcho`].
pub fn inbound_display_capability(vendor: &str) -> InboundDisplayCapability {
    match ClientVendor::parse(vendor) {
        Ok(parsed) => InboundDisplayCapability::for_vendor(&parsed),
        Err(_) => InboundDisplayCapability::SkillEcho,
    }
}

const AGE_EMOJI: &str = "🕒";

/// Minimal borrowed fields needed to render an inbound message banner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InboundMessageSummary<'a> {
    pub id: i64,
    pub from_session: &'a str,
    pub thread_id: Option<&'a str>,
    pub body: &'a str,
    pub created_at: Option<TimestampMs>,
    pub delivered_at: Option<TimestampMs>,
}

impl<'a> From<&'a MessageRecord> for InboundMessageSummary<'a> {
    fn from(msg: &'a MessageRecord) -> Self {
        Self {
            id: msg.id.as_i64(),
            from_session: msg.from_session.as_str(),
            thread_id: msg.thread_id.as_deref(),
            body: msg.body.as_str(),
            created_at: Some(msg.created_at),
            delivered_at: msg.delivered_at,
        }
    }
}

/// Minimal borrowed fields needed to render a row in an active-sessions listing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionRow<'a> {
    pub session_id: &'a str,
    pub vendor: &'a str,
    pub unread_count: usize,
    pub workspace: &'a str,
}

impl<'a> From<&'a PeerSummary> for SessionRow<'a> {
    fn from(peer: &'a PeerSummary) -> Self {
        Self {
            session_id: peer.session_id.as_str(),
            vendor: peer.vendor.as_label(),
            unread_count: peer.unread_count,
            workspace: peer.workspace.as_str(),
        }
    }
}

/// Formats an inbound message as plain text using the provided [`DisplayFormat`].
pub fn format_inbound_plain_with_style(msg: &MessageRecord, fmt: &DisplayFormat) -> String {
    format_inbound_plain_summary_with_style(&InboundMessageSummary::from(msg), fmt)
}

/// Formats a batch of [`MessageRecord`] values as plain text using `fmt`,
/// returning `None` when empty.
pub fn format_inbound_batch_plain_with_style(
    messages: &[MessageRecord],
    fmt: &DisplayFormat,
) -> Option<String> {
    let summaries: Vec<InboundMessageSummary<'_>> =
        messages.iter().map(InboundMessageSummary::from).collect();
    format_inbound_batch_plain_summaries_with_style(&summaries, fmt)
}

/// Formats an [`InboundMessageSummary`] as plain text using the provided [`DisplayFormat`].
pub fn format_inbound_plain_summary_with_style(
    msg: &InboundMessageSummary<'_>,
    fmt: &DisplayFormat,
) -> String {
    let sent_age = msg
        .created_at
        .zip(msg.delivered_at)
        .map(|(created, delivered)| format_relative_age(delivered, created));
    format_message_with_style_and_age(
        &fmt.inbound_prefix,
        msg.from_session,
        msg.thread_id,
        msg.id,
        sent_age.as_deref(),
        msg.body,
        fmt,
        RenderTarget::Plain,
        None,
    )
}

/// Formats an inbound [`MessageRecord`] with its relative send-age (`created_at` to
/// `delivered_at.unwrap_or(now)`) using [`DisplayFormat`], [`RenderTarget`], and an
/// optional detected `terminal_width`.
pub fn format_inbound_message_with_style(
    msg: &MessageRecord,
    now: TimestampMs,
    fmt: &DisplayFormat,
    target: RenderTarget,
    terminal_width: Option<u16>,
) -> String {
    let sent_age = format_relative_age(msg.delivered_at.unwrap_or(now), msg.created_at);
    format_message_with_style_and_age(
        &fmt.inbound_prefix,
        msg.from_session.as_str(),
        msg.thread_id.as_deref(),
        msg.id.as_i64(),
        Some(&sent_age),
        &msg.body,
        fmt,
        target,
        terminal_width,
    )
}

/// Formats a batch of [`InboundMessageSummary`] values as plain text using `fmt`,
/// returning `None` when empty.
pub fn format_inbound_batch_plain_summaries_with_style(
    messages: &[InboundMessageSummary<'_>],
    fmt: &DisplayFormat,
) -> Option<String> {
    if messages.is_empty() {
        return None;
    }
    Some(
        messages
            .iter()
            .map(|msg| format_inbound_plain_summary_with_style(msg, fmt))
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

fn normalized_thread_id(thread_id: Option<&str>) -> Option<&str> {
    thread_id.map(str::trim).filter(|t| !t.is_empty())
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
}

impl Default for DisplayFormat {
    fn default() -> Self {
        Self {
            register_prefix: "📡 ❯".to_owned(),
            inbound_prefix: "📩 ❮❮❮".to_owned(),
            outbound_prefix: "📤 ❯❯❯".to_owned(),
            sessions_prefix: "📋 ❯".to_owned(),
            session_emoji: "🤖".to_owned(),
            thread_emoji: "🧵".to_owned(),
            sequence_emoji: "🔖".to_owned(),
            field_connector: "·".to_owned(),
            group_separator: "  ".to_owned(),
            quote_thread: true,
            underline_headers: true,
            underline_char: "─".to_owned(),
            frame_body: true,
            rule_max_width: 120,
            rule_fallback_width: 80,
        }
    }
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

fn format_denoted_field(
    emoji: &str,
    connector: &str,
    value: &str,
    as_code: bool,
    as_quoted: bool,
    target: RenderTarget,
) -> String {
    let styled_value = match target {
        RenderTarget::Plain => {
            if as_quoted {
                format!("\"{value}\"")
            } else {
                value.to_owned()
            }
        }
        RenderTarget::Markdown => {
            if as_quoted {
                format!("`\"{value}\"`")
            } else if as_code {
                format!("`{value}`")
            } else {
                value.to_owned()
            }
        }
        RenderTarget::Terminal { color } => {
            let raw = if as_quoted {
                format!("\"{value}\"")
            } else {
                value.to_owned()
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

fn repeat_rule_chars(ch: char, columns: usize) -> String {
    let ch_width = display_width_char(ch).max(1);
    let count = columns / ch_width;
    std::iter::repeat_n(ch, count).collect()
}

const MARKDOWN_CARD_DIVIDER_CHAR: char = '┄';

fn markdown_divider_width(
    header_lines: &[&str],
    fmt: &DisplayFormat,
    terminal_width: Option<u16>,
) -> usize {
    let max_width = usize::from(fmt.rule_max_width).max(3);
    let cap = match terminal_width.filter(|&w| w > 0) {
        Some(detected) => usize::from(detected).min(max_width),
        None => max_width,
    };
    let header_width = header_lines
        .iter()
        .map(|line| strip_ansi_and_backticks_width(line))
        .max()
        .unwrap_or(1);
    header_width.min(cap.saturating_sub(2)).max(1)
}

fn format_optional_underline(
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

fn strip_ansi_and_backticks_width(s: &str) -> usize {
    let plain = strip_ansi(s);
    if plain.contains('`') {
        let without_backticks: String = plain.chars().filter(|&c| c != '`').collect();
        display_width_str(&without_backticks)
    } else {
        display_width_str(&plain)
    }
}

fn display_width_char(ch: char) -> usize {
    UnicodeWidthChar::width(ch).unwrap_or(0)
}

fn display_width_str(s: &str) -> usize {
    UnicodeWidthStr::width(s)
}

fn break_long_word(word: &str, max_width: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_width = 0usize;

    for ch in word.chars() {
        let ch_width = display_width_char(ch);
        if !current.is_empty() && ch_width > 0 && current_width + ch_width > max_width {
            chunks.push(std::mem::take(&mut current));
        }
        current.push(ch);
        current_width = display_width_str(&current);
    }

    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

fn wrap_line_to_width(line: &str, max_width: usize) -> Vec<String> {
    if line.trim().is_empty() {
        return vec![String::new()];
    }

    let expanded = line.replace('\t', "    ");
    let max_width = max_width.max(1);
    if display_width_str(&expanded) <= max_width {
        return vec![expanded];
    }

    let trimmed_start = expanded.trim_start_matches(' ');
    let leading_spaces = expanded.len() - trimmed_start.len();
    let mut current = if leading_spaces < max_width {
        " ".repeat(leading_spaces)
    } else {
        String::new()
    };
    let mut current_width = current.len();
    let mut has_word = false;
    let mut wrapped = Vec::new();

    for word in trimmed_start.split_whitespace() {
        let word_width = display_width_str(word);
        if word_width > max_width {
            if has_word {
                wrapped.push(std::mem::take(&mut current));
                current_width = 0;
                has_word = false;
            }
            let mut chunks = break_long_word(word, max_width).into_iter().peekable();
            while let Some(chunk) = chunks.next() {
                if chunks.peek().is_some() {
                    wrapped.push(chunk);
                } else {
                    current_width = display_width_str(&chunk);
                    current = chunk;
                    has_word = true;
                }
            }
            continue;
        }

        if !has_word {
            if current_width + word_width > max_width {
                current.clear();
                current_width = 0;
            }
            current.push_str(word);
            current_width += word_width;
            has_word = true;
        } else if current_width + 1 + word_width <= max_width {
            current.push(' ');
            current.push_str(word);
            current_width += 1 + word_width;
        } else {
            wrapped.push(std::mem::take(&mut current));
            current.push_str(word);
            current_width = word_width;
        }
    }

    if has_word || wrapped.is_empty() {
        wrapped.push(current);
    }
    wrapped
}

fn visible_width_ansi(s: &str) -> usize {
    if !s.contains('\x1b') {
        return display_width_str(s);
    }
    display_width_str(&strip_ansi(s))
}

fn scan_sgr_state(s: &str, active_sgr: &mut Option<String>) {
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            let mut seq = String::from("\x1b");
            if let Some(bracket) = chars.next() {
                seq.push(bracket);
            }
            for esc in chars.by_ref() {
                seq.push(esc);
                if esc.is_ascii_alphabetic() {
                    if esc == 'm' {
                        if seq == "\x1b[0m" || seq == "\x1b[m" {
                            *active_sgr = None;
                        } else {
                            *active_sgr = Some(seq);
                        }
                    }
                    break;
                }
            }
        }
    }
}

fn break_long_ansi_word(
    word: &str,
    max_width: usize,
    active_sgr: &mut Option<String>,
) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = active_sgr.clone().unwrap_or_default();
    let mut current_width = 0usize;
    let mut chars = word.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            let mut seq = String::from("\x1b");
            if let Some(bracket) = chars.next() {
                seq.push(bracket);
            }
            for esc in chars.by_ref() {
                seq.push(esc);
                if esc.is_ascii_alphabetic() {
                    if esc == 'm' {
                        if seq == "\x1b[0m" || seq == "\x1b[m" {
                            *active_sgr = None;
                        } else {
                            *active_sgr = Some(seq.clone());
                        }
                    }
                    break;
                }
            }
            current.push_str(&seq);
            continue;
        }

        let ch_width = display_width_char(ch);
        if current_width > 0 && ch_width > 0 && current_width + ch_width > max_width {
            if active_sgr.is_some() {
                current.push_str("\x1b[0m");
            }
            chunks.push(std::mem::take(&mut current));
            if let Some(ref sgr) = *active_sgr {
                current.push_str(sgr);
            }
        }
        current.push(ch);
        current_width = visible_width_ansi(&current);
    }

    if current_width > 0 || chunks.is_empty() {
        chunks.push(current);
    }
    chunks
}

fn wrap_ansi_line_to_width(line: &str, max_width: usize) -> Vec<String> {
    if !line.contains('\x1b') {
        return wrap_line_to_width(line, max_width);
    }
    if line.trim().is_empty() {
        return vec![String::new()];
    }

    let expanded = line.replace('\t', "    ");
    let max_width = max_width.max(1);
    if visible_width_ansi(&expanded) <= max_width {
        return vec![expanded];
    }

    let mut wrapped = Vec::new();
    let mut current = String::new();
    let mut current_width = 0usize;
    let mut has_word = false;
    let mut active_sgr: Option<String> = None;

    for word in expanded.split_whitespace() {
        let word_width = visible_width_ansi(word);
        if word_width > max_width {
            if has_word {
                if active_sgr.is_some() {
                    current.push_str("\x1b[0m");
                }
                wrapped.push(std::mem::take(&mut current));
                current_width = 0;
                has_word = false;
            }
            let mut chunks = break_long_ansi_word(word, max_width, &mut active_sgr)
                .into_iter()
                .peekable();
            while let Some(chunk) = chunks.next() {
                if chunks.peek().is_some() {
                    wrapped.push(chunk);
                } else {
                    current_width = visible_width_ansi(&chunk);
                    current = chunk;
                    has_word = true;
                }
            }
            continue;
        }

        if !has_word {
            if let Some(ref sgr) = active_sgr {
                current.push_str(sgr);
            }
            current.push_str(word);
            current_width = word_width;
            has_word = true;
            scan_sgr_state(word, &mut active_sgr);
        } else if current_width + 1 + word_width <= max_width {
            current.push(' ');
            current.push_str(word);
            current_width += 1 + word_width;
            scan_sgr_state(word, &mut active_sgr);
        } else {
            if active_sgr.is_some() {
                current.push_str("\x1b[0m");
            }
            wrapped.push(std::mem::take(&mut current));
            if let Some(ref sgr) = active_sgr {
                current.push_str(sgr);
            }
            current.push_str(word);
            current_width = word_width;
            scan_sgr_state(word, &mut active_sgr);
        }
    }

    if has_word || wrapped.is_empty() {
        if active_sgr.is_some() {
            current.push_str("\x1b[0m");
        }
        wrapped.push(current);
    }
    wrapped
}

fn format_markdown_blockquote(body_lines: &[&str]) -> String {
    body_lines
        .iter()
        .map(|line| {
            if line.trim().is_empty() {
                ">".to_owned()
            } else {
                format!("> {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_markdown_blockquote_card(
    header_lines: &[&str],
    body_lines: &[&str],
    fmt: &DisplayFormat,
    terminal_width: Option<u16>,
) -> String {
    let divider_width = markdown_divider_width(header_lines, fmt, terminal_width);
    let divider = format!(
        "> {}",
        repeat_rule_chars(MARKDOWN_CARD_DIVIDER_CHAR, divider_width)
    );
    let quoted_body = format_markdown_blockquote(body_lines);

    let mut lines = Vec::with_capacity(header_lines.len() + 2);
    lines.extend(header_lines.iter().map(|line| format!("> {line}")));
    lines.push(divider);
    lines.push(quoted_body);
    lines.join("\n")
}

fn format_terminal_box_lines(
    header_lines: &[&str],
    body_lines: &[&str],
    fmt: &DisplayFormat,
    color: bool,
    terminal_width: Option<u16>,
) -> Vec<String> {
    const MIN_BOX_WIDTH: usize = 20;
    let box_width = fmt.effective_rule_width(terminal_width).max(MIN_BOX_WIDTH);
    let inner_width = box_width.saturating_sub(4).max(1);
    let bar_ch = fmt.underline_char.chars().next().unwrap_or('─');
    let bar = repeat_rule_chars(bar_ch, box_width.saturating_sub(2));
    let (top, divider, left_border, right_border, bottom) = if color {
        (
            format!("\x1b[2m╭{bar}╮\x1b[0m"),
            format!("\x1b[2m├{bar}┤\x1b[0m"),
            "\x1b[2m│\x1b[0m ",
            " \x1b[2m│\x1b[0m",
            format!("\x1b[2m╰{bar}╯\x1b[0m"),
        )
    } else {
        (
            format!("╭{bar}╮"),
            format!("├{bar}┤"),
            "│ ",
            " │",
            format!("╰{bar}╯"),
        )
    };

    let mut lines = Vec::new();
    lines.push(top);
    for raw_header in header_lines {
        for wrapped in wrap_ansi_line_to_width(raw_header, inner_width) {
            let line_width = visible_width_ansi(&wrapped);
            let pad = inner_width.saturating_sub(line_width);
            lines.push(format!(
                "{left_border}{wrapped}{}{right_border}",
                " ".repeat(pad)
            ));
        }
    }
    lines.push(divider);
    for raw_line in body_lines {
        for wrapped in wrap_ansi_line_to_width(raw_line, inner_width) {
            let line_width = visible_width_ansi(&wrapped);
            let pad = inner_width.saturating_sub(line_width);
            lines.push(format!(
                "{left_border}{wrapped}{}{right_border}",
                " ".repeat(pad)
            ));
        }
    }
    lines.push(bottom);
    lines
}

fn normalized_body_lines(body: &str) -> Vec<&str> {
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

/// Formats a Unix millisecond timestamp as `YYYY-MM-DD HH:MM:SS UTC` using Howard Hinnant's
/// pure civil-from-days algorithm (zero external date crates).
pub fn format_utc_timestamp(ts: TimestampMs) -> String {
    let total_secs = ts.as_i64().div_euclid(1000);
    let days = total_secs.div_euclid(86_400);
    let sec_of_day = total_secs.rem_euclid(86_400);
    let hour = sec_of_day / 3600;
    let minute = (sec_of_day % 3600) / 60;
    let second = sec_of_day % 60;

    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };

    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC")
}

/// Formats a liveness warning for `send_message` when the target recipient is not actively listening.
pub fn format_recipient_warning(
    to_session: &str,
    status: RecipientStatus,
    last_seen_at: TimestampMs,
    now: TimestampMs,
    fmt: &DisplayFormat,
) -> Option<String> {
    if matches!(status, RecipientStatus::Listening) {
        return None;
    }
    let session_label = format_denoted_field(
        &fmt.session_emoji,
        &fmt.field_connector,
        to_session,
        false,
        false,
        RenderTarget::Plain,
    );
    let relative = format_relative_age(now, last_seen_at);
    let absolute = format_utc_timestamp(last_seen_at);
    match status {
        RecipientStatus::Listening => None,
        RecipientStatus::Idle => Some(format!(
            "ℹ️ {session_label} is not currently listening (last seen {relative} · {absolute}) — message queued."
        )),
        RecipientStatus::Stale => Some(format!(
            "⚠️ {session_label} is not active (last seen {relative} · {absolute}) — message queued; call revoke_message to cancel."
        )),
    }
}

/// Formats a message revocation confirmation line using [`DisplayFormat`] and [`RenderTarget`].
pub fn format_revoke_with_style(
    to_session: &str,
    id: i64,
    fmt: &DisplayFormat,
    target: RenderTarget,
) -> String {
    let session_part = format_denoted_field(
        &fmt.session_emoji,
        &fmt.field_connector,
        to_session,
        true,
        false,
        target,
    );
    let id_text = id.to_string();
    let seq_part = format_denoted_field(
        &fmt.sequence_emoji,
        &fmt.field_connector,
        &id_text,
        true,
        false,
        target,
    );
    format!(
        "↩️ ❯ {session_part}{}{seq_part} revoked",
        fmt.group_separator
    )
}

/// Formats a millisecond duration into a compact human-readable string (pure `std`).
///
/// - `< 1000ms` → `"420ms"`
/// - `< 60s` → `"4.2s"` (rounded to nearest tenth of a second, promoting `60.0s` to `"1m"`)
/// - `>= 60s` → `"1m 12s"` (or `"1m"` when remaining seconds are zero)
pub fn format_humantime_ms(ms: u64) -> String {
    if ms < 1_000 {
        return format!("{ms}ms");
    }
    let tenths = ms.saturating_add(50) / 100;
    if tenths < 600 {
        let secs = tenths / 10;
        let frac = tenths % 10;
        return format!("{secs}.{frac}s");
    }
    let total_secs = ms.saturating_add(500) / 1_000;
    let mins = total_secs / 60;
    let rem_secs = total_secs % 60;
    if rem_secs == 0 {
        format!("{mins}m")
    } else {
        format!("{mins}m {rem_secs}s")
    }
}

/// Formats a registration status line using the configured [`DisplayFormat`] and [`RenderTarget`].
pub fn format_registration_with_style(
    session_id: &str,
    mode: RegisterMode,
    fmt: &DisplayFormat,
    target: RenderTarget,
) -> String {
    let session = format_denoted_field(
        &fmt.session_emoji,
        &fmt.field_connector,
        session_id,
        true,
        false,
        target,
    );
    let status = match mode {
        RegisterMode::Listen => "listening for inbound messages",
        RegisterMode::OnDemand => "registered, check inbox on demand",
        RegisterMode::SendOnly => "registered, send-only",
    };
    format!("{} {session} {status}", fmt.register_prefix)
}

/// Formats a registration status line with an optional end-to-end duration suffix
/// (for example, ` (4.2s)`), omitting the suffix cleanly when `duration_ms` is `None`.
pub fn format_registration_with_style_and_duration(
    session_id: &str,
    mode: RegisterMode,
    duration_ms: Option<u64>,
    fmt: &DisplayFormat,
    target: RenderTarget,
) -> String {
    let base = format_registration_with_style(session_id, mode, fmt, target);
    match duration_ms {
        Some(ms) => format!("{base} ({})", format_humantime_ms(ms)),
        None => base,
    }
}

/// Formats a peer message (inbound or outbound) using [`DisplayFormat`] and [`RenderTarget`]
/// with unknown terminal width (uses `fmt.rule_fallback_width`).
pub fn format_message_with_style(
    prefix: &str,
    peer_session: &str,
    thread_id: Option<&str>,
    id: i64,
    body: &str,
    fmt: &DisplayFormat,
    target: RenderTarget,
) -> String {
    format_message_with_style_and_width(
        prefix,
        peer_session,
        thread_id,
        id,
        body,
        fmt,
        target,
        None,
    )
}

/// Formats a peer message (inbound or outbound) using [`DisplayFormat`], [`RenderTarget`],
/// and an optional detected `terminal_width`.
#[allow(clippy::too_many_arguments)]
pub fn format_message_with_style_and_width(
    prefix: &str,
    peer_session: &str,
    thread_id: Option<&str>,
    id: i64,
    body: &str,
    fmt: &DisplayFormat,
    target: RenderTarget,
    terminal_width: Option<u16>,
) -> String {
    format_message_with_style_and_age(
        prefix,
        peer_session,
        thread_id,
        id,
        None,
        body,
        fmt,
        target,
        terminal_width,
    )
}

/// Formats a peer message (inbound or outbound) using [`DisplayFormat`], [`RenderTarget`],
/// an optional relative send-age label (rendered after the sequence ID on inbound messages),
/// and an optional detected `terminal_width`.
#[allow(clippy::too_many_arguments)]
pub fn format_message_with_style_and_age(
    prefix: &str,
    peer_session: &str,
    thread_id: Option<&str>,
    id: i64,
    sent_age: Option<&str>,
    body: &str,
    fmt: &DisplayFormat,
    target: RenderTarget,
    terminal_width: Option<u16>,
) -> String {
    let session_part = format_denoted_field(
        &fmt.session_emoji,
        &fmt.field_connector,
        peer_session,
        true,
        false,
        target,
    );
    let id_text = id.to_string();
    let seq_part = format_denoted_field(
        &fmt.sequence_emoji,
        &fmt.field_connector,
        &id_text,
        true,
        false,
        target,
    );

    let mut meta_parts = vec![session_part];
    if let Some(thread) = normalized_thread_id(thread_id) {
        meta_parts.push(format_denoted_field(
            &fmt.thread_emoji,
            &fmt.field_connector,
            thread,
            !fmt.quote_thread,
            fmt.quote_thread,
            target,
        ));
    }
    meta_parts.push(seq_part);
    if let Some(age) = sent_age.map(str::trim).filter(|s| !s.is_empty()) {
        meta_parts.push(format_denoted_field(
            AGE_EMOJI,
            &fmt.field_connector,
            age,
            true,
            false,
            target,
        ));
    }
    let meta = meta_parts.join(&fmt.group_separator);

    let header_line = format!("{prefix} {meta}");
    let body_lines = normalized_body_lines(body);
    if body_lines.is_empty() {
        return format_optional_underline(&header_line, fmt, target, terminal_width);
    }

    match (fmt.frame_body, target) {
        (true, RenderTarget::Markdown) => {
            format_markdown_blockquote_card(&[&header_line], &body_lines, fmt, terminal_width)
        }
        (true, RenderTarget::Terminal { color }) => {
            format_terminal_box_lines(&[&header_line], &body_lines, fmt, color, terminal_width)
                .join("\n")
        }
        (true | false, RenderTarget::Plain)
        | (false, RenderTarget::Markdown | RenderTarget::Terminal { .. }) => {
            let normalized_body = body_lines
                .iter()
                .map(|line| if line.trim().is_empty() { "" } else { *line })
                .collect::<Vec<_>>()
                .join("\n");
            let header = format_optional_underline(&header_line, fmt, target, terminal_width);
            if matches!(target, RenderTarget::Plain) || fmt.underline_headers {
                format!("{header}\n{normalized_body}")
            } else {
                format!("{header}\n\n{normalized_body}")
            }
        }
    }
}

/// One recipient entry in a multi-recipient `send_message` rendered card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MultiRecipientItem<'a> {
    pub session_id: &'a str,
    pub message_id: Option<i64>,
}

/// Formats a multi-recipient (or dry-run) outbound message using [`DisplayFormat`] and
/// [`RenderTarget`] with unknown terminal width (uses `fmt.rule_fallback_width`).
pub fn format_multi_message_with_style(
    prefix: &str,
    recipients: &[MultiRecipientItem<'_>],
    thread_id: Option<&str>,
    body: &str,
    dry_run: bool,
    fmt: &DisplayFormat,
    target: RenderTarget,
) -> String {
    format_multi_message_with_style_and_width(
        prefix, recipients, thread_id, body, dry_run, fmt, target, None,
    )
}

/// Formats a multi-recipient (or dry-run) outbound message using [`DisplayFormat`],
/// [`RenderTarget`], and an optional detected `terminal_width`, preserving body newlines
/// verbatim and bounding horizontal rules to `fmt.effective_rule_width(terminal_width)`.
#[allow(clippy::too_many_arguments)]
pub fn format_multi_message_with_style_and_width(
    prefix: &str,
    recipients: &[MultiRecipientItem<'_>],
    thread_id: Option<&str>,
    body: &str,
    dry_run: bool,
    fmt: &DisplayFormat,
    target: RenderTarget,
    terminal_width: Option<u16>,
) -> String {
    let count = recipients.len();
    let count_label = if count == 1 {
        "1 recipient".to_owned()
    } else {
        format!("{count} recipients")
    };
    let session_part = format_denoted_field(
        &fmt.session_emoji,
        &fmt.field_connector,
        &count_label,
        true,
        false,
        target,
    );

    let ids: Vec<i64> = recipients.iter().filter_map(|r| r.message_id).collect();
    let seq_part = if dry_run || ids.is_empty() {
        None
    } else {
        let id_summary = match ids.as_slice() {
            [only] => only.to_string(),
            [a, b] => format!("{a}, {b}"),
            [a, b, c] => format!("{a}, {b}, {c}"),
            [first, .., last] => format!("{first}..={last}"),
            [] => String::new(),
        };
        Some(format_denoted_field(
            &fmt.sequence_emoji,
            &fmt.field_connector,
            &id_summary,
            true,
            false,
            target,
        ))
    };

    let mut meta_parts = vec![session_part];
    if let Some(thread) = normalized_thread_id(thread_id) {
        meta_parts.push(format_denoted_field(
            &fmt.thread_emoji,
            &fmt.field_connector,
            thread,
            !fmt.quote_thread,
            fmt.quote_thread,
            target,
        ));
    }
    if let Some(seq) = seq_part {
        meta_parts.push(seq);
    }
    let meta = meta_parts.join(&fmt.group_separator);
    let header_line = if dry_run {
        format!("{prefix} [dry-run] {meta}")
    } else {
        format!("{prefix} {meta}")
    };

    let recipients_label = if dry_run { "Matched" } else { "Recipients" };
    let recipients_summary = if recipients.is_empty() {
        "(none)".to_owned()
    } else {
        recipients
            .iter()
            .map(|item| match (target, item.message_id) {
                (RenderTarget::Markdown, Some(id)) => format!("`{}` (#{id})", item.session_id),
                (RenderTarget::Markdown, None) => format!("`{}`", item.session_id),
                (RenderTarget::Plain | RenderTarget::Terminal { .. }, Some(id)) => {
                    format!("{} (#{id})", item.session_id)
                }
                (RenderTarget::Plain | RenderTarget::Terminal { .. }, None) => {
                    item.session_id.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let recipients_line = format!("{recipients_label}: {recipients_summary}");

    let body_lines = normalized_body_lines(body);
    if body_lines.is_empty() {
        return match target {
            RenderTarget::Markdown => format!("{header_line}  \n{recipients_line}"),
            RenderTarget::Plain | RenderTarget::Terminal { .. } => {
                format!("{header_line}\n{recipients_line}")
            }
        };
    }

    match (fmt.frame_body, target) {
        (true, RenderTarget::Markdown) => format_markdown_blockquote_card(
            &[&header_line, &recipients_line],
            &body_lines,
            fmt,
            terminal_width,
        ),
        (true, RenderTarget::Terminal { color }) => format_terminal_box_lines(
            &[&header_line, &recipients_line],
            &body_lines,
            fmt,
            color,
            terminal_width,
        )
        .join("\n"),
        (true | false, RenderTarget::Plain)
        | (false, RenderTarget::Markdown | RenderTarget::Terminal { .. }) => {
            let normalized_body = body_lines
                .iter()
                .map(|line| if line.trim().is_empty() { "" } else { *line })
                .collect::<Vec<_>>()
                .join("\n");
            let header = format_optional_underline(&header_line, fmt, target, terminal_width);
            format!("{header}\n{recipients_line}\n{normalized_body}")
        }
    }
}

/// Formats active sessions using [`DisplayFormat`] and [`RenderTarget`].
pub fn format_sessions_with_style(
    rows: &[SessionRow<'_>],
    fmt: &DisplayFormat,
    target: RenderTarget,
) -> String {
    let count_text = rows.len().to_string();
    let count_part = format_denoted_field(
        &fmt.session_emoji,
        &fmt.field_connector,
        &count_text,
        true,
        false,
        target,
    );
    let header = format!("{} {count_part}", fmt.sessions_prefix);
    if rows.is_empty() {
        return header;
    }

    match target {
        RenderTarget::Markdown => {
            let md_rows = rows
                .iter()
                .map(|row| {
                    format!(
                        "| `{}` | `{}` | {} | `{}` |",
                        row.session_id, row.vendor, row.unread_count, row.workspace
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            format!(
                "{header}\n\n| Session | Vendor | Unread | Workspace |\n| --- | --- | ---: | --- |\n{md_rows}"
            )
        }
        RenderTarget::Plain | RenderTarget::Terminal { .. } => {
            let color = matches!(target, RenderTarget::Terminal { color: true });
            let w0 = rows
                .iter()
                .map(|r| r.session_id.len())
                .max()
                .unwrap_or(0)
                .max("Session".len());
            let w1 = rows
                .iter()
                .map(|r| r.vendor.len())
                .max()
                .unwrap_or(0)
                .max("Vendor".len());
            let w2 = rows
                .iter()
                .map(|r| r.unread_count.to_string().len())
                .max()
                .unwrap_or(0)
                .max("Unread".len());
            let w3 = rows
                .iter()
                .map(|r| r.workspace.len())
                .max()
                .unwrap_or(0)
                .max("Workspace".len());

            let h = |n: usize| "─".repeat(n + 2);
            let top = format!("┌{}┬{}┬{}┬{}┐", h(w0), h(w1), h(w2), h(w3));
            let mid = format!("├{}┼{}┼{}┼{}┤", h(w0), h(w1), h(w2), h(w3));
            let bot = format!("└{}┴{}┴{}┴{}┘", h(w0), h(w1), h(w2), h(w3));
            let head_row = if color {
                format!(
                    "│ \x1b[1m{:<w0$}\x1b[0m │ \x1b[1m{:<w1$}\x1b[0m │ \x1b[1m{:>w2$}\x1b[0m │ \x1b[1m{:<w3$}\x1b[0m │",
                    "Session", "Vendor", "Unread", "Workspace"
                )
            } else {
                format!(
                    "│ {:<w0$} │ {:<w1$} │ {:>w2$} │ {:<w3$} │",
                    "Session", "Vendor", "Unread", "Workspace"
                )
            };
            let body_rows = rows
                .iter()
                .map(|row| {
                    let session = row.session_id;
                    let vendor = row.vendor;
                    let unread = row.unread_count;
                    let workspace = row.workspace;
                    if color {
                        format!(
                            "│ \x1b[36m{session:<w0$}\x1b[0m │ {vendor:<w1$} │ {unread:>w2$} │ {workspace:<w3$} │"
                        )
                    } else {
                        format!("│ {session:<w0$} │ {vendor:<w1$} │ {unread:>w2$} │ {workspace:<w3$} │")
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            format!("{header}\n\n{top}\n{head_row}\n{mid}\n{body_rows}\n{bot}")
        }
    }
}

/// Renders a complete, realistic multi-turn example exchange using `fmt` and `target`
/// with unknown terminal width (uses `fmt.rule_fallback_width`).
pub fn render_example_exchange(fmt: &DisplayFormat, target: RenderTarget) -> String {
    render_example_exchange_with_width(fmt, target, None)
}

/// Renders a complete, realistic multi-turn example exchange using `fmt`, `target`, and an
/// optional detected `terminal_width`.
pub fn render_example_exchange_with_width(
    fmt: &DisplayFormat,
    target: RenderTarget,
    terminal_width: Option<u16>,
) -> String {
    let section_title = |emoji: &str, title: &str| match target {
        RenderTarget::Markdown => format!("### {emoji} {title}"),
        RenderTarget::Terminal { color: true } => {
            let bar = "═".repeat(strip_ansi_and_backticks_width(&format!("{emoji} {title}")));
            format!("\x1b[1;35m{emoji} {title}\x1b[0m\n\x1b[2;35m{bar}\x1b[0m")
        }
        RenderTarget::Plain | RenderTarget::Terminal { color: false } => {
            let bar = "═".repeat(strip_ansi_and_backticks_width(&format!("{emoji} {title}")));
            format!("{emoji} {title}\n{bar}")
        }
    };
    let tool_line = |ts: &str, prefix: &str, action: &str, suffix: &str| match target {
        RenderTarget::Markdown => {
            if suffix.is_empty() {
                format!("● `[{ts}]` `{prefix} agentelegraph: {action}`")
            } else {
                format!("● `[{ts}]` `{prefix} agentelegraph: {action}` *{suffix}*")
            }
        }
        RenderTarget::Terminal { color: true } => {
            if suffix.is_empty() {
                format!("\x1b[32m●\x1b[0m \x1b[2m[{ts}]\x1b[0m {prefix} agentelegraph: {action}")
            } else {
                format!(
                    "\x1b[32m●\x1b[0m \x1b[2m[{ts}]\x1b[0m {prefix} agentelegraph: {action} \x1b[2m({suffix})\x1b[0m"
                )
            }
        }
        RenderTarget::Plain | RenderTarget::Terminal { color: false } => {
            if suffix.is_empty() {
                format!("● [{ts}] {prefix} agentelegraph: {action}")
            } else {
                format!("● [{ts}] {prefix} agentelegraph: {action} ({suffix})")
            }
        }
    };
    let stack = |lines: &[String]| match target {
        RenderTarget::Markdown => lines.join("  \n"),
        RenderTarget::Plain | RenderTarget::Terminal { .. } => lines.join("\n"),
    };
    let section_gap = match target {
        RenderTarget::Markdown => "\n\n---\n\n",
        RenderTarget::Plain | RenderTarget::Terminal { .. } => "\n\n\n",
    };

    let reg_listen =
        format_registration_with_style("agentelegraph", RegisterMode::Listen, fmt, target);
    let reg_ondemand =
        format_registration_with_style("agentelegraph", RegisterMode::OnDemand, fmt, target);
    let reg_sendonly =
        format_registration_with_style("agentelegraph", RegisterMode::SendOnly, fmt, target);

    let outbound_threaded = format_message_with_style_and_width(
        &fmt.outbound_prefix,
        "reviewer-agy",
        Some("Round-trip check"),
        12,
        "Hey reviewer — live round-trip check from `agentelegraph`.\nLet me know once you see this and whether PR #42 is green.",
        fmt,
        target,
        terminal_width,
    );

    let inbound_threaded = format_message_with_style_and_age(
        &fmt.inbound_prefix,
        "reviewer-agy",
        Some("Round-trip check"),
        13,
        Some("just now"),
        "Received!\nPR #42 is green and ready to merge.",
        fmt,
        target,
        terminal_width,
    );

    let inbound_unthreaded = format_message_with_style_and_age(
        &fmt.inbound_prefix,
        "ops-agent",
        None,
        14,
        Some("2m 15s ago"),
        "Switch complete — `agentelegraph` daemon restarted cleanly.",
        fmt,
        target,
        terminal_width,
    );

    let sessions = format_sessions_with_style(
        &[
            SessionRow {
                session_id: "agentelegraph",
                vendor: "antigravity",
                unread_count: 0,
                workspace: "agentelegraph",
            },
            SessionRow {
                session_id: "reviewer-agy",
                vendor: "antigravity",
                unread_count: 0,
                workspace: "api-service",
            },
            SessionRow {
                session_id: "ops-agent",
                vendor: "claude-code",
                unread_count: 1,
                workspace: "infra-config",
            },
        ],
        fmt,
        target,
    );

    [
        format!(
            "{}\n\n{}\n\n{}",
            section_title("🧭", "1. Registering & parking listener"),
            stack(&[
                tool_line("16:42:01", &fmt.register_prefix, "Registering session", ""),
                tool_line(
                    "16:42:02",
                    &fmt.register_prefix,
                    "Listening for inbound messages",
                    "running"
                ),
            ]),
            stack(&[reg_listen, reg_ondemand, reg_sendonly]),
        ),
        format!(
            "{}\n\n{}\n\n{outbound_threaded}",
            section_title("📝", "2. Sending a threaded message"),
            tool_line("16:42:10", &fmt.outbound_prefix, "Sending message", ""),
        ),
        format!(
            "{}\n\n{}\n\n{inbound_threaded}",
            section_title("💬", "3. Receiving a threaded reply & re-parking"),
            stack(&[
                tool_line(
                    "16:42:14",
                    &fmt.inbound_prefix,
                    "Listening for inbound messages",
                    "completed"
                ),
                tool_line(
                    "16:42:15",
                    &fmt.register_prefix,
                    "Listening for inbound messages",
                    "running"
                ),
            ]),
        ),
        format!(
            "{}\n\n{inbound_unthreaded}",
            section_title("🔔", "4. Receiving an unthreaded message"),
        ),
        format!(
            "{}\n\n{}\n\n{sessions}",
            section_title("🗂️", "5. Listing active sessions"),
            tool_line(
                "16:42:30",
                &fmt.sessions_prefix,
                "Listing active sessions",
                ""
            ),
        ),
    ]
    .join(section_gap)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::collections::BTreeMap;

    use crate::core::harness::Harness;
    use crate::core::model::{DeliveryState, MessageId, SessionId, TimestampMs};

    use super::*;

    fn sample_message(id: i64, from: &str, thread_id: Option<&str>, body: &str) -> MessageRecord {
        MessageRecord {
            id: MessageId::new(id).unwrap(),
            from_session: SessionId::parse(from).unwrap(),
            to_session: SessionId::parse("receiver").unwrap(),
            thread_id: thread_id.map(ToOwned::to_owned),
            body: body.to_owned(),
            metadata: BTreeMap::new(),
            state: DeliveryState::Pending,
            created_at: TimestampMs::new(1000).unwrap(),
            delivered_at: None,
            revoked_at: None,
        }
    }

    #[test]
    fn capability_maps_known_and_unknown_vendors() {
        assert_eq!(
            inbound_display_capability("claude-code"),
            InboundDisplayCapability::ProgrammaticChannelAndHook
        );
        assert_eq!(
            inbound_display_capability("Claude"),
            InboundDisplayCapability::ProgrammaticChannelAndHook
        );
        assert!(inbound_display_capability("claude-code").is_programmatic());

        assert_eq!(
            inbound_display_capability("opencode"),
            InboundDisplayCapability::ProgrammaticTuiToast
        );
        assert_eq!(
            inbound_display_capability("open-code"),
            InboundDisplayCapability::ProgrammaticTuiToast
        );
        assert!(inbound_display_capability("opencode").is_programmatic());

        assert_eq!(
            inbound_display_capability("antigravity"),
            InboundDisplayCapability::SkillEcho
        );
        assert_eq!(
            inbound_display_capability("agy"),
            InboundDisplayCapability::SkillEcho
        );
        assert_eq!(
            inbound_display_capability("codex"),
            InboundDisplayCapability::SkillEcho
        );
        assert_eq!(
            inbound_display_capability("custom-agent"),
            InboundDisplayCapability::SkillEcho
        );
        assert_eq!(
            inbound_display_capability("   "),
            InboundDisplayCapability::SkillEcho
        );
        assert!(!inbound_display_capability("antigravity").is_programmatic());
        assert!(!inbound_display_capability("codex").is_programmatic());
        assert!(!inbound_display_capability("unknown").is_programmatic());

        assert_eq!(
            ClientVendor::Known(Harness::ClaudeCode).inbound_display_capability(),
            InboundDisplayCapability::ProgrammaticChannelAndHook
        );
        assert_eq!(
            ClientVendor::Known(Harness::OpenCode).inbound_display_capability(),
            InboundDisplayCapability::ProgrammaticTuiToast
        );
    }

    #[test]
    fn format_markdown_handles_single_line_multiline_and_thread_id() {
        let fmt = DisplayFormat::default();
        let single = sample_message(4, "agy-1", None, "Ready for review");
        let single_expected_header = "📩 ❮❮❮ 🤖·`agy-1`  🔖·`4`";
        let single_divider = "┄".repeat(strip_ansi_and_backticks_width(single_expected_header));
        assert_eq!(
            format_message_with_style(
                &fmt.inbound_prefix,
                single.from_session.as_str(),
                single.thread_id.as_deref(),
                single.id.as_i64(),
                &single.body,
                &fmt,
                RenderTarget::Markdown,
            ),
            format!("> {single_expected_header}\n> {single_divider}\n> Ready for review")
        );

        let threaded_multiline = sample_message(
            12,
            "claude-reviewer",
            Some("PR review"),
            "Line one\n\nLine three",
        );
        let threaded_header = "📩 ❮❮❮ 🤖·`claude-reviewer`  🧵·`\"PR review\"`  🔖·`12`";
        let threaded_divider = "┄".repeat(strip_ansi_and_backticks_width(threaded_header));
        assert_eq!(
            format_message_with_style(
                &fmt.inbound_prefix,
                threaded_multiline.from_session.as_str(),
                threaded_multiline.thread_id.as_deref(),
                threaded_multiline.id.as_i64(),
                &threaded_multiline.body,
                &fmt,
                RenderTarget::Markdown,
            ),
            format!("> {threaded_header}\n> {threaded_divider}\n> Line one\n>\n> Line three")
        );
    }

    #[test]
    fn format_preserves_long_lines_newlines_empty_and_trailing_newlines_with_capped_rules() {
        let fmt = DisplayFormat::default();
        let long_line = "This single sentence is intentionally well over eighty characters long so we can verify that agentelegraph never hard-wraps or breaks sender lines.";
        assert!(long_line.len() > 80);
        let body = format!(
            "{long_line}\n\n  indented line\r\n- Bullet item staying on one line even past sixty columns\n```rust\nlet x = 1;\n```\n\n"
        );

        // Markdown emits pure `> ` blockquote cards with an inner divider and zero hard-wrapping.
        let rendered_markdown = format_message_with_style(
            &fmt.inbound_prefix,
            "ops",
            None,
            7,
            &body,
            &fmt,
            RenderTarget::Markdown,
        );
        let lines: Vec<&str> = rendered_markdown.lines().collect();
        let expected_md_header = "📩 ❮❮❮ 🤖·`ops`  🔖·`7`";
        let expected_ops_divider = "┄".repeat(strip_ansi_and_backticks_width(expected_md_header));
        assert_eq!(
            lines.len(),
            9,
            "must not invent stray trailing lines: {lines:?}"
        );
        assert_eq!(lines[0], format!("> {expected_md_header}"));
        assert_eq!(lines[1], format!("> {expected_ops_divider}"));
        assert_eq!(lines[2], format!("> {long_line}"));
        assert_eq!(lines[3], ">");
        assert_eq!(lines[4], ">   indented line");
        assert_eq!(
            lines[5],
            "> - Bullet item staying on one line even past sixty columns"
        );
        assert_eq!(lines[6], "> ```rust");
        assert_eq!(lines[7], "> let x = 1;");
        assert_eq!(lines[8], "> ```");
        assert!(!rendered_markdown.contains('╭'));
        assert!(!rendered_markdown.contains('├'));
        assert!(!rendered_markdown.contains('╰'));
        assert!(!rendered_markdown.contains('╮'));

        // Wide known terminal (>= 120) caps closed box width at rule_max_width (120 columns) and wraps body lines.
        let rendered_wide = format_message_with_style_and_width(
            &fmt.inbound_prefix,
            "ops",
            None,
            7,
            long_line,
            &fmt,
            RenderTarget::Terminal { color: false },
            Some(160),
        );
        let wide_lines: Vec<&str> = rendered_wide.lines().collect();
        assert_eq!(wide_lines[0], format!("╭{}╮", "─".repeat(118)));
        assert!(wide_lines[1].starts_with("│ 📩 ❮❮❮ 🤖·ops  🔖·7"));
        assert_eq!(wide_lines[2], format!("├{}┤", "─".repeat(118)));
        assert_eq!(
            wide_lines.last().copied(),
            Some(format!("╰{}╯", "─".repeat(118))).as_deref()
        );
        assert!(
            wide_lines.len() >= 6,
            "long line must wrap inside 120-col box: {wide_lines:?}"
        );
        for box_line in &wide_lines {
            assert_eq!(
                display_width_str(box_line),
                120,
                "misaligned row: {box_line:?}"
            );
        }

        // Known terminal width between 80 and 120 (e.g. 95) renders a 95-col closed box.
        let rendered_medium = format_message_with_style_and_width(
            &fmt.inbound_prefix,
            "ops",
            None,
            7,
            long_line,
            &fmt,
            RenderTarget::Terminal { color: false },
            Some(95),
        );
        let medium_lines: Vec<&str> = rendered_medium.lines().collect();
        assert_eq!(medium_lines[0], format!("╭{}╮", "─".repeat(93)));
        assert_eq!(medium_lines[2], format!("├{}┤", "─".repeat(93)));
        assert_eq!(
            medium_lines.last().copied(),
            Some(format!("╰{}╯", "─".repeat(93))).as_deref()
        );
        for box_line in &medium_lines {
            assert_eq!(
                display_width_str(box_line),
                95,
                "misaligned row: {box_line:?}"
            );
        }

        // Narrow known terminal (< 80) shrinks closed box to detected_width so lines never overflow.
        let rendered_narrow = format_message_with_style_and_width(
            &fmt.inbound_prefix,
            "ops",
            None,
            7,
            long_line,
            &fmt,
            RenderTarget::Terminal { color: false },
            Some(46),
        );
        let narrow_lines: Vec<&str> = rendered_narrow.lines().collect();
        assert_eq!(narrow_lines[0], format!("╭{}╮", "─".repeat(44)));
        assert_eq!(narrow_lines[2], format!("├{}┤", "─".repeat(44)));
        assert_eq!(
            narrow_lines.last().copied(),
            Some(format!("╰{}╯", "─".repeat(44))).as_deref()
        );
        for box_line in &narrow_lines {
            assert_eq!(
                display_width_str(box_line),
                46,
                "misaligned row: {box_line:?}"
            );
        }

        // Unframed header underline also respects unknown (80), max (120), and narrow detected widths.
        let unframed = DisplayFormat {
            frame_body: false,
            underline_headers: true,
            ..DisplayFormat::default()
        };
        let unframed_unknown = format_message_with_style_and_width(
            &unframed.inbound_prefix,
            "ops",
            None,
            7,
            "Body\n",
            &unframed,
            RenderTarget::Terminal { color: false },
            None,
        );
        assert_eq!(
            unframed_unknown,
            format!("📩 ❮❮❮ 🤖·ops  🔖·7\n{}\nBody", "─".repeat(80))
        );
        let unframed_wide = format_message_with_style_and_width(
            &unframed.inbound_prefix,
            "ops",
            None,
            7,
            "Body",
            &unframed,
            RenderTarget::Terminal { color: false },
            Some(160),
        );
        assert_eq!(
            unframed_wide,
            format!("📩 ❮❮❮ 🤖·ops  🔖·7\n{}\nBody", "─".repeat(120))
        );
        let unframed_narrow = format_message_with_style_and_width(
            &unframed.inbound_prefix,
            "ops",
            None,
            7,
            "Body",
            &unframed,
            RenderTarget::Markdown,
            Some(52),
        );
        assert_eq!(
            unframed_narrow,
            format!("📩 ❮❮❮ 🤖·`ops`  🔖·`7`  \n{}  \nBody", "─".repeat(52))
        );

        // Empty or whitespace-only bodies produce header/underline only without inventing card frames.
        assert_eq!(
            format_message_with_style(
                &fmt.inbound_prefix,
                "ops",
                None,
                7,
                "",
                &fmt,
                RenderTarget::Terminal { color: false },
            ),
            format!("📩 ❮❮❮ 🤖·ops  🔖·7\n{}", "─".repeat(80))
        );
        assert_eq!(
            format_message_with_style(
                &fmt.inbound_prefix,
                "ops",
                None,
                7,
                "  \n\t\n",
                &fmt,
                RenderTarget::Plain,
            ),
            "📩 ❮❮❮ 🤖·ops  🔖·7"
        );
    }

    #[test]
    fn format_terminal_closed_box_wraps_words_paragraphs_and_long_urls_with_right_alignment() {
        let fmt = DisplayFormat::default();
        let url = "https://example.com/very/long/unbroken/path/segment/that/exceeds/forty/columns";
        let body = format!(
            "First paragraph has several words that wrap cleanly at the terminal width.\n\n{url}\n\nShort line."
        );

        for width in [40u16, 80u16] {
            let rendered = format_message_with_style_and_width(
                &fmt.outbound_prefix,
                "reviewer-agy",
                Some("Wrap test"),
                21,
                &body,
                &fmt,
                RenderTarget::Terminal { color: false },
                Some(width),
            );
            let lines: Vec<&str> = rendered.lines().collect();
            let expected_width = usize::from(width);
            assert_eq!(lines[0], format!("╭{}╮", "─".repeat(expected_width - 2)));
            assert_eq!(
                lines.last().copied(),
                Some(format!("╰{}╯", "─".repeat(expected_width - 2))).as_deref()
            );

            let divider_line = format!("├{}┤", "─".repeat(expected_width - 2));
            let divider_idx = lines
                .iter()
                .position(|&row| row == divider_line)
                .expect("terminal closed box must include header/body divider");
            assert!(divider_idx >= 2, "header must occupy at least one row");

            for row in &lines {
                assert_eq!(
                    display_width_str(row),
                    expected_width,
                    "right border misaligned for width {width}: {row:?}"
                );
            }

            let body_rows = &lines[divider_idx + 1..lines.len() - 1];
            for row in body_rows {
                assert!(row.starts_with("│ "), "missing left border: {row:?}");
                assert!(row.ends_with(" │"), "missing right border: {row:?}");
            }

            // Blank lines between paragraphs must be preserved as empty padded rows.
            let empty_row = format!("│{}│", " ".repeat(expected_width - 2));
            let empty_count = body_rows.iter().filter(|&&row| row == empty_row).count();
            assert_eq!(
                empty_count, 2,
                "expected two preserved blank paragraph rows for width {width}: {body_rows:?}"
            );

            // Reassembling non-blank rows must preserve the full broken URL with zero data loss.
            let joined_inner: String = body_rows
                .iter()
                .map(|row| {
                    row.trim_start_matches("│ ")
                        .trim_end_matches(" │")
                        .trim_end()
                })
                .collect::<Vec<_>>()
                .join("");
            assert!(
                joined_inner.contains(url),
                "broken URL must preserve every character: {joined_inner:?}"
            );
        }

        // ANSI-colored terminal boxes align identically (including wrapped colored headers) once ANSI escapes are stripped.
        let colored = format_message_with_style_and_width(
            &fmt.outbound_prefix,
            "reviewer-agy",
            Some("Wrap test with long colored thread"),
            22,
            &body,
            &fmt,
            RenderTarget::Terminal { color: true },
            Some(40),
        );
        let colored_lines: Vec<&str> = colored.lines().collect();
        assert_eq!(
            colored_lines[0],
            format!("\x1b[2m╭{}╮\x1b[0m", "─".repeat(38))
        );
        assert!(
            colored_lines
                .iter()
                .any(|&line| line == format!("\x1b[2m├{}┤\x1b[0m", "─".repeat(38))),
            "colored box must include dimmed divider: {colored_lines:?}"
        );
        for box_line in &colored_lines {
            assert_eq!(
                visible_width_ansi(box_line),
                40,
                "colored box row misaligned: {box_line:?}"
            );
        }
    }

    #[test]
    fn parse_columns_env_and_effective_rule_width_handle_edge_cases() {
        assert_eq!(parse_columns_env(None), None);
        assert_eq!(parse_columns_env(Some("")), None);
        assert_eq!(parse_columns_env(Some("  ")), None);
        assert_eq!(parse_columns_env(Some("0")), None);
        assert_eq!(parse_columns_env(Some("invalid")), None);
        assert_eq!(parse_columns_env(Some(" 72 ")), Some(72));
        assert_eq!(parse_columns_env(Some("999999")), Some(u16::MAX));

        let fmt = DisplayFormat::default();
        assert_eq!(fmt.effective_rule_width(None), 80);
        assert_eq!(fmt.effective_rule_width(Some(0)), 80);
        assert_eq!(fmt.effective_rule_width(Some(42)), 42);
        assert_eq!(fmt.effective_rule_width(Some(95)), 95);
        assert_eq!(fmt.effective_rule_width(Some(120)), 120);
        assert_eq!(fmt.effective_rule_width(Some(160)), 120);

        let tight_max = DisplayFormat {
            rule_max_width: 50,
            ..DisplayFormat::default()
        };
        assert_eq!(tight_max.effective_rule_width(None), 50);
        assert_eq!(tight_max.effective_rule_width(Some(72)), 50);
        assert_eq!(tight_max.effective_rule_width(Some(35)), 35);
    }

    #[test]
    fn format_outbound_registration_and_sessions_markdown_match_canonical_templates() {
        let fmt = DisplayFormat::default();
        let single = sample_message(4, "agy-1", None, "Ready for review");
        let single_header = "📤 ❯❯❯ 🤖·`receiver`  🔖·`4`";
        let single_divider = "┄".repeat(strip_ansi_and_backticks_width(single_header));
        assert_eq!(
            format_message_with_style(
                &fmt.outbound_prefix,
                single.to_session.as_str(),
                single.thread_id.as_deref(),
                single.id.as_i64(),
                &single.body,
                &fmt,
                RenderTarget::Markdown,
            ),
            format!("> {single_header}\n> {single_divider}\n> Ready for review")
        );

        let threaded = sample_message(12, "agy-1", Some("PR review"), "Line one\nLine two");
        let threaded_header = "📤 ❯❯❯ 🤖·`receiver`  🧵·`\"PR review\"`  🔖·`12`";
        let threaded_divider = "┄".repeat(strip_ansi_and_backticks_width(threaded_header));
        assert_eq!(
            format_message_with_style(
                &fmt.outbound_prefix,
                threaded.to_session.as_str(),
                threaded.thread_id.as_deref(),
                threaded.id.as_i64(),
                &threaded.body,
                &fmt,
                RenderTarget::Markdown,
            ),
            format!("> {threaded_header}\n> {threaded_divider}\n> Line one\n> Line two")
        );

        assert_eq!(
            format_registration_with_style(
                "agy-main",
                RegisterMode::Listen,
                &fmt,
                RenderTarget::Markdown
            ),
            "📡 ❯ 🤖·`agy-main` listening for inbound messages"
        );
        assert_eq!(
            format_registration_with_style(
                "agy-main",
                RegisterMode::OnDemand,
                &fmt,
                RenderTarget::Markdown
            ),
            "📡 ❯ 🤖·`agy-main` registered, check inbox on demand"
        );
        assert_eq!(
            format_registration_with_style(
                "agy-main",
                RegisterMode::SendOnly,
                &fmt,
                RenderTarget::Markdown
            ),
            "📡 ❯ 🤖·`agy-main` registered, send-only"
        );
        assert_eq!(
            format_registration_with_style_and_duration(
                "agentelegraph",
                RegisterMode::Listen,
                Some(4_200),
                &fmt,
                RenderTarget::Markdown
            ),
            "📡 ❯ 🤖·`agentelegraph` listening for inbound messages (4.2s)"
        );
        assert_eq!(
            format_registration_with_style_and_duration(
                "agentelegraph",
                RegisterMode::Listen,
                None,
                &fmt,
                RenderTarget::Markdown
            ),
            "📡 ❯ 🤖·`agentelegraph` listening for inbound messages"
        );

        assert_eq!(
            format_sessions_with_style(&[], &fmt, RenderTarget::Markdown),
            "📋 ❯ 🤖·`0`"
        );

        let peer = PeerSummary {
            session_id: SessionId::parse("claude-1").unwrap(),
            vendor: ClientVendor::Known(Harness::ClaudeCode),
            workspace: "agentelegraph".to_owned(),
            description: Some("reviewer".to_owned()),
            supports_claude_channel: true,
            mode: RegisterMode::Listen,
            registered_at: TimestampMs::new(1000).unwrap(),
            last_seen_at: TimestampMs::new(2000).unwrap(),
            unread_count: 2,
        };
        let rows = [SessionRow::from(&peer)];
        assert_eq!(
            format_sessions_with_style(&rows, &fmt, RenderTarget::Markdown),
            "📋 ❯ 🤖·`1`\n\n| Session | Vendor | Unread | Workspace |\n| --- | --- | ---: | --- |\n| `claude-1` | `claude-code` | 2 | `agentelegraph` |"
        );
    }

    #[test]
    fn format_plain_handles_optional_thread_id_and_multiline_body() {
        let fmt = DisplayFormat::default();
        let simple = sample_message(5, "codex-1", None, "Build succeeded");
        assert_eq!(
            format_inbound_plain_with_style(&simple, &fmt),
            "📩 ❮❮❮ 🤖·codex-1  🔖·5\nBuild succeeded"
        );

        let threaded = sample_message(9, "agy-main", Some("CI run"), "Checks green\nAll 42 passed");
        assert_eq!(
            format_inbound_plain_with_style(&threaded, &fmt),
            "📩 ❮❮❮ 🤖·agy-main  🧵·\"CI run\"  🔖·9\nChecks green\nAll 42 passed"
        );

        let blank_thread = sample_message(10, "agy-main", Some("   "), "Blank thread ignored");
        assert_eq!(
            format_inbound_plain_with_style(&blank_thread, &fmt),
            "📩 ❮❮❮ 🤖·agy-main  🔖·10\nBlank thread ignored"
        );
    }

    #[test]
    fn format_batch_plain_summaries_returns_none_for_empty_and_joins_multiple() {
        let fmt = DisplayFormat::default();
        assert_eq!(
            format_inbound_batch_plain_summaries_with_style(&[], &fmt),
            None
        );

        let m1 = sample_message(1, "agy-1", None, "First");
        let m2 = sample_message(2, "codex-1", Some("Round-trip check"), "Second");
        let summaries = [
            InboundMessageSummary::from(&m1),
            InboundMessageSummary::from(&m2),
        ];
        assert_eq!(
            format_inbound_batch_plain_summaries_with_style(&summaries, &fmt),
            Some(
                "📩 ❮❮❮ 🤖·agy-1  🔖·1\nFirst\n📩 ❮❮❮ 🤖·codex-1  🧵·\"Round-trip check\"  🔖·2\nSecond"
                    .to_owned()
            )
        );

        let custom_fmt = DisplayFormat {
            inbound_prefix: "IN".to_owned(),
            session_emoji: "@".to_owned(),
            thread_emoji: "#".to_owned(),
            sequence_emoji: "id=".to_owned(),
            field_connector: "".to_owned(),
            group_separator: " | ".to_owned(),
            quote_thread: false,
            frame_body: true,
            ..DisplayFormat::default()
        };
        assert_eq!(
            format_inbound_plain_with_style(&m2, &custom_fmt),
            "IN @codex-1 | #Round-trip check | id=2\nSecond"
        );
    }

    #[test]
    fn detect_render_target_respects_mode_tty_agent_context_and_no_color() {
        assert_eq!(
            detect_render_target(PreviewMode::Markdown, true, false, false),
            RenderTarget::Markdown
        );
        assert_eq!(
            detect_render_target(PreviewMode::Terminal, false, true, false),
            RenderTarget::Terminal { color: true }
        );
        assert_eq!(
            detect_render_target(PreviewMode::Terminal, true, false, true),
            RenderTarget::Terminal { color: false }
        );
        assert_eq!(
            detect_render_target(PreviewMode::Auto, true, true, false),
            RenderTarget::Markdown
        );
        assert_eq!(
            detect_render_target(PreviewMode::Auto, false, false, false),
            RenderTarget::Markdown
        );
        assert_eq!(
            detect_render_target(PreviewMode::Auto, true, false, false),
            RenderTarget::Terminal { color: true }
        );
        assert_eq!(
            detect_render_target(PreviewMode::Auto, true, false, true),
            RenderTarget::Terminal { color: false }
        );
    }

    #[test]
    fn style_formatters_and_example_exchange_cover_markdown_and_terminal_targets() {
        let fmt = DisplayFormat::default();

        let unframed = DisplayFormat {
            underline_headers: false,
            frame_body: false,
            quote_thread: false,
            ..fmt.clone()
        };
        let unframed_header = "📩 ❮❮❮ 🤖·`agy-1`  🧵·`PR review`  🔖·`7`";
        assert_eq!(
            format_message_with_style(
                &unframed.inbound_prefix,
                "agy-1",
                Some("PR review"),
                7,
                "Line one\nLine two",
                &unframed,
                RenderTarget::Markdown,
            ),
            format!("{unframed_header}\n\nLine one\nLine two")
        );

        let md_preview = render_example_exchange(&fmt, RenderTarget::Markdown);
        assert!(md_preview.contains("### 🧭 1. Registering & parking listener"));
        assert!(md_preview.contains("📡 ❯ 🤖·`agentelegraph` listening for inbound messages"));
        assert!(
            md_preview
                .contains("> 📤 ❯❯❯ 🤖·`reviewer-agy`  🧵·`\"Round-trip check\"`  🔖·`12`\n> ┄")
        );
        assert!(md_preview.contains(
            "> 📩 ❮❮❮ 🤖·`reviewer-agy`  🧵·`\"Round-trip check\"`  🔖·`13`  🕒·`just now`\n> ┄"
        ));
        assert!(md_preview.contains("> 📩 ❮❮❮ 🤖·`ops-agent`  🔖·`14`  🕒·`2m 15s ago`\n> ┄"));
        assert!(!md_preview.contains("╭─"));
        assert!(!md_preview.contains("├─"));
        assert!(!md_preview.contains("╰─"));
        assert!(!md_preview.contains('▁'));
        assert!(md_preview.contains("📋 ❯ 🤖·`3`"));
        assert!(!md_preview.contains('\x1b'));

        let term_color = render_example_exchange(&fmt, RenderTarget::Terminal { color: true });
        assert!(term_color.contains("\x1b[36m\"Round-trip check\"\x1b[0m"));
        assert!(term_color.contains("┌"));
        assert!(term_color.contains("┘"));

        let term_plain = render_example_exchange(&fmt, RenderTarget::Terminal { color: false });
        assert!(!term_plain.contains('\x1b'));
        assert!(term_plain.contains("┌"));
        assert!(term_plain.contains("┘"));
        assert!(term_plain.contains(&format!("╭{}╮", "─".repeat(78))));
        assert!(term_plain.contains(&format!("├{}┤", "─".repeat(78))));
        assert!(term_plain.contains(&format!("╰{}╯", "─".repeat(78))));

        let term_narrow = render_example_exchange_with_width(
            &fmt,
            RenderTarget::Terminal { color: false },
            Some(54),
        );
        assert!(term_narrow.contains(&format!("╭{}╮", "─".repeat(52))));
        assert!(term_narrow.contains(&format!("├{}┤", "─".repeat(52))));
        assert!(term_narrow.contains(&format!("╰{}╯", "─".repeat(52))));

        let term_wide = render_example_exchange_with_width(
            &fmt,
            RenderTarget::Terminal { color: false },
            Some(160),
        );
        assert!(term_wide.contains(&format!("╭{}╮", "─".repeat(118))));
        assert!(term_wide.contains(&format!("├{}┤", "─".repeat(118))));
        assert!(term_wide.contains(&format!("╰{}╯", "─".repeat(118))));
    }

    #[test]
    fn format_inbound_message_includes_relative_send_age_across_targets() {
        let fmt = DisplayFormat::default();
        let created = TimestampMs::new(1_796_574_000_000).unwrap();

        let cases = [
            (0_i64, "just now"),
            (45_000, "45s ago"),
            ((5 * 60 + 10) * 1000, "5m 10s ago"),
            ((2 * 3600 + 3 * 60) * 1000, "2h 3m ago"),
        ];

        for (delta_ms, expected_age) in cases {
            let delivered = TimestampMs::new(created.as_i64() + delta_ms).unwrap();
            let mut msg = sample_message(57, "claude-reviewer", Some("PR review"), "Looks good.");
            msg.created_at = created;
            msg.delivered_at = Some(delivered);

            let expected_md_header = format!(
                "📩 ❮❮❮ 🤖·`claude-reviewer`  🧵·`\"PR review\"`  🔖·`57`  🕒·`{expected_age}`"
            );
            let expected_md_divider =
                "┄".repeat(strip_ansi_and_backticks_width(&expected_md_header));
            assert_eq!(
                format_inbound_message_with_style(
                    &msg,
                    delivered,
                    &fmt,
                    RenderTarget::Markdown,
                    None,
                ),
                format!("> {expected_md_header}\n> {expected_md_divider}\n> Looks good.")
            );

            let terminal = format_inbound_message_with_style(
                &msg,
                delivered,
                &fmt,
                RenderTarget::Terminal { color: false },
                Some(40),
            );
            let term_lines: Vec<&str> = terminal.lines().collect();
            assert_eq!(term_lines[0], format!("╭{}╮", "─".repeat(38)));
            assert!(
                terminal.contains(expected_age),
                "terminal box must contain send age {expected_age}: {terminal:?}"
            );
            assert!(
                term_lines.contains(&format!("├{}┤", "─".repeat(38)).as_str()),
                "terminal box must contain divider: {term_lines:?}"
            );
            for row in &term_lines {
                assert_eq!(display_width_str(row), 40, "misaligned row: {row:?}");
            }

            assert_eq!(
                format_inbound_plain_with_style(&msg, &fmt),
                format!(
                    "📩 ❮❮❮ 🤖·claude-reviewer  🧵·\"PR review\"  🔖·57  🕒·{expected_age}\nLooks good."
                )
            );
        }

        // When delivered_at is None, format_inbound_message_with_style falls back to `now`.
        let mut pending = sample_message(58, "ops-agent", None, "Pending delivery");
        pending.created_at = created;
        pending.delivered_at = None;
        let now = TimestampMs::new(created.as_i64() + 12_000).unwrap();
        let pending_header = "📩 ❮❮❮ 🤖·`ops-agent`  🔖·`58`  🕒·`12s ago`";
        let pending_divider = "┄".repeat(strip_ansi_and_backticks_width(pending_header));
        assert_eq!(
            format_inbound_message_with_style(&pending, now, &fmt, RenderTarget::Markdown, None),
            format!("> {pending_header}\n> {pending_divider}\n> Pending delivery")
        );
    }

    #[test]
    fn format_relative_age_and_utc_timestamp_match_known_values() {
        assert_eq!(
            format_utc_timestamp(TimestampMs::new(0).unwrap()),
            "1970-01-01 00:00:00 UTC"
        );
        assert_eq!(
            format_utc_timestamp(TimestampMs::new(1_709_251_199_000).unwrap()),
            "2024-02-29 23:59:59 UTC"
        );
        assert_eq!(
            format_utc_timestamp(TimestampMs::new(1_796_574_000_000).unwrap()),
            "2026-12-06 16:20:00 UTC"
        );

        let base = TimestampMs::new(1_796_574_000_000).unwrap();
        assert_eq!(
            format_relative_age(TimestampMs::new(base.as_i64() + 3_000).unwrap(), base),
            "just now"
        );
        assert_eq!(
            format_relative_age(TimestampMs::new(base.as_i64() + 45_000).unwrap(), base),
            "45s ago"
        );
        assert_eq!(
            format_relative_age(TimestampMs::new(base.as_i64() + 180_000).unwrap(), base),
            "3m ago"
        );
        assert_eq!(
            format_relative_age(TimestampMs::new(base.as_i64() + 192_000).unwrap(), base),
            "3m 12s ago"
        );
        assert_eq!(
            format_relative_age(
                TimestampMs::new(base.as_i64() + (2 * 3600 + 14 * 60) * 1000).unwrap(),
                base
            ),
            "2h 14m ago"
        );
        assert_eq!(
            format_relative_age(
                TimestampMs::new(base.as_i64() + (3 * 86_400 + 5 * 3600) * 1000).unwrap(),
                base
            ),
            "3d 5h ago"
        );
    }

    #[test]
    fn format_recipient_warning_and_revoke_match_expected_templates() {
        let fmt = DisplayFormat::default();
        let last_seen = TimestampMs::new(1_796_574_000_000).unwrap();
        let now = TimestampMs::new(last_seen.as_i64() + (2 * 3600 + 14 * 60) * 1000).unwrap();

        assert_eq!(
            format_recipient_warning("peer-a", RecipientStatus::Listening, last_seen, now, &fmt),
            None
        );
        assert_eq!(
            format_recipient_warning("peer-a", RecipientStatus::Idle, last_seen, now, &fmt),
            Some(
                "ℹ️ 🤖·peer-a is not currently listening (last seen 2h 14m ago · 2026-12-06 16:20:00 UTC) — message queued."
                    .to_owned()
            )
        );
        assert_eq!(
            format_recipient_warning("peer-a", RecipientStatus::Stale, last_seen, now, &fmt),
            Some(
                "⚠️ 🤖·peer-a is not active (last seen 2h 14m ago · 2026-12-06 16:20:00 UTC) — message queued; call revoke_message to cancel."
                    .to_owned()
            )
        );
        assert_eq!(
            format_revoke_with_style("peer-a", 42, &fmt, RenderTarget::Markdown),
            "↩️ ❯ 🤖·`peer-a`  🔖·`42` revoked"
        );
    }

    #[test]
    fn format_multi_message_preserves_newlines_bounds_rules_and_supports_dry_run() {
        let fmt = DisplayFormat::default();
        let long_line = "This line is intentionally longer than eighty characters to verify multi-recipient cards preserve newlines verbatim without hard wrapping.";
        let body = format!("{long_line}\n\n- second line\n");
        let items = [
            MultiRecipientItem {
                session_id: "worker-1",
                message_id: Some(10),
            },
            MultiRecipientItem {
                session_id: "worker-2",
                message_id: Some(11),
            },
        ];

        let rendered = format_multi_message_with_style(
            &fmt.outbound_prefix,
            &items,
            Some("Deploy sync"),
            &body,
            false,
            &fmt,
            RenderTarget::Markdown,
        );
        let lines: Vec<&str> = rendered.lines().collect();
        let multi_header = "📤 ❯❯❯ 🤖·`2 recipients`  🧵·`\"Deploy sync\"`  🔖·`10, 11`";
        let multi_recipients = "Recipients: `worker-1` (#10), `worker-2` (#11)";
        let multi_divider_width = strip_ansi_and_backticks_width(multi_header)
            .max(strip_ansi_and_backticks_width(multi_recipients));
        let multi_divider = "┄".repeat(multi_divider_width);
        assert_eq!(lines[0], format!("> {multi_header}"));
        assert_eq!(lines[1], format!("> {multi_recipients}"));
        assert_eq!(lines[2], format!("> {multi_divider}"));
        assert_eq!(lines[3], format!("> {long_line}"));
        assert_eq!(lines[4], ">");
        assert_eq!(lines[5], "> - second line");

        let term_multi = format_multi_message_with_style_and_width(
            &fmt.outbound_prefix,
            &items,
            Some("Deploy sync"),
            &body,
            false,
            &fmt,
            RenderTarget::Terminal { color: false },
            Some(50),
        );
        let term_lines: Vec<&str> = term_multi.lines().collect();
        assert_eq!(term_lines[0], format!("╭{}╮", "─".repeat(48)));
        assert!(term_lines.contains(&format!("├{}┤", "─".repeat(48)).as_str()));
        assert_eq!(
            term_lines.last().copied(),
            Some(format!("╰{}╯", "─".repeat(48))).as_deref()
        );
        for box_line in &term_lines {
            assert_eq!(display_width_str(box_line), 50);
        }

        let dry_items = [
            MultiRecipientItem {
                session_id: "worker-1",
                message_id: None,
            },
            MultiRecipientItem {
                session_id: "worker-2",
                message_id: None,
            },
        ];
        let dry_rendered = format_multi_message_with_style(
            &fmt.outbound_prefix,
            &dry_items,
            None,
            "Preview only",
            true,
            &fmt,
            RenderTarget::Markdown,
        );
        let dry_header = "📤 ❯❯❯ [dry-run] 🤖·`2 recipients`";
        let dry_matched = "Matched: `worker-1`, `worker-2`";
        let dry_divider = "┄".repeat(
            strip_ansi_and_backticks_width(dry_header)
                .max(strip_ansi_and_backticks_width(dry_matched)),
        );
        assert_eq!(
            dry_rendered,
            format!("> {dry_header}\n> {dry_matched}\n> {dry_divider}\n> Preview only")
        );
    }

    #[test]
    fn markdown_blockquote_card_divider_aligns_with_header_and_respects_caps() {
        let fmt = DisplayFormat::default();

        let md = format_message_with_style(
            &fmt.outbound_prefix,
            "reviewer-agy",
            Some("PR #42"),
            19,
            "Ready",
            &fmt,
            RenderTarget::Markdown,
        );
        let term_plain = format_message_with_style(
            &fmt.outbound_prefix,
            "reviewer-agy",
            Some("PR #42"),
            19,
            "Ready",
            &fmt,
            RenderTarget::Terminal { color: false },
        );
        let term_color = format_message_with_style(
            &fmt.outbound_prefix,
            "reviewer-agy",
            Some("PR #42"),
            19,
            "Ready",
            &fmt,
            RenderTarget::Terminal { color: true },
        );
        let plain = format_message_with_style(
            &fmt.outbound_prefix,
            "reviewer-agy",
            Some("PR #42"),
            19,
            "Ready",
            &fmt,
            RenderTarget::Plain,
        );

        let md_lines: Vec<&str> = md.lines().collect();
        let header_body = md_lines[0]
            .strip_prefix("> ")
            .expect("header must be inside blockquote");
        let divider_body = md_lines[1]
            .strip_prefix("> ")
            .expect("divider must be inside blockquote");
        let header_width = strip_ansi_and_backticks_width(header_body);
        assert_eq!(divider_body, "┄".repeat(header_width));
        assert_eq!(display_width_str(divider_body), header_width);
        assert_eq!(md_lines[2], "> Ready");
        assert!(!md.contains('╭') && !md.contains('├') && !md.contains('╰'));

        // Terminal boxes contain header + divider + body inside closed borders; Plain stays compact.
        assert!(term_plain.starts_with('╭') && term_plain.contains("\n├"));
        assert!(term_color.starts_with("\x1b[2m╭") && term_color.contains("\n\x1b[2m├"));
        assert!(!plain.contains('╭') && !plain.contains('├') && !plain.contains('▁'));

        // Narrow terminal width shrinks the closed terminal box and wraps the header cleanly.
        let narrow = format_message_with_style_and_width(
            &fmt.outbound_prefix,
            "reviewer-agy",
            Some("PR #42"),
            19,
            "Ready",
            &fmt,
            RenderTarget::Terminal { color: false },
            Some(24),
        );
        assert_eq!(
            narrow.lines().next(),
            Some(format!("╭{}╮", "─".repeat(22)).as_str())
        );
        for row in narrow.lines() {
            assert_eq!(display_width_str(row), 24, "misaligned narrow row: {row:?}");
        }

        // Header wider than rule_fallback_width (80) but narrower than rule_max_width - 2 (118)
        // matches its full visible width, and caps at rule_max_width - 2 (118).
        let medium_thread = "a".repeat(70);
        let medium_md = format_message_with_style(
            &fmt.outbound_prefix,
            "reviewer-agy",
            Some(&medium_thread),
            19,
            "Ready",
            &fmt,
            RenderTarget::Markdown,
        );
        let medium_lines: Vec<&str> = medium_md.lines().collect();
        let medium_width =
            strip_ansi_and_backticks_width(medium_lines[0].strip_prefix("> ").unwrap());
        assert!(medium_width > 80 && medium_width < 118);
        assert_eq!(medium_lines[1], format!("> {}", "┄".repeat(medium_width)));

        let huge_thread = "b".repeat(140);
        let capped_md = format_message_with_style(
            &fmt.outbound_prefix,
            "reviewer-agy",
            Some(&huge_thread),
            19,
            "Ready",
            &fmt,
            RenderTarget::Markdown,
        );
        let capped_lines: Vec<&str> = capped_md.lines().collect();
        assert_eq!(capped_lines[1], format!("> {}", "┄".repeat(118)));

        let tight = DisplayFormat {
            rule_max_width: 45,
            ..DisplayFormat::default()
        };
        let tight_md = format_message_with_style(
            &tight.outbound_prefix,
            "reviewer-agy",
            Some(&huge_thread),
            19,
            "Ready",
            &tight,
            RenderTarget::Markdown,
        );
        let tight_md_lines: Vec<&str> = tight_md.lines().collect();
        assert_eq!(tight_md_lines[1], format!("> {}", "┄".repeat(43)));

        let tight_term = format_message_with_style_and_width(
            &tight.outbound_prefix,
            "reviewer-agy",
            Some(&huge_thread),
            19,
            "Ready",
            &tight,
            RenderTarget::Terminal { color: false },
            Some(100),
        );
        assert_eq!(
            tight_term.lines().next(),
            Some(format!("╭{}╮", "─".repeat(43)).as_str())
        );
    }

    #[test]
    fn format_humantime_ms_formats_milliseconds_tenths_and_minutes() {
        assert_eq!(format_humantime_ms(0), "0ms");
        assert_eq!(format_humantime_ms(420), "420ms");
        assert_eq!(format_humantime_ms(999), "999ms");
        assert_eq!(format_humantime_ms(1_000), "1.0s");
        assert_eq!(format_humantime_ms(4_200), "4.2s");
        assert_eq!(format_humantime_ms(4_249), "4.2s");
        assert_eq!(format_humantime_ms(4_250), "4.3s");
        assert_eq!(format_humantime_ms(59_949), "59.9s");
        assert_eq!(format_humantime_ms(59_950), "1m");
        assert_eq!(format_humantime_ms(60_000), "1m");
        assert_eq!(format_humantime_ms(72_000), "1m 12s");
        assert_eq!(format_humantime_ms(72_500), "1m 13s");
    }

    #[test]
    fn unicode_width_handles_cjk_combining_marks_and_bmp_emoji() {
        assert_eq!(display_width_str("中文测试"), 8);
        assert_eq!(display_width_str("cafe\u{0301}"), 4);
        assert_eq!(display_width_str("✅"), 2);
        assert_eq!(display_width_str("⚠️"), 2);
        assert_eq!(display_width_str("⏳"), 2);
        assert_eq!(display_width_str("✨"), 2);
        assert_eq!(display_width_str("✅ ⚠️ ⏳ ✨"), 11);
    }

    #[test]
    fn terminal_box_borders_align_with_cjk_combining_marks_and_bmp_emoji() {
        let fmt = DisplayFormat::default();
        let body = "中文测试 cafe\u{0301} ✅ ⚠️ ⏳ ✨ status ok";
        for color in [false, true] {
            let rendered = format_message_with_style_and_width(
                &fmt.outbound_prefix,
                "peer-日本語",
                Some("✨ release"),
                7,
                body,
                &fmt,
                RenderTarget::Terminal { color },
                Some(44),
            );
            let lines: Vec<&str> = rendered.lines().collect();
            assert!(lines.len() >= 5, "expected bordered card: {rendered:?}");
            let expected_width = visible_width_ansi(lines[0]);
            assert_eq!(expected_width, 44);
            for line in &lines {
                assert_eq!(
                    visible_width_ansi(line),
                    expected_width,
                    "misaligned terminal card row (color={color}): {line:?}"
                );
            }
        }
    }

    #[test]
    fn ansi_width_helpers_strip_csi_and_osc_sequences_consistently() {
        let with_csi_and_osc = concat!(
            "\x1b[1;36m`peer`\x1b[0m ",
            "\x1b]8;;https://example.com\x1b\\✅\x1b]8;;\x1b\\ ",
            "\x1b]0;title\x07中文 cafe\u{0301} ⚠️ ⏳ ✨",
        );
        assert_eq!(
            visible_width_ansi(with_csi_and_osc),
            display_width_str("`peer` ✅ 中文 cafe\u{0301} ⚠️ ⏳ ✨")
        );
        assert_eq!(
            strip_ansi_and_backticks_width(with_csi_and_osc),
            display_width_str("peer ✅ 中文 cafe\u{0301} ⚠️ ⏳ ✨")
        );
    }
}
