//! Chunk-boundary-safe, ANSI-tolerant PTY output watchers for Antigravity CLI (`agy`).

/// Exact banner line printed by `agy` immediately on `/exit` or `Ctrl+D Ctrl+D`
/// before it blocks waiting on in-flight background MCP tool calls.
pub const AGY_EXIT_BANNER: &str = "Resume with -c (or command below):";

/// Substrings emitted by `agy`'s Ink TUI once its interactive input prompt is mounted
/// and ready to receive keystrokes.
pub const AGY_PROMPT_READY_MARKERS: &[&str] = &["? for shortcuts", "Auto mode:", "Type a message"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnsiState {
    Normal,
    Escape,
    Csi,
    Osc,
    OscEscape,
    Charset,
}

#[derive(Debug, Clone, Copy)]
struct AnsiStripper {
    state: AnsiState,
}

impl Default for AnsiStripper {
    fn default() -> Self {
        Self {
            state: AnsiState::Normal,
        }
    }
}

impl AnsiStripper {
    fn step(&mut self, byte: u8) -> Option<u8> {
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
            AnsiState::Charset => {
                self.state = AnsiState::Normal;
                None
            }
        }
    }
}

/// Incremental, single-shot byte-stream matcher that detects [`AGY_EXIT_BANNER`]
/// across arbitrary PTY read chunk boundaries while ignoring interleaved ANSI
/// CSI/OSC/charset escape sequences.
#[derive(Debug, Clone)]
pub struct ExitBannerWatcher {
    needle: &'static [u8],
    tail: Vec<u8>,
    ansi: AnsiStripper,
    triggered: bool,
}

impl Default for ExitBannerWatcher {
    fn default() -> Self {
        Self::new(AGY_EXIT_BANNER)
    }
}

impl ExitBannerWatcher {
    /// Creates a new watcher matching `needle` (must be non-empty ASCII/UTF-8 text).
    #[must_use]
    pub fn new(needle: &'static str) -> Self {
        Self {
            needle: needle.as_bytes(),
            tail: Vec::with_capacity(needle.len().saturating_mul(2)),
            ansi: AnsiStripper::default(),
            triggered: false,
        }
    }

    /// Returns `true` if the banner has already been observed.
    #[must_use]
    pub const fn is_triggered(&self) -> bool {
        self.triggered
    }

    /// Feeds the next raw PTY output chunk into the watcher.
    ///
    /// Returns `true` on the exact chunk where the banner is first completed,
    /// and `false` on all subsequent chunks (single-shot).
    pub fn feed(&mut self, chunk: &[u8]) -> bool {
        if self.triggered || self.needle.is_empty() {
            return false;
        }

        for &byte in chunk {
            if let Some(plain) = self.ansi.step(byte) {
                self.tail.push(plain);
            }
        }

        if contains_subslice(&self.tail, self.needle) {
            self.triggered = true;
            self.tail.clear();
            return true;
        }

        let keep = self.needle.len().saturating_sub(1);
        if self.tail.len() > keep {
            let drain_len = self.tail.len() - keep;
            self.tail.drain(..drain_len);
        }
        false
    }
}

/// Incremental, single-shot byte-stream matcher that detects when `agy`'s Ink TUI
/// interactive prompt has mounted (any marker in [`AGY_PROMPT_READY_MARKERS`]),
/// across arbitrary PTY read chunk boundaries while ignoring ANSI escape sequences.
#[derive(Debug, Clone)]
pub struct PromptReadyWatcher {
    needles: &'static [&'static str],
    max_needle_len: usize,
    tail: Vec<u8>,
    ansi: AnsiStripper,
    triggered: bool,
}

impl Default for PromptReadyWatcher {
    fn default() -> Self {
        Self::new(AGY_PROMPT_READY_MARKERS)
    }
}

impl PromptReadyWatcher {
    /// Creates a new watcher that triggers when any non-empty marker in `needles` appears.
    #[must_use]
    pub fn new(needles: &'static [&'static str]) -> Self {
        let max_needle_len = needles.iter().map(|s| s.len()).max().unwrap_or(0);
        Self {
            needles,
            max_needle_len,
            tail: Vec::with_capacity(max_needle_len.saturating_mul(2)),
            ansi: AnsiStripper::default(),
            triggered: false,
        }
    }

    /// Returns `true` if any prompt-readiness marker has already been observed.
    #[must_use]
    pub const fn is_triggered(&self) -> bool {
        self.triggered
    }

    /// Feeds the next raw PTY output chunk into the watcher.
    ///
    /// Returns `true` on the exact chunk where a readiness marker is first completed,
    /// and `false` on all subsequent chunks (single-shot).
    pub fn feed(&mut self, chunk: &[u8]) -> bool {
        if self.triggered || self.max_needle_len == 0 {
            return false;
        }

        for &byte in chunk {
            if let Some(plain) = self.ansi.step(byte) {
                self.tail.push(plain);
            }
        }

        let matched = self.needles.iter().any(|needle| {
            let bytes = needle.as_bytes();
            !bytes.is_empty() && contains_subslice(&self.tail, bytes)
        });
        if matched {
            self.triggered = true;
            self.tail.clear();
            return true;
        }

        let keep = self.max_needle_len.saturating_sub(1);
        if self.tail.len() > keep {
            let drain_len = self.tail.len() - keep;
            self.tail.drain(..drain_len);
        }
        false
    }
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_exact_banner_and_fires_only_once() {
        let mut watcher = ExitBannerWatcher::default();
        assert!(!watcher.is_triggered());
        assert!(!watcher.feed(b"some normal output\r\n"));
        assert!(
            watcher.feed(b"\r\nResume with -c (or command below):\r\nagy --conversation=abc\r\n")
        );
        assert!(watcher.is_triggered());
        // Single-shot: repeating the banner must not fire again.
        assert!(!watcher.feed(b"Resume with -c (or command below):\r\n"));
    }

    #[test]
    fn matches_banner_split_one_byte_at_a_time() {
        let mut watcher = ExitBannerWatcher::default();
        let stream = b"prefix text Resume with -c (or command below): suffix";
        let mut trigger_count = 0usize;
        for byte in stream {
            if watcher.feed(std::slice::from_ref(byte)) {
                trigger_count += 1;
            }
        }
        assert_eq!(trigger_count, 1);
        assert!(watcher.is_triggered());
    }

    #[test]
    fn matches_banner_with_interleaved_and_split_ansi_csi_and_osc_sequences() {
        let mut watcher = ExitBannerWatcher::default();
        // Interleave CSI color/erase codes and an OSC title sequence, split mid-escape.
        let chunks: &[&[u8]] = &[
            b"\x1b[2K\x1b[38;5;",
            b"245mResume ",
            b"\x1b[1mwith -c\x1b",
            b"[22m (or ",
            b"\x1b]0;window title\x07command ",
            b"\x1b]2;another\x1b",
            b"\\below):\x1b[0m\r\n",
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
    fn ignores_near_misses_and_bounds_tail_memory() {
        let mut watcher = ExitBannerWatcher::default();
        for _ in 0..100 {
            assert!(!watcher.feed(b"Resume with -c (or something else)\r\n"));
        }
        assert!(!watcher.is_triggered());
        assert!(watcher.tail.len() < AGY_EXIT_BANNER.len());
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
        assert!(watcher.tail.len() < watcher.max_needle_len);

        let stream = b"\x1b[2mAuto mode: off\x1b[0m";
        let mut triggers = 0usize;
        for byte in stream {
            if watcher.feed(std::slice::from_ref(byte)) {
                triggers += 1;
            }
        }
        assert_eq!(triggers, 1);
        assert!(watcher.is_triggered());
    }
}
