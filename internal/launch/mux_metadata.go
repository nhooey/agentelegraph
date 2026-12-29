package launch

import (
	"os"
	"strings"
	"unicode"

	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core"
)

// MuxPaneMetadataEnvEntry maps an allowlisted mux environment variable to a session metadata key.
type MuxPaneMetadataEnvEntry struct {
	EnvKey  string
	MetaKey string
}

// MuxPaneMetadataEnvMap lists allowlisted multiplexer env vars mapped to session metadata keys.
var MuxPaneMetadataEnvMap = []MuxPaneMetadataEnvEntry{
	{EnvKey: client.EnvTmuxPane, MetaKey: "tmux_pane"},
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

// CollectMuxPaneMetadataWith collects safe multiplexer pane metadata using an injectable lookup.
func CollectMuxPaneMetadataWith(lookup func(string) (string, bool)) map[string]string {
	out := make(map[string]string)
	for _, entry := range MuxPaneMetadataEnvMap {
		if raw, ok := lookup(entry.EnvKey); ok {
			if clean, valid := normalizeSafeMetadataValue(raw); valid {
				out[entry.MetaKey] = clean
			}
		}
	}
	return out
}

// CollectMuxPaneMetadataFromEnv collects safe multiplexer pane metadata from process env.
func CollectMuxPaneMetadataFromEnv() map[string]string {
	return CollectMuxPaneMetadataWith(os.LookupEnv)
}

// EnvPair represents a key=value environment variable override.
type EnvPair struct {
	Key   string
	Value string
}

// MuxPaneEnvOverridesWith collects explicit (ENV_VAR, value) overrides for safe mux pane identifiers.
func MuxPaneEnvOverridesWith(lookup func(string) (string, bool)) []EnvPair {
	var out []EnvPair
	for _, entry := range MuxPaneMetadataEnvMap {
		if raw, ok := lookup(entry.EnvKey); ok {
			if clean, valid := normalizeSafeMetadataValue(raw); valid {
				out = append(out, EnvPair{Key: entry.EnvKey, Value: clean})
			}
		}
	}
	return out
}

// MuxPaneEnvOverridesFromEnv collects safe multiplexer pane env overrides from process env.
func MuxPaneEnvOverridesFromEnv() []EnvPair {
	return MuxPaneEnvOverridesWith(os.LookupEnv)
}
