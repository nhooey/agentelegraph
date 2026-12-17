#[allow(unused_imports)]
use std::path::{Path, PathBuf};
#[allow(unused_imports)]
use std::process::{Command, Output};

#[allow(unused_imports)]
use serde_json::Value;

#[allow(unused_imports)]
use crate::support::{
    MuxRunGuard, broker_bin_path, driver_path, fixtures_dir, parse_json_stdout,
    required_tools_present, run_driver, scrub_mux_env,
};

#[test]
fn cli_help_and_usage_validation_follow_long_option_contract() {
    let top_help = run_driver(&["--help"]);
    assert_eq!(top_help.status.code(), Some(0));
    let top_stdout = String::from_utf8_lossy(&top_help.stdout);
    for expected in [
        "plan",
        "observe",
        "apply",
        "verify",
        "teardown",
        "run",
        "--backend",
        "--scenario",
        "--agents",
        "--run-id",
        "--timeout-seconds",
        "--checkpoints",
        "--transport",
        "--workflows",
        "--broker-bin",
        "--state-dir",
        "--keep-temp",
        "--dry-run",
        "--json",
        "--help",
        "0",
        "1",
        "2",
        "3",
    ] {
        assert!(
            top_stdout.contains(expected),
            "top-level --help missing {expected:?}:\n{top_stdout}"
        );
    }

    for subcmd in ["plan", "observe", "apply", "verify", "teardown", "run"] {
        let sub_help = run_driver(&[subcmd, "--help"]);
        assert_eq!(
            sub_help.status.code(),
            Some(0),
            "{subcmd} --help failed: {}",
            String::from_utf8_lossy(&sub_help.stderr)
        );
        let sub_stdout = String::from_utf8_lossy(&sub_help.stdout);
        assert!(
            sub_stdout.contains(&format!("agentelegraph-mux-e2e {subcmd}")),
            "{subcmd} --help missing subcommand header:\n{sub_stdout}"
        );
    }

    let bad_cases: &[&[&str]] = &[
        &["-h"],
        &["-j"],
        &["plan", "-b", "tmux"],
        &["--unknown-flag"],
        &["--backend", "screen"],
        &["--scenario", "bogus"],
        &["--timeout-seconds", "0"],
        &["--agents", "peer-alpha"],
        &["--scenario", "live", "--agents", "agy,unknown-cli"],
        &["--run-id", "../escape"],
        &["--checkpoints", "5m,1m"],
        &["--checkpoints", "0s"],
        &["--checkpoints", "abc"],
        &["--checkpoints", "1s,1s"],
        &["--checkpoints", "60s,1m"],
        &["--checkpoints", "1s,"],
        &["--checkpoints", ",1s"],
        &["--checkpoints", "-5s"],
        &["--checkpoints", "10"],
        &["--transport", "bogus"],
        &["--workflows", ""],
        &["--workflows", "bogus"],
        &["--workflows", "core,"],
        &["--workflows", ",core"],
        &["--workflows", "core,,restart"],
        &["unexpected-positional"],
    ];

    for args in bad_cases {
        let out = run_driver(args);
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected usage exit code 2 for {args:?}, got {:?}; stdout={}, stderr={}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn plan_and_dry_run_emit_declarative_graph_without_side_effects() {
    let temp = tempfile::tempdir().unwrap();
    let state_dir = temp.path().to_str().unwrap();

    let tmux_plan_out = run_driver(&[
        "plan",
        "--backend",
        "tmux",
        "--scenario",
        "mock",
        "--run-id",
        "plan-tmux-01",
        "--state-dir",
        state_dir,
        "--json",
    ]);
    let tmux_plan = parse_json_stdout(&tmux_plan_out, "tmux plan");
    assert_eq!(tmux_plan["run_id"], "plan-tmux-01");
    assert_eq!(tmux_plan["backend"], "tmux");
    assert_eq!(tmux_plan["transport"], "stdio-proxy");
    assert_eq!(tmux_plan["workflows"], serde_json::json!(["core"]));
    assert_eq!(tmux_plan["summary"]["converged"], false);
    assert_eq!(tmux_plan["summary"]["total_ops"], 8);
    assert_eq!(tmux_plan["summary"]["pending_ops"], 8);

    let ops = tmux_plan["operations"].as_array().unwrap();
    for op in ops {
        assert!(!op["precondition"].as_str().unwrap().is_empty());
        assert!(!op["postcondition"].as_str().unwrap().is_empty());
        assert_eq!(op["status"], "pending");
    }

    let live_plan_out = run_driver(&[
        "plan",
        "--backend",
        "tmux",
        "--scenario",
        "live",
        "--agents",
        "agy,claude",
        "--checkpoints",
        "10s,1m",
        "--transport",
        "direct-http",
        "--workflows",
        "all",
        "--run-id",
        "plan-live-01",
        "--state-dir",
        state_dir,
        "--json",
    ]);
    let live_plan = parse_json_stdout(&live_plan_out, "tmux live plan");
    assert_eq!(live_plan["backend"], "tmux");
    assert_eq!(live_plan["scenario"], "live");
    assert_eq!(live_plan["transport"], "direct-http");
    assert_eq!(
        live_plan["workflows"],
        serde_json::json!(["core", "sync-reply", "restart", "continue"])
    );
    assert_eq!(
        live_plan["checkpoints"],
        serde_json::json!([
            {"label": "10s", "seconds": 10},
            {"label": "1m", "seconds": 60}
        ])
    );
    assert_eq!(
        live_plan["operations"][1]["target"],
        "tmux:agentelegraph-e2e-plan-live-01"
    );

    // Default --scenario live without --agents plans all 4 supported harnesses (4 base + 4*2 peer ops = 12).
    let live_default_plan_out = run_driver(&[
        "plan",
        "--backend",
        "tmux",
        "--scenario",
        "live",
        "--run-id",
        "plan-live-all4",
        "--state-dir",
        state_dir,
        "--json",
    ]);
    let live_default_plan =
        parse_json_stdout(&live_default_plan_out, "live default 4-harness plan");
    assert_eq!(live_default_plan["summary"]["total_ops"], 12);

    let dry_run_out = run_driver(&[
        "run",
        "--backend",
        "tmux",
        "--scenario",
        "mock",
        "--run-id",
        "dry-run-01",
        "--state-dir",
        state_dir,
        "--dry-run",
    ]);
    assert_eq!(dry_run_out.status.code(), Some(0));

    // Neither plan nor --dry-run may create run directories under state_dir.
    assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
}
