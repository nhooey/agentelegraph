//! [`HarnessAdapter`] implementation for OpenAI Codex (`codex`).

use std::path::Path;

use crate::core::display::DisplayCapability;
use crate::core::env::ENV_CODEX_THREAD_ID;
use crate::core::model::RegisterMode;

use super::{
    EmbeddedAsset, Harness, HarnessAdapter, HarnessLaunchArgInput, HarnessPluginAssets,
    HarnessSetupKind, LiveHeadlessInput, LiveHeadlessInvocation, McpConfigSchema,
    MuxE2eLaunchFragment, MuxE2eLaunchInput, MuxE2eStagedAssetKind, MuxE2eStagedFile,
};

const CODEX_PLUGIN_JSON: EmbeddedAsset = EmbeddedAsset {
    repo_relative_path: "plugins/codex/.codex-plugin/plugin.json",
    contents: include_str!("../../../plugins/codex/.codex-plugin/plugin.json"),
};
const CODEX_MCP_JSON: EmbeddedAsset = EmbeddedAsset {
    repo_relative_path: "plugins/codex/.mcp.json",
    contents: include_str!("../../../plugins/codex/.mcp.json"),
};

/// Adapter for the Codex CLI (`codex`).
#[derive(Debug, Clone, Copy, Default)]
pub struct CodexAdapter;

impl HarnessAdapter for CodexAdapter {
    fn harness(&self) -> Harness {
        Harness::Codex
    }

    fn canonical_vendor_label(&self) -> &'static str {
        "codex"
    }

    fn binary_name(&self) -> &'static str {
        "codex"
    }

    fn fresh_launch_scrub_env_vars(&self) -> &'static [&'static str] {
        &[ENV_CODEX_THREAD_ID]
    }

    fn supports_launch_pre_register(&self) -> bool {
        true
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["codex", "codex-cli"]
    }

    fn display_capability(&self) -> DisplayCapability {
        DisplayCapability::SkillEcho
    }

    fn plugin_assets(&self) -> HarnessPluginAssets {
        HarnessPluginAssets {
            plugin_manifest: Some(CODEX_PLUGIN_JSON),
            mcp_config: Some(CODEX_MCP_JSON),
            hooks_config: None,
            sidecar_config: None,
            plugin_script: None,
        }
    }

    fn setup_kind(&self) -> HarnessSetupKind {
        HarnessSetupKind::PluginBundle {
            root_rel: &[".codex", "plugins", "agentelegraph"],
            manifest_rel: &[".codex-plugin", "plugin.json"],
            mcp_rel: &[".mcp.json"],
            mcp_schema: McpConfigSchema::LegacyClaude,
            hooks_rel: None,
            sidecar_rel: None,
        }
    }

    fn rename_hint(&self) -> &'static str {
        "name the Codex session first"
    }

    fn should_inject_register_prompt(
        &self,
        _mode: RegisterMode,
        _pre_registration_enabled: bool,
        pre_registered_before_exec: bool,
    ) -> bool {
        !pre_registered_before_exec
    }

    fn build_launch_args(&self, input: HarnessLaunchArgInput<'_>) -> Vec<String> {
        let launch_prompt = if input.inject_register_prompt {
            Some(input.prompt)
        } else if matches!(input.mode, RegisterMode::Listen) {
            Some(input.pre_registered_hint.to_owned())
        } else {
            None
        };
        input
            .filtered_extra_args
            .into_iter()
            .chain(launch_prompt)
            .collect()
    }

    fn supports_continue_resume(&self) -> Result<(), &'static str> {
        Err("codex CLI does not support --continue resume flag")
    }

    fn live_listener_grace_secs(&self) -> u64 {
        15
    }

    fn live_test_session_id(&self) -> &'static str {
        "codex-test"
    }

    fn build_live_headless_invocation(
        &self,
        input: &LiveHeadlessInput<'_>,
    ) -> Result<LiveHeadlessInvocation, &'static str> {
        if input.resume_continue {
            self.supports_continue_resume()?;
        }
        Ok(LiveHeadlessInvocation {
            staged_files: Vec::new(),
            extra_env: Vec::new(),
            args: vec![
                "exec".to_owned(),
                "--ignore-user-config".to_owned(),
                "--ephemeral".to_owned(),
                "--dangerously-bypass-approvals-and-sandbox".to_owned(),
                "-c".to_owned(),
                format!("mcp_servers.agentelegraph.url=\"{}\"", input.mcp_url),
                input.prompt.to_owned(),
            ],
        })
    }

    fn plan_mux_e2e_staging(
        &self,
        _run_dir: &Path,
        work_dir: &Path,
        _role: &str,
    ) -> Vec<MuxE2eStagedFile> {
        let xdir = work_dir.join(".codex/plugins/agentelegraph-e2e");
        vec![
            MuxE2eStagedFile {
                destination: xdir.join(".codex-plugin/plugin.json"),
                kind: MuxE2eStagedAssetKind::Verbatim(CODEX_PLUGIN_JSON),
            },
            MuxE2eStagedFile {
                destination: xdir.join(".mcp.json"),
                kind: MuxE2eStagedAssetKind::RenderedMcp {
                    asset: CODEX_MCP_JSON,
                    schema: McpConfigSchema::LegacyClaude,
                },
            },
            MuxE2eStagedFile {
                destination: xdir.join("skills/agentelegraph/SKILL.md"),
                kind: MuxE2eStagedAssetKind::SkillMd,
            },
        ]
    }

    fn build_mux_e2e_launch_fragment(
        &self,
        input: &MuxE2eLaunchInput<'_>,
    ) -> Result<MuxE2eLaunchFragment, &'static str> {
        if input.resume {
            self.supports_continue_resume()?;
        }
        let codex_mcp = input
            .codex_mcp_override
            .ok_or("missing codex MCP config override")?;
        Ok(MuxE2eLaunchFragment {
            extra_env: Vec::new(),
            trailing_args: vec![
                "--no-alt-screen".to_owned(),
                "--dangerously-bypass-approvals-and-sandbox".to_owned(),
                "-C".to_owned(),
                input.work_dir.display().to_string(),
                "-c".to_owned(),
                codex_mcp.to_owned(),
            ],
        })
    }
}
