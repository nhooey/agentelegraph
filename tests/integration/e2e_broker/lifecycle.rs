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
use agentelegraph::core::{SessionId, TimestampMs};
#[allow(unused_imports)]
use agentelegraph::server::{
    DEFAULT_SSE_DROP_GRACE_WINDOW, DEFAULT_SSE_KEEP_ALIVE, serve_with_sse_keep_alive,
};
#[allow(unused_imports)]
use agentelegraph::storage::{BrokerStore, InMemoryStore, StoredMcpSession, sqlite::SqliteStore};

use super::support::{McpHttpClient, TestServer, localhost_http_client};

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
                "wait",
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
            "send",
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
            "wait",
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
            "send",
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
        .call_tool("wait", json!({ "timeout_seconds": 1 }))
        .await;
    assert_eq!(peer_wait["timed_out"], false);
    assert_eq!(
        peer_wait["messages"][0]["body"],
        "Sent using restored Mcp-Session-Id and bound session"
    );

    peer.call_tool(
        "send",
        json!({
            "to_session": "agy-session",
            "thread_id": "Post-restart session restore",
            "body": "Reply to restored listener"
        }),
    )
    .await;

    let agy_wait = agy.call_tool("wait", json!({ "timeout_seconds": 1 })).await;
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
    let server = TestServer::start_in_memory().await;
    let http = localhost_http_client();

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
            "send",
            json!({
                "to_session": "worker-reclaim",
                "body": "queued before DELETE /mcp"
            }),
        )
        .await;

    // 2. Clean exit via DELETE /mcp removes the session from POST /query while preserving unread messages.
    let del_status = worker_v1.delete_session().await;
    assert!(del_status.is_success());

    let sessions_after_delete: serde_json::Value = http
        .post(format!("{}/query", server.base_url))
        .json(&json!({ "view": "sessions" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids_after_delete: Vec<&str> = sessions_after_delete["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["session_id"].as_str())
        .collect();
    assert!(
        !ids_after_delete.contains(&"worker-reclaim"),
        "exited session must not appear in POST /query: {ids_after_delete:?}"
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
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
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
            "send",
            json!({
                "to_session": "worker-reclaim",
                "body": "queued before PTY clean exit"
            }),
        )
        .await;

    // Unauthenticated clean_exit must be rejected (401) and wrong secret must be rejected (403).
    let unauth_cancel_exit = http
        .post(format!("{}/waiters/cancel", server.base_url))
        .json(&json!({ "session_id": "worker-reclaim", "clean_exit": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        unauth_cancel_exit.status(),
        reqwest::StatusCode::UNAUTHORIZED
    );

    let wrong_secret_cancel_exit = http
        .post(format!("{}/waiters/cancel", server.base_url))
        .json(&json!({
            "session_id": "worker-reclaim",
            "session_secret": "wrong-secret",
            "clean_exit": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        wrong_secret_cancel_exit.status(),
        reqwest::StatusCode::FORBIDDEN
    );

    let cancel_exit = http
        .post(format!("{}/waiters/cancel", server.base_url))
        .json(&json!({
            "session_id": "worker-reclaim",
            "session_secret": secret_v2,
            "clean_exit": true
        }))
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
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(drained_v3["messages"].as_array().unwrap().len(), 1);
    assert_eq!(drained_v3["echo_rendered"], false);
    assert_eq!(
        drained_v3["messages"][0]["body"],
        "queued before PTY clean exit"
    );

    server.stop().await;
}

#[tokio::test]
async fn e2e_http_security_middleware_enforces_content_type_origin_host_body_limit_and_payload_bounds()
 {
    let server = TestServer::start_in_memory().await;
    let http = localhost_http_client();

    // 1. text/plain POST to JSON management endpoints fails closed (415 Unsupported Media Type).
    let text_plain = http
        .post(format!("{}/query", server.base_url))
        .header("content-type", "text/plain")
        .body(r#"{"view":"sessions"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(
        text_plain.status(),
        reqwest::StatusCode::UNSUPPORTED_MEDIA_TYPE
    );

    // 2. Any non-empty Origin fails closed (403) even when server.allowed_origins is empty.
    let bad_origin_mgmt = http
        .post(format!("{}/query", server.base_url))
        .header("origin", "https://evil.example")
        .json(&json!({ "view": "sessions" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_origin_mgmt.status(), reqwest::StatusCode::FORBIDDEN);

    let mcp_init = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "sec-test", "version": "0.1.0" }
        }
    });
    let bad_origin_mcp = http
        .post(format!("{}/mcp", server.base_url))
        .header("origin", "https://evil.example")
        .header("accept", "application/json, text/event-stream")
        .json(&mcp_init)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_origin_mcp.status(), reqwest::StatusCode::FORBIDDEN);

    // 3. Disallowed Host header fails closed (403) on both management routes and /mcp.
    let bad_host_health = http
        .get(format!("{}/healthz", server.base_url))
        .header("host", "evil.example:7337")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_host_health.status(), reqwest::StatusCode::FORBIDDEN);

    let bad_host_mcp = http
        .post(format!("{}/mcp", server.base_url))
        .header("host", "evil.example:7337")
        .header("accept", "application/json, text/event-stream")
        .json(&mcp_init)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_host_mcp.status(), reqwest::StatusCode::FORBIDDEN);

    // 4. Oversized /mcp body (> MAX_HTTP_BODY_BYTES) returns 413 Payload Too Large.
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpStream;

        let addr = server.base_url.strip_prefix("http://").unwrap();
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let oversized_len = agentelegraph::server::MAX_HTTP_BODY_BYTES + 1024;
        let req = format!(
            "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {oversized_len}\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut buf = [0_u8; 512];
        let n = stream.read(&mut buf).await.unwrap();
        let response_head = String::from_utf8_lossy(&buf[..n]);
        assert!(
            response_head.starts_with("HTTP/1.1 413"),
            "expected HTTP/1.1 413 Payload Too Large, got: {response_head:?}"
        );
    }

    // 5. Oversized metadata and oversized message body return 400 Bad Request.
    let sender_reg: Value = http
        .post(format!("{}/sessions/register", server.base_url))
        .json(&json!({
            "session_id": "bounds-sender",
            "vendor": "codex",
            "workspace": "/workspace/agentelegraph"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sender_secret = sender_reg["session_secret"].as_str().unwrap().to_owned();

    let _receiver_reg = http
        .post(format!("{}/sessions/register", server.base_url))
        .json(&json!({
            "session_id": "bounds-receiver",
            "vendor": "codex",
            "workspace": "/workspace/agentelegraph"
        }))
        .send()
        .await
        .unwrap();

    let mut too_many_meta = serde_json::Map::new();
    for idx in 0..=agentelegraph::protocol::http::MAX_MESSAGE_METADATA_ENTRIES {
        too_many_meta.insert(format!("k{idx}"), Value::String("v".to_owned()));
    }
    let oversized_meta_resp = http
        .post(format!("{}/messages/send", server.base_url))
        .json(&json!({
            "from_session": "bounds-sender",
            "session_secret": sender_secret,
            "to_session": "bounds-receiver",
            "body": "hello",
            "metadata": Value::Object(too_many_meta),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        oversized_meta_resp.status(),
        reqwest::StatusCode::BAD_REQUEST
    );

    let oversized_body_resp = http
        .post(format!("{}/messages/send", server.base_url))
        .json(&json!({
            "from_session": "bounds-sender",
            "session_secret": sender_secret,
            "to_session": "bounds-receiver",
            "body": "a".repeat(agentelegraph::core::MessageBody::MAX_BYTES + 1),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        oversized_body_resp.status(),
        reqwest::StatusCode::BAD_REQUEST
    );

    server.stop().await;

    // 6. Non-loopback Tailscale/VPN Host matching server.host or server.allowed_hosts succeeds on /mcp.
    let mut ts_config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
        .unwrap()
        .config;
    ts_config.server.host = "100.64.0.42".to_owned();
    ts_config.server.allowed_hosts = vec!["devbox.tailnet.ts.net".to_owned()];
    ts_config.server.allowed_origins = vec!["https://console.tailnet.ts.net".to_owned()];

    let ts_server = TestServer::start_in_memory_with_config(
        ts_config,
        Some(DEFAULT_SSE_KEEP_ALIVE),
        TestServer::default_broker_options(),
    )
    .await;

    for allowed_host in ["100.64.0.42:7337", "devbox.tailnet.ts.net:7337"] {
        let resp = http
            .post(format!("{}/mcp", ts_server.base_url))
            .header("host", allowed_host)
            .header("origin", "https://console.tailnet.ts.net")
            .header("accept", "application/json, text/event-stream")
            .json(&mcp_init)
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::OK,
            "Tailscale Host {allowed_host} with allowed Origin must succeed on /mcp"
        );
    }

    let disallowed_origin = http
        .post(format!("{}/mcp", ts_server.base_url))
        .header("host", "devbox.tailnet.ts.net:7337")
        .header("origin", "https://unlisted.example")
        .header("accept", "application/json, text/event-stream")
        .json(&mcp_init)
        .send()
        .await
        .unwrap();
    assert_eq!(disallowed_origin.status(), reqwest::StatusCode::FORBIDDEN);

    // Duplicate Origin headers where the first is allowed and the second is disallowed must fail closed.
    let duplicate_origin = http
        .post(format!("{}/query", ts_server.base_url))
        .header("host", "devbox.tailnet.ts.net:7337")
        .header("origin", "https://console.tailnet.ts.net")
        .header("origin", "https://evil.example")
        .json(&json!({ "view": "sessions" }))
        .send()
        .await
        .unwrap();
    assert_eq!(duplicate_origin.status(), reqwest::StatusCode::FORBIDDEN);

    // Duplicate Host headers must fail closed (400 from hyper or 403 from middleware).
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpStream;

        let addr = ts_server.base_url.strip_prefix("http://").unwrap();
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let req = "GET /healthz HTTP/1.1\r\nHost: 127.0.0.1:7337\r\nHost: evil.example:7337\r\nConnection: close\r\n\r\n";
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut buf = [0_u8; 512];
        let n = stream.read(&mut buf).await.unwrap();
        let response_head = String::from_utf8_lossy(&buf[..n]);
        assert!(
            response_head.starts_with("HTTP/1.1 400") || response_head.starts_with("HTTP/1.1 403"),
            "expected 400 or 403 for duplicate Host headers, got: {response_head:?}"
        );
    }

    ts_server.stop().await;
}

#[tokio::test]
async fn e2e_abrupt_get_mcp_drop_retires_zombie_claude_subscriber_after_grace_window() {
    let server = TestServer::start_in_memory().await;
    let claude_id = SessionId::parse("claude-zombie").unwrap();

    let mut claude = McpHttpClient::connect(&server.base_url, "claude-zombie").await;
    claude
        .call_tool(
            "register",
            json!({
                "session_id": "claude-zombie",
                "vendor": "claude-code",
                "workspace": "/repo/agentelegraph"
            }),
        )
        .await;
    assert!(server.broker.push_channels().has_subscriber(&claude_id));

    // Open GET /mcp, drop it, and immediately reconnect within the grace window:
    // the subscriber must remain registered.
    let sse_first = claude.open_sse_stream().await;
    assert_eq!(sse_first.status(), reqwest::StatusCode::OK);
    drop(sse_first);
    tokio::time::sleep(Duration::from_millis(25)).await;
    let sse_reconnected = claude.open_sse_stream().await;
    assert_eq!(sse_reconnected.status(), reqwest::StatusCode::OK);
    tokio::time::sleep(DEFAULT_SSE_DROP_GRACE_WINDOW + Duration::from_millis(150)).await;
    assert!(
        server.broker.push_channels().has_subscriber(&claude_id),
        "reconnecting GET /mcp within the grace window must keep Claude subscriber alive"
    );

    // Abruptly drop the last GET /mcp stream without reconnecting:
    // after the grace window elapses, the zombie subscriber must be retired.
    drop(sse_reconnected);
    let deadline =
        tokio::time::Instant::now() + DEFAULT_SSE_DROP_GRACE_WINDOW + Duration::from_secs(2);
    while server.broker.push_channels().has_subscriber(&claude_id) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "zombie Claude subscriber was not retired after GET /mcp drop + grace window"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    server.stop().await;
}

#[tokio::test]
async fn e2e_abrupt_post_mcp_wait_drop_cancels_before_draining_incoming_messages() {
    let server = TestServer::start_in_memory().await;

    let mut sender = McpHttpClient::connect(&server.base_url, "sender-drop").await;
    sender
        .call_tool(
            "register",
            json!({
                "session_id": "sender-drop",
                "vendor": "codex",
                "workspace": "/repo/agentelegraph"
            }),
        )
        .await;

    let mut agy = McpHttpClient::connect(&server.base_url, "agy-drop").await;
    agy.call_tool(
        "register",
        json!({
            "session_id": "agy-drop",
            "vendor": "antigravity",
            "workspace": "/repo/agentelegraph"
        }),
    )
    .await;

    // Start an indefinite POST /mcp `wait` stream and wait until WakeupHub reports it listening.
    let req_id = agy.next_request_id();
    let wait_stream = agy
        .post_tool_call_stream(req_id, "wait", json!({ "timeout_seconds": -1 }))
        .await;
    assert_eq!(wait_stream.status(), reqwest::StatusCode::OK);
    sender
        .wait_for_session_status("agy-drop", "listening", true)
        .await;

    // Abruptly drop the POST /mcp response body without sending notifications/cancelled.
    drop(wait_stream);

    // The orphaned wait task must be cancelled and leave WakeupHub cleanly.
    sender
        .wait_for_session_status("agy-drop", "listening", false)
        .await;

    // A message sent after the abrupt drop must stay pending in SQLite rather than being
    // silently drained and discarded by an orphaned waiter task.
    sender
        .call_tool(
            "send",
            json!({
                "to_session": "agy-drop",
                "body": "Must survive dropped POST /mcp wait"
            }),
        )
        .await;

    let drained = agy.call_tool("wait", json!({ "timeout_seconds": 0 })).await;
    let messages = drained["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["body"], "Must survive dropped POST /mcp wait");

    server.stop().await;
}

#[tokio::test]
async fn e2e_sibling_post_mcp_error_or_abort_does_not_cancel_active_wait() {
    let server = TestServer::start_in_memory().await;

    let mut sender = McpHttpClient::connect(&server.base_url, "sender-sibling").await;
    sender
        .call_tool(
            "register",
            json!({
                "session_id": "sender-sibling",
                "vendor": "codex",
                "workspace": "/repo/agentelegraph"
            }),
        )
        .await;

    let mut agy = McpHttpClient::connect(&server.base_url, "agy-sibling").await;
    agy.call_tool(
        "register",
        json!({
            "session_id": "agy-sibling",
            "vendor": "antigravity",
            "workspace": "/repo/agentelegraph"
        }),
    )
    .await;

    // Advance `sibling_req_id` before cloning so the parked `wait` and sibling `send` use
    // distinct JSON-RPC request IDs on the same `Mcp-Session-Id`.
    let sibling_req_id = agy.next_request_id();
    let mut agy_for_wait = agy.clone();
    let wait_task = tokio::spawn(async move {
        agy_for_wait
            .call_tool("wait", json!({ "timeout_seconds": -1 }))
            .await
    });

    sender
        .wait_for_session_status("agy-sibling", "listening", true)
        .await;

    // 1. A non-SSE error response (406 Not Acceptable) on the same Mcp-Session-Id must not cancel
    //    the active `wait`.
    let not_acceptable = agy
        .http_client()
        .post(agy.mcp_url())
        .header("Mcp-Session-Id", agy.session_id())
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .body(r#"{"jsonrpc":"2.0","id":9001,"method":"tools/list","params":{}}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(not_acceptable.status(), reqwest::StatusCode::NOT_ACCEPTABLE);

    // 2. A 400 Bad Request (invalid JSON) on the same Mcp-Session-Id must not cancel the `wait`.
    let bad_request = agy
        .http_client()
        .post(agy.mcp_url())
        .header("Mcp-Session-Id", agy.session_id())
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .body("{not-json")
        .send()
        .await
        .unwrap();
    assert!(bad_request.status().is_client_error());

    // 3. Abruptly dropping a sibling SSE POST /mcp (`send` with `wait_reply_seconds`) on the same
    //    Mcp-Session-Id must cancel only that sibling request, leaving the parked `wait` intact.
    let sibling_stream = agy
        .post_tool_call_stream(
            sibling_req_id,
            "send",
            json!({
                "to_session": "sender-sibling",
                "thread_id": "sibling-thread",
                "body": "sibling request",
                "wait_reply_seconds": 30
            }),
        )
        .await;
    assert_eq!(sibling_stream.status(), reqwest::StatusCode::OK);
    drop(sibling_stream);
    tokio::time::sleep(Duration::from_millis(50)).await;

    // The original parked `wait` must still be active and receive the next message.
    sender
        .call_tool(
            "send",
            json!({
                "to_session": "agy-sibling",
                "body": "Delivered to surviving wait"
            }),
        )
        .await;

    let wait_resp = tokio::time::timeout(Duration::from_secs(2), wait_task)
        .await
        .expect("parked wait must survive sibling POST errors and aborts")
        .unwrap();
    assert_eq!(wait_resp["timed_out"], false);
    assert!(wait_resp.get("cancelled").is_none());
    let messages = wait_resp["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["body"], "Delivered to surviving wait");

    server.stop().await;
}

#[tokio::test]
async fn e2e_stale_delete_mcp_leaves_live_owner_channel_and_waiter_untouched() {
    let server = TestServer::start_in_memory().await;
    let http = localhost_http_client();
    let shared_id = SessionId::parse("shared-claude").unwrap();

    let mut sender = McpHttpClient::connect(&server.base_url, "sender-owner").await;
    sender
        .call_tool(
            "register",
            json!({
                "session_id": "sender-owner",
                "vendor": "codex",
                "workspace": "/repo/agentelegraph"
            }),
        )
        .await;

    // Connection 1 registers `shared-claude` (Claude push channel) and opens GET /mcp.
    let mut conn1 = McpHttpClient::connect(&server.base_url, "claude-conn1").await;
    let reg1 = conn1
        .call_tool(
            "register",
            json!({
                "session_id": "shared-claude",
                "vendor": "claude-code",
                "workspace": "/repo/agentelegraph"
            }),
        )
        .await;
    let secret = reg1["session_secret"].as_str().unwrap().to_owned();
    let _sse1 = conn1.open_sse_stream().await;

    // Connection 2 re-registers the SAME session with the matching secret (same session_epoch),
    // replacing the active ClaudeMcpChannel peer.
    let mut conn2 = McpHttpClient::connect(&server.base_url, "claude-conn2").await;
    conn2
        .call_tool(
            "register",
            json!({
                "session_id": "shared-claude",
                "session_secret": secret,
                "vendor": "claude-code",
                "workspace": "/repo/agentelegraph"
            }),
        )
        .await;
    let sse2 = conn2.open_sse_stream().await;
    assert_eq!(sse2.status(), reqwest::StatusCode::OK);

    // Stale connection 1 sends DELETE /mcp: it must NOT evict connection 2's push channel
    // or mark `shared-claude` exited.
    let del_status = conn1.delete_session().await;
    assert!(del_status.is_success());
    assert!(
        server.broker.push_channels().has_subscriber(&shared_id),
        "stale DELETE /mcp must not evict live owner's push channel"
    );

    let sessions: Value = http
        .post(format!("{}/query", server.base_url))
        .json(&json!({ "view": "sessions", "sessions": { "session_id": "shared-claude" } }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        sessions["items"].as_array().unwrap().len(),
        1,
        "stale DELETE /mcp must not mark session exited while live mcp_sessions binding remains"
    );

    // Sending a message still pushes live over connection 2's GET /mcp SSE stream.
    let send_resp = sender
        .call_tool(
            "send",
            json!({
                "to_session": "shared-claude",
                "body": "Delivered to live conn2 after stale DELETE"
            }),
        )
        .await;
    assert_eq!(send_resp["pushed_via_claude_channel"], true);

    let mut sse_stream = sse2.bytes_stream();
    let mut received = String::new();
    let read_res = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(chunk) = sse_stream.next().await {
            let bytes = chunk.unwrap();
            received.push_str(&String::from_utf8_lossy(&bytes));
            if received.contains("Delivered to live conn2 after stale DELETE") {
                break;
            }
        }
    })
    .await;
    assert!(
        read_res.is_ok(),
        "live conn2 SSE stream did not receive push notification; got: {received:?}"
    );

    server.stop().await;
}

#[tokio::test]
async fn e2e_direct_http_claude_sse_reconnect_receives_push_after_broker_restart() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("claude-restart-push.sqlite3");
    let server = TestServer::start(&db_path).await;
    let claude_id = SessionId::parse("claude-restart").unwrap();

    let mut claude = McpHttpClient::connect(&server.base_url, "claude-restart").await;
    claude
        .call_tool(
            "register",
            json!({
                "session_id": "claude-restart",
                "vendor": "claude-code",
                "workspace": "/repo/agentelegraph",
                "supports_claude_channel": true
            }),
        )
        .await;

    let mut sender = McpHttpClient::connect(&server.base_url, "sender-restart").await;
    sender
        .call_tool(
            "register",
            json!({
                "session_id": "sender-restart",
                "vendor": "codex",
                "workspace": "/repo/agentelegraph"
            }),
        )
        .await;

    // Restart the broker on the same SQLite DB.
    server.stop().await;
    let restarted = TestServer::start(&db_path).await;

    claude.set_mcp_url(format!("{}/mcp", restarted.base_url));
    sender.set_mcp_url(format!("{}/mcp", restarted.base_url));

    // Direct-HTTP Claude client reconnects ONLY its GET /mcp SSE stream with its pre-restart
    // Mcp-Session-Id (no re-initialize, no register tool call).
    let sse = claude.open_sse_stream().await;
    assert_eq!(sse.status(), reqwest::StatusCode::OK);
    assert!(
        restarted.broker.push_channels().has_subscriber(&claude_id),
        "GET /mcp restore must re-register ClaudeMcpChannel via on_initialized(SessionRestoreMarker)"
    );

    let send_resp = sender
        .call_tool(
            "send",
            json!({
                "to_session": "claude-restart",
                "body": "Pushed across broker restart"
            }),
        )
        .await;
    assert_eq!(send_resp["pushed_via_claude_channel"], true);

    let mut sse_stream = sse.bytes_stream();
    let mut received = String::new();
    let read_res = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(chunk) = sse_stream.next().await {
            let bytes = chunk.unwrap();
            received.push_str(&String::from_utf8_lossy(&bytes));
            if received.contains("Pushed across broker restart") {
                break;
            }
        }
    })
    .await;
    assert!(
        read_res.is_ok(),
        "restored Claude SSE stream must receive notifications/claude/channel; got: {received:?}"
    );
    assert!(received.contains("notifications/claude/channel"));

    restarted.stop().await;
}

#[tokio::test]
async fn e2e_healthz_returns_503_during_shutdown_drain() {
    let server = TestServer::start_in_memory().await;
    let http = localhost_http_client();

    let before = http
        .get(format!("{}/healthz", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(before.status(), reqwest::StatusCode::OK);

    // Initiate graceful shutdown drain (cancels `shutdown_token`).
    let _ = server.broker.begin_shutdown();

    let during_drain = http
        .get(format!("{}/healthz", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(
        during_drain.status(),
        reqwest::StatusCode::SERVICE_UNAVAILABLE
    );
    let body: Value = during_drain.json().await.unwrap();
    assert_eq!(body["status"], "degraded");

    server.stop().await;
}

#[test]
fn e2e_detached_mcp_sessions_prune_by_ttl_and_count_cap() {
    fn exercise_store(store: &mut dyn BrokerStore) {
        let now = TimestampMs::new(100_000).unwrap();
        let live_id = SessionId::parse("live-session").unwrap();
        let secret = agentelegraph::core::SessionSecret::parse("secret-live").unwrap();
        let reg = store
            .register(agentelegraph::core::RegisterInput {
                session_id: live_id.clone(),
                vendor: agentelegraph::core::ClientVendor::Known(
                    agentelegraph::core::Harness::Codex,
                ),
                workspace: "/repo".to_owned(),
                description: None,
                conversation_id: None,
                metadata: BTreeMap::new(),
                supports_claude_channel: false,
                mode: agentelegraph::core::RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: secret,
                has_active_listener: false,
                session_ttl_seconds: 300,
                static_identity: None,
                now,
            })
            .unwrap();

        // Attached mcp_session with an old timestamp must NEVER be pruned as detached.
        store
            .save_mcp_session(&StoredMcpSession {
                mcp_session_id: "mcp-live".to_owned(),
                initialize_params_json: "{}".to_owned(),
                bound_session_id: Some(live_id),
                session_epoch: reg.session.session_epoch,
                updated_at_ms: TimestampMs::new(1_000).unwrap(),
            })
            .unwrap();

        // Two expired detached sessions (older than 10s TTL relative to now = 100_000)
        // plus three fresh detached sessions.
        for (id, ts) in [
            ("detached-exp-1", 10_000),
            ("detached-exp-2", 20_000),
            ("detached-fresh-1", 95_000),
            ("detached-fresh-2", 96_000),
            ("detached-fresh-3", 97_000),
        ] {
            store
                .save_mcp_session(&StoredMcpSession {
                    mcp_session_id: id.to_owned(),
                    initialize_params_json: "{}".to_owned(),
                    bound_session_id: None,
                    session_epoch: 1,
                    updated_at_ms: TimestampMs::new(ts).unwrap(),
                })
                .unwrap();
        }

        // TTL = 10s prunes `detached-exp-1` & `detached-exp-2`; max_detached = 2 evicts
        // `detached-fresh-1`, leaving `detached-fresh-2`, `detached-fresh-3`, and `mcp-live`.
        let pruned = store.prune_detached_mcp_sessions(now, 10, 2).unwrap();
        assert_eq!(pruned, 3);
        assert!(store.load_mcp_session("mcp-live").unwrap().is_some());
        assert!(store.load_mcp_session("detached-exp-1").unwrap().is_none());
        assert!(store.load_mcp_session("detached-exp-2").unwrap().is_none());
        assert!(
            store
                .load_mcp_session("detached-fresh-1")
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .load_mcp_session("detached-fresh-2")
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .load_mcp_session("detached-fresh-3")
                .unwrap()
                .is_some()
        );
    }

    let mut sqlite = SqliteStore::open_in_memory().unwrap();
    exercise_store(&mut sqlite);

    let mut memory = InMemoryStore::new();
    exercise_store(&mut memory);
}
