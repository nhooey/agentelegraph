use std::collections::BTreeMap;
use std::path::Path;

use super::super::*;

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

    let system_duplicate_key = load_config_layers(
        Some((
            Path::new("/etc/agentelegraph/config.yaml"),
            "server:\n  port: 7337\n  port: 8080\n",
        )),
        None,
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        system_duplicate_key,
        ConfigError::Loader(cli_plugin_config::ConfigError::DuplicateKey { ref layer, ref key })
            if layer == "system: /etc/agentelegraph/config.yaml" && key == "server.port"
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
fn rejects_unknown_storage_backend_alias_listing_available_aliases() {
    let system_yaml = r#"
plugins:
  storage:
    backends:
      datalevin:
        kind: external
        command: "agentelegraph-storage-datalevin"
"#;
    let user_yaml = "plugins:\n  storage:\n    backend: postgres\n";

    let err = load_config_layers(
        Some((Path::new("/etc/agentelegraph/config.yaml"), system_yaml)),
        Some((Path::new("user.yaml"), user_yaml)),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(
        matches!(
            err,
            ConfigError::InvalidValue {
                ref key,
                ref value,
                ..
            } if key == "plugins.storage.backend" && value == "postgres"
        ),
        "unexpected error: {msg}"
    );
    assert!(msg.contains("plugins.storage.backends"), "msg: {msg}");
    assert!(msg.contains("datalevin, sqlite"), "msg: {msg}");

    let flag_err = load_config(
        None,
        &BTreeMap::new(),
        &FlagOverrides {
            storage_backend: Some("missing-store".to_owned()),
            ..FlagOverrides::default()
        },
    )
    .unwrap_err();
    let flag_msg = flag_err.to_string();
    assert!(
        matches!(
            flag_err,
            ConfigError::InvalidValue {
                ref key,
                ref value,
                ..
            } if key == "plugins.storage.backend" && value == "missing-store"
        ),
        "unexpected error: {flag_msg}"
    );
    assert!(flag_msg.contains("sqlite"), "msg: {flag_msg}");
}

#[test]
fn rejects_unknown_multiplexer_order_alias_listing_available_aliases() {
    let user_yaml = "plugins:\n  multiplexer:\n    order: [cmux, zellij, tmux]\n";
    let err = load_config(
        Some((Path::new("user.yaml"), user_yaml)),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(
        matches!(
            err,
            ConfigError::InvalidValue {
                ref key,
                ref value,
                ..
            } if key == "plugins.multiplexer.order[1]" && value == "zellij"
        ),
        "unexpected error: {msg}"
    );
    assert!(msg.contains("plugins.multiplexer.plugins"), "msg: {msg}");
    assert!(msg.contains("cmux, tmux"), "msg: {msg}");

    let empty_alias = load_config(
        Some((
            Path::new("user.yaml"),
            "plugins:\n  multiplexer:\n    order: [\"  \"]\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        empty_alias,
        ConfigError::InvalidValue { ref key, .. } if key == "plugins.multiplexer.order[0]"
    ));

    // Empty order list is valid (disables multiplexer plugins in favor of fallback).
    let empty_order = load_config(
        Some((
            Path::new("user.yaml"),
            "plugins:\n  multiplexer:\n    order: []\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();
    assert!(empty_order.config.plugins.multiplexer.order.is_empty());
}

#[test]
fn rejects_empty_db_path_flag_after_legacy_bridging() {
    for blank in ["", "   "] {
        let err = load_config(
            None,
            &BTreeMap::new(),
            &FlagOverrides {
                db_path: Some(blank.to_owned()),
                ..FlagOverrides::default()
            },
        )
        .unwrap_err();
        assert!(
            matches!(err, ConfigError::InvalidValue { .. }),
            "expected InvalidValue for blank --db-path {blank:?}, got {err:?}"
        );
    }

    // Even if `sqlite` is replaced with an external backend, blank `--db-path`
    // is still rejected after bridging onto `storage.db_path`.
    let external_sqlite_yaml = r#"
plugins:
  storage:
    backend: sqlite
    backends:
      sqlite:
        kind: external
        command: "agentelegraph-storage-custom"
"#;
    let err = load_config(
        Some((Path::new("user.yaml"), external_sqlite_yaml)),
        &BTreeMap::new(),
        &FlagOverrides {
            db_path: Some("".to_owned()),
            ..FlagOverrides::default()
        },
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            ConfigError::InvalidValue { ref key, .. } if key == "storage.db_path"
        ),
        "expected storage.db_path InvalidValue, got {err:?}"
    );
}
