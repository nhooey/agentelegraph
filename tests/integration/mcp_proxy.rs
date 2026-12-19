#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::Path;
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

use agentelegraph::broker::BrokerService;
use agentelegraph::client::BrokerClient;
use agentelegraph::client::mcp::{McpHttpClient, unwrap_tool_call_result};
use agentelegraph::config::{FlagOverrides, load_config};
use agentelegraph::proxy::state::ProxyRetryPolicy;
use agentelegraph::proxy::{ProxyEndpoint, run_proxy_io};
use agentelegraph::server::{DEFAULT_SSE_KEEP_ALIVE, serve_with_sse_keep_alive};
use agentelegraph::storage::sqlite::SqliteStore;

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_agentelegraph")
}

struct RestartableBroker {
    addr: SocketAddr,
    broker: BrokerService,
    shutdown_tx: Option<oneshot::Sender<()>>,
    handle: tokio::task::JoinHandle<()>,
}

impl RestartableBroker {
    async fn start_in_memory() -> Self {
        Self::start_with_store(
            "127.0.0.1:0".parse().unwrap(),
            SqliteStore::open_in_memory().unwrap(),
            None,
        )
        .await
    }

    async fn start_on(addr: SocketAddr, db_path: &Path) -> Self {
        let flags = FlagOverrides {
            host: Some(addr.ip().to_string()),
            port: Some(if addr.port() == 0 { 7337 } else { addr.port() }),
            db_path: Some(db_path.display().to_string()),
            ..FlagOverrides::default()
        };
        let config = load_config(None, &BTreeMap::new(), &flags).unwrap().config;
        let store = SqliteStore::open(
            db_path,
            config.storage.busy_timeout_ms,
            config.storage.synchronous,
        )
        .unwrap();
        Self::start_with_store(addr, store, Some(config)).await
    }

    async fn start_with_store(
        addr: SocketAddr,
        store: SqliteStore,
        config_override: Option<agentelegraph::config::AppConfig>,
    ) -> Self {
        let config = config_override.unwrap_or_else(|| {
            let flags = FlagOverrides {
                host: Some(addr.ip().to_string()),
                port: Some(if addr.port() == 0 { 7337 } else { addr.port() }),
                ..FlagOverrides::default()
            };
            load_config(None, &BTreeMap::new(), &flags).unwrap().config
        });
        let broker = BrokerService::with_display_format(
            Box::new(store),
            config.sessions.clone(),
            config.display.clone(),
        );

        let listener = TcpListener::bind(addr).await.unwrap();
        let bound_addr = listener.local_addr().unwrap();
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let broker_for_serve = broker.clone();

        let handle = tokio::spawn(async move {
            serve_with_sse_keep_alive(
                listener,
                broker_for_serve,
                &config,
                Some(DEFAULT_SSE_KEEP_ALIVE),
                async {
                    let _ = shutdown_rx.await;
                },
            )
            .await
            .unwrap();
        });

        let client = BrokerClient::from_socket_addr(bound_addr, Duration::from_secs(2)).unwrap();
        client
            .wait_for_healthz(Duration::from_secs(3))
            .await
            .unwrap();

        Self {
            addr: bound_addr,
            broker,
            shutdown_tx: Some(shutdown_tx),
            handle,
        }
    }

    async fn stop(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        let _ = tokio::time::timeout(Duration::from_secs(3), self.handle).await;
    }
}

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
                "name": "wait_for_message",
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
        "send_message",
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

    // Small settle so GET /mcp SSE listener is ready to receive pushes.
    tokio::time::sleep(Duration::from_millis(100)).await;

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
            "send_message",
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
                "name": "wait_for_message",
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
                "name": "wait_for_message",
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
                    if method == "tools/call"
                        && parsed["params"]["name"].as_str() == Some("send_message")
                    {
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
                "name": "send_message",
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
                "name": "wait_for_message",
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
                        && parsed["params"]["name"].as_str() == Some("send_message");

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
                "name": "send_message",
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
        .call_tool("wait_for_message", json!({ "timeout_seconds": 0 }))
        .await
        .unwrap();
    assert_eq!(drained["messages"].as_array().unwrap().len(), 1);
    assert_eq!(drained["messages"][0]["id"], send_payload["message"]["id"]);

    drop(client_to_proxy);
    proxy_task.await.unwrap().unwrap();
    fault_server.abort();
    broker.stop().await;
}
