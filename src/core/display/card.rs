//! Single-recipient and multi-recipient message card formatters.

use super::format::{
    AGE_EMOJI, DisplayFormat, RenderTarget, format_denoted_field, format_optional_underline,
    normalized_body_lines, normalized_thread_id, repeat_rule_chars,
};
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

/// One recipient entry in a multi-recipient `send_message` rendered card.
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
) -> impl Iterator<Item = String> + 'a {
    section.iter().flat_map(move |raw| {
        wrap_ansi_line_to_width(raw, inner_width)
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
        ))
        .chain(std::iter::once(divider))
        .chain(render_box_section(
            body_lines,
            inner_width,
            left_border,
            right_border,
        ))
        .chain(std::iter::once(bottom))
        .collect()
}

fn format_message_header_line(
    prefix: &str,
    peer_session: &str,
    thread_id: Option<&str>,
    id: i64,
    sent_age: Option<&str>,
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
    let thread_part = normalized_thread_id(thread_id).map(|thread| {
        format_denoted_field(
            &fmt.thread_emoji,
            &fmt.field_connector,
            thread,
            !fmt.quote_thread,
            fmt.quote_thread,
            target,
        )
    });
    let age_part = sent_age
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|age| format_denoted_field(AGE_EMOJI, &fmt.field_connector, age, true, false, target));
    let meta = [Some(session_part), thread_part, Some(seq_part), age_part]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(&fmt.group_separator);

    format!("{prefix} {meta}")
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
    format_message_header_line(prefix, peer_session, thread_id, id, None, fmt, target)
}

/// Formats a single-peer message card using typed [`MessageCard`] and [`CardRenderContext`].
pub fn format_message_card(card: &MessageCard<'_>, ctx: &CardRenderContext<'_>) -> String {
    let fmt = ctx.fmt;
    let target = ctx.target;
    let header_line = format_message_header_line(
        card.prefix,
        card.peer_session,
        card.thread_id,
        card.id,
        card.sent_age,
        fmt,
        target,
    );
    let body_lines = normalized_body_lines(card.body);
    if body_lines.is_empty() {
        return format_optional_underline(&header_line, fmt, target, ctx.terminal_width);
    }

    match (fmt.frame_body, target) {
        (true, RenderTarget::Markdown) => {
            format_markdown_blockquote_card(&[&header_line], &body_lines, fmt, ctx.terminal_width)
        }
        (true, RenderTarget::Terminal { color }) => {
            format_terminal_box_lines(&[&header_line], &body_lines, fmt, color, ctx.terminal_width)
                .join("\n")
        }
        (true | false, RenderTarget::Plain)
        | (false, RenderTarget::Markdown | RenderTarget::Terminal { .. }) => {
            let normalized_body = body_lines
                .iter()
                .map(|line| if line.trim().is_empty() { "" } else { *line })
                .collect::<Vec<_>>()
                .join("\n");
            let header = format_optional_underline(&header_line, fmt, target, ctx.terminal_width);
            if matches!(target, RenderTarget::Plain) || fmt.underline_headers {
                format!("{header}\n{normalized_body}")
            } else {
                format!("{header}\n\n{normalized_body}")
            }
        }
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
    let fmt = ctx.fmt;
    let target = ctx.target;
    let count = card.recipients.len();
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

    let ids: Vec<i64> = card
        .recipients
        .iter()
        .filter_map(|r| r.message_id)
        .collect();
    let seq_part = if card.dry_run || ids.is_empty() {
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

    let thread_part = normalized_thread_id(card.thread_id).map(|thread| {
        format_denoted_field(
            &fmt.thread_emoji,
            &fmt.field_connector,
            thread,
            !fmt.quote_thread,
            fmt.quote_thread,
            target,
        )
    });
    let meta = [Some(session_part), thread_part, seq_part]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(&fmt.group_separator);
    let header_line = if card.dry_run {
        format!("{} [dry-run] {meta}", card.prefix)
    } else {
        format!("{} {meta}", card.prefix)
    };

    let recipients_label = if card.dry_run {
        "Matched"
    } else {
        "Recipients"
    };
    let recipients_summary = if card.recipients.is_empty() {
        "(none)".to_owned()
    } else {
        card.recipients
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

    let body_lines = normalized_body_lines(card.body);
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
            ctx.terminal_width,
        ),
        (true, RenderTarget::Terminal { color }) => format_terminal_box_lines(
            &[&header_line, &recipients_line],
            &body_lines,
            fmt,
            color,
            ctx.terminal_width,
        )
        .join("\n"),
        (true | false, RenderTarget::Plain)
        | (false, RenderTarget::Markdown | RenderTarget::Terminal { .. }) => {
            let normalized_body = body_lines
                .iter()
                .map(|line| if line.trim().is_empty() { "" } else { *line })
                .collect::<Vec<_>>()
                .join("\n");
            let header = format_optional_underline(&header_line, fmt, target, ctx.terminal_width);
            format!("{header}\n{recipients_line}\n{normalized_body}")
        }
    }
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
