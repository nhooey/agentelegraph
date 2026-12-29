package hooks

import (
	"maps"
	"sort"
	"strings"
	"unicode"

	"github.com/nhooey/agentelegraph/internal/core"
)

var forbiddenMetadataKeySubstrings = []string{
	"secret",
	"token",
	"password",
	"passwd",
	"credential",
	"api_key",
	"apikey",
	"auth",
	"bearer",
	"cookie",
	"csrf",
}

// IsSafeMetadataKey reports whether key is bounded, control-character-free, and non-secret.
func IsSafeMetadataKey(key string) bool {
	trimmed := strings.TrimSpace(key)
	if trimmed == "" || trimmed != key || len(trimmed) > core.MaxSessionMetadataKeyBytes {
		return false
	}
	for _, r := range trimmed {
		if unicode.IsControl(r) {
			return false
		}
	}
	lower := strings.ToLower(trimmed)
	for _, forbidden := range forbiddenMetadataKeySubstrings {
		if strings.Contains(lower, forbidden) {
			return false
		}
	}
	return true
}

func normalizeSafeMetadataValue(raw string) (string, bool) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" || len(trimmed) > core.MaxSessionMetadataValueBytes {
		return "", false
	}
	for _, r := range trimmed {
		if unicode.IsControl(r) {
			return "", false
		}
	}
	return trimmed, true
}

// SanitizeSafeMetadata filters and normalizes candidate session metadata entries,
// stripping secret-like keys and capping output at core.MaxSessionMetadataEntries.
func SanitizeSafeMetadata(raw map[string]string) map[string]string {
	if len(raw) == 0 {
		return map[string]string{}
	}
	keys := make([]string, 0, len(raw))
	for k := range raw {
		keys = append(keys, k)
	}
	sort.Strings(keys)

	out := make(map[string]string, min(len(raw), core.MaxSessionMetadataEntries))
	for _, k := range keys {
		if len(out) >= core.MaxSessionMetadataEntries {
			break
		}
		if !IsSafeMetadataKey(k) {
			continue
		}
		if clean, ok := normalizeSafeMetadataValue(raw[k]); ok {
			out[k] = clean
		}
	}
	return out
}

// NormalizeInjectableConversationID validates and normalizes an optional conversation_id for hook injection.
func NormalizeInjectableConversationID(raw string) string {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" || len(trimmed) > core.MaxConversationIDBytes {
		return ""
	}
	for _, r := range trimmed {
		if unicode.IsControl(r) {
			return ""
		}
	}
	return trimmed
}

func isMissingMetadataEntry(m map[string]any, key string) bool {
	val, exists := m[key]
	if !exists || val == nil {
		return true
	}
	if s, ok := val.(string); ok {
		return strings.TrimSpace(s) == ""
	}
	return false
}

// MergeMissingMetadata computes a merged metadata JSON object by inserting missing safe
// entries from candidates into existingArgs["metadata"] without overwriting explicit keys.
// Returns nil when no keys need to be added or existing metadata is not an object.
func MergeMissingMetadata(existingArgs map[string]any, candidates map[string]string) map[string]any {
	safeCandidates := SanitizeSafeMetadata(candidates)
	if len(safeCandidates) == 0 {
		return nil
	}

	var merged map[string]any
	rawExisting, exists := existingArgs["metadata"]
	if !exists || rawExisting == nil {
		merged = map[string]any{}
	} else if existingObj, ok := rawExisting.(map[string]any); ok {
		merged = make(map[string]any, len(existingObj)+len(safeCandidates))
		maps.Copy(merged, existingObj)
	} else {
		return nil
	}

	keys := make([]string, 0, len(safeCandidates))
	for k := range safeCandidates {
		keys = append(keys, k)
	}
	sort.Strings(keys)

	changed := false
	for _, k := range keys {
		if !isMissingMetadataEntry(merged, k) {
			continue
		}
		if _, present := merged[k]; !present && len(merged) >= core.MaxSessionMetadataEntries {
			break
		}
		merged[k] = safeCandidates[k]
		changed = true
	}
	if !changed {
		return nil
	}
	return merged
}
