//! Pure inbound message display capabilities and canonical message formatters.
//!
//! Uses immutable values and algebraic data types so every harness integration
//! (MCP Channels, hooks, TUI plugins, and skill fallback) shares one canonical
//! formatting contract.
//!
//! # Library boundary
//!
//! - Terminal column widths use `unicode-width` (`UnicodeWidthChar` / `UnicodeWidthStr`),
//!   plain ANSI stripping uses [`crate::util::ansi::strip_ansi`], terminal card line
//!   wrapping delegates to `textwrap` with a small SGR-carryover pass, and terminal
//!   session tables render via `comfy-table` (`presets::UTF8_FULL`).
//! - UTC timestamp formatting ([`format_utc_timestamp`]) uses `chrono`, compact
//!   duration formatting ([`format_humantime_ms`]) uses `humantime`, and relative
//!   age formatting ([`format_relative_age`]) remains a small `std`-only helper.

mod activity;
mod alert;
mod awareness;
mod card;
mod format;
mod ir;
mod table;
mod tool_card;
mod wrap;

#[cfg(test)]
mod tests;

use crate::core::model::{
    ClientVendor, MessageRecord, RecipientStatus, RegisterMode, TimestampMs, is_broker_alert,
};

use self::format::format_denoted_field;

pub use self::activity::format_activity_snapshot;
pub use self::alert::{
    build_ack_timeout_alert_card, build_ack_timeout_alert_card_parts, build_broker_alert_card,
    build_broker_alert_card_parts, build_unread_alert_card, build_unread_alert_card_parts,
    format_broker_alert_plain_with_style, format_broker_alert_with_style, format_unread_alert,
    format_unread_alert_plain_with_style, format_unread_alert_with_style,
};
pub use self::awareness::{
    CallerAwarenessFooter, MAX_AWARENESS_THREAD_WIDTH, OutboundAwarenessItem,
    OutboundAwarenessSection, ResolvedOutboundAwarenessItem, append_awareness_footer,
    build_caller_awareness_footer, format_caller_awareness_footer, render_caller_awareness_footer,
};
pub use self::card::{
    CardRenderContext, MessageCard, MultiMessageCard, MultiRecipientItem, build_message_card,
    build_multi_message_card, build_outbound_confirmation_card,
    build_outbound_confirmation_card_with_state, build_registration_card, build_revoke_card,
    build_revoke_card_with_remote, format_message_card, format_message_with_style,
    format_multi_message_card, format_multi_message_with_style,
    format_outbound_confirmation_with_state, format_outbound_confirmation_with_style, render_card,
    render_markdown, render_plain, render_terminal,
};
pub use self::format::{
    DisplayFormat, PreviewMode, ProgrammaticRenderPolicy, RenderTarget, detect_render_target,
    detect_terminal_table_target, format_duration_seconds, format_humantime_ms,
    format_relative_age, format_utc_timestamp, parse_columns_env,
};
pub use self::ir::{
    BadgeStyle, CardRecipient, CardRecipients, ColumnAlign, DisplayBadge, DisplayCard, DisplayView,
    SessionsTable, SessionsTableRow, TableColumn,
};
pub use self::table::{
    SessionRow, build_sessions_table, build_sessions_table_with_options, comfy_cell_alignment,
    format_sessions_with_style, new_styled_table, render_example_exchange,
    render_example_exchange_with_width, render_plain_comfy_table, render_table,
};
pub use self::tool_card::{build_tool_result_view, format_tool_result_card, render_view};

/// How an interactive agent harness displays `agentelegraph` cards and confirmations
/// to the human user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DisplayCapability {
    /// Harness renders inline Markdown cards via hook `injectSteps` carrying
    /// `systemMessage: ""` and `metadata.user_markdown` (e.g., Antigravity CLI).
    ProgrammaticInlineMarkdown,
    /// Harness receives programmatic push notifications via MCP Channels
    /// and/or PostToolUse `systemMessage` (e.g., Claude Code).
    ProgrammaticChannelAndHook,
    /// Harness plugin renders programmatic TUI toasts on broker tool completions
    /// and inbound messages (e.g., OpenCode).
    ProgrammaticTuiToast,
    /// Harness cannot programmatically display broker cards in the chat UI;
    /// the agent echoes them via `SKILL.md` (e.g., Codex and hookless clients).
    SkillEcho,
}

/// Backwards-compatible alias for [`DisplayCapability`].
pub type InboundDisplayCapability = DisplayCapability;

impl DisplayCapability {
    /// Returns `true` when the harness displays broker cards programmatically
    /// without requiring the agent to echo them manually in its reply.
    pub const fn is_programmatic(self) -> bool {
        match self {
            Self::ProgrammaticInlineMarkdown
            | Self::ProgrammaticChannelAndHook
            | Self::ProgrammaticTuiToast => true,
            Self::SkillEcho => false,
        }
    }

    /// Resolves whether the broker should emit `echo_rendered: true` (and populate
    /// `rendered` Markdown) for this harness capability under `policy`.
    pub const fn should_echo_rendered(self, policy: ProgrammaticRenderPolicy) -> bool {
        match policy {
            ProgrammaticRenderPolicy::Auto => !self.is_programmatic(),
            ProgrammaticRenderPolicy::Always => false,
            ProgrammaticRenderPolicy::Never => true,
        }
    }

    /// Resolves the display capability for a parsed [`ClientVendor`].
    pub const fn for_vendor(vendor: &ClientVendor) -> Self {
        match vendor {
            ClientVendor::Known(harness) => harness.display_capability(),
            ClientVendor::Other(_) => Self::SkillEcho,
        }
    }
}

impl ClientVendor {
    /// Returns this vendor's programmatic display capability.
    pub const fn display_capability(&self) -> DisplayCapability {
        DisplayCapability::for_vendor(self)
    }

    /// Backwards-compatible alias for [`Self::display_capability`].
    pub const fn inbound_display_capability(&self) -> DisplayCapability {
        self.display_capability()
    }
}

/// Resolves the display capability for a raw vendor label (case-insensitive).
///
/// Unknown or empty vendor labels safely fall back to [`DisplayCapability::SkillEcho`].
pub fn display_capability(vendor: &str) -> DisplayCapability {
    match ClientVendor::parse(vendor) {
        Ok(parsed) => DisplayCapability::for_vendor(&parsed),
        Err(_) => DisplayCapability::SkillEcho,
    }
}

/// Backwards-compatible alias for [`display_capability`].
pub fn inbound_display_capability(vendor: &str) -> DisplayCapability {
    display_capability(vendor)
}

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
            delivered_at: msg.status.delivered_at(),
        }
    }
}

/// Formats an inbound message as plain text using the provided [`DisplayFormat`].
///
/// Synthetic broker alert records are routed through [`format_broker_alert_plain_with_style`].
pub fn format_inbound_plain_with_style(msg: &MessageRecord, fmt: &DisplayFormat) -> String {
    if is_broker_alert(msg) {
        return format_broker_alert_plain_with_style(msg, fmt);
    }
    format_inbound_plain_summary_with_style(&InboundMessageSummary::from(msg), fmt)
}

/// Formats a batch of [`MessageRecord`] values as plain text using `fmt`,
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

/// Formats an [`InboundMessageSummary`] as plain text using the provided [`DisplayFormat`].
pub fn format_inbound_plain_summary_with_style(
    msg: &InboundMessageSummary<'_>,
    fmt: &DisplayFormat,
) -> String {
    let sent_age = msg
        .created_at
        .zip(msg.delivered_at)
        .map(|(created, delivered)| format_relative_age(delivered, created));
    format_message_card(
        &MessageCard {
            prefix: &fmt.inbound_prefix,
            peer_session: msg.from_session,
            thread_id: msg.thread_id,
            id: msg.id,
            sent_age: sent_age.as_deref(),
            body: msg.body,
        },
        &CardRenderContext {
            fmt,
            target: RenderTarget::Plain,
            terminal_width: None,
        },
    )
}

/// Formats an inbound [`MessageRecord`] with its relative send-age (`created_at` to
/// `delivered_at.unwrap_or(now)`) using [`DisplayFormat`], [`RenderTarget`], and an
/// optional detected `terminal_width`.
///
/// Synthetic broker alert records are routed through [`format_broker_alert_with_style`].
pub fn format_inbound_message_with_style(
    msg: &MessageRecord,
    now: TimestampMs,
    fmt: &DisplayFormat,
    target: RenderTarget,
    terminal_width: Option<u16>,
) -> String {
    if is_broker_alert(msg) {
        return format_broker_alert_with_style(msg, fmt, target, terminal_width);
    }
    let sent_age = format_relative_age(msg.status.delivered_at().unwrap_or(now), msg.created_at);
    format_message_card(
        &MessageCard {
            prefix: &fmt.inbound_prefix,
            peer_session: msg.from_session.as_str(),
            thread_id: msg.thread_id.as_deref(),
            id: msg.id.as_i64(),
            sent_age: Some(&sent_age),
            body: &msg.body,
        },
        &CardRenderContext {
            fmt,
            target,
            terminal_width,
        },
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

/// Formats a liveness warning for `send` when the target recipient is not actively listening.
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
            "⚠️ {session_label} is not active (last seen {relative} · {absolute}) — message queued; call revoke to cancel."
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
    format_revoke_with_remote_style(to_session, id, false, fmt, target)
}

/// Formats a message revocation confirmation line using [`DisplayFormat`] and [`RenderTarget`],
/// distinguishing guaranteed local revocation from best-effort queued remote revocation.
pub fn format_revoke_with_remote_style(
    to_session: &str,
    id: i64,
    remote_revoke_queued: bool,
    fmt: &DisplayFormat,
    target: RenderTarget,
) -> String {
    render_card(
        &build_revoke_card_with_remote(to_session, id, remote_revoke_queued, fmt),
        &CardRenderContext {
            fmt,
            target,
            terminal_width: None,
        },
    )
}

/// Formats a registration status line using the configured [`DisplayFormat`] and [`RenderTarget`].
pub fn format_registration_with_style(
    session_id: &str,
    mode: RegisterMode,
    fmt: &DisplayFormat,
    target: RenderTarget,
) -> String {
    format_registration_with_style_and_duration(session_id, mode, None, fmt, target)
}

/// Formats a registration status line with an optional end-to-end duration suffix
/// (for example, ` (4s)` or ` (420ms)`), omitting the suffix cleanly when `duration_ms` is `None`.
pub fn format_registration_with_style_and_duration(
    session_id: &str,
    mode: RegisterMode,
    duration_ms: Option<u64>,
    fmt: &DisplayFormat,
    target: RenderTarget,
) -> String {
    render_card(
        &build_registration_card(session_id, mode, duration_ms, fmt),
        &CardRenderContext {
            fmt,
            target,
            terminal_width: None,
        },
    )
}
