// Package display implements pure Display IR construction and humble Markdown,
// terminal, and plain-text renderers with Unicode grapheme width measurement.
package display

import "strings"

// StripANSI removes VT100/ANSI escape sequences (CSI, OSC, DCS, APC, PM, SOS,
// charset designations, and two-byte escapes) from input while preserving UTF-8 text.
func StripANSI(input string) string {
	if !strings.ContainsRune(input, '\x1b') {
		return input
	}
	var out strings.Builder
	out.Grow(len(input))
	n := len(input)
	for i := 0; i < n; {
		if input[i] != '\x1b' {
			out.WriteByte(input[i])
			i++
			continue
		}
		if i+1 >= n {
			break
		}
		next := input[i+1]
		switch next {
		case '[':
			// CSI sequence: ESC [ params intermediates final (0x40..=0x7e)
			i += 2
			for i < n && (input[i] < 0x40 || input[i] > 0x7e) {
				i++
			}
			if i < n {
				i++
			}
		case ']':
			// OSC sequence: terminated by BEL (0x07) or ST (ESC \)
			i += 2
			for i < n {
				if input[i] == 0x07 {
					i++
					break
				}
				if input[i] == '\x1b' && i+1 < n && input[i+1] == '\\' {
					i += 2
					break
				}
				i++
			}
		case 'P', '_', '^', 'X':
			// DCS / APC / PM / SOS control string: terminated by ST (ESC \)
			i += 2
			for i < n {
				if input[i] == '\x1b' && i+1 < n && input[i+1] == '\\' {
					i += 2
					break
				}
				i++
			}
		case '(', ')', '*', '+':
			// Charset designation: ESC ( X
			i += 3
			if i > n {
				i = n
			}
		default:
			// Two-byte escape sequence
			i += 2
		}
	}
	return out.String()
}
