#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

use agentelegraph::broker::resolve_static_identities_with;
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
    order: [zellij, tmux]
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
    order: [tmux, zellij]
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
        vec!["tmux".to_owned(), "zellij".to_owned()]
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
        "plugins:\n  multiplexer:\n    order: [tmux, ghostmux]\n",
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
            && mux_stderr.contains("tmux"),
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

    let show_stderr = String::from_utf8_lossy(&show.stderr);
    for canonical in [
        "plugins.storage.backends.sqlite.options.db_path",
        "plugins.storage.backends.sqlite.options.busy_timeout_ms",
        "plugins.storage.backends.sqlite.options.synchronous",
        "plugins.multiplexer.sync_title",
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

const DOC_README: &str = include_str!("../../README.md");
const DOC_CLI_AND_MCP: &str = include_str!("../../docs/cli-and-mcp.md");
const DOC_HARNESSES: &str = include_str!("../../docs/harnesses.md");
const DOC_NETWORKING: &str = include_str!("../../docs/networking.md");
const DOC_MULTI_BOT: &str = include_str!("../../docs/multi-bot-workflows.md");
const DOC_SKILL: &str = include_str!("../../skills/agentelegraph/SKILL.md");
const GO_EXTENSIONS_SCHEMA: &str = include_str!("../../config/go-extensions.schema.yaml");

/// Pure Markdown fenced code block extractor returning `(1_based_start_line, block_body)`
/// for every block matching `language`.
fn extract_fenced_blocks(markdown: &str, language: &str) -> Vec<(usize, String)> {
    let fence_header = format!("```{language}");
    let mut blocks = Vec::new();
    let mut in_block = false;
    let mut start_line = 0;
    let mut current = String::new();

    for (idx, line) in markdown.lines().enumerate() {
        let trimmed = line.trim();
        if !in_block {
            if trimmed == fence_header {
                in_block = true;
                start_line = idx + 1;
                current.clear();
            }
        } else if trimmed == "```" {
            blocks.push((start_line, std::mem::take(&mut current)));
            in_block = false;
        } else {
            current.push_str(line);
            current.push('\n');
        }
    }
    assert!(
        !in_block,
        "unclosed ```{language} code fence starting at line {start_line}"
    );
    blocks
}

/// Pure shell-line extractor collecting `(subcommand, long_flags)` for every
/// `agentelegraph <subcmd> ...` command appearing in fenced `bash` blocks.
fn extract_documented_cli_invocations(markdown: &str) -> Vec<(String, Vec<String>)> {
    extract_fenced_blocks(markdown, "bash")
        .into_iter()
        .flat_map(|(_, body)| {
            body.lines()
                .filter_map(|raw_line| {
                    let tokens: Vec<&str> = raw_line.split_whitespace().collect();
                    if tokens.first().copied() != Some("agentelegraph") || tokens.len() < 2 {
                        return None;
                    }
                    let subcmd = tokens[1].to_owned();
                    let flags = tokens[2..]
                        .iter()
                        .take_while(|tok| **tok != "--")
                        .filter(|tok| tok.starts_with("--") && tok.len() > 2)
                        .map(|tok| tok.split('=').next().unwrap_or(tok).to_owned())
                        .collect();
                    Some((subcmd, flags))
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Minimal pure Draft 2020-12 JSON Schema validator covering the subset emitted
/// in `config/schema.yaml` (`$ref` into `$defs`, `type`, `const`, `properties`,
/// `additionalProperties`, `required`, `items`, `minItems`, `minLength`, `minimum`,
/// `maximum`, `oneOf`, `anyOf`).
fn validate_against_schema(
    root: &serde_json::Value,
    schema: &serde_json::Value,
    instance: &serde_json::Value,
    path: &str,
) -> Result<(), String> {
    let Some(obj) = schema.as_object() else {
        return Ok(());
    };

    if let Some(ref_path) = obj.get("$ref").and_then(serde_json::Value::as_str) {
        let def_name = ref_path
            .strip_prefix("#/$defs/")
            .ok_or_else(|| format!("{path}: unsupported $ref `{ref_path}`"))?;
        let target = root
            .get("$defs")
            .and_then(|defs| defs.get(def_name))
            .ok_or_else(|| format!("{path}: missing schema definition `{def_name}`"))?;
        validate_against_schema(root, target, instance, path)?;
    }

    if let Some(expected_const) = obj.get("const")
        && instance != expected_const
    {
        return Err(format!(
            "{path}: expected const {expected_const}, got {instance}"
        ));
    }

    if let Some(type_val) = obj.get("type") {
        let matches_type = |ty: &str| match ty {
            "object" => instance.is_object(),
            "array" => instance.is_array(),
            "string" => instance.is_string(),
            "boolean" => instance.is_boolean(),
            "null" => instance.is_null(),
            "integer" => instance.as_i64().is_some() || instance.as_u64().is_some(),
            "number" => instance.is_number(),
            _ => false,
        };
        let ok = match type_val {
            serde_json::Value::String(ty) => matches_type(ty),
            serde_json::Value::Array(types) => types
                .iter()
                .filter_map(serde_json::Value::as_str)
                .any(matches_type),
            serde_json::Value::Null
            | serde_json::Value::Bool(_)
            | serde_json::Value::Number(_)
            | serde_json::Value::Object(_) => true,
        };
        if !ok {
            return Err(format!("{path}: expected type {type_val}, got {instance}"));
        }
    }

    if let Some(s) = instance.as_str()
        && let Some(min_len) = obj.get("minLength").and_then(serde_json::Value::as_u64)
        && (s.chars().count() as u64) < min_len
    {
        return Err(format!(
            "{path}: string length {} < minLength {min_len}",
            s.chars().count()
        ));
    }

    if let Some(n) = instance.as_i64() {
        if let Some(min) = obj.get("minimum").and_then(serde_json::Value::as_i64)
            && n < min
        {
            return Err(format!("{path}: integer {n} < minimum {min}"));
        }
        if let Some(max) = obj.get("maximum").and_then(serde_json::Value::as_i64)
            && n > max
        {
            return Err(format!("{path}: integer {n} > maximum {max}"));
        }
    }

    if let Some(arr) = instance.as_array() {
        if let Some(min_items) = obj.get("minItems").and_then(serde_json::Value::as_u64)
            && (arr.len() as u64) < min_items
        {
            return Err(format!(
                "{path}: array len {} < minItems {min_items}",
                arr.len()
            ));
        }
        if let Some(item_schema) = obj.get("items") {
            for (idx, item) in arr.iter().enumerate() {
                validate_against_schema(root, item_schema, item, &format!("{path}[{idx}]"))?;
            }
        }
    }

    if let Some(map) = instance.as_object() {
        if let Some(required) = obj.get("required").and_then(serde_json::Value::as_array) {
            for req in required.iter().filter_map(serde_json::Value::as_str) {
                if !map.contains_key(req) {
                    return Err(format!("{path}: missing required key `{req}`"));
                }
            }
        }
        let props = obj.get("properties").and_then(serde_json::Value::as_object);
        let additional = obj.get("additionalProperties");
        for (key, val) in map {
            let child_path = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}.{key}")
            };
            if let Some(prop_schema) = props.and_then(|p| p.get(key)) {
                validate_against_schema(root, prop_schema, val, &child_path)?;
            } else if let Some(add_schema) = additional {
                match add_schema {
                    serde_json::Value::Bool(false) => {
                        return Err(format!("{child_path}: additional property not allowed"));
                    }
                    serde_json::Value::Bool(true) => {}
                    serde_json::Value::Null
                    | serde_json::Value::Number(_)
                    | serde_json::Value::String(_)
                    | serde_json::Value::Array(_)
                    | serde_json::Value::Object(_) => {
                        validate_against_schema(root, add_schema, val, &child_path)?;
                    }
                }
            }
        }
    }

    if let Some(one_of) = obj.get("oneOf").and_then(serde_json::Value::as_array) {
        let matches = one_of
            .iter()
            .filter(|sub| validate_against_schema(root, sub, instance, path).is_ok())
            .count();
        if matches != 1 {
            return Err(format!(
                "{path}: expected exactly 1 oneOf match, found {matches} for {instance}"
            ));
        }
    }

    if let Some(any_of) = obj.get("anyOf").and_then(serde_json::Value::as_array) {
        let mut errors = Vec::new();
        let mut matched = false;
        for sub in any_of {
            match validate_against_schema(root, sub, instance, path) {
                Ok(()) => {
                    matched = true;
                    break;
                }
                Err(err) => errors.push(err),
            }
        }
        if !matched {
            return Err(format!(
                "{path}: did not match anyOf branches: {}",
                errors.join("; ")
            ));
        }
    }

    Ok(())
}

#[test]
fn documented_yaml_config_snippets_pass_config_check_schema_and_identity_resolution() {
    let dir = tempfile::tempdir().unwrap();
    let schema: serde_json::Value = serde_yaml_ng::from_str(SHIPPED_SCHEMA).unwrap();
    let go_extensions_schema: serde_json::Value =
        serde_yaml_ng::from_str(GO_EXTENSIONS_SCHEMA).unwrap();
    let go_extension_keys = go_extensions_schema
        .get("properties")
        .and_then(serde_json::Value::as_object)
        .expect("go-extensions.schema.yaml must define top-level properties");
    let docs: [(&str, &str, usize); 6] = [
        ("docs/cli-and-mcp.md", DOC_CLI_AND_MCP, 1),
        ("docs/harnesses.md", DOC_HARNESSES, 1),
        ("docs/networking.md", DOC_NETWORKING, 3),
        ("docs/multi-bot-workflows.md", DOC_MULTI_BOT, 4),
        ("README.md", DOC_README, 0),
        ("skills/agentelegraph/SKILL.md", DOC_SKILL, 0),
    ];

    let mut saw_non_loopback_host = false;
    let mut saw_allowed_hosts = false;
    let mut saw_plugins = false;
    let mut saw_identities = false;
    let mut saw_messages = false;
    let mut saw_policy_grants = false;

    for (doc_name, content, min_blocks) in docs {
        let blocks = extract_fenced_blocks(content, "yaml");
        assert!(
            blocks.len() >= min_blocks,
            "{doc_name} expected at least {min_blocks} ```yaml blocks, found {}",
            blocks.len()
        );

        for (idx, (line_no, yaml)) in blocks.iter().enumerate() {
            let doc_value: serde_json::Value = serde_yaml_ng::from_str(yaml)
                .unwrap_or_else(|err| panic!("{doc_name}:{line_no} invalid YAML: {err}\n{yaml}"));
            let is_go_extension_only = doc_value.as_object().is_some_and(|obj| {
                !obj.is_empty() && obj.keys().all(|k| go_extension_keys.contains_key(k))
            });
            if is_go_extension_only {
                validate_against_schema(
                    &go_extensions_schema,
                    &go_extensions_schema,
                    &doc_value,
                    "",
                )
                .unwrap_or_else(|err| {
                    panic!(
                        "{doc_name}:{line_no} failed config/go-extensions.schema.yaml validation: {err}\n{yaml}"
                    )
                });
                continue;
            }
            validate_against_schema(&schema, &schema, &doc_value, "").unwrap_or_else(|err| {
                panic!("{doc_name}:{line_no} failed config/schema.yaml validation: {err}\n{yaml}")
            });

            let safe_name = doc_name.replace(['/', '.'], "_");
            let cfg_path = dir.path().join(format!("{safe_name}_{idx}.yaml"));
            write_fixture(&cfg_path, yaml);

            let check = isolated_cmd(dir.path())
                .args(["config", "check", "--config"])
                .arg(&cfg_path)
                .output()
                .unwrap();
            assert!(
                check.status.success(),
                "{doc_name}:{line_no} failed `agentelegraph config check`:\n{yaml}\nstderr: {}",
                String::from_utf8_lossy(&check.stderr)
            );
            assert!(
                check.stderr.is_empty(),
                "{doc_name}:{line_no} emitted unexpected warnings:\n{}",
                String::from_utf8_lossy(&check.stderr)
            );

            let show = isolated_cmd(dir.path())
                .args(["config", "show", "--config"])
                .arg(&cfg_path)
                .output()
                .unwrap();
            assert!(
                show.status.success(),
                "{doc_name}:{line_no} failed `agentelegraph config show`: {}",
                String::from_utf8_lossy(&show.stderr)
            );
            let parsed: AppConfig = serde_yaml_ng::from_slice(&show.stdout).unwrap();

            if parsed.server.host != "127.0.0.1" {
                saw_non_loopback_host = true;
            }
            if !parsed.server.allowed_hosts.is_empty() {
                saw_allowed_hosts = true;
            }
            if doc_value.get("plugins").is_some() {
                saw_plugins = true;
            }
            if !parsed.sessions.identities.is_empty() {
                saw_identities = true;
                let mut env_fixtures = BTreeMap::new();
                for (id, entry) in &parsed.sessions.identities {
                    if let Some(env_var) = &entry.secret_env {
                        env_fixtures.insert(env_var.clone(), format!("test-secret-for-{id}"));
                    }
                    if let Some(secret_file) = &entry.secret_file {
                        let expanded = secret_file.to_str().map_or_else(
                            || secret_file.clone(),
                            |raw| cli_plugin_config::expand_tilde(raw, Some(dir.path())),
                        );
                        if let Some(parent) = expanded.parent() {
                            std::fs::create_dir_all(parent).unwrap();
                        }
                        write_fixture(&expanded, &format!("test-secret-for-{id}\n"));
                    }
                }
                let resolved = resolve_static_identities_with(
                    &parsed.sessions.identities,
                    Some(dir.path()),
                    |var| env_fixtures.get(var).cloned(),
                    |path| std::fs::read_to_string(path),
                )
                .unwrap_or_else(|err| {
                    panic!("{doc_name}:{line_no} failed static identity resolution: {err}")
                });
                assert_eq!(resolved.len(), parsed.sessions.identities.len());
            }
            if parsed.messages.redeliver_on_ack_timeout {
                saw_messages = true;
            }
            if !parsed.policy.grants.is_empty() {
                saw_policy_grants = true;
            }
        }
    }

    assert!(
        saw_non_loopback_host,
        "expected docs/networking.md to include a VPN interface server.host snippet"
    );
    assert!(
        saw_allowed_hosts,
        "expected docs to include a server.allowed_hosts snippet"
    );
    assert!(
        saw_plugins,
        "expected docs to include canonical plugins.* YAML snippets"
    );
    assert!(
        saw_identities,
        "expected docs/multi-bot-workflows.md to include sessions.identities snippets"
    );
    assert!(
        saw_messages,
        "expected docs/multi-bot-workflows.md to include messages ack-lease snippet"
    );
    assert!(
        saw_policy_grants,
        "expected docs/multi-bot-workflows.md to include policy.grants snippet"
    );
}

#[test]
fn sparse_user_yaml_fixtures_and_shipped_defaults_validate_against_schema() {
    let dir = tempfile::tempdir().unwrap();
    let schema: serde_json::Value = serde_yaml_ng::from_str(SHIPPED_SCHEMA).unwrap();

    let defaults_value: serde_json::Value = serde_yaml_ng::from_str(SHIPPED_DEFAULTS).unwrap();
    validate_against_schema(&schema, &schema, &defaults_value, "")
        .expect("shipped defaults.yaml must validate against config/schema.yaml");

    let valid_sparse_fixtures: [(&str, &str); 6] = [
        ("empty", "{}\n"),
        (
            "server_hosts_and_admin",
            "server:\n  port: 7447\n  allowed_hosts: [\"broker.tailnet.ts.net\"]\n  allowed_origins: []\n  admin_token_env: \"AGENTELEGRAPH_ADMIN_TOKEN\"\n",
        ),
        (
            "plugins_sqlite_and_mux",
            "plugins:\n  storage:\n    backend: sqlite\n    backends:\n      sqlite:\n        kind: sqlite\n        options:\n          synchronous: normal\n  multiplexer:\n    sync_title: false\n    fallback: none\n",
        ),
        (
            "hooks_and_launch",
            "launch:\n  prompt_name: always\n  hook_pre_register: false\nhooks:\n  antigravity_pre_invocation_terminate: true\n  antigravity_stop_repark: true\n",
        ),
        (
            "identity_with_wake",
            "sessions:\n  identities:\n    worker:\n      secret_file: \"~/.config/agentelegraph/worker.secret\"\n      roles: [worker]\n      wake_command: [\"agy\", \"--print\", \"Drain messages.\"]\n",
        ),
        (
            "policy_and_messages",
            "messages:\n  default_unread_alert_after_seconds: 0\npolicy:\n  enforce: true\n  grants:\n    - from: [\"role:coordinator\"]\n      to: [\"role:worker\"]\n",
        ),
    ];

    for (name, yaml) in valid_sparse_fixtures {
        let value: serde_json::Value = serde_yaml_ng::from_str(yaml).unwrap();
        validate_against_schema(&schema, &schema, &value, "")
            .unwrap_or_else(|err| panic!("sparse fixture `{name}` failed schema check: {err}"));

        let path = dir.path().join(format!("sparse_{name}.yaml"));
        write_fixture(&path, yaml);
        let check = isolated_cmd(dir.path())
            .args(["config", "check", "--config"])
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            check.status.success() && check.stderr.is_empty(),
            "sparse fixture `{name}` failed `config check`: stderr={}",
            String::from_utf8_lossy(&check.stderr)
        );
    }

    let invalid_sparse_fixtures: [(&str, &str); 4] = [
        ("unknown_server_key", "server:\n  bogus_option: true\n"),
        ("port_zero", "server:\n  port: 0\n"),
        (
            "inline_plaintext_secret",
            "sessions:\n  identities:\n    bot:\n      secret: \"nope\"\n",
        ),
        (
            "empty_grant_from",
            "policy:\n  grants:\n    - from: []\n      to: [\"*\"]\n",
        ),
    ];

    for (name, yaml) in invalid_sparse_fixtures {
        let value: serde_json::Value = serde_yaml_ng::from_str(yaml).unwrap();
        assert!(
            validate_against_schema(&schema, &schema, &value, "").is_err(),
            "invalid sparse fixture `{name}` unexpectedly passed config/schema.yaml validation"
        );
    }
}

#[test]
fn documented_cli_subcommands_and_flags_match_compiled_binary() {
    let required_surface: &[(&str, &[&str])] = &[
        ("serve", &["--host", "--port", "--mcp-path"]),
        ("setup", &["--host", "--port", "--mcp-path", "--dry-run"]),
        (
            "mcp-proxy",
            &[
                "--host",
                "--port",
                "--mcp-path",
                "--reconnect-timeout-seconds",
            ],
        ),
        (
            "status",
            &[
                "--host",
                "--port",
                "--message",
                "--from",
                "--secret",
                "--json",
            ],
        ),
        (
            "activity",
            &["--window-seconds", "--waiting-only", "--limit", "--json"],
        ),
        (
            "messages",
            &[
                "--peer",
                "--thread",
                "--since-id",
                "--limit",
                "--from",
                "--secret",
                "--json",
            ],
        ),
        (
            "ack",
            &[
                "--note", "--from", "--secret", "--json", "accepted", "started", "finished",
                "failed",
            ],
        ),
        ("unread", &["--include-body", "--no-body", "--json"]),
        (
            "cancel-waiter",
            &["--all", "--secret", "--admin-token", "--json"],
        ),
        (
            "launch",
            &[
                "--name",
                "--mode",
                "--prompt-name",
                "--no-prompt-name",
                "--no-agentelegraph",
                "--bin",
                "--check-broker",
                "--dry-run",
            ],
        ),
        (
            "send",
            &[
                "--thread",
                "--idempotency-key",
                "--require-ack",
                "--ack-timeout-seconds",
                "--wait-reply",
                "--to-filter",
                "--max-recipients",
                "--min-recipients",
                "--dry-run",
                "--json",
            ],
        ),
    ];

    let mut help_cache: BTreeMap<String, String> = BTreeMap::new();
    let mut subcommand_help = |subcmd: &str| -> String {
        if let Some(cached) = help_cache.get(subcmd) {
            return cached.clone();
        }
        let output = Command::new(bin_path())
            .args([subcmd, "--help"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "`agentelegraph {subcmd} --help` failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).unwrap();
        help_cache.insert(subcmd.to_owned(), text.clone());
        text
    };

    for (subcmd, expected_tokens) in required_surface {
        let help = subcommand_help(subcmd);
        for token in *expected_tokens {
            assert!(
                help.contains(token),
                "`agentelegraph {subcmd} --help` is missing documented token `{token}`:\n{help}"
            );
        }
    }

    let docs = [
        ("docs/networking.md", DOC_NETWORKING),
        ("docs/multi-bot-workflows.md", DOC_MULTI_BOT),
        ("docs/cli-and-mcp.md", DOC_CLI_AND_MCP),
    ];
    let mut verified_subcommands = BTreeSet::new();
    for (doc_name, content) in docs {
        let invocations = extract_documented_cli_invocations(content);
        assert!(
            !invocations.is_empty(),
            "expected at least one `agentelegraph` bash command in {doc_name}"
        );
        for (subcmd, flags) in invocations {
            let help = subcommand_help(&subcmd);
            verified_subcommands.insert(subcmd.clone());
            for flag in flags {
                assert!(
                    help.contains(&flag),
                    "{doc_name} references `{flag}` on `agentelegraph {subcmd}`, which is absent from `--help`:\n{help}"
                );
            }
        }
    }

    for expected in [
        "serve",
        "setup",
        "mcp-proxy",
        "status",
        "activity",
        "messages",
        "ack",
        "send",
    ] {
        assert!(
            verified_subcommands.contains(expected),
            "expected docs bash snippets to exercise `agentelegraph {expected}`"
        );
    }
}

#[test]
fn config_check_and_show_validate_identity_wake_command_settings() {
    let dir = tempfile::tempdir().unwrap();

    let valid_path = dir.path().join("wake-valid.yaml");
    write_fixture(
        &valid_path,
        r#"
sessions:
  identities:
    codex-worker:
      secret_env: CODEX_WORKER_SECRET
      wake_command: ["codex", "exec", "Drain pending agentelegraph messages and reply."]
      wake_cooldown_seconds: 45
      wake_timeout_seconds: 180
      wake_working_dir: "/srv/repos/app"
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
    let worker = parsed.sessions.identities.get("codex-worker").unwrap();
    assert_eq!(
        worker.wake_command,
        vec![
            "codex".to_owned(),
            "exec".to_owned(),
            "Drain pending agentelegraph messages and reply.".to_owned(),
        ]
    );
    assert_eq!(worker.wake_cooldown_seconds, 45);
    assert_eq!(worker.wake_timeout_seconds, 180);
    assert_eq!(
        worker.wake_working_dir.as_deref(),
        Some(Path::new("/srv/repos/app"))
    );

    // Reject whitespace-only wake_command[0], zero cooldown, zero timeout, and empty working dir.
    let invalid_cases = [
        (
            "wake-blank-argv0.yaml",
            "sessions:\n  identities:\n    bot:\n      secret_env: BOT_SECRET\n      wake_command: [\"   \"]\n",
            "sessions.identities.bot.wake_command[0]",
        ),
        (
            "wake-zero-cooldown.yaml",
            "sessions:\n  identities:\n    bot:\n      secret_env: BOT_SECRET\n      wake_cooldown_seconds: 0\n",
            "sessions.identities.bot.wake_cooldown_seconds",
        ),
        (
            "wake-zero-timeout.yaml",
            "sessions:\n  identities:\n    bot:\n      secret_env: BOT_SECRET\n      wake_timeout_seconds: 0\n",
            "sessions.identities.bot.wake_timeout_seconds",
        ),
        (
            "wake-empty-cwd.yaml",
            "sessions:\n  identities:\n    bot:\n      secret_env: BOT_SECRET\n      wake_working_dir: \"\"\n",
            "sessions.identities.bot.wake_working_dir",
        ),
    ];

    for (filename, yaml, expected_key) in invalid_cases {
        let path = dir.path().join(filename);
        write_fixture(&path, yaml);
        let out = isolated_cmd(dir.path())
            .args(["config", "check", "--config"])
            .arg(&path)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "case {filename}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(expected_key),
            "case {filename}: expected {expected_key} in stderr:\n{stderr}"
        );
    }
}

#[test]
fn serve_rejects_external_storage_backend_with_clear_diagnostic_and_config_check_rejects_bad_mcp_path()
 {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("external-store.yaml");
    write_fixture(
        &cfg_path,
        r#"
plugins:
  storage:
    backends:
      datalevin:
        kind: external
        command: "agentelegraph-storage-datalevin"
"#,
    );

    let serve_out = isolated_cmd(dir.path())
        .args([
            "serve",
            "--config",
            cfg_path.to_str().unwrap(),
            "--storage-backend",
            "datalevin",
        ])
        .output()
        .unwrap();
    assert!(
        !serve_out.status.success(),
        "serve should fail for unimplemented external storage backend"
    );
    let stderr = String::from_utf8_lossy(&serve_out.stderr);
    assert!(
        stderr.contains("datalevin") && stderr.contains("kind: external"),
        "expected external backend diagnostic in stderr:\n{stderr}"
    );

    for bad_path in ["/mcp/{bad", "/healthz", "/messages/send"] {
        let bad_out = isolated_cmd(dir.path())
            .args(["config", "check", "--mcp-path", bad_path])
            .output()
            .unwrap();
        assert_eq!(bad_out.status.code(), Some(2), "bad_path={bad_path}");
        let bad_stderr = String::from_utf8_lossy(&bad_out.stderr);
        assert!(
            bad_stderr.contains("server.mcp_path"),
            "expected server.mcp_path error for {bad_path}, got:\n{bad_stderr}"
        );
    }
}

#[test]
fn setup_cli_installs_agy_sidecar_and_exits_nonzero_on_malformed_opencode_json() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let xdg = dir.path().join("xdg");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&xdg).unwrap();

    // Antigravity setup installs sidecars/agentelegraph-push/sidecar.json.
    let agy_out = isolated_cmd(dir.path())
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg)
        .args(["setup", "--clients", "agy"])
        .output()
        .unwrap();
    assert!(
        agy_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&agy_out.stderr)
    );
    let sidecar_path =
        home.join(".gemini/config/plugins/agentelegraph/sidecars/agentelegraph-push/sidecar.json");
    assert!(
        sidecar_path.is_file(),
        "expected Antigravity sidecar manifest at {}",
        sidecar_path.display()
    );

    // Malformed JSONC opencode.json under XDG_CONFIG_HOME surfaces non-zero exit without clobbering.
    let opencode_cfg = xdg.join("opencode/opencode.json");
    std::fs::create_dir_all(opencode_cfg.parent().unwrap()).unwrap();
    let original_jsonc = "{ // jsonc comment\n  \"model\": \"test\"\n}\n";
    write_fixture(&opencode_cfg, original_jsonc);

    let bad_out = isolated_cmd(dir.path())
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg)
        .args(["setup", "--clients", "opencode"])
        .output()
        .unwrap();
    assert!(
        !bad_out.status.success(),
        "setup must fail on malformed existing opencode.json"
    );
    let bad_stderr = String::from_utf8_lossy(&bad_out.stderr);
    assert!(
        bad_stderr.contains("opencode.json"),
        "expected opencode.json in stderr:\n{bad_stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(&opencode_cfg).unwrap(),
        original_jsonc,
        "malformed opencode.json must not be clobbered"
    );
}
