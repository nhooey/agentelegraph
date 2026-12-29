package hooks

import (
	"encoding/json"
	"fmt"
	"os"
	"strings"

	"github.com/nhooey/agentelegraph/internal/core/harness"
)

// ExtractCodexSessionTitle extracts the latest session title from a Codex rollout JSONL string.
func ExtractCodexSessionTitle(jsonl string) string {
	lines := strings.Split(jsonl, "\n")
	for i := len(lines) - 1; i >= 0; i-- {
		line := strings.TrimSpace(lines[i])
		if line == "" {
			continue
		}
		var entry map[string]any
		if json.Unmarshal([]byte(line), &entry) != nil {
			continue
		}
		for _, key := range []string{"title", "thread_name"} {
			if s, ok := entry[key].(string); ok {
				if trimmed := strings.TrimSpace(s); trimmed != "" {
					return trimmed
				}
			}
		}
		if payload, ok := entry["payload"].(map[string]any); ok {
			for _, key := range []string{"title", "thread_name"} {
				if s, ok := payload[key].(string); ok {
					if trimmed := strings.TrimSpace(s); trimmed != "" {
						return trimmed
					}
				}
			}
		}
	}
	return ""
}

// CheckCodexRolloutFile verifies that requestedSessionID matches the latest title in rolloutPath.
func CheckCodexRolloutFile(rolloutPath, requestedSessionID string) HookDecision {
	raw, err := os.ReadFile(rolloutPath)
	if err != nil {
		return DenyDecision(fmt.Sprintf("failed to read Codex rollout file %q: %v", rolloutPath, err))
	}
	nativeTitle := ExtractCodexSessionTitle(string(raw))
	adapter, _ := harness.Lookup(harness.HarnessCodex)
	return ValidateSessionNameParity(requestedSessionID, nativeTitle, adapter.RenameHint)
}
