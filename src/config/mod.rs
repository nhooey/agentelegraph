//! Shipped-defaults YAML configuration loader backed by `cli-plugin-config`,
//! with auto-generated JSON Schema (serialized in YAML), optional system
//! configuration (`--system-config`, `AGENTELEGRAPH_SYSTEM_CONFIG`, or
//! `/etc/agentelegraph/config.yaml`), sparse user overrides,
//! `AGENTELEGRAPH__*` environment variables, CLI flags, legacy key bridging,
//! and strict unknown-key rejection via `#[serde(deny_unknown_fields)]`.
//!
//! # Configuration format boundary
//!
//! All `agentelegraph`-owned configuration files use pure YAML:
//! `config/defaults.yaml`, `config/schema.yaml`, the optional system config,
//! and the user override file at `$XDG_CONFIG_HOME/agentelegraph/config.yaml`.
//! External harness manifests, hook stdin/stdout envelopes, and machine-written
//! state or cache files remain JSON by protocol boundary.

mod legacy;
mod model;
mod schema;
#[cfg(test)]
mod tests;
mod validate;

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use cli_plugin_config::{LoadSpec, NamedYaml};

pub use model::{
    AppConfig, ConfigError, ConfigParseError, ConfigWarning, DEFAULT_MULTIPLEXER_PLUGIN_TIMEOUT_MS,
    DEFAULT_STORAGE_PLUGIN_TIMEOUT_MS, DisplayConfig, EffectiveConfig, ExternalPluginConfig,
    FlagOverrides, HooksConfig, LaunchConfig, LogLevel, LoggingConfig, MessagesConfig,
    MultiplexerFallback, MultiplexerPluginConfig, MultiplexerPluginDomainConfig, PluginsConfig,
    PolicyConfig, PolicyGrant, ProgrammaticRenderPolicy, PromptNamePolicy, ProxyConfig,
    RestartPolicy, ServerConfig, SessionsConfig, SqliteBackendOptions, SqliteSynchronous,
    StartupMode, StaticIdentityConfig, StorageBackendConfig, StorageConfig,
    StoragePluginDomainConfig,
};
pub use schema::{SHIPPED_SCHEMA, render_schema_yaml};

use legacy::bridge_legacy_keys;
use validate::validate_config;

/// Application name used for XDG config discovery and `AGENTELEGRAPH__*` env overrides.
pub const APP_NAME: &str = "agentelegraph";

/// Environment variable overriding the optional system configuration file path.
pub const SYSTEM_CONFIG_ENV_VAR: &str = "AGENTELEGRAPH_SYSTEM_CONFIG";

/// Default filesystem path checked for optional system-level configuration.
pub const DEFAULT_SYSTEM_CONFIG_PATH: &str = "/etc/agentelegraph/config.yaml";

/// Complete shipped defaults file embedded at compile time.
pub const SHIPPED_DEFAULTS: &str = include_str!("../../config/defaults.yaml");

const ENV_PREFIX: &str = "AGENTELEGRAPH__";

/// Resolved system configuration file path paired with whether its presence is required.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SystemConfigSource {
    /// Explicitly requested via `--system-config` or `AGENTELEGRAPH_SYSTEM_CONFIG` (must exist).
    Explicit(PathBuf),
    /// Conventional system path such as `/etc/agentelegraph/config.yaml` (ignored when absent).
    Default(PathBuf),
}

/// Resolves the system configuration file source from CLI flag, environment variable,
/// or fallback default path.
pub(crate) fn resolve_system_config_source(
    flag_path: Option<&Path>,
    env_vars: &BTreeMap<String, String>,
    default_path: &Path,
) -> SystemConfigSource {
    if let Some(path) = flag_path {
        return SystemConfigSource::Explicit(path.to_path_buf());
    }
    if let Some(raw) = env_vars.get(SYSTEM_CONFIG_ENV_VAR)
        && !raw.trim().is_empty()
    {
        return SystemConfigSource::Explicit(PathBuf::from(raw));
    }
    SystemConfigSource::Default(default_path.to_path_buf())
}

/// Resolves `$XDG_CONFIG_HOME/agentelegraph/config.yaml` (falling back to
/// `~/.config/agentelegraph/config.yaml`) via `cli-plugin-config` / `etcetera`.
pub fn default_user_config_path() -> Result<PathBuf, ConfigError> {
    Ok(cli_plugin_config::xdg_config_path(APP_NAME)?)
}

/// Loads and merges configuration from shipped defaults, optional system YAML,
/// optional user YAML, `AGENTELEGRAPH__*` environment variables, and CLI flags.
///
/// Precedence order (lowest to highest):
/// shipped defaults → optional system YAML → sparse user YAML →
/// `AGENTELEGRAPH__*` environment variables → CLI flags.
pub fn load_config_layers(
    system_file: Option<(&Path, &str)>,
    user_file: Option<(&Path, &str)>,
    env_vars: &BTreeMap<String, String>,
    flags: &FlagOverrides,
) -> Result<EffectiveConfig, ConfigError> {
    let env_overrides = collect_env_overrides(env_vars);
    let env_sources: BTreeMap<String, String> = env_overrides
        .iter()
        .map(|entry| (entry.dotted_path.clone(), entry.var_name.clone()))
        .collect();
    let cli_sets: Vec<String> = env_overrides
        .into_iter()
        .map(|entry| format!("{}={}", entry.dotted_path, entry.raw_value))
        .chain(collect_flag_sets(flags))
        .collect();

    let empty_env = BTreeMap::new();
    let system_label = system_file.map(|(path, _)| format!("system: {}", path.display()));
    let user_label = user_file.map(|(path, _)| format!("user: {}", path.display()));

    let mut spec = LoadSpec::new(APP_NAME, SHIPPED_DEFAULTS, &empty_env, &cli_sets);
    // `cli-plugin-config` merges `defaults -> user_yaml -> project_yaml -> env -> cli_sets`.
    // We place the optional system config in slot 2 and sparse user config in slot 3 with
    // project trust-boundary filtering disabled so user configs retain full plugin privileges
    // while strictly outranking system defaults.
    spec.enforce_project_trust_boundary = false;
    if let (Some(label), Some((_, yaml))) = (system_label.as_deref(), system_file) {
        spec.user_yaml = Some(NamedYaml { label, yaml });
    }
    if let (Some(label), Some((_, yaml))) = (user_label.as_deref(), user_file) {
        spec.project_yaml = Some(NamedYaml { label, yaml });
    }

    let loaded = cli_plugin_config::load_from::<AppConfig>(&spec)?;
    let (config, warnings) = bridge_legacy_keys(&loaded, &env_sources, flags);
    validate_config(&config)?;
    Ok(EffectiveConfig { config, warnings })
}

/// Loads and merges configuration from shipped defaults, optional user YAML,
/// `AGENTELEGRAPH__*` environment variables, and CLI flags.
pub fn load_config(
    user_file: Option<(&Path, &str)>,
    env_vars: &BTreeMap<String, String>,
    flags: &FlagOverrides,
) -> Result<EffectiveConfig, ConfigError> {
    load_config_layers(None, user_file, env_vars, flags)
}

/// Loads the complete shipped defaults from `config/defaults.yaml` with no system, user, env, or flag overrides.
pub fn load_shipped_defaults() -> Result<EffectiveConfig, ConfigError> {
    load_config_layers(None, None, &BTreeMap::new(), &FlagOverrides::default())
}

/// Convenience shell helper reading the optional system config file, optional user config file,
/// and `std::env::vars()`.
pub fn load_from_environment(
    explicit_config_path: Option<&Path>,
    flags: &FlagOverrides,
) -> Result<EffectiveConfig, ConfigError> {
    let env_vars: BTreeMap<String, String> = std::env::vars().collect();

    let system_source = resolve_system_config_source(
        flags.system_config.as_deref(),
        &env_vars,
        Path::new(DEFAULT_SYSTEM_CONFIG_PATH),
    );
    let loaded_system = match system_source {
        SystemConfigSource::Explicit(path) => read_config_file(&path, true)?,
        SystemConfigSource::Default(path) => read_config_file(&path, false)?,
    };

    let (user_path, user_required) = match explicit_config_path {
        Some(path) => (path.to_path_buf(), true),
        None => (default_user_config_path()?, false),
    };
    let loaded_user = read_config_file(&user_path, user_required)?;

    let system_ref = loaded_system
        .as_ref()
        .map(|(path, text)| (path.as_path(), text.as_str()));
    let user_ref = loaded_user
        .as_ref()
        .map(|(path, text)| (path.as_path(), text.as_str()));
    load_config_layers(system_ref, user_ref, &env_vars, flags)
}

fn read_config_file(path: &Path, required: bool) -> Result<Option<(PathBuf, String)>, ConfigError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some((path.to_path_buf(), text))),
        Err(source) if !required && source.kind() == ErrorKind::NotFound => Ok(None),
        Err(source) => Err(cli_plugin_config::ConfigError::Io {
            path: path.to_path_buf(),
            source,
        }
        .into()),
    }
}

struct EnvOverride {
    var_name: String,
    dotted_path: String,
    raw_value: String,
}

/// Translates `AGENTELEGRAPH__<SECTION>__<KEY>` environment variables into dotted
/// `key.path` overrides while preserving snake_case field names.
fn collect_env_overrides(env_vars: &BTreeMap<String, String>) -> Vec<EnvOverride> {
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
            Some(EnvOverride {
                var_name: var_name.clone(),
                dotted_path: segments.join("."),
                raw_value: raw_val.clone(),
            })
        })
        .collect()
}

fn quote_yaml_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| format!("{value:?}"))
}

fn collect_flag_sets(flags: &FlagOverrides) -> Vec<String> {
    let candidates: [Option<String>; 9] = [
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
            .storage_backend
            .as_deref()
            .map(|v| format!("plugins.storage.backend={}", quote_yaml_string(v))),
        flags.db_path.as_deref().map(|v| {
            format!(
                "plugins.storage.backends.sqlite.options.db_path={}",
                quote_yaml_string(v)
            )
        }),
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
