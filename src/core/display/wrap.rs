//! Unicode display width measurement and SGR-preserving terminal line wrapping.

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

fn break_long_word(word: &str, max_width: usize) -> Vec<String> {
    let (chunks, current, _) = word.chars().fold(
        (Vec::new(), String::new(), 0usize),
        |(mut chunks, mut current, current_width), ch| {
            let ch_width = display_width_char(ch);
            if !current.is_empty() && ch_width > 0 && current_width + ch_width > max_width {
                chunks.push(std::mem::take(&mut current));
            }
            current.push(ch);
            let next_width = display_width_str(&current);
            (chunks, current, next_width)
        },
    );
    chunks
        .into_iter()
        .chain((!current.is_empty()).then_some(current))
        .collect()
}

struct PlainWrapState {
    lines: Vec<String>,
    current: String,
    current_width: usize,
    has_word: bool,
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
    let initial_indent = if leading_spaces < max_width {
        " ".repeat(leading_spaces)
    } else {
        String::new()
    };
    let initial_width = initial_indent.len();

    let state = trimmed_start.split_whitespace().fold(
        PlainWrapState {
            lines: Vec::new(),
            current: initial_indent,
            current_width: initial_width,
            has_word: false,
        },
        |mut state, word| {
            let word_width = display_width_str(word);
            if word_width > max_width {
                if state.has_word {
                    state.lines.push(std::mem::take(&mut state.current));
                    state.current_width = 0;
                    state.has_word = false;
                }
                let mut chunks = break_long_word(word, max_width);
                if let Some(last) = chunks.pop() {
                    state.lines.extend(chunks);
                    state.current_width = display_width_str(&last);
                    state.current = last;
                    state.has_word = true;
                }
                return state;
            }

            if !state.has_word {
                if state.current_width + word_width > max_width {
                    state.current.clear();
                    state.current_width = 0;
                }
                state.current.push_str(word);
                state.current_width += word_width;
                state.has_word = true;
            } else if state.current_width + 1 + word_width <= max_width {
                state.current.push(' ');
                state.current.push_str(word);
                state.current_width += 1 + word_width;
            } else {
                state.lines.push(std::mem::take(&mut state.current));
                state.current.push_str(word);
                state.current_width = word_width;
            }
            state
        },
    );

    let trailing = (state.has_word || state.lines.is_empty()).then_some(state.current);
    state.lines.into_iter().chain(trailing).collect()
}

fn next_sgr_state(s: &str, initial_sgr: Option<String>) -> Option<String> {
    let mut active_sgr = initial_sgr;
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
                        active_sgr = if seq == "\x1b[0m" || seq == "\x1b[m" {
                            None
                        } else {
                            Some(seq)
                        };
                    }
                    break;
                }
            }
        }
    }
    active_sgr
}

fn break_long_ansi_word(
    word: &str,
    max_width: usize,
    initial_sgr: Option<String>,
) -> (Vec<String>, Option<String>) {
    let mut active_sgr = initial_sgr;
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
                        active_sgr = if seq == "\x1b[0m" || seq == "\x1b[m" {
                            None
                        } else {
                            Some(seq.clone())
                        };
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
            if let Some(ref sgr) = active_sgr {
                current.push_str(sgr);
            }
        }
        current.push(ch);
        current_width = visible_width_ansi(&current);
    }

    let trailing = (current_width > 0 || chunks.is_empty()).then_some(current);
    (chunks.into_iter().chain(trailing).collect(), active_sgr)
}

struct AnsiWrapState {
    lines: Vec<String>,
    current: String,
    current_width: usize,
    has_word: bool,
    active_sgr: Option<String>,
}

pub(super) fn wrap_ansi_line_to_width(line: &str, max_width: usize) -> Vec<String> {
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

    let state = expanded.split_whitespace().fold(
        AnsiWrapState {
            lines: Vec::new(),
            current: String::new(),
            current_width: 0,
            has_word: false,
            active_sgr: None,
        },
        |mut state, word| {
            let word_width = visible_width_ansi(word);
            if word_width > max_width {
                if state.has_word {
                    if state.active_sgr.is_some() {
                        state.current.push_str("\x1b[0m");
                    }
                    state.lines.push(std::mem::take(&mut state.current));
                    state.current_width = 0;
                    state.has_word = false;
                }
                let (mut chunks, next_sgr) =
                    break_long_ansi_word(word, max_width, state.active_sgr);
                state.active_sgr = next_sgr;
                if let Some(last) = chunks.pop() {
                    state.lines.extend(chunks);
                    state.current_width = visible_width_ansi(&last);
                    state.current = last;
                    state.has_word = true;
                }
                return state;
            }

            if !state.has_word {
                if let Some(ref sgr) = state.active_sgr {
                    state.current.push_str(sgr);
                }
                state.current.push_str(word);
                state.current_width = word_width;
                state.has_word = true;
                state.active_sgr = next_sgr_state(word, state.active_sgr);
            } else if state.current_width + 1 + word_width <= max_width {
                state.current.push(' ');
                state.current.push_str(word);
                state.current_width += 1 + word_width;
                state.active_sgr = next_sgr_state(word, state.active_sgr);
            } else {
                if state.active_sgr.is_some() {
                    state.current.push_str("\x1b[0m");
                }
                state.lines.push(std::mem::take(&mut state.current));
                if let Some(ref sgr) = state.active_sgr {
                    state.current.push_str(sgr);
                }
                state.current.push_str(word);
                state.current_width = word_width;
                state.active_sgr = next_sgr_state(word, state.active_sgr);
            }
            state
        },
    );

    let trailing = (state.has_word || state.lines.is_empty()).then(|| {
        if state.active_sgr.is_some() {
            format!("{}\x1b[0m", state.current)
        } else {
            state.current
        }
    });
    state.lines.into_iter().chain(trailing).collect()
}
