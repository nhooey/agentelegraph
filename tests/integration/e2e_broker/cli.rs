use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::net::TcpListener;

use agentelegraph::broker::BrokerOptions;
use agentelegraph::config::{FlagOverrides, load_config};
use agentelegraph::server::DEFAULT_SSE_KEEP_ALIVE;

use crate::common::{agentelegraph_tokio_cmd, wait_until};

use super::support::{McpHttpClient, TestServer};

#[tokio::test]
async fn e2e_cli_query_unread_and_messages_uniform_query_mode() {
    let server = TestServer::start_in_memory().await;
    let port = server.port().to_string();

    let mut alice = McpHttpClient::connect(&server.base_url, "alice").await;
    let alice_reg = alice
        .call_tool(
            "register",
            json!({
                "session_id": "alice",
                "vendor": "antigravity",
                "workspace": "/repo/app",
                "mode": "listen"
            }),
        )
        .await;
    let _alice_secret = alice_reg["session_secret"].as_str().unwrap().to_owned();

    let mut bob = McpHttpClient::connect(&server.base_url, "bob").await;
    let bob_reg = bob
        .call_tool(
            "register",
            json!({
                "session_id": "bob",
                "vendor": "codex",
                "workspace": "/repo/app",
                "mode": "listen"
            }),
        )
        .await;
    let bob_secret = bob_reg["session_secret"].as_str().unwrap().to_owned();

    let sent_alpha = alice
        .call_tool(
            "send",
            json!({
                "to_session": "bob",
                "thread_id": "alpha",
                "body": "secret alpha payload"
            }),
        )
        .await;
    let alpha_id = sent_alpha["message"]["id"].as_i64().unwrap();

    alice
        .call_tool(
            "send",
            json!({
                "to_session": "bob",
                "thread_id": "beta",
                "body": "secret beta payload"
            }),
        )
        .await;

    // 1. `query sessions --json` and filtered human output.
    let q_sessions_out = agentelegraph_tokio_cmd()
        .args(["query", "sessions", "--port", &port, "--json"])
        .output()
        .await
        .unwrap();
    assert!(
        q_sessions_out.status.success(),
        "query sessions --json failed: {}",
        String::from_utf8_lossy(&q_sessions_out.stderr)
    );
    let q_sessions: Value = serde_json::from_slice(&q_sessions_out.stdout).unwrap();
    assert_eq!(q_sessions["view"], "sessions");
    assert_eq!(q_sessions["items"].as_array().unwrap().len(), 2);

    let q_vendor_out = agentelegraph_tokio_cmd()
        .args(["query", "sessions", "--vendor", "codex", "--port", &port])
        .output()
        .await
        .unwrap();
    assert!(q_vendor_out.status.success());
    let q_vendor_stdout = String::from_utf8_lossy(&q_vendor_out.stdout);
    assert!(q_vendor_stdout.contains("bob"), "got: {q_vendor_stdout}");
    assert!(!q_vendor_stdout.contains("alice"), "got: {q_vendor_stdout}");

    // 2. `query messages --no-body --json`, `query threads --json`, and `query summary --group-by to --json`.
    let q_msgs_out = agentelegraph_tokio_cmd()
        .args(["query", "messages", "--no-body", "--port", &port, "--json"])
        .output()
        .await
        .unwrap();
    assert!(
        q_msgs_out.status.success(),
        "query messages --no-body failed: {}",
        String::from_utf8_lossy(&q_msgs_out.stderr)
    );
    let q_msgs: Value = serde_json::from_slice(&q_msgs_out.stdout).unwrap();
    assert_eq!(q_msgs["view"], "messages");
    assert_eq!(q_msgs["items"].as_array().unwrap().len(), 2);
    assert!(q_msgs["items"][0].get("body").is_none());

    let q_threads_out = agentelegraph_tokio_cmd()
        .args(["query", "threads", "--port", &port, "--json"])
        .output()
        .await
        .unwrap();
    assert!(q_threads_out.status.success());
    let q_threads: Value = serde_json::from_slice(&q_threads_out.stdout).unwrap();
    assert_eq!(q_threads["view"], "threads");
    assert_eq!(q_threads["items"].as_array().unwrap().len(), 2);

    let q_summary_out = agentelegraph_tokio_cmd()
        .args([
            "query",
            "summary",
            "--group-by",
            "unread-by-recipient",
            "--port",
            &port,
            "--json",
        ])
        .output()
        .await
        .unwrap();
    assert!(
        q_summary_out.status.success(),
        "query summary failed: {}",
        String::from_utf8_lossy(&q_summary_out.stderr)
    );
    let q_summary: Value = serde_json::from_slice(&q_summary_out.stdout).unwrap();
    assert_eq!(q_summary["view"], "summary");
    assert_eq!(q_summary["items"][0]["key"], "bob");
    assert_eq!(q_summary["items"][0]["count"], 2);

    // 3. `unread` defaults to metadata-only (unauthenticated) and hides bodies.
    let unread_meta_out = agentelegraph_tokio_cmd()
        .args(["unread", "--port", &port, "--json"])
        .output()
        .await
        .unwrap();
    assert!(
        unread_meta_out.status.success(),
        "default metadata-only unread failed: {}",
        String::from_utf8_lossy(&unread_meta_out.stderr)
    );
    let unread_meta: Value = serde_json::from_slice(&unread_meta_out.stdout).unwrap();
    assert_eq!(unread_meta["view"], "messages");
    assert_eq!(unread_meta["items"].as_array().unwrap().len(), 2);
    for item in unread_meta["items"].as_array().unwrap() {
        assert!(
            item.get("body").is_none(),
            "default unread must omit body: {item}"
        );
    }

    // 4. `unread --include-body` with caller credentials returns message bodies.
    let unread_body_out = agentelegraph_tokio_cmd()
        .args([
            "unread",
            "--include-body",
            "--thread",
            "alpha",
            "--session-id",
            "bob",
            "--session-secret",
            &bob_secret,
            "--port",
            &port,
            "--json",
        ])
        .output()
        .await
        .unwrap();
    assert!(
        unread_body_out.status.success(),
        "unread --include-body failed: {}",
        String::from_utf8_lossy(&unread_body_out.stderr)
    );
    let unread_body: Value = serde_json::from_slice(&unread_body_out.stdout).unwrap();
    assert_eq!(unread_body["items"].as_array().unwrap().len(), 1);
    assert_eq!(unread_body["items"][0]["id"], alpha_id);
    assert_eq!(unread_body["items"][0]["body"], "secret alpha payload");

    // 5. `messages` uniform-query mode (`--state pending --no-body` and authenticated `--to`).
    let msgs_query_meta_out = agentelegraph_tokio_cmd()
        .args([
            "messages",
            "--state",
            "pending",
            "--no-body",
            "--sort",
            "created-asc",
            "--port",
            &port,
            "--json",
        ])
        .output()
        .await
        .unwrap();
    assert!(
        msgs_query_meta_out.status.success(),
        "messages uniform-query --no-body failed: {}",
        String::from_utf8_lossy(&msgs_query_meta_out.stderr)
    );
    let msgs_query_meta: Value = serde_json::from_slice(&msgs_query_meta_out.stdout).unwrap();
    assert_eq!(msgs_query_meta["view"], "messages");
    assert_eq!(msgs_query_meta["items"].as_array().unwrap().len(), 2);
    assert_eq!(msgs_query_meta["items"][0]["id"], alpha_id);
    assert!(msgs_query_meta["items"][0].get("body").is_none());

    let msgs_query_body_out = agentelegraph_tokio_cmd()
        .args([
            "messages",
            "--state",
            "pending",
            "--to",
            "bob",
            "--thread",
            "beta",
            "--session-id",
            "bob",
            "--secret",
            &bob_secret,
            "--port",
            &port,
            "--json",
        ])
        .output()
        .await
        .unwrap();
    assert!(
        msgs_query_body_out.status.success(),
        "messages uniform-query authenticated failed: {}",
        String::from_utf8_lossy(&msgs_query_body_out.stderr)
    );
    let msgs_query_body: Value = serde_json::from_slice(&msgs_query_body_out.stdout).unwrap();
    assert_eq!(msgs_query_body["view"], "messages");
    assert_eq!(msgs_query_body["items"].as_array().unwrap().len(), 1);
    assert_eq!(msgs_query_body["items"][0]["body"], "secret beta payload");

    server.stop().await;
}

#[tokio::test]
async fn e2e_cli_wait_revoke_and_cancel_waiter() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("cli-wait-revoke.sqlite3");
    let admin_token = "cli-test-admin-token";
    let admin_token_file = dir.path().join("admin.token");
    agentelegraph::util::fs::write_owner_only_atomic(&admin_token_file, admin_token.as_bytes())
        .unwrap();
    let user_yaml = format!(
        "server:\n  admin_token_file: \"{}\"\n",
        admin_token_file.display()
    );
    let flags = FlagOverrides {
        host: Some("127.0.0.1".to_owned()),
        port: Some(7337),
        db_path: Some(db_path.display().to_string()),
        ..FlagOverrides::default()
    };
    let config = load_config(
        Some((std::path::Path::new("admin.yaml"), &user_yaml)),
        &BTreeMap::new(),
        &flags,
    )
    .unwrap()
    .config;
    let options = BrokerOptions::new(config.sessions.clone(), config.display.clone())
        .with_messages_config(config.messages.clone());
    let server = TestServer::start_with_config(
        &db_path,
        config,
        Some(DEFAULT_SSE_KEEP_ALIVE),
        options,
        false,
    )
    .await;
    let port = server.port().to_string();

    let mut alice = McpHttpClient::connect(&server.base_url, "alice").await;
    let alice_reg = alice
        .call_tool(
            "register",
            json!({
                "session_id": "alice",
                "vendor": "antigravity",
                "workspace": "/repo/app",
                "mode": "listen"
            }),
        )
        .await;
    let alice_secret = alice_reg["session_secret"].as_str().unwrap().to_owned();

    let mut bob = McpHttpClient::connect(&server.base_url, "bob").await;
    let bob_reg = bob
        .call_tool(
            "register",
            json!({
                "session_id": "bob",
                "vendor": "antigravity",
                "workspace": "/repo/app",
                "mode": "listen"
            }),
        )
        .await;
    let bob_secret = bob_reg["session_secret"].as_str().unwrap().to_owned();

    // 1. `revoke` an unread message over CLI.
    let sent_revoke = alice
        .call_tool(
            "send",
            json!({
                "to_session": "bob",
                "body": "retract me"
            }),
        )
        .await;
    let revoke_id = sent_revoke["message"]["id"].as_i64().unwrap();

    let revoke_out = agentelegraph_tokio_cmd()
        .args([
            "revoke",
            &revoke_id.to_string(),
            "--from",
            "alice",
            "--secret",
            &alice_secret,
            "--port",
            &port,
            "--json",
        ])
        .output()
        .await
        .unwrap();
    assert!(
        revoke_out.status.success(),
        "revoke CLI failed: {}",
        String::from_utf8_lossy(&revoke_out.stderr)
    );
    let revoked_json: Value = serde_json::from_slice(&revoke_out.stdout).unwrap();
    assert_eq!(revoked_json["message"]["state"], "revoked");

    // 2. `wait --timeout 0` sees empty inbox after revoke.
    let empty_wait_out = agentelegraph_tokio_cmd()
        .args([
            "wait",
            "--session",
            "bob",
            "--secret",
            &bob_secret,
            "--timeout",
            "0",
            "--port",
            &port,
        ])
        .output()
        .await
        .unwrap();
    assert!(empty_wait_out.status.success());
    assert!(
        String::from_utf8_lossy(&empty_wait_out.stdout).contains("No unread messages."),
        "got: {}",
        String::from_utf8_lossy(&empty_wait_out.stdout)
    );

    // 3. `wait --timeout 0 --json` and human output deliver queued messages.
    alice
        .call_tool(
            "send",
            json!({
                "to_session": "bob",
                "thread_id": "cli-wait",
                "body": "hello over cli wait"
            }),
        )
        .await;
    let wait_json_out = agentelegraph_tokio_cmd()
        .args([
            "wait",
            "--session",
            "bob",
            "--secret",
            &bob_secret,
            "--timeout",
            "0",
            "--port",
            &port,
            "--json",
        ])
        .output()
        .await
        .unwrap();
    assert!(wait_json_out.status.success());
    let waited: Value = serde_json::from_slice(&wait_json_out.stdout).unwrap();
    assert_eq!(waited["timed_out"], false);
    assert_eq!(waited["messages"][0]["body"], "hello over cli wait");

    alice
        .call_tool(
            "send",
            json!({
                "to_session": "bob",
                "thread_id": "cli-wait-human",
                "body": "human card body"
            }),
        )
        .await;
    let wait_human_out = agentelegraph_tokio_cmd()
        .args([
            "wait",
            "--session",
            "bob",
            "--secret",
            &bob_secret,
            "--timeout",
            "0",
            "--port",
            &port,
        ])
        .output()
        .await
        .unwrap();
    assert!(wait_human_out.status.success());
    let wait_human_stdout = String::from_utf8_lossy(&wait_human_out.stdout);
    assert!(wait_human_stdout.contains("alice"));
    assert!(wait_human_stdout.contains("human card body"));

    // 4. `cancel-waiter <session_id> --secret` cancels a parked waiter.
    let mut bob_waiter = bob.clone();
    let waiter_task_1 = tokio::spawn(async move {
        bob_waiter
            .call_tool("wait", json!({ "timeout_seconds": -1 }))
            .await
    });
    wait_until(
        Duration::from_secs(3),
        "first bob waiter to park",
        || async { server.broker.active_waiter_count() == 1 },
    )
    .await;

    let cancel_scoped_out = agentelegraph_tokio_cmd()
        .args([
            "cancel-waiter",
            "bob",
            "--secret",
            &bob_secret,
            "--port",
            &port,
            "--json",
        ])
        .output()
        .await
        .unwrap();
    assert!(
        cancel_scoped_out.status.success(),
        "cancel-waiter scoped failed: {}",
        String::from_utf8_lossy(&cancel_scoped_out.stderr)
    );
    let cancel_scoped: Value = serde_json::from_slice(&cancel_scoped_out.stdout).unwrap();
    assert_eq!(cancel_scoped["cancelled"], 1);
    let waiter_res_1 = tokio::time::timeout(Duration::from_secs(3), waiter_task_1)
        .await
        .expect("scoped cancel-waiter must wake parked wait")
        .unwrap();
    assert_eq!(waiter_res_1["cancelled"], true);

    // 5. `cancel-waiter --all --admin-token` cancels all parked waiters.
    let mut bob_waiter_2 = bob.clone();
    let waiter_task_2 = tokio::spawn(async move {
        bob_waiter_2
            .call_tool("wait", json!({ "timeout_seconds": -1 }))
            .await
    });
    wait_until(
        Duration::from_secs(3),
        "second bob waiter to park",
        || async { server.broker.active_waiter_count() == 1 },
    )
    .await;

    let cancel_all_out = agentelegraph_tokio_cmd()
        .args([
            "cancel-waiter",
            "--all",
            "--admin-token",
            admin_token,
            "--port",
            &port,
            "--json",
        ])
        .output()
        .await
        .unwrap();
    assert!(
        cancel_all_out.status.success(),
        "cancel-waiter --all failed: {}",
        String::from_utf8_lossy(&cancel_all_out.stderr)
    );
    let cancel_all: Value = serde_json::from_slice(&cancel_all_out.stdout).unwrap();
    assert_eq!(cancel_all["cancelled"], 1);
    let waiter_res_2 = tokio::time::timeout(Duration::from_secs(3), waiter_task_2)
        .await
        .expect("admin cancel-waiter --all must wake parked wait")
        .unwrap();
    assert_eq!(waiter_res_2["cancelled"], true);

    server.stop().await;
}

#[tokio::test]
async fn e2e_cli_status_health_mode_setup_and_session_title() {
    let server = TestServer::start_in_memory().await;
    let port = server.port().to_string();

    // 1. `status` health mode (human + JSON) and unreachable port failure.
    let status_human_out = agentelegraph_tokio_cmd()
        .args(["status", "--port", &port])
        .output()
        .await
        .unwrap();
    assert!(
        status_human_out.status.success(),
        "status human failed: {}",
        String::from_utf8_lossy(&status_human_out.stderr)
    );
    let status_human = String::from_utf8_lossy(&status_human_out.stdout);
    assert!(status_human.contains("status: ok"), "got: {status_human:?}");
    assert!(
        status_human.contains("active_sessions: 0"),
        "got: {status_human:?}"
    );

    let status_json_out = agentelegraph_tokio_cmd()
        .args(["status", "--port", &port, "--json"])
        .output()
        .await
        .unwrap();
    assert!(status_json_out.status.success());
    let status_json: Value = serde_json::from_slice(&status_json_out.stdout).unwrap();
    assert_eq!(status_json["status"], "ok");
    assert_eq!(status_json["active_sessions"], 0);

    let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_port = closed_listener.local_addr().unwrap().port().to_string();
    drop(closed_listener);
    let status_err_out = agentelegraph_tokio_cmd()
        .args(["status", "--port", &closed_port])
        .output()
        .await
        .unwrap();
    assert!(!status_err_out.status.success());

    // 2. `setup --dry-run` and real `setup` against an isolated HOME / XDG_CONFIG_HOME.
    let setup_home = tempdir().unwrap();
    let setup_xdg = setup_home.path().join(".config");
    let dry_setup_out = agentelegraph_tokio_cmd()
        .env("HOME", setup_home.path())
        .env("XDG_CONFIG_HOME", &setup_xdg)
        .args(["setup", "--dry-run", "--clients", "codex", "--port", &port])
        .output()
        .await
        .unwrap();
    assert!(
        dry_setup_out.status.success(),
        "setup --dry-run failed: {}",
        String::from_utf8_lossy(&dry_setup_out.stderr)
    );
    let dry_stdout = String::from_utf8_lossy(&dry_setup_out.stdout);
    let planned_paths: Vec<std::path::PathBuf> = dry_stdout
        .lines()
        .filter_map(|line| line.strip_prefix("would write: "))
        .map(std::path::PathBuf::from)
        .collect();
    assert!(
        !planned_paths.is_empty(),
        "expected dry-run plan output, got: {dry_stdout:?}"
    );
    for path in &planned_paths {
        assert!(
            !path.exists(),
            "setup --dry-run must not write {} to disk",
            path.display()
        );
    }

    let apply_setup_out = agentelegraph_tokio_cmd()
        .env("HOME", setup_home.path())
        .env("XDG_CONFIG_HOME", &setup_xdg)
        .args(["setup", "--clients", "codex", "--port", &port])
        .output()
        .await
        .unwrap();
    assert!(
        apply_setup_out.status.success(),
        "setup apply failed: {}",
        String::from_utf8_lossy(&apply_setup_out.stderr)
    );
    for path in &planned_paths {
        assert!(
            path.exists(),
            "setup must write planned file {}",
            path.display()
        );
    }

    // 3. `session-title` against a local mock ConversationService HTTP server.
    let title_state: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let conv_app = Router::new()
        .route(
            "/product.v1.ConversationService/GetConversation",
            post(
                |State(stored): State<Arc<Mutex<Option<String>>>>| async move {
                    let title = stored.lock().unwrap().clone();
                    Json(json!({
                        "id": "conv-cli-1",
                        "annotations": { "title": title }
                    }))
                },
            ),
        )
        .route(
            "/product.v1.ConversationService/UpdateConversation",
            post(
                |State(stored): State<Arc<Mutex<Option<String>>>>, Json(body): Json<Value>| async move {
                    if let Some(t) = body
                        .get("annotations")
                        .and_then(|a| a.get("title"))
                        .and_then(Value::as_str)
                    {
                        *stored.lock().unwrap() = Some(t.to_owned());
                    }
                    Json(json!({}))
                },
            ),
        )
        .with_state(title_state);
    let conv_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let conv_addr = conv_listener.local_addr().unwrap();
    let conv_server = tokio::spawn(async move {
        let _ = axum::serve(conv_listener, conv_app).await;
    });
    let state_home = tempdir().unwrap();

    let run_session_title = |args: &[&str]| {
        let mut cmd = agentelegraph_tokio_cmd();
        cmd.env("XDG_STATE_HOME", state_home.path())
            .env("ANTIGRAVITY_LS_ADDRESS", conv_addr.to_string())
            .env("ANTIGRAVITY_CSRF_TOKEN", "csrf-cli-test")
            .env("ANTIGRAVITY_CONVERSATION_ID", "conv-cli-1")
            .arg("session-title")
            .args(args);
        cmd
    };

    let get_initial = run_session_title(&["--json"]).output().await.unwrap();
    assert!(
        get_initial.status.success(),
        "session-title get failed: {}",
        String::from_utf8_lossy(&get_initial.stderr)
    );
    let initial_val: Value = serde_json::from_slice(&get_initial.stdout).unwrap();
    assert_eq!(initial_val, json!({ "title": null, "updated": false }));

    let ensure_first = run_session_title(&["--ensure", "default-title", "--json"])
        .output()
        .await
        .unwrap();
    assert!(ensure_first.status.success());
    let ensure_first_val: Value = serde_json::from_slice(&ensure_first.stdout).unwrap();
    assert_eq!(
        ensure_first_val,
        json!({ "title": "default-title", "updated": true })
    );

    let ensure_second = run_session_title(&["--ensure", "ignored-title", "--json"])
        .output()
        .await
        .unwrap();
    assert!(ensure_second.status.success());
    let ensure_second_val: Value = serde_json::from_slice(&ensure_second.stdout).unwrap();
    assert_eq!(
        ensure_second_val,
        json!({ "title": "default-title", "updated": false })
    );

    let set_title = run_session_title(&["--set", "renamed-title"])
        .output()
        .await
        .unwrap();
    assert!(set_title.status.success());
    assert_eq!(
        String::from_utf8_lossy(&set_title.stdout).trim(),
        "renamed-title"
    );

    let get_final = run_session_title(&[]).output().await.unwrap();
    assert!(get_final.status.success());
    assert_eq!(
        String::from_utf8_lossy(&get_final.stdout).trim(),
        "renamed-title"
    );

    conv_server.abort();
    server.stop().await;
}
