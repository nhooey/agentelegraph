#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::net::SocketAddr;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::Command as TokioCommand;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use agentelegraph::client::BrokerClient;
use agentelegraph::client::mcp::{McpHttpClient, unwrap_tool_call_result};
use agentelegraph::config::load_shipped_defaults;
use agentelegraph::core::Harness;
use agentelegraph::hooks::antigravity::drain_display_cards;
use agentelegraph::hooks::state_store::{CredentialUpdate, harness_state_dir, save_credential};
use agentelegraph::proxy::state::{MAX_RECONNECT_ATTEMPTS, ProxyRetryPolicy};
use agentelegraph::proxy::{
    ProxyEndpoint, ProxyRuntimeConfig, run_proxy_io, run_proxy_io_with_config,
};

use crate::common::{RestartableBroker, broker_bin_path as bin_path};

async fn write_ndjson<W: AsyncWriteExt + Unpin>(writer: &mut W, value: &Value) {
    let mut line = serde_json::to_string(value).unwrap();
    line.push('\n');
    writer.write_all(line.as_bytes()).await.unwrap();
    writer.flush().await.unwrap();
}

async fn read_ndjson<R: AsyncBufReadExt + Unpin>(reader: &mut R, timeout: Duration) -> Value {
    let mut line = String::new();
    let n = tokio::time::timeout(timeout, reader.read_line(&mut line))
        .await
        .expect("timed out reading NDJSON line from proxy")
        .unwrap();
    assert!(n > 0, "unexpected EOF reading NDJSON line from proxy");
    serde_json::from_str(line.trim()).unwrap()
}

fn fast_retry_policy(reconnect_timeout_secs: u64) -> ProxyRetryPolicy {
    ProxyRetryPolicy {
        reconnect_timeout: Duration::from_secs(reconnect_timeout_secs),
        initial_backoff: Duration::from_millis(50),
        max_backoff: Duration::from_millis(200),
    }
}

#[tokio::test]
async fn proxy_absorbs_broker_restart_and_delivers_message_with_zero_restart_envelopes() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("broker.sqlite3");

    let broker1 = RestartableBroker::start_on("127.0.0.1:0".parse().unwrap(), &db_path).await;
    let addr = broker1.addr;

    let (mut client_to_proxy, proxy_stdin) = tokio::io::duplex(16 * 1024);
    let (proxy_stdout, proxy_to_client) = tokio::io::duplex(16 * 1024);
    let mut client_reader = BufReader::new(proxy_to_client);

    let proxy_task = tokio::spawn(run_proxy_io(
        proxy_stdin,
        proxy_stdout,
        ProxyEndpoint::from_socket_addr(addr, "/mcp"),
        fast_retry_policy(10),
        CancellationToken::new(),
    ));

    // 1. Initialize + register.
    write_ndjson(
        &mut client_to_proxy,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "test-harness", "version": "1.0" }
            }
        }),
    )
    .await;
    let init_resp = read_ndjson(&mut client_reader, Duration::from_secs(3)).await;
    assert_eq!(init_resp["id"], 1);
    assert_eq!(init_resp["result"]["serverInfo"]["name"], "agentelegraph");

    write_ndjson(
        &mut client_to_proxy,
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    )
    .await;

    write_ndjson(
        &mut client_to_proxy,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "register",
                "arguments": {
                    "session_id": "agy-proxy-wait",
                    "vendor": "antigravity",
                    "workspace": "/repo",
                    "mode": "listen"
                }
            }
        }),
    )
    .await;
    let reg_resp = read_ndjson(&mut client_reader, Duration::from_secs(3)).await;
    assert_eq!(reg_resp["id"], 2);
    let reg_payload = unwrap_tool_call_result(&reg_resp["result"]).unwrap();
    assert_eq!(reg_payload["session"]["session_id"], "agy-proxy-wait");

    // 2. Park wait_for_message indefinitely through the proxy.
    write_ndjson(
        &mut client_to_proxy,
        &json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "wait",
                "arguments": {
                    "timeout_seconds": -1
                }
            }
        }),
    )
    .await;

    // Wait until the broker actually has the waiter parked.
    let wait_parked = tokio::time::timeout(Duration::from_secs(3), async {
        while broker1.broker.active_waiter_count() == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(wait_parked.is_ok(), "wait_for_message did not park in time");

    // 3. Gracefully stop broker1 (drains with broker_restarting: true).
    broker1.stop().await;

    // Verify no restart envelope leaked downstream while broker is down.
    let mut leaked_line = String::new();
    let leaked = tokio::time::timeout(
        Duration::from_millis(250),
        client_reader.read_line(&mut leaked_line),
    )
    .await;
    assert!(
        leaked.is_err(),
        "proxy must not leak broker_restarting downstream, got: {leaked_line:?}"
    );

    // 4. Restart broker2 on the exact same port & SQLite DB.
    let broker2 = RestartableBroker::start_on(addr, &db_path).await;

    // Wait until the proxy has transparently re-parked wait_for_message on broker2.
    let wait_reparked = tokio::time::timeout(Duration::from_secs(5), async {
        while broker2.broker.active_waiter_count() == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(
        wait_reparked.is_ok(),
        "proxy did not re-park wait_for_message on restarted broker"
    );

    // 5. Send a peer message to agy-proxy-wait and verify seamless delivery on id=10.
    let (mut peer, _) = McpHttpClient::connect(format!("http://{addr}/mcp"), "peer-sender")
        .await
        .unwrap();
    peer.call_tool(
        "register",
        json!({
            "session_id": "peer-sender",
            "vendor": "codex",
            "workspace": "/repo",
            "mode": "send-only"
        }),
    )
    .await
    .unwrap();
    peer.call_tool(
        "send",
        json!({
            "to_session": "agy-proxy-wait",
            "body": "survived restart!"
        }),
    )
    .await
    .unwrap();

    let wait_resp = read_ndjson(&mut client_reader, Duration::from_secs(5)).await;
    assert_eq!(wait_resp["id"], 10);
    let wait_payload = unwrap_tool_call_result(&wait_resp["result"]).unwrap();
    assert_eq!(wait_payload["messages"].as_array().unwrap().len(), 1);
    assert_eq!(wait_payload["messages"][0]["from_session"], "peer-sender");
    assert!(
        !wait_payload
            .get("broker_restarting")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    );
    assert!(
        wait_payload["rendered"]
            .as_str()
            .unwrap_or("")
            .contains("survived restart!")
            || wait_payload["messages"][0]["body"]
                .as_str()
                .unwrap_or("")
                .contains("survived restart!")
    );

    // Clean shutdown on stdin EOF.
    drop(client_to_proxy);
    proxy_task.await.unwrap().unwrap();
    broker2.stop().await;
}

#[tokio::test]
async fn proxy_relays_claude_channel_sse_notifications_across_broker_restart() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("broker.sqlite3");

    let broker1 = RestartableBroker::start_on("127.0.0.1:0".parse().unwrap(), &db_path).await;
    let addr = broker1.addr;

    let (mut client_to_proxy, proxy_stdin) = tokio::io::duplex(16 * 1024);
    let (proxy_stdout, proxy_to_client) = tokio::io::duplex(16 * 1024);
    let mut client_reader = BufReader::new(proxy_to_client);

    let proxy_task = tokio::spawn(run_proxy_io(
        proxy_stdin,
        proxy_stdout,
        ProxyEndpoint::from_socket_addr(addr, "/mcp"),
        fast_retry_policy(10),
        CancellationToken::new(),
    ));

    // Advertise experimental claude/channel capability.
    write_ndjson(
        &mut client_to_proxy,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {
                    "experimental": {
                        "claude/channel": {}
                    }
                },
                "clientInfo": { "name": "claude-code", "version": "1.0" }
            }
        }),
    )
    .await;
    let _ = read_ndjson(&mut client_reader, Duration::from_secs(3)).await;

    write_ndjson(
        &mut client_to_proxy,
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    )
    .await;

    write_ndjson(
        &mut client_to_proxy,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "register",
                "arguments": {
                    "session_id": "claude-proxy-sse",
                    "vendor": "claude-code",
                    "workspace": "/repo",
                    "mode": "listen",
                    "supports_claude_channel": true
                }
            }
        }),
    )
    .await;
    let reg_resp = read_ndjson(&mut client_reader, Duration::from_secs(3)).await;
    assert_eq!(reg_resp["id"], 2);

    // Wait for initial SSE subscription.
    let client = BrokerClient::from_socket_addr(addr, Duration::from_secs(2)).unwrap();
    let sub1 = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(h) = client.healthz().await
                && h.body.channel_subscribers == Some(1)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;
    assert!(sub1.is_ok(), "initial Claude channel subscriber not active");

    // Restart broker on same port.
    broker1.stop().await;
    let broker2 = RestartableBroker::start_on(addr, &db_path).await;

    // Proxy must transparently re-open GET /mcp and re-register claude-proxy-sse.
    let sub2 = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(h) = client.healthz().await
                && h.body.channel_subscribers == Some(1)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;
    assert!(
        sub2.is_ok(),
        "proxy did not re-establish Claude channel subscriber after broker restart"
    );

    let (mut peer, _) = McpHttpClient::connect(format!("http://{addr}/mcp"), "peer-sender")
        .await
        .unwrap();
    peer.call_tool(
        "register",
        json!({
            "session_id": "peer-sender",
            "vendor": "codex",
            "workspace": "/repo",
            "mode": "send-only"
        }),
    )
    .await
    .unwrap();
    let send_res = peer
        .call_tool(
            "send",
            json!({
                "to_session": "claude-proxy-sse",
                "body": "pushed after restart"
            }),
        )
        .await
        .unwrap();
    assert_eq!(send_res["pushed_via_claude_channel"], true);

    let notif = read_ndjson(&mut client_reader, Duration::from_secs(5)).await;
    assert_eq!(notif["method"], "notifications/claude/channel");
    assert!(
        notif["params"]["content"]
            .as_str()
            .unwrap()
            .contains("pushed after restart")
    );

    drop(client_to_proxy);
    proxy_task.await.unwrap().unwrap();
    broker2.stop().await;
}

#[tokio::test]
async fn proxy_subprocess_cancels_waiters_and_marks_clean_exit_on_stdin_eof() {
    let broker = RestartableBroker::start_in_memory().await;
    let addr = broker.addr;

    let mut child = TokioCommand::new(bin_path())
        .args([
            "mcp-proxy",
            "--host",
            &addr.ip().to_string(),
            "--port",
            &addr.port().to_string(),
            "--reconnect-timeout-seconds",
            "5",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut child_stdin = child.stdin.take().unwrap();
    let mut child_stdout = BufReader::new(child.stdout.take().unwrap());

    write_ndjson(
        &mut child_stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "subprocess-test", "version": "1.0" }
            }
        }),
    )
    .await;
    let init_resp = read_ndjson(&mut child_stdout, Duration::from_secs(3)).await;
    assert_eq!(init_resp["id"], 1);

    write_ndjson(
        &mut child_stdin,
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    )
    .await;

    write_ndjson(
        &mut child_stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "register",
                "arguments": {
                    "session_id": "agy-eof-test",
                    "vendor": "antigravity",
                    "workspace": "/repo",
                    "mode": "listen"
                }
            }
        }),
    )
    .await;
    let reg_resp = read_ndjson(&mut child_stdout, Duration::from_secs(3)).await;
    assert_eq!(reg_resp["id"], 2);

    // Park wait_for_message.
    write_ndjson(
        &mut child_stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "wait",
                "arguments": { "timeout_seconds": -1 }
            }
        }),
    )
    .await;

    let parked = tokio::time::timeout(Duration::from_secs(3), async {
        while broker.broker.active_waiter_count() == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(parked.is_ok(), "waiter did not park in time");

    // Close stdin -> EOF.
    drop(child_stdin);

    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("mcp-proxy did not exit promptly on stdin EOF")
        .unwrap();
    assert!(
        status.success(),
        "expected exit code 0 on stdin EOF, got {status:?}"
    );

    // Parked waiter must be cancelled.
    let cleared = tokio::time::timeout(Duration::from_secs(3), async {
        while broker.broker.active_waiter_count() > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(
        cleared.is_ok(),
        "waiter remained active after mcp-proxy stdin EOF"
    );

    // Session must be immediately reclaimable without session_secret (proving clean_exit: true).
    let (mut reclaimer, _) = McpHttpClient::connect(format!("http://{addr}/mcp"), "reclaimer")
        .await
        .unwrap();
    let reclaimed = reclaimer
        .call_tool(
            "register",
            json!({
                "session_id": "agy-eof-test",
                "vendor": "antigravity",
                "workspace": "/repo",
                "mode": "listen"
            }),
        )
        .await
        .unwrap();
    assert_eq!(reclaimed["session"]["session_id"], "agy-eof-test");

    broker.stop().await;
}

#[tokio::test]
async fn proxy_returns_error_when_broker_stays_unreachable_past_reconnect_timeout() {
    let broker = RestartableBroker::start_in_memory().await;
    let addr = broker.addr;

    let (mut client_to_proxy, proxy_stdin) = tokio::io::duplex(16 * 1024);
    let (proxy_stdout, proxy_to_client) = tokio::io::duplex(16 * 1024);
    let mut client_reader = BufReader::new(proxy_to_client);

    let proxy_task = tokio::spawn(run_proxy_io(
        proxy_stdin,
        proxy_stdout,
        ProxyEndpoint::from_socket_addr(addr, "/mcp"),
        fast_retry_policy(1),
        CancellationToken::new(),
    ));

    write_ndjson(
        &mut client_to_proxy,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "timeout-test", "version": "1.0" }
            }
        }),
    )
    .await;
    let _ = read_ndjson(&mut client_reader, Duration::from_secs(3)).await;

    write_ndjson(
        &mut client_to_proxy,
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    )
    .await;

    write_ndjson(
        &mut client_to_proxy,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "register",
                "arguments": {
                    "session_id": "agy-timeout-test",
                    "vendor": "antigravity",
                    "workspace": "/repo",
                    "mode": "listen"
                }
            }
        }),
    )
    .await;
    let _ = read_ndjson(&mut client_reader, Duration::from_secs(3)).await;

    write_ndjson(
        &mut client_to_proxy,
        &json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "tools/call",
            "params": {
                "name": "wait",
                "arguments": { "timeout_seconds": -1 }
            }
        }),
    )
    .await;

    let parked = tokio::time::timeout(Duration::from_secs(3), async {
        while broker.broker.active_waiter_count() == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(parked.is_ok());

    // Stop broker permanently and verify structured JSON-RPC error after reconnect timeout.
    broker.stop().await;

    let err_resp = read_ndjson(&mut client_reader, Duration::from_secs(4)).await;
    assert_eq!(err_resp["id"], 99);
    assert!(
        err_resp["error"]["message"]
            .as_str()
            .unwrap()
            .contains("did not recover"),
        "expected reconnect timeout error, got {err_resp}"
    );

    drop(client_to_proxy);
    proxy_task.await.unwrap().unwrap();
}

#[tokio::test]
async fn proxy_never_retries_send_message_after_mid_flight_disconnect() {
    use axum::Router;
    use axum::body::Bytes;
    use axum::http::{HeaderValue, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::{get, post};

    let send_calls = Arc::new(AtomicUsize::new(0));
    let send_calls_handler = Arc::clone(&send_calls);

    let app = Router::new()
        .route(
            "/healthz",
            get(|| async { (StatusCode::OK, axum::Json(json!({ "status": "ok" }))) }),
        )
        .route(
            "/mcp",
            post(move |body: Bytes| {
                let send_calls = Arc::clone(&send_calls_handler);
                async move {
                    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    let method = parsed.get("method").and_then(Value::as_str).unwrap_or("");
                    let id = parsed.get("id").cloned().unwrap_or(Value::Null);
                    if method == "initialize" {
                        let mut resp = (
                            StatusCode::OK,
                            axum::Json(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "protocolVersion": "2025-03-26",
                                    "capabilities": {},
                                    "serverInfo": { "name": "mock", "version": "1.0" }
                                }
                            })),
                        )
                            .into_response();
                        resp.headers_mut()
                            .insert("mcp-session-id", HeaderValue::from_static("mock-sid-1"));
                        return resp;
                    }
                    if method == "tools/call" && parsed["params"]["name"].as_str() == Some("send") {
                        send_calls.fetch_add(1, Ordering::SeqCst);
                        // Simulate mid-flight SSE disconnect (EOF before JSON-RPC response).
                        return (
                            StatusCode::OK,
                            [("content-type", "text/event-stream")],
                            ": keep-alive\n\n",
                        )
                            .into_response();
                    }
                    (StatusCode::ACCEPTED, "").into_response()
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let (mut client_to_proxy, proxy_stdin) = tokio::io::duplex(16 * 1024);
    let (proxy_stdout, proxy_to_client) = tokio::io::duplex(16 * 1024);
    let mut client_reader = BufReader::new(proxy_to_client);

    let proxy_task = tokio::spawn(run_proxy_io(
        proxy_stdin,
        proxy_stdout,
        ProxyEndpoint::from_socket_addr(addr, "/mcp"),
        fast_retry_policy(5),
        CancellationToken::new(),
    ));

    write_ndjson(
        &mut client_to_proxy,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "mock-client", "version": "1.0" }
            }
        }),
    )
    .await;
    let _ = read_ndjson(&mut client_reader, Duration::from_secs(3)).await;

    write_ndjson(
        &mut client_to_proxy,
        &json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "send",
                "arguments": {
                    "to_session": "peer",
                    "body": "do not duplicate"
                }
            }
        }),
    )
    .await;

    let err_resp = read_ndjson(&mut client_reader, Duration::from_secs(3)).await;
    assert_eq!(err_resp["id"], 7);
    assert!(
        err_resp.get("error").is_some(),
        "expected JSON-RPC error on mid-flight send_message disconnect, got {err_resp}"
    );
    assert_eq!(
        send_calls.load(Ordering::SeqCst),
        1,
        "send_message must NEVER be retried after mid-flight transmission"
    );

    drop(client_to_proxy);
    proxy_task.await.unwrap().unwrap();
    server.abort();
}

#[tokio::test]
async fn proxy_forwards_downstream_cancellation_to_upstream_wait_for_message() {
    let broker = RestartableBroker::start_in_memory().await;
    let addr = broker.addr;

    let (mut client_to_proxy, proxy_stdin) = tokio::io::duplex(16 * 1024);
    let (proxy_stdout, proxy_to_client) = tokio::io::duplex(16 * 1024);
    let mut client_reader = BufReader::new(proxy_to_client);

    let proxy_task = tokio::spawn(run_proxy_io(
        proxy_stdin,
        proxy_stdout,
        ProxyEndpoint::from_socket_addr(addr, "/mcp"),
        fast_retry_policy(5),
        CancellationToken::new(),
    ));

    write_ndjson(
        &mut client_to_proxy,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "cancel-test", "version": "1.0" }
            }
        }),
    )
    .await;
    let _ = read_ndjson(&mut client_reader, Duration::from_secs(3)).await;

    write_ndjson(
        &mut client_to_proxy,
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    )
    .await;

    write_ndjson(
        &mut client_to_proxy,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "register",
                "arguments": {
                    "session_id": "agy-cancel-test",
                    "vendor": "antigravity",
                    "workspace": "/repo",
                    "mode": "listen"
                }
            }
        }),
    )
    .await;
    let _ = read_ndjson(&mut client_reader, Duration::from_secs(3)).await;

    write_ndjson(
        &mut client_to_proxy,
        &json!({
            "jsonrpc": "2.0",
            "id": 42,
            "method": "tools/call",
            "params": {
                "name": "wait",
                "arguments": { "timeout_seconds": -1 }
            }
        }),
    )
    .await;

    let parked = tokio::time::timeout(Duration::from_secs(3), async {
        while broker.broker.active_waiter_count() == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(parked.is_ok());

    write_ndjson(
        &mut client_to_proxy,
        &json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": {
                "requestId": 42,
                "reason": "user cancelled"
            }
        }),
    )
    .await;

    let cleared = tokio::time::timeout(Duration::from_secs(3), async {
        while broker.broker.active_waiter_count() > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(
        cleared.is_ok(),
        "upstream waiter was not cancelled promptly after notifications/cancelled"
    );

    drop(client_to_proxy);
    proxy_task.await.unwrap().unwrap();
    broker.stop().await;
}

#[tokio::test]
async fn proxy_retries_keyed_send_message_after_mid_flight_disconnect_to_single_row() {
    use axum::Router;
    use axum::body::Bytes;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::{get, post};

    let dir = tempdir().unwrap();
    let db_path = dir.path().join("broker.sqlite3");
    let broker = RestartableBroker::start_on("127.0.0.1:0".parse().unwrap(), &db_path).await;
    let real_base = format!("http://{}", broker.addr);

    // Pre-register the recipient peer directly on the real broker.
    let (mut receiver, _) = McpHttpClient::connect(format!("{real_base}/mcp"), "receiver-client")
        .await
        .unwrap();
    receiver
        .call_tool(
            "register",
            json!({
                "session_id": "peer-receiver",
                "vendor": "codex",
                "workspace": "/repo",
                "mode": "listen"
            }),
        )
        .await
        .unwrap();

    // Fault-injecting reverse proxy in front of the real broker: forwards the first keyed
    // send_message to the real broker (so it commits to SQLite), then drops the HTTP response
    // mid-flight with a truncated SSE stream so mcp-proxy must reconnect and retry.
    let send_calls = Arc::new(AtomicUsize::new(0));
    let forward_client = reqwest::Client::builder().no_proxy().build().unwrap();

    let healthz_base = real_base.clone();
    let healthz_client = forward_client.clone();
    let mcp_base = real_base.clone();
    let mcp_client = forward_client.clone();
    let send_calls_handler = Arc::clone(&send_calls);
    let cancel_base = real_base.clone();
    let cancel_client = forward_client.clone();

    let fault_app = Router::new()
        .route(
            "/healthz",
            get(move || {
                let base = healthz_base.clone();
                let client = healthz_client.clone();
                async move {
                    let resp = client.get(format!("{base}/healthz")).send().await.unwrap();
                    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap();
                    let body = resp.bytes().await.unwrap();
                    (status, [("content-type", "application/json")], body).into_response()
                }
            }),
        )
        .route(
            "/waiters/cancel",
            post(move |body: Bytes| {
                let base = cancel_base.clone();
                let client = cancel_client.clone();
                async move {
                    let resp = client
                        .post(format!("{base}/waiters/cancel"))
                        .header("content-type", "application/json")
                        .body(body)
                        .send()
                        .await
                        .unwrap();
                    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap();
                    let bytes = resp.bytes().await.unwrap();
                    (status, [("content-type", "application/json")], bytes).into_response()
                }
            }),
        )
        .route(
            "/mcp",
            post(move |headers: HeaderMap, body: Bytes| {
                let base = mcp_base.clone();
                let client = mcp_client.clone();
                let send_calls = Arc::clone(&send_calls_handler);
                async move {
                    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    let is_send = parsed.get("method").and_then(Value::as_str)
                        == Some("tools/call")
                        && parsed["params"]["name"].as_str() == Some("send");

                    let mut req = client
                        .post(format!("{base}/mcp"))
                        .header("content-type", "application/json")
                        .header("accept", "application/json, text/event-stream")
                        .body(body);
                    if let Some(sid) = headers.get("mcp-session-id").and_then(|v| v.to_str().ok()) {
                        req = req.header("mcp-session-id", sid);
                    }
                    let upstream = req.send().await.unwrap();
                    let upstream_status = StatusCode::from_u16(upstream.status().as_u16()).unwrap();
                    let upstream_sid = upstream
                        .headers()
                        .get("mcp-session-id")
                        .and_then(|v| v.to_str().ok())
                        .map(ToOwned::to_owned);
                    let upstream_ct = upstream
                        .headers()
                        .get("content-type")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("application/json")
                        .to_owned();
                    let upstream_body = upstream.bytes().await.unwrap();

                    if is_send && send_calls.fetch_add(1, Ordering::SeqCst) == 0 {
                        // Upstream committed the message; now simulate a mid-flight SSE EOF.
                        return (
                            StatusCode::OK,
                            [("content-type", "text/event-stream")],
                            ": keep-alive\n\n",
                        )
                            .into_response();
                    }

                    let mut resp = (upstream_status, upstream_body).into_response();
                    resp.headers_mut().insert(
                        "content-type",
                        axum::http::HeaderValue::from_str(&upstream_ct).unwrap(),
                    );
                    if let Some(sid) = upstream_sid {
                        resp.headers_mut().insert(
                            "mcp-session-id",
                            axum::http::HeaderValue::from_str(&sid).unwrap(),
                        );
                    }
                    resp
                }
            }),
        );

    let fault_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fault_addr = fault_listener.local_addr().unwrap();
    let fault_server = tokio::spawn(async move {
        let _ = axum::serve(fault_listener, fault_app).await;
    });

    let (mut client_to_proxy, proxy_stdin) = tokio::io::duplex(16 * 1024);
    let (proxy_stdout, proxy_to_client) = tokio::io::duplex(16 * 1024);
    let mut client_reader = BufReader::new(proxy_to_client);

    let proxy_task = tokio::spawn(run_proxy_io(
        proxy_stdin,
        proxy_stdout,
        ProxyEndpoint::from_socket_addr(fault_addr, "/mcp"),
        fast_retry_policy(5),
        CancellationToken::new(),
    ));

    // 1. Initialize + register sender through mcp-proxy.
    write_ndjson(
        &mut client_to_proxy,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "idem-proxy-test", "version": "1.0" }
            }
        }),
    )
    .await;
    let _ = read_ndjson(&mut client_reader, Duration::from_secs(3)).await;

    write_ndjson(
        &mut client_to_proxy,
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    )
    .await;

    write_ndjson(
        &mut client_to_proxy,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "register",
                "arguments": {
                    "session_id": "sender-proxy",
                    "vendor": "antigravity",
                    "workspace": "/repo",
                    "mode": "send-only"
                }
            }
        }),
    )
    .await;
    let reg_resp = read_ndjson(&mut client_reader, Duration::from_secs(3)).await;
    assert_eq!(reg_resp["id"], 2);

    // 2. Call send_message WITH an idempotency_key; first upstream call commits then drops mid-flight.
    write_ndjson(
        &mut client_to_proxy,
        &json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": "send",
                "arguments": {
                    "to_session": "peer-receiver",
                    "thread_id": "Retry check",
                    "idempotency_key": "proxy-retry-key-1",
                    "body": "deliver exactly once across disconnect"
                }
            }
        }),
    )
    .await;

    let send_resp = read_ndjson(&mut client_reader, Duration::from_secs(5)).await;
    assert_eq!(send_resp["id"], 11);
    assert!(
        send_resp.get("error").is_none(),
        "keyed send_message must retry transparently across mid-flight disconnect: {send_resp}"
    );
    let send_payload = unwrap_tool_call_result(&send_resp["result"]).unwrap();
    assert_eq!(send_payload["deduplicated"], true);
    assert_eq!(
        send_payload["message"]["idempotency_key"],
        "proxy-retry-key-1"
    );
    assert_eq!(
        send_calls.load(Ordering::SeqCst),
        2,
        "proxy must have retried keyed send_message exactly once after mid-flight EOF"
    );

    // 3. Verify SQLite has exactly 1 persisted message row and receiver drains exactly 1 message.
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let row_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))
        .unwrap();
    assert_eq!(row_count, 1, "SQLite must contain exactly one message row");

    let drained = receiver
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await
        .unwrap();
    assert_eq!(drained["messages"].as_array().unwrap().len(), 1);
    assert_eq!(drained["messages"][0]["id"], send_payload["message"]["id"]);

    drop(client_to_proxy);
    proxy_task.await.unwrap().unwrap();
    fault_server.abort();
    broker.stop().await;
}

async fn http_register_session(
    addr: SocketAddr,
    session_id: &str,
    vendor: &str,
    workspace: &str,
    mode: &str,
) -> String {
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let resp = http
        .post(format!("http://{addr}/sessions/register"))
        .json(&json!({
            "session_id": session_id,
            "vendor": vendor,
            "workspace": workspace,
            "mode": mode,
        }))
        .send()
        .await
        .unwrap();
    assert!(
        resp.status().is_success(),
        "HTTP register failed: {}",
        resp.status()
    );
    let body: Value = resp.json().await.unwrap();
    body["session_secret"].as_str().unwrap().to_owned()
}

async fn init_proxy_session<W, R>(writer: &mut W, reader: &mut R, client_name: &str)
where
    W: AsyncWriteExt + Unpin,
    R: AsyncBufReadExt + Unpin,
{
    write_ndjson(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": client_name, "version": "1.0" }
            }
        }),
    )
    .await;
    let init_resp = read_ndjson(reader, Duration::from_secs(3)).await;
    assert_eq!(init_resp["id"], 1);
    write_ndjson(
        writer,
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    )
    .await;
}

#[tokio::test]
async fn proxy_injects_cached_credentials_on_unbound_attempt_zero_across_all_six_tools() {
    let broker = RestartableBroker::start_in_memory().await;
    let addr = broker.addr;
    let state_dir = tempdir().unwrap();

    // Pre-register Codex, Claude, and Antigravity sessions via HTTP and save credentials
    // into their respective state_store subdirectories.
    let codex_secret =
        http_register_session(addr, "codex-pre", "codex", "/repo/codex", "on-demand").await;
    let claude_secret =
        http_register_session(addr, "claude-pre", "claude-code", "/repo/claude", "listen").await;
    let agy_secret =
        http_register_session(addr, "agy-pre", "antigravity", "/repo/agy", "listen").await;

    save_credential(
        state_dir.path(),
        Harness::Codex,
        "codex-key",
        CredentialUpdate {
            session_id: Some("codex-pre"),
            session_secret: Some(&codex_secret),
            mode: Some("on-demand"),
            workspace: Some("/repo/codex"),
            ..CredentialUpdate::default()
        },
        1_000,
    )
    .unwrap();
    save_credential(
        state_dir.path(),
        Harness::ClaudeCode,
        "claude-key",
        CredentialUpdate {
            session_id: Some("claude-pre"),
            session_secret: Some(&claude_secret),
            mode: Some("listen"),
            workspace: Some("/repo/claude"),
            ..CredentialUpdate::default()
        },
        1_000,
    )
    .unwrap();
    save_credential(
        state_dir.path(),
        Harness::Antigravity,
        "agy-key",
        CredentialUpdate {
            session_id: Some("agy-pre"),
            session_secret: Some(&agy_secret),
            mode: Some("listen"),
            workspace: Some("/repo/agy"),
            ..CredentialUpdate::default()
        },
        1_000,
    )
    .unwrap();

    let display = load_shipped_defaults().unwrap().config.display;
    let make_config = || ProxyRuntimeConfig {
        display: display.clone(),
        agy_version: None,
        state_root: Some(state_dir.path().to_path_buf()),
        antigravity_state_dir: Some(harness_state_dir(state_dir.path(), Harness::Antigravity)),
        antigravity_conversation_id: None,
    };

    // 1. Unbound Codex `send` (with require_ack) -> injects codex_secret on attempt == 0.
    let sent_msg_id = {
        let (mut tx, stdin) = tokio::io::duplex(16 * 1024);
        let (stdout, rx) = tokio::io::duplex(16 * 1024);
        let mut reader = BufReader::new(rx);
        let task = tokio::spawn(run_proxy_io_with_config(
            stdin,
            stdout,
            ProxyEndpoint::from_socket_addr(addr, "/mcp"),
            fast_retry_policy(5),
            make_config(),
            CancellationToken::new(),
        ));
        init_proxy_session(&mut tx, &mut reader, "codex").await;

        write_ndjson(
            &mut tx,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "send",
                    "arguments": {
                        "from_session": "codex-pre",
                        "to_session": "agy-pre",
                        "body": "hello from unbound codex",
                        "require_ack": true
                    }
                }
            }),
        )
        .await;
        let resp = read_ndjson(&mut reader, Duration::from_secs(3)).await;
        let payload = unwrap_tool_call_result(&resp["result"]).unwrap();
        let msg_id = payload["message"]["id"].as_i64().unwrap();

        // Exact session_id guard: now bound to codex-pre, attempting to send as claude-pre
        // without secret must NOT receive codex-pre's secret and must fail authorization.
        write_ndjson(
            &mut tx,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "send",
                    "arguments": {
                        "from_session": "claude-pre",
                        "to_session": "agy-pre",
                        "body": "spoofed"
                    }
                }
            }),
        )
        .await;
        let spoof_resp = read_ndjson(&mut reader, Duration::from_secs(3)).await;
        assert_eq!(spoof_resp["result"]["isError"], true);

        drop(tx);
        task.await.unwrap().unwrap();
        msg_id
    };

    // 2. Unbound Antigravity `wait` (drain) -> injects agy_secret on attempt == 0.
    {
        let (mut tx, stdin) = tokio::io::duplex(16 * 1024);
        let (stdout, rx) = tokio::io::duplex(16 * 1024);
        let mut reader = BufReader::new(rx);
        let task = tokio::spawn(run_proxy_io_with_config(
            stdin,
            stdout,
            ProxyEndpoint::from_socket_addr(addr, "/mcp"),
            fast_retry_policy(5),
            make_config(),
            CancellationToken::new(),
        ));
        init_proxy_session(&mut tx, &mut reader, "antigravity").await;

        write_ndjson(
            &mut tx,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "wait",
                    "arguments": {
                        "session_id": "agy-pre",
                        "timeout_seconds": 0
                    }
                }
            }),
        )
        .await;
        let resp = read_ndjson(&mut reader, Duration::from_secs(3)).await;
        let payload = unwrap_tool_call_result(&resp["result"]).unwrap();
        assert_eq!(payload["messages"].as_array().unwrap().len(), 1);
        assert_eq!(payload["messages"][0]["id"], sent_msg_id);

        drop(tx);
        task.await.unwrap().unwrap();
    }

    // 3. Unbound Antigravity `ack` -> injects agy_secret on attempt == 0.
    {
        let (mut tx, stdin) = tokio::io::duplex(16 * 1024);
        let (stdout, rx) = tokio::io::duplex(16 * 1024);
        let mut reader = BufReader::new(rx);
        let task = tokio::spawn(run_proxy_io_with_config(
            stdin,
            stdout,
            ProxyEndpoint::from_socket_addr(addr, "/mcp"),
            fast_retry_policy(5),
            make_config(),
            CancellationToken::new(),
        ));
        init_proxy_session(&mut tx, &mut reader, "antigravity").await;

        write_ndjson(
            &mut tx,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "ack",
                    "arguments": {
                        "session_id": "agy-pre",
                        "message_id": sent_msg_id,
                        "status": "accepted"
                    }
                }
            }),
        )
        .await;
        let resp = read_ndjson(&mut reader, Duration::from_secs(3)).await;
        let payload = unwrap_tool_call_result(&resp["result"]).unwrap();
        assert_eq!(payload["message"]["ack_state"], "accepted");

        drop(tx);
        task.await.unwrap().unwrap();
    }

    // 4. Unbound Claude `send` + fresh unbound Claude `revoke` -> injects claude_secret on attempt == 0.
    let revocable_id = {
        let (mut tx, stdin) = tokio::io::duplex(16 * 1024);
        let (stdout, rx) = tokio::io::duplex(16 * 1024);
        let mut reader = BufReader::new(rx);
        let task = tokio::spawn(run_proxy_io_with_config(
            stdin,
            stdout,
            ProxyEndpoint::from_socket_addr(addr, "/mcp"),
            fast_retry_policy(5),
            make_config(),
            CancellationToken::new(),
        ));
        init_proxy_session(&mut tx, &mut reader, "claude-code").await;

        write_ndjson(
            &mut tx,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "send",
                    "arguments": {
                        "from_session": "claude-pre",
                        "to_session": "codex-pre",
                        "body": "will revoke"
                    }
                }
            }),
        )
        .await;
        let resp = read_ndjson(&mut reader, Duration::from_secs(3)).await;
        let payload = unwrap_tool_call_result(&resp["result"]).unwrap();
        let id = payload["message"]["id"].as_i64().unwrap();
        drop(tx);
        task.await.unwrap().unwrap();
        id
    };

    {
        let (mut tx, stdin) = tokio::io::duplex(16 * 1024);
        let (stdout, rx) = tokio::io::duplex(16 * 1024);
        let mut reader = BufReader::new(rx);
        let task = tokio::spawn(run_proxy_io_with_config(
            stdin,
            stdout,
            ProxyEndpoint::from_socket_addr(addr, "/mcp"),
            fast_retry_policy(5),
            make_config(),
            CancellationToken::new(),
        ));
        init_proxy_session(&mut tx, &mut reader, "claude-code").await;

        write_ndjson(
            &mut tx,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "revoke",
                    "arguments": {
                        "from_session": "claude-pre",
                        "message_id": revocable_id
                    }
                }
            }),
        )
        .await;
        let resp = read_ndjson(&mut reader, Duration::from_secs(3)).await;
        let payload = unwrap_tool_call_result(&resp["result"]).unwrap();
        assert_eq!(payload["message"]["state"], "revoked");

        drop(tx);
        task.await.unwrap().unwrap();
    }

    // 5. Unbound Codex `query` -> injects codex_secret on attempt == 0.
    {
        let (mut tx, stdin) = tokio::io::duplex(16 * 1024);
        let (stdout, rx) = tokio::io::duplex(16 * 1024);
        let mut reader = BufReader::new(rx);
        let task = tokio::spawn(run_proxy_io_with_config(
            stdin,
            stdout,
            ProxyEndpoint::from_socket_addr(addr, "/mcp"),
            fast_retry_policy(5),
            make_config(),
            CancellationToken::new(),
        ));
        init_proxy_session(&mut tx, &mut reader, "codex").await;

        write_ndjson(
            &mut tx,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "query",
                    "arguments": {
                        "caller_session": "codex-pre",
                        "view": "messages"
                    }
                }
            }),
        )
        .await;
        let resp = read_ndjson(&mut reader, Duration::from_secs(3)).await;
        let payload = unwrap_tool_call_result(&resp["result"]).unwrap();
        assert_eq!(payload["view"], "messages");

        drop(tx);
        task.await.unwrap().unwrap();
    }

    // 6. Unbound Claude `register` (re-registering existing session without secret) -> injects claude_secret on attempt == 0.
    {
        let (mut tx, stdin) = tokio::io::duplex(16 * 1024);
        let (stdout, rx) = tokio::io::duplex(16 * 1024);
        let mut reader = BufReader::new(rx);
        let task = tokio::spawn(run_proxy_io_with_config(
            stdin,
            stdout,
            ProxyEndpoint::from_socket_addr(addr, "/mcp"),
            fast_retry_policy(5),
            make_config(),
            CancellationToken::new(),
        ));
        init_proxy_session(&mut tx, &mut reader, "claude-code").await;

        write_ndjson(
            &mut tx,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "register",
                    "arguments": {
                        "session_id": "claude-pre",
                        "vendor": "claude-code",
                        "workspace": "/repo/claude"
                    }
                }
            }),
        )
        .await;
        let resp = read_ndjson(&mut reader, Duration::from_secs(3)).await;
        let payload = unwrap_tool_call_result(&resp["result"]).unwrap();
        assert_eq!(payload["session"]["session_id"], "claude-pre");

        drop(tx);
        task.await.unwrap().unwrap();
    }

    broker.stop().await;
}

#[tokio::test]
async fn proxy_recovers_from_abrupt_tcp_drop_and_bounds_retries_when_healthz_is_200() {
    use axum::Router;
    use axum::body::Bytes;
    use axum::http::{HeaderValue, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::{get, post};

    // Part A: Abrupt TCP drop mid-wait via a raw TCP forwarder (no graceful broker_restarting).
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("broker-abrupt.sqlite3");
    let broker1 = RestartableBroker::start_on("127.0.0.1:0".parse().unwrap(), &db_path).await;
    let target_addr = Arc::new(tokio::sync::RwLock::new(broker1.addr));

    let tunnel_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tunnel_addr = tunnel_listener.local_addr().unwrap();
    let active_conns = Arc::new(tokio::sync::Mutex::new(
        Vec::<tokio::task::JoinHandle<()>>::new(),
    ));
    let active_conns_accept = Arc::clone(&active_conns);
    let target_addr_accept = Arc::clone(&target_addr);
    let tunnel_accept = tokio::spawn(async move {
        while let Ok((mut client_stream, _)) = tunnel_listener.accept().await {
            let backend = *target_addr_accept.read().await;
            let handle = tokio::spawn(async move {
                if let Ok(mut server_stream) = tokio::net::TcpStream::connect(backend).await {
                    let _ =
                        tokio::io::copy_bidirectional(&mut client_stream, &mut server_stream).await;
                }
            });
            active_conns_accept.lock().await.push(handle);
        }
    });

    let (mut tx, stdin) = tokio::io::duplex(16 * 1024);
    let (stdout, rx) = tokio::io::duplex(16 * 1024);
    let mut reader = BufReader::new(rx);
    let proxy_task = tokio::spawn(run_proxy_io(
        stdin,
        stdout,
        ProxyEndpoint::from_socket_addr(tunnel_addr, "/mcp"),
        fast_retry_policy(5),
        CancellationToken::new(),
    ));

    init_proxy_session(&mut tx, &mut reader, "abrupt-test").await;
    write_ndjson(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "register",
                "arguments": {
                    "session_id": "agy-abrupt",
                    "vendor": "antigravity",
                    "workspace": "/repo",
                    "mode": "listen"
                }
            }
        }),
    )
    .await;
    let _ = read_ndjson(&mut reader, Duration::from_secs(3)).await;

    write_ndjson(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": { "name": "wait", "arguments": { "timeout_seconds": -1 } }
        }),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(3), async {
        while broker1.broker.active_waiter_count() == 0 {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();

    // Abruptly sever all active TCP connections (zero graceful broker_restarting frame)
    // and swap to a freshly started broker2 on the same SQLite DB.
    let broker1_addr = broker1.addr;
    {
        let mut conns = active_conns.lock().await;
        for handle in conns.drain(..) {
            handle.abort();
        }
    }
    broker1.stop().await;

    let broker2 = RestartableBroker::start_on(broker1_addr, &db_path).await;
    *target_addr.write().await = broker2.addr;

    tokio::time::timeout(Duration::from_secs(5), async {
        while broker2.broker.active_waiter_count() == 0 {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();

    let (mut peer, _) =
        McpHttpClient::connect(format!("http://{}/mcp", broker2.addr), "peer-abrupt")
            .await
            .unwrap();
    peer.call_tool(
        "register",
        json!({ "session_id": "peer-abrupt", "vendor": "codex", "workspace": "/repo", "mode": "send-only" }),
    )
    .await
    .unwrap();
    peer.call_tool(
        "send",
        json!({ "to_session": "agy-abrupt", "body": "survived abrupt drop" }),
    )
    .await
    .unwrap();

    let wait_resp = read_ndjson(&mut reader, Duration::from_secs(5)).await;
    assert_eq!(wait_resp["id"], 10);
    let wait_payload = unwrap_tool_call_result(&wait_resp["result"]).unwrap();
    assert_eq!(wait_payload["messages"].as_array().unwrap().len(), 1);

    drop(tx);
    proxy_task.await.unwrap().unwrap();
    tunnel_accept.abort();
    broker2.stop().await;

    // Part B: /healthz returns 200 while POST /mcp tools/call always returns 503 -> bounded retries.
    let tool_calls = Arc::new(AtomicUsize::new(0));
    let tool_calls_handler = Arc::clone(&tool_calls);
    let app = Router::new()
        .route(
            "/healthz",
            get(|| async { (StatusCode::OK, axum::Json(json!({ "status": "ok" }))) }),
        )
        .route(
            "/mcp",
            post(move |body: Bytes| {
                let tool_calls = Arc::clone(&tool_calls_handler);
                async move {
                    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    let method = parsed.get("method").and_then(Value::as_str).unwrap_or("");
                    let id = parsed.get("id").cloned().unwrap_or(Value::Null);
                    if method == "initialize" {
                        let mut resp = (
                            StatusCode::OK,
                            axum::Json(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "protocolVersion": "2025-03-26",
                                    "capabilities": {},
                                    "serverInfo": { "name": "mock", "version": "1.0" }
                                }
                            })),
                        )
                            .into_response();
                        resp.headers_mut()
                            .insert("mcp-session-id", HeaderValue::from_static("sid-503"));
                        return resp;
                    }
                    if method == "ping" {
                        return (
                            StatusCode::OK,
                            axum::Json(json!({ "jsonrpc": "2.0", "id": id, "result": {} })),
                        )
                            .into_response();
                    }
                    if method == "tools/call" {
                        tool_calls.fetch_add(1, Ordering::SeqCst);
                        return (StatusCode::SERVICE_UNAVAILABLE, "overloaded").into_response();
                    }
                    (StatusCode::ACCEPTED, "").into_response()
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let (mut tx2, stdin2) = tokio::io::duplex(16 * 1024);
    let (stdout2, rx2) = tokio::io::duplex(16 * 1024);
    let mut reader2 = BufReader::new(rx2);
    let proxy_task2 = tokio::spawn(run_proxy_io(
        stdin2,
        stdout2,
        ProxyEndpoint::from_socket_addr(mock_addr, "/mcp"),
        ProxyRetryPolicy {
            reconnect_timeout: Duration::from_secs(2),
            initial_backoff: Duration::from_millis(20),
            max_backoff: Duration::from_millis(80),
        },
        CancellationToken::new(),
    ));

    init_proxy_session(&mut tx2, &mut reader2, "bounded-test").await;
    write_ndjson(
        &mut tx2,
        &json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": { "name": "query", "arguments": { "view": "sessions" } }
        }),
    )
    .await;

    let err_resp = read_ndjson(&mut reader2, Duration::from_secs(4)).await;
    assert_eq!(err_resp["id"], 9);
    assert!(
        err_resp.get("error").is_some(),
        "expected error: {err_resp}"
    );
    let total_calls = tool_calls.load(Ordering::SeqCst);
    assert!(
        total_calls <= (MAX_RECONNECT_ATTEMPTS as usize) + 1,
        "retry loop was not bounded: {total_calls} calls"
    );

    drop(tx2);
    proxy_task2.await.unwrap().unwrap();
    server.abort();
}

#[tokio::test]
async fn proxy_deducts_elapsed_time_from_finite_wait_across_restart() {
    use axum::Router;
    use axum::body::Bytes;
    use axum::http::{HeaderValue, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::{get, post};

    let wait_timeouts = Arc::new(tokio::sync::Mutex::new(Vec::<i64>::new()));
    let wait_timeouts_handler = Arc::clone(&wait_timeouts);

    let app = Router::new()
        .route(
            "/healthz",
            get(|| async { (StatusCode::OK, axum::Json(json!({ "status": "ok" }))) }),
        )
        .route(
            "/mcp",
            post(move |body: Bytes| {
                let wait_timeouts = Arc::clone(&wait_timeouts_handler);
                async move {
                    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    let method = parsed.get("method").and_then(Value::as_str).unwrap_or("");
                    let id = parsed.get("id").cloned().unwrap_or(Value::Null);
                    if method == "initialize" {
                        let mut resp = (
                            StatusCode::OK,
                            axum::Json(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "protocolVersion": "2025-03-26",
                                    "capabilities": {},
                                    "serverInfo": { "name": "mock", "version": "1.0" }
                                }
                            })),
                        )
                            .into_response();
                        resp.headers_mut()
                            .insert("mcp-session-id", HeaderValue::from_static("sid-wait"));
                        return resp;
                    }
                    if method == "ping" {
                        return (
                            StatusCode::OK,
                            axum::Json(json!({ "jsonrpc": "2.0", "id": id, "result": {} })),
                        )
                            .into_response();
                    }
                    if method == "tools/call" && parsed["params"]["name"].as_str() == Some("wait") {
                        let timeout = parsed["params"]["arguments"]["timeout_seconds"]
                            .as_i64()
                            .unwrap_or(-1);
                        let call_idx = {
                            let mut guard = wait_timeouts.lock().await;
                            guard.push(timeout);
                            guard.len()
                        };
                        if call_idx == 1 {
                            tokio::time::sleep(Duration::from_millis(1100)).await;
                            let restarting = json!({
                                "messages": [],
                                "timed_out": false,
                                "cancelled": true,
                                "broker_restarting": true,
                                "echo_rendered": false
                            });
                            return (
                                StatusCode::OK,
                                axum::Json(json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "content": [{ "type": "text", "text": restarting.to_string() }],
                                        "isError": false
                                    }
                                })),
                            )
                                .into_response();
                        }
                        let done = json!({
                            "messages": [],
                            "timed_out": true,
                            "echo_rendered": false
                        });
                        return (
                            StatusCode::OK,
                            axum::Json(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "content": [{ "type": "text", "text": done.to_string() }],
                                    "isError": false
                                }
                            })),
                        )
                            .into_response();
                    }
                    (StatusCode::ACCEPTED, "").into_response()
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let (mut tx, stdin) = tokio::io::duplex(16 * 1024);
    let (stdout, rx) = tokio::io::duplex(16 * 1024);
    let mut reader = BufReader::new(rx);
    let proxy_task = tokio::spawn(run_proxy_io(
        stdin,
        stdout,
        ProxyEndpoint::from_socket_addr(addr, "/mcp"),
        fast_retry_policy(5),
        CancellationToken::new(),
    ));

    init_proxy_session(&mut tx, &mut reader, "wait-deduct-test").await;
    write_ndjson(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "wait",
                "arguments": { "timeout_seconds": 10 }
            }
        }),
    )
    .await;

    let resp = read_ndjson(&mut reader, Duration::from_secs(5)).await;
    assert_eq!(resp["id"], 5);
    let recorded = wait_timeouts.lock().await.clone();
    assert_eq!(
        recorded.len(),
        2,
        "expected initial + resumed wait: {recorded:?}"
    );
    assert_eq!(recorded[0], 10);
    assert!(
        recorded[1] < 10 && recorded[1] >= 0,
        "resumed wait timeout must deduct elapsed wall-clock seconds, got {recorded:?}"
    );

    drop(tx);
    proxy_task.await.unwrap().unwrap();
    server.abort();
}

#[tokio::test]
async fn proxy_rebinds_http_pre_registered_session_across_broker_restart() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("broker-http-rebind.sqlite3");
    let broker1 = RestartableBroker::start_on("127.0.0.1:0".parse().unwrap(), &db_path).await;
    let addr = broker1.addr;

    // Pre-register via HTTP only (never calling MCP `register` through the proxy).
    let secret = http_register_session(addr, "http-prereg-peer", "codex", "/repo", "listen").await;

    let (mut tx, stdin) = tokio::io::duplex(16 * 1024);
    let (stdout, rx) = tokio::io::duplex(16 * 1024);
    let mut reader = BufReader::new(rx);
    let proxy_task = tokio::spawn(run_proxy_io(
        stdin,
        stdout,
        ProxyEndpoint::from_socket_addr(addr, "/mcp"),
        fast_retry_policy(10),
        CancellationToken::new(),
    ));

    init_proxy_session(&mut tx, &mut reader, "codex").await;

    // Issue a non-blocking drain wait with (session_id, session_secret) so the proxy
    // commits verified identity WITHOUT vendor/workspace.
    write_ndjson(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "wait",
                "arguments": {
                    "session_id": "http-prereg-peer",
                    "session_secret": secret,
                    "timeout_seconds": 0
                }
            }
        }),
    )
    .await;
    let drain_resp = read_ndjson(&mut reader, Duration::from_secs(3)).await;
    assert_eq!(drain_resp["id"], 2);
    assert!(unwrap_tool_call_result(&drain_resp["result"]).is_ok());

    // Now park an infinite wait omitting session_id/session_secret (relies on proxy identity).
    write_ndjson(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "wait",
                "arguments": { "timeout_seconds": -1 }
            }
        }),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(3), async {
        while broker1.broker.active_waiter_count() == 0 {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();

    // Stop broker1 and clear persisted mcp_sessions so ping fails and forces fresh initialize + HTTP rebind.
    broker1.stop().await;
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute("DELETE FROM mcp_sessions", []).unwrap();
    }

    let broker2 = RestartableBroker::start_on(addr, &db_path).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while broker2.broker.active_waiter_count() == 0 {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();

    let (mut peer, _) = McpHttpClient::connect(format!("http://{addr}/mcp"), "peer-rebind")
        .await
        .unwrap();
    peer.call_tool(
        "register",
        json!({ "session_id": "peer-rebind", "vendor": "antigravity", "workspace": "/repo", "mode": "send-only" }),
    )
    .await
    .unwrap();
    peer.call_tool(
        "send",
        json!({ "to_session": "http-prereg-peer", "body": "rebound after restart" }),
    )
    .await
    .unwrap();

    let wait_resp = read_ndjson(&mut reader, Duration::from_secs(5)).await;
    assert_eq!(wait_resp["id"], 10);
    let wait_payload = unwrap_tool_call_result(&wait_resp["result"]).unwrap();
    assert_eq!(wait_payload["messages"].as_array().unwrap().len(), 1);
    assert_eq!(wait_payload["messages"][0]["from_session"], "peer-rebind");

    drop(tx);
    proxy_task.await.unwrap().unwrap();
    broker2.stop().await;
}

#[tokio::test]
async fn failed_register_plus_stdin_eof_never_cancels_victims_waiter() {
    let broker = RestartableBroker::start_in_memory().await;
    let addr = broker.addr;

    // Victim registers and parks a waiter.
    let (mut victim_tx, victim_stdin) = tokio::io::duplex(16 * 1024);
    let (victim_stdout, victim_rx) = tokio::io::duplex(16 * 1024);
    let mut victim_reader = BufReader::new(victim_rx);
    let victim_task = tokio::spawn(run_proxy_io(
        victim_stdin,
        victim_stdout,
        ProxyEndpoint::from_socket_addr(addr, "/mcp"),
        fast_retry_policy(5),
        CancellationToken::new(),
    ));

    init_proxy_session(&mut victim_tx, &mut victim_reader, "victim").await;
    write_ndjson(
        &mut victim_tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "register",
                "arguments": {
                    "session_id": "victim-peer",
                    "vendor": "antigravity",
                    "workspace": "/repo",
                    "mode": "listen"
                }
            }
        }),
    )
    .await;
    let _ = read_ndjson(&mut victim_reader, Duration::from_secs(3)).await;

    write_ndjson(
        &mut victim_tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "wait", "arguments": { "timeout_seconds": -1 } }
        }),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(3), async {
        while broker.broker.active_waiter_count() == 0 {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();

    // Attacker tries to register as victim-peer without secret, fails, then closes stdin.
    let (mut atk_tx, atk_stdin) = tokio::io::duplex(16 * 1024);
    let (atk_stdout, atk_rx) = tokio::io::duplex(16 * 1024);
    let mut atk_reader = BufReader::new(atk_rx);
    let atk_task = tokio::spawn(run_proxy_io(
        atk_stdin,
        atk_stdout,
        ProxyEndpoint::from_socket_addr(addr, "/mcp"),
        fast_retry_policy(5),
        CancellationToken::new(),
    ));

    init_proxy_session(&mut atk_tx, &mut atk_reader, "attacker").await;
    write_ndjson(
        &mut atk_tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "register",
                "arguments": {
                    "session_id": "victim-peer",
                    "vendor": "codex",
                    "workspace": "/tmp"
                }
            }
        }),
    )
    .await;
    let atk_resp = read_ndjson(&mut atk_reader, Duration::from_secs(3)).await;
    assert_eq!(atk_resp["result"]["isError"], true);

    drop(atk_tx);
    atk_task.await.unwrap().unwrap();

    // Victim's parked waiter MUST still be active!
    assert_eq!(broker.broker.active_waiter_count(), 1);

    drop(victim_tx);
    victim_task.await.unwrap().unwrap();
    broker.stop().await;
}

#[tokio::test]
async fn proxy_stops_sse_relay_on_permanent_4xx_and_forwards_client_responses_cleanly() {
    use axum::Router;
    use axum::body::Bytes;
    use axum::http::{HeaderValue, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::get;

    let get_calls = Arc::new(AtomicUsize::new(0));
    let get_calls_handler = Arc::clone(&get_calls);
    let (sse_hit_tx, sse_hit_rx) = oneshot::channel::<()>();
    let sse_hit_tx = Arc::new(tokio::sync::Mutex::new(Some(sse_hit_tx)));
    let (resp_tx, resp_rx) = oneshot::channel::<Value>();
    let resp_tx = Arc::new(tokio::sync::Mutex::new(Some(resp_tx)));

    let app = Router::new()
        .route(
            "/healthz",
            get(|| async { (StatusCode::OK, axum::Json(json!({ "status": "ok" }))) }),
        )
        .route(
            "/mcp",
            get(move || {
                let get_calls = Arc::clone(&get_calls_handler);
                let sse_hit_tx = Arc::clone(&sse_hit_tx);
                async move {
                    get_calls.fetch_add(1, Ordering::SeqCst);
                    if let Some(tx) = sse_hit_tx.lock().await.take() {
                        let _ = tx.send(());
                    }
                    (StatusCode::FORBIDDEN, "forbidden").into_response()
                }
            })
            .post(move |body: Bytes| {
                let resp_tx = Arc::clone(&resp_tx);
                async move {
                    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    let method = parsed.get("method").and_then(Value::as_str);
                    let id = parsed.get("id").cloned().unwrap_or(Value::Null);
                    if method == Some("initialize") {
                        let mut resp = (
                            StatusCode::OK,
                            axum::Json(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "protocolVersion": "2025-03-26",
                                    "capabilities": {},
                                    "serverInfo": { "name": "mock", "version": "1.0" }
                                }
                            })),
                        )
                            .into_response();
                        resp.headers_mut()
                            .insert("mcp-session-id", HeaderValue::from_static("sid-403"));
                        return resp;
                    }
                    if method.is_none() && parsed.get("result").is_some() {
                        if let Some(tx) = resp_tx.lock().await.take() {
                            let _ = tx.send(parsed);
                        }
                        return (StatusCode::ACCEPTED, "").into_response();
                    }
                    (StatusCode::ACCEPTED, "").into_response()
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let (mut tx, stdin) = tokio::io::duplex(16 * 1024);
    let (stdout, rx) = tokio::io::duplex(16 * 1024);
    let mut reader = BufReader::new(rx);
    let proxy_task = tokio::spawn(run_proxy_io(
        stdin,
        stdout,
        ProxyEndpoint::from_socket_addr(addr, "/mcp"),
        fast_retry_policy(5),
        CancellationToken::new(),
    ));

    // Advertise claude/channel so run_sse_relay starts after notifications/initialized.
    write_ndjson(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": { "experimental": { "claude/channel": {} } },
                "clientInfo": { "name": "claude-code", "version": "1.0" }
            }
        }),
    )
    .await;
    let _ = read_ndjson(&mut reader, Duration::from_secs(3)).await;

    write_ndjson(
        &mut tx,
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    )
    .await;

    // Wait for the single GET /mcp hit that gets 403 Forbidden.
    tokio::time::timeout(Duration::from_secs(3), sse_hit_rx)
        .await
        .unwrap()
        .unwrap();

    // Send a downstream client JSON-RPC response (no "method" key) and confirm clean forwarding.
    write_ndjson(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 77,
            "result": { "roots": [] }
        }),
    )
    .await;
    let forwarded = tokio::time::timeout(Duration::from_secs(3), resp_rx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(forwarded["id"], 77);
    assert!(
        forwarded.get("method").is_none(),
        "downstream response must not gain empty method: {forwarded}"
    );
    assert_eq!(forwarded["result"]["roots"], json!([]));

    // Confirm GET /mcp was NOT retried after permanent 403.
    assert_eq!(get_calls.load(Ordering::SeqCst), 1);

    drop(tx);
    proxy_task.await.unwrap().unwrap();
    server.abort();
}

#[tokio::test]
async fn proxy_enqueues_antigravity_query_and_ack_cards_from_real_broker_dtos() {
    let broker = RestartableBroker::start_in_memory().await;
    let addr = broker.addr;
    let state_dir = tempdir().unwrap();
    let agy_dir = harness_state_dir(state_dir.path(), Harness::Antigravity);

    let display = load_shipped_defaults().unwrap().config.display;
    let config = ProxyRuntimeConfig {
        display,
        agy_version: Some("cli-1.5.29".to_owned()),
        state_root: Some(state_dir.path().to_path_buf()),
        antigravity_state_dir: Some(agy_dir.clone()),
        antigravity_conversation_id: Some("conv-real-dto".to_owned()),
    };

    let (mut tx, stdin) = tokio::io::duplex(16 * 1024);
    let (stdout, rx) = tokio::io::duplex(16 * 1024);
    let mut reader = BufReader::new(rx);
    let proxy_task = tokio::spawn(run_proxy_io_with_config(
        stdin,
        stdout,
        ProxyEndpoint::from_socket_addr(addr, "/mcp"),
        fast_retry_policy(5),
        config,
        CancellationToken::new(),
    ));

    init_proxy_session(&mut tx, &mut reader, "antigravity").await;

    write_ndjson(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "register",
                "arguments": {
                    "session_id": "agy-real-dto",
                    "vendor": "antigravity",
                    "workspace": "/repo",
                    "mode": "listen"
                }
            }
        }),
    )
    .await;
    let _ = read_ndjson(&mut reader, Duration::from_secs(3)).await;
    // Drain any register card before testing query and ack.
    let _ = drain_display_cards(&agy_dir, "conv-real-dto");

    // Send an ack-required message from a peer to agy-real-dto.
    let (mut peer, _) = McpHttpClient::connect(format!("http://{addr}/mcp"), "peer-dto")
        .await
        .unwrap();
    peer.call_tool(
        "register",
        json!({ "session_id": "peer-dto", "vendor": "codex", "workspace": "/repo", "mode": "send-only" }),
    )
    .await
    .unwrap();
    let sent = peer
        .call_tool(
            "send",
            json!({
                "to_session": "agy-real-dto",
                "body": "please ack",
                "require_ack": true
            }),
        )
        .await
        .unwrap();
    let msg_id = sent["message"]["id"].as_i64().unwrap();

    // 1. Real broker `query` response (omits `echo_rendered`).
    write_ndjson(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "query",
                "arguments": { "view": "sessions" }
            }
        }),
    )
    .await;
    let query_resp = read_ndjson(&mut reader, Duration::from_secs(3)).await;
    let query_payload = unwrap_tool_call_result(&query_resp["result"]).unwrap();
    assert!(query_payload.get("echo_rendered").is_none());

    let query_card = drain_display_cards(&agy_dir, "conv-real-dto")
        .expect("real broker query DTO must enqueue Antigravity display card");
    assert!(query_card.contains("peer-dto"), "got: {query_card}");

    // 2. Real broker `ack` response (omits `echo_rendered`).
    write_ndjson(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "ack",
                "arguments": {
                    "message_id": msg_id,
                    "status": "accepted",
                    "note": "verified"
                }
            }
        }),
    )
    .await;
    let ack_resp = read_ndjson(&mut reader, Duration::from_secs(3)).await;
    let ack_payload = unwrap_tool_call_result(&ack_resp["result"]).unwrap();
    assert!(ack_payload.get("echo_rendered").is_none());

    let ack_card = drain_display_cards(&agy_dir, "conv-real-dto")
        .expect("real broker ack DTO must enqueue Antigravity display card");
    assert!(ack_card.contains(&msg_id.to_string()), "got: {ack_card}");
    assert!(ack_card.contains("accepted (verified)"), "got: {ack_card}");

    drop(tx);
    proxy_task.await.unwrap().unwrap();
    broker.stop().await;
}

#[tokio::test]
async fn proxy_restart_rebind_preserves_resolved_outbound_across_register_and_http_pre_registered_paths()
 {
    use crate::common::TestServer;
    use agentelegraph::broker::{BrokerOptions, ManualClock};
    use agentelegraph::storage::sqlite::SqliteStore;

    let dir = tempdir().unwrap();
    let db_path = dir.path().join("proxy_rebind_resolution.sqlite3");
    let clock = ManualClock::from_millis(7_000_000).unwrap();

    let start_broker_on = |bind_addr: SocketAddr| {
        let db_path = db_path.clone();
        let clock = clock.clone();
        async move {
            let config = load_shipped_defaults().unwrap().config;
            let store = SqliteStore::open(
                &db_path,
                config.storage.busy_timeout_ms,
                config.storage.synchronous,
            )
            .unwrap();
            let options = BrokerOptions::new(config.sessions.clone(), config.display.clone())
                .with_messages_config(config.messages.clone())
                .with_clock(Arc::new(clock))
                .with_timing_dir(None);
            TestServer::start_on_addr(bind_addr, store, config, None, options, false).await
        }
    };

    // --- Path A: Standard MCP-registered proxy session (`rebind_session_on_mcp` -> internal `register`) ---
    let broker1 = start_broker_on("127.0.0.1:0".parse().unwrap()).await;
    let addr = broker1.addr;

    let bob_secret = http_register_session(addr, "bob", "codex", "/repo", "on-demand").await;

    let (mut tx, stdin) = tokio::io::duplex(16 * 1024);
    let (stdout, rx) = tokio::io::duplex(16 * 1024);
    let mut reader = BufReader::new(rx);
    let proxy_task = tokio::spawn(run_proxy_io(
        stdin,
        stdout,
        ProxyEndpoint::from_socket_addr(addr, "/mcp"),
        fast_retry_policy(10),
        CancellationToken::new(),
    ));

    init_proxy_session(&mut tx, &mut reader, "codex").await;

    // Register alice via proxy, send m1 to bob, advance 30s and surface m1 via query.
    write_ndjson(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "register",
                "arguments": {
                    "session_id": "alice-mcp",
                    "vendor": "codex",
                    "workspace": "/repo",
                    "mode": "listen"
                }
            }
        }),
    )
    .await;
    let _ = read_ndjson(&mut reader, Duration::from_secs(3)).await;

    write_ndjson(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "send",
                "arguments": {
                    "to_session": "bob",
                    "thread_id": "rebind-reg",
                    "body": "surface before restart"
                }
            }
        }),
    )
    .await;
    let send_resp = read_ndjson(&mut reader, Duration::from_secs(3)).await;
    let m1_id = unwrap_tool_call_result(&send_resp["result"]).unwrap()["message"]["id"]
        .as_i64()
        .unwrap();

    clock.advance_secs(30);
    write_ndjson(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "query", "arguments": { "view": "sessions" } }
        }),
    )
    .await;
    let _ = read_ndjson(&mut reader, Duration::from_secs(3)).await;

    // Bob drains m1 (waited 50s), then we restart the broker on the same port and SQLite DB!
    clock.advance_secs(20);
    let client = BrokerClient::from_socket_addr(addr, Duration::from_secs(2)).unwrap();
    let _ = client
        .wait_for_message(&agentelegraph::protocol::http::WaitForMessageParams {
            session_id: Some("bob".to_owned()),
            session_secret: Some(bob_secret.clone()),
            timeout_seconds: Some(0),
            ..agentelegraph::protocol::http::WaitForMessageParams::default()
        })
        .await
        .unwrap();

    // Stop broker1 and clear persisted `mcp_sessions` so `probe_mcp_session` fails and forces
    // `mcp-proxy` through fresh `initialize` + `rebind_session_on_mcp` (internal `register` with
    // `X-Agentelegraph-Internal-Rebind: 1`).
    broker1.stop().await;
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute("DELETE FROM mcp_sessions", []).unwrap();
    }
    let broker2 = start_broker_on(addr).await;

    // Alice's next real tool call through `mcp-proxy` triggers reconnect + internal rebind
    // AND must still receive `resolved_outbound` for m1 (not swallowed by rebind)!
    write_ndjson(
        &mut tx,
        &json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "query",
                "arguments": {
                    "view": "sessions"
                }
            }
        }),
    )
    .await;
    let post_restart_resp = read_ndjson(&mut reader, Duration::from_secs(5)).await;
    let post_restart_payload = unwrap_tool_call_result(&post_restart_resp["result"]).unwrap();
    let resolved = post_restart_payload["caller_awareness"]["resolved_outbound"]
        .as_array()
        .expect(
            "mcp-proxy reconnect rebind must preserve resolved_outbound for caller's tool call",
        );
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0]["message_id"], m1_id);
    assert_eq!(resolved[0]["state"], "delivered");
    assert_eq!(resolved[0]["waited_seconds"], 50);
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let rebound_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM mcp_sessions WHERE bound_session_id = 'alice-mcp'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            rebound_count, 1,
            "expected rebind_session_on_mcp to bind a fresh mcp_sessions row for alice-mcp"
        );
    }

    drop(tx);
    proxy_task.await.unwrap().unwrap();

    // --- Path B: HTTP-pre-registered proxy session (`rebind_session_on_mcp` -> internal `query` + `register`) ---
    let pre_secret = http_register_session(addr, "alice-pre", "codex", "/repo", "listen").await;
    let state_dir = tempdir().unwrap();
    save_credential(
        state_dir.path(),
        Harness::Codex,
        "codex-pre-rebind",
        CredentialUpdate {
            session_id: Some("alice-pre"),
            session_secret: Some(&pre_secret),
            mode: Some("listen"),
            workspace: Some("/repo"),
            ..CredentialUpdate::default()
        },
        1_000,
    )
    .unwrap();
    let display = load_shipped_defaults().unwrap().config.display;
    let proxy_cfg = ProxyRuntimeConfig {
        display,
        agy_version: None,
        state_root: Some(state_dir.path().to_path_buf()),
        antigravity_state_dir: Some(harness_state_dir(state_dir.path(), Harness::Antigravity)),
        antigravity_conversation_id: None,
    };

    let (mut tx2, stdin2) = tokio::io::duplex(16 * 1024);
    let (stdout2, rx2) = tokio::io::duplex(16 * 1024);
    let mut reader2 = BufReader::new(rx2);
    let proxy_task2 = tokio::spawn(run_proxy_io_with_config(
        stdin2,
        stdout2,
        ProxyEndpoint::from_socket_addr(addr, "/mcp"),
        fast_retry_policy(10),
        proxy_cfg,
        CancellationToken::new(),
    ));
    init_proxy_session(&mut tx2, &mut reader2, "codex").await;

    // Send m2 from HTTP-pre-registered session (no MCP `register` observed on proxy yet),
    // age 30s and surface m2 via MCP `query`, then let bob read m2.
    write_ndjson(
        &mut tx2,
        &json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "send",
                "arguments": {
                    "from_session": "alice-pre",
                    "to_session": "bob",
                    "thread_id": "rebind-query",
                    "body": "pre-reg message"
                }
            }
        }),
    )
    .await;
    let m2_resp = read_ndjson(&mut reader2, Duration::from_secs(3)).await;
    let m2_id = unwrap_tool_call_result(&m2_resp["result"]).unwrap()["message"]["id"]
        .as_i64()
        .unwrap();

    clock.advance_secs(30);
    write_ndjson(
        &mut tx2,
        &json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": { "name": "query", "arguments": { "view": "sessions" } }
        }),
    )
    .await;
    let _ = read_ndjson(&mut reader2, Duration::from_secs(3)).await;

    clock.advance_secs(15);
    let _ = client
        .wait_for_message(&agentelegraph::protocol::http::WaitForMessageParams {
            session_id: Some("bob".to_owned()),
            session_secret: Some(bob_secret),
            timeout_seconds: Some(0),
            ..agentelegraph::protocol::http::WaitForMessageParams::default()
        })
        .await
        .unwrap();

    // Restart broker2 -> broker3 and clear `mcp_sessions` so proxy runs internal `query` +
    // `register` with `X-Agentelegraph-Internal-Rebind: 1` without consuming m2's resolution!
    broker2.stop().await;
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute("DELETE FROM mcp_sessions", []).unwrap();
    }
    let broker3 = start_broker_on(addr).await;

    write_ndjson(
        &mut tx2,
        &json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": { "name": "query", "arguments": { "view": "sessions" } }
        }),
    )
    .await;
    let q_after_restart = read_ndjson(&mut reader2, Duration::from_secs(5)).await;
    let q_payload = unwrap_tool_call_result(&q_after_restart["result"]).unwrap();
    let resolved2 = q_payload["caller_awareness"]["resolved_outbound"]
        .as_array()
        .expect("HTTP-pre-registered mcp-proxy rebind (query + register) must preserve resolved_outbound");
    assert_eq!(resolved2.len(), 1);
    assert_eq!(resolved2[0]["message_id"], m2_id);
    assert_eq!(resolved2[0]["state"], "delivered");
    assert_eq!(resolved2[0]["waited_seconds"], 45);
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let rebound_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM mcp_sessions WHERE bound_session_id = 'alice-pre'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            rebound_count, 1,
            "expected HTTP-pre-registered rebind_session_on_mcp to bind a fresh mcp_sessions row"
        );
    }

    drop(tx2);
    proxy_task2.await.unwrap().unwrap();
    broker3.stop().await;
}
