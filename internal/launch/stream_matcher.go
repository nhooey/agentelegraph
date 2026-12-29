package launch

import "bytes"

type ansiState int

const (
	ansiNormal ansiState = iota
	ansiEscape
	ansiCSI
	ansiOSC
	ansiOSCEscape
	ansiString
	ansiStringEscape
	ansiCharset
)

// AnsiStripper incrementally strips ANSI/VT100 escape sequences (CSI, OSC, DCS/APC/PM/SOS,
// charset designations, and 2-byte escapes) across arbitrary byte chunk boundaries.
type AnsiStripper struct {
	state ansiState
}

// Feed strips ANSI sequences from chunk and invokes emit for each plain-text slice.
func (a *AnsiStripper) Feed(chunk []byte, emit func(plain []byte)) {
	plainStart := -1
	flush := func(end int) {
		if plainStart >= 0 && end > plainStart {
			emit(chunk[plainStart:end])
		}
		plainStart = -1
	}

	for i, b := range chunk {
		switch a.state {
		case ansiNormal:
			if b == 0x1b {
				flush(i)
				a.state = ansiEscape
			} else if plainStart < 0 {
				plainStart = i
			}
		case ansiEscape:
			switch b {
			case '[':
				a.state = ansiCSI
			case ']':
				a.state = ansiOSC
			case 'P', '_', '^', 'X':
				a.state = ansiString
			case '(', ')', '*', '+':
				a.state = ansiCharset
			default:
				a.state = ansiNormal
			}
		case ansiCSI:
			if b >= 0x40 && b <= 0x7e {
				a.state = ansiNormal
			} else if b == 0x1b {
				a.state = ansiEscape
			}
		case ansiOSC:
			if b == 0x07 {
				a.state = ansiNormal
			} else if b == 0x1b {
				a.state = ansiOSCEscape
			}
		case ansiOSCEscape:
			if b == '\\' {
				a.state = ansiNormal
			} else if b == 0x1b {
				a.state = ansiOSCEscape
			} else {
				a.state = ansiOSC
			}
		case ansiString:
			if b == 0x1b {
				a.state = ansiStringEscape
			}
		case ansiStringEscape:
			if b == '\\' {
				a.state = ansiNormal
			} else if b == 0x1b {
				a.state = ansiStringEscape
			} else {
				a.state = ansiString
			}
		case ansiCharset:
			a.state = ansiNormal
		}
	}
	flush(len(chunk))
}

// StripInto appends ANSI-stripped bytes from chunk into dst.
func (a *AnsiStripper) StripInto(chunk []byte, dst *[]byte) {
	a.Feed(chunk, func(plain []byte) {
		*dst = append(*dst, plain...)
	})
}

// StreamPredicate is evaluated against the rolling ANSI-stripped tail buffer of StreamMatcher.
type StreamPredicate interface {
	MaxNeedleLen() int
	Matches(haystack []byte) bool
}

// SingleNeedle matches a single byte sequence.
type SingleNeedle struct {
	needle []byte
}

// NewSingleNeedle creates a predicate matching needle.
func NewSingleNeedle(needle string) SingleNeedle {
	return SingleNeedle{needle: []byte(needle)}
}

func (s SingleNeedle) MaxNeedleLen() int { return len(s.needle) }
func (s SingleNeedle) Matches(haystack []byte) bool {
	return len(s.needle) > 0 && bytes.Contains(haystack, s.needle)
}

// AnyNeedle matches any non-empty marker in a slice of strings.
type AnyNeedle struct {
	needles      [][]byte
	maxNeedleLen int
}

// NewAnyNeedle creates a predicate matching any non-empty marker in needles.
func NewAnyNeedle(needles []string) AnyNeedle {
	out := make([][]byte, 0, len(needles))
	maxLen := 0
	for _, n := range needles {
		if n == "" {
			continue
		}
		b := []byte(n)
		out = append(out, b)
		if len(b) > maxLen {
			maxLen = len(b)
		}
	}
	return AnyNeedle{needles: out, maxNeedleLen: maxLen}
}

func (a AnyNeedle) MaxNeedleLen() int { return a.maxNeedleLen }
func (a AnyNeedle) Matches(haystack []byte) bool {
	for _, n := range a.needles {
		if len(n) > 0 && bytes.Contains(haystack, n) {
			return true
		}
	}
	return false
}

// StreamMatcher is an incremental, single-shot byte-stream matcher that scans ANSI-stripped
// PTY output across arbitrary read chunk boundaries.
type StreamMatcher struct {
	predicate StreamPredicate
	triggered bool
	tail      []byte
	ansi      AnsiStripper
}

// NewStreamMatcher creates a new StreamMatcher backed by predicate.
func NewStreamMatcher(predicate StreamPredicate) *StreamMatcher {
	capSize := predicate.MaxNeedleLen() * 2
	return &StreamMatcher{
		predicate: predicate,
		tail:      make([]byte, 0, capSize),
	}
}

// IsTriggered reports whether the predicate has already matched.
func (m *StreamMatcher) IsTriggered() bool { return m.triggered }

// Feed feeds the next raw PTY output chunk and returns true once on the exact chunk where a match completes.
func (m *StreamMatcher) Feed(chunk []byte) bool {
	maxLen := m.predicate.MaxNeedleLen()
	if maxLen == 0 || m.triggered {
		return false
	}
	m.ansi.StripInto(chunk, &m.tail)
	if m.predicate.Matches(m.tail) {
		m.triggered = true
		m.tail = nil
		return true
	}
	keep := maxLen - 1
	if len(m.tail) > keep {
		copy(m.tail, m.tail[len(m.tail)-keep:])
		m.tail = m.tail[:keep]
	}
	return false
}
