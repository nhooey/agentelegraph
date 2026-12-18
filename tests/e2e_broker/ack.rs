use std::time::Duration;

use serde_json::json;
use tempfile::tempdir;
use tokio::process::Command as TokioCommand;

use agentelegraph::client::{BrokerClient, DEFAULT_CLIENT_TIMEOUT};
use agentelegraph::core::{AckState, AckStatus, DeliveryState, MAX_ACK_NOTE_BYTES};
use agentelegraph::protocol::http::{
    AckMessageParams, HEADER_SESSION_ID, HEADER_SESSION_SECRET, RevokeMessageParams,
    SendMessageParams,
};

use crate::support::{McpHttpClient, TestServer};

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_agentelegraph")
}

#[tokio::test]
async fn e2e_explicit_ack_lifecycle_over_mcp_http_cli_and_sqlite_restart() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("ack_e2e.sqlite3");

    let server = TestServer::start(&db_path).await;
    let http = BrokerClient::from_base_url(&server.base_url, DEFAULT_CLIENT_TIMEOUT).unwrap();
    let raw_http = reqwest::Client::builder().no_proxy().build().unwrap();
    let port = server
        .base_url
        .rsplit(':')
        .next()
        .expect("base_url must include port")
        .to_owned();

    // 1. Register hank (sender), agnes (recipient), and eve (third party) over MCP.
    let mut hank = McpHttpClient::connect(&server.base_url, "hank").await;
    let hank_reg = hank
        .call_tool(
            "register",
            json!({
                "session_id": "hank",
                "vendor": "claude-code",
                "workspace": "/repo/hank",
                "mode": "listen"
            }),
        )
        .await;
    let hank_secret = hank_reg["session_secret"].as_str().unwrap().to_owned();

    let mut agnes = McpHttpClient::connect(&server.base_url, "agnes").await;
    let agnes_reg = agnes
        .call_tool(
            "register",
            json!({
                "session_id": "agnes",
                "vendor": "codex",
                "workspace": "/repo/agnes",
                "mode": "listen"
            }),
        )
        .await;
    let agnes_secret = agnes_reg["session_secret"].as_str().unwrap().to_owned();

    let mut eve = McpHttpClient::connect(&server.base_url, "eve").await;
    let eve_reg = eve
        .call_tool(
            "register",
            json!({
                "session_id": "eve",
                "vendor": "antigravity",
                "workspace": "/repo/eve",
                "mode": "listen"
            }),
        )
        .await;
    let eve_secret = eve_reg["session_secret"].as_str().unwrap().to_owned();

    // 2. Verify `ack_message` is exposed in MCP `tools/list` alongside the 5 existing tools.
    let tools_result = agnes.list_tools().await;
    let tools = tools_result["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 6);
    assert!(
        tools.iter().any(|t| t["name"] == "ack_message"),
        "ack_message must be exposed in tools/list"
    );

    // 3. Hank sends 3 messages to agnes:
    //    - m_mcp: agnes walks accepted -> started -> finished via MCP `ack_message`
    //    - m_cli: agnes walks accepted -> failed (with note) via `agentelegraph ack` CLI
    //    - m_revoked: hank revokes before agnes drains
    let send_from_hank = |body: &str, thread: &str| {
        let http = http.clone();
        let hank_secret = hank_secret.clone();
        let body = body.to_owned();
        let thread = thread.to_owned();
        async move {
            http.send_message(&SendMessageParams {
                from_session: Some("hank".to_owned()),
                session_secret: Some(hank_secret),
                to_session: Some("agnes".to_owned()),
                thread_id: Some(thread),
                body,
                ..SendMessageParams::default()
            })
            .await
            .unwrap()
            .body
            .unwrap()
            .message
            .unwrap()
        }
    };

    let m_mcp = send_from_hank("deploy staging", "Staging").await;
    let m_cli = send_from_hank("run migration dry-run", "Migrations").await;
    let m_revoked = send_from_hank("wrong target", "Staging").await;

    // Revoke m_revoked before agnes drains.
    let revoke_resp = http
        .revoke_message(&RevokeMessageParams {
            message_id: m_revoked.id.as_i64(),
            from_session: Some("hank".to_owned()),
            session_secret: Some(hank_secret.clone()),
        })
        .await
        .unwrap();
    assert_eq!(revoke_resp.status_code, 200);

    // 4. Default wait_for_message auto-drain stays intact: drains m_mcp and m_cli as `delivered`,
    //    leaving ack_state = `unacked`.
    let drained = agnes
        .call_tool("wait_for_message", json!({ "timeout_seconds": 0 }))
        .await;
    let drained_ids: Vec<i64> = drained["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_i64().unwrap())
        .collect();
    assert_eq!(drained_ids, vec![m_mcp.id.as_i64(), m_cli.id.as_i64()]);

    let initial_status = http
        .get_message(Some("hank"), Some(&hank_secret), m_mcp.id.as_i64())
        .await
        .unwrap();
    assert_eq!(initial_status.status_code, 200);
    let initial_msg = initial_status.body.unwrap().message;
    assert_eq!(initial_msg.status.state(), DeliveryState::Delivered);
    assert_eq!(initial_msg.ack_state, AckState::Unacked);
    assert_eq!(initial_msg.ack_updated_at_ms, None);
    assert_eq!(initial_msg.ack_note, None);

    // 5. Agnes walks m_mcp through accepted -> started -> finished via MCP `ack_message`,
    //    while Hank inspects progress via GET /messages/{id} and `agentelegraph status --message`.
    let mcp_accepted = agnes
        .call_tool(
            "ack_message",
            json!({
                "message_id": m_mcp.id.as_i64(),
                "status": "accepted",
                "note": "queued behind build"
            }),
        )
        .await;
    assert_eq!(mcp_accepted["message"]["ack_state"], "accepted");
    assert_eq!(mcp_accepted["message"]["ack_note"], "queued behind build");
    assert!(mcp_accepted["message"]["ack_updated_at_ms"].is_i64());

    let hank_sees_accepted = http
        .get_message(Some("hank"), Some(&hank_secret), m_mcp.id.as_i64())
        .await
        .unwrap();
    assert_eq!(hank_sees_accepted.status_code, 200);
    let accepted_rec = hank_sees_accepted.body.unwrap().message;
    assert_eq!(accepted_rec.ack_state, AckState::Accepted);
    assert_eq!(
        accepted_rec.ack_note.as_deref(),
        Some("queued behind build")
    );

    let mcp_started = agnes
        .call_tool(
            "ack_message",
            json!({
                "message_id": m_mcp.id.as_i64(),
                "status": "started"
            }),
        )
        .await;
    assert_eq!(mcp_started["message"]["ack_state"], "started");
    assert!(mcp_started["message"].get("ack_note").is_none());

    let cli_status_started = TokioCommand::new(bin_path())
        .args([
            "status",
            "--message",
            &m_mcp.id.as_i64().to_string(),
            "--from",
            "hank",
            "--secret",
            &hank_secret,
            "--port",
            &port,
            "--json",
        ])
        .output()
        .await
        .unwrap();
    assert!(
        cli_status_started.status.success(),
        "status --message --json failed: {}",
        String::from_utf8_lossy(&cli_status_started.stderr)
    );
    let started_json: serde_json::Value =
        serde_json::from_slice(&cli_status_started.stdout).unwrap();
    assert_eq!(started_json["message"]["ack_state"], "started");
    assert_eq!(started_json["message"]["state"], "delivered");

    let mcp_finished = agnes
        .call_tool(
            "ack_message",
            json!({
                "message_id": m_mcp.id.as_i64(),
                "status": "finished",
                "note": "staging green"
            }),
        )
        .await;
    assert_eq!(mcp_finished["message"]["ack_state"], "finished");
    assert_eq!(mcp_finished["message"]["ack_note"], "staging green");

    // 6. Agnes walks m_cli via `agentelegraph ack` CLI: accepted -> failed with ack_note.
    let cli_ack_accepted = TokioCommand::new(bin_path())
        .args([
            "ack",
            &m_cli.id.as_i64().to_string(),
            "accepted",
            "--from",
            "agnes",
            "--secret",
            &agnes_secret,
            "--port",
            &port,
        ])
        .output()
        .await
        .unwrap();
    assert!(
        cli_ack_accepted.status.success(),
        "cli ack accepted failed: {}",
        String::from_utf8_lossy(&cli_ack_accepted.stderr)
    );
    let cli_ack_human = String::from_utf8_lossy(&cli_ack_accepted.stdout);
    assert!(cli_ack_human.contains("accepted"));
    assert!(cli_ack_human.contains(&format!("#{}", m_cli.id)));

    let cli_ack_failed = TokioCommand::new(bin_path())
        .args([
            "ack",
            &m_cli.id.as_i64().to_string(),
            "failed",
            "--note",
            "migration dry-run hit lock timeout",
            "--from",
            "agnes",
            "--secret",
            &agnes_secret,
            "--port",
            &port,
            "--json",
        ])
        .output()
        .await
        .unwrap();
    assert!(
        cli_ack_failed.status.success(),
        "cli ack failed --json failed: {}",
        String::from_utf8_lossy(&cli_ack_failed.stderr)
    );
    let cli_failed_json: serde_json::Value =
        serde_json::from_slice(&cli_ack_failed.stdout).unwrap();
    assert_eq!(cli_failed_json["message"]["ack_state"], "failed");
    assert_eq!(
        cli_failed_json["message"]["ack_note"],
        "migration dry-run hit lock timeout"
    );

    // Hank inspects m_cli via human `agentelegraph status --message`.
    let cli_status_human = TokioCommand::new(bin_path())
        .args([
            "status",
            "--message",
            &m_cli.id.as_i64().to_string(),
            "--from",
            "hank",
            "--secret",
            &hank_secret,
            "--port",
            &port,
        ])
        .output()
        .await
        .unwrap();
    assert!(
        cli_status_human.status.success(),
        "cli status --message human failed: {}",
        String::from_utf8_lossy(&cli_status_human.stderr)
    );
    let human_text = String::from_utf8_lossy(&cli_status_human.stdout);
    assert!(human_text.contains(&format!("message_id: {}", m_cli.id)));
    assert!(human_text.contains("state: delivered"));
    assert!(human_text.contains("ack_state: failed"));
    assert!(human_text.contains("ack_note: migration dry-run hit lock timeout"));

    // 7. Negative tests:
    // 7a. Invalid transitions after terminal finished/failed -> HTTP 409 Conflict & MCP error.
    let conflict_http = http
        .ack_message(&AckMessageParams {
            message_id: m_mcp.id.as_i64(),
            status: AckStatus::Started,
            note: None,
            session_id: Some("agnes".to_owned()),
            session_secret: Some(agnes_secret.clone()),
        })
        .await
        .unwrap();
    assert_eq!(conflict_http.status_code, 409);

    let mcp_conflict = agnes
        .call_tool_raw(
            "ack_message",
            json!({
                "message_id": m_cli.id.as_i64(),
                "status": "finished"
            }),
        )
        .await;
    assert_eq!(mcp_conflict["isError"], true);

    // 7b. Revoked message -> HTTP 409 Conflict.
    let revoked_http = http
        .ack_message(&AckMessageParams {
            message_id: m_revoked.id.as_i64(),
            status: AckStatus::Accepted,
            note: None,
            session_id: Some("agnes".to_owned()),
            session_secret: Some(agnes_secret.clone()),
        })
        .await
        .unwrap();
    assert_eq!(revoked_http.status_code, 409);

    // 7c. Sender hank acking his own message -> HTTP 403 Forbidden & MCP error.
    let sender_ack_http = http
        .ack_message(&AckMessageParams {
            message_id: m_mcp.id.as_i64(),
            status: AckStatus::Accepted,
            note: None,
            session_id: Some("hank".to_owned()),
            session_secret: Some(hank_secret.clone()),
        })
        .await
        .unwrap();
    assert_eq!(sender_ack_http.status_code, 403);

    let sender_ack_mcp = hank
        .call_tool_raw(
            "ack_message",
            json!({
                "message_id": m_mcp.id.as_i64(),
                "status": "accepted"
            }),
        )
        .await;
    assert_eq!(sender_ack_mcp["isError"], true);

    // 7d. Third-party eve inspecting GET /messages/{id} and CLI status --message -> 403 Forbidden.
    let eve_http = http
        .get_message(Some("eve"), Some(&eve_secret), m_mcp.id.as_i64())
        .await
        .unwrap();
    assert_eq!(eve_http.status_code, 403);

    let eve_cli = TokioCommand::new(bin_path())
        .args([
            "status",
            "--message",
            &m_mcp.id.as_i64().to_string(),
            "--from",
            "eve",
            "--secret",
            &eve_secret,
            "--port",
            &port,
        ])
        .output()
        .await
        .unwrap();
    assert!(!eve_cli.status.success());
    assert!(
        String::from_utf8_lossy(&eve_cli.stderr).contains("403"),
        "expected HTTP 403 error in stderr, got: {}",
        String::from_utf8_lossy(&eve_cli.stderr)
    );

    // 7e. Missing auth header -> 401; query-string secret with headers -> 400.
    let unauth_get = http
        .get_message(None, None, m_mcp.id.as_i64())
        .await
        .unwrap();
    assert_eq!(unauth_get.status_code, 401);

    let qs_secret = raw_http
        .get(format!(
            "{}/messages/{}?session_secret={}",
            server.base_url,
            m_mcp.id.as_i64(),
            hank_secret
        ))
        .header(HEADER_SESSION_ID, "hank")
        .header(HEADER_SESSION_SECRET, &hank_secret)
        .send()
        .await
        .unwrap();
    assert_eq!(qs_secret.status(), reqwest::StatusCode::BAD_REQUEST);

    // 7f. Oversized ack_note (> 500 UTF-8 bytes) -> 400 Bad Request.
    let m_note_test = send_from_hank("check note cap", "Staging").await;
    let oversized_resp = http
        .ack_message(&AckMessageParams {
            message_id: m_note_test.id.as_i64(),
            status: AckStatus::Accepted,
            note: Some("x".repeat(MAX_ACK_NOTE_BYTES + 1)),
            session_id: Some("agnes".to_owned()),
            session_secret: Some(agnes_secret.clone()),
        })
        .await
        .unwrap();
    assert_eq!(oversized_resp.status_code, 400);

    // 8. Acknowledgment state persists across full broker restart over SQLite WAL DB.
    server.stop().await;
    let server2 = TestServer::start_with_broker_options(
        &db_path,
        Some(Duration::from_secs(15)),
        TestServer::default_broker_options(),
    )
    .await;
    let http2 = BrokerClient::from_base_url(&server2.base_url, DEFAULT_CLIENT_TIMEOUT).unwrap();

    let reloaded_mcp = http2
        .get_message(Some("hank"), Some(&hank_secret), m_mcp.id.as_i64())
        .await
        .unwrap()
        .body
        .unwrap()
        .message;
    assert_eq!(reloaded_mcp.ack_state, AckState::Finished);
    assert_eq!(reloaded_mcp.ack_note.as_deref(), Some("staging green"));

    let reloaded_cli = http2
        .get_message(Some("hank"), Some(&hank_secret), m_cli.id.as_i64())
        .await
        .unwrap()
        .body
        .unwrap()
        .message;
    assert_eq!(reloaded_cli.ack_state, AckState::Failed);
    assert_eq!(
        reloaded_cli.ack_note.as_deref(),
        Some("migration dry-run hit lock timeout")
    );

    server2.stop().await;
}
