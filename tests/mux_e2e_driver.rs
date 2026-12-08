#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn fixtures_dir() -> PathBuf {
    repo_root().join("tests").join("fixtures")
}

fn driver_path() -> PathBuf {
    repo_root().join("tools").join("agentelegraph-mux-e2e")
}

fn broker_bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_agentelegraph")
}

/// Multiplexer environment variables scrubbed from spawned test processes so
/// running `cargo test` inside a live `cmux` or `tmux` session never renames
/// or mutates the developer's active tab or window.
const SCRUBBED_MUX_ENV_VARS: [&str; 6] = [
    "CMUX_SURFACE_ID",
    "CMUX_WORKSPACE_ID",
    "CMUX_TAB_ID",
    "CMUX_SOCKET_PATH",
    "TMUX",
    "TMUX_PANE",
];

const ENV_LAUNCH_SYNC_MUX_TITLE: &str = "AGENTELEGRAPH_LAUNCH_SYNC_MUX_TITLE";

fn scrub_mux_env(cmd: &mut Command) -> &mut Command {
    for key in SCRUBBED_MUX_ENV_VARS {
        cmd.env_remove(key);
    }
    cmd.env(ENV_LAUNCH_SYNC_MUX_TITLE, "false")
}

fn run_driver(args: &[&str]) -> Output {
    let mut cmd = Command::new(driver_path());
    scrub_mux_env(&mut cmd)
        .args(args)
        .output()
        .expect("failed to execute tools/agentelegraph-mux-e2e")
}

fn parse_json_stdout(output: &Output, label: &str) -> Value {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "{label} failed (status={:?})\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status
    );
    serde_json::from_str(&stdout).unwrap_or_else(|err| {
        panic!("{label} emitted invalid JSON: {err}\nstdout:\n{stdout}\nstderr:\n{stderr}")
    })
}

fn required_tools_present() -> bool {
    ["tmux", "jq", "curl", "python3", "sqlite3", "git"]
        .iter()
        .all(|tool| {
            Command::new("sh")
                .args(["-c", &format!("command -v {tool} >/dev/null 2>&1")])
                .status()
                .is_ok_and(|s| s.success())
        })
}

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
    assert_eq!(tmux_plan["summary"]["converged"], false);
    assert_eq!(tmux_plan["summary"]["total_ops"], 8);
    assert_eq!(tmux_plan["summary"]["pending_ops"], 8);

    let ops = tmux_plan["operations"].as_array().unwrap();
    for op in ops {
        assert!(!op["precondition"].as_str().unwrap().is_empty());
        assert!(!op["postcondition"].as_str().unwrap().is_empty());
        assert_eq!(op["status"], "pending");
    }

    let cmux_plan_out = run_driver(&[
        "plan",
        "--backend",
        "cmux",
        "--scenario",
        "live",
        "--agents",
        "agy,claude",
        "--checkpoints",
        "10s,1m",
        "--run-id",
        "plan-cmux-01",
        "--state-dir",
        state_dir,
        "--json",
    ]);
    let cmux_plan = parse_json_stdout(&cmux_plan_out, "cmux live plan");
    assert_eq!(cmux_plan["backend"], "cmux");
    assert_eq!(cmux_plan["scenario"], "live");
    assert_eq!(
        cmux_plan["checkpoints"],
        serde_json::json!([
            {"label": "10s", "seconds": 10},
            {"label": "1m", "seconds": 60}
        ])
    );
    assert_eq!(
        cmux_plan["operations"][1]["target"],
        "cmux:agentelegraph-e2e (plan-cmux-01)"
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

#[test]
fn python_mcp_client_and_mock_peer_pure_helpers_pass() {
    let lib_dir = repo_root().join("tools").join("lib");
    let test_script = fixtures_dir().join("mux/test_mcp_client_and_mock_peer.py");

    let out = Command::new("python3")
        .arg(&test_script)
        .arg(&lib_dir)
        .output()
        .expect("failed to invoke python3");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("PY_UNIT_OK"),
        "python unit checks failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn cmux_backend_adapter_scopes_operations_and_teardown_to_run_workspace_only() {
    let temp = tempfile::tempdir().unwrap();
    let fake_bin = temp.path().join("bin");
    let run_dir = temp.path().join("agentelegraph-e2e-cmux-shim");
    let live_run_dir = temp.path().join("agentelegraph-e2e-cmux-live-01");
    let state_file = temp.path().join("cmux-fake-server.json");
    std::fs::create_dir_all(&fake_bin).unwrap();
    std::fs::create_dir_all(&run_dir).unwrap();
    std::fs::create_dir_all(&live_run_dir).unwrap();

    // Guaranteed-dead PID from an already-exited child process to trigger pane repair.
    let mut dead_child = Command::new("true").spawn().unwrap();
    let dead_pid = dead_child.id();
    let dead_status = dead_child.wait().unwrap();
    assert!(dead_status.success());

    // Seed fake cmux state with a pre-existing user workspace that MUST NEVER be touched.
    std::fs::write(
        &state_file,
        serde_json::json!({
            "next_id": 2,
            "commands": [],
            "workspaces": [
                {
                    "id": "USER-PREEXISTING-WS",
                    "ref": "workspace:1",
                    "title": "User Main Session",
                    "description": null,
                    "panes": [
                        {
                            "ref": "pane:1",
                            "surfaces": [
                                {
                                    "ref": "surface:1",
                                    "pane_ref": "pane:1",
                                    "title": "editor",
                                    "tty": "ttys001",
                                    "type": "terminal"
                                }
                            ]
                        }
                    ]
                }
            ]
        })
        .to_string(),
    )
    .unwrap();

    let cmux_shim_path = fake_bin.join("cmux");
    std::fs::copy(fixtures_dir().join("mux/fake_cmux.py"), &cmux_shim_path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // u=rwx,go=rx
        std::fs::set_permissions(&cmux_shim_path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let lib_dir = repo_root().join("tools").join("lib");
    let test_script = fixtures_dir().join("mux/test_cmux_adapter.sh");

    let mut cmd = Command::new("bash");
    let out = scrub_mux_env(&mut cmd)
        .arg(&test_script)
        .env("FAKE_BIN", &fake_bin)
        .env("LIB_DIR", &lib_dir)
        .env("RUN_DIR", &run_dir)
        .env("LIVE_RUN_DIR", &live_run_dir)
        .env("DEAD_PID", dead_pid.to_string())
        .env("FAKE_CMUX_STATE", &state_file)
        .output()
        .expect("failed to execute cmux shim test");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("CMUX_SHIM_OK"),
        "cmux shim test failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    let final_state: Value =
        serde_json::from_str(&std::fs::read_to_string(&state_file).unwrap()).unwrap();
    let commands = final_state["commands"].as_array().unwrap();
    let new_pane_count = commands.iter().filter(|c| c["cmd"] == "new-pane").count();
    assert_eq!(
        new_pane_count, 1,
        "dead-pane repair must not call new-pane again; commands={commands:?}"
    );
    assert!(
        commands.iter().any(|c| {
            c["cmd"] == "respawn-pane"
                && c["args"].as_array().unwrap().iter().any(|arg| {
                    arg.as_str()
                        .is_some_and(|s| s.contains("peer-alpha-repaired"))
                })
        }),
        "expected respawn-pane for peer-alpha repair; commands={commands:?}"
    );
    let remaining_workspaces = final_state["workspaces"].as_array().unwrap();
    assert_eq!(remaining_workspaces.len(), 1);
    assert_eq!(remaining_workspaces[0]["id"], "USER-PREEXISTING-WS");
}

struct MuxRunGuard {
    run_id: String,
    state_dir: String,
    active: bool,
}

impl Drop for MuxRunGuard {
    fn drop(&mut self) {
        if self.active {
            let mut cmd = Command::new(driver_path());
            let _ = scrub_mux_env(&mut cmd)
                .args([
                    "teardown",
                    "--backend",
                    "tmux",
                    "--run-id",
                    &self.run_id,
                    "--state-dir",
                    &self.state_dir,
                ])
                .output();
        }
    }
}

#[test]
fn tmux_mock_apply_idempotency_verify_and_teardown_succeed_offline() {
    assert!(
        required_tools_present(),
        "required test tools (tmux, jq, curl, python3, sqlite3, git) must be on PATH"
    );

    let temp = tempfile::tempdir().unwrap();
    let state_dir = temp.path().to_str().unwrap();
    let run_id = "rust-e2e-step";
    let broker_bin = broker_bin_path();
    let mut guard = MuxRunGuard {
        run_id: run_id.to_owned(),
        state_dir: state_dir.to_owned(),
        active: true,
    };

    // 1. Initial plan shows 8 pending ops.
    let plan1 = parse_json_stdout(
        &run_driver(&[
            "plan",
            "--backend",
            "tmux",
            "--scenario",
            "mock",
            "--run-id",
            run_id,
            "--state-dir",
            state_dir,
            "--broker-bin",
            broker_bin,
            "--json",
        ]),
        "initial plan",
    );
    assert_eq!(plan1["summary"]["converged"], false);
    assert_eq!(plan1["summary"]["pending_ops"], 8);

    // 2. First apply converges all 8 ops.
    let apply1 = parse_json_stdout(
        &run_driver(&[
            "apply",
            "--backend",
            "tmux",
            "--scenario",
            "mock",
            "--run-id",
            run_id,
            "--state-dir",
            state_dir,
            "--broker-bin",
            broker_bin,
            "--timeout-seconds",
            "30",
            "--json",
        ]),
        "first apply",
    );
    assert_eq!(apply1["converged"], true);
    assert_eq!(apply1["summary"]["pending_ops"], 0);

    // 3. Second apply is a pure idempotent no-op (all operations skipped).
    let apply2 = parse_json_stdout(
        &run_driver(&[
            "apply",
            "--backend",
            "tmux",
            "--scenario",
            "mock",
            "--run-id",
            run_id,
            "--state-dir",
            state_dir,
            "--broker-bin",
            broker_bin,
            "--timeout-seconds",
            "30",
            "--json",
        ]),
        "second apply",
    );
    assert_eq!(apply2["converged"], true);
    for op in apply2["operations"].as_array().unwrap() {
        assert_eq!(op["outcome"], "skipped", "expected noop skip for {op}");
    }

    // 4. Observe confirms descriptive titles, run-matched PIDs, and HTTP/SQLite registrations.
    let obs = parse_json_stdout(
        &run_driver(&[
            "observe",
            "--backend",
            "tmux",
            "--scenario",
            "mock",
            "--run-id",
            run_id,
            "--state-dir",
            state_dir,
            "--json",
        ]),
        "observe converged",
    );
    assert_eq!(obs["broker"]["healthz_ok"], true);
    assert_eq!(obs["broker"]["pid_alive"], true);
    assert_eq!(obs["mux"]["session_exists"], true);
    let mux_panes = obs["mux"]["panes"].as_array().unwrap();
    let broker_pane = mux_panes
        .iter()
        .find(|p| p["role"] == "broker")
        .expect("broker pane must be observed");
    assert_eq!(obs["broker"]["pid"], broker_pane["pid"]);
    if !obs["broker"]["command"].is_null() {
        assert_eq!(obs["broker"]["pid_matches_run"], true);
    }
    assert_eq!(obs["peers"].as_array().unwrap().len(), 2);
    for peer in obs["peers"].as_array().unwrap() {
        assert_eq!(peer["pane_alive"], true);
        assert_eq!(peer["pid_alive"], true);
        let peer_pane = mux_panes
            .iter()
            .find(|p| p["role"] == peer["role"])
            .expect("peer pane must be observed");
        assert_eq!(peer["pid"], peer_pane["pid"]);
        if !obs["broker"]["command"].is_null() {
            assert_eq!(peer["pid_matches_run"], true);
        }
        assert_eq!(peer["registered_in_http"], true);
        assert_eq!(peer["registered_in_sqlite"], true);
    }

    // 5. Verify exercises MCP endpoint, PTY round-trip, revoke_message, and SQLite rows.
    let verify = parse_json_stdout(
        &run_driver(&[
            "verify",
            "--backend",
            "tmux",
            "--scenario",
            "mock",
            "--run-id",
            run_id,
            "--state-dir",
            state_dir,
            "--timeout-seconds",
            "30",
            "--json",
        ]),
        "verify mock",
    );
    assert_eq!(verify["ok"], true);
    assert_eq!(
        verify["mcp_tools"],
        serde_json::json!([
            "list_sessions",
            "register",
            "revoke_message",
            "send_message",
            "wait_for_message"
        ])
    );
    assert!(verify["message_counts"]["delivered"].as_u64().unwrap() >= 2);
    assert!(verify["message_counts"]["revoked"].as_u64().unwrap() >= 1);

    // 6. Teardown cleans up PIDs, tmux server, and run workspace.
    let teardown = parse_json_stdout(
        &run_driver(&[
            "teardown",
            "--backend",
            "tmux",
            "--run-id",
            run_id,
            "--state-dir",
            state_dir,
            "--json",
        ]),
        "teardown",
    );
    assert_eq!(teardown["ok"], true);
    assert_eq!(teardown["mux_torn_down"], true);
    assert_eq!(teardown["run_dir_removed"], true);
    guard.active = false;

    // 7. Post-teardown observe reports clean zero-residue state.
    let obs_after = parse_json_stdout(
        &run_driver(&[
            "observe",
            "--backend",
            "tmux",
            "--run-id",
            run_id,
            "--state-dir",
            state_dir,
            "--json",
        ]),
        "observe after teardown",
    );
    assert_eq!(obs_after["workspace"]["run_dir_exists"], false);
    assert_eq!(obs_after["mux"]["server_alive"], false);
    assert_eq!(obs_after["broker"]["pid_alive"], false);

    // Dead tmux socket file must also be removed cleanly on teardown.
    let uid_out = Command::new("id")
        .arg("-u")
        .output()
        .expect("resolve current UID");
    assert!(uid_out.status.success());
    let uid = String::from_utf8_lossy(&uid_out.stdout).trim().to_owned();
    let tmux_tmp_dir = std::env::var("TMUX_TMPDIR").unwrap_or_else(|_| "/tmp".to_owned());
    let socket_path = std::path::PathBuf::from(tmux_tmp_dir.trim_end_matches('/'))
        .join(format!("tmux-{uid}"))
        .join(format!("agentelegraph-e2e-{run_id}"));
    assert!(
        socket_path.symlink_metadata().is_err(),
        "stale tmux socket file still present after teardown: {}",
        socket_path.display()
    );
}

#[test]
fn tmux_mock_run_with_keep_temp_stops_mux_and_preserves_artifacts() {
    assert!(
        required_tools_present(),
        "required test tools (tmux, jq, curl, python3, sqlite3, git) must be on PATH"
    );

    let temp = tempfile::tempdir().unwrap();
    let state_dir = temp.path().to_str().unwrap();
    let run_id = "rust-e2e-run";

    let out = run_driver(&[
        "run",
        "--backend",
        "tmux",
        "--scenario",
        "mock",
        "--run-id",
        run_id,
        "--state-dir",
        state_dir,
        "--broker-bin",
        broker_bin_path(),
        "--timeout-seconds",
        "30",
        "--keep-temp",
        "--json",
    ]);
    let report = parse_json_stdout(&out, "run --keep-temp");
    assert_eq!(report["ok"], true);
    assert_eq!(report["verify"]["ok"], true);
    assert_eq!(report["teardown"]["mux_torn_down"], true);
    assert_eq!(report["teardown"]["run_dir_removed"], false);

    let preserved_dir = Path::new(report["teardown"]["run_dir"].as_str().unwrap());
    assert!(preserved_dir.join("broker.sqlite3").is_file());
    assert!(preserved_dir.join("desired.json").is_file());

    let obs_after = parse_json_stdout(
        &run_driver(&[
            "observe",
            "--backend",
            "tmux",
            "--run-id",
            run_id,
            "--state-dir",
            state_dir,
            "--json",
        ]),
        "observe after run --keep-temp",
    );
    assert_eq!(obs_after["mux"]["server_alive"], false);
    assert_eq!(obs_after["broker"]["pid_alive"], false);
}

#[test]
fn tmux_mock_soak_checkpoints_verify_all_four_peers_with_unique_nonces() {
    assert!(
        required_tools_present(),
        "required test tools (tmux, jq, curl, python3, sqlite3, git) must be on PATH"
    );

    let temp = tempfile::tempdir().unwrap();
    let state_dir = temp.path().to_str().unwrap();
    let run_id = "rust-e2e-soak";

    let out = run_driver(&[
        "run",
        "--backend",
        "tmux",
        "--scenario",
        "mock",
        "--agents",
        "peer-agy,peer-claude,peer-codex,peer-opencode",
        "--checkpoints",
        "1s,2s",
        "--run-id",
        run_id,
        "--state-dir",
        state_dir,
        "--broker-bin",
        broker_bin_path(),
        "--timeout-seconds",
        "30",
        "--json",
    ]);

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "soak run failed (status={:?})\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.status
    );

    let events: Vec<Value> = stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str(line).unwrap_or_else(|err| {
                panic!("invalid NDJSON line ({err}): {line:?}\nstdout:\n{stdout}")
            })
        })
        .collect();
    assert_eq!(
        events.len(),
        4,
        "expected 3 checkpoint events + 1 summary event; got {events:?}"
    );

    let expected_labels = ["0s", "1s", "2s"];
    let mut nonces = std::collections::BTreeSet::new();
    let mut prev_delivered = 0u64;
    for (idx, label) in expected_labels.iter().enumerate() {
        let ev = &events[idx];
        assert_eq!(ev["event"], "checkpoint");
        assert_eq!(ev["status"], "pass");
        assert_eq!(ev["ok"], true);
        assert_eq!(ev["checkpoint"], *label);
        assert_eq!(ev["index"], idx as u64);
        assert_eq!(ev["total"], 2);
        assert_eq!(ev["peers_verified"], 4);
        assert_eq!(ev["pairs_verified"], 4);

        let nonce = ev["nonce"].as_str().unwrap();
        assert!(!nonce.is_empty());
        assert!(
            nonces.insert(nonce.to_owned()),
            "expected unique nonce per checkpoint; duplicate {nonce:?}"
        );

        let delivered = ev["message_counts"]["delivered"].as_u64().unwrap();
        assert!(
            delivered >= prev_delivered + 8,
            "expected at least 8 new delivered ring messages at checkpoint {label}, got {delivered} (prev {prev_delivered})"
        );
        prev_delivered = delivered;
    }

    assert!(events[1]["elapsed_seconds"].as_u64().unwrap() >= 1);
    assert!(events[2]["elapsed_seconds"].as_u64().unwrap() >= 2);

    let summary = &events[3];
    assert_eq!(summary["event"], "summary");
    assert_eq!(summary["status"], "pass");
    assert_eq!(summary["ok"], true);
    assert_eq!(summary["exit_code"], 0);
    assert_eq!(summary["checkpoints_passed"], 3);
    assert_eq!(summary["checkpoints_total"], 3);

    let obs_after = parse_json_stdout(
        &run_driver(&[
            "observe",
            "--backend",
            "tmux",
            "--run-id",
            run_id,
            "--state-dir",
            state_dir,
            "--json",
        ]),
        "observe after soak run",
    );
    assert_eq!(obs_after["workspace"]["run_dir_exists"], false);
    assert_eq!(obs_after["mux"]["server_alive"], false);
}

#[test]
fn tmux_mock_bounded_timeout_exits_with_code_3_and_cleans_up() {
    assert!(
        required_tools_present(),
        "required test tools (tmux, jq, curl, python3, sqlite3, git) must be on PATH"
    );

    let temp = tempfile::tempdir().unwrap();
    let state_dir = temp.path().to_str().unwrap();
    let run_id = "rust-e2e-timeout";

    // Stub broker binary that stays alive without binding /healthz so bounded wait times out.
    let stalled_broker = temp.path().join("stalled-broker.sh");
    std::fs::copy(
        fixtures_dir().join("launch/stalled_broker.sh"),
        &stalled_broker,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // u=rwx,go=rx
        std::fs::set_permissions(&stalled_broker, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let out = run_driver(&[
        "run",
        "--backend",
        "tmux",
        "--scenario",
        "mock",
        "--run-id",
        run_id,
        "--state-dir",
        state_dir,
        "--broker-bin",
        stalled_broker.to_str().unwrap(),
        "--timeout-seconds",
        "1",
    ]);

    assert_eq!(
        out.status.code(),
        Some(3),
        "expected bounded timeout exit code 3; stdout={}, stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // EXIT trap must still tear down the tmux server and remove the temporary run dir.
    let obs_after = parse_json_stdout(
        &run_driver(&[
            "observe",
            "--backend",
            "tmux",
            "--run-id",
            run_id,
            "--state-dir",
            state_dir,
            "--json",
        ]),
        "observe after bounded timeout",
    );
    assert_eq!(obs_after["workspace"]["run_dir_exists"], false);
    assert_eq!(obs_after["mux"]["server_alive"], false);
}

#[test]
fn live_verify_rejects_prompt_echo_and_incomplete_tool_lists() {
    let lib_dir = repo_root().join("tools").join("lib");
    let test_script = fixtures_dir().join("mux/test_live_verify.py");

    let out = Command::new("python3")
        .arg(&test_script)
        .arg(lib_dir.to_str().unwrap())
        .output()
        .expect("run live_verify python unit suite");
    assert!(
        out.status.success(),
        "live_verify python tests failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("LIVE_VERIFY_UNIT_OK"));

    // Verify numbered Ink selection prompt regexes match both numbered and plain options.
    let ink_check = Command::new("bash")
        .arg(fixtures_dir().join("mux/test_ink_prompt_regexes.sh"))
        .output()
        .expect("run grep numbered Ink test");
    assert!(
        ink_check.status.success(),
        "numbered Ink grep regex failed: {}",
        String::from_utf8_lossy(&ink_check.stderr)
    );

    // Guard against regressions that echo checked sentinels or tool names into live prompts.
    let reconcile_sh =
        std::fs::read_to_string(repo_root().join("tools").join("lib").join("reconcile.sh"))
            .expect("read tools/lib/reconcile.sh");
    assert!(
        reconcile_sh.contains("([0-9]+\\.[[:space:]]*)?No, exit")
            && reconcile_sh.contains("([0-9]+\\.[[:space:]]*)?Yes"),
        "tools/lib/reconcile.sh must allow numbered Ink selection items in trust/bypass prompts"
    );
    let verify_sh =
        std::fs::read_to_string(repo_root().join("tools").join("lib").join("verify.sh"))
            .expect("read tools/lib/verify.sh");
    let live_branch = verify_sh
        .split("# Live interactive AI CLI verification:")
        .nth(1)
        .expect("live interactive verification branch present in tools/lib/verify.sh");
    for line in live_branch.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("mux_send_line") {
            assert!(
                !trimmed.contains("ACK_TOOLS=")
                    && !trimmed.contains("TOOLS_VISIBLE:")
                    && !trimmed.contains("ROUND_TRIP_DONE=")
                    && !trimmed.contains("PING ${nonce}")
                    && !trimmed.contains("PONG ${nonce}")
                    && !trimmed.contains("list_sessions")
                    && !trimmed.contains("send_message")
                    && !trimmed.contains("revoke_message")
                    && !trimmed.contains("wait_for_message")
                    && !trimmed.contains("register"),
                "live mux_send_line prompt must not contain checked sentinel/tool tokens: {trimmed}"
            );
        }
    }
}

struct TmuxServerGuard {
    socket: String,
    broker_child: Option<std::process::Child>,
}

impl Drop for TmuxServerGuard {
    fn drop(&mut self) {
        let mut cmd = Command::new("tmux");
        let _ = scrub_mux_env(&mut cmd)
            .args(["-L", &self.socket, "kill-server"])
            .output();
        if let Some(ref mut child) = self.broker_child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn parse_sse_or_json_rpc_result(raw: &str) -> Value {
    let trimmed = raw.trim();
    let json_text = if trimmed.starts_with('{') {
        trimmed.to_owned()
    } else {
        trimmed
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(str::trim)
            .rfind(|line| !line.is_empty())
            .unwrap_or(trimmed)
            .to_owned()
    };
    let envelope: Value = serde_json::from_str(&json_text)
        .unwrap_or_else(|err| panic!("invalid JSON-RPC/SSE payload ({err}): {raw:?}"));
    envelope["result"].clone()
}

fn wait_for_file_content(path: &Path, timeout: std::time::Duration) -> String {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Ok(content) = std::fs::read_to_string(path)
            && !content.trim().is_empty()
        {
            return content;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for non-empty file {}",
            path.display()
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn tmux_regressions_cover_all_real_failure_modes() {
    use std::time::{Duration, Instant};

    use agentelegraph::launch::ENV_MCP_READY_FALLBACK_MS;

    assert!(
        required_tools_present(),
        "required test tools (tmux, jq, curl, python3, sqlite3, git) must be on PATH"
    );

    let temp = tempfile::tempdir().unwrap();
    let db_path = temp.path().join("broker.sqlite3");

    // Pick a free loopback port, then start the real `agentelegraph serve` binary on it.
    let probe_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = probe_listener.local_addr().unwrap().port();
    drop(probe_listener);

    let mut broker_cmd = Command::new(broker_bin_path());
    let broker_child = scrub_mux_env(&mut broker_cmd)
        .args([
            "serve",
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--db-path",
            db_path.to_str().unwrap(),
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn real agentelegraph broker");

    let socket = format!("agentelegraph-reg-{}", std::process::id());
    let _guard = TmuxServerGuard {
        socket: socket.clone(),
        broker_child: Some(broker_child),
    };

    let base_url = format!("http://127.0.0.1:{port}");
    let mcp_url = format!("{base_url}/mcp");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // Wait for broker /healthz readiness.
    let health_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(resp) = http.get(format!("{base_url}/healthz")).send().await
            && resp.status().is_success()
        {
            break;
        }
        assert!(
            Instant::now() < health_deadline,
            "real broker did not become healthy at {base_url}/healthz"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Helper: open a Streamable HTTP MCP session against the live broker.
    let open_mcp_session = |client_name: &str| {
        let http = http.clone();
        let mcp_url = mcp_url.clone();
        let client_name = client_name.to_owned();
        async move {
            let init = http
                .post(&mcp_url)
                .header("Accept", "application/json, text/event-stream")
                .header("Content-Type", "application/json")
                .json(&serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "initialize",
                    "params": {
                        "protocolVersion": "2025-03-26",
                        "capabilities": {},
                        "clientInfo": { "name": client_name, "version": "1.0.0" }
                    }
                }))
                .send()
                .await
                .unwrap();
            assert!(init.status().is_success());
            let sid = init
                .headers()
                .get("mcp-session-id")
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned();
            let _ = init.text().await.unwrap();

            let notif = http
                .post(&mcp_url)
                .header("Accept", "application/json, text/event-stream")
                .header("Content-Type", "application/json")
                .header("Mcp-Session-Id", &sid)
                .json(&serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/initialized"
                }))
                .send()
                .await
                .unwrap();
            assert!(notif.status().is_success());
            sid
        }
    };

    // -------------------------------------------------------------------------
    // 1. Dropped/bloated MCP tools (PR #39): all 5 tools with compact Draft 2020-12 schemas.
    // -------------------------------------------------------------------------
    let schema_sid = open_mcp_session("schema-check").await;
    let tools_raw = http
        .post(&mcp_url)
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .header("Mcp-Session-Id", &schema_sid)
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let tools_result = parse_sse_or_json_rpc_result(&tools_raw);
    let tools = tools_result["tools"].as_array().unwrap();
    let mut tool_names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    tool_names.sort_unstable();
    assert_eq!(
        tool_names,
        vec![
            "list_sessions",
            "register",
            "revoke_message",
            "send_message",
            "wait_for_message"
        ]
    );
    for tool in tools {
        let schema = &tool["inputSchema"];
        assert_eq!(
            schema["$schema"], "https://json-schema.org/draft/2020-12/schema",
            "tool {} must emit Draft 2020-12 schema",
            tool["name"]
        );
        let schema_str = serde_json::to_string(schema).unwrap();
        assert!(
            !schema_str.contains("\"$defs\"")
                && !schema_str.contains("\"$ref\"")
                && !schema_str.contains("\"anyOf\"")
                && !schema_str.contains("\"oneOf\""),
            "tool {} schema must stay flat and compact without $defs/$ref/anyOf/oneOf: {schema_str}",
            tool["name"]
        );
    }

    // Boot an isolated tmux session for real-TTY pane tests.
    let mut tmux_init_cmd = Command::new("tmux");
    let tmux_init = scrub_mux_env(&mut tmux_init_cmd)
        .args([
            "-L",
            &socket,
            "new-session",
            "-d",
            "-s",
            "reg",
            "-x",
            "120",
            "-y",
            "30",
            "sleep 60",
        ])
        .output()
        .expect("start isolated tmux server");
    assert!(
        tmux_init.status.success(),
        "tmux new-session failed: {}",
        String::from_utf8_lossy(&tmux_init.stderr)
    );

    // Helper: run a shell command in a dedicated real tmux pane and wait for its exit code.
    let run_in_tmux_pane = |label: &str, cmd_str: &str, exit_file: &Path| {
        let wrapped = format!(
            "unset CMUX_SURFACE_ID CMUX_WORKSPACE_ID CMUX_TAB_ID CMUX_SOCKET_PATH; export {ENV_LAUNCH_SYNC_MUX_TITLE}=false; {cmd_str}; printf '%s\\n' \"$?\" > {}",
            exit_file.display()
        );
        let mut pane_cmd = Command::new("tmux");
        let out = scrub_mux_env(&mut pane_cmd)
            .args([
                "-L",
                &socket,
                "new-window",
                "-t",
                "reg",
                "-n",
                label,
                "bash",
                "-lc",
                &wrapped,
            ])
            .output()
            .expect("spawn tmux window");
        assert!(
            out.status.success(),
            "tmux new-window ({label}) failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };

    // -------------------------------------------------------------------------
    // 2a. Turn-1 MCP startup race (this PR) in a real tmux pane.
    // -------------------------------------------------------------------------
    let health_before_race: Value = http
        .get(format!("{base_url}/healthz"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let baseline_tools_listed = health_before_race["mcp_tools_listed_count"]
        .as_u64()
        .unwrap();

    let race_argv = temp.path().join("race.argv");
    let race_events = temp.path().join("race.events");
    let race_exit = temp.path().join("race.exit");
    let mcp_ready_fixture = fixtures_dir().join("agy/mock_agy_mcp_ready.sh");
    let race_cmd = format!(
        "cd {ws} && MOCK_AGY_ARGV_FILE={argv} MOCK_AGY_EVENT_LOG={events} MOCK_AGY_BROKER_URL={url} MOCK_AGY_DO_MCP_DISCOVERY=1 MOCK_AGY_MCP_DELAY_SECS=0.35 {bin} launch agy --bin {fixture} --name tmux-mcp-ready --port {port} -- --model fast",
        ws = temp.path().display(),
        argv = race_argv.display(),
        events = race_events.display(),
        url = base_url,
        bin = broker_bin_path(),
        fixture = mcp_ready_fixture.display(),
    );
    run_in_tmux_pane("mcp-race", &race_cmd, &race_exit);
    let race_code = wait_for_file_content(&race_exit, Duration::from_secs(8));
    assert_eq!(race_code.trim(), "0", "tmux mcp-race pane failed");

    let health_after_race: Value = http
        .get(format!("{base_url}/healthz"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        health_after_race["mcp_tools_listed_count"]
            .as_u64()
            .unwrap()
            > baseline_tools_listed,
        "expected mcp_tools_listed_count to increment past {baseline_tools_listed}"
    );
    assert_eq!(
        std::fs::read_to_string(&race_argv)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        vec!["--model", "fast"]
    );
    let race_events_raw = std::fs::read_to_string(&race_events).unwrap();
    let race_lines: Vec<&str> = race_events_raw.lines().collect();
    let before_idx = race_lines
        .iter()
        .position(|l| *l == "before_tools_list")
        .expect("missing before_tools_list in tmux mcp-race");
    let paste_idx = race_lines
        .iter()
        .position(|l| *l == "bracketed_paste:1")
        .expect("missing bracketed_paste:1 in tmux mcp-race");
    let prompt_idx = race_lines
        .iter()
        .position(|l| l.starts_with("prompt_received:"))
        .expect("missing prompt_received in tmux mcp-race");
    let cont_idx = race_lines
        .iter()
        .position(|l| l.starts_with("prompt_received_cont:"))
        .expect("missing prompt_received_cont in tmux mcp-race");
    assert!(
        paste_idx > before_idx && prompt_idx > paste_idx && cont_idx > prompt_idx,
        "tmux mcp-race injected prompt before tools/list or out of order! events={race_lines:?}"
    );
    assert_eq!(
        race_lines[prompt_idx],
        "prompt_received:/agentelegraph register as \"tmux-mcp-ready\""
    );
    assert_eq!(
        race_lines[cont_idx],
        "prompt_received_cont:> (from --session-title; to change later, /rename and re-run /agentelegraph register)"
    );

    // -------------------------------------------------------------------------
    // 2b. Bounded fallback timeout in a real tmux pane when tools/list never fires.
    // -------------------------------------------------------------------------
    let fb_argv = temp.path().join("fb.argv");
    let fb_events = temp.path().join("fb.events");
    let fb_exit = temp.path().join("fb.exit");
    let fb_cmd = format!(
        "cd {ws} && env -u AGENTELEGRAPH_LAUNCH_NAME -u AGENTELEGRAPH_LAUNCH_MODE {fb_env}=250 MOCK_AGY_ARGV_FILE={argv} MOCK_AGY_EVENT_LOG={events} MOCK_AGY_DO_MCP_DISCOVERY=0 MOCK_AGY_PROMPT_MARKER='Auto mode: off' {bin} launch agy --bin {fixture} --port {port} -- --continue",
        ws = temp.path().display(),
        fb_env = ENV_MCP_READY_FALLBACK_MS,
        argv = fb_argv.display(),
        events = fb_events.display(),
        bin = broker_bin_path(),
        fixture = mcp_ready_fixture.display(),
    );
    let fb_started = Instant::now();
    run_in_tmux_pane("mcp-fallback", &fb_cmd, &fb_exit);
    let fb_code = wait_for_file_content(&fb_exit, Duration::from_secs(5));
    assert_eq!(fb_code.trim(), "0", "tmux mcp-fallback pane failed");
    assert!(
        fb_started.elapsed() >= Duration::from_millis(200),
        "fallback should wait for bounded timeout before injecting"
    );
    let fb_events_raw = std::fs::read_to_string(&fb_events).unwrap();
    let fb_lines: Vec<&str> = fb_events_raw.lines().collect();
    assert_eq!(
        fb_lines,
        vec![
            "bracketed_paste:1",
            "prompt_received:/agentelegraph register",
            "prompt_received_cont:> (preserving resumed session title; to change, /rename and re-run /agentelegraph register)",
        ]
    );

    // -------------------------------------------------------------------------
    // 3. `/exit` hang with real parked `wait_for_message(timeout_seconds: -1)` (PR #49).
    // -------------------------------------------------------------------------
    let exit_wait_out = temp.path().join("exit_wait.out");
    let exit_code_file = temp.path().join("exit_hang.exit");
    let tmux_exit_fixture = fixtures_dir().join("agy/mock_agy_tmux_exit_hang.sh");
    let exit_cmd = format!(
        "cd {ws} && MOCK_AGY_BROKER_URL={url} MOCK_AGY_SESSION_ID=tmux-exit-peer MOCK_AGY_WORKSPACE={ws} MOCK_AGY_WAIT_OUTPUT={wait_out} {bin} launch agy --bin {fixture} --name tmux-exit-peer --port {port}",
        ws = temp.path().display(),
        url = base_url,
        wait_out = exit_wait_out.display(),
        bin = broker_bin_path(),
        fixture = tmux_exit_fixture.display(),
    );
    let exit_started = Instant::now();
    run_in_tmux_pane("exit-hang", &exit_cmd, &exit_code_file);
    let exit_code = wait_for_file_content(&exit_code_file, Duration::from_secs(3));
    let exit_elapsed = exit_started.elapsed();
    assert_eq!(
        exit_code.trim(),
        "0",
        "tmux /exit hang pane must exit cleanly with status 0"
    );
    assert!(
        exit_elapsed < Duration::from_secs(3),
        "tmux /exit hang pane took too long ({exit_elapsed:?})"
    );
    let wait_out_raw = std::fs::read_to_string(&exit_wait_out).unwrap();
    assert!(
        wait_out_raw.contains("cancelled") && wait_out_raw.contains("true"),
        "expected parked wait_for_message to return cancelled: true; got {wait_out_raw:?}"
    );

    // -------------------------------------------------------------------------
    // 4. `DELETE /mcp` waiter cancellation (PR #49).
    // -------------------------------------------------------------------------
    let del_sid = open_mcp_session("delete-mcp-peer").await;
    let reg_del_raw = http
        .post(&mcp_url)
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .header("Mcp-Session-Id", &del_sid)
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "register",
                "arguments": {
                    "session_id": "delete-mcp-peer",
                    "vendor": "antigravity",
                    "workspace": temp.path().to_string_lossy(),
                    "supports_claude_channel": false
                }
            }
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let reg_del = parse_sse_or_json_rpc_result(&reg_del_raw);
    assert_ne!(reg_del["isError"], true);

    let http_wait = http.clone();
    let mcp_url_wait = mcp_url.clone();
    let del_sid_wait = del_sid.clone();
    let parked_wait = tokio::spawn(async move {
        http_wait
            .post(&mcp_url_wait)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
            .header("Mcp-Session-Id", &del_sid_wait)
            .json(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "wait_for_message",
                    "arguments": { "timeout_seconds": -1 }
                }
            }))
            .send()
            .await
    });

    let park_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let list_raw = http
            .post(&mcp_url)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
            .header("Mcp-Session-Id", &schema_sid)
            .json(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 99,
                "method": "tools/call",
                "params": {
                    "name": "list_sessions",
                    "arguments": {
                        "filter": {
                            "session_id": "delete-mcp-peer",
                            "status": ["listening"]
                        }
                    }
                }
            }))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let list_res = parse_sse_or_json_rpc_result(&list_raw);
        let list_payload: Value =
            serde_json::from_str(list_res["content"][0]["text"].as_str().unwrap()).unwrap();
        if !list_payload["sessions"].as_array().unwrap().is_empty() {
            break;
        }
        assert!(
            Instant::now() < park_deadline,
            "timed out waiting for delete-mcp-peer waiter to park before DELETE /mcp"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let del_resp = http
        .delete(&mcp_url)
        .header("Mcp-Session-Id", &del_sid)
        .send()
        .await
        .unwrap();
    assert!(
        del_resp.status().is_success(),
        "DELETE /mcp failed: {}",
        del_resp.status()
    );
    let parked_outcome = tokio::time::timeout(Duration::from_secs(2), parked_wait)
        .await
        .expect("DELETE /mcp must unblock parked wait_for_message within 2s")
        .unwrap();
    assert!(
        parked_outcome.is_ok(),
        "parked wait_for_message request error: {:?}",
        parked_outcome.err()
    );

    // -------------------------------------------------------------------------
    // 5. Expired-session reclaim vs. live duplicate rejection (PR #46).
    // -------------------------------------------------------------------------
    let owner_sid = open_mcp_session("owner-peer").await;
    let owner_reg_raw = http
        .post(&mcp_url)
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .header("Mcp-Session-Id", &owner_sid)
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "register",
                "arguments": {
                    "session_id": "reclaim-peer",
                    "vendor": "antigravity",
                    "workspace": "/repo/old",
                    "supports_claude_channel": false
                }
            }
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let owner_reg_res = parse_sse_or_json_rpc_result(&owner_reg_raw);
    let owner_payload: Value =
        serde_json::from_str(owner_reg_res["content"][0]["text"].as_str().unwrap()).unwrap();
    let secret_1 = owner_payload["session_secret"].as_str().unwrap().to_owned();

    // Live duplicate without secret must be rejected.
    let challenger_sid = open_mcp_session("challenger-peer").await;
    let dup_raw = http
        .post(&mcp_url)
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .header("Mcp-Session-Id", &challenger_sid)
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "register",
                "arguments": {
                    "session_id": "reclaim-peer",
                    "vendor": "codex",
                    "workspace": "/repo/new",
                    "supports_claude_channel": false
                }
            }
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let dup_res = parse_sse_or_json_rpc_result(&dup_raw);
    assert_eq!(
        dup_res["isError"], true,
        "live duplicate registration without session_secret must be rejected"
    );

    // Backdate last_seen_at_ms past TTL in SQLite -> challenger cleanly reclaims with rotated secret.
    let sql_out = Command::new("sqlite3")
        .arg(&db_path)
        .arg("UPDATE sessions SET last_seen_at_ms = 1000 WHERE session_id = 'reclaim-peer';")
        .output()
        .expect("backdate session in sqlite3");
    assert!(
        sql_out.status.success(),
        "sqlite3 backdate failed: {}",
        String::from_utf8_lossy(&sql_out.stderr)
    );

    let reclaim_raw = http
        .post(&mcp_url)
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .header("Mcp-Session-Id", &challenger_sid)
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "register",
                "arguments": {
                    "session_id": "reclaim-peer",
                    "vendor": "codex",
                    "workspace": "/repo/new",
                    "supports_claude_channel": false
                }
            }
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let reclaim_res = parse_sse_or_json_rpc_result(&reclaim_raw);
    assert_ne!(reclaim_res["isError"], true);
    let reclaim_payload: Value =
        serde_json::from_str(reclaim_res["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(reclaim_payload["created"], true);
    let secret_2 = reclaim_payload["session_secret"].as_str().unwrap();
    assert_ne!(
        secret_2, secret_1,
        "reclaimed session must rotate session_secret"
    );
}
