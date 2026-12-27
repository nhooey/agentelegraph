use std::process::Command;
use std::time::{Duration, Instant};

use axum::Router;
use axum::http::StatusCode;
use axum::routing::get;
use tokio::net::TcpListener;

use agentelegraph::client::EXIT_BROKER_UNAVAILABLE;
use agentelegraph::launch::{ENV_DISABLE, ENV_LAUNCH_MODE, ENV_LAUNCH_NAME};

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_agentelegraph")
}

/// Multiplexer environment variables scrubbed from spawned `agentelegraph` test
/// processes so running `cargo test` inside a live `cmux` or `tmux` session never
/// renames the developer's active tab or window via `sync_mux_title`.
const SCRUBBED_MUX_ENV_VARS: [&str; 6] = [
    "CMUX_SURFACE_ID",
    "CMUX_WORKSPACE_ID",
    "CMUX_TAB_ID",
    "CMUX_SOCKET_PATH",
    "TMUX",
    "TMUX_PANE",
];

const ENV_LAUNCH_SYNC_MUX_TITLE: &str = "AGENTELEGRAPH__LAUNCH__SYNC_MUX_TITLE";

/// Builds an isolated `agentelegraph` `Command` that scrubs live multiplexer
/// environment variables (`CMUX_*`, `TMUX*`) and sets
/// `AGENTELEGRAPH__LAUNCH__SYNC_MUX_TITLE=false` so integration tests never mutate
/// the developer's live terminal tab or window title.
fn agentelegraph_cmd() -> Command {
    let mut cmd = Command::new(bin_path());
    for key in SCRUBBED_MUX_ENV_VARS {
        cmd.env_remove(key);
    }
    cmd.env(ENV_LAUNCH_SYNC_MUX_TITLE, "false");
    cmd
}

/// Builds an isolated `agentelegraph` PTY `CommandBuilder` that scrubs live
/// multiplexer environment variables (`CMUX_*`, `TMUX*`) and sets
/// `AGENTELEGRAPH__LAUNCH__SYNC_MUX_TITLE=false`.
#[cfg(unix)]
fn agentelegraph_pty_cmd() -> portable_pty::CommandBuilder {
    let mut cmd = portable_pty::CommandBuilder::new(bin_path());
    for key in SCRUBBED_MUX_ENV_VARS {
        cmd.env_remove(key);
    }
    cmd.env(ENV_LAUNCH_SYNC_MUX_TITLE, "false");
    cmd
}

#[cfg(unix)]
fn copy_executable_fixture(
    dir: &std::path::Path,
    dest_name: &str,
    fixture_name: &str,
) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let fixture = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(fixture_name);
    assert!(
        fixture.exists(),
        "missing test fixture at {}",
        fixture.display()
    );
    let path = dir.join(dest_name);
    std::fs::copy(&fixture, &path).unwrap();
    // u=rwx,go=rx
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[cfg(unix)]
#[test]
fn launch_bin_override_bypasses_path_and_prevents_wrapper_recursion() {
    let temp = tempfile::tempdir().unwrap();
    let trap_dir = temp.path().join("path-trap");
    let target_dir = temp.path().join("target");
    std::fs::create_dir_all(&trap_dir).unwrap();
    std::fs::create_dir_all(&target_dir).unwrap();

    // A trap `agy` on PATH that fails loudly if `agentelegraph launch` resolves PATH instead of `--bin`.
    copy_executable_fixture(&trap_dir, "agy", "launch/launch_path_trap.sh");

    // Explicit target binary passed via `--bin` that prints its argv and succeeds.
    let target_bin = copy_executable_fixture(&target_dir, "agy-env", "launch/launch_target_ok.sh");

    let output = agentelegraph_cmd()
        .env("PATH", &trap_dir)
        .args([
            "launch",
            "agy",
            "--bin",
            target_bin.to_str().unwrap(),
            "--name",
            "no-recursion",
            "--",
            "--resume",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "expected target bin to run instead of PATH trap; status={:?}, stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "TARGET_OK:--resume --prompt-interactive /agentelegraph register as \"no-recursion\"\n> (from --session-title; to change later, /rename and re-run /agentelegraph register)"
        ),
        "unexpected stdout: {stdout:?}"
    );
}

#[tokio::test]
async fn launch_check_broker_fails_with_exit_69_when_unreachable_or_timed_out() {
    // 1. Unreachable closed port -> exit 69
    let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_port = closed_listener.local_addr().unwrap().port();
    drop(closed_listener);

    let unreachable = agentelegraph_cmd()
        .args([
            "launch",
            "agy",
            "--bin",
            "/opt/wrappers/agy-env",
            "--check-broker",
            "--port",
            &closed_port.to_string(),
            "--dry-run",
        ])
        .output()
        .unwrap();

    assert_eq!(
        unreachable.status.code(),
        Some(i32::from(EXIT_BROKER_UNAVAILABLE)),
        "stderr: {}",
        String::from_utf8_lossy(&unreachable.stderr)
    );
    let stderr = String::from_utf8_lossy(&unreachable.stderr);
    assert!(
        stderr.contains("launch error: broker unreachable"),
        "unexpected stderr: {stderr:?}"
    );
    assert!(unreachable.stdout.is_empty());

    // 2. Stalled server -> exit 69 within short timeout
    let slow_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let slow_port = slow_listener.local_addr().unwrap().port();
    let slow_app = Router::new().route(
        "/healthz",
        get(|| async {
            std::future::pending::<()>().await;
            (
                StatusCode::OK,
                axum::Json(serde_json::json!({ "status": "ok" })),
            )
        }),
    );
    let slow_server = tokio::spawn(async move {
        let _ = axum::serve(slow_listener, slow_app).await;
    });

    let started = Instant::now();
    let timed_out = tokio::task::spawn_blocking(move || {
        agentelegraph_cmd()
            .args([
                "launch",
                "agy",
                "--bin",
                "/opt/wrappers/agy-env",
                "--require-broker",
                "--healthz-timeout-ms",
                "120",
                "--port",
                &slow_port.to_string(),
                "--dry-run",
            ])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    let elapsed = started.elapsed();
    slow_server.abort();

    assert_eq!(
        timed_out.status.code(),
        Some(i32::from(EXIT_BROKER_UNAVAILABLE)),
        "stderr: {}",
        String::from_utf8_lossy(&timed_out.stderr)
    );
    assert!(
        elapsed < Duration::from_secs(1),
        "expected fast timeout, took {elapsed:?}"
    );
    let timeout_stderr = String::from_utf8_lossy(&timed_out.stderr);
    assert!(
        timeout_stderr.contains("timed out after 120ms"),
        "unexpected stderr: {timeout_stderr:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn launch_check_broker_execs_bin_when_broker_is_healthy() {
    let temp = tempfile::tempdir().unwrap();
    let target_bin = copy_executable_fixture(temp.path(), "agy-env", "launch/launch_healthy_ok.sh");

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = Router::new().route(
        "/healthz",
        get(|| async {
            (
                StatusCode::OK,
                axum::Json(serde_json::json!({ "status": "ok" })),
            )
        }),
    );
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let target_str = target_bin.to_string_lossy().into_owned();
    let output = tokio::task::spawn_blocking(move || {
        agentelegraph_cmd()
            .args([
                "launch",
                "agy",
                "--bin",
                &target_str,
                "--name",
                "healthy-peer",
                "--check-broker",
                "--port",
                &port.to_string(),
            ])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    server.abort();

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "HEALTHY_LAUNCH:--prompt-interactive /agentelegraph register as \"healthy-peer\"\n> (from --session-title; to change later, /rename and re-run /agentelegraph register)"
        ),
        "unexpected stdout: {stdout:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn launch_agy_pty_proxy_cancels_parked_waiter_on_exit_banner_and_propagates_code() {
    use std::collections::BTreeMap;
    use std::io::Read;
    use std::path::PathBuf;

    use portable_pty::{PtySize, native_pty_system};
    use tokio_util::sync::CancellationToken;

    use agentelegraph::broker::BrokerService;
    use agentelegraph::config::{FlagOverrides, load_config};
    use agentelegraph::core::filter::SessionFilter;
    use agentelegraph::core::model::RecipientStatus;
    use agentelegraph::core::{Query, QueryResponse};
    use agentelegraph::hooks::antigravity::{ConversationStateUpdate, update_conversation_state};
    use agentelegraph::protocol::mcp::{RegisterParams, WaitForMessageParams};
    use agentelegraph::server::build_router;
    use agentelegraph::storage::sqlite::SqliteStore;

    let fixture =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/agy/mock_agy_exit_hang.sh");
    assert!(
        fixture.exists(),
        "missing mock agy fixture at {}",
        fixture.display()
    );

    let ws = tempfile::tempdir().unwrap();
    let xdg_state = tempfile::tempdir().unwrap();
    let agy_state_dir = xdg_state.path().join("agentelegraph").join("antigravity");
    let release_named = ws.path().join("release-named");
    let release_idle = ws.path().join("release-idle");
    let release_resumed = ws.path().join("release-resumed");
    let release_sibling = ws.path().join("release-sibling");
    // Pre-create release_idle so the idle named session exits immediately after printing its footer.
    agentelegraph::util::fs::write_atomic(&release_idle, b"already-idle").unwrap();

    let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
        .unwrap()
        .config;
    let broker = BrokerService::new(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        config.sessions.clone(),
        config.display.clone(),
    );

    async fn spawn_parked(
        broker: &BrokerService,
        workspace: &std::path::Path,
        session_id: &'static str,
        release_path: PathBuf,
    ) -> (tokio::task::JoinHandle<bool>, String) {
        let reg = broker
            .register(
                RegisterParams {
                    session_id: Some(session_id.to_owned()),
                    vendor: "antigravity".to_owned(),
                    workspace: workspace.to_string_lossy().into_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: None,
                    include_recent_messages: None,
                    ..RegisterParams::default()
                },
                None,
                None,
            )
            .await
            .unwrap()
            .data;
        let broker_clone = broker.clone();
        let secret = reg.session_secret;
        let secret_for_wait = secret.clone();
        let handle = tokio::spawn(async move {
            let (_, resp) = broker_clone
                .wait_for_message(
                    WaitForMessageParams {
                        session_id: Some(session_id.to_owned()),
                        session_secret: Some(secret_for_wait),
                        timeout_seconds: Some(-1),
                        vendor: None,
                        workspace: None,
                        description: None,
                        mode: None,
                    },
                    None,
                    None,
                    CancellationToken::new(),
                )
                .await
                .unwrap();
            if resp.data.cancelled {
                agentelegraph::util::fs::write_atomic(&release_path, b"released").unwrap();
            }
            resp.data.cancelled
        });
        (handle, secret)
    }

    let (named_waiter, named_secret) =
        spawn_parked(&broker, ws.path(), "agy-pty-named", release_named.clone()).await;
    let (resumed_waiter, resumed_secret) = spawn_parked(
        &broker,
        ws.path(),
        "agy-resumed-renamed",
        release_resumed.clone(),
    )
    .await;
    let (sibling_waiter, _) = spawn_parked(
        &broker,
        ws.path(),
        "agy-sibling-untouched",
        release_sibling.clone(),
    )
    .await;

    // Persist cached conversation_id -> session_id/secret mappings for named and `--continue` sessions.
    update_conversation_state(
        &agy_state_dir,
        "mock-conv-named",
        ConversationStateUpdate {
            title: Some("agy-pty-named"),
            session_id: Some("agy-pty-named"),
            session_secret: Some(&named_secret),
            ..ConversationStateUpdate::default()
        },
        1_000,
    )
    .unwrap();
    update_conversation_state(
        &agy_state_dir,
        "mock-conv-resumed",
        ConversationStateUpdate {
            title: Some("agy-resumed-renamed"),
            session_id: Some("agy-resumed-renamed"),
            session_secret: Some(&resumed_secret),
            ..ConversationStateUpdate::default()
        },
        1_000,
    )
    .unwrap();

    let park_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let QueryResponse::Sessions(listed) = broker
            .query(
                Query::sessions(SessionFilter {
                    status: vec![RecipientStatus::Listening],
                    ..SessionFilter::default()
                }),
                None,
            )
            .await
            .unwrap()
            .data
        else {
            panic!("expected sessions response");
        };
        let all_listening = [
            "agy-pty-named",
            "agy-resumed-renamed",
            "agy-sibling-untouched",
        ]
        .iter()
        .all(|id| listed.iter().any(|s| s.session_id.as_str() == *id));
        if all_listening {
            break;
        }
        assert!(
            tokio::time::Instant::now() < park_deadline,
            "timed out waiting for agy waiters to park"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = build_router(broker.clone(), &config);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // Helper that spawns `agentelegraph launch agy` inside an outer PTY so it sees a real TTY.
    let run_in_outer_pty = |args: Vec<String>,
                            cwd: PathBuf,
                            release_path: PathBuf,
                            mock_exit_code: &str,
                            conversation_id: &str,
                            inline_noise: bool| {
        let exit_code_str = mock_exit_code.to_owned();
        let conv_id_str = conversation_id.to_owned();
        let xdg_state_path = xdg_state.path().to_path_buf();
        tokio::task::spawn_blocking(move || {
            let pty_system = native_pty_system();
            let pair = pty_system
                .openpty(PtySize {
                    rows: 24,
                    cols: 80,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .unwrap();
            let mut cmd = agentelegraph_pty_cmd();
            cmd.args(&args);
            cmd.cwd(cwd);
            cmd.env("XDG_STATE_HOME", xdg_state_path);
            cmd.env("MOCK_AGY_RELEASE_FILE", release_path);
            cmd.env("MOCK_AGY_EXIT_CODE", exit_code_str);
            cmd.env("MOCK_AGY_CONVERSATION_ID", conv_id_str);
            if inline_noise {
                cmd.env("MOCK_AGY_INLINE_NOISE", "1");
            }
            let mut child = pair.slave.spawn_command(cmd).unwrap();
            drop(pair.slave);

            let mut reader = pair.master.try_clone_reader().unwrap();
            let drain = std::thread::spawn(move || {
                let mut out = Vec::new();
                let _ = reader.read_to_end(&mut out);
                String::from_utf8_lossy(&out).into_owned()
            });

            let status = child.wait().unwrap();
            drop(pair.master);
            let output = drain.join().unwrap();
            (status.exit_code(), output)
        })
    };

    // 1. Explicit `--name` with mid-session inline banner prose:
    //    inline prose does not fire early cancel or consume the latch; real two-line footer
    //    cancels ONLY `agy-pty-named`, propagates exit code 7, and leaves siblings parked.
    let started = Instant::now();
    let (code_1, out_1) = tokio::time::timeout(
        Duration::from_secs(5),
        run_in_outer_pty(
            vec![
                "launch".to_owned(),
                "agy".to_owned(),
                "--bin".to_owned(),
                fixture.to_string_lossy().into_owned(),
                "--name".to_owned(),
                "agy-pty-named".to_owned(),
                "--port".to_owned(),
                port.to_string(),
            ],
            ws.path().to_path_buf(),
            release_named,
            "7",
            "mock-conv-named-uncached",
            true,
        ),
    )
    .await
    .expect("named PTY launch must unblock and exit promptly")
    .unwrap();
    assert_eq!(code_1, 7, "expected child exit code 7; output={out_1:?}");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "expected fast exit, took {:?}",
        started.elapsed()
    );
    assert!(
        out_1.contains("Resume with -c"),
        "expected PTY output forwarding; got {out_1:?}"
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(2), named_waiter)
            .await
            .unwrap()
            .unwrap()
    );
    assert!(
        !resumed_waiter.is_finished(),
        "resumed sibling waiter must remain parked when explicit --name matched"
    );
    assert!(
        !sibling_waiter.is_finished(),
        "other sibling waiter must remain parked when explicit --name matched"
    );

    // 2. Named exit with `cancelled == 0` (idle session with no parked waiter) must NOT
    //    collateral-cancel sibling antigravity waiters in the same workspace.
    let (code_idle, out_idle) = tokio::time::timeout(
        Duration::from_secs(5),
        run_in_outer_pty(
            vec![
                "launch".to_owned(),
                "agy".to_owned(),
                "--bin".to_owned(),
                fixture.to_string_lossy().into_owned(),
                "--name".to_owned(),
                "agy-idle-no-waiter".to_owned(),
                "--port".to_owned(),
                port.to_string(),
            ],
            ws.path().to_path_buf(),
            release_idle,
            "0",
            "mock-conv-idle-uncached",
            false,
        ),
    )
    .await
    .expect("idle named PTY launch must exit promptly")
    .unwrap();
    assert_eq!(code_idle, 0, "expected exit code 0; output={out_idle:?}");
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(
        !resumed_waiter.is_finished(),
        "cancelled == 0 named exit must not touch resumed sibling waiter"
    );
    assert!(
        !sibling_waiter.is_finished(),
        "cancelled == 0 named exit must not touch other sibling waiter"
    );

    // 3. Resumed launch (`--continue`, no `--name`) resolves `agy-resumed-renamed` via the
    //    cached `conversation_id` state file and leaves `agy-sibling-untouched` parked.
    let (code_2, out_2) = tokio::time::timeout(
        Duration::from_secs(5),
        run_in_outer_pty(
            vec![
                "launch".to_owned(),
                "agy".to_owned(),
                "--bin".to_owned(),
                fixture.to_string_lossy().into_owned(),
                "--port".to_owned(),
                port.to_string(),
                "--".to_owned(),
                "--continue".to_owned(),
            ],
            ws.path().to_path_buf(),
            release_resumed,
            "0",
            "mock-conv-resumed",
            false,
        ),
    )
    .await
    .expect("resumed PTY launch must unblock via conversation_id state cache")
    .unwrap();
    assert_eq!(code_2, 0, "expected exit code 0; output={out_2:?}");
    assert!(
        tokio::time::timeout(Duration::from_secs(2), resumed_waiter)
            .await
            .unwrap()
            .unwrap()
    );
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(
        !sibling_waiter.is_finished(),
        "conversation_id-resolved cancel must leave sibling antigravity waiter untouched"
    );

    broker.cancel_all_waiters();
    let _ = tokio::time::timeout(Duration::from_secs(2), sibling_waiter).await;
    server.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn launch_agy_pty_injects_prompt_only_after_mcp_tools_list() {
    use std::collections::BTreeMap;
    use std::io::Read;
    use std::path::PathBuf;

    use portable_pty::{PtySize, native_pty_system};

    use agentelegraph::broker::BrokerService;
    use agentelegraph::config::{FlagOverrides, load_config};
    use agentelegraph::server::build_router;
    use agentelegraph::storage::sqlite::SqliteStore;

    let fixture =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/agy/mock_agy_mcp_ready.sh");
    assert!(
        fixture.exists(),
        "missing mock agy mcp-ready fixture at {}",
        fixture.display()
    );

    let ws = tempfile::tempdir().unwrap();
    let argv_file = ws.path().join("argv.txt");
    let event_log = ws.path().join("events.log");

    let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
        .unwrap()
        .config;
    let broker = BrokerService::new(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        config.sessions.clone(),
        config.display.clone(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = build_router(broker.clone(), &config);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let ws_path = ws.path().to_path_buf();
    let argv_file_clone = argv_file.clone();
    let event_log_clone = event_log.clone();
    let broker_url = format!("http://{addr}");
    let fixture_str = fixture.to_string_lossy().into_owned();
    let port_str = addr.port().to_string();

    let (exit_code, pty_output) = tokio::time::timeout(
        Duration::from_secs(8),
        tokio::task::spawn_blocking(move || {
            let pty_system = native_pty_system();
            let pair = pty_system
                .openpty(PtySize {
                    rows: 24,
                    cols: 120,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .unwrap();
            let mut cmd = agentelegraph_pty_cmd();
            cmd.env_remove(ENV_LAUNCH_NAME);
            cmd.env_remove(ENV_LAUNCH_MODE);
            cmd.args([
                "launch",
                "agy",
                "--bin",
                &fixture_str,
                "--name",
                "mcp-ready-peer",
                "--port",
                &port_str,
                "--",
                "--model",
                "fast",
            ]);
            cmd.cwd(ws_path);
            cmd.env("MOCK_AGY_ARGV_FILE", argv_file_clone);
            cmd.env("MOCK_AGY_EVENT_LOG", event_log_clone);
            cmd.env("MOCK_AGY_BROKER_URL", broker_url);
            cmd.env("MOCK_AGY_DO_MCP_DISCOVERY", "1");
            cmd.env("MOCK_AGY_MCP_DELAY_SECS", "0.35");
            let mut child = pair.slave.spawn_command(cmd).unwrap();
            drop(pair.slave);

            let mut reader = pair.master.try_clone_reader().unwrap();
            let drain = std::thread::spawn(move || {
                let mut out = Vec::new();
                let _ = reader.read_to_end(&mut out);
                String::from_utf8_lossy(&out).into_owned()
            });

            let status = child.wait().unwrap();
            drop(pair.master);
            let output = drain.join().unwrap();
            (status.exit_code(), output)
        }),
    )
    .await
    .expect("PTY launch with MCP discovery must complete promptly")
    .unwrap();

    assert_eq!(exit_code, 0, "unexpected exit; pty_output={pty_output:?}");

    // 1. `--prompt-interactive` must NOT be passed on argv; user extra_args must be preserved.
    let argv_contents = std::fs::read_to_string(&argv_file).unwrap();
    let argv_lines: Vec<&str> = argv_contents.lines().collect();
    assert_eq!(
        argv_lines,
        vec!["--model", "fast"],
        "expected only user extra_args without --prompt-interactive"
    );

    // 2. Broker observed tools/list increment.
    assert!(
        broker.mcp_tools_listed_count() >= 1,
        "expected broker mcp_tools_listed_count >= 1"
    );

    // 3. Injected prompt arrived ONLY AFTER `before_tools_list` was logged.
    let events_raw = std::fs::read_to_string(&event_log).unwrap();
    let events: Vec<&str> = events_raw.lines().collect();
    let before_idx = events
        .iter()
        .position(|line| *line == "before_tools_list")
        .expect("missing before_tools_list event");
    let paste_idx = events
        .iter()
        .position(|line| *line == "bracketed_paste:1")
        .expect("missing bracketed_paste:1 event for multi-line prompt");
    let prompt_idx = events
        .iter()
        .position(|line| line.starts_with("prompt_received:"))
        .expect("missing prompt_received event");
    let cont_idx = events
        .iter()
        .position(|line| line.starts_with("prompt_received_cont:"))
        .expect("missing prompt_received_cont event");
    assert!(
        paste_idx > before_idx && prompt_idx > paste_idx && cont_idx > prompt_idx,
        "prompt was injected before tools/list or out of order! events={events:?}"
    );
    assert_eq!(
        events[prompt_idx],
        "prompt_received:/agentelegraph register as \"mcp-ready-peer\""
    );
    assert_eq!(
        events[cont_idx],
        "prompt_received_cont:> (from --session-title; to change later, /rename and re-run /agentelegraph register)"
    );

    server.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn launch_agy_pty_falls_back_to_inject_prompt_when_tools_list_never_fires() {
    use std::collections::BTreeMap;
    use std::io::Read;
    use std::path::PathBuf;

    use portable_pty::{PtySize, native_pty_system};

    use agentelegraph::broker::BrokerService;
    use agentelegraph::config::{FlagOverrides, load_config};
    use agentelegraph::launch::ENV_MCP_READY_FALLBACK_MS;
    use agentelegraph::server::build_router;
    use agentelegraph::storage::sqlite::SqliteStore;

    let fixture =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/agy/mock_agy_mcp_ready.sh");
    assert!(fixture.exists());

    let ws = tempfile::tempdir().unwrap();
    let argv_file = ws.path().join("argv.txt");
    let event_log = ws.path().join("events.log");

    let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
        .unwrap()
        .config;
    let broker = BrokerService::new(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        config.sessions.clone(),
        config.display.clone(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = build_router(broker.clone(), &config);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let ws_path = ws.path().to_path_buf();
    let argv_file_clone = argv_file.clone();
    let event_log_clone = event_log.clone();
    let fixture_str = fixture.to_string_lossy().into_owned();
    let port_str = addr.port().to_string();

    let started = Instant::now();
    let (exit_code, pty_output) = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::task::spawn_blocking(move || {
            let pty_system = native_pty_system();
            let pair = pty_system
                .openpty(PtySize {
                    rows: 24,
                    cols: 120,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .unwrap();
            let mut cmd = agentelegraph_pty_cmd();
            cmd.env_remove(ENV_LAUNCH_NAME);
            cmd.env_remove(ENV_LAUNCH_MODE);
            cmd.args([
                "launch",
                "agy",
                "--bin",
                &fixture_str,
                "--port",
                &port_str,
                "--",
                "--continue",
            ]);
            cmd.cwd(ws_path);
            cmd.env(ENV_MCP_READY_FALLBACK_MS, "250");
            cmd.env("MOCK_AGY_ARGV_FILE", argv_file_clone);
            cmd.env("MOCK_AGY_EVENT_LOG", event_log_clone);
            cmd.env("MOCK_AGY_DO_MCP_DISCOVERY", "0");
            cmd.env("MOCK_AGY_PROMPT_MARKER", "Auto mode: off");
            let mut child = pair.slave.spawn_command(cmd).unwrap();
            drop(pair.slave);

            let mut reader = pair.master.try_clone_reader().unwrap();
            let drain = std::thread::spawn(move || {
                let mut out = Vec::new();
                let _ = reader.read_to_end(&mut out);
                String::from_utf8_lossy(&out).into_owned()
            });

            let status = child.wait().unwrap();
            drop(pair.master);
            let output = drain.join().unwrap();
            (status.exit_code(), output)
        }),
    )
    .await
    .expect("PTY launch fallback timeout must inject prompt without stalling")
    .unwrap();
    let elapsed = started.elapsed();

    assert_eq!(exit_code, 0, "unexpected exit; pty_output={pty_output:?}");
    assert!(
        elapsed >= Duration::from_millis(200),
        "expected injection to wait for fallback timeout, took {elapsed:?}"
    );
    assert_eq!(broker.mcp_tools_listed_count(), 0);

    let argv_contents = std::fs::read_to_string(&argv_file).unwrap();
    let argv_lines: Vec<&str> = argv_contents.lines().collect();
    assert_eq!(argv_lines, vec!["--continue"]);

    let events_raw = std::fs::read_to_string(&event_log).unwrap();
    let events: Vec<&str> = events_raw.lines().collect();
    assert_eq!(
        events,
        vec![
            "bracketed_paste:1",
            "prompt_received:/agentelegraph register",
            "prompt_received_cont:> (preserving resumed session title; to change, /rename and re-run /agentelegraph register)",
        ]
    );

    server.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn launch_agy_pty_cancels_prompt_injection_on_user_stdin_while_ignoring_terminal_replies() {
    use std::collections::BTreeMap;
    use std::io::{Read, Write};
    use std::path::PathBuf;

    use portable_pty::{PtySize, native_pty_system};

    use agentelegraph::broker::BrokerService;
    use agentelegraph::config::{FlagOverrides, load_config};
    use agentelegraph::launch::ENV_MCP_READY_FALLBACK_MS;
    use agentelegraph::server::build_router;
    use agentelegraph::storage::sqlite::SqliteStore;

    let fixture =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/agy/mock_agy_mcp_ready.sh");
    assert!(fixture.exists());

    let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
        .unwrap()
        .config;
    let broker = BrokerService::new(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        config.sessions.clone(),
        config.display.clone(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = build_router(broker.clone(), &config);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // 1. User/script pastes `/agentelegraph register as "custom-peer"` before Enter and
    //    waits past the 200ms fallback timeout -> PTY proxy MUST cancel its own injection so the
    //    resumed `/agentelegraph register\n> (...)` prompt is never spliced onto the user's input.
    let ws1 = tempfile::tempdir().unwrap();
    let argv1 = ws1.path().join("argv.txt");
    let log1 = ws1.path().join("events.log");
    let fixture_str = fixture.to_string_lossy().into_owned();
    let port_str = addr.port().to_string();
    let ws1_path = ws1.path().to_path_buf();
    let argv1_clone = argv1.clone();
    let log1_clone = log1.clone();
    let fixture_clone = fixture_str.clone();
    let port_clone = port_str.clone();

    let (exit_code_1, pty_output_1) = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::task::spawn_blocking(move || {
            let pty_system = native_pty_system();
            let pair = pty_system
                .openpty(PtySize {
                    rows: 24,
                    cols: 120,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .unwrap();
            let mut cmd = agentelegraph_pty_cmd();
            cmd.env_remove(ENV_LAUNCH_NAME);
            cmd.env_remove(ENV_LAUNCH_MODE);
            cmd.args([
                "launch",
                "agy",
                "--bin",
                &fixture_clone,
                "--port",
                &port_clone,
                "--",
                "--continue",
            ]);
            cmd.cwd(ws1_path);
            cmd.env(ENV_MCP_READY_FALLBACK_MS, "200");
            cmd.env("MOCK_AGY_ARGV_FILE", argv1_clone);
            cmd.env("MOCK_AGY_EVENT_LOG", log1_clone);
            cmd.env("MOCK_AGY_DO_MCP_DISCOVERY", "0");
            let mut child = pair.slave.spawn_command(cmd).unwrap();
            drop(pair.slave);

            let mut reader = pair.master.try_clone_reader().unwrap();
            let mut writer = pair.master.take_writer().unwrap();
            let drain = std::thread::spawn(move || {
                let mut out = Vec::new();
                let _ = reader.read_to_end(&mut out);
                String::from_utf8_lossy(&out).into_owned()
            });

            // Synchronous PTY timing pause inside `spawn_blocking`.
            #[allow(clippy::disallowed_methods)]
            std::thread::sleep(Duration::from_millis(60));
            // Write pasted user command WITHOUT Enter yet, then sleep past the 200ms fallback.
            writer
                .write_all(b"\x1b[200~/agentelegraph register as \"custom-peer\"\x1b[201~")
                .unwrap();
            writer.flush().unwrap();
            // Synchronous PTY timing pause inside `spawn_blocking`.
            #[allow(clippy::disallowed_methods)]
            std::thread::sleep(Duration::from_millis(350));
            writer.write_all(b"\r").unwrap();
            writer.flush().unwrap();

            let status = child.wait().unwrap();
            drop(writer);
            drop(pair.master);
            let output = drain.join().unwrap();
            (status.exit_code(), output)
        }),
    )
    .await
    .expect("user-input cancellation test timed out")
    .unwrap();
    assert_eq!(exit_code_1, 0, "pty_output={pty_output_1:?}");
    let events1: Vec<String> = std::fs::read_to_string(&log1)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        events1,
        vec![
            "bracketed_paste:1".to_owned(),
            "prompt_received:/agentelegraph register as \"custom-peer\"".to_owned(),
        ]
    );

    // 2. Control: terminal protocol startup responses alone (DA1, OSC 11, XTVERSION DCS, Kitty
    //    query reply) MUST NOT cancel auto-injection.
    let ws2 = tempfile::tempdir().unwrap();
    let argv2 = ws2.path().join("argv.txt");
    let log2 = ws2.path().join("events.log");
    let ws2_path = ws2.path().to_path_buf();
    let argv2_clone = argv2.clone();
    let log2_clone = log2.clone();

    let (exit_code_2, pty_output_2) = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::task::spawn_blocking(move || {
            let pty_system = native_pty_system();
            let pair = pty_system
                .openpty(PtySize {
                    rows: 24,
                    cols: 120,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .unwrap();
            let mut cmd = agentelegraph_pty_cmd();
            cmd.env_remove(ENV_LAUNCH_NAME);
            cmd.env_remove(ENV_LAUNCH_MODE);
            cmd.args([
                "launch",
                "agy",
                "--bin",
                &fixture_str,
                "--port",
                &port_str,
                "--",
                "--continue",
            ]);
            cmd.cwd(ws2_path);
            cmd.env(ENV_MCP_READY_FALLBACK_MS, "200");
            cmd.env("MOCK_AGY_ARGV_FILE", argv2_clone);
            cmd.env("MOCK_AGY_EVENT_LOG", log2_clone);
            cmd.env("MOCK_AGY_DO_MCP_DISCOVERY", "0");
            let mut child = pair.slave.spawn_command(cmd).unwrap();
            drop(pair.slave);

            let mut reader = pair.master.try_clone_reader().unwrap();
            let mut writer = pair.master.take_writer().unwrap();
            let drain = std::thread::spawn(move || {
                let mut out = Vec::new();
                let _ = reader.read_to_end(&mut out);
                String::from_utf8_lossy(&out).into_owned()
            });

            // Synchronous PTY timing pause inside `spawn_blocking`.
            #[allow(clippy::disallowed_methods)]
            std::thread::sleep(Duration::from_millis(60));
            writer
                .write_all(
                    b"\x1b[?62;1c\x1b[?0u\x1b]11;rgb:0000/0000/0000\x1b\\\x1bP>|rex 1.0.1\x1b\\",
                )
                .unwrap();
            writer.flush().unwrap();

            let status = child.wait().unwrap();
            drop(writer);
            drop(pair.master);
            let output = drain.join().unwrap();
            (status.exit_code(), output)
        }),
    )
    .await
    .expect("terminal-reply control test timed out")
    .unwrap();
    assert_eq!(exit_code_2, 0, "pty_output={pty_output_2:?}");
    let events2_raw = std::fs::read_to_string(&log2).unwrap();
    assert!(
        events2_raw.contains("\x1b[200~/agentelegraph register"),
        "expected fallback injection to proceed after terminal protocol replies, got: {events2_raw:?}"
    );

    server.abort();
}

#[test]
fn launch_cli_test_helper_scrubs_live_mux_env_and_disables_title_sync() {
    use std::ffi::OsStr;

    let cmd = agentelegraph_cmd();
    let env_ops: Vec<(&OsStr, Option<&OsStr>)> = cmd.get_envs().collect();

    for key in SCRUBBED_MUX_ENV_VARS {
        assert!(
            env_ops.contains(&(OsStr::new(key), None)),
            "agentelegraph_cmd() must scrub {key} so cargo test never mutates a live cmux/tmux session; env_ops={env_ops:?}"
        );
    }

    assert!(
        env_ops.contains(&(
            OsStr::new(ENV_LAUNCH_SYNC_MUX_TITLE),
            Some(OsStr::new("false"))
        )),
        "agentelegraph_cmd() must disable launch.sync_mux_title so tests never write OSC 2 or invoke cmux/tmux; env_ops={env_ops:?}"
    );
}

#[test]
fn launch_agy_surface_aware_continue_rewrites_from_hooks_and_respects_scoping() {
    use std::io::Write;
    use std::process::Stdio;

    let state_root = tempfile::tempdir().unwrap();
    let ws_a = tempfile::tempdir().unwrap();
    let ws_b = tempfile::tempdir().unwrap();

    // 1. Record surface mapping via `hook antigravity-session-start` for CMUX surface in ws_a.
    let mut start_child = agentelegraph_cmd()
        .current_dir(ws_a.path())
        .env("XDG_STATE_HOME", state_root.path())
        .env("CMUX_SURFACE_ID", "surface:tab-1")
        .env(ENV_LAUNCH_NAME, "agy-tab-1")
        .args(["hook", "antigravity-session-start"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    start_child
        .stdin
        .take()
        .unwrap()
        .write_all(
            serde_json::json!({
                "conversationId": "conv-cmux-a",
                "cwd": ws_a.path().to_string_lossy(),
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
    let start_out = start_child.wait_with_output().unwrap();
    assert!(
        start_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&start_out.stderr)
    );

    // 2. Launching `agy -- -c` and `agy -- --continue` in same surface + ws_a rewrites to
    //    `--conversation=conv-cmux-a` while preserving resumed title.
    for flag in ["-c", "--continue"] {
        let out = agentelegraph_cmd()
            .current_dir(ws_a.path())
            .env_remove(ENV_LAUNCH_NAME)
            .env_remove(ENV_LAUNCH_MODE)
            .env("XDG_STATE_HOME", state_root.path())
            .env("CMUX_SURFACE_ID", "surface:tab-1")
            .args(["launch", "--dry-run", "agy", "--", flag])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("--conversation=conv-cmux-a"),
            "expected {flag} to rewrite to --conversation=conv-cmux-a, got: {stdout:?}"
        );
        assert!(
            !stdout.contains(" -c ") && !stdout.contains(" --continue "),
            "expected bare {flag} to be replaced, got: {stdout:?}"
        );
        assert!(
            stdout.contains("preserving resumed session title"),
            "expected resumed title preservation, got: {stdout:?}"
        );
        assert!(
            !stdout.contains("AGENTELEGRAPH_LAUNCH_NAME="),
            "expected no forced AGENTELEGRAPH_LAUNCH_NAME, got: {stdout:?}"
        );
    }

    // 3. Different cwd (ws_b) in same surface does NOT match -> `-c` passes through unchanged.
    let diff_cwd = agentelegraph_cmd()
        .current_dir(ws_b.path())
        .env_remove(ENV_LAUNCH_NAME)
        .env_remove(ENV_LAUNCH_MODE)
        .env("XDG_STATE_HOME", state_root.path())
        .env("CMUX_SURFACE_ID", "surface:tab-1")
        .args(["launch", "--dry-run", "agy", "--", "-c"])
        .output()
        .unwrap();
    let diff_cwd_stdout = String::from_utf8_lossy(&diff_cwd.stdout);
    assert!(
        diff_cwd_stdout.contains("agy -c --prompt-interactive"),
        "different cwd must not match surface mapping: {diff_cwd_stdout:?}"
    );

    // 4. Different surface in same ws_a does NOT match -> `-c` passes through unchanged.
    let diff_surface = agentelegraph_cmd()
        .current_dir(ws_a.path())
        .env_remove(ENV_LAUNCH_NAME)
        .env_remove(ENV_LAUNCH_MODE)
        .env("XDG_STATE_HOME", state_root.path())
        .env("CMUX_SURFACE_ID", "surface:tab-2")
        .args(["launch", "--dry-run", "agy", "--", "-c"])
        .output()
        .unwrap();
    let diff_surface_stdout = String::from_utf8_lossy(&diff_surface.stdout);
    assert!(
        diff_surface_stdout.contains("agy -c --prompt-interactive"),
        "different surface must not match surface mapping: {diff_surface_stdout:?}"
    );

    // 5. No CMUX_SURFACE_ID / TMUX_PANE -> `-c` passes through unchanged.
    let no_mux = agentelegraph_cmd()
        .current_dir(ws_a.path())
        .env_remove(ENV_LAUNCH_NAME)
        .env_remove(ENV_LAUNCH_MODE)
        .env("XDG_STATE_HOME", state_root.path())
        .args(["launch", "--dry-run", "agy", "--", "-c"])
        .output()
        .unwrap();
    let no_mux_stdout = String::from_utf8_lossy(&no_mux.stdout);
    assert!(
        no_mux_stdout.contains("agy -c --prompt-interactive"),
        "absent mux env must pass -c through unchanged: {no_mux_stdout:?}"
    );

    // 6. Explicit `--conversation=other` or `--resume other` suppresses rewrite.
    let explicit_conv = agentelegraph_cmd()
        .current_dir(ws_a.path())
        .env_remove(ENV_LAUNCH_NAME)
        .env_remove(ENV_LAUNCH_MODE)
        .env("XDG_STATE_HOME", state_root.path())
        .env("CMUX_SURFACE_ID", "surface:tab-1")
        .args([
            "launch",
            "--dry-run",
            "agy",
            "--",
            "-c",
            "--conversation=explicit-other",
        ])
        .output()
        .unwrap();
    let explicit_conv_stdout = String::from_utf8_lossy(&explicit_conv.stdout);
    assert!(
        explicit_conv_stdout.contains("-c '--conversation=explicit-other'"),
        "explicit --conversation must suppress rewrite: {explicit_conv_stdout:?}"
    );
    assert!(!explicit_conv_stdout.contains("conv-cmux-a"));

    let explicit_resume = agentelegraph_cmd()
        .current_dir(ws_a.path())
        .env_remove(ENV_LAUNCH_NAME)
        .env_remove(ENV_LAUNCH_MODE)
        .env("XDG_STATE_HOME", state_root.path())
        .env("CMUX_SURFACE_ID", "surface:tab-1")
        .args([
            "launch",
            "--dry-run",
            "agy",
            "--",
            "--continue",
            "--resume",
            "explicit-resume",
        ])
        .output()
        .unwrap();
    let explicit_resume_stdout = String::from_utf8_lossy(&explicit_resume.stdout);
    assert!(
        explicit_resume_stdout.contains("--continue --resume explicit-resume"),
        "explicit --resume must suppress rewrite: {explicit_resume_stdout:?}"
    );
    assert!(!explicit_resume_stdout.contains("conv-cmux-a"));

    // 7. `hook antigravity-post-register` records TMUX_PANE mapping when CMUX_SURFACE_ID is absent.
    let mut post_child = agentelegraph_cmd()
        .current_dir(ws_a.path())
        .env("XDG_STATE_HOME", state_root.path())
        .env("TMUX_PANE", "%9")
        .args(["hook", "antigravity-post-register"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    post_child
        .stdin
        .take()
        .unwrap()
        .write_all(
            serde_json::json!({
                "conversationId": "conv-tmux-9",
                "tool_name": "mcp_agentelegraph_broker_register",
                "tool_response": {
                    "session": { "session_id": "agy-tmux-9" },
                    "session_secret": "sec-tmux-9"
                }
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
    let post_out = post_child.wait_with_output().unwrap();
    assert!(
        post_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&post_out.stderr)
    );

    let tmux_launch = agentelegraph_cmd()
        .current_dir(ws_a.path())
        .env_remove(ENV_LAUNCH_NAME)
        .env_remove(ENV_LAUNCH_MODE)
        .env("XDG_STATE_HOME", state_root.path())
        .env("TMUX_PANE", "%9")
        .args(["launch", "--dry-run", "agy", "--", "-c"])
        .output()
        .unwrap();
    let tmux_stdout = String::from_utf8_lossy(&tmux_launch.stdout);
    assert!(
        tmux_stdout.contains("--conversation=conv-tmux-9"),
        "expected TMUX_PANE mapping to rewrite -c: {tmux_stdout:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn launch_agy_pty_exit_footer_records_surface_mapping_for_subsequent_continue() {
    use std::collections::BTreeMap;
    use std::io::Read;
    use std::path::PathBuf;

    use portable_pty::{PtySize, native_pty_system};
    use tokio_util::sync::CancellationToken;

    use agentelegraph::broker::BrokerService;
    use agentelegraph::config::{FlagOverrides, load_config};
    use agentelegraph::protocol::mcp::{RegisterParams, WaitForMessageParams};
    use agentelegraph::server::build_router;
    use agentelegraph::storage::sqlite::SqliteStore;

    let fixture =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/agy/mock_agy_exit_hang.sh");
    assert!(fixture.exists());

    let state_root = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let release_file = ws.path().join("release.flag");

    let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
        .unwrap()
        .config;
    let broker = BrokerService::new(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        config.sessions.clone(),
        config.display.clone(),
    );

    let reg = broker
        .register(
            RegisterParams {
                session_id: Some("pty-surface-peer".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: ws.path().to_string_lossy().into_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: None,
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    let agy_state_dir = state_root.path().join("agentelegraph").join("antigravity");
    agentelegraph::hooks::antigravity::update_conversation_state(
        &agy_state_dir,
        "conv-from-pty-exit",
        agentelegraph::hooks::antigravity::ConversationStateUpdate {
            session_id: Some("pty-surface-peer"),
            session_secret: Some(&reg.session_secret),
            ..agentelegraph::hooks::antigravity::ConversationStateUpdate::default()
        },
        1_000,
    )
    .unwrap();
    let broker_for_wait = broker.clone();
    let release_for_wait = release_file.clone();
    let waiter = tokio::spawn(async move {
        let (_, resp) = broker_for_wait
            .wait_for_message(
                WaitForMessageParams {
                    session_id: Some("pty-surface-peer".to_owned()),
                    session_secret: Some(reg.session_secret),
                    timeout_seconds: Some(-1),
                    vendor: None,
                    workspace: None,
                    description: None,
                    mode: None,
                },
                None,
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        agentelegraph::util::fs::write_atomic(&release_for_wait, b"cancelled\n").unwrap();
        resp.data.cancelled
    });

    tokio::time::sleep(Duration::from_millis(40)).await;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = build_router(broker.clone(), &config);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let ws_path = ws.path().to_path_buf();
    let state_path = state_root.path().to_path_buf();
    let release_str = release_file.to_string_lossy().into_owned();
    let fixture_str = fixture.to_string_lossy().into_owned();
    let port_str = addr.port().to_string();

    let (exit_code, pty_output) = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::task::spawn_blocking(move || {
            let pty_system = native_pty_system();
            let pair = pty_system
                .openpty(PtySize {
                    rows: 24,
                    cols: 120,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .unwrap();
            let mut cmd = agentelegraph_pty_cmd();
            cmd.env_remove(ENV_LAUNCH_NAME);
            cmd.env_remove(ENV_LAUNCH_MODE);
            cmd.env("XDG_STATE_HOME", state_path);
            cmd.env("CMUX_SURFACE_ID", "surface:pty-exit-1");
            cmd.env("MOCK_AGY_RELEASE_FILE", release_str);
            cmd.env("MOCK_AGY_CONVERSATION_ID", "conv-from-pty-exit");
            cmd.args([
                "launch",
                "agy",
                "--bin",
                &fixture_str,
                "--name",
                "pty-surface-peer",
                "--port",
                &port_str,
            ]);
            cmd.cwd(ws_path);
            let mut child = pair.slave.spawn_command(cmd).unwrap();
            drop(pair.slave);

            let mut reader = pair.master.try_clone_reader().unwrap();
            let drain = std::thread::spawn(move || {
                let mut out = Vec::new();
                let _ = reader.read_to_end(&mut out);
                String::from_utf8_lossy(&out).into_owned()
            });

            let status = child.wait().unwrap();
            drop(pair.master);
            let output = drain.join().unwrap();
            (status.exit_code(), output)
        }),
    )
    .await
    .expect("PTY exit banner launch must complete promptly")
    .unwrap();

    assert_eq!(exit_code, 0, "unexpected exit; pty_output={pty_output:?}");
    assert!(
        tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .unwrap()
            .unwrap()
    );
    server.abort();

    // Subsequent `launch agy --dry-run -- -c` in the same surface + workspace rewrites to
    // the conversation ID observed in the PTY exit footer.
    let dry_run = agentelegraph_cmd()
        .current_dir(ws.path())
        .env_remove(ENV_LAUNCH_NAME)
        .env_remove(ENV_LAUNCH_MODE)
        .env("XDG_STATE_HOME", state_root.path())
        .env("CMUX_SURFACE_ID", "surface:pty-exit-1")
        .args(["launch", "--dry-run", "agy", "--", "-c"])
        .output()
        .unwrap();
    assert!(
        dry_run.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&dry_run.stderr)
    );
    let stdout = String::from_utf8_lossy(&dry_run.stdout);
    assert!(
        stdout.contains("--conversation=conv-from-pty-exit"),
        "expected PTY exit footer mapping to rewrite -c: {stdout:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn launch_agy_pty_strips_non_trailing_interactive_prompt_and_injects_once() {
    use std::collections::BTreeMap;
    use std::io::Read;
    use std::path::PathBuf;

    use portable_pty::{PtySize, native_pty_system};

    use agentelegraph::broker::BrokerService;
    use agentelegraph::config::{FlagOverrides, load_config};
    use agentelegraph::server::build_router;
    use agentelegraph::storage::sqlite::SqliteStore;
    use tokio::net::TcpListener;

    let ws = tempfile::tempdir().unwrap();
    let argv_file = ws.path().join("argv.txt");
    let event_log = ws.path().join("events.log");
    let fixture =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/agy/mock_agy_mcp_ready.sh");

    let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
        .unwrap()
        .config;
    let broker = BrokerService::new(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        config.sessions.clone(),
        config.display.clone(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = build_router(broker.clone(), &config);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let ws_path = ws.path().to_path_buf();
    let argv_file_clone = argv_file.clone();
    let event_log_clone = event_log.clone();
    let broker_url = format!("http://{addr}");
    let fixture_str = fixture.to_string_lossy().into_owned();
    let port_str = addr.port().to_string();

    let (exit_code, pty_output) = tokio::time::timeout(
        Duration::from_secs(8),
        tokio::task::spawn_blocking(move || {
            let pty_system = native_pty_system();
            let pair = pty_system
                .openpty(PtySize {
                    rows: 24,
                    cols: 120,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .unwrap();
            let mut cmd = agentelegraph_pty_cmd();
            cmd.env_remove(ENV_LAUNCH_NAME);
            cmd.env_remove(ENV_LAUNCH_MODE);
            cmd.args([
                "launch",
                "agy",
                "--bin",
                &fixture_str,
                "--name",
                "single-shot-peer",
                "--port",
                &port_str,
                "--",
                "--prompt-interactive=/agentelegraph register as \"single-shot-peer\"",
                "--model",
                "fast",
            ]);
            cmd.cwd(ws_path);
            cmd.env("MOCK_AGY_ARGV_FILE", argv_file_clone);
            cmd.env("MOCK_AGY_EVENT_LOG", event_log_clone);
            cmd.env("MOCK_AGY_BROKER_URL", broker_url);
            cmd.env("MOCK_AGY_DO_MCP_DISCOVERY", "1");
            cmd.env("MOCK_AGY_MCP_DELAY_SECS", "0.25");
            let mut child = pair.slave.spawn_command(cmd).unwrap();
            drop(pair.slave);

            let mut reader = pair.master.try_clone_reader().unwrap();
            let drain = std::thread::spawn(move || {
                let mut out = Vec::new();
                let _ = reader.read_to_end(&mut out);
                String::from_utf8_lossy(&out).into_owned()
            });

            let status = child.wait().unwrap();
            drop(pair.master);
            let output = drain.join().unwrap();
            (status.exit_code(), output)
        }),
    )
    .await
    .expect("PTY launch with non-trailing --prompt-interactive must complete promptly")
    .unwrap();

    assert_eq!(exit_code, 0, "unexpected exit; pty_output={pty_output:?}");

    // Non-trailing `--prompt-interactive=...` must be stripped from argv completely.
    let argv_contents = std::fs::read_to_string(&argv_file).unwrap();
    let argv_lines: Vec<&str> = argv_contents.lines().collect();
    assert_eq!(
        argv_lines,
        vec!["--model", "fast"],
        "expected non-trailing --prompt-interactive=... to be stripped from child argv"
    );

    // Exactly one prompt received over PTY.
    let events_raw = std::fs::read_to_string(&event_log).unwrap();
    let prompt_events: Vec<&str> = events_raw
        .lines()
        .filter(|line| line.starts_with("prompt_received:"))
        .collect();
    assert_eq!(
        prompt_events,
        vec!["prompt_received:/agentelegraph register as \"single-shot-peer\""],
        "expected strictly one PTY prompt injection, events={events_raw:?}"
    );

    server.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn launch_no_agentelegraph_and_env_disable_bypass_broker_prompt_and_strip_flags() {
    // Closed port to prove --check-broker and broker lookup are completely skipped on bypass.
    let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_port = closed_listener.local_addr().unwrap().port();
    drop(closed_listener);

    let temp = tempfile::tempdir().unwrap();
    let target_bin = copy_executable_fixture(temp.path(), "agy-env", "launch/launch_target_ok.sh");
    let target_str = target_bin.to_string_lossy().into_owned();

    // 1. `--no-agentelegraph` before `--` (dry-run): skips check-broker, omits env and prompt.
    let before_dash = agentelegraph_cmd()
        .env_remove(ENV_DISABLE)
        .args([
            "launch",
            "agy",
            "--bin",
            &target_str,
            "--no-agentelegraph",
            "--check-broker",
            "--port",
            &closed_port.to_string(),
            "--dry-run",
            "--",
            "--model",
            "fast",
        ])
        .output()
        .unwrap();
    assert!(
        before_dash.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&before_dash.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&before_dash.stdout).trim(),
        format!("AGENTELEGRAPH_DISABLE=1 {target_str} --model fast")
    );

    // 2. `--no-agentelegraph` and `--no-register` after `--` (wrapper passthrough):
    //    stripped from child argv, skips broker check, execs target directly without prompt.
    for flag in ["--no-agentelegraph", "--no-register"] {
        let out = agentelegraph_cmd()
            .env_remove(ENV_DISABLE)
            .args([
                "launch",
                "agy",
                "--bin",
                &target_str,
                "--check-broker",
                "--port",
                &closed_port.to_string(),
                "--",
                flag,
                "--model",
                "fast",
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "expected bypass success for {flag}; stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "TARGET_OK:--model fast",
            "expected {flag} to be stripped and no register prompt injected"
        );
    }

    // 3. `AGENTELEGRAPH_DISABLE=1` bypasses completely without any CLI flag.
    let env_disabled = agentelegraph_cmd()
        .env(ENV_DISABLE, "1")
        .args([
            "launch",
            "agy",
            "--bin",
            &target_str,
            "--check-broker",
            "--port",
            &closed_port.to_string(),
            "--",
            "--model",
            "fast",
        ])
        .output()
        .unwrap();
    assert!(
        env_disabled.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&env_disabled.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&env_disabled.stdout).trim(),
        "TARGET_OK:--model fast"
    );

    // 4. `AGENTELEGRAPH_DISABLE=0` does NOT bypass (check-broker still fails with exit 69).
    let env_enabled = agentelegraph_cmd()
        .env(ENV_DISABLE, "0")
        .args([
            "launch",
            "agy",
            "--bin",
            &target_str,
            "--check-broker",
            "--port",
            &closed_port.to_string(),
            "--dry-run",
        ])
        .output()
        .unwrap();
    assert_eq!(
        env_enabled.status.code(),
        Some(i32::from(EXIT_BROKER_UNAVAILABLE))
    );
}

#[cfg(unix)]
#[tokio::test]
async fn launch_agy_collision_prompt_dash_skips_registration_and_execs_directly() {
    use std::collections::BTreeMap;
    use std::io::{Read, Write};

    use portable_pty::{PtySize, native_pty_system};

    use agentelegraph::broker::BrokerService;
    use agentelegraph::config::{FlagOverrides, load_config};
    use agentelegraph::protocol::mcp::RegisterParams;
    use agentelegraph::server::build_router;
    use agentelegraph::storage::sqlite::SqliteStore;

    let temp = tempfile::tempdir().unwrap();
    let ws = temp.path().join("demo-collision");
    std::fs::create_dir_all(&ws).unwrap();
    let target_bin = copy_executable_fixture(temp.path(), "agy-env", "launch/launch_target_ok.sh");

    let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
        .unwrap()
        .config;
    let broker = BrokerService::new(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        config.sessions.clone(),
        config.display.clone(),
    );
    broker
        .register(
            RegisterParams {
                session_id: Some("demo-collision".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: ws.to_string_lossy().into_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: None,
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = build_router(broker, &config);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let target_str = target_bin.to_string_lossy().into_owned();
    let port_str = port.to_string();
    let (exit_code, pty_output) = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::task::spawn_blocking(move || {
            let pty_system = native_pty_system();
            let pair = pty_system
                .openpty(PtySize {
                    rows: 24,
                    cols: 120,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .unwrap();
            let mut cmd = agentelegraph_pty_cmd();
            cmd.env_remove(ENV_LAUNCH_NAME);
            cmd.env_remove(ENV_LAUNCH_MODE);
            cmd.env_remove(ENV_DISABLE);
            cmd.args([
                "launch",
                "agy",
                "--bin",
                &target_str,
                "--port",
                &port_str,
                "--",
                "--model",
                "fast",
            ]);
            cmd.cwd(ws);
            let mut child = pair.slave.spawn_command(cmd).unwrap();
            drop(pair.slave);

            let mut reader = pair.master.try_clone_reader().unwrap();
            let mut writer = pair.master.take_writer().unwrap();

            // Write "-\n" as soon as the prompt appears (or buffered in PTY line discipline).
            writer.write_all(b"-\n").unwrap();
            writer.flush().unwrap();

            let mut out = Vec::new();
            let _ = reader.read_to_end(&mut out);
            let status = child.wait().unwrap();
            drop(writer);
            drop(pair.master);
            (
                status.exit_code(),
                String::from_utf8_lossy(&out).into_owned(),
            )
        }),
    )
    .await
    .expect("collision prompt skip test must complete promptly")
    .unwrap();
    server.abort();

    assert_eq!(exit_code, 0, "unexpected exit; pty_output={pty_output:?}");
    assert!(
        pty_output.contains("agentelegraph: session \"demo-collision\" is already active:"),
        "expected collision header in PTY output: {pty_output:?}"
    );
    assert!(
        pty_output.contains("Set session name to \"-\" to avoid registering agentelegraph."),
        "expected '-' skip hint in PTY output: {pty_output:?}"
    );
    assert!(
        pty_output.contains(
            "Related command-line options: agy --session-title <name> | --no-agentelegraph"
        ),
        "expected CLI options hint in PTY output: {pty_output:?}"
    );
    assert!(
        pty_output.contains("agentelegraph session name [demo-collision-2]:"),
        "expected session name prompt in PTY output: {pty_output:?}"
    );
    assert!(
        pty_output.contains("TARGET_OK:--model fast"),
        "expected direct exec without /agentelegraph register prompt: {pty_output:?}"
    );
    assert!(
        !pty_output.contains("/agentelegraph register"),
        "must not inject /agentelegraph register when '-' is entered: {pty_output:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn launch_codex_pre_registers_before_exec_and_degrades_when_unreachable() {
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;

    use agentelegraph::broker::BrokerService;
    use agentelegraph::config::{FlagOverrides, load_config};
    use agentelegraph::core::{Query, QueryResponse};
    use agentelegraph::server::build_router;
    use agentelegraph::storage::sqlite::SqliteStore;

    let temp = tempfile::tempdir().unwrap();
    let target_bin =
        copy_executable_fixture(temp.path(), "codex-bin", "launch/launch_target_ok.sh");
    let xdg_state = tempfile::tempdir().unwrap();

    let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
        .unwrap()
        .config;
    let broker = BrokerService::new(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        config.sessions.clone(),
        config.display.clone(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = build_router(broker.clone(), &config);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // 1. Live broker + on-demand mode -> pre-registers, caches 0o600 credentials, omits prompt.
    let target_str = target_bin.to_string_lossy().into_owned();
    let xdg_path = xdg_state.path().to_path_buf();
    let on_demand_out = tokio::task::spawn_blocking(move || {
        agentelegraph_cmd()
            .env("XDG_STATE_HOME", &xdg_path)
            .args([
                "launch",
                "codex",
                "--bin",
                &target_str,
                "--name",
                "codex-od",
                "--mode",
                "on-demand",
                "--port",
                &port.to_string(),
            ])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(
        on_demand_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&on_demand_out.stderr)
    );
    let od_stdout = String::from_utf8_lossy(&on_demand_out.stdout);
    assert_eq!(od_stdout.trim(), "TARGET_OK:");

    let cred_file = xdg_state
        .path()
        .join("agentelegraph")
        .join("codex")
        .join("codex-od.json");
    assert!(cred_file.exists(), "expected codex credential cache file");
    let file_mode = std::fs::metadata(&cred_file).unwrap().permissions().mode() & 0o777;
    assert_eq!(file_mode, 0o600);

    let QueryResponse::Sessions(sessions) =
        broker.query(Query::default(), None).await.unwrap().data
    else {
        panic!("expected sessions response");
    };
    assert!(
        sessions
            .iter()
            .any(|s| s.session_id.as_str() == "codex-od" && s.vendor.as_label() == "codex"),
        "expected codex-od registered on broker; got {sessions:?}"
    );

    // 2. Live broker + listen mode -> pre-registers and emits minimal context hint (no secret).
    let target_str = target_bin.to_string_lossy().into_owned();
    let xdg_path = xdg_state.path().to_path_buf();
    let listen_out = tokio::task::spawn_blocking(move || {
        agentelegraph_cmd()
            .env("XDG_STATE_HOME", &xdg_path)
            .args([
                "launch",
                "codex",
                "--bin",
                &target_str,
                "--name",
                "codex-listen",
                "--mode",
                "listen",
                "--port",
                &port.to_string(),
            ])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(
        listen_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&listen_out.stderr)
    );
    let listen_stdout = String::from_utf8_lossy(&listen_out.stdout);
    assert!(
        listen_stdout.contains("codex-listen") && listen_stdout.contains("call `wait`"),
        "expected minimal listen hint, got: {listen_stdout:?}"
    );
    assert!(
        !listen_stdout.contains("/agentelegraph register"),
        "must not emit /agentelegraph register when pre-registered: {listen_stdout:?}"
    );

    server.abort();

    // 3. Unreachable broker -> degrades cleanly to the /agentelegraph register prompt flow.
    let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_port = closed_listener.local_addr().unwrap().port();
    drop(closed_listener);
    let target_str = target_bin.to_string_lossy().into_owned();
    let xdg_path = xdg_state.path().to_path_buf();
    let offline_out = tokio::task::spawn_blocking(move || {
        agentelegraph_cmd()
            .env("XDG_STATE_HOME", &xdg_path)
            .args([
                "launch",
                "codex",
                "--bin",
                &target_str,
                "--name",
                "codex-offline",
                "--mode",
                "on-demand",
                "--port",
                &closed_port.to_string(),
            ])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(
        offline_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&offline_out.stderr)
    );
    let offline_stdout = String::from_utf8_lossy(&offline_out.stdout);
    assert!(
        offline_stdout.contains("/agentelegraph register as \"codex-offline\""),
        "expected fallback register prompt when broker unreachable, got: {offline_stdout:?}"
    );
}

#[cfg(unix)]
#[test]
fn launch_continue_surface_rewrite_applies_only_to_agy_and_execs_cleanly() {
    use std::io::Write;
    use std::process::Stdio;

    let state_root = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    let target_bin =
        copy_executable_fixture(bin_dir.path(), "mock-cli", "launch/launch_target_ok.sh");
    let target_str = target_bin.to_string_lossy().into_owned();

    // Seed a surface conversation mapping in XDG_STATE_HOME for CMUX_SURFACE_ID + ws.
    let mut start_child = agentelegraph_cmd()
        .current_dir(ws.path())
        .env("XDG_STATE_HOME", state_root.path())
        .env("CMUX_SURFACE_ID", "surface:continue-all")
        .env(ENV_LAUNCH_NAME, "resumed-peer")
        .args(["hook", "antigravity-session-start"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    start_child
        .stdin
        .take()
        .unwrap()
        .write_all(
            serde_json::json!({
                "conversationId": "conv-continue-all",
                "cwd": ws.path().to_string_lossy(),
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
    let start_out = start_child.wait_with_output().unwrap();
    assert!(
        start_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&start_out.stderr)
    );

    // 1. `agy -- --continue` rewrites to `--conversation=conv-continue-all` when exec'd.
    let agy_exec = agentelegraph_cmd()
        .current_dir(ws.path())
        .env_remove(ENV_LAUNCH_NAME)
        .env_remove(ENV_LAUNCH_MODE)
        .env("XDG_STATE_HOME", state_root.path())
        .env("CMUX_SURFACE_ID", "surface:continue-all")
        .args(["launch", "agy", "--bin", &target_str, "--", "--continue"])
        .output()
        .unwrap();
    assert!(
        agy_exec.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&agy_exec.stderr)
    );
    let agy_stdout = String::from_utf8_lossy(&agy_exec.stdout);
    assert!(
        agy_stdout.contains("--conversation=conv-continue-all"),
        "expected agy --continue to rewrite to --conversation=conv-continue-all: {agy_stdout:?}"
    );
    assert!(
        !agy_stdout.contains("--continue") && !agy_stdout.contains("--name"),
        "expected bare --continue replaced and no --name: {agy_stdout:?}"
    );
    assert!(
        agy_stdout.contains("preserving resumed session title"),
        "expected resumed title preservation for agy: {agy_stdout:?}"
    );

    // 2. `claude -- --continue` and `opencode -- --continue` keep `--continue` untouched and omit `--name`.
    for harness in ["claude", "opencode"] {
        let exec_out = agentelegraph_cmd()
            .current_dir(ws.path())
            .env_remove(ENV_LAUNCH_NAME)
            .env_remove(ENV_LAUNCH_MODE)
            .env("XDG_STATE_HOME", state_root.path())
            .env("CMUX_SURFACE_ID", "surface:continue-all")
            .args(["launch", harness, "--bin", &target_str, "--", "--continue"])
            .output()
            .unwrap();
        assert!(
            exec_out.status.success(),
            "{harness} exec failed: {}",
            String::from_utf8_lossy(&exec_out.stderr)
        );
        let stdout = String::from_utf8_lossy(&exec_out.stdout);
        assert!(
            stdout.contains("TARGET_OK:--continue"),
            "expected {harness} to receive literal --continue: {stdout:?}"
        );
        assert!(
            !stdout.contains("--conversation=") && !stdout.contains("--name"),
            "{harness} must not rewrite --continue or force --name: {stdout:?}"
        );
        if harness == "claude" {
            assert!(
                stdout.contains("preserving resumed session title"),
                "expected resumed title preservation for claude: {stdout:?}"
            );
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn launch_disable_and_no_agentelegraph_continue_skip_pre_registration_and_short_circuit_hooks()
 {
    use std::collections::BTreeMap;
    use std::io::Write;
    use std::process::Stdio;

    use agentelegraph::broker::BrokerService;
    use agentelegraph::config::{FlagOverrides, load_config};
    use agentelegraph::launch::ENV_LAUNCH_RESUME_TOKEN;
    use agentelegraph::server::build_router;
    use agentelegraph::storage::InMemoryStore;

    let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
        .unwrap()
        .config;
    let broker = BrokerService::new(
        Box::new(InMemoryStore::new()),
        config.sessions.clone(),
        config.display.clone(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = build_router(broker.clone(), &config);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let ws = tempfile::tempdir().unwrap();
    let xdg_state = tempfile::tempdir().unwrap();

    // 1. `--no-agentelegraph -- --continue` emits AGENTELEGRAPH_DISABLE=1, scrubs
    //    AGENTELEGRAPH_LAUNCH_* (including ENV_LAUNCH_RESUME_TOKEN), and does not pre-register.
    let env_out = agentelegraph_cmd()
        .current_dir(ws.path())
        .env("XDG_STATE_HOME", xdg_state.path())
        .env(ENV_LAUNCH_NAME, "stale-name")
        .env(ENV_LAUNCH_MODE, "listen")
        .env(ENV_LAUNCH_RESUME_TOKEN, "stale-resume-token")
        .args([
            "launch",
            "codex",
            "--no-agentelegraph",
            "--port",
            &addr.port().to_string(),
            "--bin",
            "/usr/bin/env",
            "--",
            "--continue",
        ])
        .output()
        .unwrap();
    // `/usr/bin/env --continue` exits non-zero on unknown flag, so use dry-run + direct exec of `/usr/bin/env`.
    let _ = env_out;
    let direct_env_out = agentelegraph_cmd()
        .current_dir(ws.path())
        .env("XDG_STATE_HOME", xdg_state.path())
        .env(ENV_LAUNCH_NAME, "stale-name")
        .env(ENV_LAUNCH_MODE, "listen")
        .env(ENV_LAUNCH_RESUME_TOKEN, "stale-resume-token")
        .args([
            "launch",
            "codex",
            "--no-agentelegraph",
            "--port",
            &addr.port().to_string(),
            "--bin",
            "/usr/bin/env",
        ])
        .output()
        .unwrap();
    assert!(
        direct_env_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&direct_env_out.stderr)
    );
    let env_stdout = String::from_utf8_lossy(&direct_env_out.stdout);
    assert!(
        env_stdout
            .lines()
            .any(|line| line == "AGENTELEGRAPH_DISABLE=1"),
        "expected AGENTELEGRAPH_DISABLE=1 in child env: {env_stdout}"
    );
    assert!(
        !env_stdout.contains(ENV_LAUNCH_NAME)
            && !env_stdout.contains(ENV_LAUNCH_MODE)
            && !env_stdout.contains(ENV_LAUNCH_RESUME_TOKEN),
        "expected AGENTELEGRAPH_LAUNCH_* env vars scrubbed: {env_stdout}"
    );

    let dry_continue = agentelegraph_cmd()
        .current_dir(ws.path())
        .args([
            "launch",
            "agy",
            "--no-agentelegraph",
            "--dry-run",
            "--",
            "--continue",
        ])
        .output()
        .unwrap();
    assert!(dry_continue.status.success());
    let dry_stdout = String::from_utf8_lossy(&dry_continue.stdout);
    assert!(
        dry_stdout.contains("AGENTELEGRAPH_DISABLE=1") && dry_stdout.contains("--continue"),
        "unexpected dry-run stdout: {dry_stdout:?}"
    );

    // 2. All Claude and Antigravity hook entrypoints short-circuit cleanly under AGENTELEGRAPH_DISABLE=1.
    let claude_hooks = [
        "claude-session-start",
        "claude-prompt-submit",
        "claude-pre-register",
        "claude-post-register",
        "claude-post-wait-for-message",
    ];
    for hook in claude_hooks {
        let mut child = agentelegraph_cmd()
            .current_dir(ws.path())
            .env("XDG_STATE_HOME", xdg_state.path())
            .env("AGENTELEGRAPH__SERVER__PORT", addr.port().to_string())
            .env(ENV_DISABLE, "1")
            .env(ENV_LAUNCH_NAME, "disabled-claude")
            .args(["hook", hook])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let _ = child.stdin.take().unwrap().write_all(
            serde_json::json!({
                "session_id": "claude-disabled",
                "cwd": ws.path().to_string_lossy(),
                "prompt": "/agentelegraph register as \"disabled-claude\"",
                "tool_name": "mcp__agentelegraph__register",
                "tool_input": {}
            })
            .to_string()
            .as_bytes(),
        );
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "disabled {hook} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            out.stdout.is_empty(),
            "disabled {hook} should emit empty stdout, got: {:?}",
            String::from_utf8_lossy(&out.stdout)
        );
    }

    let agy_hooks = [
        ("antigravity-session-start", "{}"),
        ("antigravity-pre-register", "{\"decision\":\"allow\"}"),
        ("antigravity-prompt-submit", "{}"),
        ("antigravity-post-register", "{}"),
        ("antigravity-stop", "{}"),
        ("antigravity-post-invocation", "{}"),
    ];
    for (hook, expected_stdout) in agy_hooks {
        let mut child = agentelegraph_cmd()
            .current_dir(ws.path())
            .env("XDG_STATE_HOME", xdg_state.path())
            .env("AGENTELEGRAPH__SERVER__PORT", addr.port().to_string())
            .env(ENV_DISABLE, "1")
            .env(ENV_LAUNCH_NAME, "disabled-agy")
            .args(["hook", hook])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let _ = child.stdin.take().unwrap().write_all(
            serde_json::json!({
                "conversationId": "conv-disabled",
                "cwd": ws.path().to_string_lossy(),
                "lastUserInput": "/agentelegraph register as \"disabled-agy\"",
                "tool_name": "mcp_agentelegraph_broker_register",
                "tool_input": {}
            })
            .to_string()
            .as_bytes(),
        );
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "disabled {hook} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            expected_stdout,
            "unexpected stdout for disabled {hook}"
        );
    }

    // Broker must have zero registered sessions because everything was disabled.
    let agentelegraph::core::QueryResponse::Sessions(listed) = broker
        .query(agentelegraph::core::Query::default(), None)
        .await
        .unwrap()
        .data
    else {
        panic!("expected sessions response");
    };
    assert!(
        listed.is_empty(),
        "expected zero sessions registered under AGENTELEGRAPH_DISABLE=1, got: {:?}",
        listed
    );

    server.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn cross_harness_pre_registered_on_demand_and_send_only_sessions_succeed_without_session_not_bound()
 {
    use std::collections::BTreeMap;

    use agentelegraph::broker::BrokerService;
    use agentelegraph::config::{FlagOverrides, load_config};
    use agentelegraph::core::{Query, RegisterMode};
    use agentelegraph::hooks::HookDecision;
    use agentelegraph::hooks::antigravity::{
        AntigravitySessionStartEnv, evaluate_pre_register_with_state, handle_session_start_at,
    };
    use agentelegraph::hooks::claude::{
        ClaudeHookEnv, evaluate_pre_register_with_env, handle_session_start_with_env,
    };
    use agentelegraph::protocol::mcp::{AckMessageParams, RevokeMessageParams, SendMessageParams};
    use agentelegraph::server::build_router;
    use agentelegraph::storage::sqlite::SqliteStore;

    let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
        .unwrap()
        .config;
    let broker = BrokerService::new(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        config.sessions.clone(),
        config.display.clone(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = build_router(broker.clone(), &config);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let ws = tempfile::tempdir().unwrap();
    let xdg_state = tempfile::tempdir().unwrap();
    let ws_str = ws.path().to_string_lossy().into_owned();
    let broker_url = format!("http://{addr}");

    // 1. Codex pre-registered in on-demand mode via `agentelegraph launch codex`.
    let codex_target = copy_executable_fixture(ws.path(), "codex-ok", "launch/launch_target_ok.sh");
    let ws_path_1 = ws.path().to_path_buf();
    let xdg_1 = xdg_state.path().to_path_buf();
    let port_str = addr.port().to_string();
    let codex_launch = tokio::task::spawn_blocking(move || {
        agentelegraph_cmd()
            .current_dir(ws_path_1)
            .env("XDG_STATE_HOME", xdg_1)
            .args([
                "launch",
                "codex",
                "--bin",
                codex_target.to_str().unwrap(),
                "--name",
                "codex-od",
                "--mode",
                "on-demand",
                "--port",
                &port_str,
            ])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(
        codex_launch.status.success(),
        "codex launch failed: {}",
        String::from_utf8_lossy(&codex_launch.stderr)
    );

    // 2. Claude pre-registered in on-demand mode via SessionStart hook.
    let claude_secrets_dir = xdg_state.path().join("agentelegraph").join("secrets");
    let claude_env = ClaudeHookEnv {
        launch_mode: Some("on-demand".to_owned()),
        launch_name: Some("claude-od".to_owned()),
        secrets_dir: Some(claude_secrets_dir.clone()),
        broker_base_url: Some(broker_url.clone()),
        ..ClaudeHookEnv::default()
    };
    let claude_start = handle_session_start_with_env(
        &serde_json::json!({
            "session_id": "claude-uuid-od",
            "cwd": ws_str,
        })
        .to_string(),
        &claude_env,
    )
    .await;
    assert!(claude_start.pre_registered);

    // 3. Antigravity pre-registered in send-only mode via SessionStart hook.
    let agy_state_dir = xdg_state.path().join("agentelegraph").join("antigravity");
    let agy_env = AntigravitySessionStartEnv {
        launch_name: Some("agy-so".to_owned()),
        launch_mode: Some(RegisterMode::SendOnly),
        state_dir: Some(agy_state_dir.clone()),
        cwd: Some(ws.path().to_path_buf()),
        broker_base_url: Some(broker_url.clone()),
        ..AntigravitySessionStartEnv::default()
    };
    let agy_start = handle_session_start_at(
        &serde_json::json!({
            "conversationId": "conv-agy-so",
            "cwd": ws_str,
        })
        .to_string(),
        &agy_env,
        1_000,
    )
    .await;
    assert_eq!(agy_start.mux_title.as_deref(), Some("agy-so"));

    // 4. Codex CLI fast-paths (`send`, `revoke`, `query messages`) resolve credentials from
    //    `codex/` via state_store without explicit `--secret`.
    let ws_path_2 = ws.path().to_path_buf();
    let xdg_2 = xdg_state.path().to_path_buf();
    let port_str_2 = addr.port().to_string();
    let codex_send = tokio::task::spawn_blocking(move || {
        agentelegraph_cmd()
            .current_dir(ws_path_2)
            .env("XDG_STATE_HOME", xdg_2)
            .args([
                "send",
                "--port",
                &port_str_2,
                "--from",
                "codex-od",
                "--require-ack",
                "claude-od",
                "hello from codex",
            ])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(
        codex_send.status.success(),
        "codex CLI send failed: {}",
        String::from_utf8_lossy(&codex_send.stderr)
    );

    let ws_path_3 = ws.path().to_path_buf();
    let xdg_3 = xdg_state.path().to_path_buf();
    let port_str_3 = addr.port().to_string();
    let codex_query = tokio::task::spawn_blocking(move || {
        agentelegraph_cmd()
            .current_dir(ws_path_3)
            .env("XDG_STATE_HOME", xdg_3)
            .args([
                "query",
                "messages",
                "--port",
                &port_str_3,
                "--session-id",
                "codex-od",
            ])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(
        codex_query.status.success(),
        "codex CLI query failed: {}",
        String::from_utf8_lossy(&codex_query.stderr)
    );

    // 5. Claude PreToolUse patches `send`, `revoke`, `ack`, and `query(view: "messages")` so
    //    direct broker calls with `bound_session: None` (--direct-http parity) succeed cleanly.
    let claude_query_decision = evaluate_pre_register_with_env(
        &serde_json::json!({
            "session_id": "claude-uuid-od",
            "tool_name": "mcp__agentelegraph__query",
            "tool_input": { "view": "messages", "include_body": true }
        })
        .to_string(),
        &claude_env,
    )
    .unwrap();
    let HookDecision::AllowWithUpdatedInput(claude_query_input) = claude_query_decision else {
        panic!("expected updatedInput for claude query");
    };
    let claude_query: Query = serde_json::from_value(claude_query_input.clone()).unwrap();
    let claude_caller = claude_query_input["caller_session"].as_str().unwrap();
    let claude_secret = claude_query_input["session_secret"].as_str().unwrap();
    let http_client = reqwest::Client::builder().no_proxy().build().unwrap();
    let claude_query_resp = http_client
        .post(format!("{broker_url}/query"))
        .header("X-Agentelegraph-Session-Id", claude_caller)
        .header("X-Agentelegraph-Session-Secret", claude_secret)
        .json(&claude_query)
        .send()
        .await
        .unwrap();
    assert!(
        claude_query_resp.status().is_success(),
        "claude direct-http query must succeed without SessionNotBound: {}",
        claude_query_resp.status()
    );
    let claude_query_body: serde_json::Value = claude_query_resp.json().await.unwrap();
    let codex_msg_id = claude_query_body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["from_session"] == "codex-od")
        .expect("expected message from codex-od")["id"]
        .as_i64()
        .unwrap();

    // Claude acks codex's message using PreToolUse-patched arguments.
    let claude_ack_decision = evaluate_pre_register_with_env(
        &serde_json::json!({
            "session_id": "claude-uuid-od",
            "tool_name": "mcp__agentelegraph__ack",
            "tool_input": { "message_id": codex_msg_id, "status": "accepted" }
        })
        .to_string(),
        &claude_env,
    )
    .unwrap();
    let HookDecision::AllowWithUpdatedInput(claude_ack_input) = claude_ack_decision else {
        panic!("expected updatedInput for claude ack");
    };
    let ack_params: AckMessageParams = serde_json::from_value(claude_ack_input).unwrap();
    let ack_resp = broker
        .ack_message(ack_params, None)
        .await
        .expect("claude direct-http ack must succeed without SessionNotBound");
    assert_eq!(
        ack_resp.data.message.ack_state,
        agentelegraph::core::AckState::Accepted
    );

    // 6. Antigravity send-only session uses PreToolUse-patched `send`, `revoke`, and `query`
    //    with `bound_session: None` (--direct-http parity).
    let agy_send_outcome = evaluate_pre_register_with_state(
        &serde_json::json!({
            "conversationId": "conv-agy-so",
            "tool_name": "mcp_agentelegraph_broker_send",
            "tool_input": { "to_session": "codex-od", "body": "ephemeral note" }
        })
        .to_string(),
        None,
        Some(&agy_state_dir),
        None,
        2_000,
    )
    .await
    .unwrap();
    let HookDecision::AllowWithUpdatedInput(agy_send_input) = agy_send_outcome.decision else {
        panic!("expected updatedInput for antigravity send");
    };
    let send_params: SendMessageParams = serde_json::from_value(agy_send_input).unwrap();
    let sent = broker
        .send_message(send_params, None)
        .await
        .expect("antigravity direct-http send must succeed without SessionNotBound");
    let sent_msg_id = sent.data.message.as_ref().unwrap().id;

    let agy_revoke_outcome = evaluate_pre_register_with_state(
        &serde_json::json!({
            "conversationId": "conv-agy-so",
            "tool_name": "mcp_agentelegraph_broker_revoke",
            "tool_input": { "message_id": sent_msg_id.as_i64() }
        })
        .to_string(),
        None,
        Some(&agy_state_dir),
        None,
        2_500,
    )
    .await
    .unwrap();
    let HookDecision::AllowWithUpdatedInput(agy_revoke_input) = agy_revoke_outcome.decision else {
        panic!("expected updatedInput for antigravity revoke");
    };
    let revoke_params: RevokeMessageParams = serde_json::from_value(agy_revoke_input).unwrap();
    let revoked = broker
        .revoke_message(revoke_params, None)
        .await
        .expect("antigravity direct-http revoke must succeed without SessionNotBound");
    assert_eq!(revoked.data.message.id, sent_msg_id);

    let agy_query_outcome = evaluate_pre_register_with_state(
        &serde_json::json!({
            "conversationId": "conv-agy-so",
            "tool_name": "mcp_agentelegraph_broker_query",
            "tool_input": { "view": "messages", "include_body": true }
        })
        .to_string(),
        None,
        Some(&agy_state_dir),
        None,
        3_000,
    )
    .await
    .unwrap();
    let HookDecision::AllowWithUpdatedInput(agy_query_input) = agy_query_outcome.decision else {
        panic!("expected updatedInput for antigravity query");
    };
    let agy_query: Query = serde_json::from_value(agy_query_input.clone()).unwrap();
    let agy_caller = agy_query_input["caller_session"].as_str().unwrap();
    let agy_secret = agy_query_input["session_secret"].as_str().unwrap();
    let agy_query_resp = http_client
        .post(format!("{broker_url}/query"))
        .header("X-Agentelegraph-Session-Id", agy_caller)
        .header("X-Agentelegraph-Session-Secret", agy_secret)
        .json(&agy_query)
        .send()
        .await
        .unwrap();
    assert!(
        agy_query_resp.status().is_success(),
        "antigravity direct-http query must succeed without SessionNotBound: {}",
        agy_query_resp.status()
    );

    server.abort();
}
