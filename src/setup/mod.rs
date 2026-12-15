//! Non-Nix installer (`agentelegraph setup`) embedding plugin, skill, and launchd assets.

use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::core::Harness;

const SKILL_MD: &str = include_str!("../../skills/agentelegraph/SKILL.md");
const CLAUDE_PLUGIN_JSON: &str =
    include_str!("../../plugins/harnesses/claude/.claude-plugin/plugin.json");
const CLAUDE_MCP_JSON: &str = include_str!("../../plugins/harnesses/claude/.mcp.json");
const CLAUDE_HOOKS_JSON: &str = include_str!("../../plugins/harnesses/claude/hooks/hooks.json");
const ANTIGRAVITY_PLUGIN_JSON: &str =
    include_str!("../../plugins/harnesses/antigravity/plugin.json");
const ANTIGRAVITY_MCP_JSON: &str =
    include_str!("../../plugins/harnesses/antigravity/mcp_config.json");
const ANTIGRAVITY_HOOKS_JSON: &str = include_str!("../../plugins/harnesses/antigravity/hooks.json");
const CODEX_PLUGIN_JSON: &str =
    include_str!("../../plugins/harnesses/codex/.codex-plugin/plugin.json");
const CODEX_MCP_JSON: &str = include_str!("../../plugins/harnesses/codex/.mcp.json");
const OPENCODE_PLUGIN_TS: &str = include_str!("../../plugins/harnesses/opencode/agentelegraph.ts");
const LAUNCHD_PLIST_IN: &str = include_str!("../../nix/modules/launchd-agent.plist.in");

/// A single file planned for installation by `agentelegraph setup`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedFile {
    pub path: PathBuf,
    pub contents: String,
}

/// Typed errors returned by `agentelegraph setup`.
#[derive(Debug, thiserror::Error)]
pub enum SetupError {
    #[error("refusing to overwrite Nix-managed symlink {path} -> {target}")]
    NixManagedPath { path: String, target: String },
    #[error("failed to read {path}")]
    ReadIo {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to write {path}: {message}")]
    Io { path: String, message: String },
}

/// Computes the deterministic list of files `agentelegraph setup` will write.
pub fn plan_setup(
    clients: &[Harness],
    install_service: bool,
    home_dir: &Path,
    bin_path: &Path,
    broker_url: &str,
) -> Result<Vec<PlannedFile>, SetupError> {
    let bin_str = bin_path.display().to_string();
    let mut files = Vec::new();

    for &client in clients {
        match client {
            Harness::ClaudeCode => {
                let root = home_dir
                    .join(".claude")
                    .join("plugins")
                    .join("agentelegraph");
                files.push(PlannedFile {
                    path: root.join(".claude-plugin").join("plugin.json"),
                    contents: CLAUDE_PLUGIN_JSON.to_owned(),
                });
                files.push(PlannedFile {
                    path: root.join(".mcp.json"),
                    contents: render_mcp_config(CLAUDE_MCP_JSON, broker_url),
                });
                files.push(PlannedFile {
                    path: root.join("hooks").join("hooks.json"),
                    contents: render_hooks_config(CLAUDE_HOOKS_JSON, &bin_str),
                });
                files.push(PlannedFile {
                    path: root.join("skills").join("agentelegraph").join("SKILL.md"),
                    contents: SKILL_MD.to_owned(),
                });
            }
            Harness::Antigravity => {
                let root = home_dir
                    .join(".gemini")
                    .join("config")
                    .join("plugins")
                    .join("agentelegraph");
                files.push(PlannedFile {
                    path: root.join("plugin.json"),
                    contents: ANTIGRAVITY_PLUGIN_JSON.to_owned(),
                });
                files.push(PlannedFile {
                    path: root.join("mcp_config.json"),
                    contents: render_mcp_config(ANTIGRAVITY_MCP_JSON, broker_url),
                });
                files.push(PlannedFile {
                    path: root.join("hooks.json"),
                    contents: render_hooks_config(ANTIGRAVITY_HOOKS_JSON, &bin_str),
                });
                files.push(PlannedFile {
                    path: root.join("skills").join("agentelegraph").join("SKILL.md"),
                    contents: SKILL_MD.to_owned(),
                });
            }
            Harness::Codex => {
                let root = home_dir
                    .join(".codex")
                    .join("plugins")
                    .join("agentelegraph");
                files.push(PlannedFile {
                    path: root.join(".codex-plugin").join("plugin.json"),
                    contents: CODEX_PLUGIN_JSON.to_owned(),
                });
                files.push(PlannedFile {
                    path: root.join(".mcp.json"),
                    contents: render_mcp_config(CODEX_MCP_JSON, broker_url),
                });
                files.push(PlannedFile {
                    path: root.join("skills").join("agentelegraph").join("SKILL.md"),
                    contents: SKILL_MD.to_owned(),
                });
            }
            Harness::OpenCode => {
                let config_dir = home_dir.join(".config").join("opencode");
                let config_path = config_dir.join("opencode.json");
                let existing = match std::fs::read_to_string(&config_path) {
                    Ok(raw) => Some(raw),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
                    Err(source) => {
                        return Err(SetupError::ReadIo {
                            path: config_path.display().to_string(),
                            source,
                        });
                    }
                };
                if let Some(contents) = merge_opencode_mcp_config(existing.as_deref(), broker_url) {
                    files.push(PlannedFile {
                        path: config_path,
                        contents,
                    });
                }
                files.push(PlannedFile {
                    path: config_dir.join("plugins").join("agentelegraph.ts"),
                    contents: OPENCODE_PLUGIN_TS.to_owned(),
                });
                files.push(PlannedFile {
                    path: config_dir
                        .join("skills")
                        .join("agentelegraph")
                        .join("SKILL.md"),
                    contents: SKILL_MD.to_owned(),
                });
            }
        }
    }

    if install_service {
        let log_dir = home_dir.join("Library").join("Logs");
        let plist = render_launchd_plist(&bin_str, &log_dir.display().to_string());
        files.push(PlannedFile {
            path: launchd_plist_path(home_dir),
            contents: plist,
        });
    }

    Ok(files)
}

/// Returns the user `launchd` plist destination under `home_dir`.
pub fn launchd_plist_path(home_dir: &Path) -> PathBuf {
    home_dir
        .join("Library")
        .join("LaunchAgents")
        .join("io.github.nhooey.agentelegraph.plist")
}

/// Returns true when `path` looks like an ephemeral Cargo `target/debug/` build artifact.
pub fn is_temporary_build_path(path: &Path) -> bool {
    let parts: Vec<&str> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => s.to_str(),
            Component::Prefix(_)
            | Component::RootDir
            | Component::CurDir
            | Component::ParentDir => None,
        })
        .collect();
    parts.windows(2).any(|w| w == ["target", "debug"])
}

fn merge_opencode_mcp_config(existing: Option<&str>, broker_url: &str) -> Option<String> {
    let mut root = match existing {
        Some(raw) => match serde_json::from_str::<Value>(raw) {
            Ok(Value::Object(map)) => map,
            _ => return None,
        },
        None => {
            let mut map = serde_json::Map::new();
            map.insert(
                "$schema".to_owned(),
                Value::String("https://opencode.ai/config.json".to_owned()),
            );
            map
        }
    };

    let mcp_entry = root
        .entry("mcp")
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    let mcp_obj = mcp_entry.as_object_mut()?;
    mcp_obj.insert(
        "agentelegraph".to_owned(),
        serde_json::json!({
            "type": "remote",
            "url": broker_url,
            "enabled": true,
        }),
    );

    serde_json::to_string_pretty(&Value::Object(root))
        .ok()
        .map(|s| format!("{s}\n"))
}

fn render_mcp_config(template: &str, broker_url: &str) -> String {
    let Ok(mut value) = serde_json::from_str::<Value>(template) else {
        return template.to_owned();
    };
    if let Some(servers) = value.get_mut("mcpServers").and_then(Value::as_object_mut) {
        for key in ["broker", "agentelegraph"] {
            if let Some(entry) = servers.get_mut(key).and_then(Value::as_object_mut) {
                entry.insert("url".to_owned(), Value::String(broker_url.to_owned()));
            }
        }
    }
    serde_json::to_string_pretty(&value)
        .map(|s| format!("{s}\n"))
        .unwrap_or_else(|_| template.to_owned())
}

fn render_hooks_config(template: &str, bin_path: &str) -> String {
    let Ok(mut value) = serde_json::from_str::<Value>(template) else {
        return template.to_owned();
    };
    let quoted_bin = crate::util::shell_quote(bin_path);
    rewrite_hook_commands(&mut value, &quoted_bin);
    serde_json::to_string_pretty(&value)
        .map(|s| format!("{s}\n"))
        .unwrap_or_else(|_| template.to_owned())
}

fn rewrite_hook_commands(value: &mut Value, quoted_bin: &str) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(cmd)) = map.get_mut("command")
                && let Some(rest) = cmd.strip_prefix("agentelegraph hook")
            {
                *cmd = format!("{quoted_bin} hook{rest}");
            }
            for child in map.values_mut() {
                rewrite_hook_commands(child, quoted_bin);
            }
        }
        Value::Array(items) => {
            for item in items {
                rewrite_hook_commands(item, quoted_bin);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

fn xml_escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Renders the standalone `launchd` plist template with the concrete binary and log paths.
pub fn render_launchd_plist(bin_path: &str, log_dir: &str) -> String {
    LAUNCHD_PLIST_IN
        .replace("@AGENTELEGRAPH_BIN@", &xml_escape(bin_path))
        .replace("@LOG_DIR@", &xml_escape(log_dir))
}

/// Checks every target for `/nix/store` symlinks and writes planned files unless `dry_run` is true.
pub fn apply_plan(files: &[PlannedFile], dry_run: bool) -> Result<(), SetupError> {
    for file in files {
        check_not_nix_managed(&file.path)?;
    }
    if dry_run {
        return Ok(());
    }
    for file in files {
        if let Some(parent) = file.path.parent() {
            std::fs::create_dir_all(parent).map_err(|err| SetupError::Io {
                path: parent.display().to_string(),
                message: err.to_string(),
            })?;
        }
        std::fs::write(&file.path, &file.contents).map_err(|err| SetupError::Io {
            path: file.path.display().to_string(),
            message: err.to_string(),
        })?;
    }
    Ok(())
}

fn check_not_nix_managed(path: &Path) -> Result<(), SetupError> {
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
        && let Ok(target) = std::fs::read_link(path)
        && target.starts_with("/nix/store")
    {
        return Err(SetupError::NixManagedPath {
            path: path.display().to_string(),
            target: target.display().to_string(),
        });
    }
    Ok(())
}

/// Detects which of the four supported CLIs are currently present on `PATH`.
pub fn detect_installed_clients(path_env: Option<&std::ffi::OsStr>) -> Vec<Harness> {
    let Some(raw) = path_env else {
        return Vec::new();
    };
    let dirs: Vec<PathBuf> = std::env::split_paths(raw).collect();
    [
        Harness::ClaudeCode,
        Harness::Antigravity,
        Harness::Codex,
        Harness::OpenCode,
    ]
    .into_iter()
    .filter(|client| {
        dirs.iter()
            .any(|dir| dir.join(client.binary_name()).is_file())
    })
    .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn dry_run_does_not_write_files_and_plist_substitutes_paths() {
        let home = tempdir().unwrap();
        let bin = Path::new("/opt/local/bin/agentelegraph");
        let files = plan_setup(
            &[Harness::ClaudeCode, Harness::OpenCode],
            true,
            home.path(),
            bin,
            "http://127.0.0.1:8444/custom-mcp",
        )
        .unwrap();

        let plist = files
            .iter()
            .find(|f| f.path.ends_with("io.github.nhooey.agentelegraph.plist"))
            .unwrap();
        assert!(plist.contents.contains("/opt/local/bin/agentelegraph"));
        assert!(!plist.contents.contains("@AGENTELEGRAPH_BIN@"));

        let claude_mcp = files
            .iter()
            .find(|f| f.path.ends_with(".mcp.json"))
            .unwrap();
        let parsed_mcp: Value = serde_json::from_str(&claude_mcp.contents).unwrap();
        assert_eq!(
            parsed_mcp["mcpServers"]["agentelegraph"]["url"],
            "http://127.0.0.1:8444/custom-mcp"
        );

        apply_plan(&files, true).unwrap();
        assert!(!plist.path.exists());

        apply_plan(&files, false).unwrap();
        assert!(plist.path.exists());
    }

    #[test]
    fn agy_mcp_config_preserves_timeout_and_tool_options_with_custom_broker_url() {
        let home = tempdir().unwrap();
        let bin = Path::new("/opt/local/bin/agentelegraph");
        let files = plan_setup(
            &[Harness::Antigravity],
            false,
            home.path(),
            bin,
            "http://127.0.0.1:8444/custom-mcp",
        )
        .unwrap();

        let agy_mcp = files
            .iter()
            .find(|f| f.path.ends_with("mcp_config.json"))
            .unwrap();
        let parsed: Value = serde_json::from_str(&agy_mcp.contents).unwrap();
        let server = &parsed["mcpServers"]["broker"];

        assert_eq!(server["url"], "http://127.0.0.1:8444/custom-mcp");
        assert_eq!(server["timeoutSeconds"], -1);
        for tool in [
            "register",
            "list_sessions",
            "send_message",
            "revoke_message",
            "wait_for_message",
        ] {
            assert_eq!(server["tools"][tool]["eager"], true);
        }
        assert_eq!(server["tools"]["wait_for_message"]["background"], "always");
    }

    #[test]
    fn hooks_json_quotes_and_escapes_special_bin_paths() {
        let home = tempdir().unwrap();
        let bin = Path::new(r#"/opt/my "dir"/bin/agentelegraph"#);
        let files = plan_setup(
            &[Harness::ClaudeCode, Harness::Antigravity],
            false,
            home.path(),
            bin,
            "http://127.0.0.1:7337/mcp",
        )
        .unwrap();

        for name in ["hooks.json"] {
            for file in files.iter().filter(|f| f.path.ends_with(name)) {
                let parsed: Value = serde_json::from_str(&file.contents)
                    .expect("rendered hooks.json must remain valid JSON");
                let cmd = parsed["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
                    .as_str()
                    .unwrap();
                assert!(cmd.starts_with("'/opt/my \"dir\"/bin/agentelegraph' hook "));
                if file.path.to_string_lossy().contains(".gemini") {
                    assert_eq!(
                        parsed["hooks"]["PreToolUse"][0]["matcher"],
                        "(.*(agentelegraph|broker).*(register|wait_for_message)|call_mcp_tool)"
                    );
                    assert_eq!(
                        parsed["hooks"]["PostToolUse"][0]["matcher"],
                        "(.*(agentelegraph|broker).*(register|wait_for_message)|call_mcp_tool)"
                    );
                } else {
                    assert_eq!(
                        parsed["hooks"]["PreToolUse"][0]["matcher"],
                        "mcp__.*agentelegraph.*(register|wait_for_message)"
                    );
                    assert_eq!(
                        parsed["hooks"]["PostToolUse"][0]["matcher"],
                        "mcp__.*agentelegraph.*(register|wait_for_message)"
                    );
                }
                if let Some(post_cmd) =
                    parsed["hooks"]["PostToolUse"][0]["hooks"][0]["command"].as_str()
                {
                    assert!(post_cmd.starts_with("'/opt/my \"dir\"/bin/agentelegraph' hook "));
                }
            }
        }
    }

    #[test]
    fn detects_temporary_target_debug_build_paths() {
        assert!(is_temporary_build_path(Path::new(
            "/work/agentelegraph/target/debug/agentelegraph"
        )));
        assert!(!is_temporary_build_path(Path::new(
            "/usr/local/bin/agentelegraph"
        )));
    }

    #[cfg(unix)]
    #[test]
    fn refuses_to_overwrite_nix_store_symlink() {
        let home = tempdir().unwrap();
        let target = home
            .path()
            .join(".config")
            .join("opencode")
            .join("plugins")
            .join("agentelegraph.ts");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(
            "/nix/store/fake-hash-opencode-plugin/agentelegraph.ts",
            &target,
        )
        .unwrap();

        let files = plan_setup(
            &[Harness::OpenCode],
            false,
            home.path(),
            Path::new("/usr/local/bin/agentelegraph"),
            "http://127.0.0.1:7337/mcp",
        )
        .unwrap();
        let err = apply_plan(&files, false).unwrap_err();
        assert!(matches!(err, SetupError::NixManagedPath { .. }));
    }

    #[test]
    fn opencode_setup_creates_and_merges_mcp_config_non_destructively() {
        let home = tempdir().unwrap();
        let bin = Path::new("/usr/local/bin/agentelegraph");

        // Fresh install creates ~/.config/opencode/opencode.json with remote MCP entry.
        let fresh_files = plan_setup(
            &[Harness::OpenCode],
            false,
            home.path(),
            bin,
            "http://127.0.0.1:8444/custom-mcp",
        )
        .unwrap();
        let config_file = fresh_files
            .iter()
            .find(|f| f.path.ends_with("opencode.json"))
            .unwrap();
        let parsed: Value = serde_json::from_str(&config_file.contents).unwrap();
        assert_eq!(parsed["$schema"], "https://opencode.ai/config.json");
        assert_eq!(parsed["mcp"]["agentelegraph"]["type"], "remote");
        assert_eq!(
            parsed["mcp"]["agentelegraph"]["url"],
            "http://127.0.0.1:8444/custom-mcp"
        );
        assert_eq!(parsed["mcp"]["agentelegraph"]["enabled"], true);

        // Existing opencode.json with other settings and MCP servers is merged non-destructively.
        std::fs::create_dir_all(config_file.path.parent().unwrap()).unwrap();
        std::fs::write(
            &config_file.path,
            r#"{
  "model": "anthropic/claude-sonnet-4",
  "mcp": {
    "other": { "type": "local", "command": ["other-mcp"] }
  }
}
"#,
        )
        .unwrap();

        let merged_files = plan_setup(
            &[Harness::OpenCode],
            false,
            home.path(),
            bin,
            "http://127.0.0.1:7337/mcp",
        )
        .unwrap();
        let merged = merged_files
            .iter()
            .find(|f| f.path.ends_with("opencode.json"))
            .unwrap();
        let merged_json: Value = serde_json::from_str(&merged.contents).unwrap();
        assert_eq!(merged_json["model"], "anthropic/claude-sonnet-4");
        assert_eq!(merged_json["mcp"]["other"]["type"], "local");
        assert_eq!(
            merged_json["mcp"]["agentelegraph"]["url"],
            "http://127.0.0.1:7337/mcp"
        );

        // Invalid JSON in existing opencode.json is not clobbered.
        std::fs::write(&config_file.path, "{ // jsonc comment not valid json").unwrap();
        let skipped_files = plan_setup(
            &[Harness::OpenCode],
            false,
            home.path(),
            bin,
            "http://127.0.0.1:7337/mcp",
        )
        .unwrap();
        assert!(
            !skipped_files
                .iter()
                .any(|f| f.path.ends_with("opencode.json"))
        );
    }

    #[test]
    fn opencode_setup_propagates_non_not_found_read_errors() {
        let home = tempdir().unwrap();
        let bin = Path::new("/usr/local/bin/agentelegraph");
        let config_path = home
            .path()
            .join(".config")
            .join("opencode")
            .join("opencode.json");
        std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();

        // Invalid UTF-8 bytes must return SetupError::ReadIo instead of clobbering the file.
        std::fs::write(&config_path, [0xff_u8, 0xfe, 0xfd]).unwrap();
        let err = plan_setup(
            &[Harness::OpenCode],
            false,
            home.path(),
            bin,
            "http://127.0.0.1:7337/mcp",
        )
        .unwrap_err();
        match &err {
            SetupError::ReadIo { path, source } => {
                assert!(path.ends_with("opencode.json"));
                assert_eq!(source.kind(), std::io::ErrorKind::InvalidData);
            }
            SetupError::NixManagedPath { .. } | SetupError::Io { .. } => {
                panic!("expected SetupError::ReadIo, got {err:?}");
            }
        }
        assert!(std::error::Error::source(&err).is_some());

        // A directory at opencode.json also fails with SetupError::ReadIo instead of NotFound.
        std::fs::remove_file(&config_path).unwrap();
        std::fs::create_dir(&config_path).unwrap();
        let dir_err = plan_setup(
            &[Harness::OpenCode],
            false,
            home.path(),
            bin,
            "http://127.0.0.1:7337/mcp",
        )
        .unwrap_err();
        assert!(matches!(dir_err, SetupError::ReadIo { .. }));
    }
}
