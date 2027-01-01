package config_test

import (
	"errors"
	"math"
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
	if !eff.Config.Multiplexer.SyncTitle || eff.Config.Multiplexer.Fallback != config.MultiplexerFallbackOsc2 {
		t.Fatalf("unexpected default multiplexer config: %+v", eff.Config.Multiplexer)
	}
}

func TestLayeredPrecedence(t *testing.T) {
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
  bbolt_path: "/tmp/custom-broker.bbolt"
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
	if eff.Config.Storage.BboltPath != "/tmp/custom-broker.bbolt" {
		t.Fatalf("user storage.bbolt_path should persist: got %q", eff.Config.Storage.BboltPath)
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
			name: "removed plugins top-level key rejected",
			yaml: `
plugins:
  storage:
    backend: bbolt
`,
		},
		{
			name: "removed plugins.multiplexer key rejected",
			yaml: `
plugins:
  multiplexer:
    sync_title: false
`,
		},
		{
			name: "invalid multiplexer.fallback rejected",
			yaml: "multiplexer:\n  fallback: invalid\n",
		},
		{
			name: "removed federation peer url rejected",
			yaml: `
node:
  id: laptop-1
federation:
  mode: peer
  peers:
    laptop-2:
      url: "https://laptop-2.tailnet:7337"
      leaf_url: "nats://laptop-2.tailnet:7422"
      secret_env: PEER_SECRET
`,
		},
		{
			name: "federation peer missing required leaf_url rejected",
			yaml: `
node:
  id: laptop-1
federation:
  mode: peer
  peers:
    laptop-2:
      secret_env: PEER_SECRET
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
			name: "peer leaf_url with embedded credentials redacts secret in error",
			yaml: `
node:
  id: laptop-1
federation:
  mode: peer
  peers:
    laptop-2:
      leaf_url: "tls://alice:top-secret-pass@laptop-2.tailnet:7422"
      secret_env: PEER_SECRET
`,
			wantSubstr: "embedded username or password",
			forbidSub:  "top-secret-pass",
		},
		{
			name: "tailscale control_url with embedded credentials redacts secret in error",
			yaml: `
tailscale:
  enabled: true
  control_url: "https://alice:top-secret-ts@headscale.example.internal"
`,
			wantSubstr: "embedded username or password",
			forbidSub:  "top-secret-ts",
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

func TestFederationNATSConfigOverlayAndLeafURL(t *testing.T) {
	effDefaults, err := config.LoadShippedDefaults()
	if err != nil {
		t.Fatalf("LoadShippedDefaults: %v", err)
	}
	natsDef := effDefaults.Config.Federation.NATS
	if natsDef.LeafPort != 7422 || natsDef.MaxBytes != 268435456 || natsDef.DupWindowSeconds != 120 || natsDef.StoreDir == "" {
		t.Fatalf("unexpected default federation.nats: %+v", natsDef)
	}

	validYAML := `
node:
  id: laptop-a
federation:
  mode: peer
  nats:
    leaf_port: 7522
    store_dir: "/tmp/agentelegraph-nats-a"
    max_bytes: 134217728
    dup_window_seconds: 300
  peers:
    laptop-b:
      leaf_url: "nats://laptop-b.tailnet:7522"
      secret_env: PEER_B_SECRET
    laptop-c:
      leaf_url: "nats://[fd7a:115c:a1e0::1]:7522"
      secret_env: PEER_C_SECRET
    relay-1:
      leaf_url: "tls://relay-1.tailnet:7422"
      secret_env: RELAY_SECRET
      trusted_relay: true
      relay_for_nodes: ["laptop-b"]
`
	eff, err := config.LoadConfig(&config.NamedYAML{Label: "test", YAML: validYAML}, nil, config.FlagOverrides{})
	if err != nil {
		t.Fatalf("valid federation.nats config failed: %v", err)
	}
	if eff.Config.Federation.NATS.LeafPort != 7522 {
		t.Fatalf("expected leaf_port 7522, got %d", eff.Config.Federation.NATS.LeafPort)
	}
	if got := eff.Config.Federation.Peers["laptop-b"].LeafURL; got != "nats://laptop-b.tailnet:7522" {
		t.Fatalf("laptop-b leaf_url = %q, want nats://laptop-b.tailnet:7522", got)
	}
	if got := eff.Config.Federation.Peers["laptop-c"].LeafURL; got != "nats://[fd7a:115c:a1e0::1]:7522" {
		t.Fatalf("laptop-c leaf_url = %q, want nats://[fd7a:115c:a1e0::1]:7522", got)
	}
	if got := eff.Config.Federation.Peers["relay-1"].LeafURL; got != "tls://relay-1.tailnet:7422" {
		t.Fatalf("relay-1 leaf_url = %q, want tls://relay-1.tailnet:7422", got)
	}

	invalidCases := []struct {
		name      string
		yaml      string
		forbidSub string
	}{
		{
			name: "leaf_url with embedded credentials",
			yaml: `
node:
  id: laptop-a
federation:
  mode: peer
  peers:
    laptop-b:
      leaf_url: "nats://user:fixture-pass@laptop-b.tailnet:7422"
      secret_env: PEER_B_SECRET
`,
			forbidSub: "fixture-pass",
		},
		{
			name: "leaf_url with query string",
			yaml: `
node:
  id: laptop-a
federation:
  mode: peer
  peers:
    laptop-b:
      leaf_url: "nats://laptop-b.tailnet:7422?foo=bar"
      secret_env: PEER_B_SECRET
`,
		},
		{
			name: "leaf_url with fragment",
			yaml: `
node:
  id: laptop-a
federation:
  mode: peer
  peers:
    laptop-b:
      leaf_url: "nats://laptop-b.tailnet:7422#frag"
      secret_env: PEER_B_SECRET
`,
		},
		{
			name: "leaf_url with http scheme",
			yaml: `
node:
  id: laptop-a
federation:
  mode: peer
  peers:
    laptop-b:
      leaf_url: "http://laptop-b.tailnet:7422"
      secret_env: PEER_B_SECRET
`,
		},
		{
			name: "leaf_url missing port",
			yaml: `
node:
  id: laptop-a
federation:
  mode: peer
  peers:
    laptop-b:
      leaf_url: "nats://laptop-b.tailnet"
      secret_env: PEER_B_SECRET
`,
		},
		{
			name: "unknown federation.nats key",
			yaml: "federation:\n  nats:\n    bogus: 1\n",
		},
		{
			name: "zero federation.nats.leaf_port",
			yaml: "federation:\n  nats:\n    leaf_port: 0\n",
		},
		{
			name: "zero federation.nats.dup_window_seconds",
			yaml: "federation:\n  nats:\n    dup_window_seconds: 0\n",
		},
		{
			name: "removed inert HTTP outbox key rejected",
			yaml: "federation:\n  max_concurrent_peers: 8\n",
		},
	}
	for _, tc := range invalidCases {
		t.Run(tc.name, func(t *testing.T) {
			_, err := config.LoadConfig(&config.NamedYAML{Label: "test", YAML: tc.yaml}, nil, config.FlagOverrides{})
			if err == nil {
				t.Fatalf("expected error for %s", tc.name)
			}
			if tc.forbidSub != "" && strings.Contains(err.Error(), tc.forbidSub) {
				t.Fatalf("error %q leaked forbidden secret %q", err.Error(), tc.forbidSub)
			}
		})
	}
}

func TestMultiplexerConfigAndEnvOverrides(t *testing.T) {
	eff, err := config.LoadConfig(
		&config.NamedYAML{
			Label: "test",
			YAML: `
multiplexer:
  sync_title: false
  fallback: none
`,
		},
		nil,
		config.FlagOverrides{},
	)
	if err != nil {
		t.Fatalf("valid multiplexer config failed: %v", err)
	}
	if eff.Config.Multiplexer.SyncTitle || eff.Config.Multiplexer.Fallback != config.MultiplexerFallbackNone {
		t.Fatalf("unexpected multiplexer config: %+v", eff.Config.Multiplexer)
	}

	effEnv, err := config.LoadConfig(nil, map[string]string{
		"AGENTELEGRAPH__MULTIPLEXER__SYNC_TITLE": "false",
		"AGENTELEGRAPH__MULTIPLEXER__FALLBACK":   "none",
	}, config.FlagOverrides{})
	if err != nil {
		t.Fatalf("multiplexer env overrides failed: %v", err)
	}
	if effEnv.Config.Multiplexer.SyncTitle || effEnv.Config.Multiplexer.Fallback != config.MultiplexerFallbackNone {
		t.Fatalf("unexpected multiplexer env override result: %+v", effEnv.Config.Multiplexer)
	}

	if _, err := config.LoadConfig(nil, map[string]string{
		"AGENTELEGRAPH__PLUGINS__MULTIPLEXER__SYNC_TITLE": "false",
	}, config.FlagOverrides{}); err == nil {
		t.Fatal("expected removed AGENTELEGRAPH__PLUGINS__MULTIPLEXER__SYNC_TITLE env override to fail")
	}
}

func TestEnvScalarSchemaInformedStringPreservation(t *testing.T) {
	sys := &config.NamedYAML{
		Label: "system",
		YAML: `
node:
  id: laptop-sys
sessions:
  identities:
    bot1:
      secret_env: BOT_SECRET
      description: "initial"
`,
	}
	env := map[string]string{
		"AGENTELEGRAPH__DISPLAY__FIELD_CONNECTOR":                "",
		"AGENTELEGRAPH__DISPLAY__GROUP_SEPARATOR":                "  ",
		"AGENTELEGRAPH__SERVER__HOST":                            "::",
		"AGENTELEGRAPH__DISPLAY__SESSION_EMOJI":                  "1234",
		"AGENTELEGRAPH__STORAGE__ARCHIVE__MIN_AGE":               "0",
		"AGENTELEGRAPH__DISPLAY__INBOUND_PREFIX":                 "bot: ",
		"AGENTELEGRAPH__DISPLAY__OUTBOUND_PREFIX":                "null",
		"AGENTELEGRAPH__DISPLAY__SESSIONS_PREFIX":                "~",
		"AGENTELEGRAPH__SESSIONS__IDENTITIES__BOT1__DESCRIPTION": "",
		"AGENTELEGRAPH__SERVER__PORT":                            "7654",
		"AGENTELEGRAPH__SERVER__ALLOWED_HOSTS":                   `["host-a","host-b"]`,
		"AGENTELEGRAPH__MULTIPLEXER__SYNC_TITLE":                 "false",
	}
	eff, err := config.LoadConfigLayers(sys, nil, env, config.FlagOverrides{})
	if err != nil {
		t.Fatalf("schema-informed env overrides failed: %v", err)
	}
	if eff.Config.Display.FieldConnector != "" {
		t.Fatalf("FieldConnector = %q, want empty string", eff.Config.Display.FieldConnector)
	}
	if eff.Config.Display.GroupSeparator != "  " {
		t.Fatalf("GroupSeparator = %q, want two spaces", eff.Config.Display.GroupSeparator)
	}
	if eff.Config.Server.Host != "::" {
		t.Fatalf("Server.Host = %q, want \"::\"", eff.Config.Server.Host)
	}
	if eff.Config.Display.SessionEmoji != "1234" {
		t.Fatalf("SessionEmoji = %q, want \"1234\"", eff.Config.Display.SessionEmoji)
	}
	if eff.Config.Storage.Archive.MinAge != "0" {
		t.Fatalf("Storage.Archive.MinAge = %q, want \"0\"", eff.Config.Storage.Archive.MinAge)
	}
	if eff.Config.Display.InboundPrefix != "bot: " {
		t.Fatalf("InboundPrefix = %q, want \"bot: \"", eff.Config.Display.InboundPrefix)
	}
	if eff.Config.Display.OutboundPrefix != "null" {
		t.Fatalf("OutboundPrefix = %q, want literal \"null\"", eff.Config.Display.OutboundPrefix)
	}
	if eff.Config.Display.SessionsPrefix != "~" {
		t.Fatalf("SessionsPrefix = %q, want literal \"~\"", eff.Config.Display.SessionsPrefix)
	}
	botDesc := eff.Config.Sessions.Identities["bot1"].Description
	if botDesc == nil || *botDesc != "" {
		t.Fatalf("bot1 Description = %v, want pointer to empty string", botDesc)
	}
	if eff.Config.Server.Port != 7654 || eff.Config.Multiplexer.SyncTitle {
		t.Fatalf("non-string YAML env overrides broken: port=%d sync=%v", eff.Config.Server.Port, eff.Config.Multiplexer.SyncTitle)
	}
	if len(eff.Config.Server.AllowedHosts) != 2 || eff.Config.Server.AllowedHosts[0] != "host-a" || eff.Config.Server.AllowedHosts[1] != "host-b" {
		t.Fatalf("AllowedHosts = %v, want [host-a host-b]", eff.Config.Server.AllowedHosts)
	}

	// YAML map override on object-typed schema field parses as mapping.
	mapEnvEff, err := config.LoadConfigLayers(nil, nil, map[string]string{
		"AGENTELEGRAPH__SESSIONS__IDENTITIES": `{"bot2":{"secret_env":"BOT2_SECRET"}}`,
	}, config.FlagOverrides{})
	if err != nil {
		t.Fatalf("YAML map env override failed: %v", err)
	}
	bot2, ok := mapEnvEff.Config.Sessions.Identities["bot2"]
	if !ok || bot2.SecretEnv == nil || *bot2.SecretEnv != "BOT2_SECRET" {
		t.Fatalf("expected bot2 identity from YAML map env override, got %+v", mapEnvEff.Config.Sessions.Identities)
	}

	// Nullable string field preserves numeric string and clears on explicit "null" or "~".
	numNode, err := config.LoadConfigLayers(sys, nil, map[string]string{
		"AGENTELEGRAPH__NODE__ID": "1234",
	}, config.FlagOverrides{})
	if err != nil {
		t.Fatalf("numeric node.id env override failed: %v", err)
	}
	if numNode.Config.Node.ID == nil || *numNode.Config.Node.ID != "1234" {
		t.Fatalf("Node.ID = %v, want \"1234\"", numNode.Config.Node.ID)
	}

	for _, clearToken := range []string{"null", "~"} {
		clearedNode, err := config.LoadConfigLayers(sys, nil, map[string]string{
			"AGENTELEGRAPH__NODE__ID": clearToken,
		}, config.FlagOverrides{})
		if err != nil {
			t.Fatalf("%q node.id env override failed: %v", clearToken, err)
		}
		if clearedNode.Config.Node.ID != nil {
			t.Fatalf("expected Node.ID cleared to nil for %q, got %q", clearToken, *clearedNode.Config.Node.ID)
		}
	}
}

func TestUint64UpperBoundGuards(t *testing.T) {
	effDefaults, err := config.LoadShippedDefaults()
	if err != nil {
		t.Fatalf("LoadShippedDefaults: %v", err)
	}

	directCases := []struct {
		name   string
		mutate func(*config.AppConfig)
	}{
		{
			name:   "sessions.ttl_seconds overflow",
			mutate: func(c *config.AppConfig) { c.Sessions.TTLSeconds = config.MaxDurationSeconds + 1 },
		},
		{
			name:   "sessions.max_wait_seconds overflow",
			mutate: func(c *config.AppConfig) { c.Sessions.MaxWaitSeconds = config.MaxDurationSeconds + 1 },
		},
		{
			name:   "messages.default_unread_alert_after_seconds overflow",
			mutate: func(c *config.AppConfig) { c.Messages.DefaultUnreadAlertAfterSeconds = config.MaxDurationSeconds + 1 },
		},
		{
			name:   "messages.unread_alert_poll_interval_ms overflow",
			mutate: func(c *config.AppConfig) { c.Messages.UnreadAlertPollIntervalMs = config.MaxDurationMillis + 1 },
		},
		{
			name:   "display.outbound_unread_min_age_seconds overflow",
			mutate: func(c *config.AppConfig) { c.Display.OutboundUnreadMinAgeSeconds = config.MaxDurationSeconds + 1 },
		},
		{
			name:   "display.outbound_unread_max_items overflow",
			mutate: func(c *config.AppConfig) { c.Display.OutboundUnreadMaxItems = config.MaxInt32Count + 1 },
		},
		{
			name:   "proxy.reconnect_timeout_seconds overflow",
			mutate: func(c *config.AppConfig) { c.Proxy.ReconnectTimeoutSeconds = config.MaxDurationSeconds + 1 },
		},
		{
			name:   "proxy.initial_backoff_ms overflow",
			mutate: func(c *config.AppConfig) { c.Proxy.InitialBackoffMs = config.MaxDurationMillis + 1 },
		},
		{
			name:   "proxy.max_backoff_ms overflow",
			mutate: func(c *config.AppConfig) { c.Proxy.MaxBackoffMs = config.MaxDurationMillis + 1 },
		},
		{
			name:   "federation.nats.dup_window_seconds overflow",
			mutate: func(c *config.AppConfig) { c.Federation.NATS.DupWindowSeconds = config.MaxDurationSeconds + 1 },
		},
		{
			name:   "federation.nats.max_bytes overflow",
			mutate: func(c *config.AppConfig) { c.Federation.NATS.MaxBytes = config.MaxNATSStreamBytes + 1 },
		},
		{
			name:   "event_log.sinks.file.max_size_mb overflow",
			mutate: func(c *config.AppConfig) { c.EventLog.Sinks.File.MaxSizeMB = config.MaxFileSinkSizeMB + 1 },
		},
		{
			name:   "event_log.sinks.file.max_age_days overflow",
			mutate: func(c *config.AppConfig) { c.EventLog.Sinks.File.MaxAgeDays = config.MaxFileSinkAgeDays + 1 },
		},
		{
			name:   "event_log.sinks.nats.max_age_hours overflow",
			mutate: func(c *config.AppConfig) { c.EventLog.Sinks.NATS.MaxAgeHours = config.MaxDurationHours + 1 },
		},
		{
			name:   "event_log.sinks.nats.max_bytes overflow",
			mutate: func(c *config.AppConfig) { c.EventLog.Sinks.NATS.MaxBytes = config.MaxNATSStreamBytes + 1 },
		},
		{
			name:   "storage.archive.max_active_bytes overflow",
			mutate: func(c *config.AppConfig) { c.Storage.Archive.MaxActiveBytes = math.MaxInt64 + 1 },
		},
		{
			name:   "storage.archive.max_active_messages overflow",
			mutate: func(c *config.AppConfig) { c.Storage.Archive.MaxActiveMessages = math.MaxUint64 },
		},
	}
	for _, tc := range directCases {
		t.Run("direct_"+tc.name, func(t *testing.T) {
			cfg := effDefaults.Config
			tc.mutate(&cfg)
			if err := config.ValidateConfig(cfg); err == nil {
				t.Fatalf("expected ValidateConfig to reject %s", tc.name)
			}
		})
	}

	// Verify YAML loading enforces the same bounds (including uint64 max > int64).
	yamlOverflowCases := []struct {
		name string
		yaml string
	}{
		{name: "ttl_seconds_above_max", yaml: "sessions:\n  ttl_seconds: 9223372037\n"},
		{name: "max_uint64_active_bytes", yaml: "storage:\n  archive:\n    max_active_bytes: 18446744073709551615\n"},
		{name: "nats_max_bytes_above_max", yaml: "federation:\n  nats:\n    max_bytes: 2305843009213693952\n"},
		{name: "event_log_nats_max_age_hours_above_max", yaml: "event_log:\n  sinks:\n    nats:\n      max_age_hours: 2562048\n"},
		{name: "event_log_file_max_age_days_above_max", yaml: "event_log:\n  sinks:\n    file:\n      max_age_days: 106752\n"},
	}
	for _, tc := range yamlOverflowCases {
		t.Run("yaml_"+tc.name, func(t *testing.T) {
			if _, err := config.LoadConfig(&config.NamedYAML{Label: "test", YAML: tc.yaml}, nil, config.FlagOverrides{}); err == nil {
				t.Fatalf("expected LoadConfig to reject %s", tc.name)
			}
		})
	}

	// Exact boundary values succeed.
	boundaryYAML := `
sessions:
  ttl_seconds: 9223372036
federation:
  nats:
    max_bytes: 2305843009213693951
event_log:
  sinks:
    file:
      max_size_mb: 8796093022207
      max_age_days: 106751
    nats:
      max_age_hours: 2562047
      max_bytes: 2305843009213693951
storage:
  archive:
    max_active_bytes: 9223372036854775807
`
	if _, err := config.LoadConfig(&config.NamedYAML{Label: "boundary", YAML: boundaryYAML}, nil, config.FlagOverrides{}); err != nil {
		t.Fatalf("expected exact boundary values to pass, got %v", err)
	}
}
