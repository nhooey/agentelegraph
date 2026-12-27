//! Unicode display width measurement and SGR-preserving terminal line wrapping.

use std::borrow::Cow;

use textwrap::Options;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::util::ansi::strip_ansi;

pub(super) fn display_width_char(ch: char) -> usize {
    UnicodeWidthChar::width(ch).unwrap_or(0)
}

pub(super) fn display_width_str(s: &str) -> usize {
    UnicodeWidthStr::width(s)
}

pub(super) fn strip_ansi_and_backticks_width(s: &str) -> usize {
    let plain = strip_ansi(s);
    if plain.contains('`') {
        let without_backticks: String = plain.chars().filter(|&c| c != '`').collect();
        display_width_str(&without_backticks)
    } else {
        display_width_str(&plain)
    }
}

pub(super) fn visible_width_ansi(s: &str) -> usize {
    if !s.contains('\x1b') {
        return display_width_str(s);
    }
    display_width_str(&strip_ansi(s))
}

pub(super) fn truncate_display_width(value: &str, max_width: usize) -> String {
    if display_width_str(value) <= max_width {
        return value.to_owned();
    }
    if max_width == 0 {
        return String::new();
    }
    let budget = max_width.saturating_sub(1);
    let mut out = String::new();
    let mut used = 0usize;
    for ch in value.chars() {
        let ch_width = display_width_char(ch);
        if used + ch_width > budget {
            break;
        }
        out.push(ch);
        used += ch_width;
    }
    out.push('…');
    out
}

fn is_zero_sgr_param(param: &str) -> bool {
    param.is_empty() || param.bytes().all(|b| b == b'0')
}

fn apply_sgr_sequence(seq: &str, active_sgr: &mut String) {
    let Some(params) = seq.strip_prefix("\x1b[").and_then(|s| s.strip_suffix('m')) else {
        active_sgr.push_str(seq);
        return;
    };
    let parts: Vec<&str> = params.split(';').collect();
    let mut last_reset_idx: Option<usize> = None;
    let mut idx = 0usize;
    while idx < parts.len() {
        let part = parts[idx];
        if matches!(part, "38" | "48" | "58") {
            match parts.get(idx + 1).copied() {
                Some("5") => {
                    idx += 3;
                    continue;
                }
                Some("2") => {
                    idx += 5;
                    continue;
                }
                _ => {}
            }
        } else if is_zero_sgr_param(part) {
            last_reset_idx = Some(idx);
        }
        idx += 1;
    }

    if let Some(reset_idx) = last_reset_idx {
        active_sgr.clear();
        let trailing = &parts[reset_idx + 1..];
        if !trailing.is_empty() {
            active_sgr.push_str("\x1b[");
            active_sgr.push_str(&trailing.join(";"));
            active_sgr.push('m');
        }
    } else {
        active_sgr.push_str(seq);
    }
}

fn next_sgr_state(line: &str, mut active_sgr: String) -> String {
    if !line.contains('\x1b') {
        return active_sgr;
    }
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            let mut seq = String::from("\x1b");
            if let Some(bracket) = chars.next() {
                seq.push(bracket);
            }
            for esc in chars.by_ref() {
                seq.push(esc);
                if ('\x40'..='\x7e').contains(&esc) {
                    if esc == 'm' {
                        apply_sgr_sequence(&seq, &mut active_sgr);
                    }
                    break;
                }
            }
        }
    }
    active_sgr
}

fn apply_sgr_carryover<'a>(lines: impl IntoIterator<Item = Cow<'a, str>>) -> Vec<String> {
    let (_, styled) = lines.into_iter().fold(
        (String::new(), Vec::new()),
        |(active_sgr, mut out), line| {
            let next_sgr = next_sgr_state(&line, active_sgr.clone());
            let reopen = !active_sgr.is_empty() && !line.is_empty();
            let close = !next_sgr.is_empty() && !line.is_empty();
            let mut rendered = String::with_capacity(
                usize::from(reopen) * active_sgr.len() + line.len() + usize::from(close) * 4,
            );
            if reopen {
                rendered.push_str(&active_sgr);
            }
            rendered.push_str(&line);
            if close {
                rendered.push_str("\x1b[0m");
            }
            out.push(rendered);
            (next_sgr, out)
        },
    );
    styled
}

fn wrap_fit_unicode_width(text: &str, max_width: usize) -> Vec<String> {
    wrap_segment_to_unicode_width(text, max_width, max_width)
}

fn wrap_segment_to_unicode_width(text: &str, max_width: usize, limit: usize) -> Vec<String> {
    let options = Options::new(limit).break_words(true);
    let wrapped = textwrap::wrap(text, &options);
    if limit <= 1
        || !wrapped
            .iter()
            .any(|segment| visible_width_ansi(segment) > max_width)
    {
        return wrapped.into_iter().map(Cow::into_owned).collect();
    }

    wrapped
        .into_iter()
        .flat_map(|segment| {
            let actual = visible_width_ansi(&segment);
            if actual <= max_width {
                return vec![segment.into_owned()];
            }
            let estimated = textwrap::core::display_width(&segment);
            let next_limit = max_width
                .saturating_mul(estimated)
                .checked_div(actual)
                .unwrap_or(1)
                .min(limit.saturating_sub(1))
                .max(1);
            wrap_segment_to_unicode_width(&segment, max_width, next_limit)
        })
        .collect()
}

pub(super) fn wrap_ansi_line_to_width(line: &str, max_width: usize, color: bool) -> Vec<String> {
    let source = if color {
        Cow::Borrowed(line)
    } else {
        Cow::Owned(strip_ansi(line))
    };
    if source.trim().is_empty() {
        return vec![String::new()];
    }

    let expanded = source.replace('\t', "    ");
    let max_width = max_width.max(1);
    let preserve_ansi = color && expanded.contains('\x1b');
    if visible_width_ansi(&expanded) <= max_width {
        return if preserve_ansi {
            apply_sgr_carryover(std::iter::once(Cow::Borrowed(expanded.as_str())))
        } else {
            vec![expanded]
        };
    }

    let wrapped = wrap_fit_unicode_width(&expanded, max_width);
    if preserve_ansi {
        apply_sgr_carryover(wrapped.into_iter().map(Cow::Owned))
    } else {
        wrapped
    }
}
