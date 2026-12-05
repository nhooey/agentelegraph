//! Non-Nix installer (`agentelegraph setup`) embedding plugin, skill, and launchd assets.

use std::path::{Path, PathBuf};

use clap::ValueEnum;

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
const LAUNCHD_PLIST_IN: &str = include_str!("../../nix/launchd-agent.plist.in");

/// Supported client targets for `agentelegraph setup`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, ValueEnum)]
pub enum SetupClient {
    Claude,
    Agy,
    Codex,
    Opencode,
}

impl SetupClient {
    pub const fn binary_name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Agy => "agy",
            Self::Codex => "codex",
            Self::Opencode => "opencode",
        }
    }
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
    #[error("failed to write {path}: {message}")]
    Io { path: String, message: String },
}

/// Computes the deterministic list of files `agentelegraph setup` will write.
pub fn plan_setup(
    clients: &[SetupClient],
    install_service: bool,
    home_dir: &Path,
    bin_path: &Path,
) -> Vec<PlannedFile> {
    let bin_str = bin_path.display().to_string();
    let mut files = Vec::new();

    for &client in clients {
        match client {
            SetupClient::Claude => {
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
                    contents: CLAUDE_MCP_JSON.to_owned(),
                });
                files.push(PlannedFile {
                    path: root.join("hooks").join("hooks.json"),
                    contents: CLAUDE_HOOKS_JSON
                        .replace("agentelegraph hook", &format!("{bin_str} hook")),
                });
                files.push(PlannedFile {
                    path: root.join("skills").join("agentelegraph").join("SKILL.md"),
                    contents: SKILL_MD.to_owned(),
                });
            }
            SetupClient::Agy => {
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
                    contents: ANTIGRAVITY_MCP_JSON.to_owned(),
                });
                files.push(PlannedFile {
                    path: root.join("hooks.json"),
                    contents: ANTIGRAVITY_HOOKS_JSON
                        .replace("agentelegraph hook", &format!("{bin_str} hook")),
                });
                files.push(PlannedFile {
                    path: root.join("skills").join("agentelegraph").join("SKILL.md"),
                    contents: SKILL_MD.to_owned(),
                });
            }
            SetupClient::Codex => {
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
                    contents: CODEX_MCP_JSON.to_owned(),
                });
                files.push(PlannedFile {
                    path: root.join("skills").join("agentelegraph").join("SKILL.md"),
                    contents: SKILL_MD.to_owned(),
                });
            }
            SetupClient::Opencode => {
                let config_dir = home_dir.join(".config").join("opencode");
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
            path: home_dir
                .join("Library")
                .join("LaunchAgents")
                .join("io.github.nhooey.agentelegraph.plist"),
            contents: plist,
        });
    }

    files
}

/// Renders the standalone `launchd` plist template with the concrete binary and log paths.
pub fn render_launchd_plist(bin_path: &str, log_dir: &str) -> String {
    LAUNCHD_PLIST_IN
        .replace("@AGENTELEGRAPH_BIN@", bin_path)
        .replace("@LOG_DIR@", log_dir)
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
pub fn detect_installed_clients(path_env: Option<&std::ffi::OsStr>) -> Vec<SetupClient> {
    let Some(raw) = path_env else {
        return Vec::new();
    };
    let dirs: Vec<PathBuf> = std::env::split_paths(raw).collect();
    [
        SetupClient::Claude,
        SetupClient::Agy,
        SetupClient::Codex,
        SetupClient::Opencode,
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
            &[SetupClient::Claude, SetupClient::Opencode],
            true,
            home.path(),
            bin,
        );

        let plist = files
            .iter()
            .find(|f| f.path.ends_with("io.github.nhooey.agentelegraph.plist"))
            .unwrap();
        assert!(plist.contents.contains("/opt/local/bin/agentelegraph"));
        assert!(!plist.contents.contains("@AGENTELEGRAPH_BIN@"));

        apply_plan(&files, true).unwrap();
        assert!(!plist.path.exists());

        apply_plan(&files, false).unwrap();
        assert!(plist.path.exists());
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
            &[SetupClient::Opencode],
            false,
            home.path(),
            Path::new("/usr/local/bin/agentelegraph"),
        );
        let err = apply_plan(&files, false).unwrap_err();
        assert!(matches!(err, SetupError::NixManagedPath { .. }));
    }
}
