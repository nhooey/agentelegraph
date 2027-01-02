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
	compiledSchemaDoc  map[string]any
	compiledSchemaErr  error
)

func loadConfigSchema() (*jsonschema.Schema, map[string]any, error) {
	compiledSchemaOnce.Do(func() {
		doc, err := parseYAMLMap(agentelegraph.SchemaYAML, "embedded config/schema.yaml")
		if err != nil {
			compiledSchemaErr = err
			return
		}
		compiledSchemaDoc = doc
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
	return compiledSchema, compiledSchemaDoc, compiledSchemaErr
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

	schema, schemaDoc, err := loadConfigSchema()
	if err != nil {
		return EffectiveConfig{}, err
	}

	if err := applyEnvOverrides(merged, envVars, schemaDoc); err != nil {
		return EffectiveConfig{}, err
	}

	applyFlagOverrides(merged, flags)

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
	if flags.SystemConfig != nil {
		if strings.TrimSpace(*flags.SystemConfig) == "" {
			return EffectiveConfig{}, invalidValue("--system-config", *flags.SystemConfig, "must not be empty")
		}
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
		if strings.TrimSpace(*explicitUserConfigPath) == "" {
			return EffectiveConfig{}, invalidValue("--config", *explicitUserConfigPath, "must not be empty")
		}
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

type envScalarKind int

const (
	envScalarYAML envScalarKind = iota
	envScalarString
	envScalarNullableString
)

func derefSchemaNode(defs map[string]any, node map[string]any) map[string]any {
	for range 8 {
		ref, ok := node["$ref"].(string)
		if !ok {
			return node
		}
		name, ok := strings.CutPrefix(ref, "#/$defs/")
		if !ok {
			return node
		}
		target, ok := defs[name].(map[string]any)
		if !ok {
			return node
		}
		node = target
	}
	return node
}

func classifySchemaNodeKind(defs map[string]any, node map[string]any) envScalarKind {
	node = derefSchemaNode(defs, node)
	switch t := node["type"].(type) {
	case string:
		if t == "string" {
			return envScalarString
		}
		return envScalarYAML
	case []any:
		hasString := false
		hasNull := false
		for _, elem := range t {
			s, _ := elem.(string)
			switch s {
			case "string":
				hasString = true
			case "null":
				hasNull = true
			default:
				return envScalarYAML
			}
		}
		if hasString && hasNull {
			return envScalarNullableString
		}
		if hasString {
			return envScalarString
		}
		return envScalarYAML
	}
	for _, key := range []string{"oneOf", "anyOf"} {
		branches, ok := node[key].([]any)
		if !ok || len(branches) == 0 {
			continue
		}
		hasString := false
		hasNull := false
		allStringOrNull := true
		for _, rawBranch := range branches {
			branchMap, ok := rawBranch.(map[string]any)
			if !ok {
				allStringOrNull = false
				break
			}
			switch classifySchemaNodeKind(defs, branchMap) {
			case envScalarString:
				hasString = true
			case envScalarNullableString:
				hasString = true
				hasNull = true
			default:
				if bType, _ := derefSchemaNode(defs, branchMap)["type"].(string); bType == "null" {
					hasNull = true
				} else {
					allStringOrNull = false
				}
			}
		}
		if allStringOrNull && hasString {
			if hasNull {
				return envScalarNullableString
			}
			return envScalarString
		}
	}
	return envScalarYAML
}

func lookupSchemaEnvKind(schemaDoc map[string]any, path []string) envScalarKind {
	if schemaDoc == nil || len(path) == 0 {
		return envScalarYAML
	}
	defs, _ := schemaDoc["$defs"].(map[string]any)
	cur := schemaDoc
	for _, seg := range path {
		cur = derefSchemaNode(defs, cur)
		if props, ok := cur["properties"].(map[string]any); ok {
			if child, exists := props[seg].(map[string]any); exists {
				cur = child
				continue
			}
		}
		if addl, ok := cur["additionalProperties"].(map[string]any); ok {
			cur = addl
			continue
		}
		return envScalarYAML
	}
	return classifySchemaNodeKind(defs, cur)
}

func applyEnvOverrides(dst map[string]any, envVars map[string]string, schemaDoc map[string]any) error {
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
		kind := lookupSchemaEnvKind(schemaDoc, lowerParts)
		val, err := parseEnvScalarOrYAML(envVars[envKey], kind)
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

func parseEnvScalarOrYAML(raw string, kind envScalarKind) (any, error) {
	switch kind {
	case envScalarString:
		return raw, nil
	case envScalarNullableString:
		if raw == "null" || raw == "~" {
			return nil, nil
		}
		return raw, nil
	default:
		var v any
		if err := yaml.Unmarshal([]byte(raw), &v); err != nil {
			return nil, err
		}
		return normalizeYAMLValue(v), nil
	}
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
	if cfg.Storage.Archive.Rules == nil {
		cfg.Storage.Archive.Rules = []ArchiveRetentionRuleConfig{}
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
