//! Shared streaming and slice-based ANSI escape sequence stripper.
//!
//! Strips CSI (`\x1b[...`), OSC (`\x1b]...\x07` and `\x1b]...\x1b\\`),
//! ST-terminated control strings (DCS `\x1bP`, APC `\x1b_`, PM `\x1b^`,
//! SOS `\x1bX` ending in `\x1b\\`), charset designation (`\x1b(`, `\x1b)`,
//! `\x1b*`, `\x1b+`), and two-byte escape sequences without allocating or
//! assuming chunk alignment.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnsiState {
    Normal,
    Escape,
    Csi,
    Osc,
    OscEscape,
    StringSeq,
    StringEscape,
    Charset,
}

/// Incremental, byte-by-byte ANSI escape sequence stripper safe across
/// arbitrary PTY read chunk boundaries.
#[derive(Debug, Clone, Copy)]
pub struct AnsiStripper {
    state: AnsiState,
}

impl Default for AnsiStripper {
    fn default() -> Self {
        Self::new()
    }
}

impl AnsiStripper {
    /// Creates a new stripper in the initial plain-text state.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: AnsiState::Normal,
        }
    }

    /// Feeds a single raw byte and returns `Some(byte)` when it belongs to
    /// visible output, or `None` when it is part of an ANSI escape sequence.
    pub fn step(&mut self, byte: u8) -> Option<u8> {
        match self.state {
            AnsiState::Normal => {
                if byte == 0x1b {
                    self.state = AnsiState::Escape;
                    None
                } else {
                    Some(byte)
                }
            }
            AnsiState::Escape => {
                self.state = match byte {
                    b'[' => AnsiState::Csi,
                    b']' => AnsiState::Osc,
                    b'P' | b'_' | b'^' | b'X' => AnsiState::StringSeq,
                    b'(' | b')' | b'*' | b'+' => AnsiState::Charset,
                    _ => AnsiState::Normal,
                };
                None
            }
            AnsiState::Csi => {
                match byte {
                    0x20..=0x3f => {}
                    0x40..=0x7e => self.state = AnsiState::Normal,
                    0x1b => self.state = AnsiState::Escape,
                    _ => self.state = AnsiState::Normal,
                }
                None
            }
            AnsiState::Osc => {
                match byte {
                    0x07 => self.state = AnsiState::Normal,
                    0x1b => self.state = AnsiState::OscEscape,
                    _ => {}
                }
                None
            }
            AnsiState::OscEscape => {
                match byte {
                    b'\\' => self.state = AnsiState::Normal,
                    0x1b => self.state = AnsiState::OscEscape,
                    _ => self.state = AnsiState::Osc,
                }
                None
            }
            AnsiState::StringSeq => {
                if byte == 0x1b {
                    self.state = AnsiState::StringEscape;
                }
                None
            }
            AnsiState::StringEscape => {
                match byte {
                    b'\\' => self.state = AnsiState::Normal,
                    0x1b => self.state = AnsiState::StringEscape,
                    _ => self.state = AnsiState::StringSeq,
                }
                None
            }
            AnsiState::Charset => {
                self.state = AnsiState::Normal;
                None
            }
        }
    }
}

/// Strips ANSI escape sequences from a raw byte slice.
#[must_use]
pub fn strip_ansi_bytes(input: &[u8]) -> Vec<u8> {
    let mut stripper = AnsiStripper::new();
    input
        .iter()
        .filter_map(|&byte| stripper.step(byte))
        .collect()
}

/// Strips ANSI escape sequences from a UTF-8 string slice.
#[must_use]
pub fn strip_ansi(input: &str) -> String {
    if !input.contains('\x1b') {
        return input.to_owned();
    }
    let stripped = strip_ansi_bytes(input.as_bytes());
    String::from_utf8(stripped)
        .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_ansi_preserves_plain_and_unicode_text() {
        let text = "Hello 中文 cafe\u{0301} ✅ ⚠️ ⏳ ✨";
        assert_eq!(strip_ansi(text), text);
    }

    #[test]
    fn strip_ansi_removes_csi_osc_and_charset_sequences() {
        let raw = concat!(
            "\x1b[2K\x1b[38;5;245mResume ",
            "\x1b(B\x1b[1mwith -c\x1b[22m ",
            "\x1b]0;🚀 window title\x07(or ",
            "\x1b]2;another title\x1b\\below):\x1b[0m",
        );
        assert_eq!(strip_ansi(raw), "Resume with -c (or below):");
    }

    #[test]
    fn streaming_stripper_matches_slice_stripper_byte_for_byte() {
        let raw = concat!(
            "\x1b[36m中文\x1b[0m ",
            "\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\ ",
            "\x1b[1;33m⚠️ warning\x1b[0m\r\n",
        );
        let mut stripper = AnsiStripper::new();
        let streamed: Vec<u8> = raw
            .as_bytes()
            .iter()
            .filter_map(|&b| stripper.step(b))
            .collect();
        assert_eq!(streamed, strip_ansi_bytes(raw.as_bytes()));
        assert_eq!(
            String::from_utf8(streamed).ok().as_deref(),
            Some("中文 link ⚠️ warning\r\n")
        );
    }

    #[test]
    fn strip_ansi_removes_dcs_apc_pm_and_sos_control_strings() {
        let raw = concat!(
            "\x1bP>|rex 1.0.1\x1b\\",
            "before",
            "\x1b_Gi=1;OK\x1b\\",
            "\x1b^private\x1b\\",
            "\x1bXstart-of-string\x1b\\",
            "after",
        );
        assert_eq!(strip_ansi(raw), "beforeafter");

        let mut stripper = AnsiStripper::new();
        let streamed: Vec<u8> = raw
            .as_bytes()
            .iter()
            .filter_map(|&b| stripper.step(b))
            .collect();
        assert_eq!(streamed, b"beforeafter");
    }
}
