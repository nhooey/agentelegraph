// Package workarounds holds Antigravity CLI (agy) runtime workaround guards
// and upstream retirement canaries (`check-agy-workarounds`).
package workarounds

import (
	"os"
	"os/exec"
	"strconv"
	"strings"
)

// EnvAntigravityLSVersion is set by `agy` on hook and MCP child processes (e.g. "cli-1.5.26").
const EnvAntigravityLSVersion = "ANTIGRAVITY_LS_VERSION"

// SemverTriple represents a parsed MAJOR.MINOR.PATCH version triple.
type SemverTriple struct {
	Major uint64
	Minor uint64
	Patch uint64
}

// AtLeast reports whether v is greater than or equal to other.
func (v SemverTriple) AtLeast(other SemverTriple) bool {
	if v.Major != other.Major {
		return v.Major > other.Major
	}
	if v.Minor != other.Minor {
		return v.Minor > other.Minor
	}
	return v.Patch >= other.Patch
}

// MinSafeUserMarkdownAgyVersion is the minimum `agy` CLI version known to handle
// `systemMessage.metadata.user_markdown` without protobuf `ScrubInternalFields` panics.
var MinSafeUserMarkdownAgyVersion = SemverTriple{Major: 1, Minor: 5, Patch: 29}

// MinSafeTerminateAgyVersion is the minimum `agy` CLI version known to handle
// `PreInvocation` `terminationBehavior: "terminate"` paired with `metadata.user_markdown`.
var MinSafeTerminateAgyVersion = MinSafeUserMarkdownAgyVersion

// ParseSemverTriple extracts a MAJOR.MINOR.PATCH semver triple from an
// `ANTIGRAVITY_LS_VERSION` value (e.g. "cli-1.5.26") or `agy --version` output.
func ParseSemverTriple(raw string) (SemverTriple, bool) {
	for token := range strings.FieldsSeq(raw) {
		segments := strings.FieldsFunc(token, func(r rune) bool {
			return r == '-' || r == '+' || r == ','
		})
		for _, segment := range segments {
			candidate := strings.TrimFunc(segment, func(r rune) bool {
				return r < '0' || r > '9'
			})
			if candidate == "" {
				continue
			}
			parts := strings.Split(candidate, ".")
			if len(parts) != 3 {
				continue
			}
			maj, err1 := strconv.ParseUint(parts[0], 10, 64)
			minVal, err2 := strconv.ParseUint(parts[1], 10, 64)
			pat, err3 := strconv.ParseUint(parts[2], 10, 64)
			if err1 == nil && err2 == nil && err3 == nil {
				return SemverTriple{Major: maj, Minor: minVal, Patch: pat}, true
			}
		}
	}
	return SemverTriple{}, false
}

// IsUserMarkdownSafe reports whether agyVersion is parseable and >= 1.5.29.
func IsUserMarkdownSafe(agyVersion string) bool {
	if strings.TrimSpace(agyVersion) == "" {
		return false
	}
	v, ok := ParseSemverTriple(agyVersion)
	return ok && v.AtLeast(MinSafeUserMarkdownAgyVersion)
}

// DetectAgyVersionWith resolves the `agy` CLI version using an injectable env lookup.
func DetectAgyVersionWith(lookup func(string) (string, bool)) (string, bool) {
	raw, ok := lookup(EnvAntigravityLSVersion)
	if !ok {
		return "", false
	}
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return "", false
	}
	return trimmed, true
}

// DetectAgyVersionFromEnv reads ANTIGRAVITY_LS_VERSION without spawning a subprocess.
func DetectAgyVersionFromEnv() (string, bool) {
	return DetectAgyVersionWith(os.LookupEnv)
}

// DetectAgyVersion prefers ANTIGRAVITY_LS_VERSION and falls back to `agy --version`.
func DetectAgyVersion() (string, bool) {
	if v, ok := DetectAgyVersionFromEnv(); ok {
		return v, true
	}
	out, err := exec.Command("agy", "--version").Output()
	if err != nil {
		return "", false
	}
	trimmed := strings.TrimSpace(string(out))
	if trimmed == "" {
		return "", false
	}
	return trimmed, true
}
