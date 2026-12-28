//! [`HarnessAdapter`] implementation for Claude Code (`claude`).

use std::path::Path;

use serde_json::json;

use crate::core::display::DisplayCapability;
use crate::core::env::ENV_CLAUDE_SESSION_ID;
use crate::core::model::RegisterMode;

use super::{
    EmbeddedAsset, Harness, HarnessAdapter, HarnessLaunchArgInput, HarnessPluginAssets,
    HarnessSetupKind, LiveHeadlessInput, LiveHeadlessInvocation, McpConfigSchema,
    MuxE2eLaunchFragment, MuxE2eLaunchInput, MuxE2eStagedAssetKind, MuxE2eStagedFile,
    PreToolUseHookSchema,
};

const CLAUDE_PLUGIN_JSON: EmbeddedAsset = EmbeddedAsset {
    repo_relative_path: "plugins/claude/.claude-plugin/plugin.json",
    contents: include_str!("../../../plugins/claude/.claude-plugin/plugin.json"),
};
const CLAUDE_MCP_JSON: EmbeddedAsset = EmbeddedAsset {
    repo_relative_path: "plugins/claude/.mcp.json",
    contents: include_str!("../../../plugins/claude/.mcp.json"),
};
const CLAUDE_HOOKS_JSON: EmbeddedAsset = EmbeddedAsset {
    repo_relative_path: "plugins/claude/hooks/hooks.json",
    contents: include_str!("../../../plugins/claude/hooks/hooks.json"),
};

/// Adapter for the Claude Code CLI (`claude`).
#[derive(Debug, Clone, Copy, Default)]
pub struct ClaudeCodeAdapter;

impl HarnessAdapter for ClaudeCodeAdapter {
    fn harness(&self) -> Harness {
        Harness::ClaudeCode
    }

    fn canonical_vendor_label(&self) -> &'static str {
        "claude-code"
    }

    fn binary_name(&self) -> &'static str {
        "claude"
    }

    fn state_subdir(&self) -> &'static str {
        "secrets"
    }

    fn ambient_session_id_env_var(&self) -> Option<&'static str> {
        Some(ENV_CLAUDE_SESSION_ID)
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["claude", "claude-code", "claudecode"]
    }

    fn default_supports_claude_channel(&self) -> bool {
        true
    }

    fn display_capability(&self) -> DisplayCapability {
        DisplayCapability::ProgrammaticChannelAndHook
    }

    fn plugin_assets(&self) -> HarnessPluginAssets {
        HarnessPluginAssets {
            plugin_manifest: Some(CLAUDE_PLUGIN_JSON),
            mcp_config: Some(CLAUDE_MCP_JSON),
            hooks_config: Some(CLAUDE_HOOKS_JSON),
            sidecar_config: None,
            plugin_script: None,
        }
    }

    fn setup_kind(&self) -> HarnessSetupKind {
        HarnessSetupKind::PluginBundle {
            root_rel: &[".claude", "plugins", "agentelegraph"],
            manifest_rel: &[".claude-plugin", "plugin.json"],
            mcp_rel: &[".mcp.json"],
            mcp_schema: McpConfigSchema::LegacyClaude,
            hooks_rel: Some(&["hooks", "hooks.json"]),
            sidecar_rel: None,
        }
    }

    fn pre_tool_use_hook_schema(&self) -> PreToolUseHookSchema {
        PreToolUseHookSchema::ClaudeCode
    }

    fn rename_hint(&self) -> &'static str {
        "run `/rename <name>`"
    }

    fn session_title_flags(&self) -> &'static [&'static str] {
        &["--session-title", "--name"]
    }

    fn should_inject_register_prompt(
        &self,
        mode: RegisterMode,
        pre_registration_enabled: bool,
        _pre_registered_before_exec: bool,
    ) -> bool {
        !pre_registration_enabled || matches!(mode, RegisterMode::Listen)
    }

    fn build_launch_args(&self, input: HarnessLaunchArgInput<'_>) -> Vec<String> {
        input
            .session_name
            .into_iter()
            .flat_map(|name| ["--name".to_owned(), name])
            .chain(input.filtered_extra_args)
            .chain(input.inject_register_prompt.then_some(input.prompt))
            .collect()
    }

    fn live_test_session_id(&self) -> &'static str {
        "claude-test"
    }

    fn build_live_headless_invocation(
        &self,
        input: &LiveHeadlessInput<'_>,
    ) -> Result<LiveHeadlessInvocation, &'static str> {
        let mcp_config_path = input.root.join("claude-mcp.json");
        let mut staged_files = Vec::new();
        if !input.resume_continue {
            let mcp_config = serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    "agentelegraph": {
                        "type": "http",
                        "url": input.mcp_url
                    }
                }
            }))
            .map_err(|_| "failed to serialize Claude test MCP config")?;
            staged_files.push((mcp_config_path.clone(), mcp_config));
        }

        let mut args = Vec::new();
        if input.resume_continue {
            args.push("--continue".to_owned());
        }
        args.extend([
            "--mcp-config".to_owned(),
            mcp_config_path.display().to_string(),
            "--strict-mcp-config".to_owned(),
            "--dangerously-skip-permissions".to_owned(),
        ]);
        if !input.resume_continue {
            args.extend(["--name".to_owned(), self.live_test_session_id().to_owned()]);
        }
        args.extend([
            "--output-format".to_owned(),
            "text".to_owned(),
            "-p".to_owned(),
            input.prompt.to_owned(),
        ]);

        Ok(LiveHeadlessInvocation {
            staged_files,
            extra_env: Vec::new(),
            args,
        })
    }

    fn plan_mux_e2e_staging(
        &self,
        run_dir: &Path,
        _work_dir: &Path,
        role: &str,
    ) -> Vec<MuxE2eStagedFile> {
        let cdir = run_dir.join(format!("plugins/claude-{role}"));
        vec![
            MuxE2eStagedFile {
                destination: run_dir.join(format!("config/claude-mcp-{role}.json")),
                kind: MuxE2eStagedAssetKind::RenderedMcp {
                    asset: CLAUDE_MCP_JSON,
                    schema: McpConfigSchema::LegacyClaude,
                },
            },
            MuxE2eStagedFile {
                destination: cdir.join(".claude-plugin/plugin.json"),
                kind: MuxE2eStagedAssetKind::Verbatim(CLAUDE_PLUGIN_JSON),
            },
            MuxE2eStagedFile {
                destination: cdir.join("hooks/hooks.json"),
                kind: MuxE2eStagedAssetKind::RewrittenHooks(CLAUDE_HOOKS_JSON),
            },
            MuxE2eStagedFile {
                destination: cdir.join("skills/agentelegraph/SKILL.md"),
                kind: MuxE2eStagedAssetKind::SkillMd,
            },
        ]
    }

    fn build_mux_e2e_launch_fragment(
        &self,
        input: &MuxE2eLaunchInput<'_>,
    ) -> Result<MuxE2eLaunchFragment, &'static str> {
        let mut trailing_args = Vec::new();
        if input.resume {
            trailing_args.push("--continue".to_owned());
        }
        trailing_args.extend([
            "--mcp-config".to_owned(),
            input
                .run_dir
                .join(format!("config/claude-mcp-{}.json", input.role))
                .display()
                .to_string(),
            "--strict-mcp-config".to_owned(),
            "--plugin-dir".to_owned(),
            input
                .run_dir
                .join(format!("plugins/claude-{}", input.role))
                .display()
                .to_string(),
            "--setting-sources".to_owned(),
            "project,local".to_owned(),
            "--dangerously-skip-permissions".to_owned(),
        ]);

        Ok(MuxE2eLaunchFragment {
            extra_env: Vec::new(),
            trailing_args,
        })
    }
}
