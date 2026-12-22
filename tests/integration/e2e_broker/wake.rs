use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tempfile::tempdir;

use agentelegraph::broker::{ManualClock, ResolvedStaticIdentity, ResolvedWakeConfig};
use agentelegraph::core::{SessionId, SessionSecret};

use super::support::{McpHttpClient, TestServer};

fn write_executable_wake_script(script_path: &Path, output_path: &Path) {
    let script = format!(
        "#!/bin/sh\nset -eu\n{{\n  printf 'ARGS=%s\\n' \"$*\"\n  printf 'PWD=%s\\n' \"$(pwd)\"\n  printf 'SESSION_ID=%s\\n' \"${{AGENTELEGRAPH_SESSION_ID:-}}\"\n  printf 'MESSAGE_ID=%s\\n' \"${{AGENTELEGRAPH_MESSAGE_ID:-}}\"\n  printf 'FROM_SESSION=%s\\n' \"${{AGENTELEGRAPH_FROM_SESSION:-}}\"\n  printf 'THREAD_ID=%s\\n' \"${{AGENTELEGRAPH_THREAD_ID:-}}\"\n  printf 'HOST=%s\\n' \"${{AGENTELEGRAPH_HOST:-}}\"\n  printf 'PORT=%s\\n' \"${{AGENTELEGRAPH_PORT:-}}\"\n  printf 'CFG_HOST=%s\\n' \"${{AGENTELEGRAPH__SERVER__HOST:-}}\"\n  printf 'CFG_PORT=%s\\n' \"${{AGENTELEGRAPH__SERVER__PORT:-}}\"\n  printf 'SCRUBBED_SECRET=%s\\n' \"${{AGENTELEGRAPH_SESSION_SECRET:-<absent>}}\"\n  printf 'SCRUBBED_CLAUDE=%s\\n' \"${{CLAUDECODE:-<absent>}}\"\n  printf 'COUNT_MARK\\n'\n}} >> \"{}\"\n",
        output_path.display()
    );
    agentelegraph::util::fs::write_atomic(script_path, script.as_bytes()).unwrap();
    let mut perms = std::fs::metadata(script_path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(script_path, perms).unwrap();
}

#[tokio::test]
async fn e2e_cold_start_wake_command_spawns_with_sanitized_env_and_skips_when_listening() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("wake_e2e.sqlite3");
    let work_dir = dir.path().join("worker-cwd");
    std::fs::create_dir_all(&work_dir).unwrap();
    let canonical_work_dir = std::fs::canonicalize(&work_dir).unwrap();

    let script_path = dir.path().join("wake-worker.sh");
    let output_path = dir.path().join("wake-invocations.log");
    write_executable_wake_script(&script_path, &output_path);

    let clock = ManualClock::from_millis(100_000).unwrap();
    let worker_id = SessionId::parse("headless-worker").unwrap();
    let worker_secret = SessionSecret::parse("headless-worker-secret-01").unwrap();
    let static_identities = BTreeMap::from([(
        worker_id.clone(),
        ResolvedStaticIdentity {
            secret: worker_secret.clone(),
            secret_env: Some("HEADLESS_WORKER_SECRET".to_owned()),
            allow_takeover: true,
            description: Some("Headless worker".to_owned()),
            roles: BTreeSet::new(),
            wake: Some(ResolvedWakeConfig {
                command: vec![
                    script_path.display().to_string(),
                    "--mode".to_owned(),
                    "one-shot".to_owned(),
                ],
                cooldown_seconds: 30,
                timeout_seconds: 30,
                working_dir: Some(canonical_work_dir.clone()),
            }),
        },
    )]);

    let options = TestServer::default_broker_options()
        .with_clock(Arc::new(clock.clone()))
        .with_static_identities(static_identities);
    let server =
        TestServer::start_with_broker_options(&db_path, Some(Duration::from_secs(15)), options)
            .await;
    let expected_port = server
        .base_url
        .rsplit(':')
        .next()
        .expect("server base_url must contain port")
        .to_owned();

    // Register ONLY the coordinator (do NOT pre-register `headless-worker`: tests cold-start wake).
    let mut coord = McpHttpClient::connect(&server.base_url, "coord-client").await;
    coord
        .call_tool(
            "register",
            json!({
                "session_id": "coord",
                "vendor": "codex",
                "workspace": "/repo/coord",
                "mode": "send-only"
            }),
        )
        .await;

    // 1. Cold-start send with adversarial control chars in thread_id -> wakes worker cleanly.
    let sent = coord
        .call_tool(
            "send",
            json!({
                "to_session": "headless-worker",
                "thread_id": "Nightly\0Build\nSafe",
                "body": "sensitive-payload-never-in-env"
            }),
        )
        .await;
    let message_id = sent["message"]["id"].as_i64().unwrap();
    server.drain_wake_tasks().await;

    let log = std::fs::read_to_string(&output_path).unwrap();
    assert!(log.contains("ARGS=--mode one-shot\n"), "log:\n{log}");
    assert!(
        log.contains(&format!("PWD={}\n", canonical_work_dir.display())),
        "log:\n{log}"
    );
    assert!(log.contains("SESSION_ID=headless-worker\n"), "log:\n{log}");
    assert!(
        log.contains(&format!("MESSAGE_ID={message_id}\n")),
        "log:\n{log}"
    );
    assert!(log.contains("FROM_SESSION=coord\n"), "log:\n{log}");
    assert!(log.contains("THREAD_ID=NightlyBuildSafe\n"), "log:\n{log}");
    assert!(log.contains("HOST=127.0.0.1\n"), "log:\n{log}");
    assert!(
        log.contains(&format!("PORT={expected_port}\n")),
        "log:\n{log}"
    );
    assert!(log.contains("CFG_HOST=127.0.0.1\n"), "log:\n{log}");
    assert!(
        log.contains(&format!("CFG_PORT={expected_port}\n")),
        "log:\n{log}"
    );
    assert!(
        log.contains("SCRUBBED_SECRET=<absent>\n"),
        "AGENTELEGRAPH_SESSION_SECRET must be scrubbed; log:\n{log}"
    );
    assert!(
        log.contains("SCRUBBED_CLAUDE=<absent>\n"),
        "CLAUDECODE must be scrubbed; log:\n{log}"
    );
    assert!(
        !log.contains("sensitive-payload-never-in-env"),
        "message body must never leak into wake command args or env:\n{log}"
    );

    // Woken bot registers with its pre-provisioned secret and drains the cold-start message.
    let mut worker = McpHttpClient::connect(&server.base_url, "worker-client").await;
    worker
        .call_tool(
            "register",
            json!({
                "session_id": "headless-worker",
                "vendor": "codex",
                "workspace": canonical_work_dir.display().to_string(),
                "session_secret": worker_secret.as_str(),
                "mode": "on-demand"
            }),
        )
        .await;
    let drained = worker
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(drained["messages"].as_array().unwrap().len(), 1);

    // Advance ManualClock past the 30s cooldown deterministically (zero wall-clock sleep).
    clock.advance_secs(60);

    // 2. Park an active `wait` listener on `headless-worker` and send a second message.
    let mut worker_waiter = worker.clone();
    let wait_task = tokio::spawn(async move {
        worker_waiter
            .call_tool("wait", json!({ "timeout_seconds": 10 }))
            .await
    });
    coord
        .wait_for_session_status("headless-worker", "listening", true)
        .await;

    coord
        .call_tool(
            "send",
            json!({
                "to_session": "headless-worker",
                "thread_id": "Active-Waiter",
                "body": "delivered directly to parked listener"
            }),
        )
        .await;

    let waited = wait_task.await.unwrap();
    assert_eq!(waited["messages"].as_array().unwrap().len(), 1);

    // Drain any wake tasks deterministically and confirm invocation count stayed 1.
    server.drain_wake_tasks().await;
    let final_log = std::fs::read_to_string(&output_path).unwrap();
    let invocation_count = final_log.matches("COUNT_MARK").count();
    assert_eq!(
        invocation_count, 1,
        "active listener must suppress wake_command; log:\n{final_log}"
    );

    server.stop().await;
}
