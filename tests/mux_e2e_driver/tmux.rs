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
fn tmux_mock_apply_idempotency_verify_and_teardown_succeed_offline() {
    assert!(
        required_tools_present(),
        "required test tools (tmux, git) must be on PATH"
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
            "ack_message",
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
        "required test tools (tmux, git) must be on PATH"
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

fn run_tmux_mock_soak_checkpoints(
    run_id: &str,
    checkpoints: &str,
    expected_labels: &[&str],
    min_elapsed_millis: &[u64],
) -> Vec<Value> {
    assert!(
        required_tools_present(),
        "required test tools (tmux, git) must be on PATH"
    );

    let temp = tempfile::tempdir().unwrap();
    let state_dir = temp.path().to_str().unwrap();

    let out = run_driver(&[
        "run",
        "--backend",
        "tmux",
        "--scenario",
        "mock",
        "--agents",
        "peer-agy,peer-claude,peer-codex,peer-opencode",
        "--checkpoints",
        checkpoints,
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
    let expected_passes = expected_labels.len();
    let expected_followup = expected_passes - 1;
    assert_eq!(
        events.len(),
        expected_passes + 1,
        "expected {expected_passes} checkpoint events + 1 summary event; got {events:?}"
    );

    let mut nonces = std::collections::BTreeSet::new();
    let mut prev_delivered = 0u64;
    for (idx, label) in expected_labels.iter().enumerate() {
        let ev = &events[idx];
        assert_eq!(ev["event"], "checkpoint");
        assert_eq!(ev["status"], "pass");
        assert_eq!(ev["ok"], true);
        assert_eq!(ev["checkpoint"], *label);
        assert_eq!(ev["index"], idx as u64);
        assert_eq!(ev["total"], expected_followup as u64);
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

    for (idx, min_ms) in min_elapsed_millis.iter().enumerate() {
        assert!(events[idx + 1]["elapsed_millis"].as_u64().unwrap() >= *min_ms);
    }

    let summary = &events[expected_passes];
    assert_eq!(summary["event"], "summary");
    assert_eq!(summary["status"], "pass");
    assert_eq!(summary["ok"], true);
    assert_eq!(summary["exit_code"], 0);
    assert_eq!(summary["checkpoints_passed"], expected_passes as u64);
    assert_eq!(summary["checkpoints_total"], expected_passes as u64);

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

    events
}

#[test]
fn tmux_mock_soak_checkpoints_verify_all_four_peers_with_unique_nonces() {
    let run_id = format!("rust-e2e-soak-{}", std::process::id());
    run_tmux_mock_soak_checkpoints(&run_id, "50ms", &["0s", "50ms"], &[50]);
}

#[test]
#[ignore = "opt-in real wall-clock soak test; run with --ignored"]
fn tmux_mock_soak_checkpoints_wall_clock_seconds() {
    let run_id = format!("rust-e2e-soak-wall-{}", std::process::id());
    let events =
        run_tmux_mock_soak_checkpoints(&run_id, "1s,2s", &["0s", "1s", "2s"], &[1_000, 2_000]);
    assert!(events[1]["elapsed_seconds"].as_u64().unwrap() >= 1);
    assert!(events[2]["elapsed_seconds"].as_u64().unwrap() >= 2);
}

#[test]
fn tmux_mock_bounded_timeout_exits_with_code_3_and_cleans_up() {
    assert!(
        required_tools_present(),
        "required test tools (tmux, git) must be on PATH"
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
fn tmux_mock_workflows_all_populates_benchmarks_in_json_and_human_table() {
    assert!(
        required_tools_present(),
        "required test tools (tmux, git) must be on PATH"
    );

    let temp = tempfile::tempdir().unwrap();
    let state_dir = temp.path().to_str().unwrap();

    // 1. JSON mode with default stdio-proxy transport and `--workflows all`.
    let json_run_id = format!("rust-e2e-bench-json-{}", std::process::id());
    let json_out = run_driver(&[
        "run",
        "--backend",
        "tmux",
        "--scenario",
        "mock",
        "--transport",
        "stdio-proxy",
        "--workflows",
        "all",
        "--run-id",
        &json_run_id,
        "--state-dir",
        state_dir,
        "--broker-bin",
        broker_bin_path(),
        "--timeout-seconds",
        "45",
        "--json",
    ]);
    let report = parse_json_stdout(&json_out, "mock --workflows all --json");

    assert_eq!(report["ok"], true);
    assert_eq!(report["transport"], "stdio-proxy");
    assert_eq!(
        report["workflows"],
        serde_json::json!(["core", "sync-reply", "restart", "continue"])
    );
    assert!(report["total_run_ms"].is_u64());

    // Apply timings and per-peer startup timings.
    let apply = &report["apply"];
    assert_eq!(apply["converged"], true);
    assert!(apply["total_apply_ms"].is_u64());
    let apply_ops = apply["operations"].as_array().unwrap();
    assert_eq!(apply_ops.len(), 8);
    for op in apply_ops {
        assert!(op["duration_ms"].is_u64(), "missing duration_ms on op {op}");
    }
    let startup = apply["peer_startup"].as_array().unwrap();
    assert_eq!(startup.len(), 2);
    for row in startup {
        assert!(row["role"].is_string());
        assert_eq!(row["harness"], "mock");
        assert!(row["session_id"].is_string());
        assert!(row["pane_spawn_ms"].is_u64());
        assert!(row["registered_ms"].is_u64());
    }

    // Verify timings covering core, sync-reply, broker restart, and continue/resume.
    let timings = &report["verify"]["timings"];
    assert!(timings["mcp_probe_ms"].is_u64());
    assert!(timings["total_verify_ms"].is_u64());
    assert!(timings["revoke_ms"].is_u64());
    assert!(timings["tools_audit_ms"]["peer-alpha"].is_u64());
    assert!(timings["tools_audit_ms"]["peer-beta"].is_u64());

    let round_trips = timings["round_trips"].as_array().unwrap();
    assert_eq!(round_trips.len(), 1);
    assert_eq!(round_trips[0]["from_role"], "peer-alpha");
    assert_eq!(round_trips[0]["to_role"], "peer-beta");
    assert!(round_trips[0]["total_ms"].is_u64());
    assert!(round_trips[0]["ping_broker_delivery_ms"].is_i64());
    assert!(round_trips[0]["pong_broker_delivery_ms"].is_i64());
    assert!(round_trips[0]["turn_around_ms"].is_i64());

    let sync_reply = &timings["sync_reply"];
    assert_eq!(sync_reply["from_role"], "peer-alpha");
    assert_eq!(sync_reply["to_role"], "peer-beta");
    assert!(sync_reply["total_ms"].is_u64());
    assert!(sync_reply["ping_broker_delivery_ms"].is_i64());
    assert!(sync_reply["pong_broker_delivery_ms"].is_i64());
    assert_eq!(sync_reply["listener_preserved"], true);

    let broker_restart = &timings["broker_restart"];
    assert!(broker_restart["broker_restart_ms"].is_u64());
    assert!(broker_restart["post_restart_round_trip_ms"].is_u64());
    assert_eq!(broker_restart["sessions_preserved"], 2);
    assert!(broker_restart["ping_broker_delivery_ms"].is_i64());
    assert!(broker_restart["pong_broker_delivery_ms"].is_i64());

    let continue_resume = timings["continue_resume"].as_array().unwrap();
    assert_eq!(continue_resume.len(), 2);
    for row in continue_resume {
        assert!(row["skipped_reason"].is_null());
        assert!(row["exit_ms"].is_u64());
        assert!(row["relaunch_registered_ms"].is_u64());
        assert!(row["relaunch_listener_ms"].is_u64());
        assert_eq!(row["session_id_preserved"], true);
        assert!(row["post_resume_round_trip_ms"].is_u64());
        assert!(row["ping_broker_delivery_ms"].is_i64());
        assert!(row["pong_broker_delivery_ms"].is_i64());
    }

    // Top-level benchmarks summary mirrors startup + verify timings and total_run_ms.
    let benchmarks = &report["benchmarks"];
    assert_eq!(benchmarks["total_run_ms"], report["total_run_ms"]);
    assert_eq!(benchmarks["total_apply_ms"], apply["total_apply_ms"]);
    assert_eq!(benchmarks["peer_startup"].as_array().unwrap().len(), 2);
    assert_eq!(benchmarks["verify"], report["verify"]["timings"]);

    // 2. Human mode with direct-http transport and `--workflows all` renders all aligned tables.
    let human_run_id = format!("rust-e2e-bench-human-{}", std::process::id());
    let human_out = run_driver(&[
        "run",
        "--backend",
        "tmux",
        "--scenario",
        "mock",
        "--transport",
        "direct-http",
        "--workflows",
        "all",
        "--run-id",
        &human_run_id,
        "--state-dir",
        state_dir,
        "--broker-bin",
        broker_bin_path(),
        "--timeout-seconds",
        "45",
    ]);
    let human_stdout = String::from_utf8_lossy(&human_out.stdout);
    let human_stderr = String::from_utf8_lossy(&human_out.stderr);
    assert!(
        human_out.status.success(),
        "human --workflows all failed (status={:?})\nstdout:\n{human_stdout}\nstderr:\n{human_stderr}",
        human_out.status
    );
    for needle in [
        "Benchmark Summary",
        "transport: direct-http",
        "workflows: core,sync-reply,restart,continue",
        "Total run:",
        "Peer Startup",
        "Tools Audit",
        "Core Round-Trips",
        "Sync-Reply",
        "Broker Restart",
        "Continue Resume",
        "peer-alpha",
        "peer-beta",
        " ms",
    ] {
        assert!(
            human_stdout.contains(needle),
            "human output missing benchmark table token {needle:?}:\n{human_stdout}"
        );
    }
}
