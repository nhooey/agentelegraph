//! Incremental, ANSI-tolerant byte-stream pattern matching for PTY output.

use crate::util::ansi::AnsiStripper;

#[derive(Debug, Clone)]
struct WatchingState {
    tail: Vec<u8>,
    ansi: AnsiStripper,
}

#[derive(Debug, Clone)]
enum MatcherState {
    Watching(Box<WatchingState>),
    Triggered,
}

/// Predicate evaluated against the rolling ANSI-stripped tail buffer of [`StreamMatcher`].
pub trait StreamPredicate {
    /// Maximum byte length of any pattern matched by this predicate.
    fn max_needle_len(&self) -> usize;

    /// Returns `true` when `haystack` contains a match.
    fn matches(&self, haystack: &[u8]) -> bool;
}

/// Matches a single static byte sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SingleNeedle {
    needle: &'static [u8],
}

impl SingleNeedle {
    /// Creates a predicate matching `needle`.
    #[must_use]
    pub const fn new(needle: &'static str) -> Self {
        Self {
            needle: needle.as_bytes(),
        }
    }
}

impl StreamPredicate for SingleNeedle {
    fn max_needle_len(&self) -> usize {
        self.needle.len()
    }

    fn matches(&self, haystack: &[u8]) -> bool {
        !self.needle.is_empty() && contains_subslice(haystack, self.needle)
    }
}

/// Matches any non-empty marker in a static list of strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnyNeedle {
    needles: &'static [&'static str],
    max_needle_len: usize,
}

impl AnyNeedle {
    /// Creates a predicate matching any non-empty marker in `needles`.
    #[must_use]
    pub fn new(needles: &'static [&'static str]) -> Self {
        let max_needle_len = needles.iter().map(|s| s.len()).max().unwrap_or(0);
        Self {
            needles,
            max_needle_len,
        }
    }
}

impl StreamPredicate for AnyNeedle {
    fn max_needle_len(&self) -> usize {
        self.max_needle_len
    }

    fn matches(&self, haystack: &[u8]) -> bool {
        self.needles.iter().any(|needle| {
            let bytes = needle.as_bytes();
            !bytes.is_empty() && contains_subslice(haystack, bytes)
        })
    }
}

/// Incremental, single-shot byte-stream matcher that scans ANSI-stripped PTY output
/// across arbitrary read chunk boundaries until its [`StreamPredicate`] matches.
#[derive(Debug, Clone)]
pub struct StreamMatcher<P> {
    predicate: P,
    state: MatcherState,
}

impl<P: StreamPredicate> StreamMatcher<P> {
    /// Creates a new matcher backed by `predicate`.
    #[must_use]
    pub fn new(predicate: P) -> Self {
        let capacity = predicate.max_needle_len().saturating_mul(2);
        Self {
            predicate,
            state: MatcherState::Watching(Box::new(WatchingState {
                tail: Vec::with_capacity(capacity),
                ansi: AnsiStripper::default(),
            })),
        }
    }

    /// Returns `true` if the predicate has already matched.
    #[must_use]
    pub const fn is_triggered(&self) -> bool {
        matches!(self.state, MatcherState::Triggered)
    }

    /// Feeds the next raw PTY output chunk into the matcher.
    ///
    /// Returns `true` on the exact chunk where a match is first completed,
    /// and `false` on all subsequent chunks (single-shot).
    pub fn feed(&mut self, chunk: &[u8]) -> bool {
        let max_needle_len = self.predicate.max_needle_len();
        if max_needle_len == 0 {
            return false;
        }

        match &mut self.state {
            MatcherState::Triggered => false,
            MatcherState::Watching(watching) => {
                watching.ansi.strip_into(chunk, &mut watching.tail);

                if self.predicate.matches(&watching.tail) {
                    self.state = MatcherState::Triggered;
                    return true;
                }

                let keep = max_needle_len.saturating_sub(1);
                if watching.tail.len() > keep {
                    let drain_len = watching.tail.len() - keep;
                    watching.tail.drain(..drain_len);
                }
                false
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn tail_len(&self) -> usize {
        match &self.state {
            MatcherState::Watching(watching) => watching.tail.len(),
            MatcherState::Triggered => 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn max_needle_len(&self) -> usize {
        self.predicate.max_needle_len()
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
    fn stream_matcher_ignores_empty_needles() {
        let mut single = StreamMatcher::new(SingleNeedle::new(""));
        assert!(!single.feed(b"anything"));
        assert!(!single.is_triggered());

        let mut multi = StreamMatcher::new(AnyNeedle::new(&[]));
        assert!(!multi.feed(b"anything"));
        assert!(!multi.is_triggered());
    }

    #[test]
    fn stream_matcher_handles_split_multibyte_utf8_and_ansi() {
        let mut matcher = StreamMatcher::new(SingleNeedle::new("🚀準備完了"));
        let stream = "\x1b[32mstatus: \x1b[1m🚀準備\x1b[0m完了\r\n";
        let mut triggers = 0usize;
        for byte in stream.as_bytes() {
            if matcher.feed(std::slice::from_ref(byte)) {
                triggers += 1;
            }
        }
        assert_eq!(triggers, 1);
        assert!(matcher.is_triggered());
    }
}
