//! Pure inbound message display capabilities and canonical message formatters.
//!
//! Uses `std` alone with immutable values and algebraic data types so every
//! harness integration (MCP Channels, hooks, TUI plugins, and skill fallback)
//! shares one canonical formatting contract.

use crate::core::model::{ClientVendor, MessageRecord, PeerSummary, RegisterMode};

/// Canonical visual prefix used for registration confirmations.
pub const REGISTRATION_PREFIX: &str = "📡 ❯";

/// Canonical visual prefix used for all displayed inbound `agentelegraph` messages.
pub const INBOUND_PREFIX: &str = "📩 ❮❮❮";

/// Canonical visual prefix used for all displayed outbound `agentelegraph` messages.
pub const OUTBOUND_PREFIX: &str = "📤 ❯❯❯";

/// Canonical visual prefix used for displayed `list_sessions` tables.
pub const SESSIONS_PREFIX: &str = "📋 ❯";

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

/// Pure renderer abstraction for displaying inbound peer messages across harnesses.
pub trait InboundMessageDisplay {
    type Output;

    /// Returns the display capability implemented by this renderer.
    fn capability(&self) -> InboundDisplayCapability;

    /// Formats a single inbound message.
    fn render_message(&self, message: &MessageRecord) -> Self::Output;

    /// Formats a batch of inbound messages, returning `None` when empty.
    fn render_batch(&self, messages: &[MessageRecord]) -> Option<Self::Output>;
}

/// Plain-text renderer used by MCP Channels, `PostToolUse` `systemMessage`, and TUI toasts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlainTextDisplay {
    capability: InboundDisplayCapability,
    format: DisplayFormat,
}

impl PlainTextDisplay {
    pub fn new(capability: InboundDisplayCapability) -> Self {
        Self {
            capability,
            format: DisplayFormat::default(),
        }
    }

    pub const fn with_format(capability: InboundDisplayCapability, format: DisplayFormat) -> Self {
        Self { capability, format }
    }
}

impl InboundMessageDisplay for PlainTextDisplay {
    type Output = String;

    fn capability(&self) -> InboundDisplayCapability {
        self.capability
    }

    fn render_message(&self, message: &MessageRecord) -> Self::Output {
        format_inbound_plain_with_style(message, &self.format)
    }

    fn render_batch(&self, messages: &[MessageRecord]) -> Option<Self::Output> {
        format_inbound_batch_plain_with_style(messages, &self.format)
    }
}

/// Markdown renderer matching the `SKILL.md` fallback echo format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MarkdownDisplay;

impl InboundMessageDisplay for MarkdownDisplay {
    type Output = String;

    fn capability(&self) -> InboundDisplayCapability {
        InboundDisplayCapability::SkillEcho
    }

    fn render_message(&self, message: &MessageRecord) -> Self::Output {
        format_inbound_markdown(message)
    }

    fn render_batch(&self, messages: &[MessageRecord]) -> Option<Self::Output> {
        if messages.is_empty() {
            None
        } else {
            Some(
                messages
                    .iter()
                    .map(format_inbound_markdown)
                    .collect::<Vec<_>>()
                    .join("\n\n"),
            )
        }
    }
}

/// Minimal borrowed fields needed to render an outbound message confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutboundMessageSummary<'a> {
    pub id: i64,
    pub to_session: &'a str,
    pub thread_id: Option<&'a str>,
    pub body: &'a str,
}

impl<'a> From<&'a MessageRecord> for OutboundMessageSummary<'a> {
    fn from(msg: &'a MessageRecord) -> Self {
        Self {
            id: msg.id.as_i64(),
            to_session: msg.to_session.as_str(),
            thread_id: msg.thread_id.as_deref(),
            body: msg.body.as_str(),
        }
    }
}

/// Formats an inbound message as Markdown with the canonical `📩 ❮❮❮` header and underline.
pub fn format_inbound_markdown(msg: &MessageRecord) -> String {
    format_inbound_markdown_summary(&InboundMessageSummary::from(msg))
}

/// Formats an [`InboundMessageSummary`] as Markdown using the default [`DisplayFormat`].
pub fn format_inbound_markdown_summary(msg: &InboundMessageSummary<'_>) -> String {
    let fmt = DisplayFormat::default();
    format_message_with_style(
        &fmt.inbound_prefix,
        msg.from_session,
        msg.thread_id,
        msg.id,
        msg.body,
        &fmt,
        RenderTarget::Markdown,
    )
}

/// Formats an outbound message as Markdown with the canonical `📤 ❯❯❯` header and underline.
pub fn format_outbound_markdown(msg: &MessageRecord) -> String {
    format_outbound_markdown_summary(&OutboundMessageSummary::from(msg))
}

/// Formats an [`OutboundMessageSummary`] as Markdown using the default [`DisplayFormat`].
pub fn format_outbound_markdown_summary(msg: &OutboundMessageSummary<'_>) -> String {
    let fmt = DisplayFormat::default();
    format_message_with_style(
        &fmt.outbound_prefix,
        msg.to_session,
        msg.thread_id,
        msg.id,
        msg.body,
        &fmt,
        RenderTarget::Markdown,
    )
}

/// Formats a session registration confirmation as Markdown with the canonical `📡 ❯` prefix.
pub fn format_registration_markdown(session_id: &str, mode: RegisterMode) -> String {
    format_registration_with_style(
        session_id,
        mode,
        &DisplayFormat::default(),
        RenderTarget::Markdown,
    )
}

/// Formats active peer sessions as a Markdown table with the canonical `📋 ❯` header.
pub fn format_sessions_markdown(sessions: &[PeerSummary]) -> String {
    let rows: Vec<(&str, &str, usize, &str)> = sessions
        .iter()
        .map(|peer| {
            (
                peer.session_id.as_str(),
                peer.vendor.as_label(),
                peer.unread_count,
                peer.workspace.as_str(),
            )
        })
        .collect();
    format_sessions_with_style(&rows, &DisplayFormat::default(), RenderTarget::Markdown)
}

fn format_blockquote(body: &str) -> String {
    if body.is_empty() {
        ">".to_owned()
    } else {
        body.lines()
            .map(|line| {
                if line.is_empty() {
                    ">".to_owned()
                } else {
                    format!("> {line}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Formats an inbound message as plain text for terminal `systemMessage`, TUI toasts,
/// and MCP channel notifications using the default [`DisplayFormat`].
pub fn format_inbound_plain(msg: &MessageRecord) -> String {
    format_inbound_plain_with_style(msg, &DisplayFormat::default())
}

/// Formats an inbound message as plain text using the provided [`DisplayFormat`].
pub fn format_inbound_plain_with_style(msg: &MessageRecord, fmt: &DisplayFormat) -> String {
    format_inbound_plain_summary_with_style(&InboundMessageSummary::from(msg), fmt)
}

/// Formats an [`InboundMessageSummary`] as plain text using the default [`DisplayFormat`].
pub fn format_inbound_plain_summary(msg: &InboundMessageSummary<'_>) -> String {
    format_inbound_plain_summary_with_style(msg, &DisplayFormat::default())
}

/// Formats an [`InboundMessageSummary`] as plain text using the provided [`DisplayFormat`].
pub fn format_inbound_plain_summary_with_style(
    msg: &InboundMessageSummary<'_>,
    fmt: &DisplayFormat,
) -> String {
    let target = RenderTarget::Terminal { color: false };
    let session_part = format_denoted_field(
        &fmt.session_emoji,
        &fmt.field_connector,
        msg.from_session,
        false,
        false,
        target,
    );
    let id_text = msg.id.to_string();
    let seq_part = format_denoted_field(
        &fmt.sequence_emoji,
        &fmt.field_connector,
        &id_text,
        false,
        false,
        target,
    );
    let meta = match normalized_thread_id(msg.thread_id) {
        Some(thread) => {
            let thread_part = format_denoted_field(
                &fmt.thread_emoji,
                &fmt.field_connector,
                thread,
                false,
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

    format!("{} {meta}\n{}", fmt.inbound_prefix, msg.body)
}

/// Formats a batch of inbound [`MessageRecord`] values as plain text, returning `None` when empty.
pub fn format_inbound_batch_plain(messages: &[MessageRecord]) -> Option<String> {
    format_inbound_batch_plain_with_style(messages, &DisplayFormat::default())
}

/// Formats a batch of inbound [`MessageRecord`] values as plain text using `fmt`,
/// returning `None` when empty.
pub fn format_inbound_batch_plain_with_style(
    messages: &[MessageRecord],
    fmt: &DisplayFormat,
) -> Option<String> {
    if messages.is_empty() {
        return None;
    }
    Some(
        messages
            .iter()
            .map(|msg| format_inbound_plain_with_style(msg, fmt))
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// Formats a batch of [`InboundMessageSummary`] values as plain text, returning `None` when empty.
pub fn format_inbound_batch_plain_summaries(
    messages: &[InboundMessageSummary<'_>],
) -> Option<String> {
    format_inbound_batch_plain_summaries_with_style(messages, &DisplayFormat::default())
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

/// User-configurable formatting options loaded from `[display]` in `config/defaults.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayFormat {
    pub register_prefix: String,
    pub inbound_prefix: String,
    pub outbound_prefix: String,
    pub sessions_prefix: String,
    pub session_emoji: String,
    pub thread_emoji: String,
    pub sequence_emoji: String,
    pub field_connector: String,
    pub group_separator: String,
    pub quote_thread: bool,
    pub underline_headers: bool,
    pub underline_char: String,
    pub use_blockquote: bool,
}

impl Default for DisplayFormat {
    fn default() -> Self {
        Self {
            register_prefix: REGISTRATION_PREFIX.to_owned(),
            inbound_prefix: INBOUND_PREFIX.to_owned(),
            outbound_prefix: OUTBOUND_PREFIX.to_owned(),
            sessions_prefix: SESSIONS_PREFIX.to_owned(),
            session_emoji: "🤖".to_owned(),
            thread_emoji: "🧵".to_owned(),
            sequence_emoji: "🔖".to_owned(),
            field_connector: "·".to_owned(),
            group_separator: "  ".to_owned(),
            quote_thread: true,
            underline_headers: true,
            underline_char: "─".to_owned(),
            use_blockquote: false,
        }
    }
}

/// Output target selected for rendering formatted output and example previews.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderTarget {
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
        RenderTarget::Markdown => {
            if as_quoted {
                format!("\"{value}\"")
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
            } else if as_quoted {
                format!("\x1b[33m{raw}\x1b[0m")
            } else if as_code {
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
    if !fmt.underline_headers {
        return header.to_owned();
    }
    let ch = fmt.underline_char.chars().next().unwrap_or('─');
    let plain_len = strip_ansi_and_backticks_width(header);
    let bar: String = std::iter::repeat_n(ch, plain_len).collect();
    match target {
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

fn format_body_with_style(body: &str, fmt: &DisplayFormat, target: RenderTarget) -> String {
    if fmt.use_blockquote {
        match target {
            RenderTarget::Markdown => format_blockquote(body),
            RenderTarget::Terminal { color } => body
                .lines()
                .map(|line| {
                    if color {
                        format!("  \x1b[2m│\x1b[0m {line}")
                    } else {
                        format!("  │ {line}")
                    }
                })
                .collect::<Vec<_>>()
                .join("\n"),
        }
    } else {
        body.to_owned()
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

    let header = format_optional_underline(&format!("{prefix} {meta}"), fmt, target);
    let rendered_body = format_body_with_style(body, fmt, target);
    if rendered_body.is_empty() {
        header
    } else if fmt.underline_headers {
        format!("{header}\n{rendered_body}")
    } else {
        format!("{header}\n\n{rendered_body}")
    }
}

/// Formats active sessions using [`DisplayFormat`] and [`RenderTarget`].
pub fn format_sessions_with_style(
    rows: &[(&str, &str, usize, &str)],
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
                .map(|(session, vendor, unread, workspace)| {
                    format!("| `{session}` | `{vendor}` | {unread} | `{workspace}` |")
                })
                .collect::<Vec<_>>()
                .join("\n");
            format!(
                "{header}\n\n| Session | Vendor | Unread | Workspace |\n| --- | --- | ---: | --- |\n{md_rows}"
            )
        }
        RenderTarget::Terminal { color } => {
            let w0 = rows
                .iter()
                .map(|r| r.0.len())
                .max()
                .unwrap_or(0)
                .max("Session".len());
            let w1 = rows
                .iter()
                .map(|r| r.1.len())
                .max()
                .unwrap_or(0)
                .max("Vendor".len());
            let w2 = rows
                .iter()
                .map(|r| r.2.to_string().len())
                .max()
                .unwrap_or(0)
                .max("Unread".len());
            let w3 = rows
                .iter()
                .map(|r| r.3.len())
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
                .map(|(session, vendor, unread, workspace)| {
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
        RenderTarget::Terminal { color: false } => {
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
        RenderTarget::Terminal { color: false } => {
            if suffix.is_empty() {
                format!("● [{ts}] {prefix} agentelegraph: {action}")
            } else {
                format!("● [{ts}] {prefix} agentelegraph: {action} ({suffix})")
            }
        }
    };
    let stack = |lines: &[String]| match target {
        RenderTarget::Markdown => lines.join("  \n"),
        RenderTarget::Terminal { .. } => lines.join("\n"),
    };
    let section_gap = match target {
        RenderTarget::Markdown => "\n\n---\n\n",
        RenderTarget::Terminal { .. } => "\n\n\n",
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
            ("agentelegraph", "antigravity", 0, "agentelegraph"),
            ("reviewer-agy", "antigravity", 0, "api-service"),
            ("ops-agent", "claude-code", 1, "infra-config"),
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
        let single = sample_message(4, "agy-1", None, "Ready for review");
        let single_expected_header = "📩 ❮❮❮ 🤖·`agy-1`  🔖·`4`";
        let single_bar = "─".repeat(strip_ansi_and_backticks_width(single_expected_header));
        assert_eq!(
            format_inbound_markdown(&single),
            format!("{single_expected_header}  \n{single_bar}  \nReady for review")
        );

        let threaded_multiline = sample_message(
            12,
            "claude-reviewer",
            Some("PR review"),
            "Line one\n\nLine three",
        );
        let threaded_header = "📩 ❮❮❮ 🤖·`claude-reviewer`  🧵·\"PR review\"  🔖·`12`";
        let threaded_bar = "─".repeat(strip_ansi_and_backticks_width(threaded_header));
        assert_eq!(
            format_inbound_markdown(&threaded_multiline),
            format!("{threaded_header}  \n{threaded_bar}  \nLine one\n\nLine three")
        );
    }

    #[test]
    fn format_outbound_registration_and_sessions_markdown_match_canonical_templates() {
        let single = sample_message(4, "agy-1", None, "Ready for review");
        let single_header = "📤 ❯❯❯ 🤖·`receiver`  🔖·`4`";
        let single_bar = "─".repeat(strip_ansi_and_backticks_width(single_header));
        assert_eq!(
            format_outbound_markdown(&single),
            format!("{single_header}  \n{single_bar}  \nReady for review")
        );

        let threaded = sample_message(12, "agy-1", Some("PR review"), "Line one\nLine two");
        let threaded_header = "📤 ❯❯❯ 🤖·`receiver`  🧵·\"PR review\"  🔖·`12`";
        let threaded_bar = "─".repeat(strip_ansi_and_backticks_width(threaded_header));
        assert_eq!(
            format_outbound_markdown(&threaded),
            format!("{threaded_header}  \n{threaded_bar}  \nLine one\nLine two")
        );

        assert_eq!(
            format_registration_markdown("agy-main", RegisterMode::Listen),
            "📡 ❯ 🤖·`agy-main` listening for inbound messages"
        );
        assert_eq!(
            format_registration_markdown("agy-main", RegisterMode::OnDemand),
            "📡 ❯ 🤖·`agy-main` registered, check inbox on demand"
        );
        assert_eq!(
            format_registration_markdown("agy-main", RegisterMode::SendOnly),
            "📡 ❯ 🤖·`agy-main` registered, send-only"
        );

        assert_eq!(format_sessions_markdown(&[]), "📋 ❯ 🤖·`0`");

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
        assert_eq!(
            format_sessions_markdown(&[peer]),
            "📋 ❯ 🤖·`1`\n\n| Session | Vendor | Unread | Workspace |\n| --- | --- | ---: | --- |\n| `claude-1` | `claude-code` | 2 | `agentelegraph` |"
        );
    }

    #[test]
    fn format_plain_handles_optional_thread_id_and_multiline_body() {
        let simple = sample_message(5, "codex-1", None, "Build succeeded");
        assert_eq!(
            format_inbound_plain(&simple),
            "📩 ❮❮❮ 🤖·codex-1  🔖·5\nBuild succeeded"
        );

        let threaded = sample_message(9, "agy-main", Some("CI run"), "Checks green\nAll 42 passed");
        assert_eq!(
            format_inbound_plain(&threaded),
            "📩 ❮❮❮ 🤖·agy-main  🧵·\"CI run\"  🔖·9\nChecks green\nAll 42 passed"
        );

        let blank_thread = sample_message(10, "agy-main", Some("   "), "Blank thread ignored");
        assert_eq!(
            format_inbound_plain(&blank_thread),
            "📩 ❮❮❮ 🤖·agy-main  🔖·10\nBlank thread ignored"
        );
    }

    #[test]
    fn format_batch_plain_returns_none_for_empty_and_joins_multiple() {
        assert_eq!(format_inbound_batch_plain(&[]), None);

        let m1 = sample_message(1, "agy-1", None, "First");
        let m2 = sample_message(2, "codex-1", Some("Round-trip check"), "Second");
        assert_eq!(
            format_inbound_batch_plain(&[m1.clone(), m2.clone()]),
            Some(
                "📩 ❮❮❮ 🤖·agy-1  🔖·1\nFirst\n📩 ❮❮❮ 🤖·codex-1  🧵·\"Round-trip check\"  🔖·2\nSecond"
                    .to_owned()
            )
        );

        let plain_display =
            PlainTextDisplay::new(InboundDisplayCapability::ProgrammaticChannelAndHook);
        assert_eq!(
            plain_display.capability(),
            InboundDisplayCapability::ProgrammaticChannelAndHook
        );
        assert_eq!(
            plain_display.render_batch(&[m1.clone(), m2.clone()]),
            format_inbound_batch_plain(&[m1.clone(), m2.clone()])
        );

        let custom_fmt = DisplayFormat {
            inbound_prefix: "IN".to_owned(),
            session_emoji: "@".to_owned(),
            thread_emoji: "#".to_owned(),
            sequence_emoji: "id=".to_owned(),
            field_connector: "".to_owned(),
            group_separator: " | ".to_owned(),
            quote_thread: false,
            ..DisplayFormat::default()
        };
        let custom_plain = PlainTextDisplay::with_format(
            InboundDisplayCapability::ProgrammaticChannelAndHook,
            custom_fmt,
        );
        assert_eq!(
            custom_plain.render_message(&m2),
            "IN @codex-1 | #Round-trip check | id=2\nSecond"
        );

        let md_display = MarkdownDisplay;
        assert_eq!(md_display.capability(), InboundDisplayCapability::SkillEcho);
        assert_eq!(md_display.render_batch(&[]), None);
        assert_eq!(
            md_display.render_batch(&[m1.clone(), m2.clone()]),
            Some(format!(
                "{}\n\n{}",
                format_inbound_markdown(&m1),
                format_inbound_markdown(&m2)
            ))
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

        let no_underline_blockquote = DisplayFormat {
            underline_headers: false,
            use_blockquote: true,
            quote_thread: false,
            ..fmt.clone()
        };
        assert_eq!(
            format_message_with_style(
                &no_underline_blockquote.inbound_prefix,
                "agy-1",
                Some("PR review"),
                7,
                "Line one\nLine two",
                &no_underline_blockquote,
                RenderTarget::Markdown,
            ),
            "📩 ❮❮❮ 🤖·`agy-1`  🧵·`PR review`  🔖·`7`\n\n> Line one\n> Line two"
        );

        let md_preview = render_example_exchange(&fmt, RenderTarget::Markdown);
        assert!(md_preview.contains("### 🧭 1. Registering & parking listener"));
        assert!(md_preview.contains("📡 ❯ 🤖·`agentelegraph` listening for inbound messages"));
        assert!(md_preview.contains("📤 ❯❯❯ 🤖·`reviewer-agy`  🧵·\"Round-trip check\"  🔖·`12`"));
        assert!(md_preview.contains("📩 ❮❮❮ 🤖·`reviewer-agy`  🧵·\"Round-trip check\"  🔖·`13`"));
        assert!(md_preview.contains("📋 ❯ 🤖·`3`"));
        assert!(!md_preview.contains('\x1b'));

        let term_color = render_example_exchange(&fmt, RenderTarget::Terminal { color: true });
        assert!(term_color.contains('\x1b'));
        assert!(term_color.contains("┌"));
        assert!(term_color.contains("┘"));

        let term_plain = render_example_exchange(&fmt, RenderTarget::Terminal { color: false });
        assert!(!term_plain.contains('\x1b'));
        assert!(term_plain.contains("┌"));
        assert!(term_plain.contains("┘"));
    }
}
