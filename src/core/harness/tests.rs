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
    assert_eq!(Harness::parse("grok"), Some(Harness::Grok));
    assert_eq!(Harness::parse("grok-cli"), Some(Harness::Grok));
    assert_eq!(Harness::parse("grok-build"), Some(Harness::Grok));
    assert_eq!(Harness::parse("XAI"), Some(Harness::Grok));
    assert_eq!(Harness::parse("open-code"), Some(Harness::OpenCode));
    assert_eq!(Harness::parse("custom-agent"), None);
}

#[test]
fn capabilities_and_channel_defaults_match_harness_contracts() {
    assert!(Harness::ClaudeCode.default_supports_claude_channel());
    assert!(!Harness::Antigravity.default_supports_claude_channel());
    assert!(!Harness::Codex.default_supports_claude_channel());
    assert!(!Harness::Grok.default_supports_claude_channel());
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
    assert_eq!(
        Harness::Grok.display_capability(),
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
            Harness::Grok => {
                let manifest = assets.plugin_manifest.expect("grok plugin.json embedded");
                assert_eq!(manifest.repo_relative_path, "plugins/grok/plugin.json");
                let parsed_manifest: serde_json::Value =
                    serde_json::from_str(manifest.contents).unwrap();
                assert_eq!(
                    parsed_manifest["$schema"],
                    "https://agent-plugins.org/schemas/1.1.0/plugin.schema.json"
                );
                assert_eq!(parsed_manifest["name"], "agentelegraph");

                let mcp = assets.mcp_config.expect("grok mcp.json embedded");
                assert_eq!(mcp.repo_relative_path, "plugins/grok/mcp.json");
                let parsed_mcp: serde_json::Value = serde_json::from_str(mcp.contents).unwrap();
                assert_eq!(
                    parsed_mcp["$schema"],
                    "https://agent-plugins.org/schemas/1.1.0/mcp.schema.json"
                );
                assert_eq!(parsed_mcp["mcpServers"]["agentelegraph"]["type"], "stdio");
                assert_eq!(
                    parsed_mcp["mcpServers"]["agentelegraph"]["command"],
                    "agentelegraph"
                );
                assert_eq!(
                    parsed_mcp["mcpServers"]["agentelegraph"]["args"],
                    serde_json::json!(["mcp-proxy"])
                );

                assert!(assets.hooks_config.is_none());
                assert!(assets.sidecar_config.is_none());
                assert!(assets.plugin_script.is_none());
                assert!(adapter.supports_continue_resume().is_ok());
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
    use crate::core::env::{ENV_CLAUDE_SESSION_ID, ENV_CODEX_THREAD_ID, ENV_GROK_SESSION_ID};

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
            Harness::Grok => {
                assert_eq!(adapter.state_subdir(), "grok");
                assert_eq!(
                    adapter.ambient_session_id_env_var(),
                    Some(ENV_GROK_SESSION_ID)
                );
                assert_eq!(
                    adapter.fresh_launch_scrub_env_vars(),
                    &[ENV_GROK_SESSION_ID]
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

#[test]
fn grok_adapter_builds_headless_live_test_and_mux_e2e_plans() {
    use crate::core::env::ENV_GROK_HOME;

    let adapter = Harness::Grok.adapter();
    assert_eq!(adapter.live_test_session_id(), "grok-test");

    let root = Path::new("/tmp/live-root");
    let workdir = Path::new("/tmp/live-root/work-grok");
    let fresh = adapter
        .build_live_headless_invocation(&LiveHeadlessInput {
            root,
            workdir,
            mcp_url: "http://127.0.0.1:7337/mcp",
            prompt: "relay hello",
            timeout_seconds: 120,
            keep_unarchived_for_continue: true,
            resume_continue: false,
        })
        .unwrap();
    assert_eq!(
        fresh.extra_env,
        vec![(
            ENV_GROK_HOME.to_owned(),
            "/tmp/live-root/grok-home".to_owned()
        )]
    );
    assert_eq!(
        fresh.args,
        vec!["--yolo", "--output-format", "plain", "-p", "relay hello",]
    );
    assert_eq!(fresh.staged_files.len(), 2);
    assert!(
        fresh.staged_files.iter().any(|(p, _)| p
            == &PathBuf::from("/tmp/live-root/grok-home/plugins/agentelegraph/plugin.json"))
    );
    let (_, mcp_raw) = fresh
        .staged_files
        .iter()
        .find(|(p, _)| {
            p == &PathBuf::from("/tmp/live-root/grok-home/plugins/agentelegraph/mcp.json")
        })
        .unwrap();
    let mcp_json: serde_json::Value = serde_json::from_str(mcp_raw).unwrap();
    assert_eq!(
        mcp_json["$schema"],
        "https://agent-plugins.org/schemas/1.1.0/mcp.schema.json"
    );
    assert_eq!(
        mcp_json["mcpServers"]["agentelegraph"]["type"],
        "streamable-http"
    );
    assert_eq!(
        mcp_json["mcpServers"]["agentelegraph"]["url"],
        "http://127.0.0.1:7337/mcp"
    );

    let resumed = adapter
        .build_live_headless_invocation(&LiveHeadlessInput {
            root,
            workdir,
            mcp_url: "http://127.0.0.1:7337/mcp",
            prompt: "continue hello",
            timeout_seconds: 120,
            keep_unarchived_for_continue: true,
            resume_continue: true,
        })
        .unwrap();
    assert!(resumed.staged_files.is_empty());
    assert_eq!(resumed.extra_env, fresh.extra_env);
    assert_eq!(
        resumed.args,
        vec![
            "--continue",
            "--yolo",
            "--output-format",
            "plain",
            "-p",
            "continue hello",
        ]
    );

    let staged = adapter.plan_mux_e2e_staging(Path::new("/run"), Path::new("/work"), "peer-a");
    assert_eq!(staged.len(), 3);
    assert_eq!(
        staged[0].destination,
        PathBuf::from("/run/grok-home-peer-a/plugins/agentelegraph/plugin.json")
    );
    assert_eq!(
        staged[1].destination,
        PathBuf::from("/run/grok-home-peer-a/plugins/agentelegraph/mcp.json")
    );
    assert!(matches!(
        staged[1].kind,
        MuxE2eStagedAssetKind::RenderedMcp {
            schema: McpConfigSchema::AgentPluginsV1,
            ..
        }
    ));
    assert_eq!(
        staged[2].destination,
        PathBuf::from("/run/grok-home-peer-a/plugins/agentelegraph/skills/agentelegraph/SKILL.md")
    );

    let frag_fresh = adapter
        .build_mux_e2e_launch_fragment(&MuxE2eLaunchInput {
            run_dir: Path::new("/run"),
            work_dir: Path::new("/work"),
            role: "peer-a",
            resume: false,
            codex_mcp_override: None,
            opencode_compact_config: None,
        })
        .unwrap();
    assert_eq!(
        frag_fresh.extra_env,
        vec![(ENV_GROK_HOME.to_owned(), "/run/grok-home-peer-a".to_owned())]
    );
    assert_eq!(frag_fresh.trailing_args, vec!["--yolo"]);

    let frag_resume = adapter
        .build_mux_e2e_launch_fragment(&MuxE2eLaunchInput {
            run_dir: Path::new("/run"),
            work_dir: Path::new("/work"),
            role: "peer-a",
            resume: true,
            codex_mcp_override: None,
            opencode_compact_config: None,
        })
        .unwrap();
    assert_eq!(frag_resume.extra_env, frag_fresh.extra_env);
    assert_eq!(frag_resume.trailing_args, vec!["--continue", "--yolo"]);
}
