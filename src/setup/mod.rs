//! Non-Nix installer (`agentelegraph setup`) embedding plugin, skill, and launchd assets.

use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::core::Harness;

const SKILL_MD: &str = include_str!("../../skills/agentelegraph/SKILL.md");
const CLAUDE_PLUGIN_JSON: &str = include_str!("../../plugins/claude/.claude-plugin/plugin.json");
const CLAUDE_MCP_JSON: &str = include_str!("../../plugins/claude/.mcp.json");
const CLAUDE_HOOKS_JSON: &str = include_str!("../../plugins/claude/hooks/hooks.json");
const ANTIGRAVITY_PLUGIN_JSON: &str = include_str!("../../plugins/antigravity/plugin.json");
const ANTIGRAVITY_MCP_JSON: &str = include_str!("../../plugins/antigravity/mcp_config.json");
const ANTIGRAVITY_HOOKS_JSON: &str = include_str!("../../plugins/antigravity/hooks.json");
const CODEX_PLUGIN_JSON: &str = include_str!("../../plugins/codex/.codex-plugin/plugin.json");
const CODEX_MCP_JSON: &str = include_str!("../../plugins/codex/.mcp.json");
const OPENCODE_PLUGIN_TS: &str = include_str!("../../plugins/opencode/agentelegraph.ts");
const LAUNCHD_PLIST_IN: &str = include_str!("../../nix/modules/launchd-agent.plist.in");

const DEFAULT_BROKER_HOST: &str = "127.0.0.1";
const DEFAULT_BROKER_PORT: u16 = 7337;
const DEFAULT_BROKER_MCP_PATH: &str = "/mcp";

/// Client targets supported by `agentelegraph setup`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SetupClient {
    /// Interactive CLI coding harness (`agy`, `claude`, `codex`, `opencode`).
    Harness(Harness),
    /// Anthropic Claude Desktop app (`claude_desktop_config.json`).
    ClaudeDesktop,
}

impl From<Harness> for SetupClient {
    fn from(value: Harness) -> Self {
        Self::Harness(value)
    }
}

/// Transport mode rendered into generated harness MCP configs by `agentelegraph setup`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum McpTransportMode {
    /// Launch `agentelegraph mcp-proxy` over stdio (default, shields listeners across broker restarts).
    #[default]
    StdioProxy,
    /// Point harnesses directly at the broker's Streamable HTTP URL (`--direct-http` escape hatch).
    DirectHttp,
}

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

/// Configuration inputs for planning `agentelegraph setup` file writes.
#[derive(Debug, Clone, Copy)]
pub struct SetupPlanInput<'a> {
    pub clients: &'a [SetupClient],
    pub install_service: bool,
    pub home_dir: &'a Path,
    pub xdg_config_home: Option<&'a Path>,
    pub bin_path: &'a Path,
    pub broker_url: &'a str,
    pub transport: McpTransportMode,
}

/// Purely computes the deterministic list of files `agentelegraph setup` will write
/// with zero filesystem I/O.
///
/// Callers pass any existing `opencode.json` and `claude_desktop_config.json` contents
/// via `existing_opencode_json` and `existing_claude_desktop_json` (or use
/// [`plan_setup_from_disk`] as the thin filesystem shell).
#[must_use]
pub fn plan_setup(
    input: &SetupPlanInput<'_>,
    existing_opencode_json: Option<&str>,
    existing_claude_desktop_json: Option<&str>,
) -> Vec<PlannedFile> {
    let bin_str = input.bin_path.display().to_string();
    let mut files = Vec::new();

    for &client in input.clients {
        match client {
            SetupClient::Harness(Harness::ClaudeCode) => {
                let root = input
                    .home_dir
                    .join(".claude")
                    .join("plugins")
                    .join("agentelegraph");
                files.push(PlannedFile {
                    path: root.join(".claude-plugin").join("plugin.json"),
                    contents: CLAUDE_PLUGIN_JSON.to_owned(),
                });
                files.push(PlannedFile {
                    path: root.join(".mcp.json"),
                    contents: render_mcp_config(
                        CLAUDE_MCP_JSON,
                        &bin_str,
                        input.broker_url,
                        input.transport,
                    ),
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
            SetupClient::Harness(Harness::Antigravity) => {
                let root = input
                    .home_dir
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
                    contents: render_mcp_config(
                        ANTIGRAVITY_MCP_JSON,
                        &bin_str,
                        input.broker_url,
                        input.transport,
                    ),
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
            SetupClient::Harness(Harness::Codex) => {
                let root = input
                    .home_dir
                    .join(".codex")
                    .join("plugins")
                    .join("agentelegraph");
                files.push(PlannedFile {
                    path: root.join(".codex-plugin").join("plugin.json"),
                    contents: CODEX_PLUGIN_JSON.to_owned(),
                });
                files.push(PlannedFile {
                    path: root.join(".mcp.json"),
                    contents: render_mcp_config(
                        CODEX_MCP_JSON,
                        &bin_str,
                        input.broker_url,
                        input.transport,
                    ),
                });
                files.push(PlannedFile {
                    path: root.join("skills").join("agentelegraph").join("SKILL.md"),
                    contents: SKILL_MD.to_owned(),
                });
            }
            SetupClient::Harness(Harness::OpenCode) => {
                let config_dir = input.home_dir.join(".config").join("opencode");
                let config_path = opencode_config_path(input.home_dir);
                if let Some(contents) =
                    merge_opencode_mcp_config(existing_opencode_json, input.broker_url)
                {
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
            SetupClient::ClaudeDesktop => {
                let config_path = claude_desktop_config_path(input.home_dir, input.xdg_config_home);
                if let Some(contents) = merge_claude_desktop_mcp_config(
                    existing_claude_desktop_json,
                    &bin_str,
                    input.broker_url,
                ) {
                    files.push(PlannedFile {
                        path: config_path,
                        contents,
                    });
                }
            }
        }
    }

    if input.install_service {
        let log_dir = input.home_dir.join("Library").join("Logs");
        let plist = render_launchd_plist(&bin_str, &log_dir.display().to_string());
        files.push(PlannedFile {
            path: launchd_plist_path(input.home_dir),
            contents: plist,
        });
    }

    files
}

/// Thin filesystem shell around [`plan_setup`]: reads existing OpenCode and Claude Desktop
/// JSON files when those clients are selected, then delegates purely to [`plan_setup`].
pub fn plan_setup_from_disk(input: &SetupPlanInput<'_>) -> Result<Vec<PlannedFile>, SetupError> {
    let existing_opencode = if input
        .clients
        .contains(&SetupClient::Harness(Harness::OpenCode))
    {
        read_optional_config(&opencode_config_path(input.home_dir))?
    } else {
        None
    };
    let existing_claude_desktop = if input.clients.contains(&SetupClient::ClaudeDesktop) {
        read_optional_config(&claude_desktop_config_path(
            input.home_dir,
            input.xdg_config_home,
        ))?
    } else {
        None
    };
    Ok(plan_setup(
        input,
        existing_opencode.as_deref(),
        existing_claude_desktop.as_deref(),
    ))
}

/// Returns the OpenCode configuration file path under `home_dir`.
#[must_use]
pub fn opencode_config_path(home_dir: &Path) -> PathBuf {
    home_dir
        .join(".config")
        .join("opencode")
        .join("opencode.json")
}

fn read_optional_config(path: &Path) -> Result<Option<String>, SetupError> {
    match std::fs::read_to_string(path) {
        Ok(raw) => Ok(Some(raw)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(SetupError::ReadIo {
            path: path.display().to_string(),
            source,
        }),
    }
}

/// Returns the Claude Desktop configuration directory for the current OS.
pub fn claude_desktop_config_dir(home_dir: &Path, xdg_config_home: Option<&Path>) -> PathBuf {
    claude_desktop_config_dir_for_os(home_dir, xdg_config_home, cfg!(target_os = "macos"))
}

fn claude_desktop_config_dir_for_os(
    home_dir: &Path,
    xdg_config_home: Option<&Path>,
    is_macos: bool,
) -> PathBuf {
    if is_macos {
        home_dir
            .join("Library")
            .join("Application Support")
            .join("Claude")
    } else {
        let base = xdg_config_home
            .filter(|p| !p.as_os_str().is_empty())
            .map_or_else(|| home_dir.join(".config"), Path::to_path_buf);
        base.join("Claude")
    }
}

/// Returns the Claude Desktop `claude_desktop_config.json` path for the current OS.
pub fn claude_desktop_config_path(home_dir: &Path, xdg_config_home: Option<&Path>) -> PathBuf {
    claude_desktop_config_dir(home_dir, xdg_config_home).join("claude_desktop_config.json")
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

fn merge_claude_desktop_mcp_config(
    existing: Option<&str>,
    bin_path: &str,
    broker_url: &str,
) -> Option<String> {
    let mut root = match existing {
        Some(raw) => match serde_json::from_str::<Value>(raw) {
            Ok(Value::Object(map)) => map,
            _ => return None,
        },
        None => serde_json::Map::new(),
    };

    let servers_entry = root
        .entry("mcpServers")
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    let servers_obj = servers_entry.as_object_mut()?;
    servers_obj.insert(
        "agentelegraph_broker".to_owned(),
        serde_json::json!({
            "command": bin_path,
            "args": proxy_args_for_broker_url(broker_url),
        }),
    );

    serde_json::to_string_pretty(&Value::Object(root))
        .ok()
        .map(|s| format!("{s}\n"))
}

/// Builds the `agentelegraph mcp-proxy` argument vector for `broker_url`,
/// forwarding `--host`, `--port`, and `--mcp-path` only when non-default.
pub fn proxy_args_for_broker_url(broker_url: &str) -> Vec<String> {
    let mut args = vec!["mcp-proxy".to_owned()];
    let Some((host, port, mcp_path)) = parse_broker_url(broker_url) else {
        return args;
    };
    if host != DEFAULT_BROKER_HOST {
        args.push("--host".to_owned());
        args.push(host);
    }
    if port != DEFAULT_BROKER_PORT {
        args.push("--port".to_owned());
        args.push(port.to_string());
    }
    if mcp_path != DEFAULT_BROKER_MCP_PATH {
        args.push("--mcp-path".to_owned());
        args.push(mcp_path);
    }
    args
}

fn parse_broker_url(broker_url: &str) -> Option<(String, u16, String)> {
    let rest = broker_url
        .strip_prefix("http://")
        .or_else(|| broker_url.strip_prefix("https://"))?;
    let (authority, path_raw) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, DEFAULT_BROKER_MCP_PATH),
    };
    let mcp_path = if path_raw.is_empty() {
        DEFAULT_BROKER_MCP_PATH.to_owned()
    } else {
        path_raw.to_owned()
    };

    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let close_idx = after_open.find(']')?;
        let host = after_open[..close_idx].to_owned();
        let tail = &after_open[close_idx + 1..];
        let port = match tail.strip_prefix(':') {
            Some(port_str) => port_str.parse::<u16>().ok()?,
            None if tail.is_empty() => DEFAULT_BROKER_PORT,
            None => return None,
        };
        (host, port)
    } else {
        match authority.rsplit_once(':') {
            Some((host_part, port_str)) if !host_part.is_empty() => {
                (host_part.to_owned(), port_str.parse::<u16>().ok()?)
            }
            _ if !authority.is_empty() => (authority.to_owned(), DEFAULT_BROKER_PORT),
            _ => return None,
        }
    };

    Some((host, port, mcp_path))
}

/// Renders a harness MCP config JSON template for either the default stdio
/// `agentelegraph mcp-proxy` transport or the `--direct-http` escape hatch.
pub fn render_mcp_config(
    template: &str,
    bin_path: &str,
    broker_url: &str,
    transport: McpTransportMode,
) -> String {
    let Ok(mut value) = serde_json::from_str::<Value>(template) else {
        return template.to_owned();
    };
    if let Some(servers) = value.get_mut("mcpServers").and_then(Value::as_object_mut) {
        for key in ["broker", "agentelegraph"] {
            if let Some(entry) = servers.get_mut(key).and_then(Value::as_object_mut) {
                match transport {
                    McpTransportMode::StdioProxy => {
                        entry.remove("url");
                        entry.remove("type");
                        entry.insert("command".to_owned(), Value::String(bin_path.to_owned()));
                        entry.insert(
                            "args".to_owned(),
                            Value::Array(
                                proxy_args_for_broker_url(broker_url)
                                    .into_iter()
                                    .map(Value::String)
                                    .collect(),
                            ),
                        );
                    }
                    McpTransportMode::DirectHttp => {
                        entry.remove("command");
                        entry.remove("args");
                        if key == "agentelegraph" {
                            entry.insert("type".to_owned(), Value::String("http".to_owned()));
                        }
                        entry.insert("url".to_owned(), Value::String(broker_url.to_owned()));
                    }
                }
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

/// Detects which supported CLI harnesses are currently present on `PATH`, plus
/// Claude Desktop when its configuration directory already exists.
pub fn detect_installed_clients(
    path_env: Option<&std::ffi::OsStr>,
    home_dir: &Path,
    xdg_config_home: Option<&Path>,
) -> Vec<SetupClient> {
    let mut detected: Vec<SetupClient> = match path_env {
        Some(raw) => {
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
            .map(SetupClient::Harness)
            .collect()
        }
        None => Vec::new(),
    };

    if claude_desktop_config_dir(home_dir, xdg_config_home).is_dir() {
        detected.push(SetupClient::ClaudeDesktop);
    }

    detected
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
        let files = plan_setup_from_disk(&SetupPlanInput {
            clients: &[
                SetupClient::Harness(Harness::ClaudeCode),
                SetupClient::Harness(Harness::OpenCode),
            ],
            install_service: true,
            home_dir: home.path(),
            xdg_config_home: None,
            bin_path: bin,
            broker_url: "http://127.0.0.1:8444/custom-mcp",
            transport: McpTransportMode::StdioProxy,
        })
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
            parsed_mcp["mcpServers"]["agentelegraph"]["command"],
            "/opt/local/bin/agentelegraph"
        );
        assert_eq!(
            parsed_mcp["mcpServers"]["agentelegraph"]["args"],
            serde_json::json!(["mcp-proxy", "--port", "8444", "--mcp-path", "/custom-mcp"])
        );
        assert!(
            parsed_mcp["mcpServers"]["agentelegraph"]
                .get("url")
                .is_none()
        );

        apply_plan(&files, true).unwrap();
        assert!(!plist.path.exists());

        apply_plan(&files, false).unwrap();
        assert!(plist.path.exists());
    }

    #[test]
    fn agy_mcp_config_preserves_timeout_and_tool_options_in_stdio_and_direct_http_modes() {
        let home = Path::new("/virtual/home");
        let bin = Path::new("/opt/local/bin/agentelegraph");

        // Default stdio proxy mode with custom port and path.
        let stdio_files = plan_setup(
            &SetupPlanInput {
                clients: &[SetupClient::Harness(Harness::Antigravity)],
                install_service: false,
                home_dir: home,
                xdg_config_home: None,
                bin_path: bin,
                broker_url: "http://127.0.0.1:8444/custom-mcp",
                transport: McpTransportMode::StdioProxy,
            },
            None,
            None,
        );
        let agy_stdio = stdio_files
            .iter()
            .find(|f| f.path.ends_with("mcp_config.json"))
            .unwrap();
        let parsed_stdio: Value = serde_json::from_str(&agy_stdio.contents).unwrap();
        let stdio_server = &parsed_stdio["mcpServers"]["broker"];

        assert_eq!(stdio_server["command"], "/opt/local/bin/agentelegraph");
        assert_eq!(
            stdio_server["args"],
            serde_json::json!(["mcp-proxy", "--port", "8444", "--mcp-path", "/custom-mcp"])
        );
        assert!(stdio_server.get("url").is_none());
        assert_eq!(stdio_server["timeoutSeconds"], -1);
        for tool in [
            "register",
            "list_sessions",
            "send_message",
            "revoke_message",
            "wait_for_message",
        ] {
            assert_eq!(stdio_server["tools"][tool]["eager"], true);
        }
        assert_eq!(
            stdio_server["tools"]["wait_for_message"]["background"],
            "always"
        );

        // Explicit --direct-http escape hatch preserves hints and emits Streamable HTTP URL.
        let http_files = plan_setup(
            &SetupPlanInput {
                clients: &[
                    SetupClient::Harness(Harness::Antigravity),
                    SetupClient::Harness(Harness::ClaudeCode),
                    SetupClient::Harness(Harness::Codex),
                ],
                install_service: false,
                home_dir: home,
                xdg_config_home: None,
                bin_path: bin,
                broker_url: "http://127.0.0.1:8444/custom-mcp",
                transport: McpTransportMode::DirectHttp,
            },
            None,
            None,
        );
        let agy_http = http_files
            .iter()
            .find(|f| f.path.ends_with("mcp_config.json"))
            .unwrap();
        let parsed_http: Value = serde_json::from_str(&agy_http.contents).unwrap();
        let http_server = &parsed_http["mcpServers"]["broker"];
        assert_eq!(http_server["url"], "http://127.0.0.1:8444/custom-mcp");
        assert!(http_server.get("command").is_none());
        assert!(http_server.get("args").is_none());
        assert_eq!(http_server["timeoutSeconds"], -1);
        assert_eq!(
            http_server["tools"]["wait_for_message"]["background"],
            "always"
        );

        for file in http_files.iter().filter(|f| f.path.ends_with(".mcp.json")) {
            let parsed: Value = serde_json::from_str(&file.contents).unwrap();
            let entry = &parsed["mcpServers"]["agentelegraph"];
            assert_eq!(entry["type"], "http");
            assert_eq!(entry["url"], "http://127.0.0.1:8444/custom-mcp");
            assert!(entry.get("command").is_none());
            assert!(entry.get("args").is_none());
        }
    }

    #[test]
    fn proxy_args_omit_default_endpoint_flags_and_forward_custom_host_port_path() {
        assert_eq!(
            proxy_args_for_broker_url("http://127.0.0.1:7337/mcp"),
            vec!["mcp-proxy"]
        );
        assert_eq!(
            proxy_args_for_broker_url("http://127.0.0.1:8444/mcp"),
            vec!["mcp-proxy", "--port", "8444"]
        );
        assert_eq!(
            proxy_args_for_broker_url("http://127.0.0.1:7337/custom"),
            vec!["mcp-proxy", "--mcp-path", "/custom"]
        );
        assert_eq!(
            proxy_args_for_broker_url("http://[::1]:8444/alt"),
            vec![
                "mcp-proxy",
                "--host",
                "::1",
                "--port",
                "8444",
                "--mcp-path",
                "/alt"
            ]
        );
    }

    #[test]
    fn hooks_json_quotes_and_escapes_special_bin_paths() {
        let home = Path::new("/virtual/home");
        let bin = Path::new(r#"/opt/my "dir"/bin/agentelegraph"#);
        let files = plan_setup(
            &SetupPlanInput {
                clients: &[
                    SetupClient::Harness(Harness::ClaudeCode),
                    SetupClient::Harness(Harness::Antigravity),
                ],
                install_service: false,
                home_dir: home,
                xdg_config_home: None,
                bin_path: bin,
                broker_url: "http://127.0.0.1:7337/mcp",
                transport: McpTransportMode::StdioProxy,
            },
            None,
            None,
        );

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
            &SetupPlanInput {
                clients: &[SetupClient::Harness(Harness::OpenCode)],
                install_service: false,
                home_dir: home.path(),
                xdg_config_home: None,
                bin_path: Path::new("/usr/local/bin/agentelegraph"),
                broker_url: "http://127.0.0.1:7337/mcp",
                transport: McpTransportMode::StdioProxy,
            },
            None,
            None,
        );
        let err = apply_plan(&files, false).unwrap_err();
        assert!(matches!(err, SetupError::NixManagedPath { .. }));
    }

    #[test]
    fn opencode_setup_creates_and_merges_mcp_config_purely_without_filesystem_io() {
        let home = Path::new("/nonexistent/virtual/home");
        let bin = Path::new("/usr/local/bin/agentelegraph");

        // Fresh install creates ~/.config/opencode/opencode.json with remote MCP entry.
        let fresh_files = plan_setup(
            &SetupPlanInput {
                clients: &[SetupClient::Harness(Harness::OpenCode)],
                install_service: false,
                home_dir: home,
                xdg_config_home: None,
                bin_path: bin,
                broker_url: "http://127.0.0.1:8444/custom-mcp",
                transport: McpTransportMode::StdioProxy,
            },
            None,
            None,
        );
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
        let existing_json = r#"{
  "model": "anthropic/claude-sonnet-4",
  "mcp": {
    "other": { "type": "local", "command": ["other-mcp"] }
  }
}"#;
        let merged_files = plan_setup(
            &SetupPlanInput {
                clients: &[SetupClient::Harness(Harness::OpenCode)],
                install_service: false,
                home_dir: home,
                xdg_config_home: None,
                bin_path: bin,
                broker_url: "http://127.0.0.1:7337/mcp",
                transport: McpTransportMode::StdioProxy,
            },
            Some(existing_json),
            None,
        );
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

        // Invalid JSON or non-object `mcp` in existing opencode.json is not clobbered.
        for bad_json in [
            "{ // jsonc comment not valid json",
            r#"{"mcp": "not-an-object"}"#,
        ] {
            let skipped_files = plan_setup(
                &SetupPlanInput {
                    clients: &[SetupClient::Harness(Harness::OpenCode)],
                    install_service: false,
                    home_dir: home,
                    xdg_config_home: None,
                    bin_path: bin,
                    broker_url: "http://127.0.0.1:7337/mcp",
                    transport: McpTransportMode::StdioProxy,
                },
                Some(bad_json),
                None,
            );
            assert!(
                !skipped_files
                    .iter()
                    .any(|f| f.path.ends_with("opencode.json")),
                "expected opencode.json to be skipped for {bad_json:?}"
            );
        }
    }

    #[test]
    fn opencode_setup_propagates_non_not_found_read_errors() {
        let home = tempdir().unwrap();
        let bin = Path::new("/usr/local/bin/agentelegraph");
        let config_path = opencode_config_path(home.path());
        std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();

        // Invalid UTF-8 bytes must return SetupError::ReadIo instead of clobbering the file.
        std::fs::write(&config_path, [0xff_u8, 0xfe, 0xfd]).unwrap();
        let err = plan_setup_from_disk(&SetupPlanInput {
            clients: &[SetupClient::Harness(Harness::OpenCode)],
            install_service: false,
            home_dir: home.path(),
            xdg_config_home: None,
            bin_path: bin,
            broker_url: "http://127.0.0.1:7337/mcp",
            transport: McpTransportMode::StdioProxy,
        })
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
        let dir_err = plan_setup_from_disk(&SetupPlanInput {
            clients: &[SetupClient::Harness(Harness::OpenCode)],
            install_service: false,
            home_dir: home.path(),
            xdg_config_home: None,
            bin_path: bin,
            broker_url: "http://127.0.0.1:7337/mcp",
            transport: McpTransportMode::StdioProxy,
        })
        .unwrap_err();
        assert!(matches!(dir_err, SetupError::ReadIo { .. }));
    }

    #[test]
    fn claude_desktop_config_dir_resolves_macos_and_xdg_paths() {
        let home = Path::new("/users/alice");
        assert_eq!(
            claude_desktop_config_dir_for_os(home, None, true),
            PathBuf::from("/users/alice/Library/Application Support/Claude")
        );
        assert_eq!(
            claude_desktop_config_dir_for_os(home, Some(Path::new("/xdg/cfg")), true),
            PathBuf::from("/users/alice/Library/Application Support/Claude")
        );
        assert_eq!(
            claude_desktop_config_dir_for_os(home, Some(Path::new("/xdg/cfg")), false),
            PathBuf::from("/xdg/cfg/Claude")
        );
        assert_eq!(
            claude_desktop_config_dir_for_os(home, None, false),
            PathBuf::from("/users/alice/.config/Claude")
        );
        assert_eq!(
            claude_desktop_config_dir_for_os(home, Some(Path::new("")), false),
            PathBuf::from("/users/alice/.config/Claude")
        );
    }

    #[test]
    fn claude_desktop_setup_creates_merges_and_always_uses_mcp_proxy() {
        let home = tempdir().unwrap();
        let bin = Path::new("/opt/local/bin/agentelegraph");

        // Fresh install writes claude_desktop_config.json with mcp-proxy command/args,
        // even when DirectHttp is requested because Claude Desktop only supports stdio MCP.
        let fresh_files = plan_setup(
            &SetupPlanInput {
                clients: &[SetupClient::ClaudeDesktop],
                install_service: false,
                home_dir: home.path(),
                xdg_config_home: None,
                bin_path: bin,
                broker_url: "http://127.0.0.1:8444/custom-mcp",
                transport: McpTransportMode::DirectHttp,
            },
            None,
            None,
        );
        assert_eq!(fresh_files.len(), 1);
        let config_file = &fresh_files[0];
        assert_eq!(
            config_file.path,
            claude_desktop_config_path(home.path(), None)
        );
        let parsed: Value = serde_json::from_str(&config_file.contents).unwrap();
        assert_eq!(
            parsed["mcpServers"]["agentelegraph_broker"]["command"],
            "/opt/local/bin/agentelegraph"
        );
        assert_eq!(
            parsed["mcpServers"]["agentelegraph_broker"]["args"],
            serde_json::json!(["mcp-proxy", "--port", "8444", "--mcp-path", "/custom-mcp"])
        );
        assert!(
            parsed["mcpServers"]["agentelegraph_broker"]
                .get("url")
                .is_none()
        );

        // Dry run does not write the file.
        apply_plan(&fresh_files, true).unwrap();
        assert!(!config_file.path.exists());

        // Existing claude_desktop_config.json preserves top-level keys and sibling mcpServers.
        let existing_desktop = r#"{
  "globalShortcut": "Alt+Space",
  "mcpServers": {
    "filesystem": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-filesystem"]
    }
  }
}"#;
        let merged_files = plan_setup(
            &SetupPlanInput {
                clients: &[SetupClient::ClaudeDesktop],
                install_service: false,
                home_dir: home.path(),
                xdg_config_home: None,
                bin_path: bin,
                broker_url: "http://127.0.0.1:7337/mcp",
                transport: McpTransportMode::StdioProxy,
            },
            None,
            Some(existing_desktop),
        );
        let merged = &merged_files[0];
        let merged_json: Value = serde_json::from_str(&merged.contents).unwrap();
        assert_eq!(merged_json["globalShortcut"], "Alt+Space");
        assert_eq!(merged_json["mcpServers"]["filesystem"]["command"], "npx");
        assert_eq!(
            merged_json["mcpServers"]["agentelegraph_broker"]["command"],
            "/opt/local/bin/agentelegraph"
        );
        assert_eq!(
            merged_json["mcpServers"]["agentelegraph_broker"]["args"],
            serde_json::json!(["mcp-proxy"])
        );

        // Invalid JSON or non-object mcpServers is not clobbered.
        let skipped = plan_setup(
            &SetupPlanInput {
                clients: &[SetupClient::ClaudeDesktop],
                install_service: false,
                home_dir: home.path(),
                xdg_config_home: None,
                bin_path: bin,
                broker_url: "http://127.0.0.1:7337/mcp",
                transport: McpTransportMode::StdioProxy,
            },
            None,
            Some("{ invalid json"),
        );
        assert!(skipped.is_empty());

        let skipped_non_obj = plan_setup(
            &SetupPlanInput {
                clients: &[SetupClient::ClaudeDesktop],
                install_service: false,
                home_dir: home.path(),
                xdg_config_home: None,
                bin_path: bin,
                broker_url: "http://127.0.0.1:7337/mcp",
                transport: McpTransportMode::StdioProxy,
            },
            None,
            Some(r#"{"mcpServers": "not-an-object"}"#),
        );
        assert!(skipped_non_obj.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn claude_desktop_setup_refuses_nix_store_symlink_and_propagates_read_errors() {
        let home = tempdir().unwrap();
        let bin = Path::new("/usr/local/bin/agentelegraph");
        let config_path = claude_desktop_config_path(home.path(), None);
        std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();

        // Invalid UTF-8 bytes propagate SetupError::ReadIo.
        std::fs::write(&config_path, [0xff_u8, 0xfe, 0xfd]).unwrap();
        let read_err = plan_setup_from_disk(&SetupPlanInput {
            clients: &[SetupClient::ClaudeDesktop],
            install_service: false,
            home_dir: home.path(),
            xdg_config_home: None,
            bin_path: bin,
            broker_url: "http://127.0.0.1:7337/mcp",
            transport: McpTransportMode::StdioProxy,
        })
        .unwrap_err();
        assert!(matches!(read_err, SetupError::ReadIo { .. }));

        // A /nix/store symlink is refused by apply_plan.
        std::fs::remove_file(&config_path).unwrap();
        let nix_dummy = home.path().join("nix_target.json");
        std::fs::write(&nix_dummy, "{}").unwrap();
        std::os::unix::fs::symlink(
            "/nix/store/fake-hash-claude-desktop/claude_desktop_config.json",
            &config_path,
        )
        .unwrap();
        let planned = vec![PlannedFile {
            path: config_path,
            contents: "{}\n".to_owned(),
        }];
        let err = apply_plan(&planned, false).unwrap_err();
        assert!(matches!(err, SetupError::NixManagedPath { .. }));
    }

    #[test]
    fn detect_installed_clients_auto_includes_claude_desktop_only_when_config_dir_exists() {
        let home = tempdir().unwrap();

        // Without the Claude Desktop config directory, ClaudeDesktop is not detected.
        let before = detect_installed_clients(None, home.path(), None);
        assert!(!before.contains(&SetupClient::ClaudeDesktop));

        // Creating the Claude Desktop config directory causes auto-detection to include it.
        std::fs::create_dir_all(claude_desktop_config_dir(home.path(), None)).unwrap();
        let after = detect_installed_clients(None, home.path(), None);
        assert_eq!(after, vec![SetupClient::ClaudeDesktop]);
    }
}
