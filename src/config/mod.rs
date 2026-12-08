//! Shipped-defaults YAML configuration loader with auto-generated JSON Schema
//! (serialized in YAML), sparse user overrides, environment variables,
//! CLI flags, strict unknown-key checking, and per-key provenance.
//!
//! # Configuration format boundary
//!
//! All `agentelegraph`-owned configuration files use YAML:
//! `config/defaults.yaml`, `config/schema.yaml`, and the user override file at
//! `$XDG_CONFIG_HOME/agentelegraph/config.yaml` (with `.yml` fallback).
//! External harness manifests, hook stdin/stdout envelopes, and machine-written
//! state or cache files remain JSON by protocol boundary.
//!
//! # Library boundary
//!
//! - YAML layering (shipped defaults + sparse user overrides + env/CLI precedence) and
//!   Levenshtein unknown-key suggestions are intentionally kept as small `std`-only
//!   helpers rather than pulling in a layered-config or string-distance crate.
//! - Watch item: track `serde-saphyr` as a potential pure-Rust successor to
//!   `serde_yaml_ng` once mature.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Complete shipped defaults file embedded at compile time.
pub const SHIPPED_DEFAULTS: &str = include_str!("../../config/defaults.yaml");

/// Complete JSON Schema for [`AppConfig`] serialized as YAML, embedded at compile time.
///
/// We ship JSON Schema serialized in YAML (`config/schema.yaml`) rather than a dedicated
/// YAML-only schema dialect (such as `yaml-schema` / `ys` in Rust, `Yamale`, or `Kwalify`)
/// because `yaml-language-server` natively supports JSON Schema in `.yaml` files for live
/// editor autocomplete, hover documentation, and validation across VS Code, Neovim, Zed,
/// Helix, and JetBrains IDEs, whereas custom YAML-only schema dialects lack LSP support.
pub const SHIPPED_SCHEMA: &str = include_str!("../../config/schema.yaml");

/// Canonical dot-separated keys defined by the configuration schema.
pub const KNOWN_KEYS: &[&str] = &[
    "server.host",
    "server.port",
    "server.mcp_path",
    "storage.db_path",
    "storage.busy_timeout_ms",
    "sessions.ttl_seconds",
    "sessions.max_wait_seconds",
    "logging.level",
    "display.register_prefix",
    "display.inbound_prefix",
    "display.outbound_prefix",
    "display.sessions_prefix",
    "display.session_emoji",
    "display.thread_emoji",
    "display.sequence_emoji",
    "display.field_connector",
    "display.group_separator",
    "display.quote_thread",
    "display.underline_headers",
    "display.underline_char",
    "display.frame_body",
    "display.rule_max_width",
    "display.rule_fallback_width",
    "launch.prompt_name",
    "launch.name_shorthand",
    "launch.sync_mux_title",
    "launch.sync_cmux_workspace",
];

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

/// Message and session list display formatting configuration.
pub use crate::core::DisplayFormat as DisplayConfig;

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

/// Renders the JSON Schema for [`AppConfig`] serialized as YAML.
pub fn render_schema_yaml() -> Result<String, ConfigError> {
    let schema = schemars::schema_for!(AppConfig);
    serde_yaml_ng::to_string(&schema).map_err(|err| ConfigError::Schema {
        message: err.to_string(),
    })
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

impl EffectiveConfig {
    /// Renders the effective configuration as nested YAML with inline provenance comments.
    pub fn render_with_provenance(&self) -> String {
        let Ok(serde_yaml_ng::Value::Mapping(root)) = serde_yaml_ng::to_value(&self.config) else {
            return String::new();
        };

        render_provenance_lines(&root, "", 0, &self.provenance).join("\n")
    }
}

fn render_provenance_lines(
    mapping: &serde_yaml_ng::Mapping,
    prefix: &str,
    depth: usize,
    provenance: &BTreeMap<String, ConfigSource>,
) -> Vec<String> {
    let indent = "  ".repeat(depth);
    mapping
        .iter()
        .filter_map(|(key, value)| key.as_str().map(|key_str| (key_str, value)))
        .flat_map(|(key_str, value)| {
            let dotted = if prefix.is_empty() {
                key_str.to_owned()
            } else {
                format!("{prefix}.{key_str}")
            };
            match value {
                serde_yaml_ng::Value::Mapping(sub) if sub.is_empty() => {
                    vec![format!("{indent}{key_str}: {{}}")]
                }
                serde_yaml_ng::Value::Mapping(sub) => {
                    let mut section_lines = vec![format!("{indent}{key_str}:")];
                    section_lines.extend(render_provenance_lines(
                        sub,
                        &dotted,
                        depth + 1,
                        provenance,
                    ));
                    section_lines
                }
                serde_yaml_ng::Value::String(_)
                | serde_yaml_ng::Value::Number(_)
                | serde_yaml_ng::Value::Bool(_)
                | serde_yaml_ng::Value::Null
                | serde_yaml_ng::Value::Sequence(_)
                | serde_yaml_ng::Value::Tagged(_) => {
                    let rendered = render_yaml_leaf(value);
                    let source = provenance
                        .get(&dotted)
                        .map_or_else(|| "defaults".to_owned(), ToString::to_string)
                        .replace(['\r', '\n'], " ");
                    vec![format!("{indent}{key_str}: {rendered}  # {source}")]
                }
            }
        })
        .collect()
}

fn render_yaml_leaf(value: &serde_yaml_ng::Value) -> String {
    match value {
        serde_yaml_ng::Value::String(s) => {
            serde_json::to_string(s).unwrap_or_else(|_| format!("{s:?}"))
        }
        serde_yaml_ng::Value::Number(n) => n.to_string(),
        serde_yaml_ng::Value::Bool(b) => b.to_string(),
        serde_yaml_ng::Value::Null => "null".to_owned(),
        serde_yaml_ng::Value::Sequence(_) => serde_json::to_string(value).unwrap_or_else(|_| {
            serde_yaml_ng::to_string(value)
                .unwrap_or_default()
                .trim()
                .to_owned()
        }),
        serde_yaml_ng::Value::Mapping(_) | serde_yaml_ng::Value::Tagged(_) => {
            serde_yaml_ng::to_string(value)
                .unwrap_or_default()
                .trim()
                .to_owned()
        }
    }
}

/// Resolves the primary default user configuration path (`$XDG_CONFIG_HOME/agentelegraph/config.yaml`).
pub fn default_user_config_path(
    xdg_config_home: Option<&str>,
    home_dir: Option<&Path>,
) -> Option<PathBuf> {
    crate::util::xdg::resolve_app_config_dir(xdg_config_home, home_dir)
        .map(|dir| dir.join("config.yaml"))
}

/// Resolves the default user configuration path on disk, preferring `config.yaml`
/// and falling back to `config.yml` when `config.yaml` does not exist.
pub fn resolve_default_user_config_path(
    xdg_config_home: Option<&str>,
    home_dir: Option<&Path>,
) -> Option<PathBuf> {
    let dir = crate::util::xdg::resolve_app_config_dir(xdg_config_home, home_dir)?;
    let yaml_path = dir.join("config.yaml");
    if yaml_path.exists() {
        return Some(yaml_path);
    }
    let yml_path = dir.join("config.yml");
    if yml_path.exists() {
        return Some(yml_path);
    }
    Some(yaml_path)
}

/// Loads and merges configuration from shipped defaults, optional user file, environment map, and CLI flags.
pub fn load_config(
    user_file: Option<(&Path, &str)>,
    env_vars: &BTreeMap<String, String>,
    flags: &FlagOverrides,
) -> Result<EffectiveConfig, ConfigError> {
    let base_map = parse_yaml_mapping(SHIPPED_DEFAULTS, "defaults")?;
    validate_keys(&base_map, "defaults")?;

    let mut merged = serde_yaml_ng::Value::Mapping(base_map.clone());
    let mut provenance = BTreeMap::new();
    let mut warnings = Vec::new();
    record_leaf_sources(&base_map, "", &ConfigSource::Defaults, &mut provenance);

    if let Some((path, contents)) = user_file {
        let label = path.display().to_string();
        let mut user_map = parse_yaml_mapping(contents, &label)?;
        migrate_deprecated_keys(&mut user_map, &label, &mut warnings);
        validate_keys(&user_map, &label)?;
        let source = ConfigSource::User(path.to_path_buf());
        merged = merge_values(merged, serde_yaml_ng::Value::Mapping(user_map.clone()));
        record_leaf_sources(&user_map, "", &source, &mut provenance);
    }

    let env_entries = collect_env_overrides(env_vars)?;
    for (dotted_key, value, var_name) in env_entries {
        let source = ConfigSource::Env(var_name);
        merged = set_dotted_key(merged, &dotted_key, value);
        provenance.insert(dotted_key, source);
    }

    let flag_entries = collect_flag_overrides(flags);
    for (dotted_key, value, flag_name) in flag_entries {
        let source = ConfigSource::Flag(flag_name);
        merged = set_dotted_key(merged, &dotted_key, value);
        provenance.insert(dotted_key, source);
    }

    let config: AppConfig =
        serde_yaml_ng::from_value(merged).map_err(|err| ConfigError::Schema {
            message: err.to_string(),
        })?;

    validate_config(&config, &provenance)?;

    Ok(EffectiveConfig {
        config,
        provenance,
        warnings,
    })
}

/// Loads the complete shipped defaults from `config/defaults.yaml` with no user, env, or flag overrides.
pub fn load_shipped_defaults() -> Result<EffectiveConfig, ConfigError> {
    load_config(None, &BTreeMap::new(), &FlagOverrides::default())
}

/// Convenience shell helper reading the user config file (if present) and `std::env::vars()`.
pub fn load_from_environment(
    explicit_config_path: Option<&Path>,
    flags: &FlagOverrides,
) -> Result<EffectiveConfig, ConfigError> {
    let env_vars: BTreeMap<String, String> = std::env::vars().collect();
    let home = env_vars.get("HOME").map(PathBuf::from);
    let user_path = match explicit_config_path {
        Some(path) => Some(path.to_path_buf()),
        None => resolve_default_user_config_path(
            env_vars.get("XDG_CONFIG_HOME").map(String::as_str),
            home.as_deref(),
        ),
    };

    let loaded_user = match user_path {
        Some(path) if path.exists() => {
            let text = std::fs::read_to_string(&path).map_err(|err| ConfigError::ReadFile {
                path: path.display().to_string(),
                message: err.to_string(),
            })?;
            Some((path, text))
        }
        Some(path) if explicit_config_path.is_some() => {
            return Err(ConfigError::ReadFile {
                path: path.display().to_string(),
                message: "file does not exist".to_owned(),
            });
        }
        _ => None,
    };

    let user_ref = loaded_user
        .as_ref()
        .map(|(path, text)| (path.as_path(), text.as_str()));
    let effective = load_config(user_ref, &env_vars, flags)?;
    for warning in &effective.warnings {
        eprintln!("warning: {warning}");
    }
    Ok(effective)
}

fn migrate_deprecated_keys(
    mapping: &mut serde_yaml_ng::Mapping,
    source_label: &str,
    warnings: &mut Vec<String>,
) {
    let display_key = serde_yaml_ng::Value::String("display".to_owned());
    let Some(serde_yaml_ng::Value::Mapping(display_map)) = mapping.get_mut(&display_key) else {
        return;
    };

    let old_key = serde_yaml_ng::Value::String("body_wrap_width".to_owned());
    let Some(old_val) = display_map.remove(&old_key) else {
        return;
    };

    let new_key = serde_yaml_ng::Value::String("rule_max_width".to_owned());
    if display_map.contains_key(&new_key) {
        warnings.push(format!(
            "deprecated config key \"display.body_wrap_width\" in {source_label} will be removed in v0.2.0; ignoring it because \"display.rule_max_width\" is already set"
        ));
    } else {
        display_map.insert(new_key, old_val);
        warnings.push(format!(
            "deprecated config key \"display.body_wrap_width\" in {source_label} will be removed in v0.2.0; body line wrapping was removed, mapping value to \"display.rule_max_width\" (use \"display.rule_max_width\" and \"display.rule_fallback_width\" instead)"
        ));
    }
}

fn parse_yaml_mapping(
    text: &str,
    source_label: &str,
) -> Result<serde_yaml_ng::Mapping, ConfigError> {
    if text.trim().is_empty() {
        return Ok(serde_yaml_ng::Mapping::new());
    }
    let value: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(text).map_err(|err| ConfigError::Parse {
            source_label: source_label.to_owned(),
            message: err.to_string(),
        })?;
    match value {
        serde_yaml_ng::Value::Null => Ok(serde_yaml_ng::Mapping::new()),
        serde_yaml_ng::Value::Mapping(map) => Ok(map),
        serde_yaml_ng::Value::Bool(_)
        | serde_yaml_ng::Value::Number(_)
        | serde_yaml_ng::Value::String(_)
        | serde_yaml_ng::Value::Sequence(_)
        | serde_yaml_ng::Value::Tagged(_) => Err(ConfigError::Parse {
            source_label: source_label.to_owned(),
            message: "expected a top-level YAML mapping".to_owned(),
        }),
    }
}

fn validate_keys(mapping: &serde_yaml_ng::Mapping, source_label: &str) -> Result<(), ConfigError> {
    let known: BTreeSet<&str> = KNOWN_KEYS.iter().copied().collect();
    let sections: BTreeSet<&str> = KNOWN_KEYS
        .iter()
        .filter_map(|key| key.split('.').next())
        .collect();

    for (raw_key, value) in mapping {
        let Some(key) = raw_key.as_str() else {
            return Err(ConfigError::Parse {
                source_label: source_label.to_owned(),
                message: "expected string key in YAML mapping".to_owned(),
            });
        };
        match value {
            serde_yaml_ng::Value::Mapping(sub) => {
                if !sections.contains(key) {
                    return Err(unknown_key_error(key, source_label, &known));
                }
                for (raw_sub_key, sub_val) in sub {
                    let Some(sub_key) = raw_sub_key.as_str() else {
                        return Err(ConfigError::Parse {
                            source_label: source_label.to_owned(),
                            message: format!("expected string key under section {key:?}"),
                        });
                    };
                    let dotted = format!("{key}.{sub_key}");
                    if sub_val.is_mapping() || !known.contains(dotted.as_str()) {
                        return Err(unknown_key_error(&dotted, source_label, &known));
                    }
                }
            }
            serde_yaml_ng::Value::Null => {
                if !sections.contains(key) {
                    return Err(unknown_key_error(key, source_label, &known));
                }
            }
            serde_yaml_ng::Value::String(_)
            | serde_yaml_ng::Value::Number(_)
            | serde_yaml_ng::Value::Bool(_)
            | serde_yaml_ng::Value::Sequence(_)
            | serde_yaml_ng::Value::Tagged(_) => {
                return Err(unknown_key_error(key, source_label, &known));
            }
        }
    }
    Ok(())
}

const MAX_SUGGESTION_DISTANCE: usize = 4;

fn unknown_key_error(key: &str, source_label: &str, known: &BTreeSet<&str>) -> ConfigError {
    let closest = known
        .iter()
        .map(|candidate| (*candidate, levenshtein(key, candidate)))
        .min_by_key(|(_, dist)| *dist)
        .filter(|(_, dist)| *dist <= MAX_SUGGESTION_DISTANCE)
        .map(|(candidate, _)| candidate);
    let suggestion = match closest {
        Some(candidate) => format!("; did you mean {candidate:?}?"),
        None => String::new(),
    };
    ConfigError::UnknownKey {
        key: key.to_owned(),
        source_label: source_label.to_owned(),
        suggestion,
    }
}

fn merge_values(base: serde_yaml_ng::Value, overlay: serde_yaml_ng::Value) -> serde_yaml_ng::Value {
    match (base, overlay) {
        (
            serde_yaml_ng::Value::Mapping(mut base_map),
            serde_yaml_ng::Value::Mapping(overlay_map),
        ) => {
            for (k, v) in overlay_map {
                let next = match base_map.remove(&k) {
                    Some(existing) if v.is_null() && existing.is_mapping() => existing,
                    Some(existing) => merge_values(existing, v),
                    None => v,
                };
                base_map.insert(k, next);
            }
            serde_yaml_ng::Value::Mapping(base_map)
        }
        (_, replacement) => replacement,
    }
}

fn record_leaf_sources(
    mapping: &serde_yaml_ng::Mapping,
    prefix: &str,
    source: &ConfigSource,
    out: &mut BTreeMap<String, ConfigSource>,
) {
    for (raw_key, value) in mapping {
        let Some(key) = raw_key.as_str() else {
            continue;
        };
        let dotted = if prefix.is_empty() {
            key.to_owned()
        } else {
            format!("{prefix}.{key}")
        };
        match value {
            serde_yaml_ng::Value::Mapping(sub) => record_leaf_sources(sub, &dotted, source, out),
            serde_yaml_ng::Value::Null if prefix.is_empty() => {}
            serde_yaml_ng::Value::Null
            | serde_yaml_ng::Value::String(_)
            | serde_yaml_ng::Value::Number(_)
            | serde_yaml_ng::Value::Bool(_)
            | serde_yaml_ng::Value::Sequence(_)
            | serde_yaml_ng::Value::Tagged(_) => {
                out.insert(dotted, source.clone());
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnvValueKind {
    String,
    U64,
    Bool,
}

fn build_nested_value(segments: &[&str], value: serde_yaml_ng::Value) -> serde_yaml_ng::Value {
    match segments {
        [] => value,
        [head, rest @ ..] => {
            let mut mapping = serde_yaml_ng::Mapping::new();
            mapping.insert(
                serde_yaml_ng::Value::String((*head).to_owned()),
                build_nested_value(rest, value),
            );
            serde_yaml_ng::Value::Mapping(mapping)
        }
    }
}

fn set_dotted_key(
    root: serde_yaml_ng::Value,
    dotted_key: &str,
    value: serde_yaml_ng::Value,
) -> serde_yaml_ng::Value {
    let segments: Vec<&str> = dotted_key.split('.').collect();
    if segments.is_empty() || segments.iter().any(|segment| segment.is_empty()) {
        return root;
    }
    let overlay = build_nested_value(&segments, value);
    merge_values(root, overlay)
}

fn parse_env_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

fn parse_env_value(
    kind: EnvValueKind,
    key: &str,
    var: &str,
    raw: &str,
) -> Result<serde_yaml_ng::Value, ConfigError> {
    match kind {
        EnvValueKind::String => Ok(serde_yaml_ng::Value::String(raw.to_owned())),
        EnvValueKind::U64 => raw
            .parse::<u64>()
            .map(|n| serde_yaml_ng::Value::Number(serde_yaml_ng::Number::from(n)))
            .map_err(|err| ConfigError::InvalidValue {
                key: key.to_owned(),
                value: raw.to_owned(),
                source_label: format!("env: {var}"),
                reason: "must be a non-negative integer".to_owned(),
                source: Some(ConfigParseError::Int(err)),
            }),
        EnvValueKind::Bool => parse_env_bool(raw)
            .map(serde_yaml_ng::Value::Bool)
            .ok_or_else(|| ConfigError::InvalidValue {
                key: key.to_owned(),
                value: raw.to_owned(),
                source_label: format!("env: {var}"),
                reason: "must be a boolean (true, false, 1, or 0)".to_owned(),
                source: None,
            }),
    }
}

fn collect_env_overrides_with_mapping(
    env_vars: &BTreeMap<String, String>,
    mapping: &[(&str, &str, EnvValueKind)],
) -> Result<Vec<(String, serde_yaml_ng::Value, String)>, ConfigError> {
    mapping
        .iter()
        .filter_map(|(var, key, kind)| {
            env_vars.get(*var).map(|raw| {
                let parsed = parse_env_value(*kind, key, var, raw)?;
                Ok(((*key).to_owned(), parsed, (*var).to_owned()))
            })
        })
        .collect()
}

fn collect_env_overrides(
    env_vars: &BTreeMap<String, String>,
) -> Result<Vec<(String, serde_yaml_ng::Value, String)>, ConfigError> {
    let mapping: [(&str, &str, EnvValueKind); 12] = [
        (
            "AGENTELEGRAPH_SERVER_HOST",
            "server.host",
            EnvValueKind::String,
        ),
        (
            "AGENTELEGRAPH_SERVER_PORT",
            "server.port",
            EnvValueKind::U64,
        ),
        (
            "AGENTELEGRAPH_SERVER_MCP_PATH",
            "server.mcp_path",
            EnvValueKind::String,
        ),
        (
            "AGENTELEGRAPH_STORAGE_DB_PATH",
            "storage.db_path",
            EnvValueKind::String,
        ),
        (
            "AGENTELEGRAPH_STORAGE_BUSY_TIMEOUT_MS",
            "storage.busy_timeout_ms",
            EnvValueKind::U64,
        ),
        (
            "AGENTELEGRAPH_SESSIONS_TTL_SECONDS",
            "sessions.ttl_seconds",
            EnvValueKind::U64,
        ),
        (
            "AGENTELEGRAPH_SESSIONS_MAX_WAIT_SECONDS",
            "sessions.max_wait_seconds",
            EnvValueKind::U64,
        ),
        (
            "AGENTELEGRAPH_LOGGING_LEVEL",
            "logging.level",
            EnvValueKind::String,
        ),
        (
            "AGENTELEGRAPH_LAUNCH_PROMPT_NAME",
            "launch.prompt_name",
            EnvValueKind::String,
        ),
        (
            "AGENTELEGRAPH_LAUNCH_NAME_SHORTHAND",
            "launch.name_shorthand",
            EnvValueKind::Bool,
        ),
        (
            "AGENTELEGRAPH_LAUNCH_SYNC_MUX_TITLE",
            "launch.sync_mux_title",
            EnvValueKind::Bool,
        ),
        (
            "AGENTELEGRAPH_LAUNCH_SYNC_CMUX_WORKSPACE",
            "launch.sync_cmux_workspace",
            EnvValueKind::Bool,
        ),
    ];

    collect_env_overrides_with_mapping(env_vars, &mapping)
}

fn collect_flag_overrides(flags: &FlagOverrides) -> Vec<(String, serde_yaml_ng::Value, String)> {
    let candidates: [Option<(&str, serde_yaml_ng::Value, &str)>; 7] = [
        flags.host.as_ref().map(|v| {
            (
                "server.host",
                serde_yaml_ng::Value::String(v.clone()),
                "--host",
            )
        }),
        flags.port.map(|v| {
            (
                "server.port",
                serde_yaml_ng::Value::Number(serde_yaml_ng::Number::from(v)),
                "--port",
            )
        }),
        flags.mcp_path.as_ref().map(|v| {
            (
                "server.mcp_path",
                serde_yaml_ng::Value::String(v.clone()),
                "--mcp-path",
            )
        }),
        flags.db_path.as_ref().map(|v| {
            (
                "storage.db_path",
                serde_yaml_ng::Value::String(v.clone()),
                "--db-path",
            )
        }),
        flags.ttl_seconds.map(|v| {
            (
                "sessions.ttl_seconds",
                serde_yaml_ng::Value::Number(serde_yaml_ng::Number::from(v)),
                "--ttl-seconds",
            )
        }),
        flags.log_level.as_ref().map(|v| {
            (
                "logging.level",
                serde_yaml_ng::Value::String(v.clone()),
                "--log-level",
            )
        }),
        flags.prompt_name.map(|policy| {
            let flag = match policy {
                PromptNamePolicy::Always => "--prompt-name",
                PromptNamePolicy::Never => "--no-prompt-name",
                PromptNamePolicy::OnCollision => "--prompt-name=on-collision",
            };
            (
                "launch.prompt_name",
                serde_yaml_ng::Value::String(policy.as_str().to_owned()),
                flag,
            )
        }),
    ];

    candidates
        .into_iter()
        .flatten()
        .map(|(k, v, f)| (k.to_owned(), v, f.to_owned()))
        .collect()
}

fn validate_config(
    config: &AppConfig,
    provenance: &BTreeMap<String, ConfigSource>,
) -> Result<(), ConfigError> {
    let source_of = |key: &str| {
        provenance
            .get(key)
            .map_or_else(|| "defaults".to_owned(), ToString::to_string)
    };

    if let Err(err) = config.server.host.parse::<IpAddr>() {
        return Err(ConfigError::InvalidValue {
            key: "server.host".to_owned(),
            value: config.server.host.clone(),
            source_label: source_of("server.host"),
            reason: "must be a valid IPv4 or IPv6 address".to_owned(),
            source: Some(ConfigParseError::Addr(err)),
        });
    }
    if config.server.port == 0 {
        return Err(ConfigError::InvalidValue {
            key: "server.port".to_owned(),
            value: config.server.port.to_string(),
            source_label: source_of("server.port"),
            reason: "must be in 1..=65535".to_owned(),
            source: None,
        });
    }
    if !config.server.mcp_path.starts_with('/') || config.server.mcp_path.len() < 2 {
        return Err(ConfigError::InvalidValue {
            key: "server.mcp_path".to_owned(),
            value: config.server.mcp_path.clone(),
            source_label: source_of("server.mcp_path"),
            reason: "must start with \"/\" and be non-empty".to_owned(),
            source: None,
        });
    }
    if config.storage.db_path.trim().is_empty() {
        return Err(ConfigError::InvalidValue {
            key: "storage.db_path".to_owned(),
            value: config.storage.db_path.clone(),
            source_label: source_of("storage.db_path"),
            reason: "must not be empty".to_owned(),
            source: None,
        });
    }
    if config.storage.busy_timeout_ms == 0 {
        return Err(ConfigError::InvalidValue {
            key: "storage.busy_timeout_ms".to_owned(),
            value: config.storage.busy_timeout_ms.to_string(),
            source_label: source_of("storage.busy_timeout_ms"),
            reason: "must be >= 1".to_owned(),
            source: None,
        });
    }
    if config.sessions.ttl_seconds == 0 {
        return Err(ConfigError::InvalidValue {
            key: "sessions.ttl_seconds".to_owned(),
            value: config.sessions.ttl_seconds.to_string(),
            source_label: source_of("sessions.ttl_seconds"),
            reason: "must be >= 1".to_owned(),
            source: None,
        });
    }
    for (key, value) in [
        ("display.register_prefix", &config.display.register_prefix),
        ("display.inbound_prefix", &config.display.inbound_prefix),
        ("display.outbound_prefix", &config.display.outbound_prefix),
        ("display.sessions_prefix", &config.display.sessions_prefix),
    ] {
        if value.trim().is_empty() {
            return Err(ConfigError::InvalidValue {
                key: key.to_owned(),
                value: value.clone(),
                source_label: source_of(key),
                reason: "must not be empty".to_owned(),
                source: None,
            });
        }
    }
    if (config.display.underline_headers || config.display.frame_body)
        && config.display.underline_char.chars().count() != 1
    {
        return Err(ConfigError::InvalidValue {
            key: "display.underline_char".to_owned(),
            value: config.display.underline_char.clone(),
            source_label: source_of("display.underline_char"),
            reason: "must be a single character when display.underline_headers or display.frame_body is true".to_owned(),
            source: None,
        });
    }
    if config.display.rule_max_width < 20 {
        return Err(ConfigError::InvalidValue {
            key: "display.rule_max_width".to_owned(),
            value: config.display.rule_max_width.to_string(),
            source_label: source_of("display.rule_max_width"),
            reason: "must be >= 20".to_owned(),
            source: None,
        });
    }
    if config.display.rule_fallback_width < 20 {
        return Err(ConfigError::InvalidValue {
            key: "display.rule_fallback_width".to_owned(),
            value: config.display.rule_fallback_width.to_string(),
            source_label: source_of("display.rule_fallback_width"),
            reason: "must be >= 20".to_owned(),
            source: None,
        });
    }
    Ok(())
}

fn levenshtein(a: &str, b: &str) -> usize {
    let b_chars: Vec<char> = b.chars().collect();
    let initial: Vec<usize> = (0..=b_chars.len()).collect();
    a.chars()
        .enumerate()
        .fold(initial, |prev, (i, ac)| {
            let mut row = Vec::with_capacity(b_chars.len() + 1);
            row.push(i + 1);
            for (j, bc) in b_chars.iter().enumerate() {
                let cost = usize::from(ac != *bc);
                let del = prev[j + 1] + 1;
                let ins = row[j] + 1;
                let sub = prev[j] + cost;
                row.push(del.min(ins).min(sub));
            }
            row
        })
        .pop()
        .unwrap_or(0)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn shipped_defaults_parse_and_cover_exact_schema_keys() {
        let effective = load_config(None, &BTreeMap::new(), &FlagOverrides::default()).unwrap();
        let actual_keys: BTreeSet<&str> = effective.provenance.keys().map(String::as_str).collect();
        let expected_keys: BTreeSet<&str> = KNOWN_KEYS.iter().copied().collect();
        assert_eq!(actual_keys, expected_keys);
    }

    #[test]
    fn shipped_defaults_document_every_key_with_a_comment() {
        let lines: Vec<&str> = SHIPPED_DEFAULTS.lines().collect();
        assert_eq!(
            lines.first().copied(),
            Some("# yaml-language-server: $schema=./schema.yaml"),
            "config/defaults.yaml must start with the yaml-language-server schema directive"
        );
        for (idx, line) in lines.iter().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || !line.starts_with(' ') {
                continue;
            }
            let prev = idx
                .checked_sub(1)
                .and_then(|i| lines.get(i))
                .map(|s| s.trim())
                .unwrap_or("");
            assert!(
                prev.starts_with('#'),
                "key line {trimmed:?} in config/defaults.yaml must be preceded by a comment"
            );
        }
    }

    #[test]
    fn shipped_schema_yaml_matches_generated_schema() {
        let generated = render_schema_yaml().unwrap();
        if std::env::var_os("UPDATE_SCHEMA").is_some() {
            let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/schema.yaml");
            std::fs::write(path, &generated).unwrap();
            return;
        }
        assert_eq!(
            SHIPPED_SCHEMA.trim(),
            generated.trim(),
            "config/schema.yaml has drifted from schemars::schema_for!(AppConfig); regenerate with `UPDATE_SCHEMA=1 cargo test shipped_schema_yaml_matches_generated_schema`"
        );
    }

    #[test]
    fn empty_user_config_matches_defaults() {
        let defaults = load_config(None, &BTreeMap::new(), &FlagOverrides::default()).unwrap();
        let empty = load_config(
            Some((Path::new("config.yaml"), "")),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap();
        assert_eq!(defaults.config, empty.config);

        let comment_only = load_config(
            Some((Path::new("config.yaml"), "# only a comment\n")),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap();
        assert_eq!(defaults.config, comment_only.config);
    }

    #[test]
    fn sparse_user_env_and_flags_merge_with_provenance() {
        let user_yaml = "server:\n  port: 8111\n";
        let env = BTreeMap::from([("AGENTELEGRAPH_LOGGING_LEVEL".to_owned(), "debug".to_owned())]);
        let flags = FlagOverrides {
            host: Some("::1".to_owned()),
            ..FlagOverrides::default()
        };

        let effective =
            load_config(Some((Path::new("/tmp/user.yaml"), user_yaml)), &env, &flags).unwrap();

        assert_eq!(effective.config.server.host, "::1");
        assert_eq!(effective.config.server.port, 8111);
        assert_eq!(effective.config.server.mcp_path, "/mcp");
        assert_eq!(effective.config.logging.level, LogLevel::Debug);
        assert_eq!(
            effective.provenance.get("server.host"),
            Some(&ConfigSource::Flag("--host".to_owned()))
        );
        assert_eq!(
            effective.provenance.get("server.port"),
            Some(&ConfigSource::User(PathBuf::from("/tmp/user.yaml")))
        );
        assert_eq!(
            effective.provenance.get("logging.level"),
            Some(&ConfigSource::Env("AGENTELEGRAPH_LOGGING_LEVEL".to_owned()))
        );
        assert_eq!(
            effective.provenance.get("server.mcp_path"),
            Some(&ConfigSource::Defaults)
        );

        let rendered = effective.render_with_provenance();
        assert!(rendered.contains("server:\n"), "got:\n{rendered}");
        assert!(
            rendered.contains("  host: \"::1\"  # flag: --host"),
            "got:\n{rendered}"
        );
        assert!(
            rendered.contains("  port: 8111  # user: /tmp/user.yaml"),
            "got:\n{rendered}"
        );
        assert!(rendered.contains("logging:\n"), "got:\n{rendered}");
        assert!(
            rendered.contains("  level: \"debug\"  # env: AGENTELEGRAPH_LOGGING_LEVEL"),
            "got:\n{rendered}"
        );
        assert!(
            rendered.contains("  mcp_path: \"/mcp\"  # defaults"),
            "got:\n{rendered}"
        );
    }

    #[test]
    fn render_with_provenance_round_trips_through_load_config() {
        let user_yaml = "server:\n  port: 8111\ndisplay:\n  quote_thread: false\n";
        let env = BTreeMap::from([("AGENTELEGRAPH_LOGGING_LEVEL".to_owned(), "debug".to_owned())]);
        let flags = FlagOverrides {
            host: Some("::1".to_owned()),
            ..FlagOverrides::default()
        };

        let effective =
            load_config(Some((Path::new("/tmp/user.yaml"), user_yaml)), &env, &flags).unwrap();
        let rendered = effective.render_with_provenance();

        let reloaded = load_config(
            Some((Path::new("/tmp/rendered.yaml"), &rendered)),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap();
        assert_eq!(reloaded.config, effective.config);
    }

    #[test]
    fn env_value_kind_bool_parses_valid_and_rejects_invalid_values() {
        let mapping = [(
            "AGENTELEGRAPH_LAUNCH_AUTO_REGISTER",
            "launch.auto_register",
            EnvValueKind::Bool,
        )];

        for (raw, expected) in [
            ("true", true),
            ("TRUE", true),
            (" True ", true),
            ("1", true),
            (" 1 ", true),
            ("false", false),
            ("FALSE", false),
            (" False ", false),
            ("0", false),
            (" 0 ", false),
        ] {
            let env = BTreeMap::from([(
                "AGENTELEGRAPH_LAUNCH_AUTO_REGISTER".to_owned(),
                raw.to_owned(),
            )]);
            let entries = collect_env_overrides_with_mapping(&env, &mapping).unwrap();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].0, "launch.auto_register");
            assert_eq!(entries[0].1, serde_yaml_ng::Value::Bool(expected));
            assert_eq!(entries[0].2, "AGENTELEGRAPH_LAUNCH_AUTO_REGISTER");
        }

        for invalid in ["", "yes", "no", "2", "on", "off", "truthy"] {
            let env = BTreeMap::from([(
                "AGENTELEGRAPH_LAUNCH_AUTO_REGISTER".to_owned(),
                invalid.to_owned(),
            )]);
            let err = collect_env_overrides_with_mapping(&env, &mapping).unwrap_err();
            assert!(
                matches!(
                    err,
                    ConfigError::InvalidValue {
                        ref key,
                        ref value,
                        ref source_label,
                        source: None,
                        ..
                    } if key == "launch.auto_register"
                        && value == invalid
                        && source_label == "env: AGENTELEGRAPH_LAUNCH_AUTO_REGISTER"
                ),
                "unexpected error for {invalid:?}: {err:?}"
            );
        }
    }

    #[test]
    fn set_dotted_key_handles_two_and_three_level_nested_keys() {
        let base = parse_yaml_mapping("server:\n  host: \"127.0.0.1\"\n", "test").unwrap();
        let root = serde_yaml_ng::Value::Mapping(base);

        let two_level = set_dotted_key(
            root,
            "server.port",
            serde_yaml_ng::Value::Number(serde_yaml_ng::Number::from(8123_u64)),
        );
        let three_level = set_dotted_key(
            two_level,
            "launch.claude.auto_register",
            serde_yaml_ng::Value::Bool(true),
        );
        let sibling_three_level = set_dotted_key(
            three_level,
            "launch.claude.check_broker",
            serde_yaml_ng::Value::Bool(false),
        );

        let root_map = sibling_three_level.as_mapping().unwrap();
        let server_map = root_map
            .get(serde_yaml_ng::Value::String("server".to_owned()))
            .and_then(serde_yaml_ng::Value::as_mapping)
            .unwrap();
        assert_eq!(
            server_map.get(serde_yaml_ng::Value::String("host".to_owned())),
            Some(&serde_yaml_ng::Value::String("127.0.0.1".to_owned()))
        );
        assert_eq!(
            server_map.get(serde_yaml_ng::Value::String("port".to_owned())),
            Some(&serde_yaml_ng::Value::Number(serde_yaml_ng::Number::from(
                8123_u64
            )))
        );

        let claude_map = root_map
            .get(serde_yaml_ng::Value::String("launch".to_owned()))
            .and_then(serde_yaml_ng::Value::as_mapping)
            .and_then(|launch| launch.get(serde_yaml_ng::Value::String("claude".to_owned())))
            .and_then(serde_yaml_ng::Value::as_mapping)
            .unwrap();
        assert_eq!(
            claude_map.get(serde_yaml_ng::Value::String("auto_register".to_owned())),
            Some(&serde_yaml_ng::Value::Bool(true))
        );
        assert_eq!(
            claude_map.get(serde_yaml_ng::Value::String("check_broker".to_owned())),
            Some(&serde_yaml_ng::Value::Bool(false))
        );
    }

    #[test]
    fn invalid_value_preserves_addr_and_int_parse_error_causes() {
        use std::error::Error as _;

        let mut cfg = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
            .unwrap()
            .config;
        cfg.server.host = "not-an-ip".to_owned();
        let bind_err = cfg.bind_addr().unwrap_err();
        let bind_cause = bind_err
            .source()
            .expect("bind_addr should preserve AddrParseError cause");
        assert!(
            matches!(
                bind_cause.downcast_ref::<ConfigParseError>(),
                Some(ConfigParseError::Addr(_))
            ),
            "expected ConfigParseError::Addr, got: {bind_cause:?}"
        );
        assert!(!bind_cause.to_string().is_empty());

        let validate_err = load_config(
            Some((Path::new("user.yaml"), "server:\n  host: \"not-an-ip\"\n")),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap_err();
        let validate_cause = validate_err
            .source()
            .expect("validate_config should preserve AddrParseError cause");
        assert!(
            matches!(
                validate_cause.downcast_ref::<ConfigParseError>(),
                Some(ConfigParseError::Addr(_))
            ),
            "expected ConfigParseError::Addr, got: {validate_cause:?}"
        );

        let env = BTreeMap::from([("AGENTELEGRAPH_SERVER_PORT".to_owned(), "abc".to_owned())]);
        let int_err = load_config(None, &env, &FlagOverrides::default()).unwrap_err();
        let int_cause = int_err
            .source()
            .expect("collect_env_overrides should preserve ParseIntError cause");
        assert!(
            matches!(
                int_cause.downcast_ref::<ConfigParseError>(),
                Some(ConfigParseError::Int(_))
            ),
            "expected ConfigParseError::Int, got: {int_cause:?}"
        );
        assert!(!int_cause.to_string().is_empty());
    }

    #[test]
    fn default_user_config_falls_back_to_yml_when_yaml_absent() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_dir = dir.path().join("agentelegraph");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let yml_path = cfg_dir.join("config.yml");
        std::fs::write(&yml_path, "server:\n  port: 7444\n").unwrap();

        let resolved =
            resolve_default_user_config_path(Some(&dir.path().display().to_string()), None);
        assert_eq!(resolved.as_deref(), Some(yml_path.as_path()));

        let yaml_path = cfg_dir.join("config.yaml");
        std::fs::write(&yaml_path, "server:\n  port: 7555\n").unwrap();
        let preferred =
            resolve_default_user_config_path(Some(&dir.path().display().to_string()), None);
        assert_eq!(preferred.as_deref(), Some(yaml_path.as_path()));
    }

    #[test]
    fn unknown_key_fails_with_suggestion() {
        let err = load_config(
            Some((Path::new("user.yaml"), "server:\n  prot: 9000\n")),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("\"server.prot\""), "got: {msg}");
        assert!(msg.contains("\"server.port\""), "got: {msg}");
    }

    #[test]
    fn distant_unknown_key_omits_suggestion() {
        let err = load_config(
            Some((
                Path::new("user.yaml"),
                "server:\n  completely_unrelated_option: 9000\n",
            )),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("\"server.completely_unrelated_option\""),
            "got: {msg}"
        );
        assert!(
            !msg.contains("did you mean"),
            "should not suggest distant key, got: {msg}"
        );
    }

    #[test]
    fn shipped_defaults_load_complete_display_config() {
        let effective = load_shipped_defaults().unwrap();
        let display = &effective.config.display;
        assert_eq!(display.register_prefix, "📡 ❯");
        assert_eq!(display.inbound_prefix, "📩 ❮❮❮");
        assert_eq!(display.outbound_prefix, "📤 ❯❯❯");
        assert_eq!(display.sessions_prefix, "📋 ❯");
        assert_eq!(display.session_emoji, "🤖");
        assert_eq!(display.thread_emoji, "🧵");
        assert_eq!(display.sequence_emoji, "🔖");
        assert_eq!(display.field_connector, "·");
        assert_eq!(display.group_separator, "  ");
        assert!(display.quote_thread);
        assert!(display.underline_headers);
        assert_eq!(display.underline_char, "─");
        assert!(display.frame_body);
        assert_eq!(display.rule_max_width, 120);
        assert_eq!(display.rule_fallback_width, 80);
        assert_eq!(
            effective.provenance.get("display.inbound_prefix"),
            Some(&ConfigSource::Defaults)
        );
    }

    #[test]
    fn sparse_display_overrides_merge_and_validate() {
        let user_yaml = r#"
display:
  inbound_prefix: "IN ❮"
  underline_char: "═"
  quote_thread: false
"#;
        let effective = load_config(
            Some((Path::new("user.yaml"), user_yaml)),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap();
        assert_eq!(effective.config.display.inbound_prefix, "IN ❮");
        assert_eq!(effective.config.display.outbound_prefix, "📤 ❯❯❯");
        assert_eq!(effective.config.display.underline_char, "═");
        assert!(!effective.config.display.quote_thread);
        assert_eq!(
            effective.provenance.get("display.inbound_prefix"),
            Some(&ConfigSource::User(PathBuf::from("user.yaml")))
        );
        assert_eq!(
            effective.provenance.get("display.outbound_prefix"),
            Some(&ConfigSource::Defaults)
        );

        let bad_underline = load_config(
            Some((
                Path::new("user.yaml"),
                "display:\n  underline_headers: true\n  underline_char: \"--\"\n",
            )),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap_err();
        assert!(bad_underline.to_string().contains("display.underline_char"));

        let empty_prefix = load_config(
            Some((
                Path::new("user.yaml"),
                "display:\n  inbound_prefix: \"   \"\n",
            )),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap_err();
        assert!(empty_prefix.to_string().contains("display.inbound_prefix"));

        let narrow_max = load_config(
            Some((Path::new("user.yaml"), "display:\n  rule_max_width: 19\n")),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap_err();
        assert!(narrow_max.to_string().contains("display.rule_max_width"));

        let narrow_fallback = load_config(
            Some((
                Path::new("user.yaml"),
                "display:\n  rule_fallback_width: 19\n",
            )),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap_err();
        assert!(
            narrow_fallback
                .to_string()
                .contains("display.rule_fallback_width")
        );
    }

    #[test]
    fn deprecated_body_wrap_width_warns_and_maps_to_rule_max_width() {
        let mapped = load_config(
            Some((Path::new("user.yaml"), "display:\n  body_wrap_width: 96\n")),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap();
        assert_eq!(mapped.config.display.rule_max_width, 96);
        assert_eq!(mapped.config.display.rule_fallback_width, 80);
        assert_eq!(
            mapped.provenance.get("display.rule_max_width"),
            Some(&ConfigSource::User(PathBuf::from("user.yaml")))
        );
        assert_eq!(mapped.warnings.len(), 1);
        assert!(mapped.warnings[0].contains("display.body_wrap_width"));
        assert!(mapped.warnings[0].contains("display.rule_max_width"));
        assert!(mapped.warnings[0].contains("v0.2.0"));

        let explicit_takes_precedence = load_config(
            Some((
                Path::new("user.yaml"),
                "display:\n  body_wrap_width: 72\n  rule_max_width: 108\n",
            )),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap();
        assert_eq!(explicit_takes_precedence.config.display.rule_max_width, 108);
        assert_eq!(explicit_takes_precedence.warnings.len(), 1);
        assert!(explicit_takes_precedence.warnings[0].contains("ignoring it"));

        let too_small = load_config(
            Some((Path::new("user.yaml"), "display:\n  body_wrap_width: 19\n")),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap_err();
        assert!(too_small.to_string().contains("display.rule_max_width"));
    }

    #[test]
    fn launch_defaults_deserialize_and_prompt_name_policy_variants_parse() {
        let defaults = load_config(None, &BTreeMap::new(), &FlagOverrides::default()).unwrap();
        assert_eq!(
            defaults.config.launch,
            LaunchConfig {
                prompt_name: PromptNamePolicy::OnCollision,
                name_shorthand: true,
                sync_mux_title: true,
                sync_cmux_workspace: false,
            }
        );

        for (raw, expected) in [
            ("on-collision", PromptNamePolicy::OnCollision),
            ("always", PromptNamePolicy::Always),
            ("never", PromptNamePolicy::Never),
        ] {
            let user_yaml = format!("launch:\n  prompt_name: {raw}\n");
            let effective = load_config(
                Some((Path::new("user.yaml"), &user_yaml)),
                &BTreeMap::new(),
                &FlagOverrides::default(),
            )
            .unwrap();
            assert_eq!(effective.config.launch.prompt_name, expected);
            assert_eq!(expected.as_str(), raw);
            assert_eq!(expected.to_string(), raw);
        }

        for invalid in ["on_collision", "sometimes", "true", ""] {
            let user_yaml = format!("launch:\n  prompt_name: {invalid:?}\n");
            let err = load_config(
                Some((Path::new("user.yaml"), &user_yaml)),
                &BTreeMap::new(),
                &FlagOverrides::default(),
            )
            .unwrap_err();
            assert!(
                matches!(err, ConfigError::Schema { .. }),
                "expected schema error for launch.prompt_name={invalid:?}, got: {err:?}"
            );
        }
    }

    #[test]
    fn launch_sparse_overrides_env_and_flag_precedence() {
        let user_yaml = "launch:\n  prompt_name: always\n  sync_cmux_workspace: true\n";
        let env = BTreeMap::from([
            (
                "AGENTELEGRAPH_LAUNCH_PROMPT_NAME".to_owned(),
                "never".to_owned(),
            ),
            (
                "AGENTELEGRAPH_LAUNCH_NAME_SHORTHAND".to_owned(),
                "false".to_owned(),
            ),
            (
                "AGENTELEGRAPH_LAUNCH_SYNC_MUX_TITLE".to_owned(),
                "0".to_owned(),
            ),
        ]);

        let env_effective = load_config(
            Some((Path::new("/tmp/user.yaml"), user_yaml)),
            &env,
            &FlagOverrides::default(),
        )
        .unwrap();
        assert_eq!(
            env_effective.config.launch,
            LaunchConfig {
                prompt_name: PromptNamePolicy::Never,
                name_shorthand: false,
                sync_mux_title: false,
                sync_cmux_workspace: true,
            }
        );
        assert_eq!(
            env_effective.provenance.get("launch.prompt_name"),
            Some(&ConfigSource::Env(
                "AGENTELEGRAPH_LAUNCH_PROMPT_NAME".to_owned()
            ))
        );
        assert_eq!(
            env_effective.provenance.get("launch.name_shorthand"),
            Some(&ConfigSource::Env(
                "AGENTELEGRAPH_LAUNCH_NAME_SHORTHAND".to_owned()
            ))
        );
        assert_eq!(
            env_effective.provenance.get("launch.sync_mux_title"),
            Some(&ConfigSource::Env(
                "AGENTELEGRAPH_LAUNCH_SYNC_MUX_TITLE".to_owned()
            ))
        );
        assert_eq!(
            env_effective.provenance.get("launch.sync_cmux_workspace"),
            Some(&ConfigSource::User(PathBuf::from("/tmp/user.yaml")))
        );

        let flag_always = FlagOverrides {
            prompt_name: Some(PromptNamePolicy::Always),
            ..FlagOverrides::default()
        };
        let always_effective = load_config(
            Some((Path::new("/tmp/user.yaml"), user_yaml)),
            &env,
            &flag_always,
        )
        .unwrap();
        assert_eq!(
            always_effective.config.launch.prompt_name,
            PromptNamePolicy::Always
        );
        assert_eq!(
            always_effective.provenance.get("launch.prompt_name"),
            Some(&ConfigSource::Flag("--prompt-name".to_owned()))
        );

        let flag_never = FlagOverrides {
            prompt_name: Some(PromptNamePolicy::Never),
            ..FlagOverrides::default()
        };
        let never_effective = load_config(
            Some((Path::new("/tmp/user.yaml"), user_yaml)),
            &BTreeMap::new(),
            &flag_never,
        )
        .unwrap();
        assert_eq!(
            never_effective.config.launch.prompt_name,
            PromptNamePolicy::Never
        );
        assert_eq!(
            never_effective.provenance.get("launch.prompt_name"),
            Some(&ConfigSource::Flag("--no-prompt-name".to_owned()))
        );

        let bad_bool_env = BTreeMap::from([(
            "AGENTELEGRAPH_LAUNCH_SYNC_CMUX_WORKSPACE".to_owned(),
            "yes".to_owned(),
        )]);
        let err = load_config(None, &bad_bool_env, &FlagOverrides::default()).unwrap_err();
        assert!(
            err.to_string().contains("launch.sync_cmux_workspace"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn unknown_launch_key_fails_with_suggestion() {
        let err = load_config(
            Some((Path::new("user.yaml"), "launch:\n  sync_mux_titel: false\n")),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("\"launch.sync_mux_titel\""), "got: {msg}");
        assert!(msg.contains("\"launch.sync_mux_title\""), "got: {msg}");
    }

    #[test]
    fn render_with_provenance_includes_launch_section_and_round_trips() {
        let user_yaml = "launch:\n  sync_cmux_workspace: true\n";
        let env = BTreeMap::from([(
            "AGENTELEGRAPH_LAUNCH_NAME_SHORTHAND".to_owned(),
            "false".to_owned(),
        )]);
        let flags = FlagOverrides {
            prompt_name: Some(PromptNamePolicy::Always),
            ..FlagOverrides::default()
        };

        let effective =
            load_config(Some((Path::new("/tmp/user.yaml"), user_yaml)), &env, &flags).unwrap();
        let rendered = effective.render_with_provenance();
        assert!(rendered.contains("launch:\n"), "got:\n{rendered}");
        assert!(
            rendered.contains("  prompt_name: \"always\"  # flag: --prompt-name"),
            "got:\n{rendered}"
        );
        assert!(
            rendered
                .contains("  name_shorthand: false  # env: AGENTELEGRAPH_LAUNCH_NAME_SHORTHAND"),
            "got:\n{rendered}"
        );
        assert!(
            rendered.contains("  sync_mux_title: true  # defaults"),
            "got:\n{rendered}"
        );
        assert!(
            rendered.contains("  sync_cmux_workspace: true  # user: /tmp/user.yaml"),
            "got:\n{rendered}"
        );

        let reloaded = load_config(
            Some((Path::new("/tmp/rendered.yaml"), &rendered)),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap();
        assert_eq!(reloaded.config, effective.config);
    }
}
