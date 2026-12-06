//! Pure inbound message display capabilities and canonical message formatters.
//!
//! Uses `std` alone with immutable values and algebraic data types so every
//! harness integration (MCP Channels, hooks, TUI plugins, and skill fallback)
//! shares one canonical formatting contract.

use crate::core::model::{ClientVendor, MessageRecord, PeerSummary};

/// Canonical visual prefix used for registration confirmations.
pub const REGISTRATION_PREFIX: &str = "📡 ❯";

/// Canonical visual prefix used for all displayed inbound `agentelegraph` messages.
pub const INBOUND_PREFIX: &str = "📩 🔻 ❯";

/// Canonical visual prefix used for all displayed outbound `agentelegraph` messages.
pub const OUTBOUND_PREFIX: &str = "📤 🔺 ❯";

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
            ClientVendor::ClaudeCode => Self::ProgrammaticChannelAndHook,
            ClientVendor::OpenCode => Self::ProgrammaticTuiToast,
            ClientVendor::Antigravity | ClientVendor::Codex | ClientVendor::Other(_) => {
                Self::SkillEcho
            }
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlainTextDisplay {
    capability: InboundDisplayCapability,
}

impl PlainTextDisplay {
    pub const fn new(capability: InboundDisplayCapability) -> Self {
        Self { capability }
    }
}

impl InboundMessageDisplay for PlainTextDisplay {
    type Output = String;

    fn capability(&self) -> InboundDisplayCapability {
        self.capability
    }

    fn render_message(&self, message: &MessageRecord) -> Self::Output {
        format_inbound_plain(message)
    }

    fn render_batch(&self, messages: &[MessageRecord]) -> Option<Self::Output> {
        format_inbound_batch_plain(messages)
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

/// Formats an inbound message as Markdown with the canonical `📩 🔻 ❯` header and plain paragraph body.
pub fn format_inbound_markdown(msg: &MessageRecord) -> String {
    format_inbound_markdown_summary(&InboundMessageSummary::from(msg))
}

/// Formats an [`InboundMessageSummary`] as Markdown with a plain paragraph body below the header.
pub fn format_inbound_markdown_summary(msg: &InboundMessageSummary<'_>) -> String {
    let header = match normalized_thread_id(msg.thread_id) {
        Some(thread) => format!(
            "{INBOUND_PREFIX} 🤖 `{}`: 🧵 \"{thread}\" 🔖 `{}`",
            msg.from_session, msg.id
        ),
        None => format!(
            "{INBOUND_PREFIX} 🤖 `{}`: 🔖 `{}`",
            msg.from_session, msg.id
        ),
    };

    if msg.body.is_empty() {
        header
    } else {
        format!("{header}\n\n{}", msg.body)
    }
}

/// Formats an outbound message as Markdown with the canonical `📤 🔺 ❯` header and plain paragraph body.
pub fn format_outbound_markdown(msg: &MessageRecord) -> String {
    format_outbound_markdown_summary(&OutboundMessageSummary::from(msg))
}

/// Formats an [`OutboundMessageSummary`] as Markdown with a plain paragraph body below the header.
pub fn format_outbound_markdown_summary(msg: &OutboundMessageSummary<'_>) -> String {
    let header = match normalized_thread_id(msg.thread_id) {
        Some(thread) => format!(
            "{OUTBOUND_PREFIX} 🤖 `{}`: 🧵 \"{thread}\" 🔖 `{}`",
            msg.to_session, msg.id
        ),
        None => format!("{OUTBOUND_PREFIX} 🤖 `{}`: 🔖 `{}`", msg.to_session, msg.id),
    };

    if msg.body.is_empty() {
        header
    } else {
        format!("{header}\n\n{}", msg.body)
    }
}

/// Formats a session registration confirmation as Markdown with the canonical `📡 ❯` prefix.
pub fn format_registration_markdown(session_id: &str, mode: &str) -> String {
    let status = match mode.trim() {
        "listen" => "listening for inbound messages",
        "on-demand" => "registered, check inbox on demand",
        "send-only" => "registered, send-only",
        other => other,
    };
    format!("{REGISTRATION_PREFIX} 🤖 `{session_id}`: {status}")
}

/// Formats active peer sessions as a Markdown table with the canonical `📋 ❯` header.
pub fn format_sessions_markdown(sessions: &[PeerSummary]) -> String {
    let header = format!("{SESSIONS_PREFIX} 🤖 `{}`", sessions.len());
    if sessions.is_empty() {
        return header;
    }

    let rows = sessions
        .iter()
        .map(|peer| {
            format!(
                "| `{}` | `{}` | `{}` | `{}` |",
                peer.session_id.as_str(),
                peer.vendor.as_label(),
                peer.unread_count,
                peer.workspace
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    format!(
        "{header}\n\n| Session | Vendor | Unread | Workspace |\n| --- | --- | ---: | --- |\n{rows}"
    )
}

/// Formats an inbound message as plain text for terminal `systemMessage`, TUI toasts,
/// and MCP channel notifications.
pub fn format_inbound_plain(msg: &MessageRecord) -> String {
    format_inbound_plain_summary(&InboundMessageSummary::from(msg))
}

/// Formats an [`InboundMessageSummary`] as plain text with the canonical `📩 🔻 ❯` prefix.
pub fn format_inbound_plain_summary(msg: &InboundMessageSummary<'_>) -> String {
    match normalized_thread_id(msg.thread_id) {
        Some(thread) => format!(
            "{INBOUND_PREFIX} 🤖 {}: 🧵 \"{thread}\" 🔖 {}\n{}",
            msg.from_session, msg.id, msg.body
        ),
        None => format!(
            "{INBOUND_PREFIX} 🤖 {}: 🔖 {}\n{}",
            msg.from_session, msg.id, msg.body
        ),
    }
}

/// Formats a batch of inbound [`MessageRecord`] values as plain text, returning `None` when empty.
pub fn format_inbound_batch_plain(messages: &[MessageRecord]) -> Option<String> {
    if messages.is_empty() {
        return None;
    }
    Some(
        messages
            .iter()
            .map(format_inbound_plain)
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// Formats a batch of [`InboundMessageSummary`] values as plain text, returning `None` when empty.
pub fn format_inbound_batch_plain_summaries(
    messages: &[InboundMessageSummary<'_>],
) -> Option<String> {
    if messages.is_empty() {
        return None;
    }
    Some(
        messages
            .iter()
            .map(format_inbound_plain_summary)
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

fn normalized_thread_id(thread_id: Option<&str>) -> Option<&str> {
    thread_id.map(str::trim).filter(|t| !t.is_empty())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::collections::BTreeMap;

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
            ClientVendor::ClaudeCode.inbound_display_capability(),
            InboundDisplayCapability::ProgrammaticChannelAndHook
        );
        assert_eq!(
            ClientVendor::OpenCode.inbound_display_capability(),
            InboundDisplayCapability::ProgrammaticTuiToast
        );
    }

    #[test]
    fn format_markdown_handles_single_line_multiline_and_thread_id() {
        let single = sample_message(4, "agy-1", None, "Ready for review");
        assert_eq!(
            format_inbound_markdown(&single),
            "📩 🔻 ❯ 🤖 `agy-1`: 🔖 `4`\n\nReady for review"
        );

        let threaded_multiline = sample_message(
            12,
            "claude-reviewer",
            Some("PR review"),
            "Line one\n\nLine three",
        );
        assert_eq!(
            format_inbound_markdown(&threaded_multiline),
            "📩 🔻 ❯ 🤖 `claude-reviewer`: 🧵 \"PR review\" 🔖 `12`\n\nLine one\n\nLine three"
        );
    }

    #[test]
    fn format_outbound_registration_and_sessions_markdown_match_canonical_templates() {
        let single = sample_message(4, "agy-1", None, "Ready for review");
        assert_eq!(
            format_outbound_markdown(&single),
            "📤 🔺 ❯ 🤖 `receiver`: 🔖 `4`\n\nReady for review"
        );

        let threaded = sample_message(12, "agy-1", Some("PR review"), "Line one\nLine two");
        assert_eq!(
            format_outbound_markdown(&threaded),
            "📤 🔺 ❯ 🤖 `receiver`: 🧵 \"PR review\" 🔖 `12`\n\nLine one\nLine two"
        );

        assert_eq!(
            format_registration_markdown("agy-main", "listen"),
            "📡 ❯ 🤖 `agy-main`: listening for inbound messages"
        );
        assert_eq!(
            format_registration_markdown("agy-main", "on-demand"),
            "📡 ❯ 🤖 `agy-main`: registered, check inbox on demand"
        );
        assert_eq!(
            format_registration_markdown("agy-main", "send-only"),
            "📡 ❯ 🤖 `agy-main`: registered, send-only"
        );

        assert_eq!(format_sessions_markdown(&[]), "📋 ❯ 🤖 `0`");

        let peer = PeerSummary {
            session_id: SessionId::parse("claude-1").unwrap(),
            vendor: ClientVendor::ClaudeCode,
            workspace: "agentelegraph".to_owned(),
            description: Some("reviewer".to_owned()),
            supports_claude_channel: true,
            registered_at: TimestampMs::new(1000).unwrap(),
            last_seen_at: TimestampMs::new(2000).unwrap(),
            unread_count: 2,
        };
        assert_eq!(
            format_sessions_markdown(&[peer]),
            "📋 ❯ 🤖 `1`\n\n| Session | Vendor | Unread | Workspace |\n| --- | --- | ---: | --- |\n| `claude-1` | `claude-code` | `2` | `agentelegraph` |"
        );
    }

    #[test]
    fn format_plain_handles_optional_thread_id_and_multiline_body() {
        let simple = sample_message(5, "codex-1", None, "Build succeeded");
        assert_eq!(
            format_inbound_plain(&simple),
            "📩 🔻 ❯ 🤖 codex-1: 🔖 5\nBuild succeeded"
        );

        let threaded = sample_message(9, "agy-main", Some("CI run"), "Checks green\nAll 42 passed");
        assert_eq!(
            format_inbound_plain(&threaded),
            "📩 🔻 ❯ 🤖 agy-main: 🧵 \"CI run\" 🔖 9\nChecks green\nAll 42 passed"
        );

        let blank_thread = sample_message(10, "agy-main", Some("   "), "Blank thread ignored");
        assert_eq!(
            format_inbound_plain(&blank_thread),
            "📩 🔻 ❯ 🤖 agy-main: 🔖 10\nBlank thread ignored"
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
                "📩 🔻 ❯ 🤖 agy-1: 🔖 1\nFirst\n📩 🔻 ❯ 🤖 codex-1: 🧵 \"Round-trip check\" 🔖 2\nSecond"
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

        let md_display = MarkdownDisplay;
        assert_eq!(md_display.capability(), InboundDisplayCapability::SkillEcho);
        assert_eq!(md_display.render_batch(&[]), None);
        assert_eq!(
            md_display.render_batch(&[m1, m2]),
            Some(
                "📩 🔻 ❯ 🤖 `agy-1`: 🔖 `1`\n\nFirst\n\n📩 🔻 ❯ 🤖 `codex-1`: 🧵 \"Round-trip check\" 🔖 `2`\n\nSecond"
                    .to_owned()
            )
        );
    }
}
