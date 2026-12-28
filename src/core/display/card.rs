//! Single-recipient and multi-recipient message card builders and target renderers.

use std::borrow::Cow;

use crate::core::model::{DeliveryState, RegisterMode};
use crate::util::ansi::strip_ansi;

use super::format::{
    AGE_EMOJI, DisplayFormat, RenderTarget, format_denoted_field, format_humantime_ms,
    format_markdown_code_span, format_optional_underline, normalized_body_lines,
    normalized_thread_id, repeat_rule_chars,
};
use super::ir::{BadgeStyle, CardRecipient, CardRecipients, DisplayBadge, DisplayCard};
use super::wrap::{strip_ansi_and_backticks_width, visible_width_ansi, wrap_ansi_line_to_width};

const MARKDOWN_CARD_DIVIDER_CHAR: char = '┄';

/// Rendering context shared by message card formatters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardRenderContext<'a> {
    pub fmt: &'a DisplayFormat,
    pub target: RenderTarget,
    pub terminal_width: Option<u16>,
}

/// Content fields for rendering a single-peer message card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessageCard<'a> {
    pub prefix: &'a str,
    pub peer_session: &'a str,
    pub thread_id: Option<&'a str>,
    pub id: i64,
    pub sent_age: Option<&'a str>,
    pub body: &'a str,
}

/// One recipient entry in a multi-recipient `send` rendered card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MultiRecipientItem<'a> {
    pub session_id: &'a str,
    pub message_id: Option<i64>,
}

/// Content fields for rendering a multi-recipient (or dry-run) outbound message card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MultiMessageCard<'a> {
    pub prefix: &'a str,
    pub recipients: &'a [MultiRecipientItem<'a>],
    pub thread_id: Option<&'a str>,
    pub body: &'a str,
    pub dry_run: bool,
}

pub(super) fn format_badge(
    badge: &DisplayBadge,
    fmt: &DisplayFormat,
    target: RenderTarget,
) -> String {
    let (as_code, as_quoted) = match badge.style {
        BadgeStyle::Code => (true, false),
        BadgeStyle::Quoted => (false, true),
    };
    format_denoted_field(
        &badge.emoji,
        &fmt.field_connector,
        &badge.value,
        as_code,
        as_quoted,
        target,
    )
}

pub(super) fn thread_badge(thread_id: Option<&str>, fmt: &DisplayFormat) -> Option<DisplayBadge> {
    normalized_thread_id(thread_id).map(|thread| DisplayBadge {
        emoji: fmt.thread_emoji.clone(),
        value: thread.to_owned(),
        style: if fmt.quote_thread {
            BadgeStyle::Quoted
        } else {
            BadgeStyle::Code
        },
    })
}

fn message_header_badges(
    peer_session: &str,
    thread_id: Option<&str>,
    id: i64,
    sent_age: Option<&str>,
    fmt: &DisplayFormat,
) -> Vec<DisplayBadge> {
    let session_badge = DisplayBadge {
        emoji: fmt.session_emoji.clone(),
        value: peer_session.to_owned(),
        style: BadgeStyle::Code,
    };
    let seq_badge = DisplayBadge {
        emoji: fmt.sequence_emoji.clone(),
        value: id.to_string(),
        style: BadgeStyle::Code,
    };
    let age_badge = sent_age
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|age| DisplayBadge {
            emoji: AGE_EMOJI.to_owned(),
            value: age.to_owned(),
            style: BadgeStyle::Code,
        });

    [
        Some(session_badge),
        thread_badge(thread_id, fmt),
        Some(seq_badge),
        age_badge,
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Builds a pure [`DisplayCard`] IR from a [`MessageCard`] and [`DisplayFormat`].
pub fn build_message_card(card: &MessageCard<'_>, fmt: &DisplayFormat) -> DisplayCard {
    DisplayCard {
        prefix: card.prefix.to_owned(),
        badges: message_header_badges(
            card.peer_session,
            card.thread_id,
            card.id,
            card.sent_age,
            fmt,
        ),
        suffix: None,
        recipients: None,
        body_lines: normalized_body_lines(card.body)
            .into_iter()
            .map(ToOwned::to_owned)
            .collect(),
        warnings: Vec::new(),
        underline_when_empty: true,
    }
}

/// Builds a pure [`DisplayCard`] IR for a concise single-recipient outbound confirmation header.
pub fn build_outbound_confirmation_card(
    prefix: &str,
    peer_session: &str,
    thread_id: Option<&str>,
    id: i64,
    fmt: &DisplayFormat,
) -> DisplayCard {
    build_outbound_confirmation_card_with_state(
        prefix,
        peer_session,
        thread_id,
        id,
        DeliveryState::Pending,
        fmt,
    )
}

/// Builds a pure [`DisplayCard`] IR for a concise single-recipient outbound confirmation header
/// carrying an explicit `(queued_for_peer)` suffix for partitioned/federated sends while leaving
/// local single-host confirmation headers byte-identical.
pub fn build_outbound_confirmation_card_with_state(
    prefix: &str,
    peer_session: &str,
    thread_id: Option<&str>,
    id: i64,
    state: DeliveryState,
    fmt: &DisplayFormat,
) -> DisplayCard {
    let suffix = match state {
        DeliveryState::QueuedForPeer => Some("(queued_for_peer)".to_owned()),
        DeliveryState::Pending | DeliveryState::Delivered | DeliveryState::Revoked => None,
    };
    DisplayCard {
        prefix: prefix.to_owned(),
        badges: message_header_badges(peer_session, thread_id, id, None, fmt),
        suffix,
        recipients: None,
        body_lines: Vec::new(),
        warnings: Vec::new(),
        underline_when_empty: false,
    }
}

/// Builds a pure [`DisplayCard`] IR from a [`MultiMessageCard`] and [`DisplayFormat`].
pub fn build_multi_message_card(card: &MultiMessageCard<'_>, fmt: &DisplayFormat) -> DisplayCard {
    let count = card.recipients.len();
    let count_label = if count == 1 {
        "1 recipient".to_owned()
    } else {
        format!("{count} recipients")
    };
    let session_badge = DisplayBadge {
        emoji: fmt.session_emoji.clone(),
        value: count_label,
        style: BadgeStyle::Code,
    };

    let ids: Vec<i64> = card
        .recipients
        .iter()
        .filter_map(|r| r.message_id)
        .collect();
    let seq_badge = if card.dry_run || ids.is_empty() {
        None
    } else {
        let id_summary = match ids.as_slice() {
            [only] => only.to_string(),
            [a, b] => format!("{a}, {b}"),
            [a, b, c] => format!("{a}, {b}, {c}"),
            [first, .., last] => format!("{first}..={last}"),
            [] => String::new(),
        };
        Some(DisplayBadge {
            emoji: fmt.sequence_emoji.clone(),
            value: id_summary,
            style: BadgeStyle::Code,
        })
    };

    let badges = [
        Some(session_badge),
        thread_badge(card.thread_id, fmt),
        seq_badge,
    ]
    .into_iter()
    .flatten()
    .collect();

    let prefix = if card.dry_run {
        format!("{} [dry-run]", card.prefix)
    } else {
        card.prefix.to_owned()
    };
    let recipients = CardRecipients {
        label: if card.dry_run {
            "Matched"
        } else {
            "Recipients"
        },
        entries: card
            .recipients
            .iter()
            .map(|item| CardRecipient {
                session_id: item.session_id.to_owned(),
                message_id: item.message_id,
            })
            .collect(),
    };

    DisplayCard {
        prefix,
        badges,
        suffix: None,
        recipients: Some(recipients),
        body_lines: normalized_body_lines(card.body)
            .into_iter()
            .map(ToOwned::to_owned)
            .collect(),
        warnings: Vec::new(),
        underline_when_empty: false,
    }
}

/// Builds a pure [`DisplayCard`] IR for a message revocation confirmation.
pub fn build_revoke_card(to_session: &str, id: i64, fmt: &DisplayFormat) -> DisplayCard {
    build_revoke_card_with_remote(to_session, id, false, fmt)
}

/// Builds a pure [`DisplayCard`] IR for a message revocation confirmation, distinguishing
/// guaranteed local revocation from best-effort queued remote revocation tombstones.
pub fn build_revoke_card_with_remote(
    to_session: &str,
    id: i64,
    remote_revoke_queued: bool,
    fmt: &DisplayFormat,
) -> DisplayCard {
    let suffix = if remote_revoke_queued {
        "remote revoke queued (best-effort)"
    } else {
        "revoked"
    };
    DisplayCard {
        prefix: "↩️ ❯".to_owned(),
        badges: vec![
            DisplayBadge {
                emoji: fmt.session_emoji.clone(),
                value: to_session.to_owned(),
                style: BadgeStyle::Code,
            },
            DisplayBadge {
                emoji: fmt.sequence_emoji.clone(),
                value: id.to_string(),
                style: BadgeStyle::Code,
            },
        ],
        suffix: Some(suffix.to_owned()),
        recipients: None,
        body_lines: Vec::new(),
        warnings: Vec::new(),
        underline_when_empty: false,
    }
}

/// Builds a pure [`DisplayCard`] IR for a session registration status line.
pub fn build_registration_card(
    session_id: &str,
    mode: RegisterMode,
    duration_ms: Option<u64>,
    fmt: &DisplayFormat,
) -> DisplayCard {
    let status = match mode {
        RegisterMode::Listen => "listening for inbound messages",
        RegisterMode::OnDemand => "registered, check inbox on demand",
        RegisterMode::SendOnly => "registered, send-only",
    };
    let suffix = match duration_ms {
        Some(ms) => format!("{status} ({})", format_humantime_ms(ms)),
        None => status.to_owned(),
    };
    DisplayCard {
        prefix: fmt.register_prefix.clone(),
        badges: vec![DisplayBadge {
            emoji: fmt.session_emoji.clone(),
            value: session_id.to_owned(),
            style: BadgeStyle::Code,
        }],
        suffix: Some(suffix),
        recipients: None,
        body_lines: Vec::new(),
        warnings: Vec::new(),
        underline_when_empty: false,
    }
}

fn format_header_line(card: &DisplayCard, fmt: &DisplayFormat, target: RenderTarget) -> String {
    let meta = card
        .badges
        .iter()
        .map(|badge| format_badge(badge, fmt, target))
        .collect::<Vec<_>>()
        .join(&fmt.group_separator);
    let prefix = if target.uses_color() {
        Cow::Borrowed(card.prefix.as_str())
    } else {
        Cow::Owned(strip_ansi(&card.prefix))
    };
    let base = if meta.is_empty() {
        prefix.into_owned()
    } else {
        format!("{prefix} {meta}")
    };
    match card.suffix.as_deref() {
        Some(suffix) if target.uses_color() => format!("{base} {suffix}"),
        Some(suffix) => format!("{base} {}", strip_ansi(suffix)),
        None => base,
    }
}

fn format_recipients_line(recipients: &CardRecipients, target: RenderTarget) -> String {
    let summary = if recipients.entries.is_empty() {
        "(none)".to_owned()
    } else {
        recipients
            .entries
            .iter()
            .map(|entry| match (target, entry.message_id) {
                (RenderTarget::Markdown, Some(id)) => {
                    format!("{} (#{id})", format_markdown_code_span(&entry.session_id))
                }
                (RenderTarget::Markdown, None) => format_markdown_code_span(&entry.session_id),
                (RenderTarget::Terminal { color: true }, Some(id)) => {
                    format!("{} (#{id})", entry.session_id)
                }
                (RenderTarget::Terminal { color: true }, None) => entry.session_id.clone(),
                (RenderTarget::Plain | RenderTarget::Terminal { color: false }, Some(id)) => {
                    format!("{} (#{id})", strip_ansi(&entry.session_id))
                }
                (RenderTarget::Plain | RenderTarget::Terminal { color: false }, None) => {
                    strip_ansi(&entry.session_id)
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!("{}: {summary}", recipients.label)
}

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

    header_lines
        .iter()
        .map(|line| format!("> {line}"))
        .chain([divider, quoted_body])
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_box_section<'a>(
    section: &'a [&'a str],
    inner_width: usize,
    left_border: &'a str,
    right_border: &'a str,
    color: bool,
) -> impl Iterator<Item = String> + 'a {
    section.iter().flat_map(move |raw| {
        wrap_ansi_line_to_width(raw, inner_width, color)
            .into_iter()
            .map(move |wrapped| {
                let pad = inner_width.saturating_sub(visible_width_ansi(&wrapped));
                format!("{left_border}{wrapped}{}{right_border}", " ".repeat(pad))
            })
    })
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

    std::iter::once(top)
        .chain(render_box_section(
            header_lines,
            inner_width,
            left_border,
            right_border,
            color,
        ))
        .chain(std::iter::once(divider))
        .chain(render_box_section(
            body_lines,
            inner_width,
            left_border,
            right_border,
            color,
        ))
        .chain(std::iter::once(bottom))
        .collect()
}

fn sanitize_lines<'a>(lines: &'a [String], strip: bool) -> Vec<Cow<'a, str>> {
    if strip {
        lines
            .iter()
            .map(|line| Cow::Owned(strip_ansi(line)))
            .collect()
    } else {
        lines
            .iter()
            .map(|line| Cow::Borrowed(line.as_str()))
            .collect()
    }
}

fn append_warnings(base: String, warnings: &[Cow<'_, str>]) -> String {
    if warnings.is_empty() {
        base
    } else {
        let joined = warnings
            .iter()
            .map(AsRef::as_ref)
            .collect::<Vec<_>>()
            .join("\n");
        format!("{base}\n\n{joined}")
    }
}

fn render_unframed_card(
    header_line: &str,
    recipients_line: Option<&str>,
    body_lines: &[&str],
    fmt: &DisplayFormat,
    target: RenderTarget,
    terminal_width: Option<u16>,
) -> String {
    let normalized_body = body_lines
        .iter()
        .map(|line| if line.trim().is_empty() { "" } else { *line })
        .collect::<Vec<_>>()
        .join("\n");
    let header = format_optional_underline(header_line, fmt, target, terminal_width);
    if let Some(recipients) = recipients_line {
        format!("{header}\n{recipients}\n{normalized_body}")
    } else if matches!(target, RenderTarget::Plain) || fmt.underline_headers {
        format!("{header}\n{normalized_body}")
    } else {
        format!("{header}\n\n{normalized_body}")
    }
}

/// Projects a [`DisplayCard`] into GFM Markdown output.
pub fn render_markdown(
    card: &DisplayCard,
    fmt: &DisplayFormat,
    terminal_width: Option<u16>,
) -> String {
    let target = RenderTarget::Markdown;
    let header_line = format_header_line(card, fmt, target);
    let recipients_line = card
        .recipients
        .as_ref()
        .map(|r| format_recipients_line(r, target));
    let body_owned = sanitize_lines(&card.body_lines, true);
    let body_refs: Vec<&str> = body_owned.iter().map(AsRef::as_ref).collect();
    let warnings = sanitize_lines(&card.warnings, true);

    let base = if body_refs.is_empty() {
        if let Some(recipients) = recipients_line {
            format!("{header_line}  \n{recipients}")
        } else if card.underline_when_empty {
            format_optional_underline(&header_line, fmt, target, terminal_width)
        } else {
            header_line
        }
    } else if fmt.frame_body {
        let mut header_refs = vec![header_line.as_str()];
        if let Some(recipients) = recipients_line.as_deref() {
            header_refs.push(recipients);
        }
        format_markdown_blockquote_card(&header_refs, &body_refs, fmt, terminal_width)
    } else {
        render_unframed_card(
            &header_line,
            recipients_line.as_deref(),
            &body_refs,
            fmt,
            target,
            terminal_width,
        )
    };

    append_warnings(base, &warnings)
}

/// Projects a [`DisplayCard`] into terminal output (rounded box frame or unframed).
pub fn render_terminal(
    card: &DisplayCard,
    fmt: &DisplayFormat,
    color: bool,
    terminal_width: Option<u16>,
) -> String {
    let target = RenderTarget::Terminal { color };
    let header_line = format_header_line(card, fmt, target);
    let recipients_line = card
        .recipients
        .as_ref()
        .map(|r| format_recipients_line(r, target));
    let body_owned = sanitize_lines(&card.body_lines, !color);
    let body_refs: Vec<&str> = body_owned.iter().map(AsRef::as_ref).collect();
    let warnings = sanitize_lines(&card.warnings, !color);

    let base = if body_refs.is_empty() {
        if let Some(recipients) = recipients_line {
            format!("{header_line}\n{recipients}")
        } else if card.underline_when_empty {
            format_optional_underline(&header_line, fmt, target, terminal_width)
        } else {
            header_line
        }
    } else if fmt.frame_body {
        let mut header_refs = vec![header_line.as_str()];
        if let Some(recipients) = recipients_line.as_deref() {
            header_refs.push(recipients);
        }
        format_terminal_box_lines(&header_refs, &body_refs, fmt, color, terminal_width).join("\n")
    } else {
        render_unframed_card(
            &header_line,
            recipients_line.as_deref(),
            &body_refs,
            fmt,
            target,
            terminal_width,
        )
    };

    append_warnings(base, &warnings)
}

/// Projects a [`DisplayCard`] into compact plain text (no backticks, frames, or ANSI escapes).
pub fn render_plain(card: &DisplayCard, fmt: &DisplayFormat) -> String {
    let target = RenderTarget::Plain;
    let header_line = format_header_line(card, fmt, target);
    let recipients_line = card
        .recipients
        .as_ref()
        .map(|r| format_recipients_line(r, target));
    let body_owned = sanitize_lines(&card.body_lines, true);
    let body_refs: Vec<&str> = body_owned.iter().map(AsRef::as_ref).collect();
    let warnings = sanitize_lines(&card.warnings, true);

    let base = if body_refs.is_empty() {
        if let Some(recipients) = recipients_line {
            format!("{header_line}\n{recipients}")
        } else {
            header_line
        }
    } else {
        render_unframed_card(
            &header_line,
            recipients_line.as_deref(),
            &body_refs,
            fmt,
            target,
            None,
        )
    };

    append_warnings(base, &warnings)
}

/// Projects a [`DisplayCard`] using the target and width in [`CardRenderContext`].
pub fn render_card(card: &DisplayCard, ctx: &CardRenderContext<'_>) -> String {
    match ctx.target {
        RenderTarget::Plain => render_plain(card, ctx.fmt),
        RenderTarget::Markdown => render_markdown(card, ctx.fmt, ctx.terminal_width),
        RenderTarget::Terminal { color } => {
            render_terminal(card, ctx.fmt, color, ctx.terminal_width)
        }
    }
}

/// Formats a concise single-recipient outbound delivery confirmation header without echoing the body.
pub fn format_outbound_confirmation_with_style(
    prefix: &str,
    peer_session: &str,
    thread_id: Option<&str>,
    id: i64,
    fmt: &DisplayFormat,
    target: RenderTarget,
) -> String {
    format_outbound_confirmation_with_state(
        prefix,
        peer_session,
        thread_id,
        id,
        DeliveryState::Pending,
        fmt,
        target,
    )
}

/// Formats a concise single-recipient outbound delivery confirmation header with delivery-state
/// awareness (rendering `(queued_for_peer)` for remote outbox sends and staying byte-identical for
/// local sends).
pub fn format_outbound_confirmation_with_state(
    prefix: &str,
    peer_session: &str,
    thread_id: Option<&str>,
    id: i64,
    state: DeliveryState,
    fmt: &DisplayFormat,
    target: RenderTarget,
) -> String {
    let card = build_outbound_confirmation_card_with_state(
        prefix,
        peer_session,
        thread_id,
        id,
        state,
        fmt,
    );
    render_card(
        &card,
        &CardRenderContext {
            fmt,
            target,
            terminal_width: None,
        },
    )
}

/// Formats a single-peer message card using typed [`MessageCard`] and [`CardRenderContext`].
pub fn format_message_card(card: &MessageCard<'_>, ctx: &CardRenderContext<'_>) -> String {
    render_card(&build_message_card(card, ctx.fmt), ctx)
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
    format_message_card(
        &MessageCard {
            prefix,
            peer_session,
            thread_id,
            id,
            sent_age: None,
            body,
        },
        &CardRenderContext {
            fmt,
            target,
            terminal_width: None,
        },
    )
}

/// Formats a multi-recipient (or dry-run) outbound message card using typed
/// [`MultiMessageCard`] and [`CardRenderContext`].
pub fn format_multi_message_card(
    card: &MultiMessageCard<'_>,
    ctx: &CardRenderContext<'_>,
) -> String {
    render_card(&build_multi_message_card(card, ctx.fmt), ctx)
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
    format_multi_message_card(
        &MultiMessageCard {
            prefix,
            recipients,
            thread_id,
            body,
            dry_run,
        },
        &CardRenderContext {
            fmt,
            target,
            terminal_width: None,
        },
    )
}
