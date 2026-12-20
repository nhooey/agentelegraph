use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::super::*;

#[test]
fn sparse_user_env_and_flags_merge_with_precedence() {
    let user_yaml =
        "server:\n  host: \"::1\"\n  port: 8111\nlaunch:\n  sync_cmux_workspace: true\n";
    let env = BTreeMap::from([
        (
            "AGENTELEGRAPH__LOGGING__LEVEL".to_owned(),
            "debug".to_owned(),
        ),
        ("AGENTELEGRAPH__SERVER__PORT".to_owned(), "8222".to_owned()),
        (
            "AGENTELEGRAPH__SERVER__MCP_PATH".to_owned(),
            "/custom-mcp".to_owned(),
        ),
        (
            "AGENTELEGRAPH__LAUNCH__PROMPT_NAME".to_owned(),
            "always".to_owned(),
        ),
        (
            "AGENTELEGRAPH__LAUNCH__NAME_SHORTHAND".to_owned(),
            "false".to_owned(),
        ),
        (
            "AGENTELEGRAPH__LAUNCH__SYNC_MUX_TITLE".to_owned(),
            "false".to_owned(),
        ),
    ]);
    let flags = FlagOverrides {
        host: Some("127.0.0.2".to_owned()),
        port: Some(8333),
        prompt_name: Some(PromptNamePolicy::Never),
        ..FlagOverrides::default()
    };

    let effective =
        load_config(Some((Path::new("/tmp/user.yaml"), user_yaml)), &env, &flags).unwrap();

    // Flag beats env and user.
    assert_eq!(effective.config.server.host, "127.0.0.2");
    assert_eq!(effective.config.server.port, 8333);
    assert_eq!(effective.config.launch.prompt_name, PromptNamePolicy::Never);
    // Env beats user and defaults.
    assert_eq!(effective.config.server.mcp_path, "/custom-mcp");
    assert_eq!(effective.config.logging.level, LogLevel::Debug);
    assert!(!effective.config.launch.name_shorthand);
    assert!(!effective.config.launch.sync_mux_title);
    assert!(!effective.config.plugins.multiplexer.sync_title);
    // User beats defaults.
    assert!(effective.config.launch.sync_cmux_workspace);
    // Unset keys keep defaults.
    assert_eq!(effective.config.sessions.ttl_seconds, 3600);
}

#[test]
fn five_layer_precedence_defaults_system_user_env_flags() {
    let system_yaml = r#"
server:
  host: "::1"
  port: 7400
  mcp_path: "/sys-mcp"
sessions:
  ttl_seconds: 1200
logging:
  level: warn
"#;
    let user_yaml = r#"
server:
  port: 7500
  mcp_path: "/user-mcp"
logging:
  level: debug
"#;
    let env = BTreeMap::from([
        ("AGENTELEGRAPH__SERVER__PORT".to_owned(), "7600".to_owned()),
        (
            "AGENTELEGRAPH__SERVER__MCP_PATH".to_owned(),
            "/env-mcp".to_owned(),
        ),
    ]);
    let flags = FlagOverrides {
        port: Some(7700),
        ..FlagOverrides::default()
    };

    let effective = load_config_layers(
        Some((Path::new("/etc/agentelegraph/config.yaml"), system_yaml)),
        Some((Path::new("/tmp/user.yaml"), user_yaml)),
        &env,
        &flags,
    )
    .unwrap();

    assert!(effective.warnings.is_empty());
    // Flag beats env, user, system, defaults.
    assert_eq!(effective.config.server.port, 7700);
    // Env beats user, system, defaults.
    assert_eq!(effective.config.server.mcp_path, "/env-mcp");
    // User beats system and defaults.
    assert_eq!(effective.config.logging.level, LogLevel::Debug);
    // System beats defaults.
    assert_eq!(effective.config.server.host, "::1");
    assert_eq!(effective.config.sessions.ttl_seconds, 1200);
    // Unset keys retain defaults.
    assert_eq!(effective.config.proxy.reconnect_timeout_seconds, 30);
}

#[test]
fn plugins_config_accepts_external_plugins_with_open_options_and_env() {
    let user_yaml = r#"
plugins:
  storage:
    backend: custom-pg
    backends:
      custom-pg:
        kind: external
        command: "/usr/local/bin/agentelegraph-store-pg"
        args: ["--pool", "4"]
        env:
          PGHOST: "127.0.0.1"
        timeout_ms: 2500
        startup: lazy
        restart_policy: never
        options:
          schema: "agentelegraph"
          ssl: false
"#;

    let effective = load_config(
        Some((Path::new("user.yaml"), user_yaml)),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();
    assert!(effective.warnings.is_empty());
    assert_eq!(effective.config.plugins.storage.backend, "custom-pg");
    let Some(StorageBackendConfig::External(ext)) =
        effective.config.plugins.storage.backends.get("custom-pg")
    else {
        panic!("expected external storage backend");
    };
    assert_eq!(ext.command, "/usr/local/bin/agentelegraph-store-pg");
    assert_eq!(ext.timeout_ms, Some(2500));
    assert_eq!(ext.startup, StartupMode::Lazy);
    assert_eq!(ext.restart_policy, RestartPolicy::Never);
    assert_eq!(ext.env.get("PGHOST").map(String::as_str), Some("127.0.0.1"));
    assert_eq!(
        ext.options.get("schema"),
        Some(&serde_json::Value::String("agentelegraph".to_owned()))
    );
}

#[test]
fn system_config_and_user_sparse_overrides_preserve_open_env_and_options_maps() {
    let system_yaml = r#"
plugins:
  storage:
    backend: datalevin
    backends:
      datalevin:
        kind: external
        command: "/nix/store/fake-datalevin/bin/agentelegraph-storage-datalevin"
        args: ["--stdio"]
        env:
          DTLV_LOG: "info"
          DTLV_THREADS: "4"
        timeout_ms: 7500
        options:
          db_path: "/var/lib/agentelegraph/datalevin"
          map_size_mb: 512
          tuning:
            sync_mode: "safe"
            retries: 3
  multiplexer:
    order: [zellij, cmux, tmux]
    plugins:
      zellij:
        kind: external
        command: "/nix/store/fake-zellij/bin/agentelegraph-mux-zellij"
        env:
          ZELLIJ_SOCK: "/tmp/zellij.sock"
        options:
          tab_prefix: "ag:"
          rename_pane: false
"#;
    let user_yaml = r#"
plugins:
  storage:
    backends:
      datalevin:
        env:
          DTLV_LOG: "debug"
          USER_CUSTOM_VAR: "enabled"
        options:
          db_path: "~/.local/share/agentelegraph/my-datalevin"
          tuning:
            retries: 5
  multiplexer:
    order: [cmux, zellij]
    plugins:
      zellij:
        options:
          rename_pane: true
"#;

    let effective = load_config_layers(
        Some((Path::new("/etc/agentelegraph/config.yaml"), system_yaml)),
        Some((Path::new("/tmp/user.yaml"), user_yaml)),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();

    assert!(effective.warnings.is_empty());
    // Default sqlite backend remains available alongside system-declared datalevin.
    assert!(
        effective
            .config
            .plugins
            .storage
            .backends
            .contains_key("sqlite")
    );
    assert_eq!(effective.config.plugins.storage.backend, "datalevin");

    let Some(StorageBackendConfig::External(dtlv)) =
        effective.config.plugins.storage.backends.get("datalevin")
    else {
        panic!("expected external datalevin backend");
    };
    assert_eq!(
        dtlv.command,
        "/nix/store/fake-datalevin/bin/agentelegraph-storage-datalevin"
    );
    assert_eq!(dtlv.args, vec!["--stdio".to_owned()]);
    assert_eq!(dtlv.timeout_ms, Some(7500));
    // Open `env` map merges recursively while preserving exact key casing.
    assert_eq!(dtlv.env.get("DTLV_LOG").map(String::as_str), Some("debug"));
    assert_eq!(dtlv.env.get("DTLV_THREADS").map(String::as_str), Some("4"));
    assert_eq!(
        dtlv.env.get("USER_CUSTOM_VAR").map(String::as_str),
        Some("enabled")
    );
    // Open `options` map merges recursively while preserving opaque nested keys.
    assert_eq!(
        dtlv.options.get("db_path"),
        Some(&serde_json::Value::String(
            "~/.local/share/agentelegraph/my-datalevin".to_owned()
        ))
    );
    assert_eq!(
        dtlv.options.get("map_size_mb"),
        Some(&serde_json::json!(512))
    );
    assert_eq!(
        dtlv.options.get("tuning"),
        Some(&serde_json::json!({
            "sync_mode": "safe",
            "retries": 5
        }))
    );

    // List `order` is replaced whole by user config while bundled + system plugins remain.
    assert_eq!(
        effective.config.plugins.multiplexer.order,
        vec!["cmux".to_owned(), "zellij".to_owned()]
    );
    assert!(
        effective
            .config
            .plugins
            .multiplexer
            .plugins
            .contains_key("tmux")
    );
    let zellij = effective
        .config
        .plugins
        .multiplexer
        .plugins
        .get("zellij")
        .unwrap()
        .external();
    assert_eq!(
        zellij.env.get("ZELLIJ_SOCK").map(String::as_str),
        Some("/tmp/zellij.sock")
    );
    assert_eq!(
        zellij.options.get("tab_prefix"),
        Some(&serde_json::json!("ag:"))
    );
    assert_eq!(
        zellij.options.get("rename_pane"),
        Some(&serde_json::json!(true))
    );
}

#[test]
fn cli_storage_backend_and_db_path_flags_update_canonical_plugin_paths() {
    let system_yaml = r#"
plugins:
  storage:
    backends:
      datalevin:
        kind: external
        command: "agentelegraph-storage-datalevin"
"#;
    let flags = FlagOverrides {
        storage_backend: Some("datalevin".to_owned()),
        db_path: Some("/tmp/override.sqlite3".to_owned()),
        ..FlagOverrides::default()
    };

    let effective = load_config_layers(
        Some((Path::new("/etc/agentelegraph/config.yaml"), system_yaml)),
        None,
        &BTreeMap::new(),
        &flags,
    )
    .unwrap();

    assert!(effective.warnings.is_empty());
    assert_eq!(effective.config.plugins.storage.backend, "datalevin");
    let Some(StorageBackendConfig::Sqlite { options }) =
        effective.config.plugins.storage.backends.get("sqlite")
    else {
        panic!("expected built-in sqlite backend");
    };
    assert_eq!(options.db_path, "/tmp/override.sqlite3");
    assert_eq!(effective.config.storage.db_path, "/tmp/override.sqlite3");
    assert_eq!(
        effective.config.resolved_db_path(None),
        PathBuf::from("/tmp/override.sqlite3")
    );
}

#[test]
fn resolve_system_config_source_precedence() {
    let default_path = Path::new("/etc/agentelegraph/config.yaml");
    let empty_env = BTreeMap::new();
    let env_with_path = BTreeMap::from([(
        SYSTEM_CONFIG_ENV_VAR.to_owned(),
        "/opt/agentelegraph/system.yaml".to_owned(),
    )]);
    let env_with_blank = BTreeMap::from([(SYSTEM_CONFIG_ENV_VAR.to_owned(), "   ".to_owned())]);

    // CLI flag wins over env var and default.
    assert_eq!(
        resolve_system_config_source(
            Some(Path::new("/custom/system.yaml")),
            &env_with_path,
            default_path,
        ),
        SystemConfigSource::Explicit(PathBuf::from("/custom/system.yaml"))
    );

    // Env var wins over default when flag is absent.
    assert_eq!(
        resolve_system_config_source(None, &env_with_path, default_path),
        SystemConfigSource::Explicit(PathBuf::from("/opt/agentelegraph/system.yaml"))
    );

    // Blank env var falls back to optional default.
    assert_eq!(
        resolve_system_config_source(None, &env_with_blank, default_path),
        SystemConfigSource::Default(default_path.to_path_buf())
    );

    // Absent flag and env var falls back to optional default.
    assert_eq!(
        resolve_system_config_source(None, &empty_env, default_path),
        SystemConfigSource::Default(default_path.to_path_buf())
    );
}

#[test]
fn snake_case_env_overrides_and_empty_segments_use_native_env_layer() {
    let system_yaml =
        "server:\n  mcp_path: \"/sys-mcp\"\nplugins:\n  multiplexer:\n    sync_title: true\n";
    let user_yaml = "server:\n  mcp_path: \"/user-mcp\"\n";
    let env = BTreeMap::from([
        ("AGENTELEGRAPH__".to_owned(), "ignored".to_owned()),
        ("AGENTELEGRAPH____".to_owned(), "ignored".to_owned()),
        (
            "AGENTELEGRAPH__SERVER__MCP_PATH".to_owned(),
            "/snake-env-mcp".to_owned(),
        ),
        (
            "AGENTELEGRAPH__PLUGINS__MULTIPLEXER__SYNC_TITLE".to_owned(),
            "false".to_owned(),
        ),
    ]);

    let effective = load_config_layers(
        Some((Path::new("/etc/agentelegraph/config.yaml"), system_yaml)),
        Some((Path::new("/tmp/user.yaml"), user_yaml)),
        &env,
        &FlagOverrides::default(),
    )
    .unwrap();

    assert!(effective.warnings.is_empty());
    assert_eq!(effective.config.server.mcp_path, "/snake-env-mcp");
    assert!(!effective.config.plugins.multiplexer.sync_title);
    assert!(!effective.config.launch.sync_mux_title);

    let secret_env = BTreeMap::from([(
        "AGENTELEGRAPH__DISPLAY__REGISTER_PREFIX".to_owned(),
        "ghp_supersecret123".to_owned(),
    )]);
    let err = load_config(None, &secret_env, &FlagOverrides::default()).unwrap_err();
    assert!(matches!(
        err,
        ConfigError::Loader(cli_plugin_config::ConfigError::SecretDetected {
            ref layer,
            prefix: "ghp_",
            ..
        }) if layer == "env: AGENTELEGRAPH__DISPLAY__REGISTER_PREFIX"
    ));
}

#[test]
fn legacy_env_overrides_preserve_precedence_and_env_provenance() {
    let user_canonical = r#"
plugins:
  storage:
    backends:
      sqlite:
        options:
          db_path: "/tmp/user-canonical.sqlite3"
"#;
    let legacy_env = BTreeMap::from([(
        "AGENTELEGRAPH__STORAGE__DB_PATH".to_owned(),
        "/tmp/env-legacy.sqlite3".to_owned(),
    )]);

    // Legacy env beats lower-layer canonical user YAML and preserves `env: <VAR>` provenance.
    let env_over_user = load_config(
        Some((Path::new("/tmp/user.yaml"), user_canonical)),
        &legacy_env,
        &FlagOverrides::default(),
    )
    .unwrap();
    let Some(StorageBackendConfig::Sqlite { options }) =
        env_over_user.config.plugins.storage.backends.get("sqlite")
    else {
        panic!("expected built-in sqlite backend");
    };
    assert_eq!(options.db_path, "/tmp/env-legacy.sqlite3");
    assert_eq!(
        env_over_user.config.storage.db_path,
        "/tmp/env-legacy.sqlite3"
    );
    assert_eq!(env_over_user.warnings.len(), 1);
    assert_eq!(env_over_user.warnings[0].legacy_key, "storage.db_path");
    assert_eq!(
        env_over_user.warnings[0].source,
        "env: AGENTELEGRAPH__STORAGE__DB_PATH"
    );

    // Same-layer canonical env beats legacy env while still warning on the legacy env var.
    let mut both_envs = legacy_env.clone();
    both_envs.insert(
        "AGENTELEGRAPH__PLUGINS__STORAGE__BACKENDS__SQLITE__OPTIONS__DB_PATH".to_owned(),
        "/tmp/env-canonical.sqlite3".to_owned(),
    );
    let canonical_env_wins = load_config(None, &both_envs, &FlagOverrides::default()).unwrap();
    let Some(StorageBackendConfig::Sqlite { options }) = canonical_env_wins
        .config
        .plugins
        .storage
        .backends
        .get("sqlite")
    else {
        panic!("expected built-in sqlite backend");
    };
    assert_eq!(options.db_path, "/tmp/env-canonical.sqlite3");
    assert_eq!(
        canonical_env_wins.config.storage.db_path,
        "/tmp/env-canonical.sqlite3"
    );
    assert_eq!(canonical_env_wins.warnings.len(), 1);
    assert_eq!(
        canonical_env_wins.warnings[0].source,
        "env: AGENTELEGRAPH__STORAGE__DB_PATH"
    );

    // CLI `--db-path` beats legacy env while keeping the deprecation warning with env provenance.
    let cli_wins = load_config(
        None,
        &legacy_env,
        &FlagOverrides {
            db_path: Some("/tmp/cli.sqlite3".to_owned()),
            ..FlagOverrides::default()
        },
    )
    .unwrap();
    let Some(StorageBackendConfig::Sqlite { options }) =
        cli_wins.config.plugins.storage.backends.get("sqlite")
    else {
        panic!("expected built-in sqlite backend");
    };
    assert_eq!(options.db_path, "/tmp/cli.sqlite3");
    assert_eq!(cli_wins.config.storage.db_path, "/tmp/cli.sqlite3");
    assert_eq!(cli_wins.warnings.len(), 1);
    assert_eq!(
        cli_wins.warnings[0].source,
        "env: AGENTELEGRAPH__STORAGE__DB_PATH"
    );
}

#[test]
fn unread_alert_config_merges_sparse_yaml_and_env_overrides() {
    let user_yaml = r#"
messages:
  default_unread_alert_after_seconds: 120
  unread_alert_poll_interval_ms: 250
display:
  unread_alert_prefix: "ALERT >"
"#;

    let yaml_only = load_config(
        Some((Path::new("/tmp/user.yaml"), user_yaml)),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();
    assert!(yaml_only.warnings.is_empty());
    assert_eq!(
        yaml_only.config.messages.default_unread_alert_after_seconds,
        120
    );
    assert_eq!(yaml_only.config.messages.unread_alert_poll_interval_ms, 250);
    assert_eq!(yaml_only.config.display.unread_alert_prefix, "ALERT >");
    // Unset sibling ack-lease keys preserve defaults.
    assert_eq!(yaml_only.config.messages.default_ack_timeout_seconds, 60);
    assert!(!yaml_only.config.messages.redeliver_on_ack_timeout);
    assert_eq!(yaml_only.config.messages.max_delivery_attempts, 3);

    // Env overrides beat sparse user YAML, including setting `0` to disable default alerts.
    let env = BTreeMap::from([
        (
            "AGENTELEGRAPH__MESSAGES__DEFAULT_UNREAD_ALERT_AFTER_SECONDS".to_owned(),
            "0".to_owned(),
        ),
        (
            "AGENTELEGRAPH__MESSAGES__UNREAD_ALERT_POLL_INTERVAL_MS".to_owned(),
            "100".to_owned(),
        ),
        (
            "AGENTELEGRAPH__DISPLAY__UNREAD_ALERT_PREFIX".to_owned(),
            "TIMEOUT >".to_owned(),
        ),
    ]);
    let env_over_yaml = load_config(
        Some((Path::new("/tmp/user.yaml"), user_yaml)),
        &env,
        &FlagOverrides::default(),
    )
    .unwrap();
    assert!(env_over_yaml.warnings.is_empty());
    assert_eq!(
        env_over_yaml
            .config
            .messages
            .default_unread_alert_after_seconds,
        0
    );
    assert_eq!(
        env_over_yaml.config.messages.unread_alert_poll_interval_ms,
        100
    );
    assert_eq!(
        env_over_yaml.config.display.unread_alert_prefix,
        "TIMEOUT >"
    );

    // YAML `default_unread_alert_after_seconds: 0` also disables default alerts cleanly.
    let yaml_disabled = load_config(
        Some((
            Path::new("/tmp/user.yaml"),
            "messages:\n  default_unread_alert_after_seconds: 0\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();
    assert_eq!(
        yaml_disabled
            .config
            .messages
            .default_unread_alert_after_seconds,
        0
    );
    assert_eq!(
        yaml_disabled.config.messages.unread_alert_poll_interval_ms,
        1000
    );
}
