#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::env::{EnvValueKind, collect_env_overrides_with_mapping};
use super::merge::{parse_yaml_mapping, set_dotted_key};
use super::*;

#[test]
fn shipped_defaults_parse_and_cover_exact_schema_keys() {
    let effective = load_config(None, &BTreeMap::new(), &FlagOverrides::default()).unwrap();
    let actual_keys: BTreeSet<&str> = effective.provenance.keys().map(String::as_str).collect();
    let expected_keys: BTreeSet<&str> = KNOWN_KEYS.iter().copied().collect();
    assert_eq!(actual_keys, expected_keys);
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
    let defaults = load_config(None, &BTreeMap::new(), &FlagOverrides::default()).unwrap();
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
fn sparse_user_env_and_flags_merge_with_provenance() {
    let user_yaml = "server:\n  port: 8111\n";
    let env = BTreeMap::from([("AGENTELEGRAPH_LOGGING_LEVEL".to_owned(), "debug".to_owned())]);
    let flags = FlagOverrides {
        host: Some("::1".to_owned()),
        ..FlagOverrides::default()
    };

    let effective =
        load_config(Some((Path::new("/tmp/user.yaml"), user_yaml)), &env, &flags).unwrap();

    assert_eq!(effective.config.server.host, "::1");
    assert_eq!(effective.config.server.port, 8111);
    assert_eq!(effective.config.server.mcp_path, "/mcp");
    assert_eq!(effective.config.logging.level, LogLevel::Debug);
    assert_eq!(
        effective.provenance.get("server.host"),
        Some(&ConfigSource::Flag("--host".to_owned()))
    );
    assert_eq!(
        effective.provenance.get("server.port"),
        Some(&ConfigSource::User(PathBuf::from("/tmp/user.yaml")))
    );
    assert_eq!(
        effective.provenance.get("logging.level"),
        Some(&ConfigSource::Env("AGENTELEGRAPH_LOGGING_LEVEL".to_owned()))
    );
    assert_eq!(
        effective.provenance.get("server.mcp_path"),
        Some(&ConfigSource::Defaults)
    );

    let rendered = effective.render_with_provenance();
    assert!(rendered.contains("server:\n"), "got:\n{rendered}");
    assert!(
        rendered.contains("  host: \"::1\"  # flag: --host"),
        "got:\n{rendered}"
    );
    assert!(
        rendered.contains("  port: 8111  # user: /tmp/user.yaml"),
        "got:\n{rendered}"
    );
    assert!(rendered.contains("logging:\n"), "got:\n{rendered}");
    assert!(
        rendered.contains("  level: \"debug\"  # env: AGENTELEGRAPH_LOGGING_LEVEL"),
        "got:\n{rendered}"
    );
    assert!(
        rendered.contains("  mcp_path: \"/mcp\"  # defaults"),
        "got:\n{rendered}"
    );
}

#[test]
fn render_with_provenance_round_trips_through_load_config() {
    let user_yaml = "server:\n  port: 8111\ndisplay:\n  quote_thread: false\n";
    let env = BTreeMap::from([("AGENTELEGRAPH_LOGGING_LEVEL".to_owned(), "debug".to_owned())]);
    let flags = FlagOverrides {
        host: Some("::1".to_owned()),
        ..FlagOverrides::default()
    };

    let effective =
        load_config(Some((Path::new("/tmp/user.yaml"), user_yaml)), &env, &flags).unwrap();
    let rendered = effective.render_with_provenance();

    let reloaded = load_config(
        Some((Path::new("/tmp/rendered.yaml"), &rendered)),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();
    assert_eq!(reloaded.config, effective.config);
}

#[test]
fn env_value_kind_bool_parses_valid_and_rejects_invalid_values() {
    let mapping = [(
        "AGENTELEGRAPH_LAUNCH_AUTO_REGISTER",
        "launch.auto_register",
        EnvValueKind::Bool,
    )];

    for (raw, expected) in [
        ("true", true),
        ("TRUE", true),
        (" True ", true),
        ("1", true),
        (" 1 ", true),
        ("false", false),
        ("FALSE", false),
        (" False ", false),
        ("0", false),
        (" 0 ", false),
    ] {
        let env = BTreeMap::from([(
            "AGENTELEGRAPH_LAUNCH_AUTO_REGISTER".to_owned(),
            raw.to_owned(),
        )]);
        let entries = collect_env_overrides_with_mapping(&env, &mapping).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, "launch.auto_register");
        assert_eq!(entries[0].1, serde_yaml_ng::Value::Bool(expected));
        assert_eq!(entries[0].2, "AGENTELEGRAPH_LAUNCH_AUTO_REGISTER");
    }

    for invalid in ["", "yes", "no", "2", "on", "off", "truthy"] {
        let env = BTreeMap::from([(
            "AGENTELEGRAPH_LAUNCH_AUTO_REGISTER".to_owned(),
            invalid.to_owned(),
        )]);
        let err = collect_env_overrides_with_mapping(&env, &mapping).unwrap_err();
        assert!(
            matches!(
                err,
                ConfigError::InvalidValue {
                    ref key,
                    ref value,
                    ref source_label,
                    source: None,
                    ..
                } if key == "launch.auto_register"
                    && value == invalid
                    && source_label == "env: AGENTELEGRAPH_LAUNCH_AUTO_REGISTER"
            ),
            "unexpected error for {invalid:?}: {err:?}"
        );
    }
}

#[test]
fn set_dotted_key_handles_two_and_three_level_nested_keys() {
    let base = parse_yaml_mapping("server:\n  host: \"127.0.0.1\"\n", "test").unwrap();
    let root = serde_yaml_ng::Value::Mapping(base);

    let two_level = set_dotted_key(
        root,
        "server.port",
        serde_yaml_ng::Value::Number(serde_yaml_ng::Number::from(8123_u64)),
    );
    let three_level = set_dotted_key(
        two_level,
        "launch.claude.auto_register",
        serde_yaml_ng::Value::Bool(true),
    );
    let sibling_three_level = set_dotted_key(
        three_level,
        "launch.claude.check_broker",
        serde_yaml_ng::Value::Bool(false),
    );

    let root_map = sibling_three_level.as_mapping().unwrap();
    let server_map = root_map
        .get(serde_yaml_ng::Value::String("server".to_owned()))
        .and_then(serde_yaml_ng::Value::as_mapping)
        .unwrap();
    assert_eq!(
        server_map.get(serde_yaml_ng::Value::String("host".to_owned())),
        Some(&serde_yaml_ng::Value::String("127.0.0.1".to_owned()))
    );
    assert_eq!(
        server_map.get(serde_yaml_ng::Value::String("port".to_owned())),
        Some(&serde_yaml_ng::Value::Number(serde_yaml_ng::Number::from(
            8123_u64
        )))
    );

    let claude_map = root_map
        .get(serde_yaml_ng::Value::String("launch".to_owned()))
        .and_then(serde_yaml_ng::Value::as_mapping)
        .and_then(|launch| launch.get(serde_yaml_ng::Value::String("claude".to_owned())))
        .and_then(serde_yaml_ng::Value::as_mapping)
        .unwrap();
    assert_eq!(
        claude_map.get(serde_yaml_ng::Value::String("auto_register".to_owned())),
        Some(&serde_yaml_ng::Value::Bool(true))
    );
    assert_eq!(
        claude_map.get(serde_yaml_ng::Value::String("check_broker".to_owned())),
        Some(&serde_yaml_ng::Value::Bool(false))
    );
}

#[test]
fn invalid_value_preserves_addr_and_int_parse_error_causes() {
    use std::error::Error as _;

    let mut cfg = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
        .unwrap()
        .config;
    cfg.server.host = "not-an-ip".to_owned();
    let bind_err = cfg.bind_addr().unwrap_err();
    let bind_cause = bind_err
        .source()
        .expect("bind_addr should preserve AddrParseError cause");
    assert!(
        matches!(
            bind_cause.downcast_ref::<ConfigParseError>(),
            Some(ConfigParseError::Addr(_))
        ),
        "expected ConfigParseError::Addr, got: {bind_cause:?}"
    );
    assert!(!bind_cause.to_string().is_empty());

    let validate_err = load_config(
        Some((Path::new("user.yaml"), "server:\n  host: \"not-an-ip\"\n")),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    let validate_cause = validate_err
        .source()
        .expect("validate_config should preserve AddrParseError cause");
    assert!(
        matches!(
            validate_cause.downcast_ref::<ConfigParseError>(),
            Some(ConfigParseError::Addr(_))
        ),
        "expected ConfigParseError::Addr, got: {validate_cause:?}"
    );

    let env = BTreeMap::from([("AGENTELEGRAPH_SERVER_PORT".to_owned(), "abc".to_owned())]);
    let int_err = load_config(None, &env, &FlagOverrides::default()).unwrap_err();
    let int_cause = int_err
        .source()
        .expect("collect_env_overrides should preserve ParseIntError cause");
    assert!(
        matches!(
            int_cause.downcast_ref::<ConfigParseError>(),
            Some(ConfigParseError::Int(_))
        ),
        "expected ConfigParseError::Int, got: {int_cause:?}"
    );
    assert!(!int_cause.to_string().is_empty());
}

#[test]
fn default_user_config_falls_back_to_yml_when_yaml_absent() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_dir = dir.path().join("agentelegraph");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    let yml_path = cfg_dir.join("config.yml");
    std::fs::write(&yml_path, "server:\n  port: 7444\n").unwrap();

    let resolved = resolve_default_user_config_path(Some(&dir.path().display().to_string()), None);
    assert_eq!(resolved.as_deref(), Some(yml_path.as_path()));

    let yaml_path = cfg_dir.join("config.yaml");
    std::fs::write(&yaml_path, "server:\n  port: 7555\n").unwrap();
    let preferred = resolve_default_user_config_path(Some(&dir.path().display().to_string()), None);
    assert_eq!(preferred.as_deref(), Some(yaml_path.as_path()));
}

#[test]
fn unknown_key_fails_with_suggestion() {
    let err = load_config(
        Some((Path::new("user.yaml"), "server:\n  prot: 9000\n")),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("\"server.prot\""), "got: {msg}");
    assert!(msg.contains("\"server.port\""), "got: {msg}");
}

#[test]
fn distant_unknown_key_omits_suggestion() {
    let err = load_config(
        Some((
            Path::new("user.yaml"),
            "server:\n  completely_unrelated_option: 9000\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("\"server.completely_unrelated_option\""),
        "got: {msg}"
    );
    assert!(
        !msg.contains("did you mean"),
        "should not suggest distant key, got: {msg}"
    );
}

#[test]
fn shipped_defaults_load_complete_display_config() {
    let effective = load_shipped_defaults().unwrap();
    let display = &effective.config.display;
    assert_eq!(display.register_prefix, "📡 ❯");
    assert_eq!(display.inbound_prefix, "📩 ❮❮❮");
    assert_eq!(display.outbound_prefix, "📤 ❯❯❯");
    assert_eq!(display.sessions_prefix, "📋 ❯");
    assert_eq!(display.session_emoji, "🤖");
    assert_eq!(display.thread_emoji, "🧵");
    assert_eq!(display.sequence_emoji, "🔖");
    assert_eq!(display.field_connector, "·");
    assert_eq!(display.group_separator, "  ");
    assert!(display.quote_thread);
    assert!(display.underline_headers);
    assert_eq!(display.underline_char, "─");
    assert!(display.frame_body);
    assert_eq!(display.rule_max_width, 120);
    assert_eq!(display.rule_fallback_width, 80);
    assert_eq!(
        effective.provenance.get("display.inbound_prefix"),
        Some(&ConfigSource::Defaults)
    );
}

#[test]
fn sparse_display_overrides_merge_and_validate() {
    let user_yaml = r#"
display:
  inbound_prefix: "IN ❮"
  underline_char: "═"
  quote_thread: false
"#;
    let effective = load_config(
        Some((Path::new("user.yaml"), user_yaml)),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();
    assert_eq!(effective.config.display.inbound_prefix, "IN ❮");
    assert_eq!(effective.config.display.outbound_prefix, "📤 ❯❯❯");
    assert_eq!(effective.config.display.underline_char, "═");
    assert!(!effective.config.display.quote_thread);
    assert_eq!(
        effective.provenance.get("display.inbound_prefix"),
        Some(&ConfigSource::User(PathBuf::from("user.yaml")))
    );
    assert_eq!(
        effective.provenance.get("display.outbound_prefix"),
        Some(&ConfigSource::Defaults)
    );

    let bad_underline = load_config(
        Some((
            Path::new("user.yaml"),
            "display:\n  underline_headers: true\n  underline_char: \"--\"\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(bad_underline.to_string().contains("display.underline_char"));

    let empty_prefix = load_config(
        Some((
            Path::new("user.yaml"),
            "display:\n  inbound_prefix: \"   \"\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(empty_prefix.to_string().contains("display.inbound_prefix"));

    let narrow_max = load_config(
        Some((Path::new("user.yaml"), "display:\n  rule_max_width: 19\n")),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(narrow_max.to_string().contains("display.rule_max_width"));

    let narrow_fallback = load_config(
        Some((
            Path::new("user.yaml"),
            "display:\n  rule_fallback_width: 19\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(
        narrow_fallback
            .to_string()
            .contains("display.rule_fallback_width")
    );
}

#[test]
fn deprecated_body_wrap_width_warns_and_maps_to_rule_max_width() {
    let mapped = load_config(
        Some((Path::new("user.yaml"), "display:\n  body_wrap_width: 96\n")),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();
    assert_eq!(mapped.config.display.rule_max_width, 96);
    assert_eq!(mapped.config.display.rule_fallback_width, 80);
    assert_eq!(
        mapped.provenance.get("display.rule_max_width"),
        Some(&ConfigSource::User(PathBuf::from("user.yaml")))
    );
    assert_eq!(mapped.warnings.len(), 1);
    assert!(mapped.warnings[0].contains("display.body_wrap_width"));
    assert!(mapped.warnings[0].contains("display.rule_max_width"));
    assert!(mapped.warnings[0].contains("v0.2.0"));

    let explicit_takes_precedence = load_config(
        Some((
            Path::new("user.yaml"),
            "display:\n  body_wrap_width: 72\n  rule_max_width: 108\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();
    assert_eq!(explicit_takes_precedence.config.display.rule_max_width, 108);
    assert_eq!(explicit_takes_precedence.warnings.len(), 1);
    assert!(explicit_takes_precedence.warnings[0].contains("ignoring it"));

    let too_small = load_config(
        Some((Path::new("user.yaml"), "display:\n  body_wrap_width: 19\n")),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    assert!(too_small.to_string().contains("display.rule_max_width"));
}

#[test]
fn launch_defaults_deserialize_and_prompt_name_policy_variants_parse() {
    let defaults = load_config(None, &BTreeMap::new(), &FlagOverrides::default()).unwrap();
    assert_eq!(
        defaults.config.launch,
        LaunchConfig {
            prompt_name: PromptNamePolicy::OnCollision,
            name_shorthand: true,
            sync_mux_title: true,
            sync_cmux_workspace: false,
        }
    );

    for (raw, expected) in [
        ("on-collision", PromptNamePolicy::OnCollision),
        ("always", PromptNamePolicy::Always),
        ("never", PromptNamePolicy::Never),
    ] {
        let user_yaml = format!("launch:\n  prompt_name: {raw}\n");
        let effective = load_config(
            Some((Path::new("user.yaml"), &user_yaml)),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap();
        assert_eq!(effective.config.launch.prompt_name, expected);
        assert_eq!(expected.as_str(), raw);
        assert_eq!(expected.to_string(), raw);
    }

    for invalid in ["on_collision", "sometimes", "true", ""] {
        let user_yaml = format!("launch:\n  prompt_name: {invalid:?}\n");
        let err = load_config(
            Some((Path::new("user.yaml"), &user_yaml)),
            &BTreeMap::new(),
            &FlagOverrides::default(),
        )
        .unwrap_err();
        assert!(
            matches!(err, ConfigError::Schema { .. }),
            "expected schema error for launch.prompt_name={invalid:?}, got: {err:?}"
        );
    }
}

#[test]
fn launch_sparse_overrides_env_and_flag_precedence() {
    let user_yaml = "launch:\n  prompt_name: always\n  sync_cmux_workspace: true\n";
    let env = BTreeMap::from([
        (
            "AGENTELEGRAPH_LAUNCH_PROMPT_NAME".to_owned(),
            "never".to_owned(),
        ),
        (
            "AGENTELEGRAPH_LAUNCH_NAME_SHORTHAND".to_owned(),
            "false".to_owned(),
        ),
        (
            "AGENTELEGRAPH_LAUNCH_SYNC_MUX_TITLE".to_owned(),
            "0".to_owned(),
        ),
    ]);

    let env_effective = load_config(
        Some((Path::new("/tmp/user.yaml"), user_yaml)),
        &env,
        &FlagOverrides::default(),
    )
    .unwrap();
    assert_eq!(
        env_effective.config.launch,
        LaunchConfig {
            prompt_name: PromptNamePolicy::Never,
            name_shorthand: false,
            sync_mux_title: false,
            sync_cmux_workspace: true,
        }
    );
    assert_eq!(
        env_effective.provenance.get("launch.prompt_name"),
        Some(&ConfigSource::Env(
            "AGENTELEGRAPH_LAUNCH_PROMPT_NAME".to_owned()
        ))
    );
    assert_eq!(
        env_effective.provenance.get("launch.name_shorthand"),
        Some(&ConfigSource::Env(
            "AGENTELEGRAPH_LAUNCH_NAME_SHORTHAND".to_owned()
        ))
    );
    assert_eq!(
        env_effective.provenance.get("launch.sync_mux_title"),
        Some(&ConfigSource::Env(
            "AGENTELEGRAPH_LAUNCH_SYNC_MUX_TITLE".to_owned()
        ))
    );
    assert_eq!(
        env_effective.provenance.get("launch.sync_cmux_workspace"),
        Some(&ConfigSource::User(PathBuf::from("/tmp/user.yaml")))
    );

    let flag_always = FlagOverrides {
        prompt_name: Some(PromptNamePolicy::Always),
        ..FlagOverrides::default()
    };
    let always_effective = load_config(
        Some((Path::new("/tmp/user.yaml"), user_yaml)),
        &env,
        &flag_always,
    )
    .unwrap();
    assert_eq!(
        always_effective.config.launch.prompt_name,
        PromptNamePolicy::Always
    );
    assert_eq!(
        always_effective.provenance.get("launch.prompt_name"),
        Some(&ConfigSource::Flag("--prompt-name".to_owned()))
    );

    let flag_never = FlagOverrides {
        prompt_name: Some(PromptNamePolicy::Never),
        ..FlagOverrides::default()
    };
    let never_effective = load_config(
        Some((Path::new("/tmp/user.yaml"), user_yaml)),
        &BTreeMap::new(),
        &flag_never,
    )
    .unwrap();
    assert_eq!(
        never_effective.config.launch.prompt_name,
        PromptNamePolicy::Never
    );
    assert_eq!(
        never_effective.provenance.get("launch.prompt_name"),
        Some(&ConfigSource::Flag("--no-prompt-name".to_owned()))
    );

    let bad_bool_env = BTreeMap::from([(
        "AGENTELEGRAPH_LAUNCH_SYNC_CMUX_WORKSPACE".to_owned(),
        "yes".to_owned(),
    )]);
    let err = load_config(None, &bad_bool_env, &FlagOverrides::default()).unwrap_err();
    assert!(
        err.to_string().contains("launch.sync_cmux_workspace"),
        "unexpected error: {err}"
    );
}

#[test]
fn unknown_launch_key_fails_with_suggestion() {
    let err = load_config(
        Some((Path::new("user.yaml"), "launch:\n  sync_mux_titel: false\n")),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("\"launch.sync_mux_titel\""), "got: {msg}");
    assert!(msg.contains("\"launch.sync_mux_title\""), "got: {msg}");
}

#[test]
fn render_with_provenance_includes_launch_section_and_round_trips() {
    let user_yaml = "launch:\n  sync_cmux_workspace: true\n";
    let env = BTreeMap::from([(
        "AGENTELEGRAPH_LAUNCH_NAME_SHORTHAND".to_owned(),
        "false".to_owned(),
    )]);
    let flags = FlagOverrides {
        prompt_name: Some(PromptNamePolicy::Always),
        ..FlagOverrides::default()
    };

    let effective =
        load_config(Some((Path::new("/tmp/user.yaml"), user_yaml)), &env, &flags).unwrap();
    let rendered = effective.render_with_provenance();
    assert!(rendered.contains("launch:\n"), "got:\n{rendered}");
    assert!(
        rendered.contains("  prompt_name: \"always\"  # flag: --prompt-name"),
        "got:\n{rendered}"
    );
    assert!(
        rendered.contains("  name_shorthand: false  # env: AGENTELEGRAPH_LAUNCH_NAME_SHORTHAND"),
        "got:\n{rendered}"
    );
    assert!(
        rendered.contains("  sync_mux_title: true  # defaults"),
        "got:\n{rendered}"
    );
    assert!(
        rendered.contains("  sync_cmux_workspace: true  # user: /tmp/user.yaml"),
        "got:\n{rendered}"
    );

    let reloaded = load_config(
        Some((Path::new("/tmp/rendered.yaml"), &rendered)),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();
    assert_eq!(reloaded.config, effective.config);
}
