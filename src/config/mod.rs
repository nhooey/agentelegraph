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

mod env;
mod merge;
mod model;
mod provenance;
mod schema;
#[cfg(test)]
mod tests;
mod validate;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub use model::{
    AppConfig, ConfigError, ConfigParseError, ConfigSource, DEFAULT_MULTIPLEXER_PLUGIN_TIMEOUT_MS,
    DEFAULT_STORAGE_PLUGIN_TIMEOUT_MS, DisplayConfig, EffectiveConfig, ExternalPluginConfig,
    FlagOverrides, LaunchConfig, LogLevel, LoggingConfig, MultiplexerFallback,
    MultiplexerPluginConfig, MultiplexerPluginDomainConfig, PluginsConfig, PromptNamePolicy,
    RestartPolicy, ServerConfig, SessionsConfig, SqliteBackendOptions, StartupMode,
    StorageBackendConfig, StorageConfig, StoragePluginDomainConfig,
};
pub use schema::{SHIPPED_SCHEMA, render_schema_yaml};
pub use validate::KNOWN_KEYS;

use env::collect_env_overrides;
use merge::{
    collect_flag_overrides, merge_values, migrate_deprecated_keys, parse_yaml_mapping,
    set_dotted_key,
};
use provenance::record_leaf_sources;
use validate::{validate_config, validate_keys};

/// Complete shipped defaults file embedded at compile time.
pub const SHIPPED_DEFAULTS: &str = include_str!("../../config/defaults.yaml");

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
