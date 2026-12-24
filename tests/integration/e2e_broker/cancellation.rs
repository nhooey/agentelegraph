#[allow(unused_imports)]
use std::collections::BTreeMap;
#[allow(unused_imports)]
use std::path::Path;
#[allow(unused_imports)]
use std::time::Duration;

#[allow(unused_imports)]
use futures_util::StreamExt;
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

use super::support::{McpHttpClient, TestServer, localhost_http_client};

#[tokio::test]
async fn e2e_wait_for_message_cancellation_and_superseding() {
    let server = TestServer::start_in_memory().await;

    let mut agy = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let mut sender = McpHttpClient::connect(&server.base_url, "codex").await;

    let agy_reg = agy
        .call_tool(
            "register",
            json!({
                "session_id": "agy-cancel",
                "vendor": "antigravity",
                "workspace": "/workspace/agentelegraph"
            }),
        )
        .await;
    let agy_secret = agy_reg["session_secret"].as_str().unwrap().to_owned();

    sender
        .call_tool(
            "register",
            json!({
                "session_id": "codex-sender",
                "vendor": "codex",
                "workspace": "/workspace/agentelegraph"
            }),
        )
        .await;

    // 1. Cancel a parked wait_for_message via MCP notifications/cancelled.
    let cancel_waiter_client = McpHttpClient::connect(&server.base_url, "agy-bg-1").await;
    let cancel_notifier = cancel_waiter_client.clone();
    let wait_request_id = 42;
    let secret_for_cancel = agy_secret.clone();
    let cancelled_wait_task = tokio::spawn(async move {
        let resp = cancel_waiter_client
            .post_tool_call_stream(
                wait_request_id,
                "wait",
                json!({
                    "session_id": "agy-cancel",
                    "session_secret": secret_for_cancel,
                    "timeout_seconds": -1
                }),
            )
            .await;
        resp.text().await.unwrap()
    });

    sender
        .wait_for_session_status("agy-cancel", "listening", true)
        .await;
    cancel_notifier
        .send_cancelled(wait_request_id, "client cancelled")
        .await;

    let cancelled_body = tokio::time::timeout(Duration::from_secs(3), cancelled_wait_task)
        .await
        .expect("notifications/cancelled must unblock parked wait_for_message")
        .unwrap();
    assert!(
        !cancelled_body.contains("after mcp cancel"),
        "cancelled waiter must not receive messages sent after cancellation"
    );

    // Send a message after cancellation; it must remain unread and be delivered to the next waiter.
    sender
        .call_tool(
            "send",
            json!({
                "to_session": "agy-cancel",
                "body": "after mcp cancel"
            }),
        )
        .await;

    let drained_after_cancel = agy
        .call_tool(
            "wait",
            json!({
                "timeout_seconds": 0
            }),
        )
        .await;
    assert_eq!(drained_after_cancel["timed_out"], false);
    assert_eq!(drained_after_cancel["echo_rendered"], false);
    assert_eq!(
        drained_after_cancel["messages"][0]["body"],
        "after mcp cancel"
    );

    // 2. Supersede a stale parked waiter when a reconnected client starts a new wait_for_message.
    let mut stale_client = McpHttpClient::connect(&server.base_url, "agy-stale").await;
    let secret_for_stale = agy_secret.clone();
    let stale_task = tokio::spawn(async move {
        stale_client
            .call_tool(
                "wait",
                json!({
                    "session_id": "agy-cancel",
                    "session_secret": secret_for_stale,
                    "timeout_seconds": -1
                }),
            )
            .await
    });

    sender
        .wait_for_session_status("agy-cancel", "listening", true)
        .await;

    let mut live_client = McpHttpClient::connect(&server.base_url, "agy-live").await;
    let secret_for_live = agy_secret.clone();
    let live_task = tokio::spawn(async move {
        live_client
            .call_tool(
                "wait",
                json!({
                    "session_id": "agy-cancel",
                    "session_secret": secret_for_live,
                    "timeout_seconds": -1
                }),
            )
            .await
    });

    let stale_payload = tokio::time::timeout(Duration::from_secs(3), stale_task)
        .await
        .expect("stale waiter must be superseded immediately")
        .unwrap();
    assert_eq!(stale_payload["cancelled"], true);
    assert_eq!(stale_payload["messages"].as_array().unwrap().len(), 0);

    sender
        .call_tool(
            "send",
            json!({
                "to_session": "agy-cancel",
                "body": "delivered to reconnected waiter"
            }),
        )
        .await;

    let live_payload = tokio::time::timeout(Duration::from_secs(3), live_task)
        .await
        .expect("live waiter must receive the message")
        .unwrap();
    assert_eq!(live_payload["timed_out"], false);
    assert_eq!(live_payload["echo_rendered"], false);
    assert_eq!(
        live_payload["messages"][0]["body"],
        "delivered to reconnected waiter"
    );

    server.stop().await;
}

#[tokio::test]
async fn e2e_delete_mcp_session_cancels_parked_wait_for_message_and_clears_hub() {
    let server = TestServer::start_in_memory().await;

    let mut agy = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let mut sender = McpHttpClient::connect(&server.base_url, "codex").await;

    let agy_reg = agy
        .call_tool(
            "register",
            json!({
                "session_id": "agy-delete-mcp",
                "vendor": "antigravity",
                "workspace": "/workspace/agentelegraph"
            }),
        )
        .await;
    let agy_secret = agy_reg["session_secret"].as_str().unwrap().to_owned();

    sender
        .call_tool(
            "register",
            json!({
                "session_id": "codex-observer",
                "vendor": "codex",
                "workspace": "/workspace/agentelegraph"
            }),
        )
        .await;

    // Park wait_for_message(timeout_seconds: -1) on a dedicated MCP HTTP session.
    let waiter_client = McpHttpClient::connect(&server.base_url, "agy-delete-bg").await;
    let waiter_deleter = waiter_client.clone();

    let wait_task = tokio::spawn(async move {
        let resp = waiter_client
            .post_tool_call_stream(
                99,
                "wait",
                json!({
                    "session_id": "agy-delete-mcp",
                    "session_secret": agy_secret,
                    "timeout_seconds": -1
                }),
            )
            .await;
        resp.text().await.unwrap_or_default()
    });

    // Wait until the waiter is registered in WakeupHub (status == listening).
    sender
        .wait_for_session_status("agy-delete-mcp", "listening", true)
        .await;

    // Send DELETE /mcp for the parked MCP session.
    let delete_status = waiter_deleter.delete_session().await;
    assert!(
        delete_status.is_success(),
        "DELETE /mcp must succeed, got {delete_status}"
    );

    // The parked wait_for_message HTTP stream must terminate promptly.
    let _body = tokio::time::timeout(Duration::from_secs(3), wait_task)
        .await
        .expect("DELETE /mcp must cancel and unblock parked wait_for_message")
        .unwrap();

    // Verify WaiterGuard::drop removes the cancelled waiter from WakeupHub.
    sender
        .wait_for_session_status("agy-delete-mcp", "listening", false)
        .await;

    // Messages sent after DELETE /mcp must stay queued in SQLite for the next drain.
    sender
        .call_tool(
            "send",
            json!({
                "to_session": "agy-delete-mcp",
                "body": "intact after delete mcp"
            }),
        )
        .await;

    let drained = agy.call_tool("wait", json!({ "timeout_seconds": 0 })).await;
    assert_eq!(drained["timed_out"], false);
    assert_eq!(drained["echo_rendered"], false);
    assert_eq!(drained["messages"][0]["body"], "intact after delete mcp");

    server.stop().await;
}

#[tokio::test]
async fn e2e_http_cancel_waiters_unblocks_parked_listener_and_preserves_messages() {
    let server = TestServer::start_in_memory().await;
    let http = localhost_http_client();

    let mut agy = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let mut peer = McpHttpClient::connect(&server.base_url, "codex").await;

    let agy_reg = agy
        .call_tool(
            "register",
            json!({
                "session_id": "agy-exit",
                "vendor": "antigravity",
                "workspace": "/workspace/agentelegraph"
            }),
        )
        .await;
    let agy_secret = agy_reg["session_secret"].as_str().unwrap().to_owned();

    let peer_reg = peer
        .call_tool(
            "register",
            json!({
                "session_id": "codex-peer",
                "vendor": "codex",
                "workspace": "/workspace/agentelegraph"
            }),
        )
        .await;
    let peer_secret = peer_reg["session_secret"].as_str().unwrap().to_owned();

    // Invalid session_id returns 400 Bad Request.
    let bad_resp = http
        .post(format!("{}/waiters/cancel", server.base_url))
        .json(&json!({ "session_id": "   " }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_resp.status(), reqwest::StatusCode::BAD_REQUEST);

    // Park a waiter for agy-exit and cancel it by session_id via POST /waiters/cancel.
    let mut agy_waiter = McpHttpClient::connect(&server.base_url, "agy-bg").await;
    let secret_for_wait = agy_secret.clone();
    let wait_task = tokio::spawn(async move {
        agy_waiter
            .call_tool(
                "wait",
                json!({
                    "session_id": "agy-exit",
                    "session_secret": secret_for_wait,
                    "timeout_seconds": -1
                }),
            )
            .await
    });

    peer.wait_for_session_status("agy-exit", "listening", true)
        .await;

    // Unauthenticated scoped cancel returns 401; wrong secret returns 403.
    let unauth_cancel = http
        .post(format!("{}/waiters/cancel", server.base_url))
        .json(&json!({ "session_id": "agy-exit" }))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_cancel.status(), reqwest::StatusCode::UNAUTHORIZED);

    let wrong_secret_cancel = http
        .post(format!("{}/waiters/cancel", server.base_url))
        .json(&json!({ "session_id": "agy-exit", "session_secret": "wrong" }))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_secret_cancel.status(), reqwest::StatusCode::FORBIDDEN);

    let cancel_one: Value = http
        .post(format!("{}/waiters/cancel", server.base_url))
        .json(&json!({ "session_id": "agy-exit", "session_secret": agy_secret }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cancel_one["cancelled"], 1);

    let wait_payload = tokio::time::timeout(Duration::from_secs(3), wait_task)
        .await
        .expect("POST /waiters/cancel must unblock parked wait_for_message immediately")
        .unwrap();
    assert_eq!(wait_payload["cancelled"], true);
    assert_eq!(wait_payload["timed_out"], false);
    assert_eq!(wait_payload["messages"].as_array().unwrap().len(), 0);

    // Messages sent after cancellation must remain intact in SQLite for the next drain.
    peer.call_tool(
        "send",
        json!({
            "to_session": "agy-exit",
            "body": "intact after http cancel"
        }),
    )
    .await;

    let drained = agy.call_tool("wait", json!({ "timeout_seconds": 0 })).await;
    assert_ne!(drained["cancelled"], true);
    assert_eq!(drained["timed_out"], false);
    assert_eq!(drained["messages"].as_array().unwrap().len(), 1);
    assert_eq!(drained["echo_rendered"], false);
    assert_eq!(drained["messages"][0]["body"], "intact after http cancel");

    // Unconfigured admin token rejects all: true with 403 Forbidden.
    let cancel_all_disabled = http
        .post(format!("{}/waiters/cancel", server.base_url))
        .json(&json!({ "all": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(cancel_all_disabled.status(), reqwest::StatusCode::FORBIDDEN);

    // Scoped cancel also accepts X-Agentelegraph-Session-* headers.
    let mut waiter_hdr = McpHttpClient::connect(&server.base_url, "codex-bg-hdr").await;
    let secret_for_hdr = peer_secret.clone();
    let task_hdr = tokio::spawn(async move {
        waiter_hdr
            .call_tool(
                "wait",
                json!({
                    "session_id": "codex-peer",
                    "session_secret": secret_for_hdr,
                    "timeout_seconds": -1
                }),
            )
            .await
    });
    peer.wait_for_session_status("codex-peer", "listening", true)
        .await;

    let cancel_via_headers: Value = http
        .post(format!("{}/waiters/cancel", server.base_url))
        .header(
            agentelegraph::protocol::http::HEADER_SESSION_ID,
            "codex-peer",
        )
        .header(
            agentelegraph::protocol::http::HEADER_SESSION_SECRET,
            &peer_secret,
        )
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cancel_via_headers["cancelled"], 1);

    let res_hdr = tokio::time::timeout(Duration::from_secs(3), task_hdr)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(res_hdr["cancelled"], true);

    server.stop().await;
}

#[tokio::test]
async fn e2e_http_cancel_all_waiters_requires_configured_admin_token() {
    let dir = tempdir().unwrap();
    let token_path = dir.path().join("admin.token");
    agentelegraph::util::fs::write_owner_only_atomic(&token_path, b"operator-secret-token\n")
        .unwrap();

    let mut config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
        .unwrap()
        .config;
    config.server.admin_token_file = Some(token_path);

    let server = TestServer::start_in_memory_with_config(
        config,
        Some(DEFAULT_SSE_KEEP_ALIVE),
        TestServer::default_broker_options(),
    )
    .await;
    let http = localhost_http_client();

    let mut agy = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let mut peer = McpHttpClient::connect(&server.base_url, "codex").await;

    let agy_secret = agy
        .call_tool(
            "register",
            json!({
                "session_id": "agy-admin",
                "vendor": "antigravity",
                "workspace": "/workspace/agentelegraph"
            }),
        )
        .await["session_secret"]
        .as_str()
        .unwrap()
        .to_owned();
    let peer_secret = peer
        .call_tool(
            "register",
            json!({
                "session_id": "codex-admin",
                "vendor": "codex",
                "workspace": "/workspace/agentelegraph"
            }),
        )
        .await["session_secret"]
        .as_str()
        .unwrap()
        .to_owned();

    let mut waiter_a = McpHttpClient::connect(&server.base_url, "agy-bg-a").await;
    let mut waiter_b = McpHttpClient::connect(&server.base_url, "codex-bg-b").await;
    let task_a = tokio::spawn(async move {
        waiter_a
            .call_tool(
                "wait",
                json!({
                    "session_id": "agy-admin",
                    "session_secret": agy_secret,
                    "timeout_seconds": -1
                }),
            )
            .await
    });
    let task_b = tokio::spawn(async move {
        waiter_b
            .call_tool(
                "wait",
                json!({
                    "session_id": "codex-admin",
                    "session_secret": peer_secret,
                    "timeout_seconds": -1
                }),
            )
            .await
    });

    peer.wait_for_session_status("agy-admin", "listening", true)
        .await;
    peer.wait_for_session_status("codex-admin", "listening", true)
        .await;

    // Missing admin token -> 401 Unauthorized.
    let missing_token = http
        .post(format!("{}/waiters/cancel", server.base_url))
        .json(&json!({ "all": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_token.status(), reqwest::StatusCode::UNAUTHORIZED);

    // Wrong admin token -> 403 Forbidden.
    let wrong_token = http
        .post(format!("{}/waiters/cancel", server.base_url))
        .header(
            agentelegraph::protocol::http::HEADER_ADMIN_TOKEN,
            "wrong-token",
        )
        .json(&json!({ "all": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_token.status(), reqwest::StatusCode::FORBIDDEN);

    // Valid admin token -> 200 OK and cancels both parked waiters.
    let cancel_all: Value = http
        .post(format!("{}/waiters/cancel", server.base_url))
        .header(
            agentelegraph::protocol::http::HEADER_ADMIN_TOKEN,
            "operator-secret-token",
        )
        .json(&json!({ "all": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cancel_all["cancelled"], 2);

    let res_a = tokio::time::timeout(Duration::from_secs(3), task_a)
        .await
        .unwrap()
        .unwrap();
    let res_b = tokio::time::timeout(Duration::from_secs(3), task_b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(res_a["cancelled"], true);
    assert_eq!(res_b["cancelled"], true);

    server.stop().await;
}

#[tokio::test]
async fn e2e_idle_streams_receive_sse_keep_alive_and_stay_open() {
    let server =
        TestServer::start_in_memory_with_sse_keep_alive(Some(Duration::from_millis(50))).await;

    let mut agy = McpHttpClient::connect(&server.base_url, "antigravity-idle").await;
    let mut sender = McpHttpClient::connect(&server.base_url, "codex-idle").await;

    let agy_reg = agy
        .call_tool(
            "register",
            json!({
                "session_id": "agy-idle",
                "vendor": "antigravity",
                "workspace": "/workspace/agentelegraph"
            }),
        )
        .await;
    let agy_secret = agy_reg["session_secret"].as_str().unwrap().to_owned();

    sender
        .call_tool(
            "register",
            json!({
                "session_id": "codex-idle",
                "vendor": "codex",
                "workspace": "/workspace/agentelegraph"
            }),
        )
        .await;

    // 1. Standalone GET /mcp SSE stream receives keep-alive comment frames while idle.
    let standalone_sse = agy.open_sse_stream().await;
    let mut standalone_stream = standalone_sse.bytes_stream();
    let saw_get_keep_alive = tokio::time::timeout(Duration::from_secs(2), async {
        let mut buf = String::new();
        while let Some(chunk) = standalone_stream.next().await {
            let bytes = chunk.unwrap();
            buf.push_str(&String::from_utf8_lossy(&bytes));
            if buf.lines().any(|line| line.starts_with(':')) {
                return true;
            }
        }
        false
    })
    .await
    .expect("GET /mcp stream should emit SSE keep-alive comment frames while idle");
    assert!(saw_get_keep_alive);
    drop(standalone_stream);

    // 2. Parked POST /mcp wait_for_message stream receives keep-alive comment frames
    //    and remains open until a message arrives.
    let waiter = McpHttpClient::connect(&server.base_url, "agy-bg-keepalive").await;
    let resp = waiter
        .post_tool_call_stream(
            99,
            "wait",
            json!({
                "session_id": "agy-idle",
                "session_secret": agy_secret,
                "timeout_seconds": -1
            }),
        )
        .await;

    let mut post_stream = resp.bytes_stream();
    let mut buf = String::new();
    let keep_alive_count = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(chunk) = post_stream.next().await {
            let bytes = chunk.unwrap();
            buf.push_str(&String::from_utf8_lossy(&bytes));
            let count = buf.lines().filter(|line| line.starts_with(':')).count();
            if count >= 2 {
                return count;
            }
        }
        0
    })
    .await
    .expect("parked POST /mcp wait_for_message stream should receive keep-alive frames");
    assert!(keep_alive_count >= 2);

    // Now deliver a message and confirm the same parked SSE stream finishes cleanly with it.
    sender
        .call_tool(
            "send",
            json!({
                "to_session": "agy-idle",
                "body": "arrived after keep-alive frames"
            }),
        )
        .await;

    let full_body = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(chunk) = post_stream.next().await {
            let bytes = chunk.unwrap();
            buf.push_str(&String::from_utf8_lossy(&bytes));
        }
        buf
    })
    .await
    .expect("parked POST /mcp stream should complete once a message arrives");

    let envelope = parse_mcp_envelope(&full_body).unwrap();
    let payload_text = envelope["result"]["content"][0]["text"].as_str().unwrap();
    let payload: Value = serde_json::from_str(payload_text).unwrap();
    assert_eq!(payload["timed_out"], false);
    assert!(payload.get("cancelled").is_none());
    assert_eq!(payload["echo_rendered"], false);
    assert_eq!(
        payload["messages"][0]["body"],
        "arrived after keep-alive frames"
    );

    server.stop().await;
}
