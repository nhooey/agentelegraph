//! Pure inbound message display capabilities and canonical message formatters.
//!
//! Uses immutable values and algebraic data types so every harness integration
//! (MCP Channels, hooks, TUI plugins, and skill fallback) shares one canonical
//! formatting contract.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::core::model::{
    ClientVendor, MessageRecord, PeerSummary, RecipientStatus, RegisterMode, TimestampMs,
};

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

/// Minimal borrowed fields needed to render an inbound message banner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InboundMessageSummary<'a> {
    pub id: i64,
    pub from_session: &'a str,
    pub thread_id: Option<&'a str>,
    pub body: &'a str,
}

impl<'a> From<&'a MessageRecord> for InboundMessageSummary<'a> {
    fn from(msg: &'a MessageRecord) -> Self {
        Self {
            id: msg.id.as_i64(),
            from_session: msg.from_session.as_str(),
            thread_id: msg.thread_id.as_deref(),
            body: msg.body.as_str(),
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
    format_message_with_style(
        &fmt.inbound_prefix,
        msg.from_session,
        msg.thread_id,
        msg.id,
        msg.body,
        fmt,
        RenderTarget::Plain,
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
    /// Render a decorative underline beneath message headers when `display.frame_body` is false.
    pub underline_headers: bool,
    /// Single character repeated to draw header underlines and card rules.
    pub underline_char: String,
    /// Frame message bodies inside a rounded box-drawn card (`╭─`, `│`, `╰─`) with word-wrapped lines.
    pub frame_body: bool,
    /// Maximum visible width in characters when word-wrapping framed message body lines (>= 20).
    #[schemars(range(min = 20))]
    pub body_wrap_width: u16,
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
            body_wrap_width: 76,
        }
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

fn format_optional_underline(header: &str, fmt: &DisplayFormat, target: RenderTarget) -> String {
    if matches!(target, RenderTarget::Plain) || !fmt.underline_headers {
        return header.to_owned();
    }
    let ch = fmt.underline_char.chars().next().unwrap_or('─');
    let plain_len = strip_ansi_and_backticks_width(header);
    let bar: String = std::iter::repeat_n(ch, plain_len).collect();
    match target {
        RenderTarget::Plain => header.to_owned(),
        RenderTarget::Markdown => format!("{header}  \n{bar}  "),
        RenderTarget::Terminal { color: true } => format!("{header}\n\x1b[2m{bar}\x1b[0m"),
        RenderTarget::Terminal { color: false } => format!("{header}\n{bar}"),
    }
}

fn strip_ansi_and_backticks_width(s: &str) -> usize {
    let mut width = 0usize;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                let _ = chars.next();
                for esc in chars.by_ref() {
                    if esc.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        if c == '`' || c == '\u{fe0f}' {
            continue;
        }
        width += if c as u32 >= 0x1F300 { 2 } else { 1 };
    }
    width
}

fn continuation_indent(line: &str) -> (usize, &str) {
    let leading_spaces = line.bytes().take_while(|b| *b == b' ').count();
    let rest = &line[leading_spaces..];
    if let Some(after) = rest
        .strip_prefix("- ")
        .or_else(|| rest.strip_prefix("* "))
        .or_else(|| rest.strip_prefix("+ "))
    {
        return (leading_spaces + 2, after);
    }
    if let Some(after) = rest.strip_prefix("• ") {
        return (leading_spaces + 2, after);
    }
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0
        && let Some(after_digits) = rest.get(digits..)
        && let Some(after) = after_digits.strip_prefix(". ")
    {
        return (leading_spaces + digits + 2, after);
    }
    (leading_spaces, rest)
}

fn wrap_single_line(raw_line: &str, max_width: usize) -> Vec<String> {
    if raw_line.trim().is_empty() {
        return vec![String::new()];
    }
    if strip_ansi_and_backticks_width(raw_line) <= max_width {
        return vec![raw_line.trim_end().to_owned()];
    }

    let (cont_indent, content) = continuation_indent(raw_line);
    let prefix_len = raw_line.len().saturating_sub(content.len());
    let first_prefix = &raw_line[..prefix_len];
    let cont_prefix = " ".repeat(cont_indent.min(max_width.saturating_sub(1)));

    let mut wrapped = Vec::new();
    let mut current = first_prefix.to_owned();
    let mut has_word = false;

    for word in content.split_whitespace() {
        let candidate_width = if has_word {
            strip_ansi_and_backticks_width(&current) + 1 + strip_ansi_and_backticks_width(word)
        } else {
            strip_ansi_and_backticks_width(&current) + strip_ansi_and_backticks_width(word)
        };

        if has_word && candidate_width > max_width {
            wrapped.push(current);
            current = format!("{cont_prefix}{word}");
        } else {
            if has_word {
                current.push(' ');
            }
            current.push_str(word);
            has_word = true;
        }
    }

    if !current.is_empty() || wrapped.is_empty() {
        wrapped.push(current);
    }
    wrapped
}

fn wrap_body_lines(body: &str, max_width: usize) -> Vec<String> {
    let limit = max_width.max(1);
    body.split('\n')
        .flat_map(|raw_line| wrap_single_line(raw_line, limit))
        .collect()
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

/// Formats a peer message (inbound or outbound) using [`DisplayFormat`] and [`RenderTarget`].
pub fn format_message_with_style(
    prefix: &str,
    peer_session: &str,
    thread_id: Option<&str>,
    id: i64,
    body: &str,
    fmt: &DisplayFormat,
    target: RenderTarget,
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

    let meta = match normalized_thread_id(thread_id) {
        Some(thread) => {
            let thread_part = format_denoted_field(
                &fmt.thread_emoji,
                &fmt.field_connector,
                thread,
                !fmt.quote_thread,
                fmt.quote_thread,
                target,
            );
            format!(
                "{session_part}{}{thread_part}{}{seq_part}",
                fmt.group_separator, fmt.group_separator
            )
        }
        None => format!("{session_part}{}{seq_part}", fmt.group_separator),
    };

    let header_line = format!("{prefix} {meta}");
    if body.is_empty() {
        return format_optional_underline(&header_line, fmt, target);
    }

    if fmt.frame_body && !matches!(target, RenderTarget::Plain) {
        let wrapped = wrap_body_lines(body, usize::from(fmt.body_wrap_width));
        let header_width = strip_ansi_and_backticks_width(&header_line);
        let longest_body_width = wrapped
            .iter()
            .map(|line| strip_ansi_and_backticks_width(line))
            .max()
            .unwrap_or(0);
        let rule_width = header_width.max(longest_body_width + 2);
        let bar_ch = fmt.underline_char.chars().next().unwrap_or('─');
        let bar: String = std::iter::repeat_n(bar_ch, rule_width.saturating_sub(1)).collect();

        return match target {
            RenderTarget::Plain => format!("{header_line}\n{body}"),
            RenderTarget::Markdown => {
                let mut lines = Vec::with_capacity(wrapped.len() + 3);
                lines.push(format!("{header_line}  "));
                lines.push(format!("╭{bar}  "));
                for line in wrapped {
                    if line.is_empty() {
                        lines.push("│  ".to_owned());
                    } else {
                        lines.push(format!("│ {line}  "));
                    }
                }
                lines.push(format!("╰{bar}"));
                lines.join("\n")
            }
            RenderTarget::Terminal { color } => {
                let mut lines = Vec::with_capacity(wrapped.len() + 3);
                lines.push(header_line);
                if color {
                    lines.push(format!("\x1b[2m╭{bar}\x1b[0m"));
                    for line in wrapped {
                        if line.is_empty() {
                            lines.push("\x1b[2m│\x1b[0m".to_owned());
                        } else {
                            lines.push(format!("\x1b[2m│\x1b[0m {line}"));
                        }
                    }
                    lines.push(format!("\x1b[2m╰{bar}\x1b[0m"));
                } else {
                    lines.push(format!("╭{bar}"));
                    for line in wrapped {
                        if line.is_empty() {
                            lines.push("│".to_owned());
                        } else {
                            lines.push(format!("│ {line}"));
                        }
                    }
                    lines.push(format!("╰{bar}"));
                }
                lines.join("\n")
            }
        };
    }

    let header = format_optional_underline(&header_line, fmt, target);
    if matches!(target, RenderTarget::Plain) || fmt.underline_headers {
        format!("{header}\n{body}")
    } else {
        format!("{header}\n\n{body}")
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

/// Renders a complete, realistic multi-turn example exchange using `fmt` and `target`.
pub fn render_example_exchange(fmt: &DisplayFormat, target: RenderTarget) -> String {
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

    let outbound_threaded = format_message_with_style(
        &fmt.outbound_prefix,
        "reviewer-agy",
        Some("Round-trip check"),
        12,
        "Hey reviewer — live round-trip check from `agentelegraph`.\nLet me know once you see this and whether PR #42 is green.",
        fmt,
        target,
    );

    let inbound_threaded = format_message_with_style(
        &fmt.inbound_prefix,
        "reviewer-agy",
        Some("Round-trip check"),
        13,
        "Received!\nPR #42 is green and ready to merge.",
        fmt,
        target,
    );

    let inbound_unthreaded = format_message_with_style(
        &fmt.inbound_prefix,
        "ops-agent",
        None,
        14,
        "Switch complete — `agentelegraph` daemon restarted cleanly.",
        fmt,
        target,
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
        let single_rule_width = strip_ansi_and_backticks_width(single_expected_header)
            .max(strip_ansi_and_backticks_width("Ready for review") + 2);
        let single_bar = "─".repeat(single_rule_width - 1);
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
            format!(
                "{single_expected_header}  \n╭{single_bar}  \n│ Ready for review  \n╰{single_bar}"
            )
        );

        let threaded_multiline = sample_message(
            12,
            "claude-reviewer",
            Some("PR review"),
            "Line one\n\nLine three",
        );
        let threaded_header = "📩 ❮❮❮ 🤖·`claude-reviewer`  🧵·`\"PR review\"`  🔖·`12`";
        let threaded_rule_width = strip_ansi_and_backticks_width(threaded_header)
            .max(strip_ansi_and_backticks_width("Line three") + 2);
        let threaded_bar = "─".repeat(threaded_rule_width - 1);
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
            format!(
                "{threaded_header}  \n╭{threaded_bar}  \n│ Line one  \n│  \n│ Line three  \n╰{threaded_bar}"
            )
        );
    }

    #[test]
    fn format_markdown_card_wraps_bullets_and_expands_rule_for_wide_body() {
        let fmt = DisplayFormat {
            body_wrap_width: 34,
            ..DisplayFormat::default()
        };
        let body = "Short intro.\n\n- A bullet item that wraps cleanly onto a continuation line";
        let rendered = format_message_with_style(
            &fmt.inbound_prefix,
            "ops",
            None,
            7,
            body,
            &fmt,
            RenderTarget::Markdown,
        );
        let lines: Vec<&str> = rendered.lines().collect();
        assert_eq!(lines[0], "📩 ❮❮❮ 🤖·`ops`  🔖·`7`  ");
        assert!(lines[1].starts_with('╭'));
        assert!(lines[1].ends_with("  "));
        assert_eq!(lines[2], "│ Short intro.  ");
        assert_eq!(lines[3], "│  ");
        assert_eq!(lines[4], "│ - A bullet item that wraps cleanly  ");
        assert_eq!(lines[5], "│   onto a continuation line  ");
        assert!(lines[6].starts_with('╰'));
        // Rule width must expand past the short header to fit the longest wrapped line + 2.
        let header_w = strip_ansi_and_backticks_width("📩 ❮❮❮ 🤖·`ops`  🔖·`7`");
        let longest_w = strip_ansi_and_backticks_width("- A bullet item that wraps cleanly");
        let expected_rule_w = header_w.max(longest_w + 2);
        assert_eq!(strip_ansi_and_backticks_width(lines[6]), expected_rule_w);
    }

    #[test]
    fn format_outbound_registration_and_sessions_markdown_match_canonical_templates() {
        let fmt = DisplayFormat::default();
        let single = sample_message(4, "agy-1", None, "Ready for review");
        let single_header = "📤 ❯❯❯ 🤖·`receiver`  🔖·`4`";
        let single_rule_width = strip_ansi_and_backticks_width(single_header)
            .max(strip_ansi_and_backticks_width("Ready for review") + 2);
        let single_bar = "─".repeat(single_rule_width - 1);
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
            format!("{single_header}  \n╭{single_bar}  \n│ Ready for review  \n╰{single_bar}")
        );

        let threaded = sample_message(12, "agy-1", Some("PR review"), "Line one\nLine two");
        let threaded_header = "📤 ❯❯❯ 🤖·`receiver`  🧵·`\"PR review\"`  🔖·`12`";
        let threaded_rule_width = strip_ansi_and_backticks_width(threaded_header)
            .max(strip_ansi_and_backticks_width("Line one") + 2);
        let threaded_bar = "─".repeat(threaded_rule_width - 1);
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
            format!(
                "{threaded_header}  \n╭{threaded_bar}  \n│ Line one  \n│ Line two  \n╰{threaded_bar}"
            )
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
            format_sessions_with_style(&[], &fmt, RenderTarget::Markdown),
            "📋 ❯ 🤖·`0`"
        );

        let peer = PeerSummary {
            session_id: SessionId::parse("claude-1").unwrap(),
            vendor: ClientVendor::Known(Harness::ClaudeCode),
            workspace: "agentelegraph".to_owned(),
            description: Some("reviewer".to_owned()),
            supports_claude_channel: true,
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
            "📩 ❮❮❮ 🤖·`agy-1`  🧵·`PR review`  🔖·`7`\n\nLine one\nLine two"
        );

        let md_preview = render_example_exchange(&fmt, RenderTarget::Markdown);
        assert!(md_preview.contains("### 🧭 1. Registering & parking listener"));
        assert!(md_preview.contains("📡 ❯ 🤖·`agentelegraph` listening for inbound messages"));
        assert!(
            md_preview.contains("📤 ❯❯❯ 🤖·`reviewer-agy`  🧵·`\"Round-trip check\"`  🔖·`12`")
        );
        assert!(
            md_preview.contains("📩 ❮❮❮ 🤖·`reviewer-agy`  🧵·`\"Round-trip check\"`  🔖·`13`")
        );
        assert!(md_preview.contains("╭─"));
        assert!(md_preview.contains("╰─"));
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
}
