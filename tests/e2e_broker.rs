#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::Client;
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use agentelegraph::broker::BrokerService;
use agentelegraph::client::mcp::{McpHttpClient as SharedMcpHttpClient, parse_mcp_envelope};
use agentelegraph::config::{FlagOverrides, load_config};
use agentelegraph::server::{DEFAULT_SSE_KEEP_ALIVE, serve_with_sse_keep_alive};
use agentelegraph::storage::sqlite::SqliteStore;

struct TestServer {
    base_url: String,
    shutdown_tx: Option<oneshot::Sender<()>>,
    handle: tokio::task::JoinHandle<()>,
}

impl TestServer {
    async fn start(db_path: &Path) -> Self {
        Self::start_with_sse_keep_alive(db_path, Some(DEFAULT_SSE_KEEP_ALIVE)).await
    }

    async fn start_with_sse_keep_alive(db_path: &Path, sse_keep_alive: Option<Duration>) -> Self {
        Self::start_with_options(db_path, sse_keep_alive, None).await
    }

    async fn start_with_timing_dir(db_path: &Path, timing_dir: &Path) -> Self {
        Self::start_with_options(
            db_path,
            Some(DEFAULT_SSE_KEEP_ALIVE),
            Some(timing_dir.to_path_buf()),
        )
        .await
    }

    async fn start_with_options(
        db_path: &Path,
        sse_keep_alive: Option<Duration>,
        timing_dir: Option<std::path::PathBuf>,
    ) -> Self {
        let flags = FlagOverrides {
            host: Some("127.0.0.1".to_owned()),
            port: Some(7337),
            db_path: Some(db_path.display().to_string()),
            ..FlagOverrides::default()
        };
        let effective = load_config(None, &BTreeMap::new(), &flags).unwrap();
        let config = effective.config;
        let store = SqliteStore::open(db_path, config.storage.busy_timeout_ms).unwrap();
        let broker = BrokerService::with_display_format(
            Box::new(store),
            config.sessions.clone(),
            config.display.clone(),
        )
        .with_timing_dir(timing_dir);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

        let handle = tokio::spawn(async move {
            serve_with_sse_keep_alive(listener, broker, &config, sse_keep_alive, async {
                let _ = shutdown_rx.await;
            })
            .await
            .unwrap();
        });

        Self {
            base_url: format!("http://{addr}"),
            shutdown_tx: Some(shutdown_tx),
            handle,
        }
    }

    async fn stop(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        let _ = tokio::time::timeout(Duration::from_secs(2), self.handle).await;
    }
}

/// Thin panic-on-error test wrapper around [`agentelegraph::client::mcp::McpHttpClient`].
#[derive(Clone)]
struct McpHttpClient {
    inner: SharedMcpHttpClient,
}

impl McpHttpClient {
    async fn connect(base_url: &str, client_name: &str) -> Self {
        let mcp_url = format!("{base_url}/mcp");
        let (inner, init_result) = SharedMcpHttpClient::connect(mcp_url, client_name)
            .await
            .unwrap();
        assert!(
            inner.session_id().is_some(),
            "server must return Mcp-Session-Id header"
        );
        assert_eq!(init_result["serverInfo"]["name"], "agentelegraph");
        assert!(
            init_result["capabilities"]["experimental"]["claude/channel"].is_object(),
            "server must advertise claude/channel capability"
        );
        Self { inner }
    }

    fn mcp_url(&self) -> &str {
        self.inner.mcp_url()
    }

    fn set_mcp_url(&mut self, mcp_url: impl Into<String>) {
        self.inner.set_mcp_url(mcp_url);
    }

    fn session_id(&self) -> &str {
        self.inner
            .session_id()
            .expect("initialized MCP client must have a session_id")
    }

    fn http_client(&self) -> &Client {
        self.inner.http_client()
    }

    fn next_request_id(&mut self) -> u64 {
        self.inner.next_request_id()
    }

    async fn list_tools(&mut self) -> Value {
        self.inner.list_tools().await.unwrap()
    }

    async fn call_tool_raw(&mut self, name: &str, arguments: Value) -> Value {
        self.inner.call_tool_raw(name, arguments).await.unwrap()
    }

    async fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        self.inner.call_tool(name, arguments).await.unwrap()
    }

    async fn send_cancelled(&self, request_id: u64, reason: &str) {
        self.inner.send_cancelled(request_id, reason).await.unwrap();
    }

    async fn delete_session(&self) -> reqwest::StatusCode {
        self.inner.delete_session().await.unwrap()
    }

    async fn open_sse_stream(&self) -> reqwest::Response {
        self.inner.open_sse_stream().await.unwrap()
    }

    async fn post_tool_call_stream(
        &self,
        request_id: u64,
        name: &str,
        arguments: Value,
    ) -> reqwest::Response {
        self.inner
            .post_tool_call_stream(request_id, name, arguments)
            .await
            .unwrap()
    }

    async fn wait_for_session_status(
        &mut self,
        session_id: &str,
        status: &str,
        expected_present: bool,
    ) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let listed = self
                .call_tool(
                    "list_sessions",
                    json!({
                        "filter": {
                            "session_id": session_id,
                            "status": [status]
                        }
                    }),
                )
                .await;
            let present = !listed["sessions"].as_array().unwrap().is_empty();
            if present == expected_present {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for session {session_id} status={status} present={expected_present}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

#[tokio::test]
async fn e2e_antigravity_wait_claude_channel_push_and_restart_durability() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("e2e.sqlite3");

    let server = TestServer::start(&db_path).await;

    // 1. Verify /healthz endpoint.
    let health: Value = Client::new()
        .get(format!("{}/healthz", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["status"], "ok");
    assert_eq!(health["active_sessions"], 0);
    assert_eq!(health["pending_messages"], 0);
    assert_eq!(health["channel_subscribers"], 0);

    // 2. Connect Antigravity and Claude Code clients and register both.
    let mut agy = McpHttpClient::connect(&server.base_url, "antigravity-cli").await;
    let mut claude = McpHttpClient::connect(&server.base_url, "claude-code").await;

    let agy_reg = agy
        .call_tool(
            "register",
            json!({
                "session_id": "agy-main",
                "vendor": "antigravity",
                "workspace": "/workspace/agentelegraph",
                "description": "implementing broker"
            }),
        )
        .await;
    assert_eq!(agy_reg["created"], true);
    let agy_secret = agy_reg["session_secret"]
        .as_str()
        .expect("register must return session_secret")
        .to_owned();

    // Open Claude Code's GET SSE stream before registering so push notifications stream live.
    let claude_sse = claude.open_sse_stream().await;
    let claude_reg = claude
        .call_tool(
            "register",
            json!({
                "session_id": "claude-reviewer",
                "vendor": "claude-code",
                "workspace": "/workspace/agentelegraph",
                "description": "reviewing diffs"
            }),
        )
        .await;
    assert_eq!(claude_reg["session"]["supports_claude_channel"], true);
    let claude_secret = claude_reg["session_secret"]
        .as_str()
        .expect("register must return session_secret")
        .to_owned();

    // 2b. Verify anti-spoofing and unbound-session rejection.
    let spoof_send = claude
        .call_tool_raw(
            "send_message",
            json!({
                "from_session": "agy-main",
                "to_session": "agy-main",
                "body": "spoofed sender"
            }),
        )
        .await;
    assert_eq!(spoof_send["isError"], true);
    assert!(
        spoof_send["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("unauthorized")
    );

    let spoof_wait = agy
        .call_tool_raw(
            "wait_for_message",
            json!({
                "session_id": "claude-reviewer",
                "timeout_seconds": 0
            }),
        )
        .await;
    assert_eq!(spoof_wait["isError"], true);

    let mut unbound = McpHttpClient::connect(&server.base_url, "unbound-client").await;
    let unbound_send = unbound
        .call_tool_raw(
            "send_message",
            json!({
                "to_session": "agy-main",
                "body": "without register"
            }),
        )
        .await;
    assert_eq!(unbound_send["isError"], true);

    // 3. Discover peers via list_sessions (bound Antigravity session uses programmatic display).
    let listed = agy.call_tool("list_sessions", json!({})).await;
    assert_eq!(listed["sessions"].as_array().unwrap().len(), 2);
    assert_eq!(listed["echo_rendered"], false);
    assert!(listed.get("rendered").is_none());

    // 4. Park Antigravity on indefinite wait_for_message (-1) from a secondary connection using session_secret.
    let mut agy_waiter = McpHttpClient::connect(&server.base_url, "antigravity-bg").await;
    let agy_secret_for_wait = agy_secret.clone();
    let wait_task = tokio::spawn(async move {
        agy_waiter
            .call_tool(
                "wait_for_message",
                json!({
                    "session_id": "agy-main",
                    "session_secret": agy_secret_for_wait,
                    "timeout_seconds": -1
                }),
            )
            .await
    });

    claude
        .wait_for_session_status("agy-main", "listening", true)
        .await;
    let send_to_agy = claude
        .call_tool(
            "send_message",
            json!({
                "to_session": "agy-main",
                "thread_id": "pr-1",
                "body": "Please run nix flake check"
            }),
        )
        .await;
    assert_eq!(send_to_agy["pushed_via_claude_channel"], false);
    assert_eq!(send_to_agy["message"]["from_session"], "claude-reviewer");
    assert!(
        send_to_agy["message"].get("body").is_none(),
        "send_message must not echo outbound body in message"
    );
    let _send_id = send_to_agy["message"]["id"].as_i64().unwrap();
    assert_eq!(send_to_agy["echo_rendered"], false);
    assert!(send_to_agy.get("rendered").is_none());

    let wait_result = tokio::time::timeout(Duration::from_secs(3), wait_task)
        .await
        .expect("parked wait_for_message should wake immediately")
        .unwrap();
    assert_eq!(wait_result["timed_out"], false);
    assert_eq!(wait_result["echo_rendered"], false);
    assert!(wait_result.get("rendered").is_none());
    assert_eq!(
        wait_result["messages"][0]["body"],
        "Please run nix flake check"
    );
    assert!(
        wait_result.get("rendered_plain").is_none(),
        "wait_for_message must omit rendered_plain by default"
    );

    // 5. Send from Antigravity to Claude Code and verify live notifications/claude/channel SSE push.
    let sse_reader = tokio::spawn(async move {
        let mut stream = claude_sse.bytes_stream();
        let mut buffer = String::new();
        while let Some(chunk) = stream.next().await {
            let bytes = chunk.unwrap();
            buffer.push_str(&String::from_utf8_lossy(&bytes));
            for line in buffer.lines() {
                if let Some(data) = line.strip_prefix("data:") {
                    let trimmed = data.trim();
                    if let Ok(val) = serde_json::from_str::<Value>(trimmed)
                        && val["method"] == "notifications/claude/channel"
                    {
                        return val;
                    }
                }
            }
        }
        panic!("SSE stream closed without notifications/claude/channel event");
    });

    let send_to_claude = agy
        .call_tool(
            "send_message",
            json!({
                "from_session": "agy-main",
                "to_session": "claude-reviewer",
                "thread_id": "pr-1",
                "body": "All checks are green",
                "metadata": { "status": "passed" }
            }),
        )
        .await;
    assert_eq!(send_to_claude["pushed_via_claude_channel"], true);

    let channel_event = tokio::time::timeout(Duration::from_secs(3), sse_reader)
        .await
        .expect("Claude SSE stream should receive notifications/claude/channel")
        .unwrap();
    let expected_msg_id = send_to_claude["message"]["id"].as_i64().unwrap();
    assert_eq!(
        channel_event["params"]["content"],
        format!("📩 ❮❮❮ 🤖·agy-main  🧵·\"pr-1\"  🔖·{expected_msg_id}\nAll checks are green")
    );
    assert_eq!(channel_event["params"]["meta"]["from_session"], "agy-main");
    assert_eq!(channel_event["params"]["meta"]["status"], "passed");

    // 6. Queue one more message, verify /healthz metrics, restart the broker on the same SQLite DB, and verify durability.
    agy.call_tool(
        "send_message",
        json!({
            "from_session": "agy-main",
            "to_session": "claude-reviewer",
            "body": "Survives broker restart"
        }),
    )
    .await;

    let health_loaded: Value = Client::new()
        .get(format!("{}/healthz", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health_loaded["status"], "ok");
    assert_eq!(health_loaded["active_sessions"], 2);
    assert_eq!(health_loaded["pending_messages"], 2);
    assert_eq!(health_loaded["channel_subscribers"], 1);

    let sessions_resp: Value = Client::new()
        .get(format!("{}/sessions", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sessions_arr = sessions_resp["sessions"].as_array().unwrap();
    assert_eq!(sessions_arr.len(), 2);
    for entry in sessions_arr {
        assert!(entry.get("session_id").and_then(Value::as_str).is_some());
        assert!(entry.get("vendor").and_then(Value::as_str).is_some());
        assert!(entry.get("workspace").and_then(Value::as_str).is_some());
        assert!(entry.get("unread_count").and_then(Value::as_u64).is_some());
        assert!(entry.get("last_seen_at").and_then(Value::as_i64).is_some());
        assert!(entry.get("expires_at").and_then(Value::as_i64).is_some());
        assert!(
            entry.get("session_secret").is_none(),
            "/sessions must never expose session_secret"
        );
    }

    server.stop().await;

    let restarted = TestServer::start(&db_path).await;
    let mut codex_after_restart = McpHttpClient::connect(&restarted.base_url, "codex").await;
    let drained = codex_after_restart
        .call_tool(
            "wait_for_message",
            json!({
                "session_id": "claude-reviewer",
                "session_secret": claude_secret,
                "timeout_seconds": 1
            }),
        )
        .await;
    assert_eq!(drained["timed_out"], false);
    let bodies: Vec<&str> = drained["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["body"].as_str().unwrap())
        .collect();
    assert!(bodies.contains(&"Survives broker restart"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "SQLite DB file must stay u=rw,go= after restart"
        );
    }

    restarted.stop().await;
}

#[tokio::test]
async fn e2e_wait_for_message_cancellation_and_superseding() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("e2e-cancel.sqlite3");

    let server = TestServer::start(&db_path).await;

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
                "wait_for_message",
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
            "send_message",
            json!({
                "to_session": "agy-cancel",
                "body": "after mcp cancel"
            }),
        )
        .await;

    let drained_after_cancel = agy
        .call_tool(
            "wait_for_message",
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
                "wait_for_message",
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
                "wait_for_message",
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
            "send_message",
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
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("e2e-delete-mcp.sqlite3");

    let server = TestServer::start(&db_path).await;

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
                "wait_for_message",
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
            "send_message",
            json!({
                "to_session": "agy-delete-mcp",
                "body": "intact after delete mcp"
            }),
        )
        .await;

    let drained = agy
        .call_tool("wait_for_message", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(drained["timed_out"], false);
    assert_eq!(drained["echo_rendered"], false);
    assert_eq!(drained["messages"][0]["body"], "intact after delete mcp");

    server.stop().await;
}

#[tokio::test]
async fn e2e_http_cancel_waiters_unblocks_parked_listener_and_preserves_messages() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("e2e-http-cancel.sqlite3");

    let server = TestServer::start(&db_path).await;
    let http = Client::new();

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
                "wait_for_message",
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

    let cancel_one: Value = http
        .post(format!("{}/waiters/cancel", server.base_url))
        .json(&json!({ "session_id": "agy-exit" }))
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
        "send_message",
        json!({
            "to_session": "agy-exit",
            "body": "intact after http cancel"
        }),
    )
    .await;

    let drained = agy
        .call_tool("wait_for_message", json!({ "timeout_seconds": 0 }))
        .await;
    assert_ne!(drained["cancelled"], true);
    assert_eq!(drained["timed_out"], false);
    assert_eq!(drained["messages"].as_array().unwrap().len(), 1);
    assert_eq!(drained["echo_rendered"], false);
    assert_eq!(drained["messages"][0]["body"], "intact after http cancel");

    // Park two waiters and cancel all with an empty POST body.
    let mut waiter_a = McpHttpClient::connect(&server.base_url, "agy-bg-a").await;
    let mut waiter_b = McpHttpClient::connect(&server.base_url, "codex-bg-b").await;
    let task_a = tokio::spawn(async move {
        waiter_a
            .call_tool(
                "wait_for_message",
                json!({
                    "session_id": "agy-exit",
                    "session_secret": agy_secret,
                    "timeout_seconds": -1
                }),
            )
            .await
    });
    let task_b = tokio::spawn(async move {
        waiter_b
            .call_tool(
                "wait_for_message",
                json!({
                    "session_id": "codex-peer",
                    "session_secret": peer_secret,
                    "timeout_seconds": -1
                }),
            )
            .await
    });

    peer.wait_for_session_status("agy-exit", "listening", true)
        .await;
    peer.wait_for_session_status("codex-peer", "listening", true)
        .await;

    let cancel_all: Value = http
        .post(format!("{}/waiters/cancel", server.base_url))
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
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("e2e-keepalive.sqlite3");

    let server =
        TestServer::start_with_sse_keep_alive(&db_path, Some(Duration::from_millis(50))).await;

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
            "wait_for_message",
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
            "send_message",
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

#[tokio::test]
async fn e2e_sparse_yaml_config_applies_custom_display_format() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("e2e-yaml-config.sqlite3");
    let config_path = dir.path().join("config.yaml");
    let user_yaml = r#"
display:
  outbound_prefix: "OUT >>"
  inbound_prefix: "IN <<"
"#;
    std::fs::write(&config_path, user_yaml).unwrap();

    let flags = FlagOverrides {
        host: Some("127.0.0.1".to_owned()),
        port: Some(7337),
        db_path: Some(db_path.display().to_string()),
        ..FlagOverrides::default()
    };
    let effective = load_config(Some((&config_path, user_yaml)), &BTreeMap::new(), &flags).unwrap();
    let config = effective.config;
    let store = SqliteStore::open(&db_path, config.storage.busy_timeout_ms).unwrap();
    let broker = BrokerService::with_display_format(
        Box::new(store),
        config.sessions.clone(),
        config.display.clone(),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        serve_with_sse_keep_alive(
            listener,
            broker,
            &config,
            Some(DEFAULT_SSE_KEEP_ALIVE),
            async {
                let _ = shutdown_rx.await;
            },
        )
        .await
        .unwrap();
    });

    let base_url = format!("http://{addr}");
    let mut sender = McpHttpClient::connect(&base_url, "codex-sender").await;
    let mut receiver = McpHttpClient::connect(&base_url, "agy-receiver").await;

    let listed_tools = sender.list_tools().await;
    let tools = listed_tools["tools"].as_array().unwrap();
    let send_tool = tools
        .iter()
        .find(|t| t["name"] == "send_message")
        .expect("send_message tool must be listed");
    assert!(
        send_tool["description"]
            .as_str()
            .unwrap()
            .contains("OUT >> agentelegraph: Sending message"),
        "expected dynamic display.outbound_prefix in tool description, got: {}",
        send_tool["description"]
    );

    sender
        .call_tool(
            "register",
            json!({
                "session_id": "codex-yaml",
                "vendor": "codex",
                "workspace": "/workspace/agentelegraph"
            }),
        )
        .await;
    receiver
        .call_tool(
            "register",
            json!({
                "session_id": "agy-yaml",
                "vendor": "codex",
                "workspace": "/workspace/agentelegraph"
            }),
        )
        .await;

    let sent = sender
        .call_tool(
            "send_message",
            json!({
                "to_session": "agy-yaml",
                "body": "yaml display override"
            }),
        )
        .await;
    let sent_rendered = sent["rendered"].as_str().unwrap();
    let sent_lines: Vec<&str> = sent_rendered.lines().collect();
    assert!(
        sent_lines[0].starts_with("OUT >> "),
        "expected custom YAML outbound_prefix in concise confirmation, got: {sent_rendered:?}"
    );
    assert!(
        !sent_rendered.contains("yaml display override"),
        "send_message must not echo outbound body, got: {sent_rendered:?}"
    );

    let received = receiver
        .call_tool("wait_for_message", json!({ "timeout_seconds": 0 }))
        .await;
    let recv_rendered = received["rendered"].as_str().unwrap();
    let recv_lines: Vec<&str> = recv_rendered.lines().collect();
    assert!(
        recv_lines[0].starts_with("> IN << "),
        "expected custom YAML inbound_prefix inside blockquote, got: {recv_rendered:?}"
    );
    assert!(
        recv_lines[1].starts_with("> ┄"),
        "expected inner divider inside blockquote, got: {recv_rendered:?}"
    );

    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
}

#[tokio::test]
async fn single_call_wait_auto_registers_and_enriched_responses_work_over_mcp() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("auto-register.sqlite3");
    let server = TestServer::start(&db_path).await;

    let mut agy = McpHttpClient::connect(&server.base_url, "agy-auto").await;
    let mut opencode = McpHttpClient::connect(&server.base_url, "opencode-peer").await;

    // 1. Register opencode peer and verify canonical vendor string + enriched fields.
    let oc_reg = opencode
        .call_tool(
            "register",
            json!({
                "session_id": "oc-peer",
                "vendor": "opencode",
                "workspace": "agentelegraph",
                "mode": "on-demand"
            }),
        )
        .await;
    assert_eq!(oc_reg["session"]["vendor"], "opencode");
    assert_eq!(oc_reg["mode"], "on-demand");
    assert_eq!(oc_reg["echo_rendered"], false);
    assert_eq!(oc_reg["echo_inbound_rendered"], false);
    assert!(oc_reg.get("rendered").is_none());
    assert_eq!(oc_reg["active_peers"].as_array().unwrap().len(), 1);

    // 2. Unbound agy client auto-registers + drains in a single wait_for_message call.
    let auto_wait = agy
        .call_tool(
            "wait_for_message",
            json!({
                "session_id": "agy-single-call",
                "vendor": "antigravity",
                "workspace": "agentelegraph",
                "timeout_seconds": 0
            }),
        )
        .await;
    assert_eq!(auto_wait["timed_out"], true);
    assert_eq!(auto_wait["echo_rendered"], false);
    assert!(auto_wait["session_secret"].as_str().is_some());

    // 3. Connection is now bound: agy can send directly without calling register.
    let unknown_err = agy
        .call_tool_raw(
            "send_message",
            json!({
                "to_session": "missing-peer",
                "body": "ping"
            }),
        )
        .await;
    assert_eq!(unknown_err["isError"], true);
    let err_text = unknown_err["content"][0]["text"].as_str().unwrap();
    assert!(err_text.contains("missing-peer"), "got: {err_text}");
    assert!(err_text.contains("oc-peer"), "got: {err_text}");
    assert!(err_text.contains("agy-single-call"), "got: {err_text}");

    server.stop().await;
}

#[tokio::test]
async fn recipient_liveness_warnings_and_revoke_message_work_over_mcp() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("liveness-revoke.sqlite3");

    // Start a broker with a 1-second session TTL so we can observe both Idle and Stale statuses.
    let flags = FlagOverrides {
        host: Some("127.0.0.1".to_owned()),
        port: Some(7337),
        db_path: Some(db_path.display().to_string()),
        ttl_seconds: Some(1),
        ..FlagOverrides::default()
    };
    let effective = load_config(None, &BTreeMap::new(), &flags).unwrap();
    let config = effective.config;
    let store = SqliteStore::open(&db_path, config.storage.busy_timeout_ms).unwrap();
    let broker = BrokerService::with_display_format(
        Box::new(store),
        config.sessions.clone(),
        config.display.clone(),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        serve_with_sse_keep_alive(
            listener,
            broker,
            &config,
            Some(DEFAULT_SSE_KEEP_ALIVE),
            async {
                let _ = shutdown_rx.await;
            },
        )
        .await
        .unwrap();
    });

    let base_url = format!("http://{addr}");
    let mut sender = McpHttpClient::connect(&base_url, "agy-sender").await;
    let mut receiver = McpHttpClient::connect(&base_url, "codex-receiver").await;

    // 1. Verify `revoke_message` is exposed in tools/list.
    let listed_tools = sender.list_tools().await;
    let tools = listed_tools["tools"].as_array().unwrap();
    assert!(
        tools.iter().any(|t| t["name"] == "revoke_message"),
        "revoke_message must be listed in tools/list"
    );

    sender
        .call_tool(
            "register",
            json!({
                "session_id": "agy-sender",
                "vendor": "codex",
                "workspace": "agentelegraph"
            }),
        )
        .await;
    receiver
        .call_tool(
            "register",
            json!({
                "session_id": "codex-receiver",
                "vendor": "codex",
                "workspace": "agentelegraph"
            }),
        )
        .await;

    // 2. Wait until the 1s TTL expires and codex-receiver is classified as stale.
    sender
        .wait_for_session_status("codex-receiver", "stale", true)
        .await;

    let stale_sent = sender
        .call_tool(
            "send_message",
            json!({
                "to_session": "codex-receiver",
                "thread_id": "Stale check",
                "body": "Are you still there?"
            }),
        )
        .await;
    assert_eq!(stale_sent["recipient_status"], "stale");
    assert!(stale_sent["recipient_last_seen_at"].as_i64().is_some());
    let warning = stale_sent["recipient_warning"]
        .as_str()
        .expect("stale send must include recipient_warning");
    assert!(
        warning.contains("⚠️ 🤖·codex-receiver is not active (last seen ")
            && warning.contains("UTC) — message queued; call revoke_message to cancel."),
        "unexpected stale warning: {warning}"
    );
    let sent_rendered = stale_sent["rendered"].as_str().unwrap();
    assert!(
        sent_rendered.ends_with(&format!("\n\n{warning}")),
        "rendered must place warning in a separate paragraph below blockquote: {sent_rendered:?}"
    );
    let stale_msg_id = stale_sent["message"]["id"].as_i64().unwrap();

    // 3. Receiver cannot revoke sender's message.
    let unauth_revoke = receiver
        .call_tool_raw("revoke_message", json!({ "message_id": stale_msg_id }))
        .await;
    assert_eq!(unauth_revoke["isError"], true);

    // 4. Sender revokes the pending message.
    let revoked = sender
        .call_tool("revoke_message", json!({ "message_id": stale_msg_id }))
        .await;
    assert_eq!(revoked["message"]["state"], "revoked");
    assert!(revoked["message"]["revoked_at"].as_i64().is_some());
    assert_eq!(
        revoked["rendered"],
        format!("↩️ ❯ 🤖·`codex-receiver`  🔖·`{stale_msg_id}` revoked")
    );

    // 5. Receiver drains unread: revoked message is never delivered.
    let empty_drain = receiver
        .call_tool("wait_for_message", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(empty_drain["timed_out"], true);
    assert!(empty_drain["messages"].as_array().unwrap().is_empty());

    // 6. Send another message (now receiver is Idle because drain refreshed last_seen_at), deliver it,
    //    and verify revoking an already-delivered message fails with a clear error.
    let idle_sent = sender
        .call_tool(
            "send_message",
            json!({
                "to_session": "codex-receiver",
                "body": "Delivered message"
            }),
        )
        .await;
    assert_eq!(idle_sent["recipient_status"], "idle");
    let idle_warning = idle_sent["recipient_warning"]
        .as_str()
        .expect("idle send must include recipient_warning");
    assert!(
        idle_warning.contains("ℹ️ 🤖·codex-receiver is not currently listening (last seen "),
        "unexpected idle warning: {idle_warning}"
    );
    let delivered_msg_id = idle_sent["message"]["id"].as_i64().unwrap();

    let delivered = receiver
        .call_tool("wait_for_message", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(delivered["messages"].as_array().unwrap().len(), 1);
    assert_eq!(delivered["messages"][0]["id"], delivered_msg_id);

    let revoke_delivered = sender
        .call_tool_raw("revoke_message", json!({ "message_id": delivered_msg_id }))
        .await;
    assert_eq!(revoke_delivered["isError"], true);
    let err_text = revoke_delivered["content"][0]["text"].as_str().unwrap();
    assert!(
        err_text.contains("cannot be revoked") && err_text.contains("delivered"),
        "unexpected revoke-delivered error: {err_text}"
    );

    // 7. Verify the revoked row is still preserved in SQLite for auditing.
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let (state_str, revoked_at_ms): (String, Option<i64>) = conn
        .query_row(
            "SELECT delivery_state, revoked_at_ms FROM messages WHERE id = ?1",
            [stale_msg_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(state_str, "revoked");
    assert!(revoked_at_ms.is_some());

    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
}

#[tokio::test]
async fn e2e_long_multiline_message_preserves_newlines_and_draws_80_col_rules() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("e2e-no-wrap.sqlite3");
    let server = TestServer::start(&db_path).await;

    let mut sender = McpHttpClient::connect(&server.base_url, "agy-sender").await;
    let mut receiver = McpHttpClient::connect(&server.base_url, "codex-receiver").await;

    sender
        .call_tool(
            "register",
            json!({
                "session_id": "agy-sender",
                "vendor": "codex",
                "workspace": "agentelegraph"
            }),
        )
        .await;
    receiver
        .call_tool(
            "register",
            json!({
                "session_id": "codex-receiver",
                "vendor": "codex",
                "workspace": "agentelegraph"
            }),
        )
        .await;

    let long_sentence = "This single sentence intentionally exceeds one hundred and twenty characters so that we prove the broker never hard-wraps or breaks sender lines anywhere.";
    assert!(long_sentence.len() > 120);
    let body = format!("{long_sentence}\n\n- Second paragraph bullet preserved verbatim\n");

    let sent = sender
        .call_tool(
            "send_message",
            json!({
                "to_session": "codex-receiver",
                "thread_id": "Wrapping check",
                "body": body
            }),
        )
        .await;
    let sent_rendered = sent["rendered"].as_str().unwrap();
    let sent_lines: Vec<&str> = sent_rendered.lines().collect();
    assert!(
        sent_lines[0].starts_with("📤 ❯❯❯ 🤖·`codex-receiver`"),
        "expected concise outbound confirmation header on line 1, got: {:?}",
        sent_lines
    );
    assert!(
        !sent_rendered.contains(long_sentence),
        "send_message rendered must not echo outbound body: {:?}",
        sent_lines
    );
    assert_eq!(sent_lines[1], "");
    assert!(
        sent_lines[2].starts_with("ℹ️ 🤖·codex-receiver is not currently listening"),
        "expected idle warning on a separate paragraph, got: {:?}",
        sent_lines
    );

    let received = receiver
        .call_tool("wait_for_message", json!({ "timeout_seconds": 0 }))
        .await;
    let recv_rendered = received["rendered"].as_str().unwrap();
    let recv_lines: Vec<&str> = recv_rendered.lines().collect();
    assert_eq!(
        recv_lines.len(),
        5,
        "must not invent stray trailing lines: {recv_lines:?}"
    );
    assert!(
        recv_lines[0].starts_with("> 📩 ❮❮❮ 🤖·`agy-sender`"),
        "expected inbound header inside blockquote on line 1, got: {recv_lines:?}"
    );
    assert!(
        recv_lines[1].starts_with("> ┄"),
        "expected inner divider inside blockquote on line 2, got: {recv_lines:?}"
    );
    assert_eq!(recv_lines[2], format!("> {long_sentence}"));
    assert_eq!(recv_lines[3], ">");
    assert_eq!(
        recv_lines[4],
        "> - Second paragraph bullet preserved verbatim"
    );

    server.stop().await;
}

#[tokio::test]
async fn e2e_faceted_session_search_and_multi_recipient_count_guards() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("e2e-faceted.sqlite3");
    let server = TestServer::start(&db_path).await;

    let mut coord = McpHttpClient::connect(&server.base_url, "coord").await;
    let mut claude = McpHttpClient::connect(&server.base_url, "claude-worker").await;
    let mut codex = McpHttpClient::connect(&server.base_url, "codex-worker").await;
    let mut other = McpHttpClient::connect(&server.base_url, "other-worker").await;

    coord
        .call_tool(
            "register",
            json!({
                "session_id": "coord",
                "vendor": "codex",
                "workspace": "/git/agentelegraph",
                "mode": "send-only"
            }),
        )
        .await;
    claude
        .call_tool(
            "register",
            json!({
                "session_id": "worker-claude",
                "vendor": "claude-code",
                "workspace": "/git/agentelegraph",
                "mode": "listen"
            }),
        )
        .await;
    codex
        .call_tool(
            "register",
            json!({
                "session_id": "worker-codex",
                "vendor": "codex",
                "workspace": "/git/agentelegraph",
                "mode": "on-demand"
            }),
        )
        .await;
    other
        .call_tool(
            "register",
            json!({
                "session_id": "worker-other",
                "vendor": "opencode",
                "workspace": "/git/other-repo",
                "mode": "listen"
            }),
        )
        .await;

    // 1. Faceted list_sessions query: workspace glob + mode list + exclude_self.
    let listed = coord
        .call_tool(
            "list_sessions",
            json!({
                "filter": {
                    "session_id": "worker-*",
                    "workspace": "*/agentelegraph",
                    "mode": ["listen", "on-demand"],
                    "exclude_self": true
                }
            }),
        )
        .await;
    let listed_ids: Vec<&str> = listed["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["session_id"].as_str().unwrap())
        .collect();
    assert_eq!(listed_ids, vec!["worker-claude", "worker-codex"]);

    // 2. Mutual exclusion and missing max_recipients return structured tool errors.
    let both_err = coord
        .call_tool_raw(
            "send_message",
            json!({
                "to_session": "worker-codex",
                "to_filter": { "session_id": "worker-*" },
                "max_recipients": 2,
                "body": "invalid"
            }),
        )
        .await;
    assert_eq!(both_err["isError"], true);
    assert!(
        both_err["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("not both")
    );

    let no_max_err = coord
        .call_tool_raw(
            "send_message",
            json!({
                "to_filter": { "workspace": "*/agentelegraph" },
                "body": "unbounded"
            }),
        )
        .await;
    assert_eq!(no_max_err["isError"], true);
    assert!(
        no_max_err["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("max_recipients")
    );

    // 3. Exceeding max_recipients fails atomically with ZERO rows inserted in SQLite.
    let guard_err = coord
        .call_tool_raw(
            "send_message",
            json!({
                "to_filter": { "workspace": "*/agentelegraph" },
                "max_recipients": 1,
                "body": "must not persist"
            }),
        )
        .await;
    assert_eq!(guard_err["isError"], true);
    let guard_text = guard_err["content"][0]["text"].as_str().unwrap();
    assert!(guard_text.contains("matched 2 sessions"));
    assert!(guard_text.contains("worker-claude"));
    assert!(guard_text.contains("worker-codex"));

    // 4. dry_run returns matched sessions without inserting any messages.
    let dry = coord
        .call_tool(
            "send_message",
            json!({
                "to_filter": {
                    "workspace": "*/agentelegraph",
                    "vendor": ["claude-code", "codex"]
                },
                "max_recipients": 2,
                "dry_run": true,
                "thread_id": "Dry run check",
                "body": "Preview line 1\nPreview line 2"
            }),
        )
        .await;
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["recipients_count"], 2);
    assert_eq!(
        dry["matched_sessions"],
        json!(["worker-claude", "worker-codex"])
    );
    assert!(dry["rendered"].as_str().unwrap().contains("[dry-run]"));

    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let count_before: i64 = conn
        .query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        count_before, 0,
        "guard failure and dry_run must enqueue zero messages"
    );

    // 5. Real multi-recipient send delivers to both workers and preserves newlines.
    let sent = coord
        .call_tool(
            "send_message",
            json!({
                "to_filter": {
                    "workspace": "*/agentelegraph",
                    "exclude_sessions": ["worker-other"]
                },
                "max_recipients": 2,
                "thread_id": "Broadcast test",
                "body": "First line\nSecond line"
            }),
        )
        .await;
    assert!(sent.get("dry_run").is_none());
    assert_eq!(sent["recipients_count"], 2);
    assert_eq!(sent["deliveries"].as_array().unwrap().len(), 2);
    assert_eq!(
        sent["matched_sessions"],
        json!(["worker-claude", "worker-codex"])
    );
    let rendered = sent["rendered"].as_str().unwrap();
    let multi_lines: Vec<&str> = rendered.lines().collect();
    assert!(
        multi_lines[0].starts_with("📤 ❯❯❯ 🤖·`2 recipients`"),
        "expected concise multi-recipient confirmation header: {rendered:?}"
    );
    assert!(
        multi_lines[1].starts_with("Recipients: `worker-claude`"),
        "expected recipients summary line: {rendered:?}"
    );
    assert!(
        !rendered.contains("First line"),
        "multi-recipient send_message must not echo outbound body: {rendered:?}"
    );

    let claude_inbox = claude
        .call_tool("wait_for_message", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(claude_inbox["echo_rendered"], false);
    assert!(claude_inbox.get("rendered").is_none());
    assert_eq!(claude_inbox["messages"].as_array().unwrap().len(), 1);
    assert_eq!(
        claude_inbox["messages"][0]["body"],
        "First line\nSecond line"
    );

    let codex_inbox = codex
        .call_tool("wait_for_message", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(codex_inbox["echo_rendered"], true);
    assert_eq!(codex_inbox["messages"].as_array().unwrap().len(), 1);
    assert!(codex_inbox["messages"][0].get("body").is_none());
    assert!(
        codex_inbox["rendered"]
            .as_str()
            .unwrap()
            .contains("> First line\n> Second line")
    );

    let other_inbox = other
        .call_tool("wait_for_message", json!({ "timeout_seconds": 0 }))
        .await;
    assert!(other_inbox["messages"].as_array().unwrap().is_empty());

    server.stop().await;
}

#[tokio::test]
async fn e2e_register_reports_humantime_duration_from_prompt_submit_hook() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("broker.db");
    let timing_dir = dir.path().join("register-timing");
    let server = TestServer::start_with_timing_dir(&db_path, &timing_dir).await;

    let mut client = McpHttpClient::connect(&server.base_url, "agy").await;

    // 1. Simulate Antigravity PreInvocation hook firing 4.2s before `register`.
    let started_at_ms = agentelegraph::util::now_unix_ms() - 4_200;
    let hook_payload = json!({
        "conversationId": "conv-e2e-1",
        "cwd": "/work/agentelegraph",
        "lastUserInput": "/agentelegraph register as \"agentelegraph\"",
        "hookEventName": "PreInvocation",
        "invocationNum": 1
    })
    .to_string();
    assert!(
        agentelegraph::hooks::antigravity::handle_prompt_submit_with_dir(
            &hook_payload,
            Some(&timing_dir),
            started_at_ms,
        )
    );

    let reg = client
        .call_tool(
            "register",
            json!({
                "session_id": "agentelegraph",
                "vendor": "codex",
                "workspace": "/work/agentelegraph"
            }),
        )
        .await;

    let duration_ms = reg["duration_ms"]
        .as_u64()
        .expect("register must return duration_ms when prompt-submit timestamp was recorded");
    assert!(
        (4_200..=15_000).contains(&duration_ms),
        "unexpected duration_ms: {duration_ms}"
    );
    let expected_humantime = agentelegraph::core::format_humantime_ms(duration_ms);
    let expected_rendered =
        format!("📡 ❯ 🤖·`agentelegraph` listening for inbound messages ({expected_humantime})");
    assert_eq!(reg["rendered"].as_str(), Some(expected_rendered.as_str()));

    // 2. Subsequent register without a new prompt-submit timestamp omits duration_ms (consume-once).
    let reg_again = client
        .call_tool(
            "register",
            json!({
                "session_id": "agentelegraph",
                "vendor": "codex",
                "workspace": "/work/agentelegraph"
            }),
        )
        .await;
    assert!(
        reg_again.get("duration_ms").is_none(),
        "duration_ms must be omitted when no timing record is present"
    );
    assert_eq!(
        reg_again["rendered"].as_str(),
        Some("📡 ❯ 🤖·`agentelegraph` listening for inbound messages")
    );

    // 3. Single-call `wait_for_message` auto-register also consumes the timing record.
    let mut auto_client = McpHttpClient::connect(&server.base_url, "claude").await;
    let claude_hook = json!({
        "session_id": "claude-e2e-2",
        "cwd": "/work/agentelegraph",
        "hook_event_name": "UserPromptSubmit",
        "prompt": "/agentelegraph register as \"claude-auto\""
    })
    .to_string();
    assert!(agentelegraph::hooks::claude::handle_prompt_submit_with_dir(
        &claude_hook,
        Some(&timing_dir),
        agentelegraph::util::now_unix_ms() - 1_500,
    ));
    let auto_wait = auto_client
        .call_tool(
            "wait_for_message",
            json!({
                "session_id": "claude-auto",
                "vendor": "claude-code",
                "workspace": "/work/agentelegraph",
                "timeout_seconds": 0
            }),
        )
        .await;
    assert_eq!(auto_wait["timed_out"], true);
    let remaining_json = std::fs::read_dir(&timing_dir)
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("json"))
        .count();
    assert_eq!(
        remaining_json, 0,
        "wait_for_message auto-register must consume the pending timing file"
    );

    server.stop().await;
}

#[tokio::test]
async fn e2e_expired_session_reclaim_rotates_secret_while_live_and_active_listeners_stay_protected()
{
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("reclaim-e2e.sqlite3");
    let server = TestServer::start(&db_path).await;

    let mut owner = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let mut challenger = McpHttpClient::connect(&server.base_url, "codex").await;
    let mut claude = McpHttpClient::connect(&server.base_url, "claude-code").await;

    // 1. Register a live session and verify duplicate registration without secret is rejected.
    let reg = owner
        .call_tool(
            "register",
            json!({
                "session_id": "shared-name",
                "vendor": "antigravity",
                "workspace": "/repo/old",
                "description": "original owner",
                "supports_claude_channel": false
            }),
        )
        .await;
    assert_eq!(reg["created"], true);
    let old_secret = reg["session_secret"].as_str().unwrap().to_owned();

    let live_dup = challenger
        .call_tool_raw(
            "register",
            json!({
                "session_id": "shared-name",
                "vendor": "codex",
                "workspace": "/repo/new",
                "supports_claude_channel": false
            }),
        )
        .await;
    assert_eq!(
        live_dup["isError"], true,
        "live session must reject duplicate registration without secret"
    );

    // Register a Claude channel subscriber and enqueue a pending message for shared-name.
    let claude_reg = claude
        .call_tool(
            "register",
            json!({
                "session_id": "claude-channel-peer",
                "vendor": "claude-code",
                "workspace": "/repo/claude",
                "supports_claude_channel": true
            }),
        )
        .await;
    assert_eq!(claude_reg["created"], true);

    claude
        .call_tool(
            "send_message",
            json!({
                "to_session": "shared-name",
                "body": "queued before expiry"
            }),
        )
        .await;

    // 2. Backdate claude-channel-peer past TTL in SQLite: active ChannelRegistry subscriber must still block reclaim.
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "UPDATE sessions SET last_seen_at_ms = 1000 WHERE session_id = 'claude-channel-peer'",
            [],
        )
        .unwrap();
    }
    let channel_protected = challenger
        .call_tool_raw(
            "register",
            json!({
                "session_id": "claude-channel-peer",
                "vendor": "codex",
                "workspace": "/repo/hijack",
                "supports_claude_channel": false
            }),
        )
        .await;
    assert_eq!(
        channel_protected["isError"], true,
        "session with active Claude channel subscriber must reject duplicate registration even if last_seen_at is old"
    );

    // 3. Backdate shared-name past TTL with no active waiter/subscriber: challenger cleanly reclaims it.
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "UPDATE sessions SET last_seen_at_ms = 1000 WHERE session_id = 'shared-name'",
            [],
        )
        .unwrap();
    }

    let reclaimed = challenger
        .call_tool(
            "register",
            json!({
                "session_id": "shared-name",
                "vendor": "codex",
                "workspace": "/repo/new",
                "description": "reclaimed owner",
                "supports_claude_channel": false,
                "mode": "on-demand"
            }),
        )
        .await;
    assert_eq!(reclaimed["created"], true);
    let new_secret = reclaimed["session_secret"].as_str().unwrap().to_owned();
    assert_ne!(new_secret, old_secret);
    assert_eq!(reclaimed["session"]["vendor"], "codex");
    assert_eq!(reclaimed["session"]["workspace"], "/repo/new");
    assert_eq!(reclaimed["session"]["description"], "reclaimed owner");
    assert_eq!(reclaimed["mode"], "on-demand");
    assert_eq!(reclaimed["unread_count"], 1);

    // 4. Old secret is rejected from a fresh unbound connection after reclaim.
    let mut stale_client = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let old_secret_rejected = stale_client
        .call_tool_raw(
            "register",
            json!({
                "session_id": "shared-name",
                "vendor": "antigravity",
                "workspace": "/repo/old",
                "session_secret": old_secret
            }),
        )
        .await;
    assert_eq!(
        old_secret_rejected["isError"], true,
        "dead session's old secret must be rejected after reclaim"
    );

    // 5. Historical pending message remains drainable by the reclaimed session.
    let inbox = challenger
        .call_tool("wait_for_message", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(inbox["messages"].as_array().unwrap().len(), 1);
    assert!(
        inbox["rendered"]
            .as_str()
            .unwrap()
            .contains("queued before expiry")
    );

    server.stop().await;
}

#[tokio::test]
async fn healthz_tracks_monotonic_mcp_tools_listed_count() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("broker.db");
    let server = TestServer::start(&db_path).await;
    let http = Client::new();

    let health_0: Value = http
        .get(format!("{}/healthz", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health_0["status"], "ok");
    assert_eq!(health_0["mcp_tools_listed_count"], 0);

    // Connecting (initialize + notifications/initialized) alone does not increment tools/list.
    let mut client_a = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let health_after_init: Value = http
        .get(format!("{}/healthz", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health_after_init["mcp_tools_listed_count"], 0);

    // Calling tools/list increments the counter monotonically across clients.
    let tools_a = client_a.list_tools().await;
    assert_eq!(tools_a["tools"].as_array().unwrap().len(), 5);

    let health_1: Value = http
        .get(format!("{}/healthz", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health_1["mcp_tools_listed_count"], 1);

    let mut client_b = McpHttpClient::connect(&server.base_url, "claude-code").await;
    let _ = client_b.list_tools().await;

    let health_2: Value = http
        .get(format!("{}/healthz", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health_2["mcp_tools_listed_count"], 2);

    server.stop().await;
}

#[tokio::test]
async fn e2e_rejects_nix_store_workspace_in_register_and_wait_for_message_auto_register() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("nix-store-workspace.sqlite3");
    let server = TestServer::start(&db_path).await;

    let mut client = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let nix_skill_path =
        "/nix/store/0rbrzkk8lk9cggzbv9vprqz2c5gxip4a-claude-skill-demo-0.1.0/share/claude-skills";

    // 1. `register` rejects `/nix/store` and `/nix/store/...` paths with an actionable error.
    for bad_workspace in ["/nix/store", nix_skill_path] {
        let reg_err = client
            .call_tool_raw(
                "register",
                json!({
                    "session_id": "bad-register",
                    "vendor": "antigravity",
                    "workspace": bad_workspace
                }),
            )
            .await;
        assert_eq!(reg_err["isError"], true);
        let err_text = reg_err["content"][0]["text"].as_str().unwrap();
        assert!(
            err_text.contains("repository checkout root directory")
                && err_text.contains("/nix/store")
                && err_text.contains(bad_workspace),
            "unexpected register error for {bad_workspace:?}: {err_text}"
        );
    }

    // 2. `wait_for_message` auto-register rejects `/nix/store/...` (including surrounding whitespace).
    let wait_err = client
        .call_tool_raw(
            "wait_for_message",
            json!({
                "session_id": "bad-auto-register",
                "vendor": "antigravity",
                "workspace": format!("  {nix_skill_path}  "),
                "timeout_seconds": 0
            }),
        )
        .await;
    assert_eq!(wait_err["isError"], true);
    let wait_err_text = wait_err["content"][0]["text"].as_str().unwrap();
    assert!(
        wait_err_text.contains("repository checkout root directory")
            && wait_err_text.contains("/nix/store")
            && wait_err_text.contains(nix_skill_path),
        "unexpected wait_for_message error: {wait_err_text}"
    );

    // 3. Neither rejected attempt registered a session.
    let listed = client.call_tool("list_sessions", json!({})).await;
    assert!(listed["sessions"].as_array().unwrap().is_empty());

    // 4. Passing a real checkout path containing `nix` elsewhere succeeds via auto-register.
    let ok = client
        .call_tool(
            "wait_for_message",
            json!({
                "session_id": "good-auto-register",
                "vendor": "antigravity",
                "workspace": "/repo/nix-skills",
                "timeout_seconds": 0
            }),
        )
        .await;
    assert_eq!(ok["timed_out"], true);

    let listed_after = client.call_tool("list_sessions", json!({})).await;
    let sessions = listed_after["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["session_id"], "good-auto-register");
    assert_eq!(sessions[0]["workspace"], "/repo/nix-skills");

    server.stop().await;
}

#[tokio::test]
async fn e2e_wait_for_message_auto_register_binds_connection_immediately_while_parked() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("autoregister-bind-while-parked.sqlite3");
    let server = TestServer::start(&db_path).await;

    // 1. Register a recipient peer on a separate MCP connection.
    let mut recipient = McpHttpClient::connect(&server.base_url, "codex").await;
    recipient
        .call_tool(
            "register",
            json!({
                "session_id": "recipient-peer",
                "vendor": "codex",
                "workspace": "/repo/recipient",
                "supports_claude_channel": false
            }),
        )
        .await;

    // 2. Open a fresh UNBOUND MCP connection and park `wait_for_message(timeout_seconds: -1)`
    //    with auto-register fields (`session_id`, `vendor`, `workspace`).
    let mut agy = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let wait_req_id = agy.next_request_id();
    let agy_wait = agy.clone();

    let parked_wait = tokio::spawn(async move {
        let resp = agy_wait
            .post_tool_call_stream(
                wait_req_id,
                "wait_for_message",
                json!({
                    "session_id": "agy-parked-auto",
                    "vendor": "antigravity",
                    "workspace": "/repo/agy-parked",
                    "timeout_seconds": -1
                }),
            )
            .await;
        let body = resp.text().await.unwrap();
        parse_mcp_envelope(&body).unwrap()
    });

    // Wait briefly until `agy-parked-auto` appears in `list_sessions` (proving auto-register
    // completed and the waiter is now parked).
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let listed = recipient.call_tool("list_sessions", json!({})).await;
        let found = listed["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["session_id"] == "agy-parked-auto");
        if found {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for agy-parked-auto to auto-register"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        !parked_wait.is_finished(),
        "wait_for_message(timeout_seconds: -1) must still be parked"
    );

    // 3. While `wait_for_message` is STILL parked, send a message on the SAME MCP connection
    //    without passing `from_session` or `session_secret`. This must succeed immediately
    //    (previously failed with `MCP connection is not bound to a session`).
    let sent = agy
        .call_tool(
            "send_message",
            json!({
                "to_session": "recipient-peer",
                "thread_id": "Bound while parked",
                "body": "Hello from a parked auto-registered connection."
            }),
        )
        .await;
    assert_eq!(sent["message"]["from_session"], "agy-parked-auto");
    assert_eq!(sent["message"]["to_session"], "recipient-peer");

    // 4. Recipient receives the message and replies, waking the parked `wait_for_message`.
    let drained = recipient
        .call_tool("wait_for_message", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(drained["messages"].as_array().unwrap().len(), 1);
    assert_eq!(drained["messages"][0]["from_session"], "agy-parked-auto");

    recipient
        .call_tool(
            "send_message",
            json!({
                "to_session": "agy-parked-auto",
                "body": "Ack!"
            }),
        )
        .await;

    let wait_envelope = tokio::time::timeout(Duration::from_secs(3), parked_wait)
        .await
        .expect("parked wait_for_message must wake on reply")
        .unwrap();
    let wait_text = wait_envelope["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    let wait_payload: Value = serde_json::from_str(wait_text).unwrap();
    assert_eq!(wait_payload["messages"].as_array().unwrap().len(), 1);
    assert_eq!(wait_payload["echo_rendered"], false);
    assert_eq!(wait_payload["messages"][0]["body"], "Ack!");
    assert!(
        wait_payload["session_secret"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "auto-register wait_for_message must still return session_secret"
    );

    server.stop().await;
}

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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_register_and_wait_or_send_on_same_mcp_session_are_race_free() {
    use agentelegraph::storage::BrokerStore;

    let tmp = tempdir().unwrap();
    let db_path = tmp.path().join("broker.db");
    let server = TestServer::start(&db_path).await;

    let mut sender = McpHttpClient::connect(&server.base_url, "codex").await;
    sender
        .call_tool(
            "register",
            json!({
                "session_id": "peer-sender",
                "vendor": "codex",
                "workspace": "/repo/agentelegraph",
                "supports_claude_channel": false
            }),
        )
        .await;

    // 1. Concurrent `register` + bare `wait_for_message` on the same `Mcp-Session-Id`.
    //    Hold a short SQLite write lock so `register` is guaranteed to be inside BindBarrier
    //    when the sibling bare `wait_for_message` arrives.
    let mut agy_bare = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let bare_mcp_id = agy_bare.session_id().to_owned();
    let bare_wait_req_id = agy_bare.next_request_id();
    let mut agy_bare_reg = agy_bare.clone();
    let agy_bare_wait = agy_bare.clone();

    let lock_conn = rusqlite::Connection::open(&db_path).unwrap();
    lock_conn.execute_batch("BEGIN IMMEDIATE;").unwrap();

    let bare_reg_task = tokio::spawn(async move {
        agy_bare_reg
            .call_tool(
                "register",
                json!({
                    "session_id": "agy-bare-parallel",
                    "vendor": "antigravity",
                    "workspace": "/repo/agentelegraph",
                    "mode": "listen"
                }),
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(40)).await;

    let bare_wait_task = tokio::spawn(async move {
        let resp = agy_bare_wait
            .post_tool_call_stream(
                bare_wait_req_id,
                "wait_for_message",
                json!({ "timeout_seconds": -1 }),
            )
            .await;
        let body = resp.text().await.unwrap();
        parse_mcp_envelope(&body).unwrap()
    });
    tokio::time::sleep(Duration::from_millis(40)).await;

    lock_conn.execute_batch("ROLLBACK;").unwrap();
    drop(lock_conn);

    let bare_reg_resp = tokio::time::timeout(Duration::from_secs(3), bare_reg_task)
        .await
        .expect("parallel register must complete")
        .unwrap();
    assert_eq!(bare_reg_resp["session"]["session_id"], "agy-bare-parallel");

    // Wait until bare `wait_for_message` is parked (`status == "listening"`).
    sender
        .wait_for_session_status("agy-bare-parallel", "listening", true)
        .await;
    assert!(
        !bare_wait_task.is_finished(),
        "bare parallel wait_for_message must park instead of failing with SessionNotBound"
    );

    // SQLite `mcp_sessions.bound_session_id` must already be durable while parked.
    let inspect_store = SqliteStore::open(&db_path, 5000).unwrap();
    let stored_bare = inspect_store
        .load_mcp_session(&bare_mcp_id)
        .unwrap()
        .expect("stored MCP session must exist");
    assert_eq!(
        stored_bare
            .bound_session_id
            .as_ref()
            .map(agentelegraph::core::SessionId::as_str),
        Some("agy-bare-parallel")
    );
    drop(inspect_store);

    sender
        .call_tool(
            "send_message",
            json!({
                "to_session": "agy-bare-parallel",
                "body": "waking bare parallel waiter"
            }),
        )
        .await;
    let bare_wait_env = tokio::time::timeout(Duration::from_secs(3), bare_wait_task)
        .await
        .expect("bare parallel waiter must wake on send")
        .unwrap();
    assert_ne!(
        bare_wait_env["result"]["isError"].as_bool(),
        Some(true),
        "bare parallel wait_for_message must succeed, got: {bare_wait_env}"
    );
    let bare_wait_text = bare_wait_env["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    let bare_wait_payload: Value = serde_json::from_str(bare_wait_text).unwrap();
    assert_eq!(bare_wait_payload["messages"].as_array().unwrap().len(), 1);
    assert_eq!(bare_wait_payload["echo_rendered"], false);
    assert_eq!(
        bare_wait_payload["messages"][0]["body"],
        "waking bare parallel waiter"
    );

    // 2. Concurrent `register` + duplicate-metadata `wait_for_message` on the same `Mcp-Session-Id`,
    //    plus conflicting-session rejection on the bound connection.
    let mut agy_dup = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let dup_wait_req_id = agy_dup.next_request_id();
    let mut agy_dup_reg = agy_dup.clone();
    let agy_dup_wait = agy_dup.clone();

    let lock_conn = rusqlite::Connection::open(&db_path).unwrap();
    lock_conn.execute_batch("BEGIN IMMEDIATE;").unwrap();

    let dup_reg_task = tokio::spawn(async move {
        agy_dup_reg
            .call_tool(
                "register",
                json!({
                    "session_id": "agy-dup-parallel",
                    "vendor": "antigravity",
                    "workspace": "/repo/agentelegraph",
                    "mode": "listen"
                }),
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(40)).await;

    let dup_wait_task = tokio::spawn(async move {
        let resp = agy_dup_wait
            .post_tool_call_stream(
                dup_wait_req_id,
                "wait_for_message",
                json!({
                    "session_id": "agy-dup-parallel",
                    "vendor": "antigravity",
                    "workspace": "/repo/agentelegraph",
                    "mode": "listen",
                    "timeout_seconds": -1
                }),
            )
            .await;
        let body = resp.text().await.unwrap();
        parse_mcp_envelope(&body).unwrap()
    });
    tokio::time::sleep(Duration::from_millis(40)).await;

    lock_conn.execute_batch("ROLLBACK;").unwrap();
    drop(lock_conn);

    let dup_reg_resp = tokio::time::timeout(Duration::from_secs(3), dup_reg_task)
        .await
        .expect("duplicate-metadata register must complete")
        .unwrap();
    assert_eq!(dup_reg_resp["session"]["session_id"], "agy-dup-parallel");

    sender
        .wait_for_session_status("agy-dup-parallel", "listening", true)
        .await;
    assert!(
        !dup_wait_task.is_finished(),
        "duplicate-metadata wait_for_message must park without SessionAlreadyActive"
    );

    // Conflicting session_id on the bound connection must still fail with unauthorized error.
    let conflict_raw = agy_dup
        .call_tool_raw(
            "wait_for_message",
            json!({
                "session_id": "conflicting-session",
                "vendor": "antigravity",
                "workspace": "/repo/agentelegraph",
                "timeout_seconds": 0
            }),
        )
        .await;
    assert_eq!(conflict_raw["isError"], true);
    let conflict_text = conflict_raw["content"][0]["text"].as_str().unwrap();
    assert!(
        conflict_text.contains("unauthorized access to session \"conflicting-session\""),
        "expected unauthorized session error, got: {conflict_text}"
    );

    sender
        .call_tool(
            "send_message",
            json!({
                "to_session": "agy-dup-parallel",
                "body": "waking duplicate-metadata waiter"
            }),
        )
        .await;
    let dup_wait_env = tokio::time::timeout(Duration::from_secs(3), dup_wait_task)
        .await
        .expect("duplicate-metadata waiter must wake on send")
        .unwrap();
    assert_ne!(dup_wait_env["result"]["isError"].as_bool(), Some(true));

    // 3. Concurrent `register` + bare `send_message` on the same `Mcp-Session-Id`.
    let mut agy_send = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let mut agy_send_reg = agy_send.clone();
    let _ = agy_send.next_request_id();

    let lock_conn = rusqlite::Connection::open(&db_path).unwrap();
    lock_conn.execute_batch("BEGIN IMMEDIATE;").unwrap();

    let send_reg_task = tokio::spawn(async move {
        agy_send_reg
            .call_tool(
                "register",
                json!({
                    "session_id": "agy-send-parallel",
                    "vendor": "antigravity",
                    "workspace": "/repo/agentelegraph",
                    "mode": "send-only"
                }),
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(40)).await;

    let send_msg_task = tokio::spawn(async move {
        agy_send
            .call_tool(
                "send_message",
                json!({
                    "to_session": "peer-sender",
                    "body": "parallel send after register barrier"
                }),
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(40)).await;

    lock_conn.execute_batch("ROLLBACK;").unwrap();
    drop(lock_conn);

    let (send_reg_res, send_msg_res) = tokio::time::timeout(Duration::from_secs(3), async move {
        tokio::join!(send_reg_task, send_msg_task)
    })
    .await
    .expect("parallel register + send_message must complete");
    let send_reg_resp = send_reg_res.unwrap();
    let send_msg_resp = send_msg_res.unwrap();
    assert_eq!(send_reg_resp["session"]["session_id"], "agy-send-parallel");
    assert_eq!(
        send_msg_resp["message"]["from_session"],
        "agy-send-parallel"
    );

    // 4. Unbound auto-registering `wait_for_message` persists SQLite `bound_session_id` before parking.
    let mut agy_auto = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let auto_mcp_id = agy_auto.session_id().to_owned();
    let auto_wait_req_id = agy_auto.next_request_id();
    let agy_auto_wait = agy_auto.clone();

    let auto_wait_task = tokio::spawn(async move {
        let resp = agy_auto_wait
            .post_tool_call_stream(
                auto_wait_req_id,
                "wait_for_message",
                json!({
                    "session_id": "agy-auto-durable",
                    "vendor": "antigravity",
                    "workspace": "/repo/agentelegraph",
                    "mode": "listen",
                    "timeout_seconds": -1
                }),
            )
            .await;
        let body = resp.text().await.unwrap();
        parse_mcp_envelope(&body).unwrap()
    });

    sender
        .wait_for_session_status("agy-auto-durable", "listening", true)
        .await;

    let inspect_store = SqliteStore::open(&db_path, 5000).unwrap();
    let stored_auto = inspect_store
        .load_mcp_session(&auto_mcp_id)
        .unwrap()
        .expect("stored auto-registered MCP session must exist");
    assert_eq!(
        stored_auto
            .bound_session_id
            .as_ref()
            .map(agentelegraph::core::SessionId::as_str),
        Some("agy-auto-durable"),
        "auto-registering wait_for_message must persist bound_session_id before parking"
    );
    drop(inspect_store);

    sender
        .call_tool(
            "send_message",
            json!({
                "to_session": "agy-auto-durable",
                "body": "waking durable auto waiter"
            }),
        )
        .await;
    let auto_wait_env = tokio::time::timeout(Duration::from_secs(3), auto_wait_task)
        .await
        .expect("auto-registered waiter must wake on send")
        .unwrap();
    assert_ne!(auto_wait_env["result"]["isError"].as_bool(), Some(true));

    server.stop().await;
}

#[tokio::test]
async fn e2e_zero_echo_programmatic_display_contract_across_harnesses_and_policies() {
    // 1. Default `auto` policy: Antigravity, Claude Code, and OpenCode omit `rendered`
    //    with `echo_rendered: false`, while Codex keeps `echo_rendered: true` + `rendered`.
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("zero-echo-auto.sqlite3");
    let server = TestServer::start(&db_path).await;

    let mut agy = McpHttpClient::connect(&server.base_url, "agy-ze").await;
    let mut claude = McpHttpClient::connect(&server.base_url, "claude-ze").await;
    let mut opencode = McpHttpClient::connect(&server.base_url, "opencode-ze").await;
    let mut codex = McpHttpClient::connect(&server.base_url, "codex-ze").await;

    for (client, sid, vendor, expected_echo) in [
        (&mut agy, "agy-ze", "antigravity", false),
        (&mut claude, "claude-ze", "claude-code", false),
        (&mut opencode, "opencode-ze", "opencode", false),
        (&mut codex, "codex-ze", "codex", true),
    ] {
        let reg = client
            .call_tool(
                "register",
                json!({
                    "session_id": sid,
                    "vendor": vendor,
                    "workspace": "/repo/ze",
                    "mode": "on-demand"
                }),
            )
            .await;
        assert_eq!(reg["echo_rendered"], expected_echo, "vendor={vendor}");
        assert_eq!(
            reg.get("rendered").is_some(),
            expected_echo,
            "vendor={vendor} reg={reg}"
        );

        let listed = client.call_tool("list_sessions", json!({})).await;
        assert_eq!(listed["echo_rendered"], expected_echo, "vendor={vendor}");
        assert_eq!(
            listed.get("rendered").is_some(),
            expected_echo,
            "vendor={vendor} listed={listed}"
        );
    }

    // Antigravity send + revoke omit `rendered`.
    let agy_send = agy
        .call_tool(
            "send_message",
            json!({ "to_session": "codex-ze", "body": "from agy" }),
        )
        .await;
    assert_eq!(agy_send["echo_rendered"], false);
    assert!(agy_send.get("rendered").is_none());
    let agy_msg_id = agy_send["message"]["id"].as_i64().unwrap();
    let agy_revoke = agy
        .call_tool("revoke_message", json!({ "message_id": agy_msg_id }))
        .await;
    assert_eq!(agy_revoke["echo_rendered"], false);
    assert!(agy_revoke.get("rendered").is_none());

    // Codex send + revoke include `rendered` (`SkillEcho` fallback).
    let codex_send = codex
        .call_tool(
            "send_message",
            json!({ "to_session": "agy-ze", "body": "from codex" }),
        )
        .await;
    assert_eq!(codex_send["echo_rendered"], true);
    assert!(codex_send["rendered"].as_str().is_some());
    let codex_msg_id = codex_send["message"]["id"].as_i64().unwrap();
    let codex_revoke = codex
        .call_tool("revoke_message", json!({ "message_id": codex_msg_id }))
        .await;
    assert_eq!(codex_revoke["echo_rendered"], true);
    assert!(codex_revoke["rendered"].as_str().is_some());

    server.stop().await;

    // 2. Explicit `display.programmatic_render: never` restores `echo_rendered: true` for Antigravity.
    let never_cfg_path = dir.path().join("never.yaml");
    std::fs::write(&never_cfg_path, "display:\n  programmatic_render: never\n").unwrap();
    let never_config = load_config(
        Some((
            never_cfg_path.as_path(),
            "display:\n  programmatic_render: never\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides {
            db_path: Some(dir.path().join("never.sqlite3").display().to_string()),
            ..FlagOverrides::default()
        },
    )
    .unwrap()
    .config;
    let never_db_path = dir.path().join("never.sqlite3");
    let never_store =
        SqliteStore::open(&never_db_path, never_config.storage.busy_timeout_ms).unwrap();
    let never_broker = BrokerService::with_display_format(
        Box::new(never_store),
        never_config.sessions.clone(),
        never_config.display.clone(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let app = agentelegraph::server::build_router(never_broker, &never_config);
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await;
    });

    let mut agy_never = McpHttpClient::connect(&format!("http://{addr}"), "agy-never").await;
    let reg_never = agy_never
        .call_tool(
            "register",
            json!({
                "session_id": "agy-never",
                "vendor": "antigravity",
                "workspace": "/repo/ze"
            }),
        )
        .await;
    assert_eq!(reg_never["echo_rendered"], true);
    assert!(reg_never["rendered"].as_str().is_some());

    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
}

#[tokio::test]
async fn bound_mcp_connection_rebinds_on_secret_verified_wait_for_message_rename() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("rebind.sqlite3");
    let server = TestServer::start(&db_path).await;

    let mut alpha = McpHttpClient::connect(&server.base_url, "antigravity").await;
    alpha
        .call_tool(
            "register",
            json!({
                "session_id": "peer-alpha",
                "vendor": "antigravity",
                "workspace": "/repo/alpha",
                "mode": "listen"
            }),
        )
        .await;

    // Beta initially binds to `work-beta`.
    let mut beta = McpHttpClient::connect(&server.base_url, "antigravity").await;
    beta.call_tool(
        "register",
        json!({
            "session_id": "work-beta",
            "vendor": "antigravity",
            "workspace": "/repo/beta",
            "mode": "listen"
        }),
    )
    .await;

    // Hook pre-registers the renamed session `opt-beta` over loopback HTTP.
    let http = reqwest::Client::new();
    let pre_reg: Value = http
        .post(format!("{}/sessions/register", server.base_url))
        .json(&json!({
            "session_id": "opt-beta",
            "vendor": "antigravity",
            "workspace": "/repo/beta",
            "mode": "listen"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let opt_beta_secret = pre_reg["session_secret"].as_str().unwrap().to_owned();

    // Beta skips `register` and switches via `wait_for_message` with `opt-beta`'s valid secret.
    let switched_wait = beta
        .call_tool(
            "wait_for_message",
            json!({
                "session_id": "opt-beta",
                "session_secret": opt_beta_secret,
                "vendor": "antigravity",
                "workspace": "/repo/beta",
                "mode": "listen",
                "timeout_seconds": 0
            }),
        )
        .await;
    assert_eq!(switched_wait["timed_out"], true);

    // Subsequent `send_message` without `from_session` MUST default to `opt-beta` (not `work-beta`).
    let default_from = beta
        .call_tool(
            "send_message",
            json!({
                "to_session": "peer-alpha",
                "body": "reply after rename"
            }),
        )
        .await;
    assert_eq!(default_from["message"]["from_session"], "opt-beta");

    // Explicit `from_session: "opt-beta"` without `session_secret` also succeeds on the rebound connection.
    let explicit_from = beta
        .call_tool(
            "send_message",
            json!({
                "from_session": "opt-beta",
                "to_session": "peer-alpha",
                "body": "explicit reply after rename"
            }),
        )
        .await;
    assert_eq!(explicit_from["message"]["from_session"], "opt-beta");

    // Calling `send_message` as the old `work-beta` without `work-beta`'s secret is rejected.
    let old_from_raw = beta
        .call_tool_raw(
            "send_message",
            json!({
                "from_session": "work-beta",
                "to_session": "peer-alpha",
                "body": "stale sender"
            }),
        )
        .await;
    assert_eq!(old_from_raw["isError"], true);

    server.stop().await;
}

#[tokio::test]
async fn legacy_antigravity_broker_returns_echo_rendered_true_under_auto_policy() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("legacy-agy.sqlite3");
    let config = load_config(
        None,
        &BTreeMap::new(),
        &FlagOverrides {
            db_path: Some(db_path.display().to_string()),
            ..FlagOverrides::default()
        },
    )
    .unwrap()
    .config;
    let store = SqliteStore::open(&db_path, config.storage.busy_timeout_ms).unwrap();
    let broker = BrokerService::with_display_format(
        Box::new(store),
        config.sessions.clone(),
        config.display.clone(),
    )
    .with_antigravity_user_markdown_safe(false);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let app = agentelegraph::server::build_router(broker, &config);
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await;
    });

    let base_url = format!("http://{addr}");
    let mut alpha = McpHttpClient::connect(&base_url, "antigravity").await;
    let reg_alpha = alpha
        .call_tool(
            "register",
            json!({
                "session_id": "legacy-alpha",
                "vendor": "antigravity",
                "workspace": "/repo/legacy"
            }),
        )
        .await;
    assert_eq!(reg_alpha["echo_rendered"], true);
    assert_eq!(reg_alpha["echo_inbound_rendered"], true);
    assert!(reg_alpha["rendered"].as_str().is_some());

    let mut beta = McpHttpClient::connect(&base_url, "antigravity").await;
    beta.call_tool(
        "register",
        json!({
            "session_id": "legacy-beta",
            "vendor": "antigravity",
            "workspace": "/repo/legacy"
        }),
    )
    .await;

    let sent = alpha
        .call_tool(
            "send_message",
            json!({
                "to_session": "legacy-beta",
                "thread_id": "Check",
                "body": "hello legacy agy"
            }),
        )
        .await;
    assert_eq!(sent["echo_rendered"], true);
    assert!(sent["rendered"].as_str().unwrap().contains("legacy-beta"));

    let waited = beta
        .call_tool("wait_for_message", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(waited["echo_rendered"], true);
    assert!(
        waited["rendered"]
            .as_str()
            .unwrap()
            .contains("hello legacy agy")
    );

    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
}
