use std::time::Duration;

use serde_json::json;
use tempfile::tempdir;
use tokio::process::Command as TokioCommand;

use agentelegraph::client::{BrokerClient, DEFAULT_CLIENT_TIMEOUT};
use agentelegraph::core::SessionFilter;
use agentelegraph::protocol::http::{RegisterParams, SendMessageParams};

use super::support::{McpHttpClient, TestServer};

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_agentelegraph")
}

#[tokio::test]
async fn e2e_idempotency_keys_across_http_mcp_wal_sqlite_and_cli() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("idempotency_e2e.sqlite3");

    let server = TestServer::start(&db_path).await;
    let http = BrokerClient::from_base_url(&server.base_url, DEFAULT_CLIENT_TIMEOUT).unwrap();

    // 1. Register sender-a, sender-b, receiver-1, and receiver-2 via HTTP + MCP.
    let sender_a = http
        .register_session(&RegisterParams {
            session_id: Some("sender-a".to_owned()),
            vendor: "antigravity".to_owned(),
            workspace: "/repo".to_owned(),
            description: None,
            supports_claude_channel: Some(false),
            session_secret: None,
            mode: None,
            include_recent_messages: None,
            ..RegisterParams::default()
        })
        .await
        .unwrap()
        .body
        .unwrap()
        .data;
    let sender_b = http
        .register_session(&RegisterParams {
            session_id: Some("sender-b".to_owned()),
            vendor: "codex".to_owned(),
            workspace: "/repo".to_owned(),
            description: None,
            supports_claude_channel: Some(false),
            session_secret: None,
            mode: None,
            include_recent_messages: None,
            ..RegisterParams::default()
        })
        .await
        .unwrap()
        .body
        .unwrap()
        .data;

    let mut recv1 = McpHttpClient::connect(&server.base_url, "recv-1").await;
    let recv1_reg = recv1
        .call_tool(
            "register",
            json!({
                "session_id": "receiver-1",
                "vendor": "antigravity",
                "workspace": "/repo",
                "mode": "listen"
            }),
        )
        .await;
    let recv1_secret = recv1_reg["session_secret"].as_str().unwrap().to_owned();

    let mut recv2 = McpHttpClient::connect(&server.base_url, "recv-2").await;
    recv2
        .call_tool(
            "register",
            json!({
                "session_id": "receiver-2",
                "vendor": "codex",
                "workspace": "/repo",
                "mode": "listen"
            }),
        )
        .await;

    // 2. First keyed HTTP send persists once, omits deduplicated, and echoes idempotency_key.
    let first_resp = http
        .send_message(&SendMessageParams {
            from_session: Some("sender-a".to_owned()),
            session_secret: Some(sender_a.session_secret.clone()),
            to_session: Some("receiver-1".to_owned()),
            thread_id: Some("  Deploy  ".to_owned()),
            idempotency_key: Some("  deploy-req-1  ".to_owned()),
            body: "ship release".to_owned(),
            ..SendMessageParams::default()
        })
        .await
        .unwrap();
    assert_eq!(first_resp.status_code, 200);
    let first_body = first_resp.body.unwrap().data;
    assert!(!first_body.deduplicated);
    let first_msg = first_body.message.as_ref().unwrap();
    assert_eq!(
        first_msg.idempotency_key.as_ref().map(|k| k.as_str()),
        Some("deploy-req-1")
    );
    let original_id = first_msg.id;

    // Drain receiver-1 once, then park a short bounded waiter to prove matching retry does NOT wake it.
    let initial_drain = recv1
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(initial_drain["messages"].as_array().unwrap().len(), 1);
    assert_eq!(initial_drain["messages"][0]["id"], original_id.as_i64());

    let mut recv1_waiter = McpHttpClient::connect(&server.base_url, "recv-1-waiter").await;
    let recv1_secret_clone = recv1_secret.clone();
    let waiter_task = tokio::spawn(async move {
        recv1_waiter
            .call_tool(
                "wait",
                json!({
                    "session_id": "receiver-1",
                    "session_secret": recv1_secret_clone,
                    "timeout_seconds": 1
                }),
            )
            .await
    });
    recv2
        .wait_for_session_status("receiver-1", "listening", true)
        .await;

    // 3. Matching HTTP retry returns deduplicated: true, original ID, single SQLite row, zero duplicate wakeup.
    let retry_resp = http
        .send_message(&SendMessageParams {
            from_session: Some("sender-a".to_owned()),
            session_secret: Some(sender_a.session_secret.clone()),
            to_session: Some("receiver-1".to_owned()),
            thread_id: Some("Deploy".to_owned()),
            idempotency_key: Some("deploy-req-1".to_owned()),
            body: "ship release".to_owned(),
            ..SendMessageParams::default()
        })
        .await
        .unwrap();
    assert_eq!(retry_resp.status_code, 200);
    let retry_body = retry_resp.body.unwrap().data;
    assert!(retry_body.deduplicated);
    assert_eq!(retry_body.message.as_ref().unwrap().id, original_id);

    let wait_result = tokio::time::timeout(Duration::from_secs(3), waiter_task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(wait_result["timed_out"], true);
    assert!(wait_result["messages"].as_array().unwrap().is_empty());

    // 4. Conflicting payload, recipient, or thread returns HTTP 409 Conflict.
    for (to, thread, body) in [
        ("receiver-1", Some("Deploy"), "mutated payload"),
        ("receiver-2", Some("Deploy"), "ship release"),
        ("receiver-1", Some("Other"), "ship release"),
        ("receiver-1", None, "ship release"),
    ] {
        let conflict = http
            .send_message(&SendMessageParams {
                from_session: Some("sender-a".to_owned()),
                session_secret: Some(sender_a.session_secret.clone()),
                to_session: Some(to.to_owned()),
                thread_id: thread.map(ToOwned::to_owned),
                idempotency_key: Some("deploy-req-1".to_owned()),
                body: body.to_owned(),
                ..SendMessageParams::default()
            })
            .await
            .unwrap();
        assert_eq!(
            conflict.status_code, 409,
            "expected 409 Conflict for ({to}, {thread:?}, {body}), got {:?}",
            conflict
        );
    }

    // 5. Cross-sender key isolation: sender-b can reuse "deploy-req-1" with a different payload.
    let isolated_resp = http
        .send_message(&SendMessageParams {
            from_session: Some("sender-b".to_owned()),
            session_secret: Some(sender_b.session_secret.clone()),
            to_session: Some("receiver-2".to_owned()),
            thread_id: None,
            idempotency_key: Some("deploy-req-1".to_owned()),
            body: "independent sender".to_owned(),
            ..SendMessageParams::default()
        })
        .await
        .unwrap();
    assert_eq!(isolated_resp.status_code, 200);
    let isolated_body = isolated_resp.body.unwrap().data;
    assert!(!isolated_body.deduplicated);
    assert_ne!(isolated_body.message.as_ref().unwrap().id, original_id);

    // 6. to_filter + idempotency_key and invalid idempotency_key fail fast with HTTP 400 Bad Request.
    let filter_resp = http
        .send_message(&SendMessageParams {
            from_session: Some("sender-a".to_owned()),
            session_secret: Some(sender_a.session_secret.clone()),
            to_filter: Some(SessionFilter::default()),
            max_recipients: Some(2),
            idempotency_key: Some("filter-key".to_owned()),
            body: "broadcast".to_owned(),
            ..SendMessageParams::default()
        })
        .await
        .unwrap();
    assert_eq!(filter_resp.status_code, 400);

    let empty_key_resp = http
        .send_message(&SendMessageParams {
            from_session: Some("sender-a".to_owned()),
            session_secret: Some(sender_a.session_secret.clone()),
            to_session: Some("receiver-1".to_owned()),
            idempotency_key: Some("   ".to_owned()),
            body: "blank key".to_owned(),
            ..SendMessageParams::default()
        })
        .await
        .unwrap();
    assert_eq!(empty_key_resp.status_code, 400);

    // 7. MCP client path: matching retry, conflict isError, and to_filter isError.
    let mut mcp_sender = McpHttpClient::connect(&server.base_url, "mcp-sender").await;
    let mcp_retry = mcp_sender
        .call_tool(
            "send",
            json!({
                "from_session": "sender-a",
                "session_secret": sender_a.session_secret,
                "to_session": "receiver-1",
                "thread_id": "Deploy",
                "idempotency_key": "deploy-req-1",
                "body": "ship release"
            }),
        )
        .await;
    assert_eq!(mcp_retry["deduplicated"], true);
    assert_eq!(mcp_retry["message"]["id"], original_id.as_i64());

    let mcp_conflict = mcp_sender
        .call_tool_raw(
            "send",
            json!({
                "to_session": "receiver-1",
                "thread_id": "Deploy",
                "idempotency_key": "deploy-req-1",
                "body": "conflict via mcp"
            }),
        )
        .await;
    assert_eq!(mcp_conflict["isError"], true);

    let mcp_filter_err = mcp_sender
        .call_tool_raw(
            "send",
            json!({
                "to_filter": {},
                "max_recipients": 2,
                "idempotency_key": "bad-filter",
                "body": "conflict via filter"
            }),
        )
        .await;
    assert_eq!(mcp_filter_err["isError"], true);

    // 8. CLI `agentelegraph send --idempotency-key` E2E against live broker.
    let port = server
        .base_url
        .rsplit(':')
        .next()
        .expect("base_url must include port")
        .to_owned();
    let run_cli = |body: &str, key: &str| {
        let port = port.clone();
        let secret = sender_a.session_secret.clone();
        let body = body.to_owned();
        let key = key.to_owned();
        async move {
            TokioCommand::new(bin_path())
                .args([
                    "send",
                    "receiver-1",
                    &body,
                    "--from",
                    "sender-a",
                    "--secret",
                    &secret,
                    "--idempotency-key",
                    &key,
                    "--port",
                    &port,
                    "--json",
                ])
                .output()
                .await
                .unwrap()
        }
    };

    let cli_first = run_cli("cli once", "cli-idem-1").await;
    assert!(
        cli_first.status.success(),
        "cli first send failed: {}",
        String::from_utf8_lossy(&cli_first.stderr)
    );
    let cli_first_json: serde_json::Value = serde_json::from_slice(&cli_first.stdout).unwrap();
    assert!(cli_first_json.get("deduplicated").is_none());
    assert_eq!(cli_first_json["message"]["idempotency_key"], "cli-idem-1");
    let cli_msg_id = cli_first_json["message"]["id"].as_i64().unwrap();

    let cli_retry = run_cli("cli once", "cli-idem-1").await;
    assert!(
        cli_retry.status.success(),
        "cli retry failed: {}",
        String::from_utf8_lossy(&cli_retry.stderr)
    );
    let cli_retry_json: serde_json::Value = serde_json::from_slice(&cli_retry.stdout).unwrap();
    assert_eq!(cli_retry_json["deduplicated"], true);
    assert_eq!(cli_retry_json["message"]["id"], cli_msg_id);

    let cli_conflict = run_cli("cli mutated", "cli-idem-1").await;
    assert!(
        !cli_conflict.status.success(),
        "conflicting CLI idempotency key must exit non-zero"
    );

    // 9. Verify exact SQLite row count (3 unique messages: deploy-req-1 for sender-a,
    // deploy-req-1 for sender-b, and cli-idem-1 for sender-a) and restart durability.
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let total_rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))
        .unwrap();
    assert_eq!(total_rows, 3);
    drop(conn);

    server.stop().await;

    let server2 = TestServer::start(&db_path).await;
    let http2 = BrokerClient::from_base_url(&server2.base_url, DEFAULT_CLIENT_TIMEOUT).unwrap();
    let after_restart = http2
        .send_message(&SendMessageParams {
            from_session: Some("sender-a".to_owned()),
            session_secret: Some(sender_a.session_secret.clone()),
            to_session: Some("receiver-1".to_owned()),
            thread_id: Some("Deploy".to_owned()),
            idempotency_key: Some("deploy-req-1".to_owned()),
            body: "ship release".to_owned(),
            ..SendMessageParams::default()
        })
        .await
        .unwrap();
    assert_eq!(after_restart.status_code, 200);
    let after_restart_body = after_restart.body.unwrap().data;
    assert!(after_restart_body.deduplicated);
    assert_eq!(after_restart_body.message.as_ref().unwrap().id, original_id);

    server2.stop().await;
}
