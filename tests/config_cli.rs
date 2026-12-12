#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::process::Command;

use agentelegraph::config::{AppConfig, SHIPPED_DEFAULTS, SHIPPED_SCHEMA};

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_agentelegraph")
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
    std::fs::write(&cfg_path, "server:\n  port: 8444\n").unwrap();

    let output = Command::new(bin_path())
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
    std::fs::write(&valid_path, "server:\n  port: 8555\n").unwrap();

    let ok = Command::new(bin_path())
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
    std::fs::write(&unknown_key_path, "server:\n  unknown_field: 1\n").unwrap();

    let bad = Command::new(bin_path())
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
    let missing = Command::new(bin_path())
        .args(["config", "check", "--config"])
        .arg(missing_path)
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(2));
}
