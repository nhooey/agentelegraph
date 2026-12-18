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
pub(crate) mod tests {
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

    /// Partitions `input` into contiguous slices according to `sizes` (preserving
    /// zero-length chunks) and appends any unconsumed tail as a final chunk.
    pub(crate) fn split_chunks<'a>(input: &'a [u8], sizes: &[usize]) -> Vec<&'a [u8]> {
        let mut chunks = Vec::with_capacity(sizes.len() + 1);
        let mut rest = input;
        for &size in sizes {
            let take = size.min(rest.len());
            let (head, tail) = rest.split_at(take);
            chunks.push(head);
            rest = tail;
        }
        if !rest.is_empty() {
            chunks.push(rest);
        }
        chunks
    }

    /// Generates well-formed VT100/ANSI escape sequences (CSI/SGR, OSC with BEL/ST,
    /// DCS/APC/PM/SOS control strings, charset designations, and two-byte escapes).
    pub(crate) fn arb_well_formed_ansi_escape() -> impl proptest::strategy::Strategy<Value = Vec<u8>>
    {
        use proptest::prelude::*;

        let csi = (
            prop::collection::vec(0x30_u8..=0x3f_u8, 0..=12),
            prop::collection::vec(0x20_u8..=0x2f_u8, 0..=2),
            0x40_u8..=0x7e_u8,
        )
            .prop_map(|(params, inter, final_byte)| {
                let mut seq = Vec::with_capacity(2 + params.len() + inter.len() + 1);
                seq.extend_from_slice(b"\x1b[");
                seq.extend_from_slice(&params);
                seq.extend_from_slice(&inter);
                seq.push(final_byte);
                seq
            });

        let osc_payload = prop::collection::vec(
            prop_oneof![
                Just(b"0;title".to_vec()),
                Just("2;🚀 window".as_bytes().to_vec()),
                Just(b"8;;https://example.com".to_vec()),
                Just(b"8;;".to_vec()),
                (0x20_u8..=0x7e_u8).prop_map(|b| vec![b]),
            ],
            0..=4,
        );
        let osc = (osc_payload, any::<bool>()).prop_map(|(parts, use_st)| {
            let mut seq = b"\x1b]".to_vec();
            for part in parts {
                seq.extend_from_slice(&part);
            }
            if use_st {
                seq.extend_from_slice(b"\x1b\\");
            } else {
                seq.push(0x07);
            }
            seq
        });

        let control_string = (
            prop::sample::select(&b"P_^X"[..]),
            prop::collection::vec(0x20_u8..=0x7e_u8, 0..=16),
        )
            .prop_map(|(intro, payload)| {
                let mut seq = Vec::with_capacity(4 + payload.len());
                seq.push(0x1b);
                seq.push(intro);
                seq.extend_from_slice(&payload);
                seq.extend_from_slice(b"\x1b\\");
                seq
            });

        const CHARSET_OR_TWO_BYTE: &[&[u8]] = &[
            b"\x1b(B", b"\x1b)0", b"\x1b*A", b"\x1b+B", b"\x1b7", b"\x1b8", b"\x1b=", b"\x1b>",
        ];
        let charset_or_two_byte =
            prop::sample::select(CHARSET_OR_TWO_BYTE).prop_map(<[u8]>::to_vec);

        prop_oneof![
            5 => csi,
            3 => osc,
            2 => control_string,
            2 => charset_or_two_byte,
        ]
    }

    #[allow(clippy::panic)]
    mod proptests {
        use proptest::prelude::*;

        use super::*;

        fn arb_structured_ansi_segment() -> impl Strategy<Value = Vec<u8>> {
            let plain_ascii = "[a-zA-Z0-9 _.:/\\-]{1,12}".prop_map(String::into_bytes);
            let multibyte_utf8 = prop_oneof![
                Just("中文".as_bytes().to_vec()),
                Just("日本語".as_bytes().to_vec()),
                Just("cafe\u{0301}".as_bytes().to_vec()),
                Just("🚀⚠️⏳✅".as_bytes().to_vec()),
                any::<char>().prop_map(|c| {
                    let mut buf = [0_u8; 4];
                    c.encode_utf8(&mut buf).as_bytes().to_vec()
                }),
            ];
            let control_bytes = prop::sample::select(&[b'\r', b'\n', b'\t', 0x07_u8, 0x08_u8][..])
                .prop_map(|b| vec![b]);
            let malformed_escape = prop_oneof![
                Just(b"\x1b".to_vec()),
                Just(b"\x1b[".to_vec()),
                Just(b"\x1b[38;5;".to_vec()),
                Just(b"\x1b]0;unterminated".to_vec()),
                Just(b"\x1bPtruncated".to_vec()),
                Just(b"\x1b[\x1b[0m".to_vec()),
                prop::collection::vec(0x80_u8..=0xff_u8, 1..=4),
            ];

            prop_oneof![
                4 => plain_ascii,
                4 => multibyte_utf8,
                5 => arb_well_formed_ansi_escape(),
                2 => control_bytes,
                2 => malformed_escape,
            ]
        }

        fn arb_structured_ansi_stream() -> impl Strategy<Value = Vec<u8>> {
            prop::collection::vec(arb_structured_ansi_segment(), 0..=24)
                .prop_map(|segments| segments.concat())
        }

        fn arb_chunk_sizes() -> impl Strategy<Value = Vec<usize>> {
            prop::collection::vec(0_usize..=16, 0..=64)
        }

        proptest! {
            #![proptest_config(ProptestConfig {
                cases: 256,
                ..ProptestConfig::default()
            })]

            #[test]
            fn chunked_ansi_stripper_matches_single_shot_on_structured_streams(
                stream in arb_structured_ansi_stream(),
                chunk_sizes in arb_chunk_sizes(),
            ) {
                let single_shot = strip_ansi_bytes(&stream);

                let mut chunked_stripper = AnsiStripper::new();
                let mut chunked_out = Vec::new();
                for chunk in split_chunks(&stream, &chunk_sizes) {
                    chunked_stripper.strip_into(chunk, &mut chunked_out);
                }
                prop_assert_eq!(&chunked_out, &single_shot);

                let mut byte_stripper = AnsiStripper::new();
                let mut byte_out = Vec::new();
                for byte in &stream {
                    byte_stripper.strip_into(std::slice::from_ref(byte), &mut byte_out);
                }
                prop_assert_eq!(&byte_out, &single_shot);
            }

            #[test]
            fn chunked_ansi_stripper_matches_single_shot_on_arbitrary_bytes(
                stream in prop::collection::vec(any::<u8>(), 0..=256),
                chunk_sizes in arb_chunk_sizes(),
            ) {
                let single_shot = strip_ansi_bytes(&stream);

                let mut chunked_stripper = AnsiStripper::new();
                let mut chunked_out = Vec::new();
                for chunk in split_chunks(&stream, &chunk_sizes) {
                    chunked_stripper.strip_into(chunk, &mut chunked_out);
                }
                prop_assert_eq!(chunked_out, single_shot);
            }

            #[test]
            fn strip_ansi_is_idempotent_on_utf8_streams_with_escapes(
                parts in prop::collection::vec(
                    prop_oneof![
                        "[^\\x1b]{0,16}",
                        arb_well_formed_ansi_escape()
                            .prop_map(|bytes| String::from_utf8_lossy(&bytes).into_owned()),
                    ],
                    0..=16,
                ),
            ) {
                let raw = parts.concat();
                let once = strip_ansi(&raw);
                let twice = strip_ansi(&once);
                prop_assert_eq!(&twice, &once);
                prop_assert!(!once.contains('\x1b'));
            }
        }
    }
}
