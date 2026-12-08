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
    /// Broker logging settings.
    pub logging: LoggingConfig,
    /// Message and session list display formatting settings.
    pub display: DisplayConfig,
    /// Launch UX and multiplexer title synchronization settings.
    pub launch: LaunchConfig,
}

/// Streamable HTTP MCP server listener configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    /// Loopback interface address to bind the Streamable HTTP MCP server (valid IPv4 or IPv6 address, e.g. "127.0.0.1" or "::1").
    pub host: String,
    /// TCP port for the Streamable HTTP MCP server (1..=65535).
    #[schemars(range(min = 1))]
    pub port: u16,
    /// Non-empty HTTP path starting with "/" where the Streamable HTTP MCP endpoint is mounted.
    #[schemars(length(min = 2))]
    pub mcp_path: String,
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
}

/// Session liveness and `wait_for_message` configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionsConfig {
    /// Duration in seconds after a session's last heartbeat before it is considered stale and pruned from active listings (>= 1).
    #[schemars(range(min = 1))]
    pub ttl_seconds: u64,
    /// Upper bound in seconds on `wait_for_message` blocking duration; 0 disables the cap so background listeners can wait indefinitely.
    pub max_wait_seconds: u64,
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
    /// Synchronizes `cmux` tab title, `tmux` window title, or OSC 2 terminal title with the resolved session name.
    pub sync_mux_title: bool,
    /// Opt-in flag allowing `cmux rename-workspace` in addition to `cmux rename-tab`; disabled by default so multi-tab workspaces are never clobbered.
    pub sync_cmux_workspace: bool,
}

/// Origin layer for an effective configuration value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigSource {
    Defaults,
    User(PathBuf),
    Env(String),
    Flag(String),
}

impl fmt::Display for ConfigSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Defaults => f.write_str("defaults"),
            Self::User(path) => write!(f, "user: {}", path.display()),
            Self::Env(var) => write!(f, "env: {var}"),
            Self::Flag(flag) => write!(f, "flag: {flag}"),
        }
    }
}

/// Sparse CLI flag overrides applied as the highest-precedence layer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FlagOverrides {
    pub host: Option<String>,
    pub port: Option<u16>,
    pub mcp_path: Option<String>,
    pub db_path: Option<String>,
    pub ttl_seconds: Option<u64>,
    pub log_level: Option<String>,
    pub prompt_name: Option<PromptNamePolicy>,
}

/// Merged configuration paired with per-key provenance and deprecation warnings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveConfig {
    pub config: AppConfig,
    pub provenance: BTreeMap<String, ConfigSource>,
    pub warnings: Vec<String>,
}

/// Underlying parse error preserved by [`ConfigError::InvalidValue`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigParseError {
    #[error(transparent)]
    Addr(#[from] std::net::AddrParseError),
    #[error(transparent)]
    Int(#[from] std::num::ParseIntError),
}

/// Typed errors returned when loading or validating configuration.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    #[error("failed to parse YAML in {source_label}: {message}")]
    Parse {
        source_label: String,
        message: String,
    },
    #[error("failed to read config file {path}: {message}")]
    ReadFile { path: String, message: String },
    #[error("unknown config key {key:?} in {source_label}{suggestion}")]
    UnknownKey {
        key: String,
        source_label: String,
        suggestion: String,
    },
    #[error("invalid value for {key:?} ({value:?}) from {source_label}: {reason}")]
    InvalidValue {
        key: String,
        value: String,
        source_label: String,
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
        if self.storage.db_path == ":memory:" {
            return PathBuf::from(":memory:");
        }
        if let Some(rest) = self.storage.db_path.strip_prefix("~/")
            && let Some(home) = home_dir
        {
            return home.join(rest);
        }
        PathBuf::from(&self.storage.db_path)
    }

    pub fn bind_addr(&self) -> Result<std::net::SocketAddr, ConfigError> {
        let ip: IpAddr = self
            .server
            .host
            .parse()
            .map_err(|err| ConfigError::InvalidValue {
                key: "server.host".to_owned(),
                value: self.server.host.clone(),
                source_label: "effective".to_owned(),
                reason: "must be a valid IPv4 or IPv6 address".to_owned(),
                source: Some(ConfigParseError::Addr(err)),
            })?;
        Ok(std::net::SocketAddr::new(ip, self.server.port))
    }
}
