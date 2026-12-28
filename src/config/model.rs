//! Typed configuration structs, source provenance enum, CLI flag overrides,
//! and configuration error types.

use std::collections::BTreeMap;
use std::fmt;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Message and session list display formatting configuration.
pub use crate::core::DisplayFormat as DisplayConfig;
pub use crate::core::{PolicyConfig, PolicyGrant, ProgrammaticRenderPolicy};

use super::secret_source::{SecretSource, SecretSourceValidationError};

/// Validated runtime configuration for `agentelegraph`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AppConfig {
    /// Streamable HTTP MCP server listener settings.
    pub server: ServerConfig,
    /// SQLite persistence settings.
    pub storage: StorageConfig,
    /// Session liveness and long-poll wait settings.
    pub sessions: SessionsConfig,
    /// Message delivery, acknowledgment lease, redelivery, and unread-alert settings.
    pub messages: MessagesConfig,
    /// Broker logging settings.
    pub logging: LoggingConfig,
    /// Message and session list display formatting settings.
    pub display: DisplayConfig,
    /// Launch UX and multiplexer title synchronization settings.
    pub launch: LaunchConfig,
    /// Harness hook behavior settings.
    pub hooks: HooksConfig,
    /// Stdio-to-Streamable-HTTP MCP reconnect proxy settings.
    pub proxy: ProxyConfig,
    /// Unified plugin configuration for storage backends and multiplexer integrations.
    pub plugins: PluginsConfig,
    /// Messaging ACL and `to_filter` broadcast policy settings.
    pub policy: PolicyConfig,
    /// Local node identity settings.
    pub node: NodeConfig,
    /// Multi-machine store-and-forward federation settings.
    pub federation: FederationConfig,
}

/// Default maximum number of federation peers forwarded concurrently.
pub const DEFAULT_FEDERATION_MAX_CONCURRENT_PEERS: usize = 8;

/// Maximum allowed number of federation peers forwarded concurrently.
pub const MAX_FEDERATION_CONCURRENT_PEERS: usize = 256;

/// Default per-request HTTP timeout in milliseconds for outbound federation requests.
pub const DEFAULT_FEDERATION_REQUEST_TIMEOUT_MS: u64 = 10_000;

/// Maximum allowed per-request HTTP timeout in milliseconds for outbound federation requests (5 minutes).
pub const MAX_FEDERATION_REQUEST_TIMEOUT_MS: u64 = 300_000;

/// Default initial exponential backoff delay in milliseconds after a retryable peer delivery failure.
pub const DEFAULT_FEDERATION_INITIAL_BACKOFF_MS: u64 = 500;

/// Default maximum exponential backoff delay in milliseconds between retry attempts.
pub const DEFAULT_FEDERATION_MAX_BACKOFF_MS: u64 = 30_000;

/// Maximum allowed exponential backoff delay in milliseconds for federation retries (1 hour).
pub const MAX_FEDERATION_BACKOFF_MS: u64 = 3_600_000;

/// Default periodic interval in seconds between outbound relay pull sweeps.
pub const DEFAULT_FEDERATION_RELAY_PULL_INTERVAL_SECONDS: u64 = 30;

/// Maximum allowed periodic interval in seconds between outbound relay pull sweeps (24 hours).
pub const MAX_FEDERATION_RELAY_PULL_INTERVAL_SECONDS: u64 = 86_400;

/// Local node identity configuration under `node`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NodeConfig {
    /// Optional DNS-label-compatible lowercase ASCII identifier for this broker node (`1..=63` `[a-z0-9-]`, starting and ending with `[a-z0-9]`; `null` keeps single-host mode).
    #[serde(default)]
    #[schemars(length(min = 1, max = 63))]
    pub id: Option<String>,
}

/// Operating mode for store-and-forward peer federation under `federation.mode`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum FederationMode {
    /// Disable federation completely; keep single-host behavior byte-identical.
    #[default]
    Disabled,
    /// Operate as a federated peer node exchanging envelopes with configured peers and optional relays.
    Peer,
    /// Operate as a store-and-forward relay node holding and forwarding envelopes for configured peers.
    Relay,
}

impl FederationMode {
    /// Returns the lowercase configuration string representation of this federation mode.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Peer => "peer",
            Self::Relay => "relay",
        }
    }

    /// Returns `true` when federation is enabled (`peer` or `relay`).
    #[must_use]
    pub const fn is_enabled(self) -> bool {
        match self {
            Self::Disabled => false,
            Self::Peer | Self::Relay => true,
        }
    }
}

impl fmt::Display for FederationMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Remote peer configuration entry under `federation.peers.<node_id>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FederationPeerConfig {
    /// Base `http://` or `https://` endpoint URL of the remote peer broker (no embedded credentials, query, or fragment).
    #[schemars(length(min = 1))]
    pub url: String,
    /// Environment variable name holding the per-peer shared bearer secret (mutually exclusive with `secret_file`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub secret_env: Option<String>,
    /// Filesystem path to a file containing the per-peer shared bearer secret (mutually exclusive with `secret_env`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_file: Option<PathBuf>,
    /// Optional relay peer alias from `federation.peers` used when direct delivery fails or is bypassed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 63))]
    pub via: Option<String>,
    /// Trusts this peer to relay envelopes originating from nodes listed in `relay_for_nodes`.
    #[serde(default)]
    pub trusted_relay: bool,
    /// Allow-list of origin `node_id`s this `trusted_relay: true` peer is permitted to forward on behalf of.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relay_for_nodes: Vec<String>,
}

impl FederationPeerConfig {
    /// Validates and projects `secret_env` / `secret_file` into a required [`SecretSource`].
    ///
    /// # Errors
    ///
    /// Returns a [`SecretSourceValidationError`] when neither or both sources are configured or
    /// when the configured environment variable name or file path is invalid.
    pub fn secret_source(&self) -> Result<SecretSource, SecretSourceValidationError> {
        SecretSource::from_required_pair(self.secret_env.as_deref(), self.secret_file.as_deref())
    }
}

/// Multi-machine store-and-forward federation configuration under `federation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FederationConfig {
    /// Store-and-forward federation operating mode (`disabled`, `peer`, or `relay`).
    pub mode: FederationMode,
    /// Configured remote peer definitions keyed by remote `node_id`.
    #[serde(default)]
    pub peers: BTreeMap<String, FederationPeerConfig>,
    /// Optional default relay peer alias from `federation.peers` used as fallback when a peer has no explicit `via`.
    #[serde(default)]
    #[schemars(length(min = 1, max = 63))]
    pub default_relay: Option<String>,
    /// Maximum number of peers forwarded concurrently by the background outbox worker (1..=256).
    #[schemars(range(min = 1, max = 256))]
    pub max_concurrent_peers: usize,
    /// Per-request HTTP timeout in milliseconds for outbound federation requests (1..=300000).
    #[schemars(range(min = 1, max = 300_000))]
    pub request_timeout_ms: u64,
    /// Initial exponential backoff delay in milliseconds after a retryable peer delivery failure (1..=3600000).
    #[schemars(range(min = 1, max = 3_600_000))]
    pub initial_backoff_ms: u64,
    /// Maximum exponential backoff delay in milliseconds between retry attempts (1..=3600000; >= `initial_backoff_ms`).
    #[schemars(range(min = 1, max = 3_600_000))]
    pub max_backoff_ms: u64,
    /// Periodic interval in seconds between outbound relay pull sweeps against configured relays (1..=86400).
    #[schemars(range(min = 1, max = 86_400))]
    pub relay_pull_interval_seconds: u64,
}

impl Default for FederationConfig {
    fn default() -> Self {
        Self {
            mode: FederationMode::Disabled,
            peers: BTreeMap::new(),
            default_relay: None,
            max_concurrent_peers: DEFAULT_FEDERATION_MAX_CONCURRENT_PEERS,
            request_timeout_ms: DEFAULT_FEDERATION_REQUEST_TIMEOUT_MS,
            initial_backoff_ms: DEFAULT_FEDERATION_INITIAL_BACKOFF_MS,
            max_backoff_ms: DEFAULT_FEDERATION_MAX_BACKOFF_MS,
            relay_pull_interval_seconds: DEFAULT_FEDERATION_RELAY_PULL_INTERVAL_SECONDS,
        }
    }
}

/// Streamable HTTP MCP server listener configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    /// Loopback or private VPN interface address to bind the Streamable HTTP MCP server (valid IPv4 or IPv6 address, e.g. "127.0.0.1", "::1", or a Tailscale/WireGuard IP).
    pub host: String,
    /// TCP port for the Streamable HTTP MCP server (1..=65535).
    #[schemars(range(min = 1))]
    pub port: u16,
    /// Non-empty HTTP path starting with "/" where the Streamable HTTP MCP endpoint is mounted.
    #[schemars(length(min = 2))]
    pub mcp_path: String,
    /// Additional allowed HTTP `Host` header values (hostname or `host:port`, e.g. Tailscale MagicDNS hostnames or private VPN IPs) beyond loopback hosts and `server.host`.
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    /// Allowed HTTP `Origin` header values for browser requests; empty by default so any request carrying a non-empty `Origin` header is rejected (fail-closed).
    #[serde(default)]
    pub allowed_origins: Vec<String>,
    /// Optional environment variable name holding the operator admin token required for `POST /waiters/cancel` with `all: true` (mutually exclusive with `admin_token_file`; unset disables `all: true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub admin_token_env: Option<String>,
    /// Optional filesystem path to a file containing the operator admin token required for `POST /waiters/cancel` with `all: true` (mutually exclusive with `admin_token_env`; unset disables `all: true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_token_file: Option<PathBuf>,
}

impl ServerConfig {
    /// Validates and projects `admin_token_env` / `admin_token_file` into an optional
    /// [`SecretSource`].
    ///
    /// # Errors
    ///
    /// Returns a [`SecretSourceValidationError`] when both sources are configured or when the
    /// configured environment variable name or file path is invalid.
    pub fn admin_token_source(&self) -> Result<Option<SecretSource>, SecretSourceValidationError> {
        SecretSource::from_optional_pair(
            self.admin_token_env.as_deref(),
            self.admin_token_file.as_deref(),
        )
    }
}

/// SQLite `PRAGMA synchronous` durability mode for WAL-mode persistence.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SqliteSynchronous {
    /// Strict power-loss ACID durability (`PRAGMA synchronous = FULL`).
    #[default]
    Full,
    /// Faster WAL commits with crash safety against process exit (`PRAGMA synchronous = NORMAL`).
    Normal,
}

impl SqliteSynchronous {
    /// Returns the lowercase configuration string representation of this durability mode.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Normal => "normal",
        }
    }

    /// Returns the uppercase SQLite `PRAGMA synchronous` value.
    pub const fn as_pragma_value(self) -> &'static str {
        match self {
            Self::Full => "FULL",
            Self::Normal => "NORMAL",
        }
    }
}

impl fmt::Display for SqliteSynchronous {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// SQLite persistence configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StorageConfig {
    /// Path to the WAL-mode SQLite database file (absolute path, "~/"-prefixed path, or ":memory:").
    #[schemars(length(min = 1))]
    pub db_path: String,
    /// SQLite busy timeout in milliseconds when waiting for a write lock (>= 1).
    #[schemars(range(min = 1))]
    pub busy_timeout_ms: u64,
    /// SQLite `PRAGMA synchronous` durability mode (`full` or `normal`).
    pub synchronous: SqliteSynchronous,
}

const fn default_allow_takeover() -> bool {
    true
}

/// Default minimum cooldown interval in seconds between wake invocations for a static identity.
pub const DEFAULT_WAKE_COOLDOWN_SECONDS: u64 = 30;

/// Maximum allowed wake cooldown interval in seconds (24 hours).
pub const MAX_WAKE_COOLDOWN_SECONDS: u64 = 86_400;

/// Default maximum execution timeout in seconds for a spawned wake process.
pub const DEFAULT_WAKE_TIMEOUT_SECONDS: u64 = 300;

/// Maximum allowed wake process execution timeout in seconds (24 hours).
pub const MAX_WAKE_TIMEOUT_SECONDS: u64 = 86_400;

const fn default_wake_cooldown_seconds() -> u64 {
    DEFAULT_WAKE_COOLDOWN_SECONDS
}

const fn default_wake_timeout_seconds() -> u64 {
    DEFAULT_WAKE_TIMEOUT_SECONDS
}

/// Pre-provisioned permanent bot identity configuration under `sessions.identities.<session_id>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StaticIdentityConfig {
    /// Environment variable name holding the pre-provisioned session secret (mutually exclusive with `secret_file`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub secret_env: Option<String>,
    /// Filesystem path to a file containing the pre-provisioned session secret (mutually exclusive with `secret_env`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_file: Option<PathBuf>,
    /// Optional default session description applied when a caller omits `description` during `register`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Allows presenting the configured secret to immediately supersede an active harness or listener under this `session_id`.
    #[serde(default = "default_allow_takeover")]
    pub allow_takeover: bool,
    /// Optional role names attached to this permanent identity for `role:<name>` selectors in `policy.grants`.
    #[serde(default)]
    pub roles: Vec<String>,
    /// Optional operator-configured `argv` array executed directly (never shell-interpolated) to wake this identity when a message arrives while no listener or push channel is active.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wake_command: Vec<String>,
    /// Minimum cooldown interval in seconds between wake invocations for this identity (1..=86400; defaults to 30).
    #[serde(default = "default_wake_cooldown_seconds")]
    #[schemars(range(min = 1, max = 86_400))]
    pub wake_cooldown_seconds: u64,
    /// Maximum wall-clock timeout in seconds before a running wake process is terminated (1..=86400; defaults to 300).
    #[serde(default = "default_wake_timeout_seconds")]
    #[schemars(range(min = 1, max = 86_400))]
    pub wake_timeout_seconds: u64,
    /// Optional working directory for the spawned wake process (supports leading `~/` expansion).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_working_dir: Option<PathBuf>,
}

impl StaticIdentityConfig {
    /// Validates and projects `secret_env` / `secret_file` into a required [`SecretSource`].
    ///
    /// # Errors
    ///
    /// Returns a [`SecretSourceValidationError`] when neither or both sources are configured or
    /// when the configured environment variable name or file path is invalid.
    pub fn secret_source(&self) -> Result<SecretSource, SecretSourceValidationError> {
        SecretSource::from_required_pair(self.secret_env.as_deref(), self.secret_file.as_deref())
    }
}

/// Session liveness, `wait`, and permanent bot identity configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionsConfig {
    /// Duration in seconds after a session's last heartbeat before it is considered stale and pruned from active listings (>= 1).
    #[schemars(range(min = 1))]
    pub ttl_seconds: u64,
    /// Upper bound in seconds on `wait` blocking duration; 0 disables the cap so background listeners can wait indefinitely.
    pub max_wait_seconds: u64,
    /// Permanent named bot identities keyed by `session_id` with pre-provisioned secret sources.
    #[serde(default)]
    pub identities: BTreeMap<String, StaticIdentityConfig>,
}

/// Minimum allowed background sweeper poll interval in milliseconds for unread-timeout alerts.
pub const MIN_UNREAD_ALERT_POLL_INTERVAL_MS: u64 = 100;

/// Message delivery, acknowledgment lease, redelivery, and unread-alert configuration under `messages`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MessagesConfig {
    /// Default acknowledgment lease timeout in seconds applied when `require_ack: true` and `ack_timeout_seconds` is omitted (1..=86400).
    #[schemars(range(min = 1, max = 86_400))]
    pub default_ack_timeout_seconds: u64,
    /// Opt-in flag to atomically re-queue expired pre-start (`unacked` or `accepted`, never `started`) `require_ack` messages ahead of draining on `wait` (capped by `max_delivery_attempts`).
    pub redeliver_on_ack_timeout: bool,
    /// Maximum total delivery attempts before opt-in ack-timeout redelivery stops and `ack_expired: true` stays surfaced (>= 1).
    #[schemars(range(min = 1))]
    pub max_delivery_attempts: u32,
    /// Default unread-timeout alert delay in seconds applied when `notify_if_unread_after_seconds` is omitted (`0` disables default unread timeout alerts broker-wide).
    pub default_unread_alert_after_seconds: u64,
    /// Upper bound in milliseconds on how often the background unread-alert sweeper polls storage for due deadlines (>= 100).
    #[schemars(range(min = 100))]
    pub unread_alert_poll_interval_ms: u64,
}

impl Default for MessagesConfig {
    fn default() -> Self {
        Self {
            default_ack_timeout_seconds: 60,
            redeliver_on_ack_timeout: false,
            max_delivery_attempts: 3,
            default_unread_alert_after_seconds: 300,
            unread_alert_poll_interval_ms: 1000,
        }
    }
}

/// Tracing filter level for broker logs written to stderr.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    /// Log only fatal and unrecoverable errors.
    Error,
    /// Log warnings and errors.
    Warn,
    /// Log informational lifecycle events, warnings, and errors.
    Info,
    /// Log detailed debugging diagnostics.
    Debug,
    /// Log verbose trace-level events.
    Trace,
}

impl LogLevel {
    /// Returns the lowercase tracing filter string for this log level.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Trace => "trace",
        }
    }
}

impl fmt::Display for LogLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Broker logging configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LoggingConfig {
    /// Tracing filter level for broker logs written to stderr.
    pub level: LogLevel,
}

/// Policy controlling when `agentelegraph launch` prompts on `/dev/tty` for a session name.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PromptNamePolicy {
    /// Prompt only when `<cwd-basename>` collides with an active session on the broker.
    #[default]
    OnCollision,
    /// Always prompt for a session name on eligible fresh interactive launches.
    Always,
    /// Never prompt for a session name.
    Never,
}

impl PromptNamePolicy {
    /// Returns the kebab-case string representation of this prompt policy.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OnCollision => "on-collision",
            Self::Always => "always",
            Self::Never => "never",
        }
    }
}

impl fmt::Display for PromptNamePolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Launch UX and multiplexer title synchronization configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LaunchConfig {
    /// Controls when `agentelegraph launch` prompts on `/dev/tty` for a session name.
    pub prompt_name: PromptNamePolicy,
    /// Expands bare prompt input `<topic>` into `<cwd-basename>: <topic>` unless prefixed with `=`, containing `:`, or already starting with `<cwd-basename>`.
    pub name_shorthand: bool,
    /// Synchronizes `tmux` window title or OSC 2 terminal title with the resolved session name.
    pub sync_mux_title: bool,
    /// Skips startup `/agentelegraph register` prompt injection for Antigravity `on-demand` and `send-only` launches when `SessionStart` HTTP pre-registration is active.
    pub hook_pre_register: bool,
}

/// Harness hook behavior configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HooksConfig {
    /// Opt-in flag allowing Antigravity `PreInvocation` to emit `terminationBehavior: "terminate"` for completed `on-demand` and `send-only` `/agentelegraph register` prompts when the installed `agy` version supports pairing `terminate` with `metadata.user_markdown` (`>= 1.5.29`).
    pub antigravity_pre_invocation_terminate: bool,
    /// Opt-in guardrail allowing the Antigravity `Stop` hook to emit a single continuation prompt when a `listen`-mode session finishes a turn without an active listener on the broker.
    pub antigravity_stop_repark: bool,
}

/// Stdio-to-Streamable-HTTP MCP reconnect proxy configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProxyConfig {
    /// Maximum wall-clock duration in seconds to wait for broker `/healthz` recovery before surfacing an error downstream (>= 1).
    #[schemars(range(min = 1))]
    pub reconnect_timeout_seconds: u64,
    /// Initial exponential backoff delay in milliseconds between `/healthz` recovery polls (>= 1).
    #[schemars(range(min = 1))]
    pub initial_backoff_ms: u64,
    /// Maximum exponential backoff delay in milliseconds between `/healthz` recovery polls (>= `initial_backoff_ms`).
    #[schemars(range(min = 1))]
    pub max_backoff_ms: u64,
}

/// Default per-request RPC timeout in milliseconds for long-lived external storage plugins.
pub const DEFAULT_STORAGE_PLUGIN_TIMEOUT_MS: u64 = 5000;

/// Default per-invocation RPC timeout in milliseconds for one-shot external multiplexer plugins.
pub const DEFAULT_MULTIPLEXER_PLUGIN_TIMEOUT_MS: u64 = 1000;

/// Unified plugin configuration across all plugin capability domains.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PluginsConfig {
    /// Storage backend selection and named backend definitions.
    pub storage: StoragePluginDomainConfig,
    /// Multiplexer plugin ordering, fallback behavior, and named plugin definitions.
    pub multiplexer: MultiplexerPluginDomainConfig,
}

/// Storage plugin domain configuration under `plugins.storage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StoragePluginDomainConfig {
    /// Active storage backend alias selected from `plugins.storage.backends`.
    #[schemars(length(min = 1))]
    pub backend: String,
    /// Named storage backend definitions keyed by alias.
    pub backends: BTreeMap<String, StorageBackendConfig>,
}

/// Built-in SQLite storage backend options under `plugins.storage.backends.<alias>.options`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SqliteBackendOptions {
    /// Path to the WAL-mode SQLite database file (absolute path, "~/"-prefixed path, or ":memory:").
    #[schemars(length(min = 1))]
    pub db_path: String,
    /// SQLite busy timeout in milliseconds when waiting for a write lock (>= 1).
    #[schemars(range(min = 1))]
    pub busy_timeout_ms: u64,
    /// SQLite `PRAGMA synchronous` durability mode (`full` or `normal`).
    #[serde(default)]
    pub synchronous: SqliteSynchronous,
}

impl SqliteBackendOptions {
    /// Expands a leading `~/` in `db_path` against `home_dir`, preserving `:memory:`.
    #[must_use]
    pub fn resolved_db_path(&self, home_dir: Option<&Path>) -> PathBuf {
        resolve_sqlite_db_path(&self.db_path, home_dir)
    }
}

fn resolve_sqlite_db_path(raw: &str, home_dir: Option<&Path>) -> PathBuf {
    if raw == ":memory:" {
        return PathBuf::from(":memory:");
    }
    cli_plugin_config::expand_tilde(raw, home_dir)
}

/// Named storage backend definition under `plugins.storage.backends.<alias>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum StorageBackendConfig {
    /// Built-in zero-IPC SQLite persistence backend.
    Sqlite {
        /// Built-in SQLite backend options.
        options: SqliteBackendOptions,
    },
    /// Out-of-process stdio JSON-RPC 2.0 storage plugin.
    External(ExternalPluginConfig),
}

/// Fallback terminal title mechanism used when no multiplexer plugin matches `detect`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum MultiplexerFallback {
    /// Emit an OSC 2 terminal title escape sequence to `/dev/tty`.
    #[default]
    Osc2,
    /// Do not emit a fallback terminal title sequence when no multiplexer matches.
    None,
}

impl MultiplexerFallback {
    /// Returns the lowercase string representation of this fallback policy.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Osc2 => "osc2",
            Self::None => "none",
        }
    }
}

impl fmt::Display for MultiplexerFallback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Named multiplexer plugin definition under `plugins.multiplexer.plugins.<alias>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum MultiplexerPluginConfig {
    /// Out-of-process stdio JSON-RPC 2.0 multiplexer plugin.
    External(ExternalPluginConfig),
}

impl MultiplexerPluginConfig {
    /// Returns the underlying external plugin configuration.
    pub const fn external(&self) -> &ExternalPluginConfig {
        match self {
            Self::External(cfg) => cfg,
        }
    }
}

/// Multiplexer plugin domain configuration under `plugins.multiplexer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MultiplexerPluginDomainConfig {
    /// Synchronizes the terminal or multiplexer title with the resolved session name.
    pub sync_title: bool,
    /// Fallback title mechanism when no configured multiplexer plugin matches `detect`.
    pub fallback: MultiplexerFallback,
    /// Ordered priority list of multiplexer plugin aliases tried during `detect`.
    pub order: Vec<String>,
    /// Named multiplexer plugin definitions keyed by alias.
    pub plugins: BTreeMap<String, MultiplexerPluginConfig>,
}

/// Startup policy for long-lived supervised external plugins.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum StartupMode {
    /// Spawn and complete `initialize` immediately during host startup.
    #[default]
    Eager,
    /// Defer spawning and `initialize` until the first RPC call targeting the plugin.
    Lazy,
}

impl StartupMode {
    /// Returns the lowercase string representation of this startup mode.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Eager => "eager",
            Self::Lazy => "lazy",
        }
    }
}

impl fmt::Display for StartupMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Crash-recovery policy for long-lived supervised external plugins.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RestartPolicy {
    /// Restart the plugin with bounded exponential backoff after unexpected exit or stdio EOF.
    #[default]
    OnFailure,
    /// Do not automatically restart the plugin after exit.
    Never,
}

impl RestartPolicy {
    /// Returns the kebab-case string representation of this restart policy.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OnFailure => "on-failure",
            Self::Never => "never",
        }
    }
}

impl fmt::Display for RestartPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Shared configuration schema for out-of-process stdio JSON-RPC 2.0 plugins across all domains.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExternalPluginConfig {
    /// Non-empty executable name or absolute path used to spawn the plugin subprocess.
    #[schemars(length(min = 1))]
    pub command: String,
    /// Additional command-line arguments passed to the plugin executable.
    #[serde(default)]
    pub args: Vec<String>,
    /// Extra environment variables merged into the plugin subprocess environment.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Per-request RPC timeout in milliseconds (>= 1; defaults to 5000 for storage and 1000 for one-shot multiplexer calls).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub timeout_ms: Option<u64>,
    /// Startup policy for long-lived supervised plugins (`eager` or `lazy`).
    #[serde(default)]
    pub startup: StartupMode,
    /// Restart policy for long-lived supervised plugins (`on-failure` or `never`).
    #[serde(default)]
    pub restart_policy: RestartPolicy,
    /// Opaque plugin-specific configuration object forwarded verbatim in the `initialize` handshake.
    #[serde(default)]
    pub options: serde_json::Map<String, serde_json::Value>,
}

impl ExternalPluginConfig {
    /// Returns the configured `timeout_ms` or falls back to `default_ms` when omitted.
    pub const fn effective_timeout_ms(&self, default_ms: u64) -> u64 {
        match self.timeout_ms {
            Some(ms) => ms,
            None => default_ms,
        }
    }
}

/// Sparse CLI flag overrides applied as the highest-precedence layer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FlagOverrides {
    pub system_config: Option<PathBuf>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub mcp_path: Option<String>,
    pub storage_backend: Option<String>,
    pub db_path: Option<String>,
    pub ttl_seconds: Option<u64>,
    pub log_level: Option<String>,
    pub prompt_name: Option<PromptNamePolicy>,
    pub reconnect_timeout_seconds: Option<u64>,
}

/// Non-fatal deprecation or compatibility warning produced during config loading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigWarning {
    /// Deprecated configuration key path that was encountered.
    pub legacy_key: String,
    /// Canonical `plugins.*` key path that replaces `legacy_key`.
    pub canonical_key: String,
    /// Provenance label of the layer that supplied `legacy_key`.
    pub source: String,
    /// Optional extra diagnostic detail (for example when an active backend is `kind: external`).
    pub detail: Option<String>,
}

impl fmt::Display for ConfigWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "deprecated config key `{}` (from {}); use `{}` instead",
            self.legacy_key, self.source, self.canonical_key
        )?;
        if let Some(detail) = &self.detail {
            write!(f, " ({detail})")?;
        }
        Ok(())
    }
}

/// Validated effective configuration loaded from defaults, system YAML, user YAML,
/// env vars, and CLI flags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveConfig {
    pub config: AppConfig,
    pub warnings: Vec<ConfigWarning>,
}

impl EffectiveConfig {
    /// Renders the effective merged configuration as lean YAML.
    pub fn render_yaml(&self) -> Result<String, ConfigError> {
        serde_yaml_ng::to_string(&self.config).map_err(|err| ConfigError::Schema {
            message: err.to_string(),
        })
    }
}

/// Underlying parse error preserved by [`ConfigError::InvalidValue`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigParseError {
    #[error(transparent)]
    Addr(#[from] std::net::AddrParseError),
    #[error(transparent)]
    Url(#[from] url::ParseError),
}

/// Typed errors returned when loading or validating configuration.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error(transparent)]
    Loader(#[from] cli_plugin_config::ConfigError),
    #[error("invalid value for {key:?} ({value:?}): {reason}")]
    InvalidValue {
        key: String,
        value: String,
        reason: String,
        #[source]
        source: Option<ConfigParseError>,
    },
    #[error("merged config does not match schema: {message}")]
    Schema { message: String },
}

impl AppConfig {
    /// Expands a leading `~/` in `storage.db_path` against `home_dir`.
    pub fn resolved_db_path(&self, home_dir: Option<&Path>) -> PathBuf {
        resolve_sqlite_db_path(&self.storage.db_path, home_dir)
    }

    pub fn bind_addr(&self) -> Result<std::net::SocketAddr, ConfigError> {
        let ip: IpAddr = self
            .server
            .host
            .parse()
            .map_err(|err| ConfigError::InvalidValue {
                key: "server.host".to_owned(),
                value: self.server.host.clone(),
                reason: "must be a valid IPv4 or IPv6 address".to_owned(),
                source: Some(ConfigParseError::Addr(err)),
            })?;
        Ok(std::net::SocketAddr::new(ip, self.server.port))
    }
}
