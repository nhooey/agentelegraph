//! Chunk-boundary-safe, ANSI-tolerant PTY output watchers for Antigravity CLI (`agy`).

pub use crate::launch::stream_matcher::{AnyNeedle, SingleNeedle, StreamMatcher, StreamPredicate};
use crate::util::ansi::AnsiStripper;

/// Exact first line printed by `agy` immediately on `/exit` or `Ctrl+D Ctrl+D`
/// before it blocks waiting on in-flight background MCP tool calls.
pub const AGY_EXIT_BANNER: &str = "Resume with -c (or command below):";

/// Exact command prefix on the second line of `agy`'s exit footer carrying the
/// conversation ID (`agy --conversation=<conversation_id>`).
pub const AGY_CONVERSATION_CMD_PREFIX: &str = "agy --conversation=";

/// Substrings emitted by `agy`'s Ink TUI once its interactive input prompt is mounted
/// and ready to receive keystrokes.
pub const AGY_PROMPT_READY_MARKERS: &[&str] = &["? for shortcuts", "Auto mode:", "Type a message"];

/// Maximum ANSI-stripped line length retained while scanning for the two-line exit footer.
const MAX_EXIT_LINE_LEN: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
enum BannerState {
    Watching { saw_banner_line: bool },
    Triggered { conversation_id: String },
}

/// Incremental, single-shot line-oriented PTY matcher that detects `agy`'s real
/// two-line exit footer across arbitrary read chunk boundaries while ignoring
/// interleaved ANSI CSI/OSC/charset escape sequences:
///
/// 1. A standalone line matching [`AGY_EXIT_BANNER`] after ANSI stripping and CR/LF trimming.
/// 2. Immediately followed by a standalone line `agy --conversation=<conversation_id>`.
#[derive(Debug, Clone)]
pub struct ExitBannerWatcher {
    ansi: AnsiStripper,
    scanner: BannerLineScanner,
}

#[derive(Debug, Clone)]
struct BannerLineScanner {
    banner_line: &'static str,
    command_prefix: &'static str,
    line_buf: Vec<u8>,
    line_overflowed: bool,
    pending_cr: bool,
    state: BannerState,
}

impl Default for ExitBannerWatcher {
    fn default() -> Self {
        Self::new(AGY_EXIT_BANNER)
    }
}

impl ExitBannerWatcher {
    /// Creates a new watcher matching a standalone `banner_line` immediately followed
    /// by a standalone `agy --conversation=<conversation_id>` line.
    #[must_use]
    pub fn new(banner_line: &'static str) -> Self {
        Self {
            ansi: AnsiStripper::default(),
            scanner: BannerLineScanner {
                banner_line,
                command_prefix: AGY_CONVERSATION_CMD_PREFIX,
                line_buf: Vec::with_capacity(128),
                line_overflowed: false,
                pending_cr: false,
                state: BannerState::Watching {
                    saw_banner_line: false,
                },
            },
        }
    }

    /// Returns `true` if the two-line exit footer has already been observed.
    #[must_use]
    pub const fn is_triggered(&self) -> bool {
        self.scanner.is_triggered()
    }

    /// Returns the extracted `conversation_id` once the exit footer has matched.
    #[must_use]
    pub fn conversation_id(&self) -> Option<&str> {
        self.scanner.conversation_id()
    }

    /// Feeds the next raw PTY output chunk into the watcher.
    ///
    /// Returns `Some(conversation_id)` on the exact chunk where the two-line footer
    /// is first completed, and `None` on all other chunks (single-shot).
    pub fn feed(&mut self, chunk: &[u8]) -> Option<String> {
        if !self.scanner.can_match() {
            return None;
        }

        let mut matched = None;
        self.ansi.feed(chunk, |plain_bytes| {
            if matched.is_none() {
                matched = self.scanner.feed_plain_bytes(plain_bytes);
            }
        });
        matched
    }

    #[cfg(test)]
    pub(crate) fn line_buf_len(&self) -> usize {
        self.scanner.line_buf.len()
    }
}

impl BannerLineScanner {
    const fn is_triggered(&self) -> bool {
        matches!(self.state, BannerState::Triggered { .. })
    }

    const fn can_match(&self) -> bool {
        !self.banner_line.is_empty() && !self.command_prefix.is_empty() && !self.is_triggered()
    }

    fn conversation_id(&self) -> Option<&str> {
        match &self.state {
            BannerState::Watching { .. } => None,
            BannerState::Triggered { conversation_id } => Some(conversation_id.as_str()),
        }
    }

    fn feed_plain_bytes(&mut self, bytes: &[u8]) -> Option<String> {
        for &byte in bytes {
            match byte {
                b'\n' => {
                    if let Some(conversation_id) = self.process_completed_line() {
                        return Some(conversation_id);
                    }
                }
                b'\r' => {
                    self.pending_cr = true;
                }
                other => {
                    if self.pending_cr {
                        self.line_buf.clear();
                        self.line_overflowed = false;
                        self.pending_cr = false;
                    }
                    if !self.line_overflowed {
                        if self.line_buf.len() < MAX_EXIT_LINE_LEN {
                            self.line_buf.push(other);
                        } else {
                            self.line_overflowed = true;
                        }
                    }
                }
            }
        }
        None
    }

    fn process_completed_line(&mut self) -> Option<String> {
        let overflowed = self.line_overflowed;
        self.line_overflowed = false;
        self.pending_cr = false;

        if overflowed {
            self.line_buf.clear();
            if let BannerState::Watching { saw_banner_line } = &mut self.state {
                *saw_banner_line = false;
            }
            return None;
        }

        let trimmed_line = std::str::from_utf8(&self.line_buf).ok().map(str::trim);
        let matched = match (&mut self.state, trimmed_line) {
            (BannerState::Triggered { .. }, _) => None,
            (BannerState::Watching { saw_banner_line }, Some(trimmed)) => {
                if *saw_banner_line {
                    if let Some(conv_id) = trimmed
                        .strip_prefix(self.command_prefix)
                        .filter(|id| !id.is_empty() && !id.chars().any(char::is_whitespace))
                    {
                        let conversation_id = conv_id.to_owned();
                        self.state = BannerState::Triggered {
                            conversation_id: conversation_id.clone(),
                        };
                        Some(conversation_id)
                    } else {
                        *saw_banner_line = trimmed == self.banner_line;
                        None
                    }
                } else {
                    if trimmed == self.banner_line {
                        *saw_banner_line = true;
                    }
                    None
                }
            }
            (BannerState::Watching { saw_banner_line }, None) => {
                *saw_banner_line = false;
                None
            }
        };

        self.line_buf.clear();
        matched
    }
}

/// Incremental, single-shot byte-stream matcher that detects when `agy`'s Ink TUI
/// interactive prompt has mounted (any marker in [`AGY_PROMPT_READY_MARKERS`]),
/// across arbitrary PTY read chunk boundaries while ignoring ANSI escape sequences.
#[derive(Debug, Clone)]
pub struct PromptReadyWatcher(StreamMatcher<AnyNeedle>);

impl Default for PromptReadyWatcher {
    fn default() -> Self {
        Self::new(AGY_PROMPT_READY_MARKERS)
    }
}

impl PromptReadyWatcher {
    /// Creates a new watcher that triggers when any non-empty marker in `needles` appears.
    #[must_use]
    pub fn new(needles: &'static [&'static str]) -> Self {
        Self(StreamMatcher::new(AnyNeedle::new(needles)))
    }

    /// Returns `true` if any prompt-readiness marker has already been observed.
    #[must_use]
    pub const fn is_triggered(&self) -> bool {
        self.0.is_triggered()
    }

    /// Feeds the next raw PTY output chunk into the watcher.
    ///
    /// Returns `true` on the exact chunk where a readiness marker is first completed,
    /// and `false` on all subsequent chunks (single-shot).
    pub fn feed(&mut self, chunk: &[u8]) -> bool {
        self.0.feed(chunk)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_two_line_footer_extracts_conversation_id_and_fires_only_once() {
        let mut watcher = ExitBannerWatcher::default();
        assert!(!watcher.is_triggered());
        assert_eq!(watcher.conversation_id(), None);
        assert_eq!(watcher.feed(b"some normal output\r\n"), None);
        assert_eq!(
            watcher
                .feed(b"\r\nResume with -c (or command below):\r\nagy --conversation=abc-123\r\n"),
            Some("abc-123".to_owned())
        );
        assert!(watcher.is_triggered());
        assert_eq!(watcher.conversation_id(), Some("abc-123"));
        // Single-shot: repeating the footer must not fire again.
        assert_eq!(
            watcher.feed(b"Resume with -c (or command below):\r\nagy --conversation=def-456\r\n"),
            None
        );
        assert_eq!(watcher.conversation_id(), Some("abc-123"));
    }

    #[test]
    fn ignores_inline_prose_and_malformed_second_lines_without_consuming_latch() {
        let mut watcher = ExitBannerWatcher::default();

        // Inline prose quoting the banner string (e.g. assistant reply, git diff, read_file).
        let false_positives: &[&[u8]] = &[
            b"prefix text Resume with -c (or command below): suffix\r\n",
            b"agy --conversation=inline-ignored\r\n",
            b"+pub const AGY_EXIT_BANNER: &str = \"Resume with -c (or command below):\";\r\n",
            b"agy --conversation=diff-ignored\r\n",
            b"> Resume with -c (or command below):\r\n",
            b"agy --conversation=quote-ignored\r\n",
            // Standalone line 1 followed by non-matching line 2 resets the state.
            b"Resume with -c (or command below):\r\n",
            b"some unrelated output in between\r\n",
            b"agy --conversation=separated-ignored\r\n",
            // Blank line between line 1 and line 2 also does not match.
            b"Resume with -c (or command below):\r\n\r\n",
            b"agy --conversation=blank-line-ignored\r\n",
            // Line 2 with trailing prose or empty conversation ID does not match.
            b"Resume with -c (or command below):\r\n",
            b"agy --conversation=abc extra words\r\n",
            b"Resume with -c (or command below):\r\n",
            b"agy --conversation=\r\n",
        ];
        for chunk in false_positives {
            assert_eq!(
                watcher.feed(chunk),
                None,
                "unexpected trigger on false-positive chunk: {:?}",
                String::from_utf8_lossy(chunk)
            );
            assert!(!watcher.is_triggered());
        }

        // Real two-line footer later in the session still triggers cleanly.
        assert_eq!(
            watcher.feed(b"Resume with -c (or command below):\r\nagy --conversation=real-789\r\n"),
            Some("real-789".to_owned())
        );
        assert!(watcher.is_triggered());
    }

    #[test]
    fn matches_two_line_footer_split_one_byte_at_a_time() {
        let mut watcher = ExitBannerWatcher::default();
        let stream =
            b"normal output\r\nResume with -c (or command below):\r\nagy --conversation=uuid-1234-5678\r\n";
        let mut matches = Vec::new();
        for byte in stream {
            if let Some(conv_id) = watcher.feed(std::slice::from_ref(byte)) {
                matches.push(conv_id);
            }
        }
        assert_eq!(matches, vec!["uuid-1234-5678".to_owned()]);
        assert!(watcher.is_triggered());
    }

    #[test]
    fn matches_two_line_footer_with_interleaved_and_split_ansi_csi_and_osc_sequences() {
        let mut watcher = ExitBannerWatcher::default();
        // Simulate Ink rewriting a spinner line with `\r\x1b[2K`, then emitting the
        // two-line footer with interleaved CSI color/erase codes and OSC sequences.
        let chunks: &[&[u8]] = &[
            b"spinner...\r\x1b[2K\x1b[38;5;",
            b"245mResume ",
            b"\x1b[1mwith -c\x1b",
            b"[22m (or ",
            b"\x1b]0;window title\x07command ",
            b"\x1b]2;another\x1b",
            b"\\below):\x1b[0m\r",
            b"\n\x1b[2K\x1b[36magy --conver",
            b"sation=ansi-conv-",
            b"42\x1b[0m\r\n",
        ];
        let mut triggered = None;
        for (idx, chunk) in chunks.iter().enumerate() {
            if let Some(conv_id) = watcher.feed(chunk) {
                triggered = Some((idx, conv_id));
            }
        }
        assert_eq!(
            triggered,
            Some((chunks.len() - 1, "ansi-conv-42".to_owned()))
        );
        assert!(watcher.is_triggered());
    }

    #[test]
    fn matches_consecutive_banner_lines_followed_by_conversation_command() {
        let mut watcher = ExitBannerWatcher::default();
        assert_eq!(watcher.feed(b"Resume with -c (or command below):\n"), None);
        assert_eq!(watcher.feed(b"Resume with -c (or command below):\n"), None);
        assert_eq!(
            watcher.feed(b"agy --conversation=conv-after-repeat\n"),
            Some("conv-after-repeat".to_owned())
        );
    }

    #[test]
    fn ignores_near_misses_and_bounds_line_buffer_memory() {
        let mut watcher = ExitBannerWatcher::default();
        for _ in 0..100 {
            assert_eq!(
                watcher.feed(b"Resume with -c (or something else)\r\n"),
                None
            );
        }
        // Feed a very long line without newline to verify O(1) memory bound.
        let huge = vec![b'x'; 4096];
        assert_eq!(watcher.feed(&huge), None);
        assert!(!watcher.is_triggered());
        assert!(watcher.line_buf_len() <= MAX_EXIT_LINE_LEN);

        // Newline resets overflow state cleanly.
        assert_eq!(watcher.feed(b"\n"), None);
        assert_eq!(watcher.line_buf_len(), 0);
    }

    #[test]
    fn prompt_ready_watcher_matches_each_default_marker_and_is_single_shot() {
        for marker in AGY_PROMPT_READY_MARKERS {
            let mut watcher = PromptReadyWatcher::default();
            assert!(!watcher.is_triggered());
            assert!(!watcher.feed(b"Loading Antigravity CLI...\r\n"));
            assert!(watcher.feed(format!("status bar | {marker} | v1\r\n").as_bytes()));
            assert!(watcher.is_triggered());
            // Single-shot: subsequent markers must not re-trigger.
            assert!(!watcher.feed(b"? for shortcuts Auto mode: Type a message\r\n"));
        }
    }

    #[test]
    fn prompt_ready_watcher_handles_split_chunks_and_interleaved_ansi() {
        let mut watcher = PromptReadyWatcher::default();
        let chunks: &[&[u8]] = &[
            b"\x1b[2J\x1b[H\x1b[38;5;",
            b"242m? for ",
            b"\x1b]0;agy\x07short",
            b"\x1b[1mcuts\x1b[0m\r\n",
        ];
        let mut triggered_at = None;
        for (idx, chunk) in chunks.iter().enumerate() {
            if watcher.feed(chunk) {
                triggered_at = Some(idx);
            }
        }
        assert_eq!(triggered_at, Some(chunks.len() - 1));
        assert!(watcher.is_triggered());
    }

    #[test]
    fn prompt_ready_watcher_handles_one_byte_at_a_time_and_bounds_tail() {
        let mut watcher = PromptReadyWatcher::default();
        for _ in 0..50 {
            assert!(!watcher.feed(b"Connecting to MCP servers...\r\n"));
        }
        assert!(!watcher.is_triggered());
        assert!(watcher.0.tail_len() < watcher.0.max_needle_len());

        let stream = b"\x1b[2mAuto mode: off\x1b[0m";
        let mut triggers = 0usize;
        for byte in stream {
            if watcher.feed(std::slice::from_ref(byte)) {
                triggers += 1;
            }
        }
        assert_eq!(triggers, 1);
        assert!(watcher.is_triggered());
        assert_eq!(watcher.0.tail_len(), 0);
    }

    #[test]
    fn watchers_ignore_empty_needles() {
        let mut single = ExitBannerWatcher::new("");
        assert_eq!(single.feed(b"\n\nagy --conversation=abc\n"), None);
        assert!(!single.is_triggered());

        let mut multi = PromptReadyWatcher::new(&[]);
        assert!(!multi.feed(b"anything"));
        assert!(!multi.is_triggered());
    }

    #[test]
    fn matches_two_line_footer_after_split_multibyte_utf8_output() {
        let mut watcher = ExitBannerWatcher::default();
        let stream = concat!(
            "\x1b[33m⏳ 保存中…\x1b[0m\r\n",
            "\x1b[2KResume with -c (or command below):\r\n",
            "\x1b[36magy --conversation=utf8-conv-99\x1b[0m\r\n",
        );
        let mut matches = Vec::new();
        for chunk in stream.as_bytes().chunks(2) {
            if let Some(conv_id) = watcher.feed(chunk) {
                matches.push(conv_id);
            }
        }
        assert_eq!(matches, vec!["utf8-conv-99".to_owned()]);
        assert!(watcher.is_triggered());
    }

    #[allow(clippy::panic)]
    mod proptests {
        use proptest::prelude::*;

        use super::*;
        use crate::util::ansi::tests::{arb_well_formed_ansi_escape, split_chunks};

        fn arb_uuid() -> impl Strategy<Value = String> {
            "[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}"
        }

        fn arb_line_ending() -> impl Strategy<Value = &'static [u8]> {
            prop_oneof![Just(&b"\n"[..]), Just(&b"\r\n"[..])]
        }

        /// Interleaves `escapes` at deterministic positions across `text` bytes so
        /// ANSI sequences land mid-word, mid-prefix, and mid-UUID.
        fn interleave_ansi(text: &str, escapes: &[Vec<u8>], positions: &[usize]) -> Vec<u8> {
            let bytes = text.as_bytes();
            let mut insertions: Vec<(usize, &[u8])> = escapes
                .iter()
                .zip(positions.iter())
                .map(|(esc, &pos)| (pos % (bytes.len() + 1), esc.as_slice()))
                .collect();
            insertions.sort_by_key(|&(idx, _)| idx);

            let mut out =
                Vec::with_capacity(bytes.len() + escapes.iter().map(Vec::len).sum::<usize>());
            let mut cursor = 0_usize;
            for (idx, esc) in insertions {
                if idx > cursor {
                    out.extend_from_slice(&bytes[cursor..idx]);
                    cursor = idx;
                }
                out.extend_from_slice(esc);
            }
            out.extend_from_slice(&bytes[cursor..]);
            out
        }

        fn arb_noise_block() -> impl Strategy<Value = Vec<u8>> {
            prop_oneof![
                Just(b"normal output line\r\n".to_vec()),
                Just("\x1b[33m⏳ 保存中…\x1b[0m\r\n".as_bytes().to_vec()),
                Just(b"spinner...\r\x1b[2Kdone\r\n".to_vec()),
                Just(b"prefix Resume with -c (or command below): suffix\r\n".to_vec()),
                Just(b"Resume with -c (or command below):\r\nnot a conversation line\r\n".to_vec()),
                Just(
                    b"Resume with -c (or command below):\r\n\r\nagy --conversation=blank-gap\r\n"
                        .to_vec()
                ),
                Just(b"agy --conversation=standalone-ignored\r\n".to_vec()),
                Just(
                    b"Resume with -c (or command below):\r\nagy --conversation=trailing words\r\n"
                        .to_vec()
                ),
                Just(b"Resume with -c (or command below):\r\nagy --conversation=\r\n".to_vec()),
                // Overlong line exceeding MAX_EXIT_LINE_LEN followed by newline.
                Just({
                    let mut line = vec![b'x'; MAX_EXIT_LINE_LEN + 64];
                    line.extend_from_slice(b"\r\n");
                    line
                }),
                // Arbitrary UTF-8 line that does not start with the banner or command prefix.
                "[a-zA-Z0-9 _|:]{0,32}".prop_map(|s| format!("log: {s}\n").into_bytes()),
            ]
        }

        fn arb_banner_stream() -> impl Strategy<Value = (Vec<u8>, String)> {
            (
                prop::collection::vec(arb_noise_block(), 0..=4),
                any::<bool>(),
                prop::collection::vec(arb_well_formed_ansi_escape(), 0..=6),
                prop::collection::vec(0_usize..128, 6),
                arb_line_ending(),
                arb_uuid(),
                prop::collection::vec(arb_well_formed_ansi_escape(), 0..=6),
                prop::collection::vec(0_usize..128, 6),
                arb_line_ending(),
                any::<bool>(),
                prop::collection::vec(arb_noise_block(), 0..=3),
            )
                .prop_map(
                    |(
                        prefix_noise,
                        include_cr_rewrite,
                        line1_escapes,
                        line1_positions,
                        eol1,
                        expected_uuid,
                        line2_escapes,
                        line2_positions,
                        eol2,
                        include_second_banner,
                        suffix_noise,
                    )| {
                        let mut stream = Vec::new();
                        for block in prefix_noise {
                            stream.extend_from_slice(&block);
                        }
                        if include_cr_rewrite {
                            stream.extend_from_slice(b"updating spinner...\r\x1b[2K");
                        }
                        stream.extend_from_slice(&interleave_ansi(
                            AGY_EXIT_BANNER,
                            &line1_escapes,
                            &line1_positions,
                        ));
                        stream.extend_from_slice(eol1);

                        let cmd_line = format!("{AGY_CONVERSATION_CMD_PREFIX}{expected_uuid}");
                        stream.extend_from_slice(&interleave_ansi(
                            &cmd_line,
                            &line2_escapes,
                            &line2_positions,
                        ));
                        stream.extend_from_slice(eol2);

                        if include_second_banner {
                            stream.extend_from_slice(
                                b"Resume with -c (or command below):\r\nagy --conversation=00000000-0000-0000-0000-000000000000\r\n",
                            );
                        }
                        for block in suffix_noise {
                            stream.extend_from_slice(&block);
                        }
                        (stream, expected_uuid)
                    },
                )
        }

        fn arb_mixed_stream() -> impl Strategy<Value = Vec<u8>> {
            let segment = prop_oneof![
                3 => arb_noise_block(),
                3 => arb_well_formed_ansi_escape(),
                2 => prop::collection::vec(any::<u8>(), 0..=24),
                1 => Just(b"Resume with -c (or command below):\n".to_vec()),
                1 => arb_uuid().prop_map(|id| format!("{AGY_CONVERSATION_CMD_PREFIX}{id}\r\n").into_bytes()),
                1 => Just(b"\x1b[38;5;".to_vec()),
                1 => Just(b"\r".to_vec()),
                1 => Just(b"\n".to_vec()),
            ];
            prop::collection::vec(segment, 0..=20).prop_map(|parts| parts.concat())
        }

        fn arb_chunk_sizes() -> impl Strategy<Value = Vec<usize>> {
            prop::collection::vec(0_usize..=16, 0..=80)
        }

        fn feed_partitioned(stream: &[u8], sizes: &[usize]) -> (ExitBannerWatcher, Vec<String>) {
            let mut watcher = ExitBannerWatcher::default();
            let mut matches = Vec::new();
            for chunk in split_chunks(stream, sizes) {
                if let Some(conv_id) = watcher.feed(chunk) {
                    matches.push(conv_id);
                }
                assert!(
                    watcher.line_buf_len() <= MAX_EXIT_LINE_LEN,
                    "line buffer exceeded MAX_EXIT_LINE_LEN"
                );
            }
            (watcher, matches)
        }

        proptest! {
            #![proptest_config(ProptestConfig {
                cases: 192,
                ..ProptestConfig::default()
            })]

            #[test]
            fn exit_banner_watcher_detects_expected_uuid_across_arbitrary_chunk_partitions(
                (stream, expected_uuid) in arb_banner_stream(),
                chunk_sizes in arb_chunk_sizes(),
            ) {
                let mut single = ExitBannerWatcher::default();
                let single_match = single.feed(&stream);
                prop_assert_eq!(single_match.as_deref(), Some(expected_uuid.as_str()));
                prop_assert!(single.is_triggered());
                prop_assert_eq!(single.conversation_id(), Some(expected_uuid.as_str()));

                let (chunked, chunked_matches) = feed_partitioned(&stream, &chunk_sizes);
                prop_assert_eq!(chunked_matches, vec![expected_uuid.clone()]);
                prop_assert!(chunked.is_triggered());
                prop_assert_eq!(chunked.conversation_id(), Some(expected_uuid.as_str()));

                let mut byte_watcher = ExitBannerWatcher::default();
                let mut byte_matches = Vec::new();
                for byte in &stream {
                    if let Some(conv_id) = byte_watcher.feed(std::slice::from_ref(byte)) {
                        byte_matches.push(conv_id);
                    }
                    prop_assert!(byte_watcher.line_buf_len() <= MAX_EXIT_LINE_LEN);
                }
                prop_assert_eq!(byte_matches, vec![expected_uuid.clone()]);
                prop_assert!(byte_watcher.is_triggered());
                prop_assert_eq!(byte_watcher.conversation_id(), Some(expected_uuid.as_str()));
            }

            #[test]
            fn exit_banner_watcher_chunked_equals_single_shot_on_arbitrary_streams(
                stream in arb_mixed_stream(),
                chunk_sizes in arb_chunk_sizes(),
            ) {
                let mut single = ExitBannerWatcher::default();
                let single_match = single.feed(&stream);

                let (chunked, chunked_matches) = feed_partitioned(&stream, &chunk_sizes);
                prop_assert!(chunked_matches.len() <= 1);
                prop_assert_eq!(chunked_matches.into_iter().next(), single_match);
                prop_assert_eq!(chunked.is_triggered(), single.is_triggered());
                prop_assert_eq!(chunked.conversation_id(), single.conversation_id());
            }

            #[test]
            fn prompt_ready_watcher_chunked_equals_single_shot_across_arbitrary_partitions(
                prefix in prop::collection::vec(arb_noise_block(), 0..=3),
                marker_idx in prop::option::of(0..AGY_PROMPT_READY_MARKERS.len()),
                escapes in prop::collection::vec(arb_well_formed_ansi_escape(), 0..=4),
                positions in prop::collection::vec(0_usize..64, 4),
                suffix in prop::collection::vec(arb_noise_block(), 0..=2),
                chunk_sizes in arb_chunk_sizes(),
            ) {
                let mut stream = prefix.concat();
                if let Some(idx) = marker_idx {
                    stream.extend_from_slice(&interleave_ansi(
                        AGY_PROMPT_READY_MARKERS[idx],
                        &escapes,
                        &positions,
                    ));
                    stream.extend_from_slice(b"\r\n");
                }
                stream.extend_from_slice(&suffix.concat());

                let mut single = PromptReadyWatcher::default();
                let single_fired = single.feed(&stream);

                let mut chunked = PromptReadyWatcher::default();
                let mut triggers = 0_usize;
                for chunk in split_chunks(&stream, &chunk_sizes) {
                    if chunked.feed(chunk) {
                        triggers += 1;
                    }
                }
                prop_assert_eq!(triggers, usize::from(single_fired));
                prop_assert_eq!(chunked.is_triggered(), single.is_triggered());
            }
        }
    }
}
