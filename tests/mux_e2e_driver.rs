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

fn run_driver(args: &[&str]) -> Output {
    Command::new(driver_path())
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
        cmux_plan["operations"][1]["target"],
        "cmux:agentelegraph-e2e (plan-cmux-01)"
    );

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
    let test_script = fixtures_dir().join("test_mcp_client_and_mock_peer.py");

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
    std::fs::copy(fixtures_dir().join("fake_cmux.py"), &cmux_shim_path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // u=rwx,go=rx
        std::fs::set_permissions(&cmux_shim_path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let lib_dir = repo_root().join("tools").join("lib");
    let test_script = fixtures_dir().join("test_cmux_adapter.sh");

    let out = Command::new("bash")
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
            let _ = Command::new(driver_path())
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
    std::fs::copy(fixtures_dir().join("stalled_broker.sh"), &stalled_broker).unwrap();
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
    let test_script = fixtures_dir().join("test_live_verify.py");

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
        .arg(fixtures_dir().join("test_ink_prompt_regexes.sh"))
        .output()
        .expect("run grep numbered Ink test");
    assert!(
        ink_check.status.success(),
        "numbered Ink grep regex failed: {}",
        String::from_utf8_lossy(&ink_check.stderr)
    );

    // Guard against regressions that echo checked sentinels or tool names into live prompts.
    let state_sh = std::fs::read_to_string(repo_root().join("tools").join("lib").join("state.sh"))
        .expect("read tools/lib/state.sh");
    assert!(
        state_sh.contains("([0-9]+\\.[[:space:]]*)?No, exit")
            && state_sh.contains("([0-9]+\\.[[:space:]]*)?Yes"),
        "tools/lib/state.sh must allow numbered Ink selection items in trust/bypass prompts"
    );
    let live_branch = state_sh
        .split("# Live interactive AI CLI verification:")
        .nth(1)
        .expect("live interactive verification branch present in tools/lib/state.sh");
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
