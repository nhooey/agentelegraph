//! [`HarnessAdapter`] implementation for Antigravity (`agy`).

use std::path::Path;

use serde_json::json;

use crate::core::display::DisplayCapability;
use crate::core::env::ENV_AGY_WRAPPED;
use crate::core::model::RegisterMode;

use super::{
    EmbeddedAsset, Harness, HarnessAdapter, HarnessLaunchArgInput, HarnessPluginAssets,
    HarnessSetupKind, LiveHeadlessInput, LiveHeadlessInvocation, McpConfigSchema,
    MuxE2eLaunchFragment, MuxE2eLaunchInput, MuxE2eStagedAssetKind, MuxE2eStagedFile,
    PreToolUseHookSchema,
};

const ANTIGRAVITY_PLUGIN_JSON: EmbeddedAsset = EmbeddedAsset {
    repo_relative_path: "plugins/antigravity/plugin.json",
    contents: include_str!("../../../plugins/antigravity/plugin.json"),
};
const ANTIGRAVITY_MCP_JSON: EmbeddedAsset = EmbeddedAsset {
    repo_relative_path: "plugins/antigravity/mcp_config.json",
    contents: include_str!("../../../plugins/antigravity/mcp_config.json"),
};
const ANTIGRAVITY_HOOKS_JSON: EmbeddedAsset = EmbeddedAsset {
    repo_relative_path: "plugins/antigravity/hooks.json",
    contents: include_str!("../../../plugins/antigravity/hooks.json"),
};
const ANTIGRAVITY_SIDECAR_JSON: EmbeddedAsset = EmbeddedAsset {
    repo_relative_path: "plugins/antigravity/sidecars/agentelegraph-push/sidecar.json",
    contents: include_str!("../../../plugins/antigravity/sidecars/agentelegraph-push/sidecar.json"),
};

/// Adapter for the Antigravity CLI (`agy`).
#[derive(Debug, Clone, Copy, Default)]
pub struct AntigravityAdapter;

/// Builds the headless `agy --print` MCP configuration JSON for `agentelegraph-live-test`.
///
/// Aligns with `plugins/antigravity/mcp_config.json` (`"broker"` server key,
/// `timeoutSeconds: -1`, and all 6 eager tools) while keeping `wait`
/// synchronous (no `background: "always"`) so headless `--print` mode blocks until
/// delivery and exits cleanly.
#[must_use]
pub fn build_headless_agy_mcp_config(mcp_url: &str) -> serde_json::Value {
    json!({
        "mcpServers": {
            "broker": {
                "url": mcp_url,
                "timeoutSeconds": -1,
                "tools": {
                    "register": { "eager": true },
                    "query": { "eager": true },
                    "send": { "eager": true },
                    "revoke": { "eager": true },
                    "wait": { "eager": true },
                    "ack": { "eager": true }
                }
            }
        }
    })
}

impl HarnessAdapter for AntigravityAdapter {
    fn harness(&self) -> Harness {
        Harness::Antigravity
    }

    fn canonical_vendor_label(&self) -> &'static str {
        "antigravity"
    }

    fn binary_name(&self) -> &'static str {
        "agy"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["antigravity", "antigravity-cli", "agy"]
    }

    fn display_capability(&self) -> DisplayCapability {
        DisplayCapability::ProgrammaticInlineMarkdown
    }

    fn plugin_assets(&self) -> HarnessPluginAssets {
        HarnessPluginAssets {
            plugin_manifest: Some(ANTIGRAVITY_PLUGIN_JSON),
            mcp_config: Some(ANTIGRAVITY_MCP_JSON),
            hooks_config: Some(ANTIGRAVITY_HOOKS_JSON),
            sidecar_config: Some(ANTIGRAVITY_SIDECAR_JSON),
            plugin_script: None,
        }
    }

    fn setup_kind(&self) -> HarnessSetupKind {
        HarnessSetupKind::PluginBundle {
            root_rel: &[".gemini", "config", "plugins", "agentelegraph"],
            manifest_rel: &["plugin.json"],
            mcp_rel: &["mcp_config.json"],
            mcp_schema: McpConfigSchema::Antigravity,
            hooks_rel: Some(&["hooks.json"]),
            sidecar_rel: Some(&["sidecars", "agentelegraph-push", "sidecar.json"]),
        }
    }

    fn pre_tool_use_hook_schema(&self) -> PreToolUseHookSchema {
        PreToolUseHookSchema::Antigravity
    }

    fn rename_hint(&self) -> &'static str {
        "run `agentelegraph session-title --ensure` or `/rename <name>`"
    }

    fn prompt_flag_prefixes(&self) -> &'static [&'static str] {
        &["--prompt-interactive", "-i"]
    }

    fn supports_surface_continue_rewrite(&self) -> bool {
        true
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
        if input.has_existing_prompt || !input.inject_register_prompt {
            input.filtered_extra_args
        } else {
            input
                .filtered_extra_args
                .into_iter()
                .chain(["--prompt-interactive".to_owned(), input.prompt])
                .collect()
        }
    }

    fn needs_agy_startup_retry(&self) -> bool {
        true
    }

    fn live_test_session_id(&self) -> &'static str {
        "agy-test"
    }

    fn build_live_headless_invocation(
        &self,
        input: &LiveHeadlessInput<'_>,
    ) -> Result<LiveHeadlessInvocation, &'static str> {
        let mut staged_files = Vec::new();
        if !input.resume_continue {
            let plugin_dir = input
                .workdir
                .join(".agents")
                .join("plugins")
                .join("agentelegraph-test");
            let manifest = serde_json::to_string_pretty(&json!({
                "name": "agentelegraph-test",
                "version": "0.1.0"
            }))
            .map_err(|_| "failed to serialize Antigravity test plugin.json")?;
            let mcp_config =
                serde_json::to_string_pretty(&build_headless_agy_mcp_config(input.mcp_url))
                    .map_err(|_| "failed to serialize Antigravity test mcp_config.json")?;
            staged_files.push((plugin_dir.join("plugin.json"), manifest));
            staged_files.push((plugin_dir.join("mcp_config.json"), mcp_config));
        }

        let mut args = Vec::new();
        if input.resume_continue {
            args.push("--continue".to_owned());
        }
        args.extend([
            "--dangerously-skip-permissions".to_owned(),
            "--disable-slash-commands".to_owned(),
            "--print-timeout".to_owned(),
            format!("{}s", input.timeout_seconds),
            "--print".to_owned(),
            input.prompt.to_owned(),
        ]);

        Ok(LiveHeadlessInvocation {
            staged_files,
            extra_env: vec![(ENV_AGY_WRAPPED.to_owned(), "1".to_owned())],
            args,
        })
    }

    fn plan_mux_e2e_staging(
        &self,
        _run_dir: &Path,
        work_dir: &Path,
        _role: &str,
    ) -> Vec<MuxE2eStagedFile> {
        // Stage under `.agents/plugins/agentelegraph` so workspace plugin precedence
        // shadows any globally installed `agentelegraph` plugin (preventing duplicate
        // MCP servers and stale global hook binaries during live runs).
        let pdir = work_dir.join(".agents/plugins/agentelegraph");
        vec![
            MuxE2eStagedFile {
                destination: pdir.join("plugin.json"),
                kind: MuxE2eStagedAssetKind::Verbatim(ANTIGRAVITY_PLUGIN_JSON),
            },
            MuxE2eStagedFile {
                destination: pdir.join("mcp_config.json"),
                kind: MuxE2eStagedAssetKind::RenderedMcp {
                    asset: ANTIGRAVITY_MCP_JSON,
                    schema: McpConfigSchema::Antigravity,
                },
            },
            MuxE2eStagedFile {
                destination: pdir.join("hooks.json"),
                kind: MuxE2eStagedAssetKind::RewrittenHooks(ANTIGRAVITY_HOOKS_JSON),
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
        let log_file = if input.resume {
            input
                .run_dir
                .join(format!("logs/agy-{}-resume.log", input.role))
        } else {
            input.run_dir.join(format!("logs/agy-{}.log", input.role))
        };
        let mut trailing_args = Vec::new();
        if input.resume {
            trailing_args.push("--continue".to_owned());
        }
        trailing_args.extend([
            "--dangerously-skip-permissions".to_owned(),
            "--log-file".to_owned(),
            log_file.display().to_string(),
        ]);

        Ok(MuxE2eLaunchFragment {
            extra_env: vec![(ENV_AGY_WRAPPED.to_owned(), "1".to_owned())],
            trailing_args,
        })
    }
}
