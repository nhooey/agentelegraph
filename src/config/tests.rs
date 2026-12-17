#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::*;

#[test]
fn shipped_defaults_parse_cleanly() {
    let effective = load_shipped_defaults().unwrap();
    assert_eq!(effective.config.server.host, "127.0.0.1");
    assert_eq!(effective.config.server.port, 7337);
    assert_eq!(effective.config.server.mcp_path, "/mcp");
    assert_eq!(
        effective.config.storage.synchronous,
        SqliteSynchronous::Full
    );
    assert_eq!(effective.config.logging.level, LogLevel::Info);
    assert_eq!(
        effective.config.launch.prompt_name,
        PromptNamePolicy::OnCollision
    );
    assert!(effective.config.launch.name_shorthand);
    assert!(effective.config.launch.sync_mux_title);
    assert!(!effective.config.launch.sync_cmux_workspace);
    assert!(effective.config.launch.hook_pre_register);
    assert!(!effective.config.hooks.antigravity_pre_invocation_terminate);
    assert_eq!(effective.config.proxy.reconnect_timeout_seconds, 30);
    assert_eq!(effective.config.proxy.initial_backoff_ms, 100);
    assert_eq!(effective.config.proxy.max_backoff_ms, 2000);
    assert_eq!(effective.config.plugins.storage.backend, "sqlite");
    assert_eq!(
        effective.config.plugins.multiplexer.order,
        vec!["cmux".to_owned(), "tmux".to_owned()]
    );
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
    let defaults = load_shipped_defaults().unwrap();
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
    // User beats defaults.
    assert!(effective.config.launch.sync_cmux_workspace);
    // Unset keys keep defaults.
    assert_eq!(effective.config.sessions.ttl_seconds, 3600);
}

#[test]
fn render_yaml_round_trips_through_load_config() {
    let user_yaml = "server:\n  port: 8111\ndisplay:\n  quote_thread: false\n";
    let env = BTreeMap::from([
        (
            "AGENTELEGRAPH__LOGGING__LEVEL".to_owned(),
            "debug".to_owned(),
        ),
        (
            "AGENTELEGRAPH__LAUNCH__NAME_SHORTHAND".to_owned(),
            "false".to_owned(),
        ),
    ]);
    let flags = FlagOverrides {
        host: Some("::1".to_owned()),
        ..FlagOverrides::default()
    };

    let effective =
        load_config(Some((Path::new("/tmp/user.yaml"), user_yaml)), &env, &flags).unwrap();
    let rendered = effective.render_yaml().unwrap();

    let reloaded = load_config(
        Some((Path::new("/tmp/rendered.yaml"), &rendered)),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();
    assert_eq!(reloaded.config, effective.config);
}

#[test]
fn rejects_unknown_keys_duplicate_keys_multi_doc_and_secret_prefixes() {
    let unknown_top = load_config(
        Some((Path::new("user.yaml"), "unknown_section:\n  foo: bar\n")),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        unknown_top,
        ConfigError::Loader(cli_plugin_config::ConfigError::Extract(_))
    ));

    let unknown_nested = load_config(
        Some((Path::new("user.yaml"), "server:\n  prot: 8080\n")),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        unknown_nested,
        ConfigError::Loader(cli_plugin_config::ConfigError::Extract(_))
    ));

    let duplicate_key = load_config(
        Some((
            Path::new("user.yaml"),
            "server:\n  port: 7337\n  port: 8080\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        duplicate_key,
        ConfigError::Loader(cli_plugin_config::ConfigError::DuplicateKey { ref key, .. })
            if key == "server.port"
    ));

    let multi_doc = load_config(
        Some((
            Path::new("user.yaml"),
            "---\nserver:\n  port: 7337\n---\nserver:\n  port: 8080\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        multi_doc,
        ConfigError::Loader(cli_plugin_config::ConfigError::MultiDocument { .. })
    ));

    let secret_leak = load_config(
        Some((
            Path::new("user.yaml"),
            "display:\n  register_prefix: \"ghp_supersecret123\"\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        secret_leak,
        ConfigError::Loader(cli_plugin_config::ConfigError::SecretDetected { prefix: "ghp_", .. })
    ));
    assert!(!secret_leak.to_string().contains("supersecret123"));
}

#[test]
fn rejects_invalid_env_types_and_value_invariants() {
    let bad_port_env =
        BTreeMap::from([("AGENTELEGRAPH__SERVER__PORT".to_owned(), "abc".to_owned())]);
    assert!(load_config(None, &bad_port_env, &FlagOverrides::default()).is_err());

    let bad_bool_env = BTreeMap::from([(
        "AGENTELEGRAPH__LAUNCH__SYNC_CMUX_WORKSPACE".to_owned(),
        "maybe".to_owned(),
    )]);
    assert!(load_config(None, &bad_bool_env, &FlagOverrides::default()).is_err());

    let bad_ip = load_config(
        Some((Path::new("user.yaml"), "server:\n  host: not-an-ip\n")),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        bad_ip,
        ConfigError::InvalidValue {
            ref key,
            source: Some(ConfigParseError::Addr(_)),
            ..
        } if key == "server.host"
    ));

    let zero_port = load_config(
        Some((Path::new("user.yaml"), "server:\n  port: 0\n")),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        zero_port,
        ConfigError::InvalidValue { ref key, .. } if key == "server.port"
    ));

    let bad_underline = load_config(
        Some((
            Path::new("user.yaml"),
            "display:\n  underline_char: \"--\"\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        bad_underline,
        ConfigError::InvalidValue { ref key, .. } if key == "display.underline_char"
    ));

    let narrow_max = load_config(
        Some((Path::new("user.yaml"), "display:\n  rule_max_width: 10\n")),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        narrow_max,
        ConfigError::InvalidValue { ref key, .. } if key == "display.rule_max_width"
    ));

    let empty_command = load_config(
        Some((
            Path::new("user.yaml"),
            "plugins:\n  multiplexer:\n    plugins:\n      cmux:\n        command: \"   \"\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        empty_command,
        ConfigError::InvalidValue { ref key, .. } if key == "plugins.multiplexer.plugins.cmux.command"
    ));

    let zero_timeout = load_config(
        Some((
            Path::new("user.yaml"),
            "plugins:\n  multiplexer:\n    plugins:\n      tmux:\n        timeout_ms: 0\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        zero_timeout,
        ConfigError::InvalidValue { ref key, .. } if key == "plugins.multiplexer.plugins.tmux.timeout_ms"
    ));

    let zero_reconnect = load_config(
        Some((
            Path::new("user.yaml"),
            "proxy:\n  reconnect_timeout_seconds: 0\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        zero_reconnect,
        ConfigError::InvalidValue { ref key, .. } if key == "proxy.reconnect_timeout_seconds"
    ));

    let inverted_backoff = load_config(
        Some((
            Path::new("user.yaml"),
            "proxy:\n  initial_backoff_ms: 500\n  max_backoff_ms: 100\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        inverted_backoff,
        ConfigError::InvalidValue { ref key, .. } if key == "proxy.max_backoff_ms"
    ));

    let invalid_sync = load_config(
        Some((Path::new("user.yaml"), "storage:\n  synchronous: off\n")),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        invalid_sync,
        ConfigError::Loader(cli_plugin_config::ConfigError::Extract(_))
    ));

    let invalid_sync_env = BTreeMap::from([(
        "AGENTELEGRAPH__STORAGE__SYNCHRONOUS".to_owned(),
        "extra".to_owned(),
    )]);
    assert!(load_config(None, &invalid_sync_env, &FlagOverrides::default()).is_err());
}

#[test]
fn storage_synchronous_override_parses_normal_and_full() {
    let normal = load_config(
        Some((Path::new("user.yaml"), "storage:\n  synchronous: normal\n")),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();
    assert_eq!(normal.config.storage.synchronous, SqliteSynchronous::Normal);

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
fn default_user_config_path_uses_posix_xdg_even_on_macos() {
    let path = default_user_config_path().unwrap();
    assert!(path.ends_with("agentelegraph/config.yaml"));
    assert!(!path.to_string_lossy().contains("Application Support"));
}

#[test]
fn resolved_db_path_expands_tilde_and_preserves_memory() {
    let mut cfg = load_shipped_defaults().unwrap().config;
    assert_eq!(
        cfg.resolved_db_path(Some(Path::new("/Users/tester"))),
        PathBuf::from("/Users/tester/.local/share/agentelegraph/broker.sqlite3")
    );
    cfg.storage.db_path = ":memory:".to_owned();
    assert_eq!(
        cfg.resolved_db_path(Some(Path::new("/Users/tester"))),
        PathBuf::from(":memory:")
    );
}
