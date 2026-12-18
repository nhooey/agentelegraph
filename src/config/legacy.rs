//! Legacy configuration key bridging and deprecation diagnostics.
//!
//! Maps deprecated flat keys (`storage.*`, `launch.sync_*`) onto their canonical
//! `plugins.*` equivalents while keeping legacy fields synchronized for callers
//! that still read `storage.*` or `launch.sync_*` directly.

use std::collections::BTreeMap;

use cli_plugin_config::Loaded;

use super::model::{
    AppConfig, ConfigWarning, FlagOverrides, MultiplexerPluginConfig, StorageBackendConfig,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum LayerRank {
    Defaults,
    System,
    User,
    Env,
    Flag,
}

#[derive(Debug, Clone, Copy)]
enum LegacyField {
    StorageDbPath,
    StorageBusyTimeoutMs,
    StorageSynchronous,
    LaunchSyncMuxTitle,
    LaunchSyncCmuxWorkspace,
}

#[derive(Debug, Clone, Copy)]
struct LegacyKeyMapping {
    field: LegacyField,
    legacy_path: &'static str,
    canonical_path: &'static str,
}

const LEGACY_KEY_MAPPINGS: &[LegacyKeyMapping] = &[
    LegacyKeyMapping {
        field: LegacyField::StorageDbPath,
        legacy_path: "storage.db_path",
        canonical_path: "plugins.storage.backends.sqlite.options.db_path",
    },
    LegacyKeyMapping {
        field: LegacyField::StorageBusyTimeoutMs,
        legacy_path: "storage.busy_timeout_ms",
        canonical_path: "plugins.storage.backends.sqlite.options.busy_timeout_ms",
    },
    LegacyKeyMapping {
        field: LegacyField::StorageSynchronous,
        legacy_path: "storage.synchronous",
        canonical_path: "plugins.storage.backends.sqlite.options.synchronous",
    },
    LegacyKeyMapping {
        field: LegacyField::LaunchSyncMuxTitle,
        legacy_path: "launch.sync_mux_title",
        canonical_path: "plugins.multiplexer.sync_title",
    },
    LegacyKeyMapping {
        field: LegacyField::LaunchSyncCmuxWorkspace,
        legacy_path: "launch.sync_cmux_workspace",
        canonical_path: "plugins.multiplexer.plugins.cmux.options.sync_workspace",
    },
];

/// Reconciles deprecated legacy keys with their canonical `plugins.*` paths
/// based on layer precedence and returns the synchronized config plus any
/// deprecation warnings.
pub(super) fn bridge_legacy_keys(
    loaded: &Loaded<AppConfig>,
    env_sources: &BTreeMap<String, String>,
    flags: &FlagOverrides,
) -> (AppConfig, Vec<ConfigWarning>) {
    let mut config = loaded.value.clone();
    let mut warnings = Vec::new();

    for mapping in LEGACY_KEY_MAPPINGS {
        let (legacy_rank, legacy_source) =
            resolve_key_origin(loaded, env_sources, false, mapping.legacy_path);
        let canonical_flag_set =
            matches!(mapping.field, LegacyField::StorageDbPath) && flags.db_path.is_some();
        let (canonical_rank, _) = resolve_key_origin(
            loaded,
            env_sources,
            canonical_flag_set,
            mapping.canonical_path,
        );

        if legacy_rank > LayerRank::Defaults {
            warnings.push(ConfigWarning {
                legacy_key: mapping.legacy_path.to_owned(),
                canonical_key: mapping.canonical_path.to_owned(),
                source: legacy_source,
            });
        }

        if legacy_rank > canonical_rank {
            apply_legacy_to_canonical(&mut config, mapping.field);
        } else {
            apply_canonical_to_legacy(&mut config, mapping.field, flags);
        }
    }

    (config, warnings)
}

fn resolve_key_origin(
    loaded: &Loaded<AppConfig>,
    env_sources: &BTreeMap<String, String>,
    flag_set: bool,
    dotted_path: &str,
) -> (LayerRank, String) {
    if flag_set {
        return (LayerRank::Flag, "cli: --db-path".to_owned());
    }
    if let Some(var_name) = env_sources.get(dotted_path) {
        return (LayerRank::Env, format!("env: {var_name}"));
    }
    match loaded.provenance(dotted_path) {
        Some(label) if label.starts_with("user: ") => (LayerRank::User, label),
        Some(label) if label.starts_with("system: ") => (LayerRank::System, label),
        Some(label) => (LayerRank::Defaults, label),
        None => (LayerRank::Defaults, "defaults".to_owned()),
    }
}

fn apply_legacy_to_canonical(config: &mut AppConfig, field: LegacyField) {
    match field {
        LegacyField::StorageDbPath => {
            if let Some(StorageBackendConfig::Sqlite { options }) =
                config.plugins.storage.backends.get_mut("sqlite")
            {
                options.db_path = config.storage.db_path.clone();
            }
        }
        LegacyField::StorageBusyTimeoutMs => {
            if let Some(StorageBackendConfig::Sqlite { options }) =
                config.plugins.storage.backends.get_mut("sqlite")
            {
                options.busy_timeout_ms = config.storage.busy_timeout_ms;
            }
        }
        LegacyField::StorageSynchronous => {
            if let Some(StorageBackendConfig::Sqlite { options }) =
                config.plugins.storage.backends.get_mut("sqlite")
            {
                options.synchronous = config.storage.synchronous;
            }
        }
        LegacyField::LaunchSyncMuxTitle => {
            config.plugins.multiplexer.sync_title = config.launch.sync_mux_title;
        }
        LegacyField::LaunchSyncCmuxWorkspace => {
            if let Some(MultiplexerPluginConfig::External(ext)) =
                config.plugins.multiplexer.plugins.get_mut("cmux")
            {
                ext.options.insert(
                    "sync_workspace".to_owned(),
                    serde_json::Value::Bool(config.launch.sync_cmux_workspace),
                );
            }
        }
    }
}

fn apply_canonical_to_legacy(config: &mut AppConfig, field: LegacyField, flags: &FlagOverrides) {
    match field {
        LegacyField::StorageDbPath => {
            if let Some(StorageBackendConfig::Sqlite { options }) =
                config.plugins.storage.backends.get("sqlite")
            {
                config.storage.db_path = options.db_path.clone();
            } else if let Some(db_path) = &flags.db_path {
                config.storage.db_path = db_path.clone();
            }
        }
        LegacyField::StorageBusyTimeoutMs => {
            if let Some(StorageBackendConfig::Sqlite { options }) =
                config.plugins.storage.backends.get("sqlite")
            {
                config.storage.busy_timeout_ms = options.busy_timeout_ms;
            }
        }
        LegacyField::StorageSynchronous => {
            if let Some(StorageBackendConfig::Sqlite { options }) =
                config.plugins.storage.backends.get("sqlite")
            {
                config.storage.synchronous = options.synchronous;
            }
        }
        LegacyField::LaunchSyncMuxTitle => {
            config.launch.sync_mux_title = config.plugins.multiplexer.sync_title;
        }
        LegacyField::LaunchSyncCmuxWorkspace => {
            if let Some(MultiplexerPluginConfig::External(ext)) =
                config.plugins.multiplexer.plugins.get("cmux")
                && let Some(serde_json::Value::Bool(sync_workspace)) =
                    ext.options.get("sync_workspace")
            {
                config.launch.sync_cmux_workspace = *sync_workspace;
            }
        }
    }
}
