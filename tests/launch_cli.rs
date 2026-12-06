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
