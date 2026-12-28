package config_test

import (
	"errors"
	"os"
	"strings"
	"testing"

	"github.com/nhooey/agentelegraph/internal/config"
)

func TestLoadShippedDefaultsValidatesCleanly(t *testing.T) {
	eff, err := config.LoadShippedDefaults()
	if err != nil {
		t.Fatalf("LoadShippedDefaults failed: %v", err)
	}
	if eff.Config.Server.Host != "127.0.0.1" || eff.Config.Server.Port != 7337 || eff.Config.Server.MCPPath != "/mcp" {
		t.Fatalf("unexpected default server config: %+v", eff.Config.Server)
	}
	if eff.Config.Federation.Mode != config.FederationModeDisabled {
		t.Fatalf("expected default federation mode disabled, got %q", eff.Config.Federation.Mode)
	}
	if eff.Config.EventLog.Enabled || eff.Config.EventLog.IncludeBody {
		t.Fatalf("expected event_log disabled and include_body false by default: %+v", eff.Config.EventLog)
	}
	if eff.Config.EventLog.Durability != config.EventLogDurabilityBestEffort {
		t.Fatalf("expected default event_log.durability best_effort, got %q", eff.Config.EventLog.Durability)
	}
	if eff.Config.EventLog.Sinks.File.Enabled || eff.Config.EventLog.Sinks.Stdout.Enabled || eff.Config.EventLog.Sinks.NATS.Enabled {
		t.Fatalf("expected all event_log sinks disabled by default: %+v", eff.Config.EventLog.Sinks)
	}
	if eff.Config.EventLog.Sinks.NATS.Stream != "AG_EVENTS" {
		t.Fatalf("expected default event_log.sinks.nats.stream AG_EVENTS, got %q", eff.Config.EventLog.Sinks.NATS.Stream)
	}
	if len(eff.Warnings) != 0 {
		t.Fatalf("expected zero warnings on shipped defaults, got %+v", eff.Warnings)
	}
}

func TestLayeredPrecedenceAndLegacyBridging(t *testing.T) {
	sys := &config.NamedYAML{
		Label: "system: /etc/agentelegraph/config.yaml",
		YAML: `
server:
  port: 7400
sessions:
  ttl_seconds: 1200
`,
	}
	user := &config.NamedYAML{
		Label: "user: ~/.config/agentelegraph/config.yaml",
		YAML: `
server:
  port: 7500
storage:
  db_path: "/tmp/custom-legacy.sqlite3"
`,
	}
	env := map[string]string{
		"AGENTELEGRAPH__SERVER__PORT": "7600",
	}
	flagPort := uint16(7700)
	eff, err := config.LoadConfigLayers(sys, user, env, config.FlagOverrides{Port: &flagPort})
	if err != nil {
		t.Fatalf("LoadConfigLayers failed: %v", err)
	}
	if eff.Config.Server.Port != 7700 {
		t.Fatalf("CLI flag port should win: got %d", eff.Config.Server.Port)
	}
	if eff.Config.Sessions.TTLSeconds != 1200 {
		t.Fatalf("system ttl_seconds should persist: got %d", eff.Config.Sessions.TTLSeconds)
	}
	sqliteBackend := eff.Config.Plugins.Storage.Backends["sqlite"]
	if sqliteBackend.SqliteOptions == nil || sqliteBackend.SqliteOptions.DBPath != "/tmp/custom-legacy.sqlite3" {
		t.Fatalf("legacy storage.db_path should bridge to plugins.storage.backends.sqlite.options.db_path: %+v", sqliteBackend)
	}
	if len(eff.Warnings) != 1 || eff.Warnings[0].LegacyKey != "storage.db_path" {
		t.Fatalf("expected deprecation warning for storage.db_path, got %+v", eff.Warnings)
	}
}

func TestSchemaRejectsUnknownKeysAndInvalidTypes(t *testing.T) {
	cases := []struct {
		name string
		yaml string
	}{
		{
			name: "unknown top-level key",
			yaml: "totally_unknown_key: true\n",
		},
		{
			name: "unknown nested server key",
			yaml: "server:\n  bogus_option: 42\n",
		},
		{
			name: "invalid port zero",
			yaml: "server:\n  port: 0\n",
		},
		{
			name: "conflicting static identity secret sources",
			yaml: `
sessions:
  identities:
    bot-1:
      secret_env: BOT_SECRET
      secret_file: /tmp/bot.secret
`,
		},
		{
			name: "missing static identity secret source",
			yaml: `
sessions:
  identities:
    bot-1:
      description: "no secret"
`,
		},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			_, err := config.LoadConfig(&config.NamedYAML{Label: "test", YAML: tc.yaml}, nil, config.FlagOverrides{})
			if err == nil {
				t.Fatalf("expected schema/validation error for %s", tc.name)
			}
		})
	}
}

func TestSemanticValidationRules(t *testing.T) {
	cases := []struct {
		name       string
		yaml       string
		wantSubstr string
		forbidSub  string
	}{
		{
			name:       "reserved mcp_path",
			yaml:       "server:\n  mcp_path: \"/healthz\"\n",
			wantSubstr: "reserved broker route prefix",
		},
		{
			name:       "invalid server host",
			yaml:       "server:\n  host: \"not-an-ip\"\n",
			wantSubstr: "valid IPv4 or IPv6",
		},
		{
			name:       "federation peer mode requires node.id",
			yaml:       "federation:\n  mode: peer\n",
			wantSubstr: "node.id",
		},
		{
			name: "peer URL with embedded credentials redacts secret in error",
			yaml: `
node:
  id: laptop-1
federation:
  mode: peer
  peers:
    laptop-2:
      url: "https://alice:top-secret-pass@laptop-2.tailnet:7337"
      secret_env: PEER_SECRET
`,
			wantSubstr: "embedded username or password",
			forbidSub:  "top-secret-pass",
		},
		{
			name: "invalid policy selector",
			yaml: `
policy:
  grants:
    - from: ["role:bad*role"]
      to: ["*"]
`,
			wantSubstr: "wildcard",
		},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			_, err := config.LoadConfig(&config.NamedYAML{Label: "test", YAML: tc.yaml}, nil, config.FlagOverrides{})
			if err == nil {
				t.Fatalf("expected validation error for %s", tc.name)
			}
			if !strings.Contains(err.Error(), tc.wantSubstr) {
				t.Fatalf("error %q does not contain %q", err.Error(), tc.wantSubstr)
			}
			if tc.forbidSub != "" && strings.Contains(err.Error(), tc.forbidSub) {
				t.Fatalf("error %q leaked forbidden secret %q", err.Error(), tc.forbidSub)
			}
		})
	}
}

func TestSecretSourceExclusivityAndResolution(t *testing.T) {
	envName := "PEER_TOKEN"
	filePath := "~/.config/peer.token"

	if _, err := config.SecretSourceFromRequiredPair(nil, nil); err == nil {
		t.Fatalf("expected missing secret source error")
	}
	if _, err := config.SecretSourceFromOptionalPair(&envName, &filePath); err == nil {
		t.Fatalf("expected conflicting secret source error")
	}

	envSrc, err := config.ParseEnvSecretSource(envName)
	if err != nil {
		t.Fatalf("ParseEnvSecretSource: %v", err)
	}
	sec, err := envSrc.ResolveWith(
		"/home/tester",
		func(k string) (string, bool) {
			if k == envName {
				return "  env-secret-value\r\n", true
			}
			return "", false
		},
		func(string) (string, error) { return "", os.ErrNotExist },
	)
	if err != nil || sec.Expose() != "env-secret-value" {
		t.Fatalf("env ResolveWith failed: err=%v", err)
	}

	fileSrc, err := config.ParseFileSecretSource(filePath)
	if err != nil {
		t.Fatalf("ParseFileSecretSource: %v", err)
	}
	fileSec, err := fileSrc.ResolveWith(
		"/home/tester",
		func(string) (string, bool) { return "", false },
		func(p string) (string, error) {
			if p == "/home/tester/.config/peer.token" {
				return "file-secret-value\n", nil
			}
			return "", os.ErrNotExist
		},
	)
	if err != nil || fileSec.Expose() != "file-secret-value" {
		t.Fatalf("file ResolveWith failed: err=%v", err)
	}

	// Bad secret with control chars must never leak raw secret bytes in error message.
	_, badErr := fileSrc.ResolveWith(
		"/home/tester",
		func(string) (string, bool) { return "", false },
		func(string) (string, error) { return "secret-prefix\x07secret-suffix", nil },
	)
	if !config.HasSecretResolveCode(badErr, config.SecretResolveInvalidSecret) {
		t.Fatalf("expected InvalidSecret error, got %v", badErr)
	}
	if strings.Contains(badErr.Error(), "secret-prefix") || strings.Contains(badErr.Error(), "secret-suffix") {
		t.Fatalf("ResolveWith error leaked raw secret bytes: %s", badErr.Error())
	}

	_, missErr := envSrc.ResolveWith(
		"",
		func(string) (string, bool) { return "", false },
		func(string) (string, error) { return "", errors.New("unused") },
	)
	if !config.HasSecretResolveCode(missErr, config.SecretResolveMissingEnvVar) {
		t.Fatalf("expected MissingEnvVar error, got %v", missErr)
	}
}

func TestEventLogConfigOverlayAndValidation(t *testing.T) {
	validYAML := `
event_log:
  enabled: true
  include_body: true
  durability: sync_file
  sinks:
    file:
      enabled: true
      path: "/tmp/agentelegraph-events.ndjson"
      max_size_mb: 128
      max_backups: 10
      max_age_days: 14
    stdout:
      enabled: true
    nats:
      enabled: true
      stream: "AG_EVENTS_CUSTOM"
      max_age_hours: 72
      max_bytes: 10485760
`
	eff, err := config.LoadConfig(&config.NamedYAML{Label: "test", YAML: validYAML}, nil, config.FlagOverrides{})
	if err != nil {
		t.Fatalf("valid event_log config failed: %v", err)
	}
	el := eff.Config.EventLog
	if !el.Enabled || !el.IncludeBody || el.Durability != config.EventLogDurabilitySyncFile {
		t.Fatalf("unexpected event_log config: %+v", el)
	}
	if !el.Sinks.File.Enabled || el.Sinks.File.MaxSizeMB != 128 || el.Sinks.File.MaxBackups != 10 || el.Sinks.File.MaxAgeDays != 14 {
		t.Fatalf("unexpected event_log.sinks.file: %+v", el.Sinks.File)
	}
	if !el.Sinks.Stdout.Enabled || !el.Sinks.NATS.Enabled || el.Sinks.NATS.Stream != "AG_EVENTS_CUSTOM" {
		t.Fatalf("unexpected event_log.sinks.{stdout,nats}: %+v", el.Sinks)
	}

	invalidCases := []struct {
		name string
		yaml string
	}{
		{
			name: "unknown event_log key",
			yaml: "event_log:\n  consumer_endpoint: \"http://localhost:8080\"\n",
		},
		{
			name: "invalid durability",
			yaml: "event_log:\n  durability: fsync_always\n",
		},
		{
			name: "zero file max_size_mb",
			yaml: "event_log:\n  sinks:\n    file:\n      max_size_mb: 0\n",
		},
		{
			name: "empty file path",
			yaml: "event_log:\n  sinks:\n    file:\n      path: \"\"\n",
		},
		{
			name: "invalid nats stream name with dot",
			yaml: "event_log:\n  sinks:\n    nats:\n      stream: \"AG.EVENTS\"\n",
		},
		{
			name: "zero nats max_age_hours",
			yaml: "event_log:\n  sinks:\n    nats:\n      max_age_hours: 0\n",
		},
		{
			name: "zero nats max_bytes",
			yaml: "event_log:\n  sinks:\n    nats:\n      max_bytes: 0\n",
		},
	}
	for _, tc := range invalidCases {
		t.Run(tc.name, func(t *testing.T) {
			if _, err := config.LoadConfig(&config.NamedYAML{Label: "test", YAML: tc.yaml}, nil, config.FlagOverrides{}); err == nil {
				t.Fatalf("expected validation error for %s", tc.name)
			}
		})
	}
}
