package display

import (
	"strings"
	"unicode"

	"github.com/rivo/uniseg"
)

// DisplayWidth measures the terminal column width of s using Unicode grapheme clusters
// via github.com/rivo/uniseg.
func DisplayWidth(s string) int {
	return uniseg.StringWidth(s)
}

func displayWidthRune(r rune) int {
	return uniseg.StringWidth(string(r))
}

// VisibleWidthANSI returns the terminal column width of s ignoring ANSI escape sequences.
func VisibleWidthANSI(s string) int {
	if !strings.ContainsRune(s, '\x1b') {
		return DisplayWidth(s)
	}
	return DisplayWidth(StripANSI(s))
}

// StripANSIAndBackticksWidth measures the visible width of a Markdown header line after
// removing ANSI escapes and inline-code backticks.
func StripANSIAndBackticksWidth(s string) int {
	plain := StripANSI(s)
	if strings.ContainsRune(plain, '`') {
		plain = strings.ReplaceAll(plain, "`", "")
	}
	return DisplayWidth(plain)
}

// TruncateDisplayWidth truncates value to at most maxWidth visible columns, appending "…"
// when truncated.
func TruncateDisplayWidth(value string, maxWidth int) string {
	if DisplayWidth(value) <= maxWidth {
		return value
	}
	if maxWidth <= 0 {
		return ""
	}
	budget := maxWidth - 1
	var out strings.Builder
	used := 0
	gr := uniseg.NewGraphemes(value)
	for gr.Next() {
		cluster := gr.Str()
		w := gr.Width()
		if used+w > budget {
			break
		}
		out.WriteString(cluster)
		used += w
	}
	out.WriteRune('…')
	return out.String()
}

func isZeroSGRParam(param string) bool {
	if param == "" {
		return true
	}
	for i := 0; i < len(param); i++ {
		if param[i] != '0' {
			return false
		}
	}
	return true
}

func applySGRSequence(seq string, activeSGR string) string {
	if !strings.HasPrefix(seq, "\x1b[") || !strings.HasSuffix(seq, "m") {
		return activeSGR + seq
	}
	params := seq[2 : len(seq)-1]
	parts := strings.Split(params, ";")
	lastResetIdx := -1
	for idx := 0; idx < len(parts); {
		part := parts[idx]
		if part == "38" || part == "48" || part == "58" {
			if idx+1 < len(parts) {
				switch parts[idx+1] {
				case "5":
					idx += 3
					continue
				case "2":
					idx += 5
					continue
				}
			}
		} else if isZeroSGRParam(part) {
			lastResetIdx = idx
		}
		idx++
	}
	if lastResetIdx >= 0 {
		trailing := parts[lastResetIdx+1:]
		if len(trailing) == 0 {
			return ""
		}
		return "\x1b[" + strings.Join(trailing, ";") + "m"
	}
	return activeSGR + seq
}

// scanANSIEscape returns the byte offset immediately after the ANSI/VT100 escape sequence
// starting at s[i] == '\x1b'. It mirrors StripANSI and always advances strictly past i
// (clamped to len(s)) so callers never stall on non-CSI or truncated escapes.
func scanANSIEscape(s string, i int) int {
	n := len(s)
	if i >= n || s[i] != '\x1b' {
		return i
	}
	if i+1 >= n {
		return n
	}
	switch s[i+1] {
	case '[':
		// CSI sequence: ESC [ params intermediates final (0x40..=0x7e)
		j := i + 2
		for j < n && (s[j] < 0x40 || s[j] > 0x7e) {
			j++
		}
		if j < n {
			j++
		}
		return j
	case ']':
		// OSC sequence (e.g. OSC 8 hyperlinks): terminated by BEL (0x07) or ST (ESC \)
		j := i + 2
		for j < n {
			if s[j] == 0x07 {
				return j + 1
			}
			if s[j] == '\x1b' && j+1 < n && s[j+1] == '\\' {
				return j + 2
			}
			j++
		}
		return n
	case 'P', '_', '^', 'X':
		// DCS / APC / PM / SOS control string: terminated by ST (ESC \)
		j := i + 2
		for j < n {
			if s[j] == '\x1b' && j+1 < n && s[j+1] == '\\' {
				return j + 2
			}
			j++
		}
		return n
	case '(', ')', '*', '+':
		// Charset designation: ESC ( X
		return min(i+3, n)
	default:
		// Two-byte escape sequence
		return i + 2
	}
}

func nextSGRState(line string, activeSGR string) string {
	if !strings.ContainsRune(line, '\x1b') {
		return activeSGR
	}
	n := len(line)
	for i := 0; i < n; {
		if line[i] != '\x1b' {
			i++
			continue
		}
		end := scanANSIEscape(line, i)
		if end > i+2 && line[i+1] == '[' && line[end-1] == 'm' {
			activeSGR = applySGRSequence(line[i:end], activeSGR)
		}
		i = end
	}
	return activeSGR
}

func applySGRCarryover(lines []string) []string {
	activeSGR := ""
	out := make([]string, 0, len(lines))
	for _, line := range lines {
		nextSGR := nextSGRState(line, activeSGR)
		var b strings.Builder
		if activeSGR != "" && line != "" {
			b.WriteString(activeSGR)
		}
		b.WriteString(line)
		if nextSGR != "" && line != "" {
			b.WriteString("\x1b[0m")
		}
		out = append(out, b.String())
		activeSGR = nextSGR
	}
	return out
}

type styledToken struct {
	text       string
	width      int
	whitespace bool
}

// tokenizeStyled splits text into alternating non-whitespace word tokens and whitespace tokens,
// attaching any ANSI CSI/escape sequences to the token they precede/belong to without counting
// escape bytes toward visible width.
func tokenizeStyled(text string) []styledToken {
	var tokens []styledToken
	var cur strings.Builder
	curWidth := 0
	inSpace := false
	hasStarted := false

	flush := func() {
		if cur.Len() > 0 {
			tokens = append(tokens, styledToken{
				text:       cur.String(),
				width:      curWidth,
				whitespace: inSpace,
			})
			cur.Reset()
			curWidth = 0
		}
	}

	n := len(text)
	for i := 0; i < n; {
		if text[i] == '\x1b' {
			end := scanANSIEscape(text, i)
			cur.WriteString(text[i:end])
			i = end
			continue
		}

		// Take next grapheme cluster from text[i:] up to the next ESC byte.
		nextEsc := strings.IndexByte(text[i:], '\x1b')
		seg := text[i:]
		if nextEsc >= 0 {
			seg = text[i : i+nextEsc]
		}
		gr := uniseg.NewGraphemes(seg)
		for gr.Next() {
			cluster := gr.Str()
			w := gr.Width()
			isSp := true
			for _, r := range cluster {
				if !unicode.IsSpace(r) {
					isSp = false
					break
				}
			}
			if hasStarted && isSp != inSpace {
				flush()
			}
			hasStarted = true
			inSpace = isSp
			cur.WriteString(cluster)
			curWidth += w
		}
		i += len(seg)
	}
	flush()
	return tokens
}

// splitOversizedWord breaks a single word token exceeding maxWidth into grapheme-aligned pieces.
func splitOversizedWord(word string, maxWidth int) []string {
	var pieces []string
	var cur strings.Builder
	curW := 0
	n := len(word)
	for i := 0; i < n; {
		if word[i] == '\x1b' {
			end := scanANSIEscape(word, i)
			cur.WriteString(word[i:end])
			i = end
			continue
		}
		nextEsc := strings.IndexByte(word[i:], '\x1b')
		seg := word[i:]
		if nextEsc >= 0 {
			seg = word[i : i+nextEsc]
		}
		gr := uniseg.NewGraphemes(seg)
		for gr.Next() {
			cluster := gr.Str()
			w := gr.Width()
			if curW > 0 && curW+w > maxWidth {
				pieces = append(pieces, cur.String())
				cur.Reset()
				curW = 0
			}
			cur.WriteString(cluster)
			curW += w
		}
		i += len(seg)
	}
	if cur.Len() > 0 {
		pieces = append(pieces, cur.String())
	}
	return pieces
}

func wrapFitUnicodeWidth(text string, maxWidth int) []string {
	if maxWidth < 1 {
		maxWidth = 1
	}
	tokens := tokenizeStyled(text)
	if len(tokens) == 0 {
		return []string{""}
	}

	var lines []string
	var curLine strings.Builder
	curW := 0
	pendingSpace := ""
	pendingSpaceW := 0

	flushLine := func() {
		lines = append(lines, curLine.String())
		curLine.Reset()
		curW = 0
		pendingSpace = ""
		pendingSpaceW = 0
	}

	for _, tok := range tokens {
		if tok.whitespace {
			if curW == 0 {
				// Preserve leading indentation if it fits on the first line.
				if len(lines) == 0 && tok.width <= maxWidth {
					curLine.WriteString(tok.text)
					curW += tok.width
				}
			} else {
				pendingSpace += tok.text
				pendingSpaceW += tok.width
			}
			continue
		}

		// Word token.
		if curW > 0 && curW+pendingSpaceW+tok.width <= maxWidth {
			curLine.WriteString(pendingSpace)
			curW += pendingSpaceW
			pendingSpace = ""
			pendingSpaceW = 0
			curLine.WriteString(tok.text)
			curW += tok.width
			continue
		}

		if curW > 0 {
			flushLine()
		}
		pendingSpace = ""
		pendingSpaceW = 0

		if tok.width <= maxWidth {
			curLine.WriteString(tok.text)
			curW = tok.width
			continue
		}

		pieces := splitOversizedWord(tok.text, maxWidth)
		for idx, piece := range pieces {
			if idx < len(pieces)-1 {
				lines = append(lines, piece)
			} else {
				curLine.WriteString(piece)
				curW = VisibleWidthANSI(piece)
			}
		}
	}

	if curLine.Len() > 0 || len(lines) == 0 {
		lines = append(lines, curLine.String())
	}
	return lines
}

// WrapANSILineToWidth wraps a single line to at most maxWidth visible columns, expanding tabs
// to 4 spaces and carrying active SGR color codes across wrapped lines when color is true.
func WrapANSILineToWidth(line string, maxWidth int, color bool) []string {
	source := line
	if !color {
		source = StripANSI(line)
	}
	if strings.TrimSpace(source) == "" {
		return []string{""}
	}
	expanded := strings.ReplaceAll(source, "\t", "    ")
	if maxWidth < 1 {
		maxWidth = 1
	}
	preserveANSI := color && strings.ContainsRune(expanded, '\x1b')
	if VisibleWidthANSI(expanded) <= maxWidth {
		if preserveANSI {
			return applySGRCarryover([]string{expanded})
		}
		return []string{expanded}
	}
	wrapped := wrapFitUnicodeWidth(expanded, maxWidth)
	if preserveANSI {
		return applySGRCarryover(wrapped)
	}
	return wrapped
}
