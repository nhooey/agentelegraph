#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::process::Command;
use std::time::{Duration, Instant};

use axum::Router;
use axum::http::StatusCode;
use axum::routing::get;
use tokio::net::TcpListener;

use agentelegraph::healthz::EXIT_BROKER_UNAVAILABLE;

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_agentelegraph")
}

#[cfg(unix)]
fn write_executable_script(dir: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    // u=rwx,go=rx
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[test]
fn launch_dry_run_with_bin_override_prints_exact_path_and_harness_flags() {
    let output = Command::new(bin_path())
        .args([
            "launch",
            "agy",
            "--bin",
            "/opt/wrappers/agy-env",
            "--name",
            "demo-session",
            "--dry-run",
            "--",
            "--model",
            "fast",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.trim(),
        "AGENTELEGRAPH_LAUNCH_MODE=listen AGENTELEGRAPH_LAUNCH_NAME=demo-session /opt/wrappers/agy-env --model fast --prompt-interactive '/agentelegraph register as \"demo-session\"'"
    );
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
    write_executable_script(
        &trap_dir,
        "agy",
        "#!/bin/sh\necho 'RECURSION_TRAP_TRIGGERED' >&2\nexit 99\n",
    );

    // Explicit target binary passed via `--bin` that prints its argv and succeeds.
    let target_bin = write_executable_script(
        &target_dir,
        "agy-env",
        "#!/bin/sh\nprintf 'TARGET_OK:%s\\n' \"$*\"\n",
    );

    let output = Command::new(bin_path())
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
            "TARGET_OK:--resume --prompt-interactive /agentelegraph register as \"no-recursion\""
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

    let unreachable = Command::new(bin_path())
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
            tokio::time::sleep(Duration::from_secs(2)).await;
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
        Command::new(bin_path())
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
    let target_bin = write_executable_script(
        temp.path(),
        "agy-env",
        "#!/bin/sh\nprintf 'HEALTHY_LAUNCH:%s\\n' \"$*\"\n",
    );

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
        Command::new(bin_path())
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
            "HEALTHY_LAUNCH:--prompt-interactive /agentelegraph register as \"healthy-peer\""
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

    use portable_pty::{CommandBuilder, PtySize, native_pty_system};
    use tokio_util::sync::CancellationToken;

    use agentelegraph::broker::BrokerService;
    use agentelegraph::config::{FlagOverrides, load_config};
    use agentelegraph::protocol::mcp::{RegisterParams, WaitForMessageParams};
    use agentelegraph::server::build_router;
    use agentelegraph::storage::InMemoryStore;

    let fixture =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mock_agy_exit_hang.sh");
    assert!(
        fixture.exists(),
        "missing mock agy fixture at {}",
        fixture.display()
    );

    let ws = tempfile::tempdir().unwrap();
    let release_named = ws.path().join("release-named");
    let release_resumed = ws.path().join("release-resumed");

    let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
        .unwrap()
        .config;
    let broker = BrokerService::new(Box::new(InMemoryStore::new()), config.sessions.clone());

    let reg_named = broker
        .register(
            RegisterParams {
                session_id: Some("agy-pty-named".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: ws.path().to_string_lossy().into_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: None,
            },
            None,
            None,
        )
        .await
        .unwrap();

    let reg_resumed = broker
        .register(
            RegisterParams {
                session_id: Some("agy-resumed-renamed".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: ws.path().to_string_lossy().into_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: None,
            },
            None,
            None,
        )
        .await
        .unwrap();

    let broker_for_named = broker.clone();
    let release_named_clone = release_named.clone();
    let named_waiter = tokio::spawn(async move {
        let (_, resp) = broker_for_named
            .wait_for_message(
                WaitForMessageParams {
                    session_id: Some("agy-pty-named".to_owned()),
                    session_secret: Some(reg_named.session_secret),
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
        if resp.cancelled {
            std::fs::write(&release_named_clone, b"released").unwrap();
        }
        resp.cancelled
    });

    let broker_for_resumed = broker.clone();
    let release_resumed_clone = release_resumed.clone();
    let resumed_waiter = tokio::spawn(async move {
        let (_, resp) = broker_for_resumed
            .wait_for_message(
                WaitForMessageParams {
                    session_id: Some("agy-resumed-renamed".to_owned()),
                    session_secret: Some(reg_resumed.session_secret),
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
        if resp.cancelled {
            std::fs::write(&release_resumed_clone, b"released").unwrap();
        }
        resp.cancelled
    });

    tokio::time::sleep(Duration::from_millis(50)).await;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = build_router(broker, &config);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // Helper that spawns `agentelegraph launch agy` inside an outer PTY so it sees a real TTY.
    let run_in_outer_pty =
        |args: Vec<String>, cwd: PathBuf, release_path: PathBuf, mock_exit_code: &str| {
            let exit_code_str = mock_exit_code.to_owned();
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
                let mut cmd = CommandBuilder::new(bin_path());
                cmd.args(&args);
                cmd.cwd(cwd);
                cmd.env("MOCK_AGY_RELEASE_FILE", release_path);
                cmd.env("MOCK_AGY_EXIT_CODE", exit_code_str);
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

    // 1. Explicit `--name` cancels only `agy-pty-named` and propagates exit code 7.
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
        "sibling session waiter must remain parked when explicit --name matched"
    );

    // 2. Resumed launch (`--continue`, no `--name`) resolves `agy-resumed-renamed` via workspace.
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
        ),
    )
    .await
    .expect("resumed PTY launch must unblock via workspace lookup")
    .unwrap();
    assert_eq!(code_2, 0, "expected exit code 0; output={out_2:?}");
    assert!(
        tokio::time::timeout(Duration::from_secs(2), resumed_waiter)
            .await
            .unwrap()
            .unwrap()
    );

    server.abort();
}
