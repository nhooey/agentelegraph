//! Shared streaming and slice-based ANSI escape sequence stripper backed by
//! [`anstyle_parse::Parser`].
//!
//! Strips VT100/ANSI escape sequences — CSI (`\x1b[...`), OSC (`\x1b]...\x07`
//! and `\x1b]...\x1b\\`), DCS (`\x1bP...\x1b\\`), APC (`\x1b_...\x1b\\`),
//! PM (`\x1b^...\x1b\\`), SOS (`\x1bX...\x1b\\`), charset designation
//! (`\x1b(`, `\x1b)`, `\x1b*`, `\x1b+`), and two-byte escapes — while
//! forwarding printable UTF-8 text and control bytes across arbitrary PTY read
//! chunk boundaries.

use anstyle_parse::{Parser, Perform};

struct ByteSink<F> {
    emit: F,
}

impl<F: FnMut(&[u8])> Perform for ByteSink<F> {
    fn print(&mut self, c: char) {
        let mut buf = [0u8; 4];
        (self.emit)(c.encode_utf8(&mut buf).as_bytes());
    }

    fn execute(&mut self, byte: u8) {
        (self.emit)(&[byte]);
    }
}

/// Incremental ANSI escape sequence stripper safe across arbitrary PTY read
/// and multi-byte UTF-8 chunk boundaries.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AnsiStripper {
    parser: Parser,
}

impl AnsiStripper {
    /// Creates a new stripper in the initial ground state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds raw bytes into the parser and invokes `on_bytes` for each slice
    /// of stripped output (printable UTF-8 text and control bytes).
    pub fn feed<F>(&mut self, input: &[u8], on_bytes: F)
    where
        F: FnMut(&[u8]),
    {
        let mut sink = ByteSink { emit: on_bytes };
        for &byte in input {
            self.parser.advance(&mut sink, byte);
        }
    }

    /// Feeds raw bytes into the parser and appends stripped output bytes to `out`.
    pub fn strip_into(&mut self, input: &[u8], out: &mut Vec<u8>) {
        self.feed(input, |bytes| out.extend_from_slice(bytes));
    }
}

/// Strips ANSI escape sequences from a raw byte slice.
#[must_use]
pub fn strip_ansi_bytes(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    AnsiStripper::new().strip_into(input, &mut out);
    out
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
            "\x1b[1;33m⚠️ warning\x1b[0m\tcol\r\n",
        );
        let mut stripper = AnsiStripper::new();
        let mut streamed = Vec::new();
        for byte in raw.as_bytes() {
            stripper.strip_into(std::slice::from_ref(byte), &mut streamed);
        }
        assert_eq!(streamed, strip_ansi_bytes(raw.as_bytes()));
        assert_eq!(
            String::from_utf8(streamed).ok().as_deref(),
            Some("中文 link ⚠️ warning\tcol\r\n")
        );
    }

    #[test]
    fn streaming_stripper_preserves_multibyte_utf8_across_arbitrary_chunk_sizes() {
        let raw = "\x1b[1m🚀日本語\x1b[0m\tcafe\u{0301}\x1b7\x1b8\r\n";
        let expected = "🚀日本語\tcafe\u{0301}\r\n";
        assert_eq!(strip_ansi(raw), expected);

        for chunk_size in [1usize, 2, 3, 5] {
            let mut stripper = AnsiStripper::new();
            let mut streamed = Vec::new();
            for chunk in raw.as_bytes().chunks(chunk_size) {
                stripper.strip_into(chunk, &mut streamed);
            }
            assert_eq!(
                String::from_utf8(streamed).ok().as_deref(),
                Some(expected),
                "chunk_size={chunk_size}"
            );
        }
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
        let mut streamed = Vec::new();
        for byte in raw.as_bytes() {
            stripper.strip_into(std::slice::from_ref(byte), &mut streamed);
        }
        assert_eq!(streamed, b"beforeafter");
    }
}
