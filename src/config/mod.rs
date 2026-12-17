//! Shipped-defaults YAML configuration loader backed by `cli-plugin-config`,
//! with auto-generated JSON Schema (serialized in YAML), sparse user overrides,
//! `AGENTELEGRAPH__*` environment variables, CLI flags, and strict unknown-key
//! rejection via `#[serde(deny_unknown_fields)]`.
//!
//! # Configuration format boundary
//!
//! All `agentelegraph`-owned configuration files use pure YAML:
//! `config/defaults.yaml`, `config/schema.yaml`, and the user override file at
//! `$XDG_CONFIG_HOME/agentelegraph/config.yaml`.
//! External harness manifests, hook stdin/stdout envelopes, and machine-written
//! state or cache files remain JSON by protocol boundary.

mod model;
mod schema;
#[cfg(test)]
mod tests;
mod validate;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use cli_plugin_config::{LoadSpec, NamedYaml};

pub use model::{
    AppConfig, ConfigError, ConfigParseError, DEFAULT_MULTIPLEXER_PLUGIN_TIMEOUT_MS,
    DEFAULT_STORAGE_PLUGIN_TIMEOUT_MS, DisplayConfig, EffectiveConfig, ExternalPluginConfig,
    FlagOverrides, HooksConfig, LaunchConfig, LogLevel, LoggingConfig, MultiplexerFallback,
    MultiplexerPluginConfig, MultiplexerPluginDomainConfig, PluginsConfig,
    ProgrammaticRenderPolicy, PromptNamePolicy, ProxyConfig, RestartPolicy, ServerConfig,
    SessionsConfig, SqliteBackendOptions, SqliteSynchronous, StartupMode, StorageBackendConfig,
    StorageConfig, StoragePluginDomainConfig,
};
pub use schema::{SHIPPED_SCHEMA, render_schema_yaml};

use validate::validate_config;

/// Application name used for XDG config discovery and `AGENTELEGRAPH__*` env overrides.
pub const APP_NAME: &str = "agentelegraph";

/// Complete shipped defaults file embedded at compile time.
pub const SHIPPED_DEFAULTS: &str = include_str!("../../config/defaults.yaml");

const ENV_PREFIX: &str = "AGENTELEGRAPH__";

/// Resolves `$XDG_CONFIG_HOME/agentelegraph/config.yaml` (falling back to
/// `~/.config/agentelegraph/config.yaml`) via `cli-plugin-config` / `etcetera`.
pub fn default_user_config_path() -> Result<PathBuf, ConfigError> {
    Ok(cli_plugin_config::xdg_config_path(APP_NAME)?)
}

/// Loads and merges configuration from shipped defaults, optional user YAML,
/// `AGENTELEGRAPH__*` environment variables, and CLI flags.
pub fn load_config(
    user_file: Option<(&Path, &str)>,
    env_vars: &BTreeMap<String, String>,
    flags: &FlagOverrides,
) -> Result<EffectiveConfig, ConfigError> {
    let mut cli_sets = collect_env_sets(env_vars);
    cli_sets.extend(collect_flag_sets(flags));

    let empty_env = BTreeMap::new();
    let user_label = user_file.map(|(path, _)| format!("user: {}", path.display()));
    let mut spec = LoadSpec::new(APP_NAME, SHIPPED_DEFAULTS, &empty_env, &cli_sets);
    if let (Some(label), Some((_, yaml))) = (user_label.as_deref(), user_file) {
        spec.user_yaml = Some(NamedYaml { label, yaml });
    }

    let loaded = cli_plugin_config::load_from::<AppConfig>(&spec)?;
    validate_config(&loaded.value)?;
    Ok(EffectiveConfig {
        config: loaded.value,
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
    let user_path = match explicit_config_path {
        Some(path) => path.to_path_buf(),
        None => default_user_config_path()?,
    };

    let loaded_user = if explicit_config_path.is_some() || user_path.exists() {
        let text = std::fs::read_to_string(&user_path).map_err(|source| {
            cli_plugin_config::ConfigError::Io {
                path: user_path.clone(),
                source,
            }
        })?;
        Some((user_path, text))
    } else {
        None
    };

    let env_vars: BTreeMap<String, String> = std::env::vars().collect();
    let user_ref = loaded_user
        .as_ref()
        .map(|(path, text)| (path.as_path(), text.as_str()));
    load_config(user_ref, &env_vars, flags)
}

/// Translates `AGENTELEGRAPH__<SECTION>__<KEY>` environment variables into dotted
/// `key.path=yaml_value` overrides while preserving snake_case field names.
fn collect_env_sets(env_vars: &BTreeMap<String, String>) -> Vec<String> {
    env_vars
        .iter()
        .filter_map(|(var_name, raw_val)| {
            let remainder = var_name.strip_prefix(ENV_PREFIX)?;
            let segments: Vec<String> = remainder
                .split("__")
                .filter(|seg| !seg.is_empty())
                .map(str::to_ascii_lowercase)
                .collect();
            if segments.is_empty() {
                return None;
            }
            Some(format!("{}={raw_val}", segments.join(".")))
        })
        .collect()
}

fn quote_yaml_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| format!("{value:?}"))
}

fn collect_flag_sets(flags: &FlagOverrides) -> Vec<String> {
    let candidates: [Option<String>; 8] = [
        flags
            .host
            .as_deref()
            .map(|v| format!("server.host={}", quote_yaml_string(v))),
        flags.port.map(|v| format!("server.port={v}")),
        flags
            .mcp_path
            .as_deref()
            .map(|v| format!("server.mcp_path={}", quote_yaml_string(v))),
        flags
            .db_path
            .as_deref()
            .map(|v| format!("storage.db_path={}", quote_yaml_string(v))),
        flags
            .ttl_seconds
            .map(|v| format!("sessions.ttl_seconds={v}")),
        flags
            .log_level
            .as_deref()
            .map(|v| format!("logging.level={}", quote_yaml_string(v))),
        flags
            .prompt_name
            .map(|policy| format!("launch.prompt_name={}", quote_yaml_string(policy.as_str()))),
        flags
            .reconnect_timeout_seconds
            .map(|v| format!("proxy.reconnect_timeout_seconds={v}")),
    ];

    candidates.into_iter().flatten().collect()
}
