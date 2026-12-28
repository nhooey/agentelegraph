//! Non-Nix installer (`agentelegraph setup`) embedding plugin, skill, and launchd assets.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::core::{Harness, HarnessAdapter, HarnessSetupKind, McpConfigSchema, SHARED_SKILL_MD};

const LAUNCHD_PLIST_IN: &str = include_str!("../../nix/modules/launchd-agent.plist.in");

const DEFAULT_BROKER_HOST: &str = "127.0.0.1";
const DEFAULT_BROKER_PORT: u16 = 7337;
const DEFAULT_BROKER_MCP_PATH: &str = "/mcp";

/// Client targets supported by `agentelegraph setup`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SetupClient {
    /// Interactive CLI coding harness (`agy`, `claude`, `codex`, `grok`, `opencode`).
    Harness(Harness),
    /// xAI Agents Window desktop app (`~/.cursor/mcp.json`, shared with Cursor).
    AgentsWindow,
    /// Anthropic Claude Desktop app (`claude_desktop_config.json`).
    ClaudeDesktop,
}

impl From<Harness> for SetupClient {
    fn from(value: Harness) -> Self {
        Self::Harness(value)
    }
}

/// Transport capabilities supported by a desktop `mcpServers` JSON client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopTransportPolicy {
    /// Client only supports local stdio MCP servers (`command` + `args`), ignoring `--direct-http`.
    StdioOnly,
    /// Client supports both local stdio (`command` + `args`) and Streamable HTTP (`type: "http"` + `url`).
    StdioOrDirectHttp,
}

impl DesktopTransportPolicy {
    /// Resolves the effective transport written to disk given the user's requested mode.
    #[must_use]
    pub const fn resolve_transport(self, requested: McpTransportMode) -> McpTransportMode {
        match self {
            Self::StdioOnly => McpTransportMode::StdioProxy,
            Self::StdioOrDirectHttp => requested,
        }
    }
}

/// Declarative specification for a desktop client configured via an `mcpServers` JSON file.
#[derive(Debug, Clone, Copy)]
pub struct DesktopJsonClientSpec {
    pub client: SetupClient,
    pub cli_name: &'static str,
    pub display_name: &'static str,
    pub resolve_config_dir: fn(&Path, Option<&Path>) -> PathBuf,
    pub config_file_name: &'static str,
    pub server_key: &'static str,
    pub transport_policy: DesktopTransportPolicy,
}

impl DesktopJsonClientSpec {
    /// Returns the resolved configuration directory for this client.
    #[must_use]
    pub fn config_dir(&self, home_dir: &Path, xdg_config_home: Option<&Path>) -> PathBuf {
        (self.resolve_config_dir)(home_dir, xdg_config_home)
    }

    /// Returns the resolved JSON configuration file path for this client.
    #[must_use]
    pub fn config_path(&self, home_dir: &Path, xdg_config_home: Option<&Path>) -> PathBuf {
        self.config_dir(home_dir, xdg_config_home)
            .join(self.config_file_name)
    }
}

const AGENTS_WINDOW_SPEC: DesktopJsonClientSpec = DesktopJsonClientSpec {
    client: SetupClient::AgentsWindow,
    cli_name: "agents-window",
    display_name: "Agents Window",
    resolve_config_dir: agents_window_config_dir,
    config_file_name: "mcp.json",
    server_key: "agentelegraph_broker",
    transport_policy: DesktopTransportPolicy::StdioOrDirectHttp,
};

const CLAUDE_DESKTOP_SPEC: DesktopJsonClientSpec = DesktopJsonClientSpec {
    client: SetupClient::ClaudeDesktop,
    cli_name: "claude-desktop",
    display_name: "Claude Desktop",
    resolve_config_dir: claude_desktop_config_dir,
    config_file_name: "claude_desktop_config.json",
    server_key: "agentelegraph_broker",
    transport_policy: DesktopTransportPolicy::StdioOnly,
};

/// All supported desktop `mcpServers` JSON clients in canonical order.
pub const DESKTOP_JSON_CLIENTS: &[DesktopJsonClientSpec] =
    &[AGENTS_WINDOW_SPEC, CLAUDE_DESKTOP_SPEC];

#[derive(Debug, Clone, Copy)]
enum ResolvedSetupClient {
    Harness(Harness),
    DesktopJson(&'static DesktopJsonClientSpec),
}

impl SetupClient {
    const fn resolve(self) -> ResolvedSetupClient {
        match self {
            Self::Harness(harness) => ResolvedSetupClient::Harness(harness),
            Self::AgentsWindow => ResolvedSetupClient::DesktopJson(&AGENTS_WINDOW_SPEC),
            Self::ClaudeDesktop => ResolvedSetupClient::DesktopJson(&CLAUDE_DESKTOP_SPEC),
        }
    }

    /// Canonical `--clients` CLI flag value for this setup target (e.g. `"agy"`, `"claude-desktop"`).
    #[must_use]
    pub const fn cli_name(self) -> &'static str {
        match self.resolve() {
            ResolvedSetupClient::Harness(harness) => harness.binary_name(),
            ResolvedSetupClient::DesktopJson(spec) => spec.cli_name,
        }
    }

    /// Returns the desktop JSON client specification when this target is a desktop JSON client.
    #[must_use]
    pub const fn desktop_json_spec(self) -> Option<&'static DesktopJsonClientSpec> {
        match self.resolve() {
            ResolvedSetupClient::Harness(_) => None,
            ResolvedSetupClient::DesktopJson(spec) => Some(spec),
        }
    }

    /// Returns the existing JSON config file path merged for this client, if any.
    #[must_use]
    pub fn merge_target_path(
        self,
        home_dir: &Path,
        xdg_config_home: Option<&Path>,
    ) -> Option<PathBuf> {
        match self.resolve() {
            ResolvedSetupClient::Harness(harness) => match harness.adapter().setup_kind() {
                HarnessSetupKind::PluginBundle { .. } => None,
                HarnessSetupKind::OpenCodeConfig {
                    config_dir_rel: _,
                    config_file_name,
                    plugin_script_rel: _,
                } => Some(opencode_config_dir(home_dir, xdg_config_home).join(config_file_name)),
            },
            ResolvedSetupClient::DesktopJson(spec) => {
                Some(spec.config_path(home_dir, xdg_config_home))
            }
        }
    }
}

/// Returns all supported setup clients (CLI harnesses followed by desktop JSON clients).
#[must_use]
pub fn all_setup_clients() -> Vec<SetupClient> {
    Harness::ALL
        .into_iter()
        .map(SetupClient::Harness)
        .chain(DESKTOP_JSON_CLIENTS.iter().map(|spec| spec.client))
        .collect()
}

/// Returns the sorted `--clients` CLI labels for all supported setup clients.
#[must_use]
pub fn supported_client_cli_names() -> Vec<&'static str> {
    all_setup_clients()
        .into_iter()
        .map(SetupClient::cli_name)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Returns warning notices for selected clients that ignore `--direct-http` because they only
/// support stdio MCP servers.
#[must_use]
pub fn direct_http_fallback_notices(
    clients: &[SetupClient],
    transport: McpTransportMode,
) -> Vec<String> {
    if transport != McpTransportMode::DirectHttp {
        return Vec::new();
    }
    let mut seen = BTreeSet::new();
    clients
        .iter()
        .filter_map(|client| client.desktop_json_spec())
        .filter(|spec| spec.transport_policy == DesktopTransportPolicy::StdioOnly)
        .filter(|spec| seen.insert(spec.cli_name))
        .map(|spec| {
            format!(
                "warning: {} only supports stdio MCP servers; writing `agentelegraph mcp-proxy` instead of --direct-http for {}",
                spec.display_name, spec.cli_name
            )
        })
        .collect()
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
    #[error("failed to merge existing JSON config {path}: {reason}")]
    InvalidExistingConfig { path: String, reason: String },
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
    pub config_path: Option<&'a Path>,
    pub transport: McpTransportMode,
}

/// Purely computes the deterministic list of files `agentelegraph setup` will write
/// with zero filesystem I/O.
///
/// Callers pass any existing JSON config file contents keyed by their target path via
/// `existing_files` (or use [`plan_setup_from_disk`] as the thin filesystem shell).
pub fn plan_setup(
    input: &SetupPlanInput<'_>,
    existing_files: &BTreeMap<PathBuf, String>,
) -> Result<Vec<PlannedFile>, SetupError> {
    let bin_str = input.bin_path.display().to_string();
    let mut files = Vec::new();

    for &client in input.clients {
        match client.resolve() {
            ResolvedSetupClient::Harness(harness) => {
                plan_harness_setup(
                    harness.adapter(),
                    input,
                    &bin_str,
                    existing_files,
                    &mut files,
                )?;
            }
            ResolvedSetupClient::DesktopJson(spec) => {
                files.push(plan_desktop_json_setup(
                    spec,
                    input,
                    &bin_str,
                    existing_files,
                )?);
            }
        }
    }

    if input.install_service {
        let log_dir = input.home_dir.join("Library").join("Logs");
        let extra_args = serve_extra_args(input.broker_url, input.config_path);
        let plist =
            render_launchd_plist_with_args(&bin_str, &log_dir.display().to_string(), &extra_args);
        files.push(PlannedFile {
            path: launchd_plist_path(input.home_dir),
            contents: plist,
        });
    }

    Ok(files)
}

fn plan_desktop_json_setup(
    spec: &DesktopJsonClientSpec,
    input: &SetupPlanInput<'_>,
    bin_str: &str,
    existing_files: &BTreeMap<PathBuf, String>,
) -> Result<PlannedFile, SetupError> {
    let config_path = spec.config_path(input.home_dir, input.xdg_config_home);
    let existing = existing_files.get(&config_path).map(String::as_str);
    let effective_transport = spec.transport_policy.resolve_transport(input.transport);
    let contents = merge_mcp_servers_json(
        &config_path,
        existing,
        spec.server_key,
        bin_str,
        input.broker_url,
        effective_transport,
    )?;
    Ok(PlannedFile {
        path: config_path,
        contents,
    })
}

fn join_segments(base: &Path, segments: &[&str]) -> PathBuf {
    segments
        .iter()
        .fold(base.to_path_buf(), |acc, seg| acc.join(seg))
}

fn plan_harness_setup(
    adapter: &dyn HarnessAdapter,
    input: &SetupPlanInput<'_>,
    bin_str: &str,
    existing_files: &BTreeMap<PathBuf, String>,
    files: &mut Vec<PlannedFile>,
) -> Result<(), SetupError> {
    let assets = adapter.plugin_assets();
    match adapter.setup_kind() {
        HarnessSetupKind::PluginBundle {
            root_rel,
            manifest_rel,
            mcp_rel,
            mcp_schema,
            hooks_rel,
            sidecar_rel,
        } => {
            let root = join_segments(input.home_dir, root_rel);
            if let Some(manifest) = assets.plugin_manifest {
                files.push(PlannedFile {
                    path: join_segments(&root, manifest_rel),
                    contents: manifest.contents.to_owned(),
                });
            }
            if let Some(mcp) = assets.mcp_config {
                files.push(PlannedFile {
                    path: join_segments(&root, mcp_rel),
                    contents: render_mcp_config(
                        mcp.contents,
                        bin_str,
                        input.broker_url,
                        input.transport,
                        mcp_schema,
                    ),
                });
            }
            if let (Some(rel), Some(hooks)) = (hooks_rel, assets.hooks_config) {
                files.push(PlannedFile {
                    path: join_segments(&root, rel),
                    contents: render_hooks_config(hooks.contents, bin_str),
                });
            }
            if let (Some(rel), Some(sidecar)) = (sidecar_rel, assets.sidecar_config) {
                files.push(PlannedFile {
                    path: join_segments(&root, rel),
                    contents: render_sidecar_config(sidecar.contents, bin_str),
                });
            }
            files.push(PlannedFile {
                path: root.join("skills").join("agentelegraph").join("SKILL.md"),
                contents: SHARED_SKILL_MD.contents.to_owned(),
            });
        }
        HarnessSetupKind::OpenCodeConfig {
            config_dir_rel: _,
            config_file_name,
            plugin_script_rel,
        } => {
            let config_dir = opencode_config_dir(input.home_dir, input.xdg_config_home);
            let config_path = config_dir.join(config_file_name);
            let existing = existing_files.get(&config_path).map(String::as_str);
            let contents = merge_opencode_mcp_config(
                &config_path,
                existing,
                bin_str,
                input.broker_url,
                input.transport,
            )?;
            files.push(PlannedFile {
                path: config_path,
                contents,
            });
            if let Some(script) = assets.plugin_script {
                files.push(PlannedFile {
                    path: join_segments(&config_dir, plugin_script_rel),
                    contents: script.contents.to_owned(),
                });
            }
            files.push(PlannedFile {
                path: config_dir
                    .join("skills")
                    .join("agentelegraph")
                    .join("SKILL.md"),
                contents: SHARED_SKILL_MD.contents.to_owned(),
            });
        }
    }
    Ok(())
}

/// Thin filesystem shell around [`plan_setup`]: reads existing JSON configuration files for
/// selected clients that have merge targets, then delegates purely to [`plan_setup`].
pub fn plan_setup_from_disk(input: &SetupPlanInput<'_>) -> Result<Vec<PlannedFile>, SetupError> {
    let merge_paths: BTreeSet<PathBuf> = input
        .clients
        .iter()
        .filter_map(|client| client.merge_target_path(input.home_dir, input.xdg_config_home))
        .collect();
    let existing_files: BTreeMap<PathBuf, String> = merge_paths
        .into_iter()
        .filter_map(|path| match read_optional_config(&path) {
            Ok(Some(raw)) => Some(Ok((path, raw))),
            Ok(None) => None,
            Err(err) => Some(Err(err)),
        })
        .collect::<Result<_, _>>()?;
    plan_setup(input, &existing_files)
}

/// Returns the OpenCode configuration directory, honoring `xdg_config_home` when set.
#[must_use]
pub fn opencode_config_dir(home_dir: &Path, xdg_config_home: Option<&Path>) -> PathBuf {
    let base = xdg_config_home
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(|| home_dir.join(".config"), Path::to_path_buf);
    base.join("opencode")
}

/// Returns the OpenCode configuration file path, honoring `xdg_config_home` when set.
#[must_use]
pub fn opencode_config_path(home_dir: &Path, xdg_config_home: Option<&Path>) -> PathBuf {
    opencode_config_dir(home_dir, xdg_config_home).join("opencode.json")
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

/// Returns the Agents Window (Cursor-compatible) configuration directory (`~/.cursor`).
#[must_use]
pub fn agents_window_config_dir(home_dir: &Path, _xdg_config_home: Option<&Path>) -> PathBuf {
    home_dir.join(".cursor")
}

/// Returns the Agents Window (Cursor-compatible) `mcp.json` path (`~/.cursor/mcp.json`).
#[must_use]
pub fn agents_window_config_path(home_dir: &Path, xdg_config_home: Option<&Path>) -> PathBuf {
    AGENTS_WINDOW_SPEC.config_path(home_dir, xdg_config_home)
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
    CLAUDE_DESKTOP_SPEC.config_path(home_dir, xdg_config_home)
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

fn parse_existing_json_object(
    config_path: &Path,
    raw: &str,
) -> Result<serde_json::Map<String, Value>, SetupError> {
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err(SetupError::InvalidExistingConfig {
            path: config_path.display().to_string(),
            reason: "expected a top-level JSON object".to_owned(),
        }),
        Err(err) => Err(SetupError::InvalidExistingConfig {
            path: config_path.display().to_string(),
            reason: format!(
                "invalid JSON (JSONC comments or trailing commas are not supported): {err}"
            ),
        }),
    }
}

fn merge_json_object_section(
    config_path: &Path,
    mut root: serde_json::Map<String, Value>,
    section_key: &str,
    entry_key: &str,
    entry_value: Value,
) -> Result<String, SetupError> {
    let section_entry = root
        .entry(section_key)
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    let Some(section_obj) = section_entry.as_object_mut() else {
        return Err(SetupError::InvalidExistingConfig {
            path: config_path.display().to_string(),
            reason: format!("expected `{section_key}` to be a JSON object"),
        });
    };
    section_obj.insert(entry_key.to_owned(), entry_value);

    serde_json::to_string_pretty(&Value::Object(root))
        .map(|s| format!("{s}\n"))
        .map_err(|err| SetupError::InvalidExistingConfig {
            path: config_path.display().to_string(),
            reason: format!("failed to serialize JSON: {err}"),
        })
}

fn merge_opencode_mcp_config(
    config_path: &Path,
    existing: Option<&str>,
    bin_path: &str,
    broker_url: &str,
    transport: McpTransportMode,
) -> Result<String, SetupError> {
    let root = match existing {
        Some(raw) => parse_existing_json_object(config_path, raw)?,
        None => {
            let mut map = serde_json::Map::new();
            map.insert(
                "$schema".to_owned(),
                Value::String("https://opencode.ai/config.json".to_owned()),
            );
            map
        }
    };
    let server_entry = match transport {
        McpTransportMode::StdioProxy => {
            let command: Vec<String> = std::iter::once(bin_path.to_owned())
                .chain(proxy_args_for_broker_url(broker_url))
                .collect();
            serde_json::json!({
                "type": "local",
                "command": command,
                "enabled": true,
            })
        }
        McpTransportMode::DirectHttp => {
            serde_json::json!({
                "type": "remote",
                "url": broker_url,
                "enabled": true,
            })
        }
    };
    merge_json_object_section(config_path, root, "mcp", "agentelegraph", server_entry)
}

/// Non-destructively merges a single `mcpServers.<server_key>` entry into a JSON config file,
/// preserving unrelated top-level keys and sibling MCP servers.
pub fn merge_mcp_servers_json(
    config_path: &Path,
    existing: Option<&str>,
    server_key: &str,
    bin_path: &str,
    broker_url: &str,
    transport: McpTransportMode,
) -> Result<String, SetupError> {
    let root = match existing {
        Some(raw) => parse_existing_json_object(config_path, raw)?,
        None => serde_json::Map::new(),
    };
    let server_entry = match transport {
        McpTransportMode::StdioProxy => serde_json::json!({
            "command": bin_path,
            "args": proxy_args_for_broker_url(broker_url),
        }),
        McpTransportMode::DirectHttp => serde_json::json!({
            "type": "http",
            "url": broker_url,
        }),
    };
    merge_json_object_section(config_path, root, "mcpServers", server_key, server_entry)
}

/// Builds extra `agentelegraph serve` CLI arguments for custom `--config`, `--host`,
/// `--port`, and `--mcp-path` overrides when generating a `launchd` plist.
#[must_use]
pub fn serve_extra_args(broker_url: &str, config_path: Option<&Path>) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(config) = config_path {
        args.push("--config".to_owned());
        args.push(config.display().to_string());
    }
    if let Some((host, port, mcp_path)) = parse_broker_url(broker_url) {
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
    }
    args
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
/// `agentelegraph mcp-proxy` transport or the `--direct-http` escape hatch,
/// following the harness's [`McpConfigSchema`] dialect.
pub fn render_mcp_config(
    template: &str,
    bin_path: &str,
    broker_url: &str,
    transport: McpTransportMode,
    schema: McpConfigSchema,
) -> String {
    let Ok(mut value) = serde_json::from_str::<Value>(template) else {
        return template.to_owned();
    };
    if let Some(servers) = value.get_mut("mcpServers").and_then(Value::as_object_mut) {
        for key in ["broker", "agentelegraph"] {
            if let Some(entry) = servers.get_mut(key).and_then(Value::as_object_mut) {
                match (schema, transport) {
                    (
                        McpConfigSchema::LegacyClaude | McpConfigSchema::Antigravity,
                        McpTransportMode::StdioProxy,
                    ) => {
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
                    (McpConfigSchema::LegacyClaude, McpTransportMode::DirectHttp) => {
                        entry.remove("command");
                        entry.remove("args");
                        entry.insert("type".to_owned(), Value::String("http".to_owned()));
                        entry.insert("url".to_owned(), Value::String(broker_url.to_owned()));
                    }
                    (McpConfigSchema::Antigravity, McpTransportMode::DirectHttp) => {
                        entry.remove("command");
                        entry.remove("args");
                        entry.remove("type");
                        entry.insert("url".to_owned(), Value::String(broker_url.to_owned()));
                    }
                    (McpConfigSchema::AgentPluginsV1, McpTransportMode::StdioProxy) => {
                        entry.remove("url");
                        entry.insert("type".to_owned(), Value::String("stdio".to_owned()));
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
                    (McpConfigSchema::AgentPluginsV1, McpTransportMode::DirectHttp) => {
                        entry.remove("command");
                        entry.remove("args");
                        entry.insert(
                            "type".to_owned(),
                            Value::String("streamable-http".to_owned()),
                        );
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

fn render_sidecar_config(template: &str, bin_path: &str) -> String {
    let Ok(mut value) = serde_json::from_str::<Value>(template) else {
        return template.to_owned();
    };
    if let Some(map) = value.as_object_mut()
        && let Some(Value::String(cmd)) = map.get_mut("command")
        && cmd == "agentelegraph"
    {
        *cmd = bin_path.to_owned();
    }
    serde_json::to_string_pretty(&value)
        .map(|s| format!("{s}\n"))
        .unwrap_or_else(|_| template.to_owned())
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
    render_launchd_plist_with_args(bin_path, log_dir, &[])
}

/// Renders the standalone `launchd` plist template with concrete binary, log paths, and
/// optional extra `agentelegraph serve` arguments.
pub fn render_launchd_plist_with_args(
    bin_path: &str,
    log_dir: &str,
    extra_args: &[String],
) -> String {
    let base = LAUNCHD_PLIST_IN
        .replace("@AGENTELEGRAPH_BIN@", &xml_escape(bin_path))
        .replace("@LOG_DIR@", &xml_escape(log_dir));
    if extra_args.is_empty() {
        return base;
    }
    let extra_xml: String = extra_args
        .iter()
        .map(|arg| format!("\n        <string>{}</string>", xml_escape(arg)))
        .collect();
    base.replacen(
        "        <string>serve</string>",
        &format!("        <string>serve</string>{extra_xml}"),
        1,
    )
}

/// Checks every target and its ancestor directories for `/nix/store` symlinks and writes
/// planned files unless `dry_run` is true.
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
        crate::util::fs::write_atomic(&file.path, file.contents.as_bytes()).map_err(|err| {
            SetupError::Io {
                path: file.path.display().to_string(),
                message: err.to_string(),
            }
        })?;
    }
    Ok(())
}

fn check_not_nix_managed(path: &Path) -> Result<(), SetupError> {
    for ancestor in path.ancestors() {
        if let Ok(meta) = std::fs::symlink_metadata(ancestor)
            && meta.file_type().is_symlink()
            && let Ok(target) = std::fs::read_link(ancestor)
            && (target.starts_with("/nix/store")
                || std::fs::canonicalize(ancestor)
                    .is_ok_and(|resolved| resolved.starts_with("/nix/store")))
        {
            return Err(SetupError::NixManagedPath {
                path: ancestor.display().to_string(),
                target: target.display().to_string(),
            });
        }
    }
    Ok(())
}

/// Detects which supported CLI harnesses are currently present as executables on `PATH`,
/// plus desktop JSON clients whose configuration directory already exists.
pub fn detect_installed_clients(
    path_env: Option<&std::ffi::OsStr>,
    home_dir: &Path,
    xdg_config_home: Option<&Path>,
) -> Vec<SetupClient> {
    let cli_clients = Harness::ALL
        .into_iter()
        .filter(|client| {
            crate::util::path::find_on_path_in(client.adapter().binary_name(), path_env, home_dir)
                .is_some()
        })
        .map(SetupClient::Harness);

    let desktop_clients = DESKTOP_JSON_CLIENTS
        .iter()
        .filter(|spec| spec.config_dir(home_dir, xdg_config_home).is_dir())
        .map(|spec| spec.client);

    cli_clients.chain(desktop_clients).collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    fn test_plan_input<'a>(
        clients: &'a [SetupClient],
        home_dir: &'a Path,
        bin_path: &'a Path,
    ) -> SetupPlanInput<'a> {
        SetupPlanInput {
            clients,
            install_service: false,
            home_dir,
            xdg_config_home: None,
            bin_path,
            broker_url: "http://127.0.0.1:7337/mcp",
            config_path: None,
            transport: McpTransportMode::StdioProxy,
        }
    }

    #[test]
    fn dry_run_does_not_write_files_and_plist_substitutes_paths_and_custom_flags() {
        let home = tempdir().unwrap();
        let bin = Path::new("/opt/local/bin/agentelegraph");
        let custom_cfg = Path::new("/etc/agentelegraph/custom.yaml");
        let files = plan_setup_from_disk(&SetupPlanInput {
            clients: &[
                SetupClient::Harness(Harness::ClaudeCode),
                SetupClient::Harness(Harness::OpenCode),
            ],
            install_service: true,
            home_dir: home.path(),
            xdg_config_home: None,
            bin_path: bin,
            broker_url: "http://[::1]:8444/custom-mcp",
            config_path: Some(custom_cfg),
            transport: McpTransportMode::StdioProxy,
        })
        .unwrap();

        let plist = files
            .iter()
            .find(|f| f.path.ends_with("io.github.nhooey.agentelegraph.plist"))
            .unwrap();
        assert!(plist.contents.contains("/opt/local/bin/agentelegraph"));
        assert!(!plist.contents.contains("@AGENTELEGRAPH_BIN@"));
        assert!(plist.contents.contains("<string>--config</string>"));
        assert!(
            plist
                .contents
                .contains("<string>/etc/agentelegraph/custom.yaml</string>")
        );
        assert!(plist.contents.contains("<string>--host</string>"));
        assert!(plist.contents.contains("<string>::1</string>"));
        assert!(plist.contents.contains("<string>--port</string>"));
        assert!(plist.contents.contains("<string>8444</string>"));
        assert!(plist.contents.contains("<string>--mcp-path</string>"));
        assert!(plist.contents.contains("<string>/custom-mcp</string>"));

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
            serde_json::json!([
                "mcp-proxy",
                "--host",
                "::1",
                "--port",
                "8444",
                "--mcp-path",
                "/custom-mcp"
            ])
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
    fn agy_setup_installs_sidecar_and_preserves_mcp_options_in_stdio_and_direct_http_modes() {
        let home = Path::new("/virtual/home");
        let bin = Path::new("/opt/local/bin/agentelegraph");
        let empty = BTreeMap::new();

        // Default stdio proxy mode with custom port and path.
        let stdio_files = plan_setup(
            &SetupPlanInput {
                broker_url: "http://127.0.0.1:8444/custom-mcp",
                ..test_plan_input(&[SetupClient::Harness(Harness::Antigravity)], home, bin)
            },
            &empty,
        )
        .unwrap();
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
        for tool in ["register", "query", "send", "revoke", "wait", "ack"] {
            assert_eq!(stdio_server["tools"][tool]["eager"], true);
        }
        assert_eq!(stdio_server["tools"]["wait"]["background"], "always");

        // Antigravity sidecar manifest is installed with concrete binary path.
        let agy_sidecar = stdio_files
            .iter()
            .find(|f| f.path.ends_with("sidecars/agentelegraph-push/sidecar.json"))
            .expect("Antigravity setup must install sidecars/agentelegraph-push/sidecar.json");
        let parsed_sidecar: Value = serde_json::from_str(&agy_sidecar.contents).unwrap();
        assert_eq!(parsed_sidecar["command"], "/opt/local/bin/agentelegraph");
        assert_eq!(
            parsed_sidecar["args"],
            serde_json::json!(["push-bridge", "--harness", "antigravity-app"])
        );

        // Explicit --direct-http escape hatch preserves hints and emits Streamable HTTP URL.
        let http_files = plan_setup(
            &SetupPlanInput {
                clients: &[
                    SetupClient::Harness(Harness::Antigravity),
                    SetupClient::Harness(Harness::ClaudeCode),
                    SetupClient::Harness(Harness::Codex),
                ],
                broker_url: "http://127.0.0.1:8444/custom-mcp",
                transport: McpTransportMode::DirectHttp,
                ..test_plan_input(&[], home, bin)
            },
            &empty,
        )
        .unwrap();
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
        assert_eq!(http_server["tools"]["wait"]["background"], "always");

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
        let expected_prefix = "'/opt/my \"dir\"/bin/agentelegraph' hook ";
        let files = plan_setup(
            &test_plan_input(
                &[
                    SetupClient::Harness(Harness::ClaudeCode),
                    SetupClient::Harness(Harness::Antigravity),
                ],
                home,
                bin,
            ),
            &BTreeMap::new(),
        )
        .unwrap();

        let hook_files: Vec<&PlannedFile> = files
            .iter()
            .filter(|f| f.path.ends_with("hooks.json"))
            .collect();
        assert_eq!(hook_files.len(), 2);

        let agy_file = hook_files
            .iter()
            .find(|f| f.path.to_string_lossy().contains(".gemini"))
            .expect("Antigravity setup must emit hooks.json");
        let agy_parsed: Value = serde_json::from_str(&agy_file.contents)
            .expect("rendered Antigravity hooks.json must remain valid JSON");
        assert!(
            agy_parsed.get("hooks").is_none(),
            "Antigravity hooks.json must use top-level \"agentelegraph\", not \"hooks\""
        );
        assert_eq!(agy_parsed.as_object().unwrap().len(), 1);
        let agy_group = &agy_parsed["agentelegraph"];
        for event in ["SessionStart", "PreInvocation", "PostInvocation", "Stop"] {
            let cmd = agy_group[event][0]["command"].as_str().unwrap();
            assert!(
                cmd.starts_with(expected_prefix),
                "expected Antigravity {event} command to be rewritten, got {cmd:?}"
            );
        }
        assert_eq!(
            agy_group["PreToolUse"][0]["matcher"],
            "(.*(agentelegraph|broker).*[_:/](register|wait|send|revoke|ack|query)$|call_mcp_tool)"
        );
        assert_eq!(
            agy_group["PostToolUse"][0]["matcher"],
            "(.*(agentelegraph|broker).*[_:/](register|wait)$|call_mcp_tool)"
        );
        for event in ["PreToolUse", "PostToolUse"] {
            let cmd = agy_group[event][0]["hooks"][0]["command"].as_str().unwrap();
            assert!(
                cmd.starts_with(expected_prefix),
                "expected Antigravity {event} command to be rewritten, got {cmd:?}"
            );
        }

        let claude_file = hook_files
            .iter()
            .find(|f| f.path.to_string_lossy().contains(".claude"))
            .expect("Claude Code setup must emit hooks.json");
        let claude_parsed: Value = serde_json::from_str(&claude_file.contents)
            .expect("rendered Claude Code hooks.json must remain valid JSON");
        assert!(
            claude_parsed.get("agentelegraph").is_none(),
            "Claude Code hooks.json must use top-level \"hooks\""
        );
        assert_eq!(claude_parsed.as_object().unwrap().len(), 1);
        let claude_group = &claude_parsed["hooks"];
        assert_eq!(
            claude_group["PreToolUse"][0]["matcher"],
            "^mcp__.*agentelegraph.*__(register|wait|send|revoke|ack|query)$"
        );
        assert_eq!(
            claude_group["PostToolUse"][0]["matcher"],
            "^mcp__.*agentelegraph.*__(register|wait)$"
        );
        for event in [
            "SessionStart",
            "UserPromptSubmit",
            "PreToolUse",
            "PostToolUse",
        ] {
            for entry in claude_group[event].as_array().unwrap() {
                for hook in entry["hooks"].as_array().unwrap() {
                    let cmd = hook["command"].as_str().unwrap();
                    assert!(
                        cmd.starts_with(expected_prefix),
                        "expected Claude {event} command to be rewritten, got {cmd:?}"
                    );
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
    fn refuses_to_overwrite_nix_store_symlink_and_symlinked_ancestor_dirs() {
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

        let empty = BTreeMap::new();
        let files = plan_setup(
            &test_plan_input(
                &[SetupClient::Harness(Harness::OpenCode)],
                home.path(),
                Path::new("/usr/local/bin/agentelegraph"),
            ),
            &empty,
        )
        .unwrap();
        let err = apply_plan(&files, false).unwrap_err();
        assert!(matches!(err, SetupError::NixManagedPath { .. }));

        // Symlinked plugin root directory pointing into /nix/store must also be caught
        // via path.ancestors() before create_dir_all / write_atomic hits EROFS.
        let agy_plugin_dir = home
            .path()
            .join(".gemini")
            .join("config")
            .join("plugins")
            .join("agentelegraph");
        std::fs::create_dir_all(agy_plugin_dir.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink("/nix/store/fake-hash-antigravity-plugin", &agy_plugin_dir)
            .unwrap();

        let agy_files = plan_setup(
            &test_plan_input(
                &[SetupClient::Harness(Harness::Antigravity)],
                home.path(),
                Path::new("/usr/local/bin/agentelegraph"),
            ),
            &empty,
        )
        .unwrap();
        let ancestor_err = apply_plan(&agy_files, false).unwrap_err();
        match ancestor_err {
            SetupError::NixManagedPath { path, target } => {
                assert_eq!(path, agy_plugin_dir.display().to_string());
                assert_eq!(target, "/nix/store/fake-hash-antigravity-plugin");
            }
            SetupError::ReadIo { .. }
            | SetupError::InvalidExistingConfig { .. }
            | SetupError::Io { .. } => {
                panic!("expected NixManagedPath for symlinked parent dir, got {ancestor_err:?}");
            }
        }
    }

    #[test]
    fn opencode_setup_honors_xdg_config_home_stdio_proxy_and_surfaces_malformed_json() {
        let home = Path::new("/nonexistent/virtual/home");
        let xdg = Path::new("/virtual/xdg-config");
        let bin = Path::new("/usr/local/bin/agentelegraph");
        let empty = BTreeMap::new();

        // Fresh install honors XDG_CONFIG_HOME and writes local stdio mcp-proxy by default.
        let fresh_files = plan_setup(
            &SetupPlanInput {
                xdg_config_home: Some(xdg),
                broker_url: "http://127.0.0.1:8444/custom-mcp",
                ..test_plan_input(&[SetupClient::Harness(Harness::OpenCode)], home, bin)
            },
            &empty,
        )
        .unwrap();
        let config_file = fresh_files
            .iter()
            .find(|f| f.path.ends_with("opencode.json"))
            .unwrap();
        assert_eq!(config_file.path, xdg.join("opencode").join("opencode.json"));
        assert!(
            fresh_files
                .iter()
                .any(|f| f.path == xdg.join("opencode/plugins/agentelegraph.ts"))
        );
        assert!(
            fresh_files
                .iter()
                .any(|f| f.path == xdg.join("opencode/skills/agentelegraph/SKILL.md"))
        );
        let parsed: Value = serde_json::from_str(&config_file.contents).unwrap();
        assert_eq!(parsed["$schema"], "https://opencode.ai/config.json");
        assert_eq!(parsed["mcp"]["agentelegraph"]["type"], "local");
        assert_eq!(
            parsed["mcp"]["agentelegraph"]["command"],
            serde_json::json!([
                "/usr/local/bin/agentelegraph",
                "mcp-proxy",
                "--port",
                "8444",
                "--mcp-path",
                "/custom-mcp"
            ])
        );
        assert_eq!(parsed["mcp"]["agentelegraph"]["enabled"], true);

        // Explicit DirectHttp writes remote MCP entry.
        let direct_files = plan_setup(
            &SetupPlanInput {
                broker_url: "http://127.0.0.1:8444/custom-mcp",
                transport: McpTransportMode::DirectHttp,
                ..test_plan_input(&[SetupClient::Harness(Harness::OpenCode)], home, bin)
            },
            &empty,
        )
        .unwrap();
        let direct_cfg = direct_files
            .iter()
            .find(|f| f.path.ends_with("opencode.json"))
            .unwrap();
        let parsed_direct: Value = serde_json::from_str(&direct_cfg.contents).unwrap();
        assert_eq!(parsed_direct["mcp"]["agentelegraph"]["type"], "remote");
        assert_eq!(
            parsed_direct["mcp"]["agentelegraph"]["url"],
            "http://127.0.0.1:8444/custom-mcp"
        );
        assert_eq!(parsed_direct["mcp"]["agentelegraph"]["enabled"], true);

        // Existing opencode.json with other settings and MCP servers is merged non-destructively.
        let existing_json = r#"{
  "model": "anthropic/claude-sonnet-4",
  "mcp": {
    "other": { "type": "local", "command": ["other-mcp"] }
  }
}"#;
        let existing_opencode =
            BTreeMap::from([(opencode_config_path(home, None), existing_json.to_owned())]);
        let merged_files = plan_setup(
            &test_plan_input(&[SetupClient::Harness(Harness::OpenCode)], home, bin),
            &existing_opencode,
        )
        .unwrap();
        let merged = merged_files
            .iter()
            .find(|f| f.path.ends_with("opencode.json"))
            .unwrap();
        let merged_json: Value = serde_json::from_str(&merged.contents).unwrap();
        assert_eq!(merged_json["model"], "anthropic/claude-sonnet-4");
        assert_eq!(merged_json["mcp"]["other"]["type"], "local");
        assert_eq!(merged_json["mcp"]["agentelegraph"]["type"], "local");
        assert_eq!(
            merged_json["mcp"]["agentelegraph"]["command"],
            serde_json::json!(["/usr/local/bin/agentelegraph", "mcp-proxy"])
        );

        // Invalid JSON / JSONC or non-object `mcp` returns SetupError::InvalidExistingConfig.
        for bad_json in [
            "{ // jsonc comment not valid json",
            r#"{"mcp": "not-an-object"}"#,
            "[]",
        ] {
            let existing_bad =
                BTreeMap::from([(opencode_config_path(home, None), bad_json.to_owned())]);
            let err = plan_setup(
                &test_plan_input(&[SetupClient::Harness(Harness::OpenCode)], home, bin),
                &existing_bad,
            )
            .unwrap_err();
            assert!(
                matches!(err, SetupError::InvalidExistingConfig { .. }),
                "expected InvalidExistingConfig for {bad_json:?}, got {err:?}"
            );
        }
    }

    #[test]
    fn opencode_setup_propagates_non_not_found_read_errors() {
        let home = tempdir().unwrap();
        let bin = Path::new("/usr/local/bin/agentelegraph");
        let config_path = opencode_config_path(home.path(), None);
        std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();

        // Invalid UTF-8 bytes must return SetupError::ReadIo instead of clobbering the file.
        crate::util::fs::write_atomic(&config_path, &[0xff_u8, 0xfe, 0xfd]).unwrap();
        let err = plan_setup_from_disk(&test_plan_input(
            &[SetupClient::Harness(Harness::OpenCode)],
            home.path(),
            bin,
        ))
        .unwrap_err();
        match &err {
            SetupError::ReadIo { path, source } => {
                assert!(path.ends_with("opencode.json"));
                assert_eq!(source.kind(), std::io::ErrorKind::InvalidData);
            }
            SetupError::NixManagedPath { .. }
            | SetupError::InvalidExistingConfig { .. }
            | SetupError::Io { .. } => {
                panic!("expected SetupError::ReadIo, got {err:?}");
            }
        }
        assert!(std::error::Error::source(&err).is_some());

        // A directory at opencode.json also fails with SetupError::ReadIo instead of NotFound.
        std::fs::remove_file(&config_path).unwrap();
        std::fs::create_dir(&config_path).unwrap();
        let dir_err = plan_setup_from_disk(&test_plan_input(
            &[SetupClient::Harness(Harness::OpenCode)],
            home.path(),
            bin,
        ))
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
    fn claude_desktop_setup_creates_merges_and_surfaces_malformed_json() {
        let home = tempdir().unwrap();
        let bin = Path::new("/opt/local/bin/agentelegraph");
        let empty = BTreeMap::new();
        let desktop_config_path = claude_desktop_config_path(home.path(), None);

        // Fresh install writes claude_desktop_config.json with mcp-proxy command/args,
        // even when DirectHttp is requested because Claude Desktop only supports stdio MCP.
        let fresh_files = plan_setup(
            &SetupPlanInput {
                broker_url: "http://127.0.0.1:8444/custom-mcp",
                transport: McpTransportMode::DirectHttp,
                ..test_plan_input(&[SetupClient::ClaudeDesktop], home.path(), bin)
            },
            &empty,
        )
        .unwrap();
        assert_eq!(fresh_files.len(), 1);
        let config_file = &fresh_files[0];
        assert_eq!(config_file.path, desktop_config_path);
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
        let existing_map =
            BTreeMap::from([(desktop_config_path.clone(), existing_desktop.to_owned())]);
        let merged_files = plan_setup(
            &test_plan_input(&[SetupClient::ClaudeDesktop], home.path(), bin),
            &existing_map,
        )
        .unwrap();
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

        // Invalid JSON or non-object mcpServers returns SetupError::InvalidExistingConfig.
        for bad_json in ["{ invalid json", r#"{"mcpServers": "not-an-object"}"#, "[]"] {
            let existing_bad = BTreeMap::from([(desktop_config_path.clone(), bad_json.to_owned())]);
            let err = plan_setup(
                &test_plan_input(&[SetupClient::ClaudeDesktop], home.path(), bin),
                &existing_bad,
            )
            .unwrap_err();
            assert!(
                matches!(err, SetupError::InvalidExistingConfig { .. }),
                "expected InvalidExistingConfig for {bad_json:?}, got {err:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn claude_desktop_setup_refuses_nix_store_symlink_and_propagates_read_errors() {
        let home = tempdir().unwrap();
        let bin = Path::new("/usr/local/bin/agentelegraph");
        let config_path = claude_desktop_config_path(home.path(), None);
        std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();

        // Invalid UTF-8 bytes propagate SetupError::ReadIo.
        crate::util::fs::write_atomic(&config_path, &[0xff_u8, 0xfe, 0xfd]).unwrap();
        let read_err = plan_setup_from_disk(&test_plan_input(
            &[SetupClient::ClaudeDesktop],
            home.path(),
            bin,
        ))
        .unwrap_err();
        assert!(matches!(read_err, SetupError::ReadIo { .. }));

        // A /nix/store symlink is refused by apply_plan.
        std::fs::remove_file(&config_path).unwrap();
        let nix_dummy = home.path().join("nix_target.json");
        crate::util::fs::write_atomic(&nix_dummy, b"{}").unwrap();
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
    fn detect_installed_clients_requires_executable_binaries_and_detects_claude_desktop_dir() {
        let home = tempdir().unwrap();
        let bin_dir = home.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();

        // Non-executable file and directory must not be detected as installed harnesses.
        let claude_path = bin_dir.join("claude");
        let agy_path = bin_dir.join("agy");
        crate::util::fs::write_atomic(&claude_path, b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::create_dir(bin_dir.join("codex")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&claude_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        crate::util::fs::write_atomic(&agy_path, b"#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&agy_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let path_env = std::env::join_paths([&bin_dir]).unwrap();
        let detected = detect_installed_clients(Some(path_env.as_os_str()), home.path(), None);
        assert!(detected.contains(&SetupClient::Harness(Harness::Antigravity)));
        assert!(!detected.contains(&SetupClient::Harness(Harness::Codex)));
        #[cfg(unix)]
        assert!(!detected.contains(&SetupClient::Harness(Harness::ClaudeCode)));
        assert!(!detected.contains(&SetupClient::ClaudeDesktop));

        // Creating the Claude Desktop config directory causes auto-detection to include it.
        std::fs::create_dir_all(claude_desktop_config_dir(home.path(), None)).unwrap();
        let after = detect_installed_clients(None, home.path(), None);
        assert_eq!(after, vec![SetupClient::ClaudeDesktop]);
    }

    #[test]
    fn merge_mcp_servers_json_preserves_unrelated_keys_in_stdio_and_direct_http_modes() {
        let config_path = Path::new("/virtual/desktop/mcp.json");
        let existing = r#"{
  "theme": "dark",
  "mcpServers": {
    "github": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-github"]
    }
  }
}"#;

        let merged_stdio = merge_mcp_servers_json(
            config_path,
            Some(existing),
            "agentelegraph_broker",
            "/opt/bin/agentelegraph",
            "http://127.0.0.1:8444/custom-mcp",
            McpTransportMode::StdioProxy,
        )
        .unwrap();
        let parsed_stdio: Value = serde_json::from_str(&merged_stdio).unwrap();
        assert_eq!(parsed_stdio["theme"], "dark");
        assert_eq!(parsed_stdio["mcpServers"]["github"]["command"], "npx");
        assert_eq!(
            parsed_stdio["mcpServers"]["agentelegraph_broker"]["command"],
            "/opt/bin/agentelegraph"
        );
        assert_eq!(
            parsed_stdio["mcpServers"]["agentelegraph_broker"]["args"],
            serde_json::json!(["mcp-proxy", "--port", "8444", "--mcp-path", "/custom-mcp"])
        );
        assert!(
            parsed_stdio["mcpServers"]["agentelegraph_broker"]
                .get("url")
                .is_none()
        );
        assert!(
            parsed_stdio["mcpServers"]["agentelegraph_broker"]
                .get("type")
                .is_none()
        );

        // Switching the same config to DirectHttp replaces the broker entry cleanly while
        // keeping unrelated top-level keys and sibling MCP servers intact.
        let merged_http = merge_mcp_servers_json(
            config_path,
            Some(&merged_stdio),
            "agentelegraph_broker",
            "/opt/bin/agentelegraph",
            "http://127.0.0.1:8444/custom-mcp",
            McpTransportMode::DirectHttp,
        )
        .unwrap();
        let parsed_http: Value = serde_json::from_str(&merged_http).unwrap();
        assert_eq!(parsed_http["theme"], "dark");
        assert_eq!(parsed_http["mcpServers"]["github"]["command"], "npx");
        assert_eq!(
            parsed_http["mcpServers"]["agentelegraph_broker"]["type"],
            "http"
        );
        assert_eq!(
            parsed_http["mcpServers"]["agentelegraph_broker"]["url"],
            "http://127.0.0.1:8444/custom-mcp"
        );
        assert!(
            parsed_http["mcpServers"]["agentelegraph_broker"]
                .get("command")
                .is_none()
        );
        assert!(
            parsed_http["mcpServers"]["agentelegraph_broker"]
                .get("args")
                .is_none()
        );

        // Fresh creation with no existing file produces a clean object in DirectHttp mode.
        let fresh_http = merge_mcp_servers_json(
            config_path,
            None,
            "agentelegraph_broker",
            "/opt/bin/agentelegraph",
            "http://127.0.0.1:7337/mcp",
            McpTransportMode::DirectHttp,
        )
        .unwrap();
        let parsed_fresh: Value = serde_json::from_str(&fresh_http).unwrap();
        assert_eq!(
            parsed_fresh,
            serde_json::json!({
                "mcpServers": {
                    "agentelegraph_broker": {
                        "type": "http",
                        "url": "http://127.0.0.1:7337/mcp"
                    }
                }
            })
        );
    }

    #[test]
    fn merge_mcp_servers_json_rejects_non_object_json_and_invalid_mcp_servers() {
        let config_path = Path::new("/virtual/desktop/mcp.json");
        for bad_json in [
            "[]",
            "\"not-an-object\"",
            "42",
            "true",
            "null",
            "{ // jsonc comment }",
            r#"{"mcpServers": "not-an-object"}"#,
            r#"{"mcpServers": []}"#,
            r#"{"mcpServers": null}"#,
            r#"{"mcpServers": 123}"#,
        ] {
            for transport in [McpTransportMode::StdioProxy, McpTransportMode::DirectHttp] {
                let err = merge_mcp_servers_json(
                    config_path,
                    Some(bad_json),
                    "agentelegraph_broker",
                    "/opt/bin/agentelegraph",
                    "http://127.0.0.1:7337/mcp",
                    transport,
                )
                .unwrap_err();
                assert!(
                    matches!(err, SetupError::InvalidExistingConfig { .. }),
                    "expected InvalidExistingConfig for {bad_json:?} ({transport:?}), got {err:?}"
                );
            }
        }
    }

    #[test]
    fn desktop_registry_transport_policy_and_direct_http_notices_stay_consistent() {
        let home = Path::new("/users/alice");

        assert_eq!(
            DesktopTransportPolicy::StdioOnly.resolve_transport(McpTransportMode::DirectHttp),
            McpTransportMode::StdioProxy
        );
        assert_eq!(
            DesktopTransportPolicy::StdioOrDirectHttp
                .resolve_transport(McpTransportMode::DirectHttp),
            McpTransportMode::DirectHttp
        );
        assert_eq!(
            DesktopTransportPolicy::StdioOrDirectHttp
                .resolve_transport(McpTransportMode::StdioProxy),
            McpTransportMode::StdioProxy
        );

        for spec in DESKTOP_JSON_CLIENTS {
            let resolved = spec
                .client
                .desktop_json_spec()
                .expect("desktop registry entry must resolve via SetupClient::desktop_json_spec");
            assert_eq!(resolved.cli_name, spec.cli_name);
            assert_eq!(spec.client.cli_name(), spec.cli_name);
            assert_eq!(
                spec.client.merge_target_path(home, None),
                Some(spec.config_path(home, None))
            );
        }

        assert_eq!(
            supported_client_cli_names(),
            vec![
                "agents-window",
                "agy",
                "claude",
                "claude-desktop",
                "codex",
                "grok",
                "opencode"
            ]
        );

        // StdioProxy emits no fallback notices even when desktop clients are selected.
        assert!(
            direct_http_fallback_notices(
                &[SetupClient::AgentsWindow, SetupClient::ClaudeDesktop],
                McpTransportMode::StdioProxy
            )
            .is_empty()
        );

        // AgentsWindow supports DirectHttp natively, so it emits no fallback notice.
        assert!(
            direct_http_fallback_notices(
                &[SetupClient::AgentsWindow],
                McpTransportMode::DirectHttp
            )
            .is_empty()
        );

        // DirectHttp emits the exact Claude Desktop warning once even on duplicate selection,
        // while staying silent for AgentsWindow.
        assert_eq!(
            direct_http_fallback_notices(
                &[
                    SetupClient::Harness(Harness::ClaudeCode),
                    SetupClient::AgentsWindow,
                    SetupClient::ClaudeDesktop,
                    SetupClient::ClaudeDesktop,
                ],
                McpTransportMode::DirectHttp
            ),
            vec![
                "warning: Claude Desktop only supports stdio MCP servers; writing `agentelegraph mcp-proxy` instead of --direct-http for claude-desktop".to_owned()
            ]
        );
    }

    #[test]
    fn agents_window_config_dir_uses_dot_cursor_regardless_of_xdg() {
        let home = Path::new("/users/alice");
        assert_eq!(
            agents_window_config_dir(home, None),
            PathBuf::from("/users/alice/.cursor")
        );
        assert_eq!(
            agents_window_config_dir(home, Some(Path::new("/xdg/cfg"))),
            PathBuf::from("/users/alice/.cursor")
        );
        assert_eq!(
            agents_window_config_path(home, Some(Path::new("/xdg/cfg"))),
            PathBuf::from("/users/alice/.cursor/mcp.json")
        );
    }

    #[test]
    fn agents_window_setup_creates_merges_handles_both_transports_and_surfaces_malformed_json() {
        let home = tempdir().unwrap();
        let bin = Path::new("/opt/local/bin/agentelegraph");
        let empty = BTreeMap::new();
        let config_path = agents_window_config_path(home.path(), None);

        // Fresh install in default StdioProxy mode writes ~/.cursor/mcp.json with mcp-proxy.
        let stdio_files = plan_setup(
            &SetupPlanInput {
                broker_url: "http://127.0.0.1:8444/custom-mcp",
                ..test_plan_input(&[SetupClient::AgentsWindow], home.path(), bin)
            },
            &empty,
        )
        .unwrap();
        assert_eq!(stdio_files.len(), 1);
        assert_eq!(stdio_files[0].path, config_path);
        let parsed_stdio: Value = serde_json::from_str(&stdio_files[0].contents).unwrap();
        assert_eq!(
            parsed_stdio["mcpServers"]["agentelegraph_broker"]["command"],
            "/opt/local/bin/agentelegraph"
        );
        assert_eq!(
            parsed_stdio["mcpServers"]["agentelegraph_broker"]["args"],
            serde_json::json!(["mcp-proxy", "--port", "8444", "--mcp-path", "/custom-mcp"])
        );
        assert!(
            parsed_stdio["mcpServers"]["agentelegraph_broker"]
                .get("url")
                .is_none()
        );
        assert!(
            parsed_stdio["mcpServers"]["agentelegraph_broker"]
                .get("type")
                .is_none()
        );

        // Dry run does not touch disk; applying writes ~/.cursor/mcp.json cleanly.
        apply_plan(&stdio_files, true).unwrap();
        assert!(!config_path.exists());
        apply_plan(&stdio_files, false).unwrap();
        assert!(config_path.exists());

        // Fresh install in DirectHttp mode writes Streamable HTTP (`type: "http"` + `url`).
        let direct_files = plan_setup(
            &SetupPlanInput {
                broker_url: "http://127.0.0.1:8444/custom-mcp",
                transport: McpTransportMode::DirectHttp,
                ..test_plan_input(&[SetupClient::AgentsWindow], home.path(), bin)
            },
            &empty,
        )
        .unwrap();
        assert_eq!(direct_files.len(), 1);
        assert_eq!(direct_files[0].path, config_path);
        let parsed_direct: Value = serde_json::from_str(&direct_files[0].contents).unwrap();
        assert_eq!(
            parsed_direct["mcpServers"]["agentelegraph_broker"]["type"],
            "http"
        );
        assert_eq!(
            parsed_direct["mcpServers"]["agentelegraph_broker"]["url"],
            "http://127.0.0.1:8444/custom-mcp"
        );
        assert!(
            parsed_direct["mcpServers"]["agentelegraph_broker"]
                .get("command")
                .is_none()
        );
        assert!(
            parsed_direct["mcpServers"]["agentelegraph_broker"]
                .get("args")
                .is_none()
        );

        // Non-destructive merge preserves sibling MCP servers and unrelated top-level keys
        // across both StdioProxy and DirectHttp transports.
        let existing_cursor = r#"{
  "version": 1,
  "mcpServers": {
    "linear": {
      "url": "https://mcp.linear.app/mcp"
    }
  }
}"#;
        let existing_map = BTreeMap::from([(config_path.clone(), existing_cursor.to_owned())]);
        let merged_stdio = plan_setup(
            &test_plan_input(&[SetupClient::AgentsWindow], home.path(), bin),
            &existing_map,
        )
        .unwrap();
        let merged_stdio_json: Value = serde_json::from_str(&merged_stdio[0].contents).unwrap();
        assert_eq!(merged_stdio_json["version"], 1);
        assert_eq!(
            merged_stdio_json["mcpServers"]["linear"]["url"],
            "https://mcp.linear.app/mcp"
        );
        assert_eq!(
            merged_stdio_json["mcpServers"]["agentelegraph_broker"]["command"],
            "/opt/local/bin/agentelegraph"
        );
        assert_eq!(
            merged_stdio_json["mcpServers"]["agentelegraph_broker"]["args"],
            serde_json::json!(["mcp-proxy"])
        );

        // Switching an already-merged stdio config to DirectHttp removes stale command/args
        // while keeping sibling servers and top-level keys intact.
        let existing_stdio_map =
            BTreeMap::from([(config_path.clone(), merged_stdio[0].contents.clone())]);
        let merged_http = plan_setup(
            &SetupPlanInput {
                transport: McpTransportMode::DirectHttp,
                ..test_plan_input(&[SetupClient::AgentsWindow], home.path(), bin)
            },
            &existing_stdio_map,
        )
        .unwrap();
        let merged_http_json: Value = serde_json::from_str(&merged_http[0].contents).unwrap();
        assert_eq!(merged_http_json["version"], 1);
        assert_eq!(
            merged_http_json["mcpServers"]["linear"]["url"],
            "https://mcp.linear.app/mcp"
        );
        assert_eq!(
            merged_http_json["mcpServers"]["agentelegraph_broker"]["type"],
            "http"
        );
        assert_eq!(
            merged_http_json["mcpServers"]["agentelegraph_broker"]["url"],
            "http://127.0.0.1:7337/mcp"
        );
        assert!(
            merged_http_json["mcpServers"]["agentelegraph_broker"]
                .get("command")
                .is_none()
        );
        assert!(
            merged_http_json["mcpServers"]["agentelegraph_broker"]
                .get("args")
                .is_none()
        );

        // Invalid JSON or non-object mcpServers returns SetupError::InvalidExistingConfig.
        for bad_json in ["{ invalid json", r#"{"mcpServers": "not-an-object"}"#, "[]"] {
            let existing_bad = BTreeMap::from([(config_path.clone(), bad_json.to_owned())]);
            let err = plan_setup(
                &test_plan_input(&[SetupClient::AgentsWindow], home.path(), bin),
                &existing_bad,
            )
            .unwrap_err();
            assert!(
                matches!(err, SetupError::InvalidExistingConfig { .. }),
                "expected InvalidExistingConfig for {bad_json:?}, got {err:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn agents_window_setup_refuses_nix_store_symlinks_and_propagates_read_errors() {
        let home = tempdir().unwrap();
        let bin = Path::new("/usr/local/bin/agentelegraph");
        let config_path = agents_window_config_path(home.path(), None);
        std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();

        // Invalid UTF-8 bytes propagate SetupError::ReadIo.
        crate::util::fs::write_atomic(&config_path, &[0xff_u8, 0xfe, 0xfd]).unwrap();
        let read_err = plan_setup_from_disk(&test_plan_input(
            &[SetupClient::AgentsWindow],
            home.path(),
            bin,
        ))
        .unwrap_err();
        assert!(matches!(read_err, SetupError::ReadIo { .. }));

        // A /nix/store symlink at ~/.cursor/mcp.json is refused by apply_plan.
        std::fs::remove_file(&config_path).unwrap();
        std::os::unix::fs::symlink("/nix/store/fake-hash-agents-window/mcp.json", &config_path)
            .unwrap();
        let planned = vec![PlannedFile {
            path: config_path.clone(),
            contents: "{}\n".to_owned(),
        }];
        let err = apply_plan(&planned, false).unwrap_err();
        assert!(matches!(err, SetupError::NixManagedPath { .. }));

        // A symlinked ~/.cursor ancestor directory pointing into /nix/store is also refused.
        let ancestor_home = tempdir().unwrap();
        let cursor_dir = agents_window_config_dir(ancestor_home.path(), None);
        std::os::unix::fs::symlink("/nix/store/fake-hash-cursor-dir", &cursor_dir).unwrap();
        let ancestor_planned = plan_setup(
            &test_plan_input(&[SetupClient::AgentsWindow], ancestor_home.path(), bin),
            &BTreeMap::new(),
        )
        .unwrap();
        let ancestor_err = apply_plan(&ancestor_planned, false).unwrap_err();
        match ancestor_err {
            SetupError::NixManagedPath { path, target } => {
                assert_eq!(path, cursor_dir.display().to_string());
                assert_eq!(target, "/nix/store/fake-hash-cursor-dir");
            }
            SetupError::ReadIo { .. }
            | SetupError::InvalidExistingConfig { .. }
            | SetupError::Io { .. } => {
                panic!("expected NixManagedPath for symlinked ~/.cursor dir, got {ancestor_err:?}");
            }
        }
    }

    #[test]
    fn detect_installed_clients_includes_agents_window_strictly_when_dot_cursor_is_dir() {
        let home = tempdir().unwrap();

        // Absent ~/.cursor does not auto-detect AgentsWindow.
        assert!(detect_installed_clients(None, home.path(), None).is_empty());

        // A regular file at ~/.cursor must not trigger directory auto-detection.
        let cursor_path = agents_window_config_dir(home.path(), None);
        crate::util::fs::write_atomic(&cursor_path, b"not a directory").unwrap();
        assert!(detect_installed_clients(None, home.path(), None).is_empty());

        // Creating ~/.cursor as a directory auto-detects AgentsWindow regardless of XDG_CONFIG_HOME.
        std::fs::remove_file(&cursor_path).unwrap();
        std::fs::create_dir(&cursor_path).unwrap();
        assert_eq!(
            detect_installed_clients(None, home.path(), Some(Path::new("/virtual/xdg"))),
            vec![SetupClient::AgentsWindow]
        );

        // When Claude Desktop is also present, both desktop clients are detected in canonical order.
        std::fs::create_dir_all(claude_desktop_config_dir(home.path(), None)).unwrap();
        assert_eq!(
            detect_installed_clients(None, home.path(), None),
            vec![SetupClient::AgentsWindow, SetupClient::ClaudeDesktop]
        );
    }

    #[test]
    fn render_mcp_config_agent_plugins_v1_dialect_handles_stdio_and_direct_http_without_stale_keys()
    {
        let template = Harness::Grok
            .adapter()
            .plugin_assets()
            .mcp_config
            .expect("grok mcp.json asset")
            .contents;

        // StdioProxy preserves $schema, writes type: "stdio", command, and args, with no url.
        let rendered_stdio = render_mcp_config(
            template,
            "/opt/local/bin/agentelegraph",
            "http://127.0.0.1:8444/custom-mcp",
            McpTransportMode::StdioProxy,
            McpConfigSchema::AgentPluginsV1,
        );
        let parsed_stdio: Value = serde_json::from_str(&rendered_stdio).unwrap();
        assert_eq!(
            parsed_stdio["$schema"],
            "https://agent-plugins.org/schemas/1.1.0/mcp.schema.json"
        );
        let stdio_entry = &parsed_stdio["mcpServers"]["agentelegraph"];
        assert_eq!(stdio_entry["type"], "stdio");
        assert_eq!(stdio_entry["command"], "/opt/local/bin/agentelegraph");
        assert_eq!(
            stdio_entry["args"],
            serde_json::json!(["mcp-proxy", "--port", "8444", "--mcp-path", "/custom-mcp"])
        );
        assert!(stdio_entry.get("url").is_none());

        // DirectHttp preserves $schema, writes type: "streamable-http" and url, and strips command/args.
        let rendered_http = render_mcp_config(
            &rendered_stdio,
            "/opt/local/bin/agentelegraph",
            "http://127.0.0.1:8444/custom-mcp",
            McpTransportMode::DirectHttp,
            McpConfigSchema::AgentPluginsV1,
        );
        let parsed_http: Value = serde_json::from_str(&rendered_http).unwrap();
        assert_eq!(
            parsed_http["$schema"],
            "https://agent-plugins.org/schemas/1.1.0/mcp.schema.json"
        );
        let http_entry = &parsed_http["mcpServers"]["agentelegraph"];
        assert_eq!(http_entry["type"], "streamable-http");
        assert_eq!(http_entry["url"], "http://127.0.0.1:8444/custom-mcp");
        assert!(http_entry.get("command").is_none());
        assert!(http_entry.get("args").is_none());

        // Round-tripping back to StdioProxy removes url cleanly and restores type: "stdio".
        let roundtrip_stdio = render_mcp_config(
            &rendered_http,
            "/opt/local/bin/agentelegraph",
            "http://127.0.0.1:7337/mcp",
            McpTransportMode::StdioProxy,
            McpConfigSchema::AgentPluginsV1,
        );
        let parsed_roundtrip: Value = serde_json::from_str(&roundtrip_stdio).unwrap();
        let rt_entry = &parsed_roundtrip["mcpServers"]["agentelegraph"];
        assert_eq!(rt_entry["type"], "stdio");
        assert_eq!(rt_entry["command"], "/opt/local/bin/agentelegraph");
        assert_eq!(rt_entry["args"], serde_json::json!(["mcp-proxy"]));
        assert!(rt_entry.get("url").is_none());
    }

    #[test]
    fn grok_setup_installs_agent_plugins_v1_bundle_in_stdio_and_direct_http_modes() {
        let home = tempdir().unwrap();
        let bin = Path::new("/opt/local/bin/agentelegraph");
        let empty = BTreeMap::new();
        let plugin_root = home
            .path()
            .join(".grok")
            .join("plugins")
            .join("agentelegraph");

        // Default StdioProxy mode writes root plugin.json, root mcp.json, and skills/agentelegraph/SKILL.md.
        let stdio_files = plan_setup(
            &SetupPlanInput {
                broker_url: "http://127.0.0.1:8444/custom-mcp",
                ..test_plan_input(&[SetupClient::Harness(Harness::Grok)], home.path(), bin)
            },
            &empty,
        )
        .unwrap();
        assert_eq!(stdio_files.len(), 3);
        let manifest = stdio_files
            .iter()
            .find(|f| f.path == plugin_root.join("plugin.json"))
            .expect("grok setup must write ~/.grok/plugins/agentelegraph/plugin.json");
        let parsed_manifest: Value = serde_json::from_str(&manifest.contents).unwrap();
        assert_eq!(
            parsed_manifest["$schema"],
            "https://agent-plugins.org/schemas/1.1.0/plugin.schema.json"
        );
        assert_eq!(parsed_manifest["name"], "agentelegraph");
        assert_eq!(parsed_manifest["license"], "MIT");

        let mcp = stdio_files
            .iter()
            .find(|f| f.path == plugin_root.join("mcp.json"))
            .expect("grok setup must write ~/.grok/plugins/agentelegraph/mcp.json");
        let parsed_mcp: Value = serde_json::from_str(&mcp.contents).unwrap();
        assert_eq!(
            parsed_mcp["$schema"],
            "https://agent-plugins.org/schemas/1.1.0/mcp.schema.json"
        );
        assert_eq!(parsed_mcp["mcpServers"]["agentelegraph"]["type"], "stdio");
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

        assert!(
            stdio_files
                .iter()
                .any(|f| f.path == plugin_root.join("skills/agentelegraph/SKILL.md"))
        );

        // DirectHttp mode renders type: "streamable-http" + url and omits command/args.
        let http_files = plan_setup(
            &SetupPlanInput {
                broker_url: "http://127.0.0.1:8444/custom-mcp",
                transport: McpTransportMode::DirectHttp,
                ..test_plan_input(&[SetupClient::Harness(Harness::Grok)], home.path(), bin)
            },
            &empty,
        )
        .unwrap();
        let http_mcp = http_files
            .iter()
            .find(|f| f.path == plugin_root.join("mcp.json"))
            .unwrap();
        let parsed_http: Value = serde_json::from_str(&http_mcp.contents).unwrap();
        assert_eq!(
            parsed_http["$schema"],
            "https://agent-plugins.org/schemas/1.1.0/mcp.schema.json"
        );
        assert_eq!(
            parsed_http["mcpServers"]["agentelegraph"]["type"],
            "streamable-http"
        );
        assert_eq!(
            parsed_http["mcpServers"]["agentelegraph"]["url"],
            "http://127.0.0.1:8444/custom-mcp"
        );
        assert!(
            parsed_http["mcpServers"]["agentelegraph"]
                .get("command")
                .is_none()
        );
        assert!(
            parsed_http["mcpServers"]["agentelegraph"]
                .get("args")
                .is_none()
        );

        // Applying writes all three files cleanly; dry-run does not.
        apply_plan(&stdio_files, true).unwrap();
        assert!(!plugin_root.join("mcp.json").exists());
        apply_plan(&stdio_files, false).unwrap();
        assert!(plugin_root.join("plugin.json").exists());
        assert!(plugin_root.join("mcp.json").exists());
        assert!(plugin_root.join("skills/agentelegraph/SKILL.md").exists());
    }
}
