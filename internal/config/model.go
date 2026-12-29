package config

import (
	"fmt"

	"github.com/nhooey/agentelegraph/internal/core"
)

const (
	// AppName is used for XDG config discovery and AGENTELEGRAPH__* env overrides.
	AppName = "agentelegraph"

	// SystemConfigEnvVar overrides the optional system configuration file path.
	SystemConfigEnvVar = "AGENTELEGRAPH_SYSTEM_CONFIG"

	// DefaultSystemConfigPath is the default path checked for optional system configuration.
	DefaultSystemConfigPath = "/etc/agentelegraph/config.yaml"

	DefaultFederationMaxConcurrentPeers          = 8
	MaxFederationConcurrentPeers                 = 256
	DefaultFederationRequestTimeoutMs     uint64 = 10_000
	MaxFederationRequestTimeoutMs         uint64 = 300_000
	DefaultFederationInitialBackoffMs     uint64 = 500
	DefaultFederationMaxBackoffMs         uint64 = 30_000
	MaxFederationBackoffMs                uint64 = 3_600_000
	DefaultFederationRelayPullInterval    uint64 = 30
	MaxFederationRelayPullInterval        uint64 = 86_400
	DefaultFederationNATSLeafPort         uint16 = 7422
	DefaultFederationNATSMaxBytes         uint64 = 268_435_456
	DefaultFederationNATSDupWindowSeconds uint64 = 120
	DefaultWakeCooldownSeconds            uint64 = 30
	MaxWakeCooldownSeconds                uint64 = 86_400
	DefaultWakeTimeoutSeconds             uint64 = 300
	MaxWakeTimeoutSeconds                 uint64 = 86_400
	MinUnreadAlertPollIntervalMs          uint64 = 100
	DefaultStoragePluginTimeoutMs         uint64 = 5000
	DefaultMultiplexerPluginTimeoutMs     uint64 = 1000
)

// AppConfig is the validated runtime configuration for agentelegraph.
type AppConfig struct {
	Server     ServerConfig      `yaml:"server" json:"server"`
	Storage    StorageConfig     `yaml:"storage" json:"storage"`
	Sessions   SessionsConfig    `yaml:"sessions" json:"sessions"`
	Messages   MessagesConfig    `yaml:"messages" json:"messages"`
	Logging    LoggingConfig     `yaml:"logging" json:"logging"`
	Display    DisplayConfig     `yaml:"display" json:"display"`
	Launch     LaunchConfig      `yaml:"launch" json:"launch"`
	Hooks      HooksConfig       `yaml:"hooks" json:"hooks"`
	Proxy      ProxyConfig       `yaml:"proxy" json:"proxy"`
	Plugins    PluginsConfig     `yaml:"plugins" json:"plugins"`
	Policy     core.PolicyConfig `yaml:"policy" json:"policy"`
	Node       NodeConfig        `yaml:"node" json:"node"`
	Federation FederationConfig  `yaml:"federation" json:"federation"`
	EventLog   EventLogConfig    `yaml:"event_log" json:"event_log"`
	Tailscale  TailscaleConfig   `yaml:"tailscale" json:"tailscale"`
}

// ServerConfig configures the Streamable HTTP MCP server listener.
type ServerConfig struct {
	Host           string   `yaml:"host" json:"host"`
	Port           uint16   `yaml:"port" json:"port"`
	MCPPath        string   `yaml:"mcp_path" json:"mcp_path"`
	AllowedHosts   []string `yaml:"allowed_hosts" json:"allowed_hosts"`
	AllowedOrigins []string `yaml:"allowed_origins" json:"allowed_origins"`
	AdminTokenEnv  *string  `yaml:"admin_token_env,omitempty" json:"admin_token_env,omitempty"`
	AdminTokenFile *string  `yaml:"admin_token_file,omitempty" json:"admin_token_file,omitempty"`
}

// AdminTokenSource validates and projects admin_token_env / admin_token_file into an optional SecretSource.
func (s ServerConfig) AdminTokenSource() (*SecretSource, error) {
	return SecretSourceFromOptionalPair(s.AdminTokenEnv, s.AdminTokenFile)
}

// SqliteSynchronous configures SQLite PRAGMA synchronous durability mode.
type SqliteSynchronous string

const (
	SqliteSynchronousFull   SqliteSynchronous = "full"
	SqliteSynchronousNormal SqliteSynchronous = "normal"
)

// ArchiveRetentionMode controls how age and active-set watermarks combine.
type ArchiveRetentionMode string

const (
	ArchiveRetentionModeAny ArchiveRetentionMode = "any"
	ArchiveRetentionModeAll ArchiveRetentionMode = "all"
)

// ArchiveRetentionRuleConfig configures an optional ordered retention rule.
type ArchiveRetentionRuleConfig struct {
	WhenAge       *string `yaml:"when_age,omitempty" json:"when_age,omitempty"`
	WhenSizeBytes *uint64 `yaml:"when_size_bytes,omitempty" json:"when_size_bytes,omitempty"`
	WhenCount     *uint64 `yaml:"when_count,omitempty" json:"when_count,omitempty"`
	MatchSession  *string `yaml:"match_session,omitempty" json:"match_session,omitempty"`
	MatchThread   *string `yaml:"match_thread,omitempty" json:"match_thread,omitempty"`
}

// StorageArchiveConfig configures automatic archival and retention of terminal messages.
type StorageArchiveConfig struct {
	Enabled                bool                         `yaml:"enabled" json:"enabled"`
	Dir                    string                       `yaml:"dir" json:"dir"`
	IncludeInQueries       bool                         `yaml:"include_in_queries" json:"include_in_queries"`
	MinAge                 string                       `yaml:"min_age" json:"min_age"`
	MaxAge                 string                       `yaml:"max_age" json:"max_age"`
	MaxActiveBytes         uint64                       `yaml:"max_active_bytes" json:"max_active_bytes"`
	MaxActiveMessages      uint64                       `yaml:"max_active_messages" json:"max_active_messages"`
	TargetRatio            float64                      `yaml:"target_ratio" json:"target_ratio"`
	Mode                   ArchiveRetentionMode         `yaml:"mode" json:"mode"`
	SweepInterval          string                       `yaml:"sweep_interval" json:"sweep_interval"`
	CompactAfterArchive    bool                         `yaml:"compact_after_archive" json:"compact_after_archive"`
	CompactMinReclaimRatio float64                      `yaml:"compact_min_reclaim_ratio" json:"compact_min_reclaim_ratio"`
	Rules                  []ArchiveRetentionRuleConfig `yaml:"rules" json:"rules"`
}

// StorageConfig configures storage persistence and tiered archival.
type StorageConfig struct {
	DBPath            string               `yaml:"db_path" json:"db_path"`
	BusyTimeoutMs     uint64               `yaml:"busy_timeout_ms" json:"busy_timeout_ms"`
	Synchronous       SqliteSynchronous    `yaml:"synchronous" json:"synchronous"`
	BboltPath         string               `yaml:"bbolt_path" json:"bbolt_path"`
	AutoMigrateSqlite bool                 `yaml:"auto_migrate_sqlite" json:"auto_migrate_sqlite"`
	Archive           StorageArchiveConfig `yaml:"archive" json:"archive"`
}

// StaticIdentityConfig configures a permanent bot identity under sessions.identities.<session_id>.
type StaticIdentityConfig struct {
	SecretEnv           *string  `yaml:"secret_env,omitempty" json:"secret_env,omitempty"`
	SecretFile          *string  `yaml:"secret_file,omitempty" json:"secret_file,omitempty"`
	Description         *string  `yaml:"description,omitempty" json:"description,omitempty"`
	AllowTakeover       *bool    `yaml:"allow_takeover,omitempty" json:"allow_takeover,omitempty"`
	Roles               []string `yaml:"roles,omitempty" json:"roles,omitempty"`
	WakeCommand         []string `yaml:"wake_command,omitempty" json:"wake_command,omitempty"`
	WakeCooldownSeconds *uint64  `yaml:"wake_cooldown_seconds,omitempty" json:"wake_cooldown_seconds,omitempty"`
	WakeTimeoutSeconds  *uint64  `yaml:"wake_timeout_seconds,omitempty" json:"wake_timeout_seconds,omitempty"`
	WakeWorkingDir      *string  `yaml:"wake_working_dir,omitempty" json:"wake_working_dir,omitempty"`
}

// SecretSource validates and projects secret_env / secret_file into a required SecretSource.
func (c StaticIdentityConfig) SecretSource() (SecretSource, error) {
	return SecretSourceFromRequiredPair(c.SecretEnv, c.SecretFile)
}

// EffectiveAllowTakeover returns AllowTakeover or its default (true).
func (c StaticIdentityConfig) EffectiveAllowTakeover() bool {
	if c.AllowTakeover == nil {
		return true
	}
	return *c.AllowTakeover
}

// EffectiveWakeCooldownSeconds returns WakeCooldownSeconds or its default (30).
func (c StaticIdentityConfig) EffectiveWakeCooldownSeconds() uint64 {
	if c.WakeCooldownSeconds == nil {
		return DefaultWakeCooldownSeconds
	}
	return *c.WakeCooldownSeconds
}

// EffectiveWakeTimeoutSeconds returns WakeTimeoutSeconds or its default (300).
func (c StaticIdentityConfig) EffectiveWakeTimeoutSeconds() uint64 {
	if c.WakeTimeoutSeconds == nil {
		return DefaultWakeTimeoutSeconds
	}
	return *c.WakeTimeoutSeconds
}

// SessionsConfig configures session liveness, wait caps, and static identities.
type SessionsConfig struct {
	TTLSeconds     uint64                          `yaml:"ttl_seconds" json:"ttl_seconds"`
	MaxWaitSeconds uint64                          `yaml:"max_wait_seconds" json:"max_wait_seconds"`
	Identities     map[string]StaticIdentityConfig `yaml:"identities" json:"identities"`
}

// MessagesConfig configures message delivery, ack leases, redelivery, and unread alerts.
type MessagesConfig struct {
	DefaultAckTimeoutSeconds       uint64 `yaml:"default_ack_timeout_seconds" json:"default_ack_timeout_seconds"`
	RedeliverOnAckTimeout          bool   `yaml:"redeliver_on_ack_timeout" json:"redeliver_on_ack_timeout"`
	MaxDeliveryAttempts            uint32 `yaml:"max_delivery_attempts" json:"max_delivery_attempts"`
	DefaultUnreadAlertAfterSeconds uint64 `yaml:"default_unread_alert_after_seconds" json:"default_unread_alert_after_seconds"`
	UnreadAlertPollIntervalMs      uint64 `yaml:"unread_alert_poll_interval_ms" json:"unread_alert_poll_interval_ms"`
}

// LogLevel configures broker log verbosity.
type LogLevel string

const (
	LogLevelError LogLevel = "error"
	LogLevelWarn  LogLevel = "warn"
	LogLevelInfo  LogLevel = "info"
	LogLevelDebug LogLevel = "debug"
	LogLevelTrace LogLevel = "trace"
)

// LoggingConfig configures broker logging.
type LoggingConfig struct {
	Level LogLevel `yaml:"level" json:"level"`
}

// ProgrammaticRenderPolicy controls whether verbatim rendered Markdown echoes are suppressed.
type ProgrammaticRenderPolicy string

const (
	ProgrammaticRenderAuto   ProgrammaticRenderPolicy = "auto"
	ProgrammaticRenderAlways ProgrammaticRenderPolicy = "always"
	ProgrammaticRenderNever  ProgrammaticRenderPolicy = "never"
)

// DisplayConfig configures message and session list display formatting.
type DisplayConfig struct {
	RegisterPrefix              string                   `yaml:"register_prefix" json:"register_prefix"`
	InboundPrefix               string                   `yaml:"inbound_prefix" json:"inbound_prefix"`
	OutboundPrefix              string                   `yaml:"outbound_prefix" json:"outbound_prefix"`
	SessionsPrefix              string                   `yaml:"sessions_prefix" json:"sessions_prefix"`
	UnreadAlertPrefix           string                   `yaml:"unread_alert_prefix" json:"unread_alert_prefix"`
	SessionEmoji                string                   `yaml:"session_emoji" json:"session_emoji"`
	ThreadEmoji                 string                   `yaml:"thread_emoji" json:"thread_emoji"`
	SequenceEmoji               string                   `yaml:"sequence_emoji" json:"sequence_emoji"`
	FieldConnector              string                   `yaml:"field_connector" json:"field_connector"`
	GroupSeparator              string                   `yaml:"group_separator" json:"group_separator"`
	QuoteThread                 bool                     `yaml:"quote_thread" json:"quote_thread"`
	UnderlineHeaders            bool                     `yaml:"underline_headers" json:"underline_headers"`
	UnderlineChar               string                   `yaml:"underline_char" json:"underline_char"`
	FrameBody                   bool                     `yaml:"frame_body" json:"frame_body"`
	RuleMaxWidth                uint16                   `yaml:"rule_max_width" json:"rule_max_width"`
	RuleFallbackWidth           uint16                   `yaml:"rule_fallback_width" json:"rule_fallback_width"`
	ProgrammaticRender          ProgrammaticRenderPolicy `yaml:"programmatic_render" json:"programmatic_render"`
	OutboundUnreadFooter        bool                     `yaml:"outbound_unread_footer" json:"outbound_unread_footer"`
	OutboundUnreadMinAgeSeconds uint64                   `yaml:"outbound_unread_min_age_seconds" json:"outbound_unread_min_age_seconds"`
	OutboundUnreadMaxItems      uint                     `yaml:"outbound_unread_max_items" json:"outbound_unread_max_items"`
	InboundUnreadFooter         bool                     `yaml:"inbound_unread_footer" json:"inbound_unread_footer"`
}

// PromptNamePolicy controls when `agentelegraph launch` prompts for a session name.
type PromptNamePolicy string

const (
	PromptNameOnCollision PromptNamePolicy = "on-collision"
	PromptNameAlways      PromptNamePolicy = "always"
	PromptNameNever       PromptNamePolicy = "never"
)

// LaunchConfig configures launch UX and multiplexer title synchronization.
type LaunchConfig struct {
	PromptName      PromptNamePolicy `yaml:"prompt_name" json:"prompt_name"`
	NameShorthand   bool             `yaml:"name_shorthand" json:"name_shorthand"`
	SyncMuxTitle    bool             `yaml:"sync_mux_title" json:"sync_mux_title"`
	HookPreRegister bool             `yaml:"hook_pre_register" json:"hook_pre_register"`
}

// HooksConfig configures harness hook behavior.
type HooksConfig struct {
	AntigravityPreInvocationTerminate bool `yaml:"antigravity_pre_invocation_terminate" json:"antigravity_pre_invocation_terminate"`
	AntigravityStopRepark             bool `yaml:"antigravity_stop_repark" json:"antigravity_stop_repark"`
}

// ProxyConfig configures the stdio-to-Streamable-HTTP MCP reconnect proxy.
type ProxyConfig struct {
	ReconnectTimeoutSeconds uint64 `yaml:"reconnect_timeout_seconds" json:"reconnect_timeout_seconds"`
	InitialBackoffMs        uint64 `yaml:"initial_backoff_ms" json:"initial_backoff_ms"`
	MaxBackoffMs            uint64 `yaml:"max_backoff_ms" json:"max_backoff_ms"`
}

// PluginsConfig holds unified storage and multiplexer plugin configuration.
type PluginsConfig struct {
	Storage     StoragePluginDomainConfig     `yaml:"storage" json:"storage"`
	Multiplexer MultiplexerPluginDomainConfig `yaml:"multiplexer" json:"multiplexer"`
}

// StoragePluginDomainConfig configures plugins.storage.
type StoragePluginDomainConfig struct {
	Backend  string                          `yaml:"backend" json:"backend"`
	Backends map[string]StorageBackendConfig `yaml:"backends" json:"backends"`
}

// SqliteBackendOptions configures built-in SQLite storage options.
type SqliteBackendOptions struct {
	DBPath        string            `yaml:"db_path" json:"db_path"`
	BusyTimeoutMs uint64            `yaml:"busy_timeout_ms" json:"busy_timeout_ms"`
	Synchronous   SqliteSynchronous `yaml:"synchronous" json:"synchronous"`
}

// StorageBackendConfig represents either a built-in sqlite backend or an external plugin.
type StorageBackendConfig struct {
	Kind          string                `yaml:"kind" json:"kind"`
	SqliteOptions *SqliteBackendOptions `yaml:"options,omitempty" json:"-"`
	Command       string                `yaml:"command,omitempty" json:"command,omitempty"`
	Args          []string              `yaml:"args,omitempty" json:"args,omitempty"`
	Env           map[string]string     `yaml:"env,omitempty" json:"env,omitempty"`
	TimeoutMs     *uint64               `yaml:"timeout_ms,omitempty" json:"timeout_ms,omitempty"`
	Startup       string                `yaml:"startup,omitempty" json:"startup,omitempty"`
	RestartPolicy string                `yaml:"restart_policy,omitempty" json:"restart_policy,omitempty"`
	RawOptions    map[string]any        `yaml:"-" json:"-"`
}

// MultiplexerFallback configures fallback terminal title behavior.
type MultiplexerFallback string

const (
	MultiplexerFallbackOsc2 MultiplexerFallback = "osc2"
	MultiplexerFallbackNone MultiplexerFallback = "none"
)

// MultiplexerPluginConfig configures an external multiplexer plugin.
type MultiplexerPluginConfig struct {
	Kind          string            `yaml:"kind" json:"kind"`
	Command       string            `yaml:"command" json:"command"`
	Args          []string          `yaml:"args,omitempty" json:"args,omitempty"`
	Env           map[string]string `yaml:"env,omitempty" json:"env,omitempty"`
	TimeoutMs     *uint64           `yaml:"timeout_ms,omitempty" json:"timeout_ms,omitempty"`
	Startup       string            `yaml:"startup,omitempty" json:"startup,omitempty"`
	RestartPolicy string            `yaml:"restart_policy,omitempty" json:"restart_policy,omitempty"`
	Options       map[string]any    `yaml:"options,omitempty" json:"options,omitempty"`
}

// MultiplexerPluginDomainConfig configures plugins.multiplexer.
type MultiplexerPluginDomainConfig struct {
	SyncTitle bool                               `yaml:"sync_title" json:"sync_title"`
	Fallback  MultiplexerFallback                `yaml:"fallback" json:"fallback"`
	Order     []string                           `yaml:"order" json:"order"`
	Plugins   map[string]MultiplexerPluginConfig `yaml:"plugins" json:"plugins"`
}

// NodeConfig configures local node identity under `node`.
type NodeConfig struct {
	ID *string `yaml:"id,omitempty" json:"id,omitempty"`
}

// FederationMode configures store-and-forward federation operating mode.
type FederationMode string

const (
	FederationModeDisabled FederationMode = "disabled"
	FederationModePeer     FederationMode = "peer"
	FederationModeRelay    FederationMode = "relay"
)

// FederationPeerConfig configures a remote peer under federation.peers.<node_id>.
type FederationPeerConfig struct {
	URL           string   `yaml:"url" json:"url"`
	LeafURL       *string  `yaml:"leaf_url,omitempty" json:"leaf_url,omitempty"`
	SecretEnv     *string  `yaml:"secret_env,omitempty" json:"secret_env,omitempty"`
	SecretFile    *string  `yaml:"secret_file,omitempty" json:"secret_file,omitempty"`
	Via           *string  `yaml:"via,omitempty" json:"via,omitempty"`
	TrustedRelay  bool     `yaml:"trusted_relay" json:"trusted_relay"`
	RelayForNodes []string `yaml:"relay_for_nodes,omitempty" json:"relay_for_nodes,omitempty"`
}

// SecretSource validates and projects secret_env / secret_file into a required SecretSource.
func (p FederationPeerConfig) SecretSource() (SecretSource, error) {
	return SecretSourceFromRequiredPair(p.SecretEnv, p.SecretFile)
}

// FederationNATSConfig configures the embedded NATS JetStream Leaf Node transport under `federation.nats`.
type FederationNATSConfig struct {
	LeafPort         uint16 `yaml:"leaf_port" json:"leaf_port"`
	StoreDir         string `yaml:"store_dir" json:"store_dir"`
	MaxBytes         uint64 `yaml:"max_bytes" json:"max_bytes"`
	DupWindowSeconds uint64 `yaml:"dup_window_seconds" json:"dup_window_seconds"`
}

// FederationConfig configures multi-machine store-and-forward federation under `federation`.
type FederationConfig struct {
	Mode                     FederationMode                  `yaml:"mode" json:"mode"`
	Peers                    map[string]FederationPeerConfig `yaml:"peers" json:"peers"`
	DefaultRelay             *string                         `yaml:"default_relay,omitempty" json:"default_relay,omitempty"`
	MaxConcurrentPeers       uint                            `yaml:"max_concurrent_peers" json:"max_concurrent_peers"`
	RequestTimeoutMs         uint64                          `yaml:"request_timeout_ms" json:"request_timeout_ms"`
	InitialBackoffMs         uint64                          `yaml:"initial_backoff_ms" json:"initial_backoff_ms"`
	MaxBackoffMs             uint64                          `yaml:"max_backoff_ms" json:"max_backoff_ms"`
	RelayPullIntervalSeconds uint64                          `yaml:"relay_pull_interval_seconds" json:"relay_pull_interval_seconds"`
	NATS                     FederationNATSConfig            `yaml:"nats" json:"nats"`
}

// EventLogDurability configures write durability for the append-only event log.
type EventLogDurability string

const (
	EventLogDurabilityBestEffort EventLogDurability = "best_effort"
	EventLogDurabilitySyncFile   EventLogDurability = "sync_file"
)

// EventLogConfig configures the downstream-agnostic CloudEvents 1.0 append-only event log.
type EventLogConfig struct {
	Enabled     bool                `yaml:"enabled" json:"enabled"`
	IncludeBody bool                `yaml:"include_body" json:"include_body"`
	Durability  EventLogDurability  `yaml:"durability" json:"durability"`
	Sinks       EventLogSinksConfig `yaml:"sinks" json:"sinks"`
}

// EventLogSinksConfig configures independent zero-coupling event log output sinks.
type EventLogSinksConfig struct {
	File   EventLogFileSinkConfig   `yaml:"file" json:"file"`
	Stdout EventLogStdoutSinkConfig `yaml:"stdout" json:"stdout"`
	NATS   EventLogNATSSinkConfig   `yaml:"nats" json:"nats"`
}

// EventLogFileSinkConfig configures the rotating NDJSON file sink.
type EventLogFileSinkConfig struct {
	Enabled    bool   `yaml:"enabled" json:"enabled"`
	Path       string `yaml:"path" json:"path"`
	MaxSizeMB  uint64 `yaml:"max_size_mb" json:"max_size_mb"`
	MaxBackups uint32 `yaml:"max_backups" json:"max_backups"`
	MaxAgeDays uint32 `yaml:"max_age_days" json:"max_age_days"`
}

// EventLogStdoutSinkConfig configures the single-line NDJSON stdout sink.
type EventLogStdoutSinkConfig struct {
	Enabled bool `yaml:"enabled" json:"enabled"`
}

// EventLogNATSSinkConfig configures the local embedded JetStream event stream sink.
type EventLogNATSSinkConfig struct {
	Enabled     bool   `yaml:"enabled" json:"enabled"`
	Stream      string `yaml:"stream" json:"stream"`
	MaxAgeHours uint64 `yaml:"max_age_hours" json:"max_age_hours"`
	MaxBytes    uint64 `yaml:"max_bytes" json:"max_bytes"`
}

// TailscaleConfig configures opt-in embedded userspace Tailscale networking via tsnet.
type TailscaleConfig struct {
	Enabled         bool    `yaml:"enabled" json:"enabled"`
	Hostname        string  `yaml:"hostname" json:"hostname"`
	StateDir        string  `yaml:"state_dir" json:"state_dir"`
	AuthKeyEnv      *string `yaml:"auth_key_env,omitempty" json:"auth_key_env,omitempty"`
	AuthKeyFile     *string `yaml:"auth_key_file,omitempty" json:"auth_key_file,omitempty"`
	Ephemeral       bool    `yaml:"ephemeral" json:"ephemeral"`
	ControlURL      *string `yaml:"control_url,omitempty" json:"control_url,omitempty"`
	ServeHTTP       bool    `yaml:"serve_http" json:"serve_http"`
	ServeTLS        bool    `yaml:"serve_tls" json:"serve_tls"`
	GrantCapability *string `yaml:"grant_capability,omitempty" json:"grant_capability,omitempty"`
}

// AuthKeySource validates and projects auth_key_env / auth_key_file into an optional SecretSource.
func (t TailscaleConfig) AuthKeySource() (*SecretSource, error) {
	return SecretSourceFromOptionalPair(t.AuthKeyEnv, t.AuthKeyFile)
}

// FlagOverrides holds sparse CLI flag overrides applied as the highest-precedence layer.
type FlagOverrides struct {
	SystemConfig            *string
	Host                    *string
	Port                    *uint16
	MCPPath                 *string
	StorageBackend          *string
	DBPath                  *string
	TTLSeconds              *uint64
	LogLevel                *string
	PromptName              *PromptNamePolicy
	ReconnectTimeoutSeconds *uint64
}

// ConfigWarning represents a non-fatal deprecation or compatibility warning produced during config loading.
type ConfigWarning struct {
	LegacyKey    string
	CanonicalKey string
	Source       string
	Detail       string
}

func (w ConfigWarning) String() string {
	base := fmt.Sprintf("deprecated config key `%s` (from %s); use `%s` instead", w.LegacyKey, w.Source, w.CanonicalKey)
	if w.Detail != "" {
		return base + " (" + w.Detail + ")"
	}
	return base
}

// EffectiveConfig holds the validated AppConfig plus any non-fatal warnings.
type EffectiveConfig struct {
	Config   AppConfig
	Warnings []ConfigWarning
}

// ConfigError represents a configuration parse, schema, I/O, or semantic validation failure.
type ConfigError struct {
	Key    string
	Value  string
	Reason string
	Cause  error
}

func (e *ConfigError) Error() string {
	if e.Key != "" {
		if e.Value != "" {
			return fmt.Sprintf("invalid config value for %s (%q): %s", e.Key, e.Value, e.Reason)
		}
		return fmt.Sprintf("invalid config value for %s: %s", e.Key, e.Reason)
	}
	if e.Cause != nil {
		return fmt.Sprintf("%s: %v", e.Reason, e.Cause)
	}
	return e.Reason
}

func (e *ConfigError) Unwrap() error {
	return e.Cause
}

func invalidValue(key, value, reason string) *ConfigError {
	return &ConfigError{Key: key, Value: value, Reason: reason}
}
