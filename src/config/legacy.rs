//! Legacy configuration key bridging and deprecation diagnostics.
//!
//! Maps deprecated flat keys (`storage.*`, `launch.sync_*`) onto their canonical
//! `plugins.*` equivalents while keeping legacy fields synchronized for callers
//! that still read `storage.*` or `launch.sync_*` directly.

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

impl LegacyField {
    const fn is_storage(self) -> bool {
        matches!(
            self,
            Self::StorageDbPath | Self::StorageBusyTimeoutMs | Self::StorageSynchronous
        )
    }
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
    flags: &FlagOverrides,
) -> (AppConfig, Vec<ConfigWarning>) {
    let mut config = loaded.value.clone();
    let mut warnings = Vec::new();

    for mapping in LEGACY_KEY_MAPPINGS {
        let (legacy_rank, legacy_source) = resolve_key_origin(loaded, false, mapping.legacy_path);
        let canonical_flag_set =
            matches!(mapping.field, LegacyField::StorageDbPath) && flags.db_path.is_some();
        let (canonical_rank, _) =
            resolve_key_origin(loaded, canonical_flag_set, mapping.canonical_path);

        let bridge_detail = if legacy_rank > canonical_rank {
            apply_legacy_to_canonical(&mut config, mapping.field)
        } else {
            apply_canonical_to_legacy(&mut config, mapping.field, flags);
            None
        };

        if legacy_rank > LayerRank::Defaults {
            let detail = bridge_detail.or_else(|| {
                if mapping.field.is_storage() {
                    external_active_backend_note(&config)
                } else {
                    None
                }
            });
            warnings.push(ConfigWarning {
                legacy_key: mapping.legacy_path.to_owned(),
                canonical_key: mapping.canonical_path.to_owned(),
                source: legacy_source,
                detail,
            });
        }
    }

    if flags.db_path.is_some()
        && let Some(detail) = non_sqlite_default_backend_note(&config)
    {
        warnings.push(ConfigWarning {
            legacy_key: "--db-path".to_owned(),
            canonical_key: "plugins.storage.backends.sqlite.options.db_path".to_owned(),
            source: "cli: --db-path".to_owned(),
            detail: Some(detail),
        });
    }

    (config, warnings)
}

fn non_sqlite_default_backend_note(config: &AppConfig) -> Option<String> {
    match config.plugins.storage.backends.get("sqlite") {
        Some(StorageBackendConfig::External(_)) => Some(
            "`plugins.storage.backends.sqlite` is overridden with `kind: external`, so built-in SQLite settings are not applied to it".to_owned(),
        ),
        None => Some(
            "`plugins.storage.backends.sqlite` is not defined, so built-in SQLite settings are not applied".to_owned(),
        ),
        Some(StorageBackendConfig::Sqlite { .. }) => None,
    }
}

fn external_active_backend_note(config: &AppConfig) -> Option<String> {
    let active = &config.plugins.storage.backend;
    match config.plugins.storage.backends.get(active) {
        Some(StorageBackendConfig::External(_)) => Some(format!(
            "active storage backend `{active}` has `kind: external`, so SQLite-specific settings are not applied to it"
        )),
        Some(StorageBackendConfig::Sqlite { .. }) | None => None,
    }
}

fn resolve_key_origin(
    loaded: &Loaded<AppConfig>,
    flag_set: bool,
    dotted_path: &str,
) -> (LayerRank, String) {
    if flag_set {
        return (LayerRank::Flag, "cli: --db-path".to_owned());
    }
    match loaded.provenance(dotted_path) {
        Some(label) if label.starts_with("env: ") => (LayerRank::Env, label),
        Some(label) if label.starts_with("user: ") => (LayerRank::User, label),
        Some(label) if label.starts_with("system: ") => (LayerRank::System, label),
        Some(label) => (LayerRank::Defaults, label),
        None => (LayerRank::Defaults, "defaults".to_owned()),
    }
}

fn apply_legacy_to_canonical(config: &mut AppConfig, field: LegacyField) -> Option<String> {
    match field {
        LegacyField::StorageDbPath => match config.plugins.storage.backends.get_mut("sqlite") {
            Some(StorageBackendConfig::Sqlite { options }) => {
                options.db_path = config.storage.db_path.clone();
                None
            }
            Some(StorageBackendConfig::External(_)) => Some(
                "not applied because `plugins.storage.backends.sqlite` is overridden with `kind: external`".to_owned(),
            ),
            None => Some(
                "not applied because `plugins.storage.backends.sqlite` is not defined".to_owned(),
            ),
        },
        LegacyField::StorageBusyTimeoutMs => {
            match config.plugins.storage.backends.get_mut("sqlite") {
                Some(StorageBackendConfig::Sqlite { options }) => {
                    options.busy_timeout_ms = config.storage.busy_timeout_ms;
                    None
                }
                Some(StorageBackendConfig::External(_)) => Some(
                    "not applied because `plugins.storage.backends.sqlite` is overridden with `kind: external`".to_owned(),
                ),
                None => Some(
                    "not applied because `plugins.storage.backends.sqlite` is not defined"
                        .to_owned(),
                ),
            }
        }
        LegacyField::StorageSynchronous => {
            match config.plugins.storage.backends.get_mut("sqlite") {
                Some(StorageBackendConfig::Sqlite { options }) => {
                    options.synchronous = config.storage.synchronous;
                    None
                }
                Some(StorageBackendConfig::External(_)) => Some(
                    "not applied because `plugins.storage.backends.sqlite` is overridden with `kind: external`".to_owned(),
                ),
                None => Some(
                    "not applied because `plugins.storage.backends.sqlite` is not defined"
                        .to_owned(),
                ),
            }
        }
        LegacyField::LaunchSyncMuxTitle => {
            config.plugins.multiplexer.sync_title = config.launch.sync_mux_title;
            None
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
            None
        }
    }
}

fn active_or_default_sqlite_options(
    config: &AppConfig,
) -> Option<&super::model::SqliteBackendOptions> {
    if let Some(StorageBackendConfig::Sqlite { options }) = config
        .plugins
        .storage
        .backends
        .get(&config.plugins.storage.backend)
    {
        return Some(options);
    }
    if let Some(StorageBackendConfig::Sqlite { options }) =
        config.plugins.storage.backends.get("sqlite")
    {
        return Some(options);
    }
    None
}

fn apply_canonical_to_legacy(config: &mut AppConfig, field: LegacyField, flags: &FlagOverrides) {
    match field {
        LegacyField::StorageDbPath => {
            if let Some(options) = active_or_default_sqlite_options(config) {
                config.storage.db_path = options.db_path.clone();
            } else if let Some(db_path) = &flags.db_path {
                config.storage.db_path = db_path.clone();
            }
        }
        LegacyField::StorageBusyTimeoutMs => {
            if let Some(options) = active_or_default_sqlite_options(config) {
                config.storage.busy_timeout_ms = options.busy_timeout_ms;
            }
        }
        LegacyField::StorageSynchronous => {
            if let Some(options) = active_or_default_sqlite_options(config) {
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
