#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::process::Command;

use agentelegraph::config::{
    AppConfig, SHIPPED_DEFAULTS, SHIPPED_SCHEMA, SYSTEM_CONFIG_ENV_VAR, SqliteSynchronous,
    StorageBackendConfig,
};

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_agentelegraph")
}

fn write_fixture(path: &Path, content: &str) {
    agentelegraph::util::fs::write_atomic(path, content.as_bytes()).unwrap();
}

fn isolated_cmd(dir: &Path) -> Command {
    let empty_system_config = dir.join(".empty-system-config.yaml");
    if !empty_system_config.exists() {
        write_fixture(&empty_system_config, "");
    }
    let mut cmd = Command::new(bin_path());
    cmd.env("XDG_CONFIG_HOME", dir)
        .env(SYSTEM_CONFIG_ENV_VAR, &empty_system_config);
    cmd
}

#[test]
fn config_print_default_and_schema_match_shipped_files() {
    let print_default = Command::new(bin_path())
        .args(["config", "print-default"])
        .output()
        .unwrap();
    assert!(print_default.status.success());
    assert_eq!(
        String::from_utf8(print_default.stdout).unwrap(),
        SHIPPED_DEFAULTS
    );

    let schema = Command::new(bin_path())
        .args(["config", "schema"])
        .output()
        .unwrap();
    assert!(schema.status.success());
    assert_eq!(String::from_utf8(schema.stdout).unwrap(), SHIPPED_SCHEMA);
}

#[test]
fn config_show_outputs_effective_yaml_with_file_and_env_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.yaml");
    write_fixture(&cfg_path, "server:\n  port: 8444\n");

    let output = isolated_cmd(dir.path())
        .env("AGENTELEGRAPH__LOGGING__LEVEL", "debug")
        .env("AGENTELEGRAPH__LAUNCH__SYNC_MUX_TITLE", "false")
        .args(["config", "show", "--config"])
        .arg(&cfg_path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout).unwrap();
    let parsed: AppConfig = serde_yaml_ng::from_str(&stdout).unwrap();
    assert_eq!(parsed.server.port, 8444);
    assert_eq!(parsed.logging.level.as_str(), "debug");
    assert!(!parsed.launch.sync_mux_title);
}

#[test]
fn config_check_accepts_valid_and_rejects_invalid_configs_with_exit_code_2() {
    let dir = tempfile::tempdir().unwrap();
    let valid_path = dir.path().join("valid.yaml");
    write_fixture(&valid_path, "server:\n  port: 8555\n");

    let ok = isolated_cmd(dir.path())
        .args(["config", "check", "--config"])
        .arg(&valid_path)
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&ok.stderr)
    );

    let unknown_key_path = dir.path().join("unknown.yaml");
    write_fixture(&unknown_key_path, "server:\n  unknown_field: 1\n");

    let bad = isolated_cmd(dir.path())
        .args(["config", "check", "--config"])
        .arg(&unknown_key_path)
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&bad.stderr).contains("unknown_field"),
        "stderr: {}",
        String::from_utf8_lossy(&bad.stderr)
    );

    let missing_path = Path::new("/nonexistent/agentelegraph-config-check.yaml");
    let missing = isolated_cmd(dir.path())
        .args(["config", "check", "--config"])
        .arg(missing_path)
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(2));
}

#[test]
fn config_show_merges_system_user_env_and_cli_plugin_flags() {
    let dir = tempfile::tempdir().unwrap();
    let system_path = dir.path().join("system.yaml");
    let user_path = dir.path().join("user.yaml");
    write_fixture(
        &system_path,
        r#"
server:
  port: 8100
plugins:
  storage:
    backend: datalevin
    backends:
      datalevin:
        kind: external
        command: "/nix/store/fake/bin/agentelegraph-storage-datalevin"
        env:
          DTLV_LOG: "info"
        options:
          db_path: "/var/lib/agentelegraph/datalevin"
          map_size_mb: 256
  multiplexer:
    order: [zellij, cmux]
    plugins:
      zellij:
        kind: external
        command: "/nix/store/fake/bin/agentelegraph-mux-zellij"
        options:
          prefix: "ag:"
"#,
    );
    write_fixture(
        &user_path,
        r#"
plugins:
  storage:
    backends:
      datalevin:
        env:
          USER_FLAG: "yes"
        options:
          db_path: "~/.local/share/agentelegraph/user-datalevin"
  multiplexer:
    order: [cmux, zellij]
"#,
    );

    let output = isolated_cmd(dir.path())
        .args([
            "config",
            "show",
            "--system-config",
            system_path.to_str().unwrap(),
            "--config",
            user_path.to_str().unwrap(),
            "--storage-backend",
            "sqlite",
            "--db-path",
            "/tmp/cli-override.sqlite3",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "unexpected warnings on clean canonical config: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let parsed: AppConfig = serde_yaml_ng::from_slice(&output.stdout).unwrap();
    assert_eq!(parsed.server.port, 8100);
    assert_eq!(parsed.plugins.storage.backend, "sqlite");
    let Some(StorageBackendConfig::Sqlite { options }) =
        parsed.plugins.storage.backends.get("sqlite")
    else {
        panic!("expected sqlite backend");
    };
    assert_eq!(options.db_path, "/tmp/cli-override.sqlite3");
    assert_eq!(parsed.storage.db_path, "/tmp/cli-override.sqlite3");

    let Some(StorageBackendConfig::External(dtlv)) =
        parsed.plugins.storage.backends.get("datalevin")
    else {
        panic!("expected datalevin backend");
    };
    assert_eq!(dtlv.env.get("DTLV_LOG").map(String::as_str), Some("info"));
    assert_eq!(dtlv.env.get("USER_FLAG").map(String::as_str), Some("yes"));
    assert_eq!(
        dtlv.options.get("db_path"),
        Some(&serde_json::json!(
            "~/.local/share/agentelegraph/user-datalevin"
        ))
    );
    assert_eq!(
        dtlv.options.get("map_size_mb"),
        Some(&serde_json::json!(256))
    );
    assert_eq!(
        parsed.plugins.multiplexer.order,
        vec!["cmux".to_owned(), "zellij".to_owned()]
    );
}

#[test]
fn config_show_and_check_respect_system_config_env_var_and_flag_override() {
    let dir = tempfile::tempdir().unwrap();
    let env_sys = dir.path().join("env-system.yaml");
    let flag_sys = dir.path().join("flag-system.yaml");
    write_fixture(&env_sys, "server:\n  port: 8201\n");
    write_fixture(&flag_sys, "server:\n  port: 8202\n");

    let from_env = isolated_cmd(dir.path())
        .env(SYSTEM_CONFIG_ENV_VAR, &env_sys)
        .args(["config", "show"])
        .output()
        .unwrap();
    assert!(from_env.status.success());
    let parsed_env: AppConfig = serde_yaml_ng::from_slice(&from_env.stdout).unwrap();
    assert_eq!(parsed_env.server.port, 8201);

    let from_flag = isolated_cmd(dir.path())
        .env(SYSTEM_CONFIG_ENV_VAR, &env_sys)
        .args([
            "config",
            "show",
            "--system-config",
            flag_sys.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(from_flag.status.success());
    let parsed_flag: AppConfig = serde_yaml_ng::from_slice(&from_flag.stdout).unwrap();
    assert_eq!(parsed_flag.server.port, 8202);

    let missing_sys = isolated_cmd(dir.path())
        .args([
            "config",
            "check",
            "--system-config",
            "/nonexistent/agentelegraph-system.yaml",
        ])
        .output()
        .unwrap();
    assert_eq!(missing_sys.status.code(), Some(2));
}

#[test]
fn config_check_rejects_unknown_plugin_aliases_with_available_names() {
    let dir = tempfile::tempdir().unwrap();

    let bad_backend = isolated_cmd(dir.path())
        .args(["config", "check", "--storage-backend", "postgres"])
        .output()
        .unwrap();
    assert_eq!(bad_backend.status.code(), Some(2));
    let backend_stderr = String::from_utf8_lossy(&bad_backend.stderr);
    assert!(
        backend_stderr.contains("plugins.storage.backend")
            && backend_stderr.contains("postgres")
            && backend_stderr.contains("sqlite"),
        "stderr: {backend_stderr}"
    );

    let bad_mux_path = dir.path().join("bad-mux.yaml");
    write_fixture(
        &bad_mux_path,
        "plugins:\n  multiplexer:\n    order: [cmux, ghostmux]\n",
    );
    let bad_mux = isolated_cmd(dir.path())
        .args(["config", "check", "--config"])
        .arg(&bad_mux_path)
        .output()
        .unwrap();
    assert_eq!(bad_mux.status.code(), Some(2));
    let mux_stderr = String::from_utf8_lossy(&bad_mux.stderr);
    assert!(
        mux_stderr.contains("plugins.multiplexer.order[1]")
            && mux_stderr.contains("ghostmux")
            && mux_stderr.contains("cmux, tmux"),
        "stderr: {mux_stderr}"
    );
}

#[test]
fn config_show_and_check_bridge_legacy_keys_and_emit_deprecation_warnings() {
    let dir = tempfile::tempdir().unwrap();
    let legacy_path = dir.path().join("legacy.yaml");
    write_fixture(
        &legacy_path,
        r#"
storage:
  db_path: "/tmp/legacy-cli.sqlite3"
  busy_timeout_ms: 6500
  synchronous: normal
launch:
  sync_mux_title: false
  sync_cmux_workspace: true
"#,
    );

    let show = isolated_cmd(dir.path())
        .args(["config", "show", "--config"])
        .arg(&legacy_path)
        .output()
        .unwrap();
    assert!(show.status.success());
    let parsed: AppConfig = serde_yaml_ng::from_slice(&show.stdout).unwrap();
    let Some(StorageBackendConfig::Sqlite { options }) =
        parsed.plugins.storage.backends.get("sqlite")
    else {
        panic!("expected sqlite backend");
    };
    assert_eq!(options.db_path, "/tmp/legacy-cli.sqlite3");
    assert_eq!(options.busy_timeout_ms, 6500);
    assert_eq!(options.synchronous, SqliteSynchronous::Normal);
    assert!(!parsed.plugins.multiplexer.sync_title);
    assert_eq!(
        parsed
            .plugins
            .multiplexer
            .plugins
            .get("cmux")
            .unwrap()
            .external()
            .options
            .get("sync_workspace"),
        Some(&serde_json::Value::Bool(true))
    );

    let show_stderr = String::from_utf8_lossy(&show.stderr);
    for canonical in [
        "plugins.storage.backends.sqlite.options.db_path",
        "plugins.storage.backends.sqlite.options.busy_timeout_ms",
        "plugins.storage.backends.sqlite.options.synchronous",
        "plugins.multiplexer.sync_title",
        "plugins.multiplexer.plugins.cmux.options.sync_workspace",
    ] {
        assert!(
            show_stderr.contains(canonical),
            "expected warning naming {canonical} in stderr: {show_stderr}"
        );
    }

    let check = isolated_cmd(dir.path())
        .args(["config", "check", "--config"])
        .arg(&legacy_path)
        .output()
        .unwrap();
    assert!(check.status.success());
    let check_stderr = String::from_utf8_lossy(&check.stderr);
    assert!(
        check_stderr.contains("plugins.storage.backends.sqlite.options.db_path"),
        "stderr: {check_stderr}"
    );
}

#[test]
fn config_check_and_show_validate_permanent_bot_identities() {
    let dir = tempfile::tempdir().unwrap();

    let valid_path = dir.path().join("identities-valid.yaml");
    write_fixture(
        &valid_path,
        r#"
sessions:
  identities:
    hank:
      secret_env: HANK_SECRET
      description: "Hank bot"
    agnes:
      secret_file: "/run/secrets/agnes"
      allow_takeover: false
"#,
    );

    let ok_check = isolated_cmd(dir.path())
        .args(["config", "check", "--config"])
        .arg(&valid_path)
        .output()
        .unwrap();
    assert!(
        ok_check.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&ok_check.stderr)
    );

    let ok_show = isolated_cmd(dir.path())
        .args(["config", "show", "--config"])
        .arg(&valid_path)
        .output()
        .unwrap();
    assert!(ok_show.status.success());
    let parsed: AppConfig = serde_yaml_ng::from_slice(&ok_show.stdout).unwrap();
    assert_eq!(parsed.sessions.identities.len(), 2);
    assert!(
        parsed
            .sessions
            .identities
            .get("hank")
            .unwrap()
            .allow_takeover
    );
    assert!(
        !parsed
            .sessions
            .identities
            .get("agnes")
            .unwrap()
            .allow_takeover
    );

    // Reject ambiguous secret source (both secret_env and secret_file).
    let both_path = dir.path().join("identities-both.yaml");
    write_fixture(
        &both_path,
        r#"
sessions:
  identities:
    hank:
      secret_env: HANK_SECRET
      secret_file: "/run/secrets/hank"
"#,
    );
    let both_out = isolated_cmd(dir.path())
        .args(["config", "check", "--config"])
        .arg(&both_path)
        .output()
        .unwrap();
    assert_eq!(both_out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&both_out.stderr).contains("sessions.identities.hank"),
        "stderr: {}",
        String::from_utf8_lossy(&both_out.stderr)
    );

    // Reject inline plaintext `secret` field via deny_unknown_fields.
    let inline_path = dir.path().join("identities-inline.yaml");
    write_fixture(
        &inline_path,
        r#"
sessions:
  identities:
    hank:
      secret: "plaintext-forbidden"
"#,
    );
    let inline_out = isolated_cmd(dir.path())
        .args(["config", "check", "--config"])
        .arg(&inline_path)
        .output()
        .unwrap();
    assert_eq!(inline_out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&inline_out.stderr).contains("secret"),
        "stderr: {}",
        String::from_utf8_lossy(&inline_out.stderr)
    );
}

#[test]
fn config_check_and_show_validate_additive_policy_grants_and_roles() {
    let dir = tempfile::tempdir().unwrap();

    let valid_path = dir.path().join("policy-valid.yaml");
    write_fixture(
        &valid_path,
        r#"
sessions:
  identities:
    hank:
      secret_env: HANK_SECRET
      roles: [coordinator]
    agnes:
      secret_env: AGNES_SECRET
      roles: [worker, reviewer]
policy:
  enforce: true
  grants:
    - from: ["role:coordinator"]
      to: ["role:worker", "ephemeral-?"]
      broadcast: true
    - from: ["role:worker"]
      to: ["role:coordinator"]
"#,
    );

    let ok_check = isolated_cmd(dir.path())
        .args(["config", "check", "--config"])
        .arg(&valid_path)
        .output()
        .unwrap();
    assert!(
        ok_check.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&ok_check.stderr)
    );

    let ok_show = isolated_cmd(dir.path())
        .args(["config", "show", "--config"])
        .arg(&valid_path)
        .output()
        .unwrap();
    assert!(ok_show.status.success());
    let parsed: AppConfig = serde_yaml_ng::from_slice(&ok_show.stdout).unwrap();
    assert!(parsed.policy.enforce);
    assert_eq!(parsed.policy.grants.len(), 2);
    assert_eq!(
        parsed.policy.grants[0].from,
        vec!["role:coordinator".to_owned()]
    );
    assert!(parsed.policy.grants[0].broadcast);
    assert!(!parsed.policy.grants[1].broadcast);
    assert_eq!(
        parsed.sessions.identities.get("agnes").unwrap().roles,
        vec!["worker".to_owned(), "reviewer".to_owned()]
    );

    // Reject invalid role name on `sessions.identities.<id>.roles` (leading `role:` prefix).
    let bad_role_path = dir.path().join("policy-bad-role.yaml");
    write_fixture(
        &bad_role_path,
        "sessions:\n  identities:\n    hank:\n      secret_env: HANK_SECRET\n      roles: [\"role:coordinator\"]\n",
    );
    let bad_role = isolated_cmd(dir.path())
        .args(["config", "check", "--config"])
        .arg(&bad_role_path)
        .output()
        .unwrap();
    assert_eq!(bad_role.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&bad_role.stderr).contains("sessions.identities.hank.roles[0]"),
        "stderr: {}",
        String::from_utf8_lossy(&bad_role.stderr)
    );

    // Reject empty `from` list in a grant.
    let empty_from_path = dir.path().join("policy-empty-from.yaml");
    write_fixture(
        &empty_from_path,
        "policy:\n  grants:\n    - from: []\n      to: [\"*\"]\n",
    );
    let empty_from = isolated_cmd(dir.path())
        .args(["config", "check", "--config"])
        .arg(&empty_from_path)
        .output()
        .unwrap();
    assert_eq!(empty_from.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&empty_from.stderr).contains("policy.grants[0].from"),
        "stderr: {}",
        String::from_utf8_lossy(&empty_from.stderr)
    );

    // Reject malformed `role:` selector in `to`.
    let bad_role_sel_path = dir.path().join("policy-bad-role-sel.yaml");
    write_fixture(
        &bad_role_sel_path,
        "policy:\n  grants:\n    - from: [\"hank\"]\n      to: [\"role:\"]\n",
    );
    let bad_role_sel = isolated_cmd(dir.path())
        .args(["config", "check", "--config"])
        .arg(&bad_role_sel_path)
        .output()
        .unwrap();
    assert_eq!(bad_role_sel.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&bad_role_sel.stderr).contains("policy.grants[0].to[0]"),
        "stderr: {}",
        String::from_utf8_lossy(&bad_role_sel.stderr)
    );

    // Reject legacy/unknown `deny_to` field via `deny_unknown_fields`.
    let deny_to_path = dir.path().join("policy-deny-to.yaml");
    write_fixture(
        &deny_to_path,
        "policy:\n  grants:\n    - from: [\"hank\"]\n      to: [\"*\"]\n      deny_to: [\"vault\"]\n",
    );
    let deny_to = isolated_cmd(dir.path())
        .args(["config", "check", "--config"])
        .arg(&deny_to_path)
        .output()
        .unwrap();
    assert_eq!(deny_to.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&deny_to.stderr).contains("deny_to"),
        "stderr: {}",
        String::from_utf8_lossy(&deny_to.stderr)
    );
}

#[test]
fn config_check_and_show_validate_messages_ack_lease_settings() {
    let dir = tempfile::tempdir().unwrap();

    let valid_path = dir.path().join("messages-valid.yaml");
    write_fixture(
        &valid_path,
        r#"
messages:
  default_ack_timeout_seconds: 120
  redeliver_on_ack_timeout: true
  max_delivery_attempts: 5
"#,
    );

    let ok_check = isolated_cmd(dir.path())
        .args(["config", "check", "--config"])
        .arg(&valid_path)
        .output()
        .unwrap();
    assert!(
        ok_check.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&ok_check.stderr)
    );

    let ok_show = isolated_cmd(dir.path())
        .args(["config", "show", "--config"])
        .arg(&valid_path)
        .output()
        .unwrap();
    assert!(ok_show.status.success());
    let parsed: AppConfig = serde_yaml_ng::from_slice(&ok_show.stdout).unwrap();
    assert_eq!(parsed.messages.default_ack_timeout_seconds, 120);
    assert!(parsed.messages.redeliver_on_ack_timeout);
    assert_eq!(parsed.messages.max_delivery_attempts, 5);

    // Reject default_ack_timeout_seconds == 0.
    let zero_timeout_path = dir.path().join("messages-zero-timeout.yaml");
    write_fixture(
        &zero_timeout_path,
        "messages:\n  default_ack_timeout_seconds: 0\n",
    );
    let zero_timeout = isolated_cmd(dir.path())
        .args(["config", "check", "--config"])
        .arg(&zero_timeout_path)
        .output()
        .unwrap();
    assert_eq!(zero_timeout.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&zero_timeout.stderr)
            .contains("messages.default_ack_timeout_seconds"),
        "stderr: {}",
        String::from_utf8_lossy(&zero_timeout.stderr)
    );

    // Reject max_delivery_attempts == 0.
    let zero_attempts_path = dir.path().join("messages-zero-attempts.yaml");
    write_fixture(
        &zero_attempts_path,
        "messages:\n  max_delivery_attempts: 0\n",
    );
    let zero_attempts = isolated_cmd(dir.path())
        .args(["config", "check", "--config"])
        .arg(&zero_attempts_path)
        .output()
        .unwrap();
    assert_eq!(zero_attempts.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&zero_attempts.stderr).contains("messages.max_delivery_attempts"),
        "stderr: {}",
        String::from_utf8_lossy(&zero_attempts.stderr)
    );

    // Reject unknown field under `messages:` via `deny_unknown_fields`.
    let unknown_path = dir.path().join("messages-unknown.yaml");
    write_fixture(&unknown_path, "messages:\n  bogus_flag: true\n");
    let unknown = isolated_cmd(dir.path())
        .args(["config", "check", "--config"])
        .arg(&unknown_path)
        .output()
        .unwrap();
    assert_eq!(unknown.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&unknown.stderr).contains("bogus_flag"),
        "stderr: {}",
        String::from_utf8_lossy(&unknown.stderr)
    );
}
