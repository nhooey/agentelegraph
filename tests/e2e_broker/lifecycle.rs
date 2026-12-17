#[allow(unused_imports)]
use std::collections::BTreeMap;
#[allow(unused_imports)]
use std::path::Path;
#[allow(unused_imports)]
use std::time::Duration;

#[allow(unused_imports)]
use futures_util::StreamExt;
#[allow(unused_imports)]
use reqwest::Client;
#[allow(unused_imports)]
use serde_json::{Value, json};
#[allow(unused_imports)]
use tempfile::tempdir;
#[allow(unused_imports)]
use tokio::net::TcpListener;
#[allow(unused_imports)]
use tokio::sync::oneshot;

#[allow(unused_imports)]
use agentelegraph::broker::BrokerService;
#[allow(unused_imports)]
use agentelegraph::client::mcp::{McpHttpClient as SharedMcpHttpClient, parse_mcp_envelope};
#[allow(unused_imports)]
use agentelegraph::config::{FlagOverrides, load_config};
#[allow(unused_imports)]
use agentelegraph::server::{DEFAULT_SSE_KEEP_ALIVE, serve_with_sse_keep_alive};
#[allow(unused_imports)]
use agentelegraph::storage::sqlite::SqliteStore;

use crate::support::{McpHttpClient, TestServer};

#[tokio::test]
async fn e2e_broker_graceful_restart_drains_parked_waiter_and_allows_rebind() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("graceful-restart.sqlite3");
    let server = TestServer::start(&db_path).await;

    let mut sender = McpHttpClient::connect(&server.base_url, "sender-peer").await;
    let sender_reg = sender
        .call_tool(
            "register",
            json!({
                "session_id": "sender-peer",
                "vendor": "claude-code",
                "workspace": "/repo/agentelegraph"
            }),
        )
        .await;
    let sender_secret = sender_reg["session_secret"].as_str().unwrap().to_owned();
    let _claude_sse = sender.open_sse_stream().await;

    let mut listener = McpHttpClient::connect(&server.base_url, "agy-listener").await;
    let listener_reg = listener
        .call_tool(
            "register",
            json!({
                "session_id": "agy-listener",
                "vendor": "antigravity",
                "workspace": "/repo/agentelegraph"
            }),
        )
        .await;
    let listener_secret = listener_reg["session_secret"].as_str().unwrap().to_owned();

    // Park `agy-listener` on an indefinite wait_for_message (-1).
    let wait_task = tokio::spawn(async move {
        listener
            .call_tool(
                "wait_for_message",
                json!({
                    "timeout_seconds": -1
                }),
            )
            .await
    });

    sender
        .wait_for_session_status("agy-listener", "listening", true)
        .await;

    // Trigger graceful broker shutdown while both a parked wait_for_message and an open GET SSE stream exist.
    let started = std::time::Instant::now();
    server.stop().await;

    let drained_resp = tokio::time::timeout(Duration::from_secs(2), wait_task)
        .await
        .expect("parked wait_for_message must unblock cleanly during graceful shutdown")
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "graceful shutdown must not hang on parked waiters or SSE streams; took {:?}",
        started.elapsed()
    );
    assert_eq!(drained_resp["cancelled"], true);
    assert_eq!(drained_resp["broker_restarting"], true);
    assert_eq!(drained_resp["timed_out"], false);
    assert!(drained_resp["messages"].as_array().unwrap().is_empty());

    // Restart the broker on the same SQLite DB and verify persisted-secret re-bind + message delivery.
    let restarted = TestServer::start(&db_path).await;
    let mut sender_reconnected = McpHttpClient::connect(&restarted.base_url, "sender-peer").await;
    sender_reconnected
        .call_tool(
            "send_message",
            json!({
                "from_session": "sender-peer",
                "session_secret": sender_secret,
                "to_session": "agy-listener",
                "thread_id": "After restart",
                "body": "Message queued after graceful restart"
            }),
        )
        .await;

    let mut listener_reconnected =
        McpHttpClient::connect(&restarted.base_url, "agy-listener").await;
    let rebind_resp = listener_reconnected
        .call_tool(
            "wait_for_message",
            json!({
                "session_id": "agy-listener",
                "session_secret": listener_secret,
                "vendor": "antigravity",
                "workspace": "/repo/agentelegraph",
                "timeout_seconds": 1
            }),
        )
        .await;
    assert_eq!(rebind_resp["timed_out"], false);
    assert!(rebind_resp.get("cancelled").is_none());
    assert!(rebind_resp.get("broker_restarting").is_none());
    assert_eq!(rebind_resp["echo_rendered"], false);
    assert_eq!(
        rebind_resp["messages"][0]["body"],
        "Message queued after graceful restart"
    );

    restarted.stop().await;
}

#[tokio::test]
async fn e2e_broker_restart_restores_persisted_mcp_session_without_reinitialize() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("mcp-session-restore.sqlite3");
    let server = TestServer::start(&db_path).await;

    let mut peer = McpHttpClient::connect(&server.base_url, "peer-session").await;
    peer.call_tool(
        "register",
        json!({
            "session_id": "peer-session",
            "vendor": "claude-code",
            "workspace": "/repo/agentelegraph"
        }),
    )
    .await;

    let mut agy = McpHttpClient::connect(&server.base_url, "agy-session").await;
    agy.call_tool(
        "register",
        json!({
            "session_id": "agy-session",
            "vendor": "antigravity",
            "workspace": "/repo/agentelegraph"
        }),
    )
    .await;
    let persisted_mcp_session_id = agy.session_id().to_owned();

    // Stop the broker completely and start a fresh server instance against the same SQLite DB.
    server.stop().await;
    let restarted = TestServer::start(&db_path).await;

    // Re-point the existing MCP clients to the restarted server WITHOUT re-running `initialize`,
    // preserving their pre-restart `Mcp-Session-Id` headers (matching Antigravity's Go MCP SDK).
    agy.set_mcp_url(format!("{}/mcp", restarted.base_url));
    peer.set_mcp_url(format!("{}/mcp", restarted.base_url));

    // 1. Standalone GET /mcp SSE reconnect must transparently restore the session (HTTP 200, not 404).
    let sse_resp = agy.open_sse_stream().await;
    assert_eq!(
        sse_resp.status(),
        reqwest::StatusCode::OK,
        "reconnecting standalone SSE stream with pre-restart Mcp-Session-Id must not 404"
    );
    drop(sse_resp);

    // 2. POST /mcp tools/call without explicit `from_session` must restore the bound broker session.
    let send_resp = agy
        .call_tool(
            "send_message",
            json!({
                "to_session": "peer-session",
                "thread_id": "Post-restart session restore",
                "body": "Sent using restored Mcp-Session-Id and bound session"
            }),
        )
        .await;
    assert_eq!(send_resp["message"]["from_session"], "agy-session");
    assert_eq!(send_resp["message"]["to_session"], "peer-session");

    // 3. Peer also reuses its pre-restart Mcp-Session-Id to receive the message and reply.
    let peer_wait = peer
        .call_tool("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(peer_wait["timed_out"], false);
    assert_eq!(
        peer_wait["messages"][0]["body"],
        "Sent using restored Mcp-Session-Id and bound session"
    );

    peer.call_tool(
        "send_message",
        json!({
            "to_session": "agy-session",
            "thread_id": "Post-restart session restore",
            "body": "Reply to restored listener"
        }),
    )
    .await;

    let agy_wait = agy
        .call_tool("wait_for_message", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(agy_wait["timed_out"], false);
    assert_eq!(agy_wait["echo_rendered"], false);
    assert_eq!(
        agy_wait["messages"][0]["body"],
        "Reply to restored listener"
    );

    // 4. Explicit DELETE /mcp removes the persisted MCP session so subsequent GET /mcp returns 404.
    let del_status = agy.delete_session().await;
    assert!(
        del_status.is_success(),
        "DELETE /mcp returned unexpected status {del_status}"
    );
    let after_delete = agy
        .http_client()
        .get(agy.mcp_url())
        .header("Accept", "text/event-stream")
        .header("Mcp-Session-Id", &persisted_mcp_session_id)
        .send()
        .await
        .expect("GET /mcp after DELETE should return HTTP response");
    assert_eq!(
        after_delete.status(),
        reqwest::StatusCode::NOT_FOUND,
        "explicitly deleted MCP session must not be restored from SQLite"
    );

    restarted.stop().await;
}

#[tokio::test]
async fn e2e_clean_exit_via_delete_mcp_and_pty_cancel_reclaims_immediately_and_preserves_messages()
{
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("e2e-clean-exit-reclaim.sqlite3");

    let server = TestServer::start(&db_path).await;
    let http = Client::new();

    let mut coord = McpHttpClient::connect(&server.base_url, "codex").await;
    coord
        .call_tool(
            "register",
            json!({
                "session_id": "coord-reclaim",
                "vendor": "codex",
                "workspace": "/workspace/agentelegraph"
            }),
        )
        .await;

    // 1. Register worker-reclaim and verify live-duplicate hijack is rejected.
    let mut worker_v1 = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let reg_v1 = worker_v1
        .call_tool(
            "register",
            json!({
                "session_id": "worker-reclaim",
                "vendor": "antigravity",
                "workspace": "/workspace/agentelegraph"
            }),
        )
        .await;
    let secret_v1 = reg_v1["session_secret"].as_str().unwrap().to_owned();

    let mut attacker = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let hijack_result = attacker
        .call_tool_raw(
            "register",
            json!({
                "session_id": "worker-reclaim",
                "vendor": "antigravity",
                "workspace": "/workspace/agentelegraph"
            }),
        )
        .await;
    assert_eq!(hijack_result["isError"], true);
    let hijack_err = hijack_result["content"][0]["text"].as_str().unwrap();
    assert!(
        hijack_err.contains("session_secret"),
        "expected UnauthorizedSession while live, got: {hijack_err}"
    );

    coord
        .call_tool(
            "send_message",
            json!({
                "to_session": "worker-reclaim",
                "body": "queued before DELETE /mcp"
            }),
        )
        .await;

    // 2. Clean exit via DELETE /mcp removes the session from GET /sessions while preserving unread messages.
    let del_status = worker_v1.delete_session().await;
    assert!(del_status.is_success());

    let sessions_after_delete: serde_json::Value = http
        .get(format!("{}/sessions", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids_after_delete: Vec<&str> = sessions_after_delete["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["session_id"].as_str())
        .collect();
    assert!(
        !ids_after_delete.contains(&"worker-reclaim"),
        "exited session must not appear in GET /sessions: {ids_after_delete:?}"
    );

    // 3. Immediate relaunch under the same session_id without prior secret succeeds with rotated secret.
    let mut worker_v2 = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let reg_v2 = worker_v2
        .call_tool(
            "register",
            json!({
                "session_id": "worker-reclaim",
                "vendor": "antigravity",
                "workspace": "/workspace/agentelegraph"
            }),
        )
        .await;
    assert_eq!(reg_v2["created"], true);
    let secret_v2 = reg_v2["session_secret"].as_str().unwrap().to_owned();
    assert_ne!(secret_v2, secret_v1);
    assert_eq!(reg_v2["unread_count"], 1);

    let drained_v2 = worker_v2
        .call_tool("wait_for_message", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(drained_v2["messages"].as_array().unwrap().len(), 1);
    assert_eq!(drained_v2["echo_rendered"], false);
    assert_eq!(
        drained_v2["messages"][0]["body"],
        "queued before DELETE /mcp"
    );

    // 4. Clean exit via scoped POST /waiters/cancel with clean_exit: true (PTY /exit path).
    let bad_cancel = http
        .post(format!("{}/waiters/cancel", server.base_url))
        .json(&json!({ "all": true, "clean_exit": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_cancel.status(), reqwest::StatusCode::BAD_REQUEST);

    coord
        .call_tool(
            "send_message",
            json!({
                "to_session": "worker-reclaim",
                "body": "queued before PTY clean exit"
            }),
        )
        .await;

    let cancel_exit = http
        .post(format!("{}/waiters/cancel", server.base_url))
        .json(&json!({ "session_id": "worker-reclaim", "clean_exit": true }))
        .send()
        .await
        .unwrap();
    assert!(cancel_exit.status().is_success());

    let mut worker_v3 = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let reg_v3 = worker_v3
        .call_tool(
            "register",
            json!({
                "session_id": "worker-reclaim",
                "vendor": "antigravity",
                "workspace": "/workspace/agentelegraph"
            }),
        )
        .await;
    assert_eq!(reg_v3["created"], true);
    let secret_v3 = reg_v3["session_secret"].as_str().unwrap().to_owned();
    assert_ne!(secret_v3, secret_v2);
    assert_eq!(reg_v3["unread_count"], 1);

    let drained_v3 = worker_v3
        .call_tool("wait_for_message", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(drained_v3["messages"].as_array().unwrap().len(), 1);
    assert_eq!(drained_v3["echo_rendered"], false);
    assert_eq!(
        drained_v3["messages"][0]["body"],
        "queued before PTY clean exit"
    );

    server.stop().await;
}
