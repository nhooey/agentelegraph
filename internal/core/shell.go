package core

import "strings"

func isSafeShellWordByte(b byte) bool {
	return (b >= 'a' && b <= 'z') ||
		(b >= 'A' && b <= 'Z') ||
		(b >= '0' && b <= '9') ||
		b == '_' || b == '-' || b == '.' || b == '/' || b == ':' || b == '+' || b == '@' || b == ','
}

// ShellQuote quotes a single POSIX shell word safely.
func ShellQuote(raw string) string {
	if raw == "" {
		return "''"
	}
	allowEquals := strings.HasPrefix(raw, "-") || strings.HasPrefix(raw, "/")
	safe := true
	for i := 0; i < len(raw); i++ {
		b := raw[i]
		if isSafeShellWordByte(b) || (b == '=' && allowEquals) {
			continue
		}
		safe = false
		break
	}
	if safe {
		return raw
	}
	return "'" + strings.ReplaceAll(raw, "'", `'\''`) + "'"
}
