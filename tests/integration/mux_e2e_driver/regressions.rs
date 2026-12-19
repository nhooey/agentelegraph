#[allow(unused_imports)]
use std::path::{Path, PathBuf};
#[allow(unused_imports)]
use std::process::{Command, Output};

#[allow(unused_imports)]
use serde_json::Value;

#[allow(unused_imports)]
use super::support::{
    ENV_LAUNCH_SYNC_MUX_TITLE, MuxRunGuard, TmuxServerGuard, broker_bin_path, driver_path,
    fixtures_dir, parse_json_stdout, required_tools_present, run_driver, scrub_mux_env,
};

async fn wait_for_file_content(path: &Path, timeout: std::time::Duration) -> String {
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
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn tmux_regressions_cover_all_real_failure_modes() {
    use std::time::{Duration, Instant};

    use agentelegraph::client::mcp::McpHttpClient;
    use agentelegraph::launch::ENV_MCP_READY_FALLBACK_MS;

    assert!(
        required_tools_present(),
        "required test tools (tmux, git) must be on PATH"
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

    // -------------------------------------------------------------------------
    // 1. Dropped/bloated MCP tools (PR #39): all 6 tools with compact Draft 2020-12 schemas.
    // -------------------------------------------------------------------------
    let (mut schema_client, _) = McpHttpClient::connect(&mcp_url, "schema-check")
        .await
        .unwrap();
    let tools_result = schema_client.list_tools().await.unwrap();
    let tools = tools_result["tools"].as_array().unwrap();
    let mut tool_names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    tool_names.sort_unstable();
    assert_eq!(
        tool_names,
        vec![
            "ack_message",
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
    let race_code = wait_for_file_content(&race_exit, Duration::from_secs(8)).await;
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
    let fb_code = wait_for_file_content(&fb_exit, Duration::from_secs(5)).await;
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
    let exit_code = wait_for_file_content(&exit_code_file, Duration::from_secs(3)).await;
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
    let (mut del_client, _) = McpHttpClient::connect(&mcp_url, "delete-mcp-peer")
        .await
        .unwrap();
    let reg_del = del_client
        .call_tool_raw(
            "register",
            serde_json::json!({
                "session_id": "delete-mcp-peer",
                "vendor": "antigravity",
                "workspace": temp.path().to_string_lossy(),
                "supports_claude_channel": false
            }),
        )
        .await
        .unwrap();
    assert_ne!(reg_del["isError"], true);

    let del_wait_id = del_client.next_request_id();
    let del_wait_client = del_client.clone();
    let parked_wait = tokio::spawn(async move {
        del_wait_client
            .post_tool_call_stream(
                del_wait_id,
                "wait_for_message",
                serde_json::json!({ "timeout_seconds": -1 }),
            )
            .await
    });

    let park_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let list_payload = schema_client
            .call_tool(
                "list_sessions",
                serde_json::json!({
                    "filter": {
                        "session_id": "delete-mcp-peer",
                        "status": ["listening"]
                    }
                }),
            )
            .await
            .unwrap();
        if !list_payload["sessions"].as_array().unwrap().is_empty() {
            break;
        }
        assert!(
            Instant::now() < park_deadline,
            "timed out waiting for delete-mcp-peer waiter to park before DELETE /mcp"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let del_status = del_client.delete_session().await.unwrap();
    assert!(del_status.is_success(), "DELETE /mcp failed: {del_status}");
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
    let (mut owner_client, _) = McpHttpClient::connect(&mcp_url, "owner-peer")
        .await
        .unwrap();
    let owner_payload = owner_client
        .call_tool(
            "register",
            serde_json::json!({
                "session_id": "reclaim-peer",
                "vendor": "antigravity",
                "workspace": "/repo/old",
                "supports_claude_channel": false
            }),
        )
        .await
        .unwrap();
    let secret_1 = owner_payload["session_secret"].as_str().unwrap().to_owned();

    // Live duplicate without secret must be rejected.
    let (mut challenger_client, _) = McpHttpClient::connect(&mcp_url, "challenger-peer")
        .await
        .unwrap();
    let dup_res = challenger_client
        .call_tool_raw(
            "register",
            serde_json::json!({
                "session_id": "reclaim-peer",
                "vendor": "codex",
                "workspace": "/repo/new",
                "supports_claude_channel": false
            }),
        )
        .await
        .unwrap();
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

    let reclaim_payload = challenger_client
        .call_tool(
            "register",
            serde_json::json!({
                "session_id": "reclaim-peer",
                "vendor": "codex",
                "workspace": "/repo/new",
                "supports_claude_channel": false
            }),
        )
        .await
        .unwrap();
    assert_eq!(reclaim_payload["created"], true);
    let secret_2 = reclaim_payload["session_secret"].as_str().unwrap();
    assert_ne!(
        secret_2, secret_1,
        "reclaimed session must rotate session_secret"
    );
}
