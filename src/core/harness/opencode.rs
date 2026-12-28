//! [`HarnessAdapter`] implementation for OpenCode (`opencode`).

use std::path::Path;

use serde_json::json;

use crate::core::display::DisplayCapability;
use crate::core::model::RegisterMode;

use super::{
    EmbeddedAsset, Harness, HarnessAdapter, HarnessLaunchArgInput, HarnessPluginAssets,
    HarnessSetupKind, LiveHeadlessInput, LiveHeadlessInvocation, MuxE2eLaunchFragment,
    MuxE2eLaunchInput, MuxE2eStagedAssetKind, MuxE2eStagedFile,
};

const OPENCODE_PLUGIN_TS: EmbeddedAsset = EmbeddedAsset {
    repo_relative_path: "plugins/opencode/agentelegraph.ts",
    contents: include_str!("../../../plugins/opencode/agentelegraph.ts"),
};

/// Adapter for the OpenCode CLI (`opencode`).
#[derive(Debug, Clone, Copy, Default)]
pub struct OpenCodeAdapter;

impl HarnessAdapter for OpenCodeAdapter {
    fn harness(&self) -> Harness {
        Harness::OpenCode
    }

    fn canonical_vendor_label(&self) -> &'static str {
        "opencode"
    }

    fn binary_name(&self) -> &'static str {
        "opencode"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["opencode", "open-code"]
    }

    fn display_capability(&self) -> DisplayCapability {
        DisplayCapability::ProgrammaticTuiToast
    }

    fn plugin_assets(&self) -> HarnessPluginAssets {
        HarnessPluginAssets {
            plugin_manifest: None,
            mcp_config: None,
            hooks_config: None,
            sidecar_config: None,
            plugin_script: Some(OPENCODE_PLUGIN_TS),
        }
    }

    fn setup_kind(&self) -> HarnessSetupKind {
        HarnessSetupKind::OpenCodeConfig {
            config_dir_rel: &[".config", "opencode"],
            config_file_name: "opencode.json",
            plugin_script_rel: &["plugins", "agentelegraph.ts"],
        }
    }

    fn rename_hint(&self) -> &'static str {
        "rename the OpenCode session first"
    }

    fn prompt_flag_prefixes(&self) -> &'static [&'static str] {
        &["--prompt"]
    }

    fn should_inject_register_prompt(
        &self,
        _mode: RegisterMode,
        pre_registration_enabled: bool,
        _pre_registered_before_exec: bool,
    ) -> bool {
        !pre_registration_enabled
    }

    fn build_launch_args(&self, input: HarnessLaunchArgInput<'_>) -> Vec<String> {
        if input.has_existing_prompt || !input.inject_register_prompt {
            input.filtered_extra_args
        } else {
            input
                .filtered_extra_args
                .into_iter()
                .chain(["--prompt".to_owned(), input.prompt])
                .collect()
        }
    }

    fn live_test_session_id(&self) -> &'static str {
        "opencode-test"
    }

    fn build_live_headless_invocation(
        &self,
        input: &LiveHeadlessInput<'_>,
    ) -> Result<LiveHeadlessInvocation, &'static str> {
        let oc_config = serde_json::to_string(&json!({
            "mcp": {
                "agentelegraph": {
                    "type": "remote",
                    "url": input.mcp_url,
                    "enabled": true
                }
            }
        }))
        .map_err(|_| "failed to serialize OpenCode MCP config")?;

        let mut args = vec!["run".to_owned()];
        if input.resume_continue {
            args.push("--continue".to_owned());
        }
        args.extend(["--standalone".to_owned(), "--auto".to_owned()]);
        if !input.resume_continue && !input.keep_unarchived_for_continue {
            args.push("--archived".to_owned());
        }
        args.push(input.prompt.to_owned());

        Ok(LiveHeadlessInvocation {
            staged_files: Vec::new(),
            extra_env: vec![("OPENCODE_CONFIG_CONTENT".to_owned(), oc_config)],
            args,
        })
    }

    fn plan_mux_e2e_staging(
        &self,
        run_dir: &Path,
        work_dir: &Path,
        role: &str,
    ) -> Vec<MuxE2eStagedFile> {
        let odir = work_dir.join(".opencode");
        vec![
            MuxE2eStagedFile {
                destination: odir.join("plugins/agentelegraph.ts"),
                kind: MuxE2eStagedAssetKind::Verbatim(OPENCODE_PLUGIN_TS),
            },
            MuxE2eStagedFile {
                destination: odir.join("skills/agentelegraph/SKILL.md"),
                kind: MuxE2eStagedAssetKind::SkillMd,
            },
            MuxE2eStagedFile {
                destination: run_dir.join(format!("config/opencode-{role}.json")),
                kind: MuxE2eStagedAssetKind::OpenCodeRemoteMcpConfig,
            },
        ]
    }

    fn build_mux_e2e_launch_fragment(
        &self,
        input: &MuxE2eLaunchInput<'_>,
    ) -> Result<MuxE2eLaunchFragment, &'static str> {
        let oc_compact = input
            .opencode_compact_config
            .ok_or("missing OpenCode compact MCP config")?;
        let mut trailing_args = Vec::new();
        if input.resume {
            trailing_args.push("--continue".to_owned());
        }
        trailing_args.extend(["--standalone".to_owned(), "--auto".to_owned()]);
        Ok(MuxE2eLaunchFragment {
            extra_env: vec![("OPENCODE_CONFIG_CONTENT".to_owned(), oc_compact.to_owned())],
            trailing_args,
        })
    }
}
