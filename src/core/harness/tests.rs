#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;

use super::*;

#[test]
fn parses_known_aliases_and_round_trips_canonical_labels_and_binaries() {
    for harness in Harness::ALL {
        let adapter = harness.adapter();
        assert_eq!(adapter.harness(), harness);
        assert_eq!(
            adapter.canonical_vendor_label(),
            harness.canonical_vendor_label()
        );
        assert_eq!(adapter.binary_name(), harness.binary_name());
        assert_eq!(
            adapter.default_supports_claude_channel(),
            harness.default_supports_claude_channel()
        );
        assert_eq!(adapter.display_capability(), harness.display_capability());
        assert_eq!(
            Harness::parse(harness.canonical_vendor_label()),
            Some(harness)
        );
        assert_eq!(Harness::parse(harness.binary_name()), Some(harness));
    }

    assert_eq!(
        Harness::parse("antigravity-cli"),
        Some(Harness::Antigravity)
    );
    assert_eq!(Harness::parse("ClaudeCode"), Some(Harness::ClaudeCode));
    assert_eq!(Harness::parse("codex-cli"), Some(Harness::Codex));
    assert_eq!(Harness::parse("open-code"), Some(Harness::OpenCode));
    assert_eq!(Harness::parse("custom-agent"), None);
}

#[test]
fn capabilities_and_channel_defaults_match_harness_contracts() {
    assert!(Harness::ClaudeCode.default_supports_claude_channel());
    assert!(!Harness::Antigravity.default_supports_claude_channel());
    assert!(!Harness::Codex.default_supports_claude_channel());
    assert!(!Harness::OpenCode.default_supports_claude_channel());

    assert_eq!(
        Harness::Antigravity.display_capability(),
        DisplayCapability::ProgrammaticInlineMarkdown
    );
    assert_eq!(
        Harness::ClaudeCode.display_capability(),
        DisplayCapability::ProgrammaticChannelAndHook
    );
    assert_eq!(
        Harness::OpenCode.display_capability(),
        DisplayCapability::ProgrammaticTuiToast
    );
    assert_eq!(
        Harness::Codex.display_capability(),
        DisplayCapability::SkillEcho
    );
}

#[test]
fn embedded_assets_and_continue_resume_contracts_are_populated() {
    assert!(!SHARED_SKILL_MD.contents.is_empty());
    assert_eq!(
        SHARED_SKILL_MD.repo_relative_path,
        "skills/agentelegraph/SKILL.md"
    );

    for harness in Harness::ALL {
        let adapter = harness.adapter();
        let assets = adapter.plugin_assets();
        match harness {
            Harness::Antigravity | Harness::ClaudeCode => {
                assert!(assets.plugin_manifest.is_some());
                assert!(assets.mcp_config.is_some());
                assert!(assets.hooks_config.is_some());
                assert!(assets.plugin_script.is_none());
                assert!(adapter.supports_continue_resume().is_ok());
            }
            Harness::Codex => {
                assert!(assets.plugin_manifest.is_some());
                assert!(assets.mcp_config.is_some());
                assert!(assets.hooks_config.is_none());
                assert!(assets.plugin_script.is_none());
                assert!(adapter.supports_continue_resume().is_err());
            }
            Harness::OpenCode => {
                assert!(assets.plugin_manifest.is_none());
                assert!(assets.mcp_config.is_none());
                assert!(assets.hooks_config.is_none());
                assert!(assets.plugin_script.is_some());
                assert!(adapter.supports_continue_resume().is_ok());
            }
        }
        assert!(
            !adapter
                .plan_mux_e2e_staging(Path::new("/run"), Path::new("/work"), "peer-a")
                .is_empty()
        );
    }
}

#[test]
fn launch_and_credential_seams_match_harness_contracts() {
    use crate::core::env::{ENV_CLAUDE_SESSION_ID, ENV_CODEX_THREAD_ID};

    for harness in Harness::ALL {
        let adapter = harness.adapter();
        match harness {
            Harness::Antigravity => {
                assert_eq!(adapter.state_subdir(), "antigravity");
                assert_eq!(adapter.ambient_session_id_env_var(), None);
                assert!(adapter.fresh_launch_scrub_env_vars().is_empty());
                assert!(!adapter.supports_launch_pre_register());
            }
            Harness::ClaudeCode => {
                assert_eq!(adapter.state_subdir(), "secrets");
                assert_eq!(
                    adapter.ambient_session_id_env_var(),
                    Some(ENV_CLAUDE_SESSION_ID)
                );
                assert!(adapter.fresh_launch_scrub_env_vars().is_empty());
                assert!(!adapter.supports_launch_pre_register());
            }
            Harness::Codex => {
                assert_eq!(adapter.state_subdir(), "codex");
                assert_eq!(adapter.ambient_session_id_env_var(), None);
                assert_eq!(
                    adapter.fresh_launch_scrub_env_vars(),
                    &[ENV_CODEX_THREAD_ID]
                );
                assert!(adapter.supports_launch_pre_register());
            }
            Harness::OpenCode => {
                assert_eq!(adapter.state_subdir(), "opencode");
                assert_eq!(adapter.ambient_session_id_env_var(), None);
                assert!(adapter.fresh_launch_scrub_env_vars().is_empty());
                assert!(!adapter.supports_launch_pre_register());
            }
        }
    }
}
