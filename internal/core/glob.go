package core

import (
	"strings"

	"github.com/gobwas/glob"
)

// escapeNonWildcardGlobMeta escapes gobwas/glob metacharacters other than '*' and '?'
// so CompileGlob treats '*' as zero or more runes including '/', '?' as any single rune,
// and all other characters literally.
func escapeNonWildcardGlobMeta(pattern string) string {
	var b strings.Builder
	b.Grow(len(pattern))
	for _, r := range pattern {
		switch r {
		case '\\', '[', ']', '{', '}':
			b.WriteByte('\\')
			b.WriteRune(r)
		default:
			b.WriteRune(r)
		}
	}
	return b.String()
}

// CompileGlob compiles a flat '*'-and-'?' glob pattern matching across '/' using gobwas/glob.
func CompileGlob(pattern string) (*glob.Pattern, error) {
	return glob.Compile(escapeNonWildcardGlobMeta(pattern))
}

// GlobMatch matches text against a case-sensitive '*'-and-'?' glob pattern (matching across '/').
func GlobMatch(pattern, text string) bool {
	compiled, err := CompileGlob(pattern)
	if err != nil {
		return false
	}
	return compiled.Match(text)
}
