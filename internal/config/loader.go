package config

import (
	"errors"
	"fmt"
	"maps"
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

type layerRank int

const (
	rankDefaults layerRank = iota
	rankSystem
	rankUser
	rankEnv
	rankFlag
)

type keyProvenance struct {
	rank  layerRank
	label string
}

var (
	compiledSchemaOnce sync.Once
	compiledSchema     *jsonschema.Schema
	compiledSchemaErr  error
)

func mergedSchema() (*jsonschema.Schema, error) {
	compiledSchemaOnce.Do(func() {
		baseDoc, err := parseYAMLMap(agentelegraph.SchemaYAML, "embedded config/schema.yaml")
		if err != nil {
			compiledSchemaErr = err
			return
		}
		extDoc, err := parseYAMLMap(agentelegraph.GoExtensionsSchemaYAML, "embedded config/go-extensions.schema.yaml")
		if err != nil {
			compiledSchemaErr = err
			return
		}
		merged := mergeSchemaDocs(baseDoc, extDoc)
		compiler := jsonschema.NewCompiler()
		const schemaURL = "https://agentelegraph.local/schema.json"
		if err := compiler.AddResource(schemaURL, merged); err != nil {
			compiledSchemaErr = &ConfigError{Reason: "failed to add merged JSON schema resource", Cause: err}
			return
		}
		compiledSchema, compiledSchemaErr = compiler.Compile(schemaURL)
		if compiledSchemaErr != nil {
			compiledSchemaErr = &ConfigError{Reason: "failed to compile merged Draft 2020-12 JSON schema", Cause: compiledSchemaErr}
		}
	})
	return compiledSchema, compiledSchemaErr
}

// mergeSchemaDocs merges Go coexistence schema properties and $defs onto config/schema.yaml
// without mutating either input map. When both schemas define the same $defs.<Name> object,
// their `properties` maps are deep-merged so base fields and `additionalProperties: false`
// are preserved.
func mergeSchemaDocs(base, ext map[string]any) map[string]any {
	out := deepCopyMap(base)
	if extProps, ok := ext["properties"].(map[string]any); ok {
		baseProps, _ := out["properties"].(map[string]any)
		if baseProps == nil {
			baseProps = map[string]any{}
		}
		for k, v := range extProps {
			baseProps[k] = deepCopyAny(v)
		}
		out["properties"] = baseProps
	}
	if extDefs, ok := ext["$defs"].(map[string]any); ok {
		baseDefs, _ := out["$defs"].(map[string]any)
		if baseDefs == nil {
			baseDefs = map[string]any{}
		}
		for k, v := range extDefs {
			extDef, extIsMap := v.(map[string]any)
			baseDef, baseIsMap := baseDefs[k].(map[string]any)
			if extIsMap && baseIsMap {
				baseDefs[k] = mergeSchemaDef(baseDef, extDef)
				continue
			}
			baseDefs[k] = deepCopyAny(v)
		}
		out["$defs"] = baseDefs
	}
	return out
}

func mergeSchemaDef(baseDef, extDef map[string]any) map[string]any {
	out := deepCopyMap(baseDef)
	for k, v := range extDef {
		if k == "properties" {
			extProps, extIsMap := v.(map[string]any)
			baseProps, baseIsMap := out["properties"].(map[string]any)
			if extIsMap && baseIsMap {
				for pk, pv := range extProps {
					baseProps[pk] = deepCopyAny(pv)
				}
				out["properties"] = baseProps
				continue
			}
		}
		out[k] = deepCopyAny(v)
	}
	return out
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
// shipped defaults (+ go-extensions) → system YAML → user YAML → AGENTELEGRAPH__* env → CLI flags.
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
	provenance := map[string]keyProvenance{}
	recordProvenance(merged, "", keyProvenance{rank: rankDefaults, label: "defaults"}, provenance)

	extDefaults, err := parseYAMLMap(agentelegraph.GoExtensionsYAML, "go-extensions")
	if err != nil {
		return EffectiveConfig{}, err
	}
	if len(extDefaults) > 0 {
		mergeMaps(merged, extDefaults, "", keyProvenance{rank: rankDefaults, label: "go-extensions"}, provenance)
	}

	if systemYAML != nil {
		sysMap, err := parseYAMLMap([]byte(systemYAML.YAML), systemYAML.Label)
		if err != nil {
			return EffectiveConfig{}, err
		}
		mergeMaps(merged, sysMap, "", keyProvenance{rank: rankSystem, label: systemYAML.Label}, provenance)
	}

	if userYAML != nil {
		userMap, err := parseYAMLMap([]byte(userYAML.YAML), userYAML.Label)
		if err != nil {
			return EffectiveConfig{}, err
		}
		mergeMaps(merged, userMap, "", keyProvenance{rank: rankUser, label: userYAML.Label}, provenance)
	}

	if err := applyEnvOverrides(merged, envVars, provenance); err != nil {
		return EffectiveConfig{}, err
	}

	applyFlagOverrides(merged, flags, provenance)

	schema, err := mergedSchema()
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

	bridged, warnings := bridgeLegacyKeys(cfg, provenance, flags)
	if err := ValidateConfig(bridged); err != nil {
		return EffectiveConfig{}, err
	}
	return EffectiveConfig{Config: bridged, Warnings: warnings}, nil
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

func recordProvenance(m map[string]any, prefix string, prov keyProvenance, out map[string]keyProvenance) {
	for k, v := range m {
		path := k
		if prefix != "" {
			path = prefix + "." + k
		}
		out[path] = prov
		if sub, ok := v.(map[string]any); ok {
			recordProvenance(sub, path, prov, out)
		}
	}
}

func mergeMaps(dst, src map[string]any, prefix string, prov keyProvenance, out map[string]keyProvenance) {
	for k, v := range src {
		path := k
		if prefix != "" {
			path = prefix + "." + k
		}
		srcMap, srcIsMap := v.(map[string]any)
		dstMap, dstIsMap := dst[k].(map[string]any)
		if srcIsMap && dstIsMap {
			out[path] = prov
			mergeMaps(dstMap, srcMap, path, prov, out)
			continue
		}
		dst[k] = deepCopyAny(v)
		out[path] = prov
		if srcIsMap {
			recordProvenance(srcMap, path, prov, out)
		}
	}
}

func applyEnvOverrides(dst map[string]any, envVars map[string]string, provenance map[string]keyProvenance) error {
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
		setNestedValue(dst, lowerParts, val, keyProvenance{rank: rankEnv, label: "env: " + envKey}, provenance)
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

func applyFlagOverrides(dst map[string]any, flags FlagOverrides, provenance map[string]keyProvenance) {
	setFlag := func(path []string, flagName string, val any) {
		setNestedValue(dst, path, val, keyProvenance{rank: rankFlag, label: "cli: " + flagName}, provenance)
	}
	if flags.Host != nil {
		setFlag([]string{"server", "host"}, "--host", *flags.Host)
	}
	if flags.Port != nil {
		setFlag([]string{"server", "port"}, "--port", int(*flags.Port))
	}
	if flags.MCPPath != nil {
		setFlag([]string{"server", "mcp_path"}, "--mcp-path", *flags.MCPPath)
	}
	if flags.StorageBackend != nil {
		setFlag([]string{"plugins", "storage", "backend"}, "--storage-backend", *flags.StorageBackend)
	}
	if flags.DBPath != nil {
		setFlag([]string{"plugins", "storage", "backends", "sqlite", "options", "db_path"}, "--db-path", *flags.DBPath)
		rawDBPath := strings.TrimSpace(*flags.DBPath)
		if rawDBPath != "" && rawDBPath != ":memory:" {
			bboltProv, hasBboltProv := provenance["storage.bbolt_path"]
			bboltIsDefault := !hasBboltProv || bboltProv.rank == rankDefaults
			autoMigrate := false
			if storageMap, ok := dst["storage"].(map[string]any); ok {
				if v, ok := storageMap["auto_migrate_sqlite"].(bool); ok {
					autoMigrate = v
				}
			}
			if bboltIsDefault && !autoMigrate {
				setFlag([]string{"storage", "bbolt_path"}, "--db-path", *flags.DBPath)
			}
		}
	}
	if flags.TTLSeconds != nil {
		setFlag([]string{"sessions", "ttl_seconds"}, "--ttl-seconds", *flags.TTLSeconds)
	}
	if flags.LogLevel != nil {
		setFlag([]string{"logging", "level"}, "--log-level", *flags.LogLevel)
	}
	if flags.PromptName != nil {
		setFlag([]string{"launch", "prompt_name"}, "--prompt-name", string(*flags.PromptName))
	}
	if flags.ReconnectTimeoutSeconds != nil {
		setFlag([]string{"proxy", "reconnect_timeout_seconds"}, "--reconnect-timeout-seconds", *flags.ReconnectTimeoutSeconds)
	}
}

func setNestedValue(dst map[string]any, parts []string, val any, prov keyProvenance, provenance map[string]keyProvenance) {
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
	dotted := strings.Join(parts, ".")
	provenance[dotted] = prov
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

	// Hydrate StorageBackendConfig.SqliteOptions vs RawOptions from merged map.
	if pluginsMap, ok := merged["plugins"].(map[string]any); ok {
		if storageMap, ok := pluginsMap["storage"].(map[string]any); ok {
			if backendsMap, ok := storageMap["backends"].(map[string]any); ok {
				for alias, rawBackend := range backendsMap {
					bMap, ok := rawBackend.(map[string]any)
					if !ok {
						continue
					}
					backend := cfg.Plugins.Storage.Backends[alias]
					switch backend.Kind {
					case "sqlite":
						if optMap, ok := bMap["options"].(map[string]any); ok {
							optYAML, err := yaml.Marshal(optMap)
							if err != nil {
								return AppConfig{}, &ConfigError{Reason: "failed to marshal sqlite options", Cause: err}
							}
							opts := SqliteBackendOptions{Synchronous: SqliteSynchronousFull}
							if err := yaml.Unmarshal(optYAML, &opts); err != nil {
								return AppConfig{}, &ConfigError{Reason: "failed to decode sqlite options", Cause: err}
							}
							backend.SqliteOptions = &opts
						}
					case "external":
						if optMap, ok := bMap["options"].(map[string]any); ok {
							backend.RawOptions = deepCopyMap(optMap)
						}
						backend.SqliteOptions = nil
					}
					cfg.Plugins.Storage.Backends[alias] = backend
				}
			}
		}
	}

	return cfg, nil
}

type legacyMapping struct {
	legacyPath    string
	canonicalPath string
	isStorage     bool
	applyLegacy   func(cfg *AppConfig) string
	applyCanon    func(cfg *AppConfig, flags FlagOverrides)
}

var legacyMappings = []legacyMapping{
	{
		legacyPath:    "storage.db_path",
		canonicalPath: "plugins.storage.backends.sqlite.options.db_path",
		isStorage:     true,
		applyLegacy: func(cfg *AppConfig) string {
			b, ok := cfg.Plugins.Storage.Backends["sqlite"]
			if !ok {
				return "not applied because `plugins.storage.backends.sqlite` is not defined"
			}
			if b.Kind != "sqlite" || b.SqliteOptions == nil {
				return "not applied because `plugins.storage.backends.sqlite` is overridden with `kind: external`"
			}
			opts := *b.SqliteOptions
			opts.DBPath = cfg.Storage.DBPath
			b.SqliteOptions = &opts
			cfg.Plugins.Storage.Backends["sqlite"] = b
			return ""
		},
		applyCanon: func(cfg *AppConfig, flags FlagOverrides) {
			if opts := activeOrDefaultSqliteOptions(*cfg); opts != nil {
				cfg.Storage.DBPath = opts.DBPath
			} else if flags.DBPath != nil {
				cfg.Storage.DBPath = *flags.DBPath
			}
		},
	},
	{
		legacyPath:    "storage.busy_timeout_ms",
		canonicalPath: "plugins.storage.backends.sqlite.options.busy_timeout_ms",
		isStorage:     true,
		applyLegacy: func(cfg *AppConfig) string {
			b, ok := cfg.Plugins.Storage.Backends["sqlite"]
			if !ok {
				return "not applied because `plugins.storage.backends.sqlite` is not defined"
			}
			if b.Kind != "sqlite" || b.SqliteOptions == nil {
				return "not applied because `plugins.storage.backends.sqlite` is overridden with `kind: external`"
			}
			opts := *b.SqliteOptions
			opts.BusyTimeoutMs = cfg.Storage.BusyTimeoutMs
			b.SqliteOptions = &opts
			cfg.Plugins.Storage.Backends["sqlite"] = b
			return ""
		},
		applyCanon: func(cfg *AppConfig, _ FlagOverrides) {
			if opts := activeOrDefaultSqliteOptions(*cfg); opts != nil {
				cfg.Storage.BusyTimeoutMs = opts.BusyTimeoutMs
			}
		},
	},
	{
		legacyPath:    "storage.synchronous",
		canonicalPath: "plugins.storage.backends.sqlite.options.synchronous",
		isStorage:     true,
		applyLegacy: func(cfg *AppConfig) string {
			b, ok := cfg.Plugins.Storage.Backends["sqlite"]
			if !ok {
				return "not applied because `plugins.storage.backends.sqlite` is not defined"
			}
			if b.Kind != "sqlite" || b.SqliteOptions == nil {
				return "not applied because `plugins.storage.backends.sqlite` is overridden with `kind: external`"
			}
			opts := *b.SqliteOptions
			opts.Synchronous = cfg.Storage.Synchronous
			b.SqliteOptions = &opts
			cfg.Plugins.Storage.Backends["sqlite"] = b
			return ""
		},
		applyCanon: func(cfg *AppConfig, _ FlagOverrides) {
			if opts := activeOrDefaultSqliteOptions(*cfg); opts != nil {
				cfg.Storage.Synchronous = opts.Synchronous
			}
		},
	},
	{
		legacyPath:    "launch.sync_mux_title",
		canonicalPath: "plugins.multiplexer.sync_title",
		isStorage:     false,
		applyLegacy: func(cfg *AppConfig) string {
			cfg.Plugins.Multiplexer.SyncTitle = cfg.Launch.SyncMuxTitle
			return ""
		},
		applyCanon: func(cfg *AppConfig, _ FlagOverrides) {
			cfg.Launch.SyncMuxTitle = cfg.Plugins.Multiplexer.SyncTitle
		},
	},
}

func activeOrDefaultSqliteOptions(cfg AppConfig) *SqliteBackendOptions {
	if b, ok := cfg.Plugins.Storage.Backends[cfg.Plugins.Storage.Backend]; ok && b.Kind == "sqlite" && b.SqliteOptions != nil {
		return b.SqliteOptions
	}
	if b, ok := cfg.Plugins.Storage.Backends["sqlite"]; ok && b.Kind == "sqlite" && b.SqliteOptions != nil {
		return b.SqliteOptions
	}
	return nil
}

func bridgeLegacyKeys(cfg AppConfig, provenance map[string]keyProvenance, flags FlagOverrides) (AppConfig, []ConfigWarning) {
	out := cfg
	out.Plugins.Storage.Backends = make(map[string]StorageBackendConfig, len(cfg.Plugins.Storage.Backends))
	maps.Copy(out.Plugins.Storage.Backends, cfg.Plugins.Storage.Backends)

	var warnings []ConfigWarning
	for _, m := range legacyMappings {
		legacyProv := provenance[m.legacyPath]
		canonProv := provenance[m.canonicalPath]
		var detail string
		if legacyProv.rank > canonProv.rank {
			detail = m.applyLegacy(&out)
		} else {
			m.applyCanon(&out, flags)
		}
		if legacyProv.rank > rankDefaults {
			if detail == "" && m.isStorage {
				if active, ok := out.Plugins.Storage.Backends[out.Plugins.Storage.Backend]; ok && active.Kind == "external" {
					detail = fmt.Sprintf("active storage backend `%s` has `kind: external`, so SQLite-specific settings are not applied to it", out.Plugins.Storage.Backend)
				}
			}
			warnings = append(warnings, ConfigWarning{
				LegacyKey:    m.legacyPath,
				CanonicalKey: m.canonicalPath,
				Source:       legacyProv.label,
				Detail:       detail,
			})
		}
	}
	return out, warnings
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
