#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;

use agentelegraph::core::Harness;
use serde_json::{Value, json};

use crate::cli::{
    Backend, CommandKind, PeerHarness, PeerInput, RunConfig, Scenario, TransportArg, WorkflowSet,
};
use crate::state::compute_desired_spec;

use super::config::{
    codex_mcp_config_override, peer_xdg_cache_dir, peer_xdg_state_dir, rewrite_hooks_json,
    rewrite_hooks_str,
};
use super::peers::build_peer_command_with_paths;

fn sample_live_cfg(run_dir: &Path, transport: TransportArg) -> RunConfig {
    RunConfig {
        command: CommandKind::Run,
        backend: Backend::Tmux,
        scenario: Scenario::Live,
        transport,
        workflows: WorkflowSet::core_only(),
        run_id: "unit-01".to_owned(),
        timeout_seconds: 30,
        checkpoints: Vec::new(),
        checkpoints_raw: String::new(),
        peers: vec![
            PeerInput {
                role: "peer-alpha".to_owned(),
                harness: PeerHarness::Live(Harness::Antigravity),
                vendor: "antigravity".to_owned(),
            },
            PeerInput {
                role: "peer-beta".to_owned(),
                harness: PeerHarness::Live(Harness::ClaudeCode),
                vendor: "claude-code".to_owned(),
            },
            PeerInput {
                role: "peer-gamma".to_owned(),
                harness: PeerHarness::Live(Harness::Codex),
                vendor: "codex".to_owned(),
            },
            PeerInput {
                role: "peer-delta".to_owned(),
                harness: PeerHarness::Live(Harness::OpenCode),
                vendor: "opencode".to_owned(),
            },
        ],
        broker_bin_opt: Some("/opt/bin/agentelegraph".to_owned()),
        run_dir: run_dir.to_path_buf(),
        keep_temp: false,
        dry_run: false,
        json: false,
    }
}

#[test]
fn rewrite_hooks_json_rewrites_agentelegraph_hook_commands_only() {
    let input = json!({
        "hooks": {
            "SessionStart": [{
                "hooks": [
                    { "command": "agentelegraph hook claude-session-start" },
                    { "command": "other-tool run" }
                ]
            }]
        }
    });
    let out = rewrite_hooks_json(input, "'/opt/bin/agentelegraph' hook");
    assert_eq!(
        out["hooks"]["SessionStart"][0]["hooks"][0]["command"],
        "'/opt/bin/agentelegraph' hook claude-session-start"
    );
    assert_eq!(
        out["hooks"]["SessionStart"][0]["hooks"][1]["command"],
        "other-tool run"
    );
}

#[test]
fn rewrite_hooks_str_quotes_broker_bin_via_format_shell_command() {
    let raw = r#"{"hooks":{"SessionStart":[{"hooks":[{"command":"agentelegraph hook claude-session-start"}]}]}}"#;
    let plain: Value =
        serde_json::from_str(&rewrite_hooks_str(raw, "/opt/bin/agentelegraph").unwrap()).unwrap();
    assert_eq!(
        plain["hooks"]["SessionStart"][0]["hooks"][0]["command"],
        "/opt/bin/agentelegraph hook claude-session-start"
    );

    let spaced: Value =
        serde_json::from_str(&rewrite_hooks_str(raw, "/opt/my bin/ag's/agentelegraph").unwrap())
            .unwrap();
    let cmd = spaced["hooks"]["SessionStart"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    assert_eq!(
        shlex::split(cmd),
        Some(vec![
            "/opt/my bin/ag's/agentelegraph".to_owned(),
            "hook".to_owned(),
            "claude-session-start".to_owned(),
        ])
    );
}

#[test]
fn rewrite_hooks_str_preserves_antigravity_top_level_group_and_rewrites_all_events() {
    let raw = Harness::Antigravity
        .adapter()
        .plugin_assets()
        .hooks_config
        .expect("antigravity hooks.json embedded")
        .contents;
    let rewritten: Value =
        serde_json::from_str(&rewrite_hooks_str(raw, "/opt/bin/agentelegraph").unwrap()).unwrap();
    assert!(rewritten.get("hooks").is_none());
    let group = &rewritten["agentelegraph"];
    for event in ["SessionStart", "PreInvocation", "PostInvocation", "Stop"] {
        assert!(
            group[event][0]["command"]
                .as_str()
                .unwrap()
                .starts_with("/opt/bin/agentelegraph hook ")
        );
    }
    for event in ["PreToolUse", "PostToolUse"] {
        assert!(
            group[event][0]["hooks"][0]["command"]
                .as_str()
                .unwrap()
                .starts_with("/opt/bin/agentelegraph hook ")
        );
    }
}

#[test]
fn codex_mcp_config_override_supports_stdio_proxy_and_direct_http() {
    let stdio = codex_mcp_config_override(
        TransportArg::StdioProxy,
        "/opt/bin/agentelegraph",
        "http://127.0.0.1:8123/mcp",
    )
    .unwrap();
    assert_eq!(
        stdio,
        r#"mcp_servers.agentelegraph={command="/opt/bin/agentelegraph",args=["mcp-proxy","--port","8123"]}"#
    );

    let direct = codex_mcp_config_override(
        TransportArg::DirectHttp,
        "/opt/bin/agentelegraph",
        "http://127.0.0.1:8123/mcp",
    )
    .unwrap();
    assert_eq!(
        direct,
        r#"mcp_servers.agentelegraph.url="http://127.0.0.1:8123/mcp""#
    );
}

#[test]
fn build_peer_command_isolates_xdg_sets_agy_wrapped_and_supports_continue_resume() {
    let temp = tempfile::tempdir().unwrap();
    let run_dir = temp.path().join("agentelegraph-e2e-unit-01");
    std::fs::create_dir_all(run_dir.join("config")).unwrap();
    agentelegraph::util::fs::write_atomic(
        &run_dir.join("config/opencode-peer-delta.json"),
        br#"{"mcp":{"agentelegraph":{"type":"remote","url":"http://127.0.0.1:8123/mcp","enabled":true}}}"#,
    )
    .unwrap();

    let cfg = sample_live_cfg(&run_dir, TransportArg::StdioProxy);
    let desired = compute_desired_spec(&cfg, Path::new("/opt/bin/agentelegraph"));
    let driver_exe = Path::new("/opt/bin/agentelegraph-mux-e2e");

    // agy initial launch: isolates XDG_STATE_HOME & XDG_CACHE_HOME, sets AGY_WRAPPED=1, passes --name.
    let agy_init = build_peer_command_with_paths(
        &cfg,
        &desired.peers[0],
        driver_exe,
        "/opt/bin/agentelegraph",
        8123,
        Some("/opt/bin/agy"),
        false,
    )
    .unwrap();
    assert!(agy_init.iter().any(|a| a == "AGY_WRAPPED=1"));
    assert!(agy_init.iter().any(|a| a
        == &format!(
            "XDG_STATE_HOME={}",
            peer_xdg_state_dir(&run_dir, "peer-alpha").display()
        )));
    assert!(agy_init.iter().any(|a| a
        == &format!(
            "XDG_CACHE_HOME={}",
            peer_xdg_cache_dir(&run_dir, "peer-alpha").display()
        )));
    assert!(agy_init.iter().any(|a| a == "--name"));
    assert!(!agy_init.iter().any(|a| a == "--continue"));

    // agy --continue resume: omits --name and passes --continue after --.
    let agy_resume = build_peer_command_with_paths(
        &cfg,
        &desired.peers[0],
        driver_exe,
        "/opt/bin/agentelegraph",
        8123,
        Some("/opt/bin/agy"),
        true,
    )
    .unwrap();
    assert!(agy_resume.iter().any(|a| a == "AGY_WRAPPED=1"));
    assert!(!agy_resume.iter().any(|a| a == "--name"));
    assert!(agy_resume.iter().any(|a| a == "--continue"));
    assert!(
        agy_resume
            .iter()
            .any(|a| a.ends_with("logs/agy-peer-alpha-resume.log"))
    );
    assert!(
        agy_init
            .iter()
            .any(|a| a.starts_with("AGENTELEGRAPH_REGISTER_TIMING_DIR="))
    );
    assert!(
        agy_init
            .iter()
            .any(|a| a.starts_with(&format!("PATH={}", run_dir.join("bin").display())))
    );

    // claude & opencode --continue resume: isolate XDG, omit --name, pass --continue.
    for (idx, bin) in [(1, "/opt/bin/claude"), (3, "/opt/bin/opencode")] {
        let cmd = build_peer_command_with_paths(
            &cfg,
            &desired.peers[idx],
            driver_exe,
            "/opt/bin/agentelegraph",
            8123,
            Some(bin),
            true,
        )
        .unwrap();
        assert!(!cmd.iter().any(|a| a == "--name"));
        assert!(cmd.iter().any(|a| a == "--continue"));
        assert!(cmd.iter().any(|a| a.starts_with("XDG_STATE_HOME=")));
        assert!(cmd.iter().any(|a| a.starts_with("XDG_CACHE_HOME=")));
    }

    // codex --continue resume is explicitly unsupported.
    assert!(
        build_peer_command_with_paths(
            &cfg,
            &desired.peers[2],
            driver_exe,
            "/opt/bin/agentelegraph",
            8123,
            Some("/opt/bin/codex"),
            true,
        )
        .is_err()
    );

    // grok fresh and --continue resume isolate GROK_HOME and pass --yolo / --continue.
    let mut grok_cfg = sample_live_cfg(&run_dir, TransportArg::StdioProxy);
    grok_cfg.peers = vec![
        PeerInput {
            role: "peer-alpha".to_owned(),
            harness: PeerHarness::Live(Harness::Grok),
            vendor: "grok".to_owned(),
        },
        PeerInput {
            role: "peer-beta".to_owned(),
            harness: PeerHarness::Live(Harness::ClaudeCode),
            vendor: "claude-code".to_owned(),
        },
    ];
    let grok_desired = compute_desired_spec(&grok_cfg, Path::new("/opt/bin/agentelegraph"));
    let grok_init = build_peer_command_with_paths(
        &grok_cfg,
        &grok_desired.peers[0],
        driver_exe,
        "/opt/bin/agentelegraph",
        8123,
        Some("/opt/bin/grok"),
        false,
    )
    .unwrap();
    assert!(grok_init.iter().any(|a| a
        == &format!(
            "GROK_HOME={}",
            run_dir.join("grok-home-peer-alpha").display()
        )));
    assert!(grok_init.iter().any(|a| a == "--name"));
    assert!(grok_init.iter().any(|a| a == "--yolo"));
    assert!(!grok_init.iter().any(|a| a == "--continue"));

    let grok_resume = build_peer_command_with_paths(
        &grok_cfg,
        &grok_desired.peers[0],
        driver_exe,
        "/opt/bin/agentelegraph",
        8123,
        Some("/opt/bin/grok"),
        true,
    )
    .unwrap();
    assert!(grok_resume.iter().any(|a| a
        == &format!(
            "GROK_HOME={}",
            run_dir.join("grok-home-peer-alpha").display()
        )));
    assert!(!grok_resume.iter().any(|a| a == "--name"));
    assert!(grok_resume.iter().any(|a| a == "--continue"));
    assert!(grok_resume.iter().any(|a| a == "--yolo"));
}
