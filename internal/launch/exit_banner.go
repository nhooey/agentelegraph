package launch

import (
	"strings"
	"unicode"
)

const (
	// AgyExitBanner is the exact first line printed by agy immediately on /exit or Ctrl+D Ctrl+D.
	AgyExitBanner = "Resume with -c (or command below):"

	// AgyConversationCmdPrefix is the command prefix on line 2 of agy's exit footer.
	AgyConversationCmdPrefix = "agy --conversation="

	maxExitLineLen = 512
)

// AgyPromptReadyMarkers are substrings emitted by agy's Ink TUI once its input prompt is mounted.
var AgyPromptReadyMarkers = []string{"? for shortcuts", "Auto mode:", "Type a message"}

// ExitBannerWatcher is an incremental, single-shot line-oriented PTY matcher that detects
// agy's two-line exit footer across arbitrary read chunk boundaries while ignoring ANSI escapes.
type ExitBannerWatcher struct {
	ansi           AnsiStripper
	bannerLine     string
	commandPrefix  string
	lineBuf        []byte
	lineOverflowed bool
	pendingCR      bool
	sawBannerLine  bool
	triggered      bool
	conversationID string
}

// NewExitBannerWatcher creates a watcher for bannerLine followed by agy --conversation=<id>.
func NewExitBannerWatcher(bannerLine string) *ExitBannerWatcher {
	return &ExitBannerWatcher{
		bannerLine:    bannerLine,
		commandPrefix: AgyConversationCmdPrefix,
		lineBuf:       make([]byte, 0, 128),
	}
}

// DefaultExitBannerWatcher creates a watcher using AgyExitBanner.
func DefaultExitBannerWatcher() *ExitBannerWatcher {
	return NewExitBannerWatcher(AgyExitBanner)
}

// IsTriggered reports whether the two-line exit footer has already been observed.
func (w *ExitBannerWatcher) IsTriggered() bool { return w.triggered }

// ConversationID returns the extracted conversation_id once triggered.
func (w *ExitBannerWatcher) ConversationID() string { return w.conversationID }

// Feed feeds the next raw PTY output chunk into the watcher, returning (conversationID, true)
// on the exact chunk where the two-line footer completes (single-shot).
func (w *ExitBannerWatcher) Feed(chunk []byte) (string, bool) {
	if w.bannerLine == "" || w.commandPrefix == "" || w.triggered {
		return "", false
	}
	var matched string
	var ok bool
	w.ansi.Feed(chunk, func(plain []byte) {
		if !ok {
			matched, ok = w.feedPlainBytes(plain)
		}
	})
	return matched, ok
}

func (w *ExitBannerWatcher) feedPlainBytes(bytes []byte) (string, bool) {
	for _, b := range bytes {
		switch b {
		case '\n':
			if cid, ok := w.processCompletedLine(); ok {
				return cid, true
			}
		case '\r':
			w.pendingCR = true
		default:
			if w.pendingCR {
				w.lineBuf = w.lineBuf[:0]
				w.lineOverflowed = false
				w.pendingCR = false
			}
			if !w.lineOverflowed {
				if len(w.lineBuf) < maxExitLineLen {
					w.lineBuf = append(w.lineBuf, b)
				} else {
					w.lineOverflowed = true
				}
			}
		}
	}
	return "", false
}

func (w *ExitBannerWatcher) processCompletedLine() (string, bool) {
	overflowed := w.lineOverflowed
	w.lineOverflowed = false
	w.pendingCR = false

	if overflowed {
		w.lineBuf = w.lineBuf[:0]
		w.sawBannerLine = false
		return "", false
	}

	trimmed := strings.TrimSpace(string(w.lineBuf))
	w.lineBuf = w.lineBuf[:0]

	if w.triggered {
		return "", false
	}
	if w.sawBannerLine {
		if cid, ok := strings.CutPrefix(trimmed, w.commandPrefix); ok && cid != "" && !containsWhitespace(cid) {
			w.triggered = true
			w.conversationID = cid
			return cid, true
		}
		w.sawBannerLine = trimmed == w.bannerLine
		return "", false
	}
	if trimmed == w.bannerLine {
		w.sawBannerLine = true
	}
	return "", false
}

func containsWhitespace(s string) bool {
	for _, r := range s {
		if unicode.IsSpace(r) {
			return true
		}
	}
	return false
}

// PromptReadyWatcher detects when agy's Ink TUI interactive prompt has mounted.
type PromptReadyWatcher struct {
	matcher *StreamMatcher
}

// NewPromptReadyWatcher creates a watcher for needles.
func NewPromptReadyWatcher(needles []string) *PromptReadyWatcher {
	return &PromptReadyWatcher{matcher: NewStreamMatcher(NewAnyNeedle(needles))}
}

// DefaultPromptReadyWatcher creates a watcher using AgyPromptReadyMarkers.
func DefaultPromptReadyWatcher() *PromptReadyWatcher {
	return NewPromptReadyWatcher(AgyPromptReadyMarkers)
}

// IsTriggered reports whether a prompt-readiness marker has been observed.
func (w *PromptReadyWatcher) IsTriggered() bool { return w.matcher.IsTriggered() }

// Feed feeds the next raw PTY output chunk and returns true once on first match.
func (w *PromptReadyWatcher) Feed(chunk []byte) bool { return w.matcher.Feed(chunk) }
