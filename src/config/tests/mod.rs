#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod layering;
mod legacy;
mod validation;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::*;

#[test]
fn shipped_defaults_parse_cleanly() {
    let effective = load_shipped_defaults().unwrap();
    assert!(effective.warnings.is_empty());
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
    assert!(effective.config.launch.hook_pre_register);
    assert!(!effective.config.hooks.antigravity_pre_invocation_terminate);
    assert_eq!(effective.config.proxy.reconnect_timeout_seconds, 30);
    assert_eq!(effective.config.proxy.initial_backoff_ms, 100);
    assert_eq!(effective.config.proxy.max_backoff_ms, 2000);
    assert_eq!(effective.config.plugins.storage.backend, "sqlite");
    assert_eq!(
        effective.config.plugins.multiplexer.order,
        vec!["tmux".to_owned()]
    );
    assert!(!effective.config.policy.enforce);
    assert!(effective.config.policy.grants.is_empty());
    assert_eq!(effective.config.node, NodeConfig::default());
    assert_eq!(effective.config.node.id, None);
    assert_eq!(effective.config.federation, FederationConfig::default());
    assert_eq!(effective.config.federation.mode, FederationMode::Disabled);
    assert!(effective.config.federation.peers.is_empty());
    assert_eq!(effective.config.federation.default_relay, None);
    assert_eq!(
        effective.config.federation.max_concurrent_peers,
        DEFAULT_FEDERATION_MAX_CONCURRENT_PEERS
    );
    assert_eq!(
        effective.config.federation.request_timeout_ms,
        DEFAULT_FEDERATION_REQUEST_TIMEOUT_MS
    );
    assert_eq!(
        effective.config.federation.initial_backoff_ms,
        DEFAULT_FEDERATION_INITIAL_BACKOFF_MS
    );
    assert_eq!(
        effective.config.federation.max_backoff_ms,
        DEFAULT_FEDERATION_MAX_BACKOFF_MS
    );
    assert_eq!(
        effective.config.federation.relay_pull_interval_seconds,
        DEFAULT_FEDERATION_RELAY_PULL_INTERVAL_SECONDS
    );
    assert_eq!(effective.config.messages.default_ack_timeout_seconds, 60);
    assert!(!effective.config.messages.redeliver_on_ack_timeout);
    assert_eq!(effective.config.messages.max_delivery_attempts, 3);
    assert_eq!(
        effective.config.messages.default_unread_alert_after_seconds,
        300
    );
    assert_eq!(
        effective.config.messages.unread_alert_poll_interval_ms,
        1000
    );
    assert_eq!(effective.config.messages, MessagesConfig::default());
    assert_eq!(effective.config.display.unread_alert_prefix, "⏳ ❯");
    assert!(effective.config.display.outbound_unread_footer);
    assert_eq!(effective.config.display.outbound_unread_min_age_seconds, 30);
    assert_eq!(effective.config.display.outbound_unread_max_items, 5);
    assert!(effective.config.display.inbound_unread_footer);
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
        crate::util::fs::write_atomic(&path, generated.as_bytes()).unwrap();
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
    assert!(empty.warnings.is_empty());

    let comment_only = load_config(
        Some((Path::new("config.yaml"), "# only a comment\n")),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();
    assert_eq!(defaults.config, comment_only.config);
    assert!(comment_only.warnings.is_empty());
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

#[test]
fn display_awareness_footer_settings_validate_and_accept_overrides() {
    let custom_yaml = "\
display:
  outbound_unread_footer: false
  outbound_unread_min_age_seconds: 15
  outbound_unread_max_items: 3
  inbound_unread_footer: false
";
    let custom = load_config(
        Some((Path::new("user.yaml"), custom_yaml)),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();
    assert!(!custom.config.display.outbound_unread_footer);
    assert_eq!(custom.config.display.outbound_unread_min_age_seconds, 15);
    assert_eq!(custom.config.display.outbound_unread_max_items, 3);
    assert!(!custom.config.display.inbound_unread_footer);

    let immediate = load_config(
        Some((
            Path::new("user.yaml"),
            "display:\n  outbound_unread_min_age_seconds: 0\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();
    assert_eq!(immediate.config.display.outbound_unread_min_age_seconds, 0);

    let zero_max = load_config(
        Some((
            Path::new("user.yaml"),
            "display:\n  outbound_unread_max_items: 0\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(matches!(
        zero_max,
        ConfigError::InvalidValue { ref key, .. } if key == "display.outbound_unread_max_items"
    ));
}
