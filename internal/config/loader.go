package config

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"

	"github.com/santhosh-tekuri/jsonschema/v6"
	"go.yaml.in/yaml/v3"

	"github.com/nhooey/agentelegraph"
)

// NamedYAML pairs a human-readable provenance label with raw YAML text.
type NamedYAML struct {
	Label string
	YAML  string
}

var (
	compiledSchemaOnce sync.Once
	compiledSchema     *jsonschema.Schema
	compiledSchemaErr  error
)

func compiledConfigSchema() (*jsonschema.Schema, error) {
	compiledSchemaOnce.Do(func() {
		doc, err := parseYAMLMap(agentelegraph.SchemaYAML, "embedded config/schema.yaml")
		if err != nil {
			compiledSchemaErr = err
			return
		}
		compiler := jsonschema.NewCompiler()
		const schemaURL = "https://agentelegraph.local/schema.json"
		if err := compiler.AddResource(schemaURL, doc); err != nil {
			compiledSchemaErr = &ConfigError{Reason: "failed to add JSON schema resource", Cause: err}
			return
		}
		compiledSchema, compiledSchemaErr = compiler.Compile(schemaURL)
		if compiledSchemaErr != nil {
			compiledSchemaErr = &ConfigError{Reason: "failed to compile Draft 2020-12 JSON schema", Cause: compiledSchemaErr}
		}
	})
	return compiledSchema, compiledSchemaErr
}

// LoadShippedDefaults loads and validates the embedded shipped defaults with no overrides.
func LoadShippedDefaults() (EffectiveConfig, error) {
	return LoadConfigLayers(nil, nil, nil, FlagOverrides{})
}

// LoadConfig loads and merges defaults, optional user YAML, AGENTELEGRAPH__* env vars, and CLI flags.
func LoadConfig(userYAML *NamedYAML, envVars map[string]string, flags FlagOverrides) (EffectiveConfig, error) {
	return LoadConfigLayers(nil, userYAML, envVars, flags)
}

// LoadConfigLayers loads and merges configuration in precedence order:
// shipped defaults → system YAML → user YAML → AGENTELEGRAPH__* env → CLI flags.
func LoadConfigLayers(
	systemYAML *NamedYAML,
	userYAML *NamedYAML,
	envVars map[string]string,
	flags FlagOverrides,
) (EffectiveConfig, error) {
	merged, err := parseYAMLMap(agentelegraph.DefaultsYAML, "defaults")
	if err != nil {
		return EffectiveConfig{}, err
	}

	if systemYAML != nil {
		sysMap, err := parseYAMLMap([]byte(systemYAML.YAML), systemYAML.Label)
		if err != nil {
			return EffectiveConfig{}, err
		}
		mergeMaps(merged, sysMap)
	}

	if userYAML != nil {
		userMap, err := parseYAMLMap([]byte(userYAML.YAML), userYAML.Label)
		if err != nil {
			return EffectiveConfig{}, err
		}
		mergeMaps(merged, userMap)
	}

	if err := applyEnvOverrides(merged, envVars); err != nil {
		return EffectiveConfig{}, err
	}

	applyFlagOverrides(merged, flags)

	schema, err := compiledConfigSchema()
	if err != nil {
		return EffectiveConfig{}, err
	}
	if err := schema.Validate(merged); err != nil {
		return EffectiveConfig{}, &ConfigError{
			Reason: "configuration failed Draft 2020-12 schema validation",
			Cause:  err,
		}
	}

	cfg, err := decodeAppConfig(merged)
	if err != nil {
		return EffectiveConfig{}, err
	}

	if err := ValidateConfig(cfg); err != nil {
		return EffectiveConfig{}, err
	}
	return EffectiveConfig{Config: cfg}, nil
}

// DefaultUserConfigPath resolves $XDG_CONFIG_HOME/agentelegraph/config.yaml (or ~/.config/agentelegraph/config.yaml).
func DefaultUserConfigPath(homeDir string, lookupEnv func(string) (string, bool)) (string, error) {
	if xdg, ok := lookupEnv("XDG_CONFIG_HOME"); ok && strings.TrimSpace(xdg) != "" {
		return filepath.Join(xdg, AppName, "config.yaml"), nil
	}
	if homeDir == "" {
		var err error
		homeDir, err = os.UserHomeDir()
		if err != nil {
			return "", &ConfigError{Reason: "failed to determine user home directory", Cause: err}
		}
	}
	return filepath.Join(homeDir, ".config", AppName, "config.yaml"), nil
}

// LoadFromEnvironment reads optional system and user YAML files from disk plus os.Environ().
func LoadFromEnvironment(explicitUserConfigPath *string, flags FlagOverrides) (EffectiveConfig, error) {
	envVars := map[string]string{}
	for _, entry := range os.Environ() {
		if k, v, ok := strings.Cut(entry, "="); ok {
			envVars[k] = v
		}
	}

	sysPath := DefaultSystemConfigPath
	sysRequired := false
	if flags.SystemConfig != nil && strings.TrimSpace(*flags.SystemConfig) != "" {
		sysPath = *flags.SystemConfig
		sysRequired = true
	} else if envSys, ok := envVars[SystemConfigEnvVar]; ok && strings.TrimSpace(envSys) != "" {
		sysPath = envSys
		sysRequired = true
	}
	sysYAML, err := readOptionalYAMLFile(sysPath, "system: "+sysPath, sysRequired)
	if err != nil {
		return EffectiveConfig{}, err
	}

	var userPath string
	userRequired := false
	if explicitUserConfigPath != nil {
		userPath = *explicitUserConfigPath
		userRequired = true
	} else {
		var err error
		userPath, err = DefaultUserConfigPath("", func(k string) (string, bool) {
			v, ok := envVars[k]
			return v, ok
		})
		if err != nil {
			return EffectiveConfig{}, err
		}
	}
	userYAML, err := readOptionalYAMLFile(userPath, "user: "+userPath, userRequired)
	if err != nil {
		return EffectiveConfig{}, err
	}

	return LoadConfigLayers(sysYAML, userYAML, envVars, flags)
}

func readOptionalYAMLFile(path, label string, required bool) (*NamedYAML, error) {
	data, err := os.ReadFile(path)
	if err != nil {
		if !required && errors.Is(err, os.ErrNotExist) {
			return nil, nil
		}
		return nil, &ConfigError{Reason: fmt.Sprintf("failed to read config file %s", path), Cause: err}
	}
	return &NamedYAML{Label: label, YAML: string(data)}, nil
}

func parseYAMLMap(raw []byte, label string) (map[string]any, error) {
	var doc any
	if err := yaml.Unmarshal(raw, &doc); err != nil {
		return nil, &ConfigError{Reason: fmt.Sprintf("failed to parse YAML from %s", label), Cause: err}
	}
	if doc == nil {
		return map[string]any{}, nil
	}
	normalized := normalizeYAMLValue(doc)
	asMap, ok := normalized.(map[string]any)
	if !ok {
		return nil, &ConfigError{Reason: fmt.Sprintf("root YAML document in %s must be a mapping", label)}
	}
	return asMap, nil
}

// normalizeYAMLValue converts yaml.v3 decoded structures into JSON-schema-compatible values.
func normalizeYAMLValue(v any) any {
	switch typed := v.(type) {
	case map[string]any:
		out := make(map[string]any, len(typed))
		for k, val := range typed {
			out[k] = normalizeYAMLValue(val)
		}
		return out
	case map[any]any:
		out := make(map[string]any, len(typed))
		for k, val := range typed {
			out[fmt.Sprint(k)] = normalizeYAMLValue(val)
		}
		return out
	case []any:
		out := make([]any, len(typed))
		for i, val := range typed {
			out[i] = normalizeYAMLValue(val)
		}
		return out
	default:
		return typed
	}
}

func mergeMaps(dst, src map[string]any) {
	for k, v := range src {
		srcMap, srcIsMap := v.(map[string]any)
		dstMap, dstIsMap := dst[k].(map[string]any)
		if srcIsMap && dstIsMap {
			mergeMaps(dstMap, srcMap)
			continue
		}
		dst[k] = deepCopyAny(v)
	}
}

func applyEnvOverrides(dst map[string]any, envVars map[string]string) error {
	if len(envVars) == 0 {
		return nil
	}
	const prefix = "AGENTELEGRAPH__"
	keys := make([]string, 0, len(envVars))
	for k := range envVars {
		if strings.HasPrefix(k, prefix) {
			keys = append(keys, k)
		}
	}
	slices.Sort(keys)

	for _, envKey := range keys {
		rawPath := strings.TrimPrefix(envKey, prefix)
		parts := strings.Split(rawPath, "__")
		if len(parts) == 0 {
			continue
		}
		lowerParts := make([]string, len(parts))
		for i, p := range parts {
			if p == "" {
				return invalidValue(envKey, envVars[envKey], "environment override key contains empty path segment")
			}
			lowerParts[i] = strings.ToLower(p)
		}
		val, err := parseEnvScalarOrYAML(envVars[envKey])
		if err != nil {
			return &ConfigError{
				Key:    envKey,
				Value:  envVars[envKey],
				Reason: "failed to parse environment override value as YAML",
				Cause:  err,
			}
		}
		setNestedValue(dst, lowerParts, val)
	}
	return nil
}

func parseEnvScalarOrYAML(raw string) (any, error) {
	var v any
	if err := yaml.Unmarshal([]byte(raw), &v); err != nil {
		return nil, err
	}
	return normalizeYAMLValue(v), nil
}

func applyFlagOverrides(dst map[string]any, flags FlagOverrides) {
	if flags.Host != nil {
		setNestedValue(dst, []string{"server", "host"}, *flags.Host)
	}
	if flags.Port != nil {
		setNestedValue(dst, []string{"server", "port"}, int(*flags.Port))
	}
	if flags.MCPPath != nil {
		setNestedValue(dst, []string{"server", "mcp_path"}, *flags.MCPPath)
	}
	if flags.StorageBackend != nil {
		setNestedValue(dst, []string{"plugins", "storage", "backend"}, *flags.StorageBackend)
	}
	if flags.TTLSeconds != nil {
		setNestedValue(dst, []string{"sessions", "ttl_seconds"}, *flags.TTLSeconds)
	}
	if flags.LogLevel != nil {
		setNestedValue(dst, []string{"logging", "level"}, *flags.LogLevel)
	}
	if flags.PromptName != nil {
		setNestedValue(dst, []string{"launch", "prompt_name"}, string(*flags.PromptName))
	}
	if flags.ReconnectTimeoutSeconds != nil {
		setNestedValue(dst, []string{"proxy", "reconnect_timeout_seconds"}, *flags.ReconnectTimeoutSeconds)
	}
}

func setNestedValue(dst map[string]any, parts []string, val any) {
	cur := dst
	for i := 0; i < len(parts)-1; i++ {
		seg := parts[i]
		next, ok := cur[seg].(map[string]any)
		if !ok {
			next = map[string]any{}
			cur[seg] = next
		}
		cur = next
	}
	cur[parts[len(parts)-1]] = val
}

func decodeAppConfig(merged map[string]any) (AppConfig, error) {
	rawYAML, err := yaml.Marshal(merged)
	if err != nil {
		return AppConfig{}, &ConfigError{Reason: "failed to marshal merged configuration", Cause: err}
	}
	var cfg AppConfig
	if err := yaml.Unmarshal(rawYAML, &cfg); err != nil {
		return AppConfig{}, &ConfigError{Reason: "failed to decode merged configuration", Cause: err}
	}
	if cfg.Sessions.Identities == nil {
		cfg.Sessions.Identities = map[string]StaticIdentityConfig{}
	}
	if cfg.Federation.Peers == nil {
		cfg.Federation.Peers = map[string]FederationPeerConfig{}
	}
	if cfg.Plugins.Storage.Backends == nil {
		cfg.Plugins.Storage.Backends = map[string]StorageBackendConfig{}
	}
	if cfg.Plugins.Multiplexer.Plugins == nil {
		cfg.Plugins.Multiplexer.Plugins = map[string]MultiplexerPluginConfig{}
	}
	if cfg.Storage.Archive.Rules == nil {
		cfg.Storage.Archive.Rules = []ArchiveRetentionRuleConfig{}
	}

	// Hydrate StorageBackendConfig.RawOptions from merged map.
	if pluginsMap, ok := merged["plugins"].(map[string]any); ok {
		if storageMap, ok := pluginsMap["storage"].(map[string]any); ok {
			if backendsMap, ok := storageMap["backends"].(map[string]any); ok {
				for alias, rawBackend := range backendsMap {
					bMap, ok := rawBackend.(map[string]any)
					if !ok {
						continue
					}
					backend := cfg.Plugins.Storage.Backends[alias]
					if optMap, ok := bMap["options"].(map[string]any); ok {
						backend.RawOptions = deepCopyMap(optMap)
					}
					cfg.Plugins.Storage.Backends[alias] = backend
				}
			}
		}
	}

	return cfg, nil
}

func deepCopyMap(m map[string]any) map[string]any {
	out := make(map[string]any, len(m))
	for k, v := range m {
		out[k] = deepCopyAny(v)
	}
	return out
}

func deepCopyAny(v any) any {
	switch typed := v.(type) {
	case map[string]any:
		return deepCopyMap(typed)
	case []any:
		out := make([]any, len(typed))
		for i, elem := range typed {
			out[i] = deepCopyAny(elem)
		}
		return out
	default:
		return typed
	}
}
