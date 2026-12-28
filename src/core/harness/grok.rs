//! [`HarnessAdapter`] implementation for xAI Grok Build CLI (`grok`).

use std::path::Path;

use serde_json::json;

use crate::core::display::DisplayCapability;
use crate::core::env::{ENV_GROK_HOME, ENV_GROK_SESSION_ID};
use crate::core::model::RegisterMode;

use super::{
    EmbeddedAsset, Harness, HarnessAdapter, HarnessLaunchArgInput, HarnessPluginAssets,
    HarnessSetupKind, LiveHeadlessInput, LiveHeadlessInvocation, McpConfigSchema,
    MuxE2eLaunchFragment, MuxE2eLaunchInput, MuxE2eStagedAssetKind, MuxE2eStagedFile,
};

const GROK_PLUGIN_JSON: EmbeddedAsset = EmbeddedAsset {
    repo_relative_path: "plugins/grok/plugin.json",
    contents: include_str!("../../../plugins/grok/plugin.json"),
};
const GROK_MCP_JSON: EmbeddedAsset = EmbeddedAsset {
    repo_relative_path: "plugins/grok/mcp.json",
    contents: include_str!("../../../plugins/grok/mcp.json"),
};

/// Adapter for the xAI Grok Build CLI (`grok`).
#[derive(Debug, Clone, Copy, Default)]
pub struct GrokAdapter;

impl HarnessAdapter for GrokAdapter {
    fn harness(&self) -> Harness {
        Harness::Grok
    }

    fn canonical_vendor_label(&self) -> &'static str {
        "grok"
    }

    fn binary_name(&self) -> &'static str {
        "grok"
    }

    fn state_subdir(&self) -> &'static str {
        "grok"
    }

    fn ambient_session_id_env_var(&self) -> Option<&'static str> {
        Some(ENV_GROK_SESSION_ID)
    }

    fn fresh_launch_scrub_env_vars(&self) -> &'static [&'static str] {
        &[ENV_GROK_SESSION_ID]
    }

    fn supports_launch_pre_register(&self) -> bool {
        true
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["grok", "grok-cli", "grok-build", "xai"]
    }

    fn display_capability(&self) -> DisplayCapability {
        DisplayCapability::SkillEcho
    }

    fn plugin_assets(&self) -> HarnessPluginAssets {
        HarnessPluginAssets {
            plugin_manifest: Some(GROK_PLUGIN_JSON),
            mcp_config: Some(GROK_MCP_JSON),
            hooks_config: None,
            sidecar_config: None,
            plugin_script: None,
        }
    }

    fn setup_kind(&self) -> HarnessSetupKind {
        HarnessSetupKind::PluginBundle {
            root_rel: &[".grok", "plugins", "agentelegraph"],
            manifest_rel: &["plugin.json"],
            mcp_rel: &["mcp.json"],
            mcp_schema: McpConfigSchema::AgentPluginsV1,
            hooks_rel: None,
            sidecar_rel: None,
        }
    }

    fn rename_hint(&self) -> &'static str {
        "run `/rename <name>`"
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

    fn live_listener_grace_secs(&self) -> u64 {
        15
    }

    fn live_test_session_id(&self) -> &'static str {
        "grok-test"
    }

    fn build_live_headless_invocation(
        &self,
        input: &LiveHeadlessInput<'_>,
    ) -> Result<LiveHeadlessInvocation, &'static str> {
        let grok_home = input.root.join("grok-home");
        let mut staged_files = Vec::new();
        if !input.resume_continue {
            let plugin_dir = grok_home.join("plugins").join("agentelegraph");
            let mcp_config = serde_json::to_string_pretty(&json!({
                "$schema": "https://agent-plugins.org/schemas/1.1.0/mcp.schema.json",
                "mcpServers": {
                    "agentelegraph": {
                        "type": "streamable-http",
                        "url": input.mcp_url
                    }
                }
            }))
            .map_err(|_| "failed to serialize Grok test mcp.json")?;
            staged_files.push((
                plugin_dir.join("plugin.json"),
                GROK_PLUGIN_JSON.contents.to_owned(),
            ));
            staged_files.push((plugin_dir.join("mcp.json"), format!("{mcp_config}\n")));
        }

        let mut args = Vec::new();
        if input.resume_continue {
            args.push("--continue".to_owned());
        }
        args.extend([
            "--yolo".to_owned(),
            "--output-format".to_owned(),
            "plain".to_owned(),
            "-p".to_owned(),
            input.prompt.to_owned(),
        ]);

        Ok(LiveHeadlessInvocation {
            staged_files,
            extra_env: vec![(ENV_GROK_HOME.to_owned(), grok_home.display().to_string())],
            args,
        })
    }

    fn plan_mux_e2e_staging(
        &self,
        run_dir: &Path,
        _work_dir: &Path,
        role: &str,
    ) -> Vec<MuxE2eStagedFile> {
        let pdir = run_dir
            .join(format!("grok-home-{role}"))
            .join("plugins/agentelegraph");
        vec![
            MuxE2eStagedFile {
                destination: pdir.join("plugin.json"),
                kind: MuxE2eStagedAssetKind::Verbatim(GROK_PLUGIN_JSON),
            },
            MuxE2eStagedFile {
                destination: pdir.join("mcp.json"),
                kind: MuxE2eStagedAssetKind::RenderedMcp {
                    asset: GROK_MCP_JSON,
                    schema: McpConfigSchema::AgentPluginsV1,
                },
            },
            MuxE2eStagedFile {
                destination: pdir.join("skills/agentelegraph/SKILL.md"),
                kind: MuxE2eStagedAssetKind::SkillMd,
            },
        ]
    }

    fn build_mux_e2e_launch_fragment(
        &self,
        input: &MuxE2eLaunchInput<'_>,
    ) -> Result<MuxE2eLaunchFragment, &'static str> {
        let grok_home = input.run_dir.join(format!("grok-home-{}", input.role));
        let mut trailing_args = Vec::new();
        if input.resume {
            trailing_args.push("--continue".to_owned());
        }
        trailing_args.push("--yolo".to_owned());

        Ok(MuxE2eLaunchFragment {
            extra_env: vec![(ENV_GROK_HOME.to_owned(), grok_home.display().to_string())],
            trailing_args,
        })
    }
}
