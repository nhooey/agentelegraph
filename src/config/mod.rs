//! Shipped-defaults configuration loader with sparse user overrides,
//! environment variables, CLI flags, strict unknown-key checking, and provenance.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Complete shipped defaults file embedded at compile time.
pub const SHIPPED_DEFAULTS: &str = include_str!("../../config/defaults.toml");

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
    "display.use_blockquote",
];

/// Validated runtime configuration.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppConfig {
    pub server: ServerConfig,
    pub storage: StorageConfig,
    pub sessions: SessionsConfig,
    pub logging: LoggingConfig,
    pub display: DisplayConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub mcp_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageConfig {
    pub db_path: String,
    pub busy_timeout_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionsConfig {
    pub ttl_seconds: u64,
    pub max_wait_seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoggingConfig {
    pub level: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplayConfig {
    pub register_prefix: String,
    pub inbound_prefix: String,
    pub outbound_prefix: String,
    pub sessions_prefix: String,
    pub session_emoji: String,
    pub thread_emoji: String,
    pub sequence_emoji: String,
    pub field_connector: String,
    pub group_separator: String,
    pub quote_thread: bool,
    pub underline_headers: bool,
    pub underline_char: String,
    pub use_blockquote: bool,
}

impl DisplayConfig {
    /// Converts this loaded configuration section into the core [`crate::core::display::DisplayFormat`].
    pub fn to_display_format(&self) -> crate::core::display::DisplayFormat {
        crate::core::display::DisplayFormat {
            register_prefix: self.register_prefix.clone(),
            inbound_prefix: self.inbound_prefix.clone(),
            outbound_prefix: self.outbound_prefix.clone(),
            sessions_prefix: self.sessions_prefix.clone(),
            session_emoji: self.session_emoji.clone(),
            thread_emoji: self.thread_emoji.clone(),
            sequence_emoji: self.sequence_emoji.clone(),
            field_connector: self.field_connector.clone(),
            group_separator: self.group_separator.clone(),
            quote_thread: self.quote_thread,
            underline_headers: self.underline_headers,
            underline_char: self.underline_char.clone(),
            use_blockquote: self.use_blockquote,
        }
    }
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
}

/// Merged configuration paired with per-key provenance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveConfig {
    pub config: AppConfig,
    pub provenance: BTreeMap<String, ConfigSource>,
}

/// Typed errors returned when loading or validating configuration.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    #[error("failed to parse TOML in {source_label}: {message}")]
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
            .map_err(|_| ConfigError::InvalidValue {
                key: "server.host".to_owned(),
                value: self.server.host.clone(),
                source_label: "effective".to_owned(),
                reason: "must be a valid IPv4 or IPv6 address".to_owned(),
            })?;
        Ok(std::net::SocketAddr::new(ip, self.server.port))
    }
}

impl EffectiveConfig {
    /// Renders the effective configuration with inline provenance comments.
    pub fn render_with_provenance(&self) -> String {
        let entries: [(&str, String); 21] = [
            ("server.host", format!("{:?}", self.config.server.host)),
            ("server.port", self.config.server.port.to_string()),
            (
                "server.mcp_path",
                format!("{:?}", self.config.server.mcp_path),
            ),
            (
                "storage.db_path",
                format!("{:?}", self.config.storage.db_path),
            ),
            (
                "storage.busy_timeout_ms",
                self.config.storage.busy_timeout_ms.to_string(),
            ),
            (
                "sessions.ttl_seconds",
                self.config.sessions.ttl_seconds.to_string(),
            ),
            (
                "sessions.max_wait_seconds",
                self.config.sessions.max_wait_seconds.to_string(),
            ),
            ("logging.level", format!("{:?}", self.config.logging.level)),
            (
                "display.register_prefix",
                format!("{:?}", self.config.display.register_prefix),
            ),
            (
                "display.inbound_prefix",
                format!("{:?}", self.config.display.inbound_prefix),
            ),
            (
                "display.outbound_prefix",
                format!("{:?}", self.config.display.outbound_prefix),
            ),
            (
                "display.sessions_prefix",
                format!("{:?}", self.config.display.sessions_prefix),
            ),
            (
                "display.session_emoji",
                format!("{:?}", self.config.display.session_emoji),
            ),
            (
                "display.thread_emoji",
                format!("{:?}", self.config.display.thread_emoji),
            ),
            (
                "display.sequence_emoji",
                format!("{:?}", self.config.display.sequence_emoji),
            ),
            (
                "display.field_connector",
                format!("{:?}", self.config.display.field_connector),
            ),
            (
                "display.group_separator",
                format!("{:?}", self.config.display.group_separator),
            ),
            (
                "display.quote_thread",
                self.config.display.quote_thread.to_string(),
            ),
            (
                "display.underline_headers",
                self.config.display.underline_headers.to_string(),
            ),
            (
                "display.underline_char",
                format!("{:?}", self.config.display.underline_char),
            ),
            (
                "display.use_blockquote",
                self.config.display.use_blockquote.to_string(),
            ),
        ];

        entries
            .into_iter()
            .map(|(key, rendered_val)| {
                let source = self
                    .provenance
                    .get(key)
                    .map_or_else(|| "defaults".to_owned(), ToString::to_string);
                format!("{key} = {rendered_val}  # {source}")
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Resolves the default user configuration path (`$XDG_CONFIG_HOME/agentelegraph/config.toml`).
pub fn default_user_config_path(
    xdg_config_home: Option<&str>,
    home_dir: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(xdg) = xdg_config_home.filter(|s| !s.trim().is_empty()) {
        return Some(PathBuf::from(xdg).join("agentelegraph").join("config.toml"));
    }
    home_dir.map(|home| {
        home.join(".config")
            .join("agentelegraph")
            .join("config.toml")
    })
}

/// Loads and merges configuration from shipped defaults, optional user file, environment map, and CLI flags.
pub fn load_config(
    user_file: Option<(&Path, &str)>,
    env_vars: &BTreeMap<String, String>,
    flags: &FlagOverrides,
) -> Result<EffectiveConfig, ConfigError> {
    let base_table = parse_toml_table(SHIPPED_DEFAULTS, "defaults")?;
    validate_keys(&base_table, "defaults")?;

    let mut merged = toml::Value::Table(base_table.clone());
    let mut provenance = BTreeMap::new();
    record_leaf_sources(&base_table, "", &ConfigSource::Defaults, &mut provenance);

    if let Some((path, contents)) = user_file {
        let label = path.display().to_string();
        let user_table = parse_toml_table(contents, &label)?;
        validate_keys(&user_table, &label)?;
        let source = ConfigSource::User(path.to_path_buf());
        merged = merge_values(merged, toml::Value::Table(user_table.clone()));
        record_leaf_sources(&user_table, "", &source, &mut provenance);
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
        merged
            .try_into()
            .map_err(|err: toml::de::Error| ConfigError::Schema {
                message: err.to_string(),
            })?;

    validate_config(&config, &provenance)?;

    Ok(EffectiveConfig { config, provenance })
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
        None => default_user_config_path(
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
    load_config(user_ref, &env_vars, flags)
}

fn parse_toml_table(text: &str, source_label: &str) -> Result<toml::Table, ConfigError> {
    if text.trim().is_empty() {
        return Ok(toml::Table::new());
    }
    text.parse::<toml::Table>()
        .map_err(|err| ConfigError::Parse {
            source_label: source_label.to_owned(),
            message: err.to_string(),
        })
}

fn validate_keys(table: &toml::Table, source_label: &str) -> Result<(), ConfigError> {
    let known: BTreeSet<&str> = KNOWN_KEYS.iter().copied().collect();
    let sections: BTreeSet<&str> = KNOWN_KEYS
        .iter()
        .filter_map(|key| key.split('.').next())
        .collect();

    for (key, value) in table {
        match value {
            toml::Value::Table(sub) => {
                if !sections.contains(key.as_str()) {
                    return Err(unknown_key_error(key, source_label, &known));
                }
                for (sub_key, sub_val) in sub {
                    let dotted = format!("{key}.{sub_key}");
                    if sub_val.is_table() || !known.contains(dotted.as_str()) {
                        return Err(unknown_key_error(&dotted, source_label, &known));
                    }
                }
            }
            toml::Value::String(_)
            | toml::Value::Integer(_)
            | toml::Value::Float(_)
            | toml::Value::Boolean(_)
            | toml::Value::Datetime(_)
            | toml::Value::Array(_) => {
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

fn merge_values(base: toml::Value, overlay: toml::Value) -> toml::Value {
    match (base, overlay) {
        (toml::Value::Table(mut base_map), toml::Value::Table(overlay_map)) => {
            for (k, v) in overlay_map {
                let next = match base_map.remove(&k) {
                    Some(existing) => merge_values(existing, v),
                    None => v,
                };
                base_map.insert(k, next);
            }
            toml::Value::Table(base_map)
        }
        (_, replacement) => replacement,
    }
}

fn record_leaf_sources(
    table: &toml::Table,
    prefix: &str,
    source: &ConfigSource,
    out: &mut BTreeMap<String, ConfigSource>,
) {
    for (key, value) in table {
        let dotted = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        match value {
            toml::Value::Table(sub) => record_leaf_sources(sub, &dotted, source, out),
            toml::Value::String(_)
            | toml::Value::Integer(_)
            | toml::Value::Float(_)
            | toml::Value::Boolean(_)
            | toml::Value::Datetime(_)
            | toml::Value::Array(_) => {
                out.insert(dotted, source.clone());
            }
        }
    }
}

fn set_dotted_key(root: toml::Value, dotted_key: &str, value: toml::Value) -> toml::Value {
    let mut parts = dotted_key.split('.');
    let (Some(section), Some(leaf)) = (parts.next(), parts.next()) else {
        return root;
    };
    let mut leaf_table = toml::Table::new();
    leaf_table.insert(leaf.to_owned(), value);
    let mut top = toml::Table::new();
    top.insert(section.to_owned(), toml::Value::Table(leaf_table));
    merge_values(root, toml::Value::Table(top))
}

fn collect_env_overrides(
    env_vars: &BTreeMap<String, String>,
) -> Result<Vec<(String, toml::Value, String)>, ConfigError> {
    let mapping: [(&str, &str, bool); 8] = [
        ("AGENTELEGRAPH_SERVER_HOST", "server.host", false),
        ("AGENTELEGRAPH_SERVER_PORT", "server.port", true),
        ("AGENTELEGRAPH_SERVER_MCP_PATH", "server.mcp_path", false),
        ("AGENTELEGRAPH_STORAGE_DB_PATH", "storage.db_path", false),
        (
            "AGENTELEGRAPH_STORAGE_BUSY_TIMEOUT_MS",
            "storage.busy_timeout_ms",
            true,
        ),
        (
            "AGENTELEGRAPH_SESSIONS_TTL_SECONDS",
            "sessions.ttl_seconds",
            true,
        ),
        (
            "AGENTELEGRAPH_SESSIONS_MAX_WAIT_SECONDS",
            "sessions.max_wait_seconds",
            true,
        ),
        ("AGENTELEGRAPH_LOGGING_LEVEL", "logging.level", false),
    ];

    mapping
        .into_iter()
        .filter_map(|(var, key, is_int)| {
            env_vars.get(var).map(|raw| {
                let parsed = if is_int {
                    raw.parse::<i64>().map(toml::Value::Integer).map_err(|_| {
                        ConfigError::InvalidValue {
                            key: key.to_owned(),
                            value: raw.clone(),
                            source_label: format!("env: {var}"),
                            reason: "must be an integer".to_owned(),
                        }
                    })?
                } else {
                    toml::Value::String(raw.clone())
                };
                Ok((key.to_owned(), parsed, var.to_owned()))
            })
        })
        .collect()
}

fn collect_flag_overrides(flags: &FlagOverrides) -> Vec<(String, toml::Value, String)> {
    let candidates: [Option<(&str, toml::Value, &str)>; 6] = [
        flags
            .host
            .as_ref()
            .map(|v| ("server.host", toml::Value::String(v.clone()), "--host")),
        flags
            .port
            .map(|v| ("server.port", toml::Value::Integer(i64::from(v)), "--port")),
        flags.mcp_path.as_ref().map(|v| {
            (
                "server.mcp_path",
                toml::Value::String(v.clone()),
                "--mcp-path",
            )
        }),
        flags.db_path.as_ref().map(|v| {
            (
                "storage.db_path",
                toml::Value::String(v.clone()),
                "--db-path",
            )
        }),
        flags.ttl_seconds.map(|v| {
            (
                "sessions.ttl_seconds",
                toml::Value::Integer(i64::try_from(v).unwrap_or(i64::MAX)),
                "--ttl-seconds",
            )
        }),
        flags.log_level.as_ref().map(|v| {
            (
                "logging.level",
                toml::Value::String(v.clone()),
                "--log-level",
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

    if config.server.host.parse::<IpAddr>().is_err() {
        return Err(ConfigError::InvalidValue {
            key: "server.host".to_owned(),
            value: config.server.host.clone(),
            source_label: source_of("server.host"),
            reason: "must be a valid IPv4 or IPv6 address".to_owned(),
        });
    }
    if config.server.port == 0 {
        return Err(ConfigError::InvalidValue {
            key: "server.port".to_owned(),
            value: config.server.port.to_string(),
            source_label: source_of("server.port"),
            reason: "must be in 1..=65535".to_owned(),
        });
    }
    if !config.server.mcp_path.starts_with('/') || config.server.mcp_path.len() < 2 {
        return Err(ConfigError::InvalidValue {
            key: "server.mcp_path".to_owned(),
            value: config.server.mcp_path.clone(),
            source_label: source_of("server.mcp_path"),
            reason: "must start with \"/\" and be non-empty".to_owned(),
        });
    }
    if config.storage.db_path.trim().is_empty() {
        return Err(ConfigError::InvalidValue {
            key: "storage.db_path".to_owned(),
            value: config.storage.db_path.clone(),
            source_label: source_of("storage.db_path"),
            reason: "must not be empty".to_owned(),
        });
    }
    if config.storage.busy_timeout_ms == 0 {
        return Err(ConfigError::InvalidValue {
            key: "storage.busy_timeout_ms".to_owned(),
            value: config.storage.busy_timeout_ms.to_string(),
            source_label: source_of("storage.busy_timeout_ms"),
            reason: "must be >= 1".to_owned(),
        });
    }
    if config.sessions.ttl_seconds == 0 {
        return Err(ConfigError::InvalidValue {
            key: "sessions.ttl_seconds".to_owned(),
            value: config.sessions.ttl_seconds.to_string(),
            source_label: source_of("sessions.ttl_seconds"),
            reason: "must be >= 1".to_owned(),
        });
    }
    const VALID_LEVELS: [&str; 5] = ["error", "warn", "info", "debug", "trace"];
    if !VALID_LEVELS.contains(&config.logging.level.as_str()) {
        return Err(ConfigError::InvalidValue {
            key: "logging.level".to_owned(),
            value: config.logging.level.clone(),
            source_label: source_of("logging.level"),
            reason: "must be one of \"error\", \"warn\", \"info\", \"debug\", \"trace\"".to_owned(),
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
            });
        }
    }
    if config.display.underline_headers && config.display.underline_char.chars().count() != 1 {
        return Err(ConfigError::InvalidValue {
            key: "display.underline_char".to_owned(),
            value: config.display.underline_char.clone(),
            source_label: source_of("display.underline_char"),
            reason: "must be a single character when display.underline_headers is true".to_owned(),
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
        for (idx, line) in lines.iter().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('[') {
                continue;
            }
            let prev = idx
                .checked_sub(1)
                .and_then(|i| lines.get(i))
                .map(|s| s.trim())
                .unwrap_or("");
            assert!(
                prev.starts_with('#'),
                "key line {trimmed:?} in config/defaults.toml must be preceded by a comment"
            );
        }
    }

    #[test]
    fn empty_user_config_matches_defaults() {
        let defaults = load_config(None, &BTreeMap::new(), &FlagOverrides::default()).unwrap();
        let empty = load_config(
            Some((Path::new("config.toml"), "")),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap();
        assert_eq!(defaults.config, empty.config);
    }

    #[test]
    fn sparse_user_env_and_flags_merge_with_provenance() {
        let user_toml = "[server]\nport = 8111\n";
        let env = BTreeMap::from([("AGENTELEGRAPH_LOGGING_LEVEL".to_owned(), "debug".to_owned())]);
        let flags = FlagOverrides {
            host: Some("::1".to_owned()),
            ..FlagOverrides::default()
        };

        let effective =
            load_config(Some((Path::new("/tmp/user.toml"), user_toml)), &env, &flags).unwrap();

        assert_eq!(effective.config.server.host, "::1");
        assert_eq!(effective.config.server.port, 8111);
        assert_eq!(effective.config.server.mcp_path, "/mcp");
        assert_eq!(effective.config.logging.level, "debug");
        assert_eq!(
            effective.provenance.get("server.host"),
            Some(&ConfigSource::Flag("--host".to_owned()))
        );
        assert_eq!(
            effective.provenance.get("server.port"),
            Some(&ConfigSource::User(PathBuf::from("/tmp/user.toml")))
        );
        assert_eq!(
            effective.provenance.get("logging.level"),
            Some(&ConfigSource::Env("AGENTELEGRAPH_LOGGING_LEVEL".to_owned()))
        );
        assert_eq!(
            effective.provenance.get("server.mcp_path"),
            Some(&ConfigSource::Defaults)
        );
    }

    #[test]
    fn unknown_key_fails_with_suggestion() {
        let err = load_config(
            Some((Path::new("user.toml"), "[server]\nprot = 9000\n")),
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
                Path::new("user.toml"),
                "[server]\ncompletely_unrelated_option = 9000\n",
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
    fn display_format_default_matches_shipped_defaults() {
        let effective = load_config(None, &BTreeMap::new(), &FlagOverrides::default()).unwrap();
        assert_eq!(
            effective.config.display.to_display_format(),
            crate::core::display::DisplayFormat::default()
        );
    }

    #[test]
    fn sparse_display_overrides_merge_and_validate() {
        let user_toml = r#"
[display]
inbound_prefix = "IN ❮"
underline_char = "═"
quote_thread = false
"#;
        let effective = load_config(
            Some((Path::new("user.toml"), user_toml)),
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
            Some(&ConfigSource::User(PathBuf::from("user.toml")))
        );
        assert_eq!(
            effective.provenance.get("display.outbound_prefix"),
            Some(&ConfigSource::Defaults)
        );

        let bad_underline = load_config(
            Some((
                Path::new("user.toml"),
                "[display]\nunderline_headers = true\nunderline_char = \"--\"\n",
            )),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap_err();
        assert!(bad_underline.to_string().contains("display.underline_char"));

        let empty_prefix = load_config(
            Some((
                Path::new("user.toml"),
                "[display]\ninbound_prefix = \"   \"\n",
            )),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap_err();
        assert!(empty_prefix.to_string().contains("display.inbound_prefix"));
    }
}
