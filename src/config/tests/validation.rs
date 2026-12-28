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
        "AGENTELEGRAPH__LAUNCH__SYNC_MUX_TITLE".to_owned(),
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
            "plugins:\n  multiplexer:\n    plugins:\n      tmux:\n        command: \"   \"\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        empty_command,
        ConfigError::InvalidValue { ref key, .. } if key == "plugins.multiplexer.plugins.tmux.command"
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
    let user_yaml = "plugins:\n  multiplexer:\n    order: [tmux, zellij]\n";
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
    assert!(msg.contains("tmux"), "msg: {msg}");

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

#[test]
fn accepts_valid_static_identities_and_defaults_allow_takeover_true() {
    let yaml = r#"
sessions:
  identities:
    hank:
      secret_env: HANK_BROKER_SECRET
      description: "Permanent Hank"
    agnes:
      secret_file: "~/.config/agentelegraph/agnes.secret"
      allow_takeover: false
"#;
    let effective = load_config(
        Some((Path::new("user.yaml"), yaml)),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();
    let identities = &effective.config.sessions.identities;
    assert_eq!(identities.len(), 2);

    let hank = identities.get("hank").unwrap();
    assert_eq!(hank.secret_env.as_deref(), Some("HANK_BROKER_SECRET"));
    assert_eq!(hank.secret_file, None);
    assert_eq!(hank.description.as_deref(), Some("Permanent Hank"));
    assert!(hank.allow_takeover);

    let agnes = identities.get("agnes").unwrap();
    assert_eq!(agnes.secret_env, None);
    assert_eq!(
        agnes.secret_file.as_deref(),
        Some(Path::new("~/.config/agentelegraph/agnes.secret"))
    );
    assert_eq!(agnes.description, None);
    assert!(!agnes.allow_takeover);
}

#[test]
fn rejects_invalid_static_identity_keys_sources_and_inline_secret_fields() {
    // 1. Invalid session_id key (control character).
    let ctrl_id = load_config(
        Some((
            Path::new("user.yaml"),
            "sessions:\n  identities:\n    \"bad\\tid\":\n      secret_env: BAD_SECRET\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        ctrl_id,
        ConfigError::InvalidValue { ref key, .. } if key.starts_with("sessions.identities.")
    ));

    // 2. Leading/trailing whitespace in session_id key.
    let padded_id = load_config(
        Some((
            Path::new("user.yaml"),
            "sessions:\n  identities:\n    \" hank \":\n      secret_env: HANK_SECRET\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        padded_id,
        ConfigError::InvalidValue { ref key, .. } if key == "sessions.identities. hank "
    ));

    // 2b. Reserved broker system session ID is rejected, while "agentelegraph" is accepted.
    let reserved_id = load_config(
        Some((
            Path::new("user.yaml"),
            "sessions:\n  identities:\n    _broker:\n      secret_env: BROKER_SECRET\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        reserved_id,
        ConfigError::InvalidValue { ref key, .. } if key == "sessions.identities._broker"
    ));

    let repo_named_id = load_config(
        Some((
            Path::new("user.yaml"),
            "sessions:\n  identities:\n    agentelegraph:\n      secret_env: REPO_SECRET\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();
    assert!(
        repo_named_id
            .config
            .sessions
            .identities
            .contains_key("agentelegraph")
    );

    // 3. Neither secret_env nor secret_file set.
    let missing_source = load_config(
        Some((
            Path::new("user.yaml"),
            "sessions:\n  identities:\n    hank:\n      description: \"missing secret\"\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        missing_source,
        ConfigError::InvalidValue { ref key, .. } if key == "sessions.identities.hank"
    ));

    // 4. Both secret_env and secret_file set.
    let both_sources = load_config(
        Some((
            Path::new("user.yaml"),
            "sessions:\n  identities:\n    hank:\n      secret_env: HANK_SECRET\n      secret_file: /etc/hank.secret\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        both_sources,
        ConfigError::InvalidValue { ref key, .. } if key == "sessions.identities.hank"
    ));

    // 5. Blank or invalid secret_env name (including `=`, whitespace, and NUL bytes).
    for bad_env in ["", "   ", "HANK=BAD", "HANK SECRET", "HANK\0BAD"] {
        let yaml = format!("sessions:\n  identities:\n    hank:\n      secret_env: {bad_env:?}\n");
        let err = load_config(
            Some((Path::new("user.yaml"), &yaml)),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap_err();
        assert!(matches!(
            err,
            ConfigError::InvalidValue { ref key, .. } if key == "sessions.identities.hank.secret_env"
        ));
    }

    // 6. Empty, whitespace-only, or NUL-containing secret_file path.
    for bad_file in ["", "   ", "/etc/hank\0.secret"] {
        let yaml =
            format!("sessions:\n  identities:\n    hank:\n      secret_file: {bad_file:?}\n");
        let err = load_config(
            Some((Path::new("user.yaml"), &yaml)),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap_err();
        assert!(matches!(
            err,
            ConfigError::InvalidValue { ref key, .. } if key == "sessions.identities.hank.secret_file"
        ));
    }

    // 7. Plaintext inline `secret` field is forbidden by `deny_unknown_fields`.
    let inline_secret = load_config(
        Some((
            Path::new("user.yaml"),
            "sessions:\n  identities:\n    hank:\n      secret: \"inline-not-allowed\"\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        inline_secret,
        ConfigError::Loader(cli_plugin_config::ConfigError::Extract(_))
    ));
}

#[test]
fn accepts_valid_additive_policy_grants_and_identity_roles_and_rejects_invalid_or_legacy_fields() {
    let valid_yaml = r#"
sessions:
  identities:
    hank:
      secret_env: HANK_SECRET
      roles: [coordinator, ops]
    agnes:
      secret_env: AGNES_SECRET
      roles: [worker]
policy:
  enforce: true
  grants:
    - from: ["role:coordinator"]
      to: ["role:worker", "ephemeral-?"]
      broadcast: true
    - from: ["role:worker", "audit-*"]
      to: ["role:coordinator"]
"#;
    let effective = load_config(
        Some((Path::new("user.yaml"), valid_yaml)),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();
    assert_eq!(
        effective
            .config
            .sessions
            .identities
            .get("hank")
            .unwrap()
            .roles,
        vec!["coordinator".to_owned(), "ops".to_owned()]
    );
    assert!(effective.config.policy.enforce);
    assert_eq!(effective.config.policy.grants.len(), 2);
    assert_eq!(
        effective.config.policy.grants[0].from,
        vec!["role:coordinator".to_owned()]
    );
    assert_eq!(
        effective.config.policy.grants[0].to,
        vec!["role:worker".to_owned(), "ephemeral-?".to_owned()]
    );
    assert!(effective.config.policy.grants[0].broadcast);
    assert!(!effective.config.policy.grants[1].broadcast);

    // Reject invalid identity roles (empty, leading `role:`, whitespace, wildcards).
    for bad_role in ["", "  ", "role:worker", "my role", "worker-*", "worker-?"] {
        let yaml = format!(
            "sessions:\n  identities:\n    hank:\n      secret_env: HANK_SECRET\n      roles: [{bad_role:?}]\n"
        );
        let err = load_config(
            Some((Path::new("user.yaml"), &yaml)),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                ConfigError::InvalidValue { ref key, .. } if key == "sessions.identities.hank.roles[0]"
            ),
            "expected InvalidValue for bad role {bad_role:?}, got {err:?}"
        );
    }

    // Reject empty `from` or `to` lists in `policy.grants`.
    let empty_from = load_config(
        Some((
            Path::new("user.yaml"),
            "policy:\n  grants:\n    - from: []\n      to: [\"*\"]\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        empty_from,
        ConfigError::InvalidValue { ref key, .. } if key == "policy.grants[0].from"
    ));

    let empty_to = load_config(
        Some((
            Path::new("user.yaml"),
            "policy:\n  grants:\n    - from: [\"hank\"]\n      to: []\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        empty_to,
        ConfigError::InvalidValue { ref key, .. } if key == "policy.grants[0].to"
    ));

    // Reject blank or malformed `role:` selectors in `from` and `to`.
    for bad_sel in [
        "",
        "   ",
        "role:",
        "role: ",
        "role:role:ops",
        "role:worker-*",
        " role:coordinator",
    ] {
        let yaml_from =
            format!("policy:\n  grants:\n    - from: [{bad_sel:?}]\n      to: [\"agnes\"]\n");
        let err_from = load_config(
            Some((Path::new("user.yaml"), &yaml_from)),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap_err();
        assert!(
            matches!(
                err_from,
                ConfigError::InvalidValue { ref key, .. } if key == "policy.grants[0].from[0]"
            ),
            "expected InvalidValue for bad from selector {bad_sel:?}, got {err_from:?}"
        );

        let yaml_to = format!(
            "policy:\n  grants:\n    - from: [\"hank\"]\n      to: [\"agnes\", {bad_sel:?}]\n"
        );
        let err_to = load_config(
            Some((Path::new("user.yaml"), &yaml_to)),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap_err();
        assert!(
            matches!(
                err_to,
                ConfigError::InvalidValue { ref key, .. } if key == "policy.grants[0].to[1]"
            ),
            "expected InvalidValue for bad to selector {bad_sel:?}, got {err_to:?}"
        );
    }

    // Reject legacy / unknown fields via `deny_unknown_fields` (no deny rules, no default_allow).
    for unknown_yaml in [
        "policy:\n  default_allow: false\n",
        "policy:\n  allow_broadcast_by_default: false\n",
        "policy:\n  rules: []\n",
        "policy:\n  grants:\n    - from: [\"hank\"]\n      to: [\"agnes\"]\n      deny_to: [\"vault\"]\n",
    ] {
        let err = load_config(
            Some((Path::new("user.yaml"), unknown_yaml)),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                ConfigError::Loader(cli_plugin_config::ConfigError::Extract(_))
            ),
            "expected unknown-field extract error for {unknown_yaml:?}, got {err:?}"
        );
    }
}

#[test]
fn rejects_invalid_unread_alert_values_and_unknown_fields() {
    for bad_poll_ms in [0_u64, 99] {
        let yaml = format!("messages:\n  unread_alert_poll_interval_ms: {bad_poll_ms}\n");
        let err = load_config(
            Some((Path::new("user.yaml"), &yaml)),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                ConfigError::InvalidValue { ref key, .. }
                    if key == "messages.unread_alert_poll_interval_ms"
            ),
            "expected InvalidValue for unread_alert_poll_interval_ms={bad_poll_ms}, got {err:?}"
        );
    }

    // Boundary minimum (100 ms) is accepted.
    let min_poll = load_config(
        Some((
            Path::new("user.yaml"),
            "messages:\n  unread_alert_poll_interval_ms: 100\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();
    assert_eq!(
        min_poll.config.messages.unread_alert_poll_interval_ms,
        MIN_UNREAD_ALERT_POLL_INTERVAL_MS
    );

    // Blank `display.unread_alert_prefix` is rejected consistently with other display prefixes.
    for blank in ["", "   "] {
        let yaml = format!("display:\n  unread_alert_prefix: {blank:?}\n");
        let err = load_config(
            Some((Path::new("user.yaml"), &yaml)),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                ConfigError::InvalidValue { ref key, .. } if key == "display.unread_alert_prefix"
            ),
            "expected InvalidValue for blank display.unread_alert_prefix {blank:?}, got {err:?}"
        );
    }

    // Unknown fields under `messages` and `display` are rejected by `#[serde(deny_unknown_fields)]`.
    for unknown_yaml in [
        "messages:\n  unread_alert_timeout_seconds: 300\n",
        "messages:\n  unread_alert_poll_ms: 1000\n",
        "display:\n  unread_alert_banner: \"!\"\n",
    ] {
        let err = load_config(
            Some((Path::new("user.yaml"), unknown_yaml)),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                ConfigError::Loader(cli_plugin_config::ConfigError::Extract(_))
            ),
            "expected unknown-field extract error for {unknown_yaml:?}, got {err:?}"
        );
    }
}

#[test]
fn accepts_valid_identity_wake_command_settings_and_rejects_invalid_values() {
    let valid_yaml = r#"
sessions:
  identities:
    codex-bot:
      secret_env: CODEX_BOT_SECRET
      wake_command: ["codex", "exec", "Check agentelegraph inbox and handle pending tasks."]
      wake_cooldown_seconds: 45
      wake_timeout_seconds: 180
      wake_working_dir: "~/repos/app"
    default-bot:
      secret_env: DEFAULT_BOT_SECRET
"#;
    let effective = load_config(
        Some((Path::new("user.yaml"), valid_yaml)),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();

    let codex_bot = effective
        .config
        .sessions
        .identities
        .get("codex-bot")
        .unwrap();
    assert_eq!(
        codex_bot.wake_command,
        vec![
            "codex".to_owned(),
            "exec".to_owned(),
            "Check agentelegraph inbox and handle pending tasks.".to_owned(),
        ]
    );
    assert_eq!(codex_bot.wake_cooldown_seconds, 45);
    assert_eq!(codex_bot.wake_timeout_seconds, 180);
    assert_eq!(
        codex_bot.wake_working_dir.as_deref(),
        Some(Path::new("~/repos/app"))
    );

    let default_bot = effective
        .config
        .sessions
        .identities
        .get("default-bot")
        .unwrap();
    assert!(default_bot.wake_command.is_empty());
    assert_eq!(
        default_bot.wake_cooldown_seconds,
        DEFAULT_WAKE_COOLDOWN_SECONDS
    );
    assert_eq!(
        default_bot.wake_timeout_seconds,
        DEFAULT_WAKE_TIMEOUT_SECONDS
    );
    assert_eq!(default_bot.wake_working_dir, None);

    // Reject empty or whitespace-only argv[0].
    for bad_argv0 in ["", "   "] {
        let yaml = format!(
            "sessions:\n  identities:\n    bot:\n      secret_env: BOT_SECRET\n      wake_command: [{bad_argv0:?}, \"--flag\"]\n"
        );
        let err = load_config(
            Some((Path::new("user.yaml"), &yaml)),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                ConfigError::InvalidValue { ref key, .. }
                    if key == "sessions.identities.bot.wake_command[0]"
            ),
            "expected InvalidValue for bad wake_command[0] {bad_argv0:?}, got {err:?}"
        );
    }

    // Reject 0 or over-max wake_cooldown_seconds.
    for bad_cooldown in [0_u64, MAX_WAKE_COOLDOWN_SECONDS + 1] {
        let yaml = format!(
            "sessions:\n  identities:\n    bot:\n      secret_env: BOT_SECRET\n      wake_cooldown_seconds: {bad_cooldown}\n"
        );
        let err = load_config(
            Some((Path::new("user.yaml"), &yaml)),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                ConfigError::InvalidValue { ref key, .. }
                    if key == "sessions.identities.bot.wake_cooldown_seconds"
            ),
            "expected InvalidValue for wake_cooldown_seconds={bad_cooldown}, got {err:?}"
        );
    }

    // Reject 0 or over-max wake_timeout_seconds.
    for bad_timeout in [0_u64, MAX_WAKE_TIMEOUT_SECONDS + 1] {
        let yaml = format!(
            "sessions:\n  identities:\n    bot:\n      secret_env: BOT_SECRET\n      wake_timeout_seconds: {bad_timeout}\n"
        );
        let err = load_config(
            Some((Path::new("user.yaml"), &yaml)),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                ConfigError::InvalidValue { ref key, .. }
                    if key == "sessions.identities.bot.wake_timeout_seconds"
            ),
            "expected InvalidValue for wake_timeout_seconds={bad_timeout}, got {err:?}"
        );
    }

    // Reject empty or whitespace-only wake_working_dir.
    for bad_dir in ["", "   "] {
        let yaml = format!(
            "sessions:\n  identities:\n    bot:\n      secret_env: BOT_SECRET\n      wake_working_dir: {bad_dir:?}\n"
        );
        let err = load_config(
            Some((Path::new("user.yaml"), &yaml)),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                ConfigError::InvalidValue { ref key, .. }
                    if key == "sessions.identities.bot.wake_working_dir"
            ),
            "expected InvalidValue for wake_working_dir {bad_dir:?}, got {err:?}"
        );
    }

    // Reject NUL bytes in wake_command arguments and wake_working_dir.
    let nul_arg = load_config(
        Some((
            Path::new("user.yaml"),
            "sessions:\n  identities:\n    bot:\n      secret_env: BOT_SECRET\n      wake_command: [\"codex\", \"arg\\0bad\"]\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        nul_arg,
        ConfigError::InvalidValue { ref key, .. }
            if key == "sessions.identities.bot.wake_command[1]"
    ));

    let nul_dir = load_config(
        Some((
            Path::new("user.yaml"),
            "sessions:\n  identities:\n    bot:\n      secret_env: BOT_SECRET\n      wake_working_dir: \"/tmp/bad\\0dir\"\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        nul_dir,
        ConfigError::InvalidValue { ref key, .. }
            if key == "sessions.identities.bot.wake_working_dir"
    ));
}

#[test]
fn validates_server_admin_token_secret_sources_and_rejects_inline_or_malformed_values() {
    let env_cfg = load_config(
        Some((
            Path::new("user.yaml"),
            "server:\n  admin_token_env: AGENTELEGRAPH_ADMIN_TOKEN\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();
    assert_eq!(
        env_cfg.config.server.admin_token_source().unwrap(),
        Some(SecretSource::Env("AGENTELEGRAPH_ADMIN_TOKEN".to_owned()))
    );

    let file_cfg = load_config(
        Some((
            Path::new("user.yaml"),
            "server:\n  admin_token_file: \"~/.config/agentelegraph/admin.token\"\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();
    assert_eq!(
        file_cfg.config.server.admin_token_source().unwrap(),
        Some(SecretSource::File(std::path::PathBuf::from(
            "~/.config/agentelegraph/admin.token"
        )))
    );

    let conflicting = load_config(
        Some((
            Path::new("user.yaml"),
            "server:\n  admin_token_env: ADMIN_TOKEN\n  admin_token_file: /etc/admin.token\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        conflicting,
        ConfigError::InvalidValue { ref key, .. } if key == "server"
    ));

    for bad_env in ["", "   ", "ADMIN=TOKEN", "ADMIN TOKEN", "ADMIN\0TOKEN"] {
        let yaml = format!("server:\n  admin_token_env: {bad_env:?}\n");
        let err = load_config(
            Some((Path::new("user.yaml"), &yaml)),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                ConfigError::InvalidValue { ref key, .. } if key == "server.admin_token_env"
            ),
            "expected server.admin_token_env InvalidValue for {bad_env:?}, got {err:?}"
        );
    }

    for bad_file in ["", "   ", "/etc/admin\0.token"] {
        let yaml = format!("server:\n  admin_token_file: {bad_file:?}\n");
        let err = load_config(
            Some((Path::new("user.yaml"), &yaml)),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                ConfigError::InvalidValue { ref key, .. } if key == "server.admin_token_file"
            ),
            "expected server.admin_token_file InvalidValue for {bad_file:?}, got {err:?}"
        );
    }

    let inline_token = load_config(
        Some((
            Path::new("user.yaml"),
            "server:\n  admin_token: \"inline-not-allowed\"\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        inline_token,
        ConfigError::Loader(cli_plugin_config::ConfigError::Extract(_))
    ));
}

#[test]
fn rejects_adversarial_and_reserved_mcp_paths_and_accepts_clean_segments() {
    for good_path in [
        "/mcp",
        "/custom-mcp",
        "/federation-mcp",
        "/v1/mcp_2.0",
        "/api/v2/broker",
    ] {
        let effective = load_config(
            None,
            &BTreeMap::new(),
            &FlagOverrides {
                mcp_path: Some(good_path.to_owned()),
                ..FlagOverrides::default()
            },
        )
        .unwrap();
        assert_eq!(effective.config.server.mcp_path, good_path);
    }

    for bad_path in [
        "",
        "/",
        "mcp",
        "/mcp/",
        "/mcp//v1",
        "/mcp/{bad",
        "/mcp/{id}",
        "/mcp/{*rest}",
        "/mcp/*rest",
        "/mcp/:id",
        "/mcp?foo=1",
        "/mcp#frag",
        "/mcp/a b",
        "/./mcp",
        "/../mcp",
        "/healthz",
        "/healthz/mcp",
        "/query",
        "/query/mcp",
        "/sessions",
        "/sessions/register",
        "/messages",
        "/messages/send",
        "/waiters",
        "/waiters/cancel",
        "/federation",
        "/federation/ingest",
        "/federation/pull",
        "/FEDERATION",
        "/HEALTHZ",
    ] {
        let err = load_config(
            None,
            &BTreeMap::new(),
            &FlagOverrides {
                mcp_path: Some(bad_path.to_owned()),
                ..FlagOverrides::default()
            },
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                ConfigError::InvalidValue { ref key, .. } if key == "server.mcp_path"
            ),
            "expected server.mcp_path InvalidValue for {bad_path:?}, got {err:?}"
        );
    }
}

#[test]
fn shipped_schema_allows_sparse_user_configs_and_enforces_bounds_and_secret_exclusivity() {
    let schema: serde_json::Value = serde_yaml_ng::from_str(SHIPPED_SCHEMA).unwrap();

    // Top-level AppConfig and config sections must not require every key in sparse user YAML.
    assert!(
        schema.get("required").is_none(),
        "root AppConfig must omit `required` for sparse user configs"
    );
    let defs = schema["$defs"].as_object().unwrap();
    for section in [
        "ServerConfig",
        "StorageConfig",
        "SessionsConfig",
        "MessagesConfig",
        "LoggingConfig",
        "DisplayFormat",
        "LaunchConfig",
        "HooksConfig",
        "ProxyConfig",
        "PluginsConfig",
        "StoragePluginDomainConfig",
        "MultiplexerPluginDomainConfig",
        "SqliteBackendOptions",
    ] {
        assert!(
            defs[section].get("required").is_none(),
            "$defs.{section} must omit `required` for sparse user configs"
        );
    }

    // PolicyGrant list items still require both `from` and `to`.
    assert_eq!(
        defs["PolicyGrant"]["required"],
        serde_json::json!(["from", "to"])
    );

    // Timeout ceilings enforce maximum: 86400.
    assert_eq!(
        defs["MessagesConfig"]["properties"]["default_ack_timeout_seconds"]["maximum"],
        serde_json::json!(86400)
    );
    assert_eq!(
        defs["StaticIdentityConfig"]["properties"]["wake_cooldown_seconds"]["maximum"],
        serde_json::json!(86400)
    );
    assert_eq!(
        defs["StaticIdentityConfig"]["properties"]["wake_timeout_seconds"]["maximum"],
        serde_json::json!(86400)
    );

    // StaticIdentityConfig enforces oneOf exclusivity between secret_env and secret_file.
    let one_of = defs["StaticIdentityConfig"]["oneOf"].as_array().unwrap();
    assert_eq!(one_of.len(), 2);
    assert_eq!(one_of[0]["required"], serde_json::json!(["secret_env"]));
    assert_eq!(
        one_of[0]["properties"]["secret_file"]["type"],
        serde_json::json!("null")
    );
    assert_eq!(one_of[1]["required"], serde_json::json!(["secret_file"]));
    assert_eq!(
        one_of[1]["properties"]["secret_env"]["type"],
        serde_json::json!("null")
    );
}
