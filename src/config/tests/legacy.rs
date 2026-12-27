use std::collections::BTreeMap;
use std::path::Path;

use super::super::*;

#[test]
fn storage_synchronous_override_parses_normal_and_full() {
    let normal = load_config(
        Some((Path::new("user.yaml"), "storage:\n  synchronous: normal\n")),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();
    assert_eq!(normal.config.storage.synchronous, SqliteSynchronous::Normal);
    let Some(StorageBackendConfig::Sqlite { options }) =
        normal.config.plugins.storage.backends.get("sqlite")
    else {
        panic!("expected built-in sqlite backend");
    };
    assert_eq!(options.synchronous, SqliteSynchronous::Normal);

    let full_env = BTreeMap::from([(
        "AGENTELEGRAPH__STORAGE__SYNCHRONOUS".to_owned(),
        "full".to_owned(),
    )]);
    let overridden = load_config(
        Some((Path::new("user.yaml"), "storage:\n  synchronous: normal\n")),
        &full_env,
        &FlagOverrides::default(),
    )
    .unwrap();
    assert_eq!(
        overridden.config.storage.synchronous,
        SqliteSynchronous::Full
    );
    let Some(StorageBackendConfig::Sqlite { options }) =
        overridden.config.plugins.storage.backends.get("sqlite")
    else {
        panic!("expected built-in sqlite backend");
    };
    assert_eq!(options.synchronous, SqliteSynchronous::Full);
}

#[test]
fn legacy_user_yaml_keys_bridge_onto_canonical_plugins_with_warnings() {
    let user_yaml = r#"
storage:
  db_path: "/tmp/legacy.sqlite3"
  busy_timeout_ms: 9000
  synchronous: normal
launch:
  sync_mux_title: false
  sync_cmux_workspace: true
"#;

    let effective = load_config(
        Some((Path::new("/tmp/user.yaml"), user_yaml)),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();

    // Canonical `plugins.*` paths receive the bridged values.
    let Some(StorageBackendConfig::Sqlite { options }) =
        effective.config.plugins.storage.backends.get("sqlite")
    else {
        panic!("expected built-in sqlite backend");
    };
    assert_eq!(options.db_path, "/tmp/legacy.sqlite3");
    assert_eq!(options.busy_timeout_ms, 9000);
    assert_eq!(options.synchronous, SqliteSynchronous::Normal);
    assert!(!effective.config.plugins.multiplexer.sync_title);
    let cmux = effective
        .config
        .plugins
        .multiplexer
        .plugins
        .get("cmux")
        .unwrap()
        .external();
    assert_eq!(
        cmux.options.get("sync_workspace"),
        Some(&serde_json::Value::Bool(true))
    );

    // Legacy struct fields stay synchronized for unmigrated callers.
    assert_eq!(effective.config.storage.db_path, "/tmp/legacy.sqlite3");
    assert_eq!(effective.config.storage.busy_timeout_ms, 9000);
    assert_eq!(
        effective.config.storage.synchronous,
        SqliteSynchronous::Normal
    );
    assert!(!effective.config.launch.sync_mux_title);
    assert!(effective.config.launch.sync_cmux_workspace);

    // Every legacy key emits a deprecation warning naming its canonical path and source.
    let expected = [
        (
            "storage.db_path",
            "plugins.storage.backends.sqlite.options.db_path",
        ),
        (
            "storage.busy_timeout_ms",
            "plugins.storage.backends.sqlite.options.busy_timeout_ms",
        ),
        (
            "storage.synchronous",
            "plugins.storage.backends.sqlite.options.synchronous",
        ),
        ("launch.sync_mux_title", "plugins.multiplexer.sync_title"),
        (
            "launch.sync_cmux_workspace",
            "plugins.multiplexer.plugins.cmux.options.sync_workspace",
        ),
    ];
    assert_eq!(effective.warnings.len(), expected.len());
    for (legacy_key, canonical_key) in expected {
        let warning = effective
            .warnings
            .iter()
            .find(|w| w.legacy_key == legacy_key)
            .unwrap_or_else(|| panic!("missing warning for {legacy_key}"));
        assert_eq!(warning.canonical_key, canonical_key);
        assert_eq!(warning.source, "user: /tmp/user.yaml");
        let rendered = warning.to_string();
        assert!(rendered.contains(legacy_key), "warning: {rendered}");
        assert!(rendered.contains(canonical_key), "warning: {rendered}");
    }
}

#[test]
fn canonical_plugins_keys_override_legacy_keys_in_same_or_higher_layer() {
    // Same layer: canonical wins over legacy, warning still emitted for legacy key.
    let same_layer_yaml = r#"
storage:
  db_path: "/tmp/legacy.sqlite3"
plugins:
  storage:
    backends:
      sqlite:
        options:
          db_path: "/tmp/canonical.sqlite3"
"#;
    let same_layer = load_config(
        Some((Path::new("/tmp/user.yaml"), same_layer_yaml)),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();
    let Some(StorageBackendConfig::Sqlite { options }) =
        same_layer.config.plugins.storage.backends.get("sqlite")
    else {
        panic!("expected built-in sqlite backend");
    };
    assert_eq!(options.db_path, "/tmp/canonical.sqlite3");
    assert_eq!(same_layer.config.storage.db_path, "/tmp/canonical.sqlite3");
    assert_eq!(same_layer.warnings.len(), 1);
    assert_eq!(same_layer.warnings[0].legacy_key, "storage.db_path");

    // Higher layer canonical beats lower layer legacy.
    let system_legacy = "launch:\n  sync_mux_title: false\n  sync_cmux_workspace: true\n";
    let user_canonical = r#"
plugins:
  multiplexer:
    sync_title: true
    plugins:
      cmux:
        options:
          sync_workspace: false
"#;
    let cross_layer = load_config_layers(
        Some((Path::new("/etc/agentelegraph/config.yaml"), system_legacy)),
        Some((Path::new("/tmp/user.yaml"), user_canonical)),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();
    assert!(cross_layer.config.plugins.multiplexer.sync_title);
    assert!(cross_layer.config.launch.sync_mux_title);
    assert!(!cross_layer.config.launch.sync_cmux_workspace);
    assert_eq!(cross_layer.warnings.len(), 2);
    assert!(
        cross_layer
            .warnings
            .iter()
            .all(|w| w.source == "system: /etc/agentelegraph/config.yaml")
    );

    // Pure canonical config mirrors to legacy fields with zero deprecation warnings.
    let canonical_only_yaml = r#"
plugins:
  storage:
    backends:
      sqlite:
        options:
          db_path: "/tmp/modern.sqlite3"
          busy_timeout_ms: 8000
          synchronous: normal
  multiplexer:
    sync_title: false
    plugins:
      cmux:
        options:
          sync_workspace: true
"#;
    let canonical_only = load_config(
        Some((Path::new("/tmp/user.yaml"), canonical_only_yaml)),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();
    assert!(canonical_only.warnings.is_empty());
    assert_eq!(canonical_only.config.storage.db_path, "/tmp/modern.sqlite3");
    assert_eq!(canonical_only.config.storage.busy_timeout_ms, 8000);
    assert_eq!(
        canonical_only.config.storage.synchronous,
        SqliteSynchronous::Normal
    );
    assert!(!canonical_only.config.launch.sync_mux_title);
    assert!(canonical_only.config.launch.sync_cmux_workspace);
}

#[test]
fn legacy_user_key_overrides_lower_layer_system_canonical_key() {
    let system_canonical = r#"
plugins:
  storage:
    backends:
      sqlite:
        options:
          db_path: "/var/lib/agentelegraph/system.sqlite3"
"#;
    let user_legacy = "storage:\n  db_path: \"/tmp/user-legacy.sqlite3\"\n";

    let effective = load_config_layers(
        Some((
            Path::new("/etc/agentelegraph/config.yaml"),
            system_canonical,
        )),
        Some((Path::new("/tmp/user.yaml"), user_legacy)),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();

    let Some(StorageBackendConfig::Sqlite { options }) =
        effective.config.plugins.storage.backends.get("sqlite")
    else {
        panic!("expected built-in sqlite backend");
    };
    assert_eq!(options.db_path, "/tmp/user-legacy.sqlite3");
    assert_eq!(effective.config.storage.db_path, "/tmp/user-legacy.sqlite3");
    assert_eq!(effective.warnings.len(), 1);
    assert_eq!(effective.warnings[0].legacy_key, "storage.db_path");
    assert_eq!(effective.warnings[0].source, "user: /tmp/user.yaml");
}

#[test]
fn cli_db_path_flag_beats_legacy_storage_db_path_without_extra_warning() {
    let user_legacy = "storage:\n  db_path: \"/tmp/legacy.sqlite3\"\n";
    let flags = FlagOverrides {
        db_path: Some("/tmp/cli.sqlite3".to_owned()),
        ..FlagOverrides::default()
    };

    let with_legacy = load_config(
        Some((Path::new("/tmp/user.yaml"), user_legacy)),
        &BTreeMap::new(),
        &flags,
    )
    .unwrap();
    let Some(StorageBackendConfig::Sqlite { options }) =
        with_legacy.config.plugins.storage.backends.get("sqlite")
    else {
        panic!("expected built-in sqlite backend");
    };
    assert_eq!(options.db_path, "/tmp/cli.sqlite3");
    assert_eq!(with_legacy.config.storage.db_path, "/tmp/cli.sqlite3");
    assert_eq!(with_legacy.warnings.len(), 1);
    assert_eq!(with_legacy.warnings[0].legacy_key, "storage.db_path");

    // CLI `--db-path` alone emits zero deprecation warnings.
    let cli_only = load_config(None, &BTreeMap::new(), &flags).unwrap();
    assert!(cli_only.warnings.is_empty());
    assert_eq!(cli_only.config.storage.db_path, "/tmp/cli.sqlite3");
}

#[test]
fn overridden_external_storage_backend_emits_diagnostic_instead_of_silent_drop() {
    let external_sqlite_yaml = r#"
storage:
  db_path: "/tmp/ignored-legacy.sqlite3"
  busy_timeout_ms: 9000
plugins:
  storage:
    backend: sqlite
    backends:
      sqlite:
        kind: external
        command: "agentelegraph-storage-custom"
"#;

    let effective = load_config(
        Some((Path::new("/tmp/user.yaml"), external_sqlite_yaml)),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();
    assert_eq!(effective.warnings.len(), 2);
    for key in ["storage.db_path", "storage.busy_timeout_ms"] {
        let warning = effective
            .warnings
            .iter()
            .find(|w| w.legacy_key == key)
            .unwrap_or_else(|| panic!("missing warning for {key}"));
        let detail = warning
            .detail
            .as_deref()
            .expect("expected diagnostic detail when sqlite is overridden to external");
        assert!(detail.contains("kind: external"), "detail: {detail}");
        assert!(
            warning.to_string().contains("kind: external"),
            "rendered: {warning}"
        );
    }

    // Passing `--db-path` when `sqlite` itself is overridden to `kind: external` emits a clear warning.
    let with_flag = load_config(
        Some((
            Path::new("/tmp/user.yaml"),
            r#"
plugins:
  storage:
    backend: sqlite
    backends:
      sqlite:
        kind: external
        command: "agentelegraph-storage-custom"
"#,
        )),
        &BTreeMap::new(),
        &FlagOverrides {
            db_path: Some("/tmp/unused.sqlite3".to_owned()),
            ..FlagOverrides::default()
        },
    )
    .unwrap();
    assert_eq!(with_flag.warnings.len(), 1);
    assert_eq!(with_flag.warnings[0].legacy_key, "--db-path");
    assert!(
        with_flag.warnings[0].to_string().contains("kind: external"),
        "warning: {}",
        with_flag.warnings[0]
    );
}
