package setup

import (
	"encoding/json"
	"fmt"
	"slices"
	"strings"

	toml "github.com/pelletier/go-toml/v2"
)

// MergeGrokPluginsEnabledTOML non-destructively ensures pluginName is listed in [plugins].enabled
// inside ~/.grok/config.toml using structured TOML parsing.
func MergeGrokPluginsEnabledTOML(configPath string, existing *string, pluginName string) (string, error) {
	if existing == nil || strings.TrimSpace(*existing) == "" {
		return fmt.Sprintf("[plugins]\nenabled = [%q]\n", pluginName), nil
	}
	raw := *existing
	var root map[string]any
	if err := toml.Unmarshal([]byte(raw), &root); err != nil {
		return "", &SetupError{
			Kind:   SetupErrInvalidExistingConfig,
			Path:   configPath,
			Reason: fmt.Sprintf("invalid TOML: %v", err),
		}
	}
	if root == nil {
		root = map[string]any{}
	}

	pluginsRaw, hasPlugins := root["plugins"]
	if !hasPlugins || pluginsRaw == nil {
		sep := "\n"
		if !strings.HasSuffix(raw, "\n") {
			sep = "\n\n"
		}
		return fmt.Sprintf("%s%s[plugins]\nenabled = [%q]\n", raw, sep, pluginName), nil
	}

	pluginsTable, ok := pluginsRaw.(map[string]any)
	if !ok {
		return "", &SetupError{
			Kind:   SetupErrInvalidExistingConfig,
			Path:   configPath,
			Reason: "expected `[plugins]` to be a TOML table",
		}
	}

	var enabled []string
	if enabledRaw, hasEnabled := pluginsTable["enabled"]; hasEnabled && enabledRaw != nil {
		items, ok := enabledRaw.([]any)
		if !ok {
			return "", &SetupError{
				Kind:   SetupErrInvalidExistingConfig,
				Path:   configPath,
				Reason: "expected `[plugins].enabled` to be an array of strings",
			}
		}
		enabled = make([]string, 0, len(items)+1)
		for _, item := range items {
			s, ok := item.(string)
			if !ok {
				return "", &SetupError{
					Kind:   SetupErrInvalidExistingConfig,
					Path:   configPath,
					Reason: "expected `[plugins].enabled` entries to be strings",
				}
			}
			enabled = append(enabled, s)
		}
	}
	if slices.Contains(enabled, pluginName) {
		return raw, nil
	}
	enabled = append(enabled, pluginName)
	pluginsTable["enabled"] = enabled

	encoded, err := toml.Marshal(root)
	if err != nil {
		return "", &SetupError{
			Kind:   SetupErrInvalidExistingConfig,
			Path:   configPath,
			Reason: fmt.Sprintf("failed to serialize TOML: %v", err),
		}
	}
	out := string(encoded)
	if !strings.HasSuffix(out, "\n") {
		out += "\n"
	}
	return out, nil
}

func parseExistingJSONObject(configPath, raw string) (map[string]any, error) {
	var parsed any
	if err := json.Unmarshal([]byte(raw), &parsed); err != nil {
		return nil, &SetupError{
			Kind:   SetupErrInvalidExistingConfig,
			Path:   configPath,
			Reason: fmt.Sprintf("invalid JSON (JSONC comments or trailing commas are not supported): %v", err),
		}
	}
	obj, ok := parsed.(map[string]any)
	if !ok {
		return nil, &SetupError{
			Kind:   SetupErrInvalidExistingConfig,
			Path:   configPath,
			Reason: "expected a top-level JSON object",
		}
	}
	return obj, nil
}

func mergeJSONObjectSection(configPath string, root map[string]any, sectionKey, entryKey string, entryValue any) (string, error) {
	sectionRaw, exists := root[sectionKey]
	var section map[string]any
	if !exists || sectionRaw == nil {
		section = map[string]any{}
		root[sectionKey] = section
	} else {
		var ok bool
		section, ok = sectionRaw.(map[string]any)
		if !ok {
			return "", &SetupError{
				Kind:   SetupErrInvalidExistingConfig,
				Path:   configPath,
				Reason: fmt.Sprintf("expected `%s` to be a JSON object", sectionKey),
			}
		}
	}
	section[entryKey] = entryValue
	encoded, err := json.MarshalIndent(root, "", "  ")
	if err != nil {
		return "", &SetupError{
			Kind:   SetupErrInvalidExistingConfig,
			Path:   configPath,
			Reason: fmt.Sprintf("failed to serialize JSON: %v", err),
		}
	}
	return string(encoded) + "\n", nil
}

// MergeOpenCodeMCPConfig non-destructively merges mcp.agentelegraph into opencode.json.
func MergeOpenCodeMCPConfig(configPath string, existing *string, binPath, brokerURL string, transport MCPTransportMode) (string, error) {
	var root map[string]any
	if existing != nil {
		var err error
		root, err = parseExistingJSONObject(configPath, *existing)
		if err != nil {
			return "", err
		}
	} else {
		root = map[string]any{
			"$schema": "https://opencode.ai/config.json",
		}
	}
	var entry map[string]any
	if transport == MCPTransportDirectHTTP {
		entry = map[string]any{
			"type":    "remote",
			"url":     brokerURL,
			"enabled": true,
		}
	} else {
		cmd := append([]string{binPath}, ProxyArgsForBrokerURL(brokerURL)...)
		entry = map[string]any{
			"type":    "local",
			"command": cmd,
			"enabled": true,
		}
	}
	return mergeJSONObjectSection(configPath, root, "mcp", "agentelegraph", entry)
}

// MergeMCPServersJSON non-destructively merges mcpServers.<serverKey> into a JSON config file.
func MergeMCPServersJSON(configPath string, existing *string, serverKey, binPath, brokerURL string, transport MCPTransportMode) (string, error) {
	var root map[string]any
	if existing != nil {
		var err error
		root, err = parseExistingJSONObject(configPath, *existing)
		if err != nil {
			return "", err
		}
	} else {
		root = map[string]any{}
	}
	var entry map[string]any
	if transport == MCPTransportDirectHTTP {
		entry = map[string]any{
			"type": "http",
			"url":  brokerURL,
		}
	} else {
		entry = map[string]any{
			"command": binPath,
			"args":    ProxyArgsForBrokerURL(brokerURL),
		}
	}
	return mergeJSONObjectSection(configPath, root, "mcpServers", serverKey, entry)
}
