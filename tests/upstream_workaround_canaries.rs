#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! Upstream-workaround retirement canaries.
//!
//! Each test constructs a bare upstream component **without** `agentelegraph`'s
//! workaround and asserts that the upstream bug still reproduces. When an
//! upstream dependency upgrade fixes the bug, the corresponding canary fails
//! with a message naming the exact workaround symbols and files to delete.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::Router;
use futures_util::StreamExt;
use reqwest::{Client, StatusCode};
use rmcp::model::{
    CallToolRequestParams, CallToolResult, ContentBlock, Implementation, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerInfo, Tool, ToolsCapability,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::transport::streamable_http_server::session::local::{LocalSessionManager, SessionConfig};
use rmcp::transport::streamable_http_server::tower::{
    StreamableHttpServerConfig, StreamableHttpService,
};
use rmcp::{ErrorData as McpError, ServerHandler};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::{Notify, oneshot};
use tokio_util::sync::CancellationToken;

/// Minimal `rmcp::ServerHandler` with a single `park` tool that signals entry
/// and blocks until either `RequestContext::ct` or `release` is cancelled.
#[derive(Clone)]
struct CanaryHandler {
    entered: Arc<Notify>,
    ct_cancelled: Arc<AtomicBool>,
    ct_cancelled_notify: Arc<Notify>,
    release: CancellationToken,
}

impl CanaryHandler {
    fn new(
        entered: Arc<Notify>,
        ct_cancelled: Arc<AtomicBool>,
        ct_cancelled_notify: Arc<Notify>,
        release: CancellationToken,
    ) -> Self {
        Self {
            entered,
            ct_cancelled,
            ct_cancelled_notify,
            release,
        }
    }
}

impl ServerHandler for CanaryHandler {
    fn get_info(&self) -> ServerInfo {
        let mut capabilities = ServerCapabilities::default();
        capabilities.tools = Some(ToolsCapability::default());
        let mut info = ServerInfo::new(capabilities);
        info.server_info = Implementation::new("upstream-canary", "0.0.0");
        info
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<ListToolsResult, McpError>> + Send + '_ {
        let tool = Tool::new("park", "Blocks until cancelled", serde_json::Map::new());
        std::future::ready(Ok(ListToolsResult::with_all_items(vec![tool])))
    }

    fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<CallToolResult, McpError>> + Send + '_ {
        let entered = Arc::clone(&self.entered);
        let ct_cancelled = Arc::clone(&self.ct_cancelled);
        let ct_cancelled_notify = Arc::clone(&self.ct_cancelled_notify);
        let release = self.release.clone();
        async move {
            if request.name.as_ref() != "park" {
                return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                    "unknown tool: {}",
                    request.name
                ))]));
            }

            entered.notify_waiters();
            tokio::select! {
                biased;
                () = context.ct.cancelled() => {
                    ct_cancelled.store(true, Ordering::SeqCst);
                    ct_cancelled_notify.notify_waiters();
                    Ok(CallToolResult::success(vec![ContentBlock::text("ct-cancelled")]))
                }
                () = release.cancelled() => {
                    Ok(CallToolResult::success(vec![ContentBlock::text("released")]))
                }
            }
        }
    }
}

struct BareRmcpServer {
    mcp_url: String,
    shutdown_tx: Option<oneshot::Sender<()>>,
    handle: tokio::task::JoinHandle<()>,
}

impl BareRmcpServer {
    async fn start(
        handler: CanaryHandler,
        session_keep_alive: Option<Duration>,
        sse_keep_alive: Option<Duration>,
    ) -> Self {
        let mut session_config = SessionConfig::default();
        session_config.keep_alive = session_keep_alive;
        let mut session_manager = LocalSessionManager::default();
        session_manager.session_config = session_config;

        let service = StreamableHttpService::new(
            move || Ok(handler.clone()),
            Arc::new(session_manager),
            StreamableHttpServerConfig::default().with_sse_keep_alive(sse_keep_alive),
        );
        let app = Router::new().nest("/mcp", Router::new().fallback_service(service));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = shutdown_rx.await;
                })
                .await;
        });

        Self {
            mcp_url: format!("http://{addr}/mcp"),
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

async fn initialize_session(http: &Client, mcp_url: &str) -> String {
    let init_resp = http
        .post(mcp_url)
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {
                    "name": "canary-client",
                    "version": "1.0.0"
                }
            }
        }))
        .send()
        .await
        .unwrap();
    assert!(
        init_resp.status().is_success(),
        "initialize failed with HTTP {}",
        init_resp.status()
    );

    let session_id = init_resp
        .headers()
        .get("mcp-session-id")
        .expect("rmcp must return Mcp-Session-Id on initialize")
        .to_str()
        .unwrap()
        .to_owned();
    let _ = init_resp.text().await.unwrap();

    let notif_resp = http
        .post(mcp_url)
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .header("Mcp-Session-Id", &session_id)
        .json(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .send()
        .await
        .unwrap();
    assert!(
        notif_resp.status().is_success(),
        "notifications/initialized failed with HTTP {}",
        notif_resp.status()
    );

    session_id
}

/// Canary for `rmcp` 2.1.0 (`modelcontextprotocol/rust-sdk#1584`):
/// `LocalSessionWorker` fires `WorkerQuitReason::IdleTimeout` after
/// `SessionConfig::keep_alive` even while an active `GET /mcp` SSE stream is
/// open and flushing `sse_keep_alive` comment frames, closing the stream and
/// evicting the session (`404 Not Found` on reconnect).
///
/// When this canary fails (the stream stays open or reconnect returns `200 OK`)
/// AND `canary_rmcp_local_session_idle_timeout_kills_inflight_post_call_tool`
/// also fails, retire `session_config.keep_alive = None` in
/// `src/server/http.rs` (`build_session_manager`).
#[tokio::test]
async fn canary_rmcp_local_session_idle_timeout_kills_active_get_sse_stream() {
    let release = CancellationToken::new();
    let handler = CanaryHandler::new(
        Arc::new(Notify::new()),
        Arc::new(AtomicBool::new(false)),
        Arc::new(Notify::new()),
        release.clone(),
    );
    let server = BareRmcpServer::start(
        handler,
        Some(Duration::from_millis(300)),
        Some(Duration::from_millis(50)),
    )
    .await;

    let http = Client::builder().no_proxy().build().unwrap();
    let session_id = initialize_session(&http, &server.mcp_url).await;

    let sse_resp = http
        .get(&server.mcp_url)
        .header("Accept", "text/event-stream")
        .header("Mcp-Session-Id", &session_id)
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);

    let mut stream = sse_resp.bytes_stream();
    let mut saw_keep_alive = false;
    let stream_closed = tokio::time::timeout(Duration::from_millis(1200), async {
        let mut buf = String::new();
        while let Some(chunk) = stream.next().await {
            let Ok(bytes) = chunk else {
                break;
            };
            buf.push_str(&String::from_utf8_lossy(&bytes));
            if buf.lines().any(|line| line.starts_with(':')) {
                saw_keep_alive = true;
            }
        }
    })
    .await
    .is_ok();

    assert!(
        saw_keep_alive,
        "expected rmcp GET /mcp SSE stream to emit at least one keep-alive comment frame"
    );
    assert!(
        stream_closed,
        "UPSTREAM FIX DETECTED (modelcontextprotocol/rust-sdk#1584): rmcp kept an active \
         GET /mcp SSE stream open past SessionConfig::keep_alive (300ms). Verify whether \
         `session_config.keep_alive = None` in `src/server/http.rs` (`build_session_manager`) \
         can now be retired."
    );

    // Poll until `spawn_session_worker` finishes removing the evicted session from the map.
    let evict_deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    let reconnect_status = loop {
        let reconnect = http
            .get(&server.mcp_url)
            .header("Accept", "text/event-stream")
            .header("Mcp-Session-Id", &session_id)
            .send()
            .await
            .unwrap();
        let status = reconnect.status();
        if status != StatusCode::OK || tokio::time::Instant::now() >= evict_deadline {
            break status;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert_ne!(
        reconnect_status,
        StatusCode::OK,
        "UPSTREAM FIX DETECTED (modelcontextprotocol/rust-sdk#1584): rmcp kept session alive \
         (200 OK on reconnect) past SessionConfig::keep_alive. Retire \
         `session_config.keep_alive = None` in `src/server/http.rs` (`build_session_manager`)."
    );
    assert_eq!(
        reconnect_status,
        StatusCode::NOT_FOUND,
        "expected 404 Not Found after rmcp LocalSessionWorker IdleTimeout, got HTTP {reconnect_status}"
    );

    release.cancel();
    server.stop().await;
}

/// Canary for `rmcp` 2.1.0 (`modelcontextprotocol/rust-sdk#1535` / `#1584`):
/// `LocalSessionWorker` fires `WorkerQuitReason::IdleTimeout` after
/// `SessionConfig::keep_alive` even while a long-running `POST /mcp`
/// `tools/call` handler (like `wait_for_message(timeout_seconds: -1)`) is
/// parked in flight and emitting `sse_keep_alive` comment frames, dropping the
/// stream without a JSON-RPC response and evicting the session (`404 Not Found`).
///
/// When BOTH this canary and
/// `canary_rmcp_local_session_idle_timeout_kills_active_get_sse_stream` fail,
/// retire `session_config.keep_alive = None` in `src/server/http.rs`
/// (`build_session_manager`).
#[tokio::test]
async fn canary_rmcp_local_session_idle_timeout_kills_inflight_post_call_tool() {
    let entered = Arc::new(Notify::new());
    let release = CancellationToken::new();
    let handler = CanaryHandler::new(
        Arc::clone(&entered),
        Arc::new(AtomicBool::new(false)),
        Arc::new(Notify::new()),
        release.clone(),
    );
    let server = BareRmcpServer::start(
        handler,
        Some(Duration::from_millis(300)),
        Some(Duration::from_millis(50)),
    )
    .await;

    let http = Client::builder().no_proxy().build().unwrap();
    let session_id = initialize_session(&http, &server.mcp_url).await;

    let entered_wait = entered.notified();
    let call_resp = http
        .post(&server.mcp_url)
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .header("Mcp-Session-Id", &session_id)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "park",
                "arguments": {}
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(call_resp.status(), StatusCode::OK);
    tokio::time::timeout(Duration::from_secs(1), entered_wait)
        .await
        .expect("park tool handler must enter");

    let mut stream = call_resp.bytes_stream();
    let mut saw_keep_alive = false;
    let mut saw_jsonrpc_result = false;
    let stream_closed = tokio::time::timeout(Duration::from_millis(1200), async {
        let mut buf = String::new();
        while let Some(chunk) = stream.next().await {
            let Ok(bytes) = chunk else {
                break;
            };
            buf.push_str(&String::from_utf8_lossy(&bytes));
            for line in buf.lines() {
                if line.starts_with(':') {
                    saw_keep_alive = true;
                }
                if let Some(data) = line.strip_prefix("data:")
                    && let Ok(parsed) = serde_json::from_str::<Value>(data.trim())
                    && parsed.get("result").is_some()
                {
                    saw_jsonrpc_result = true;
                }
            }
        }
    })
    .await
    .is_ok();

    assert!(
        saw_keep_alive,
        "expected rmcp POST /mcp SSE stream to emit at least one keep-alive comment frame"
    );
    assert!(
        stream_closed && !saw_jsonrpc_result,
        "UPSTREAM FIX DETECTED (modelcontextprotocol/rust-sdk#1535/#1584): rmcp kept an \
         in-flight POST /mcp tools/call stream open past SessionConfig::keep_alive (300ms). \
         Check `canary_rmcp_local_session_idle_timeout_kills_active_get_sse_stream` as well; \
         if both fail, retire `session_config.keep_alive = None` in `src/server/http.rs` \
         (`build_session_manager`)."
    );

    let follow_up = http
        .post(&server.mcp_url)
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .header("Mcp-Session-Id", &session_id)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/list",
            "params": {}
        }))
        .send()
        .await
        .unwrap();
    assert!(
        matches!(
            follow_up.status(),
            StatusCode::NOT_FOUND | StatusCode::INTERNAL_SERVER_ERROR
        ),
        "UPSTREAM FIX DETECTED (modelcontextprotocol/rust-sdk#1535/#1584): expected 404 Not Found \
         or 500 Internal Server Error after IdleTimeout, got HTTP {}. Check whether \
         `session_config.keep_alive = None` in `src/server/http.rs` (`build_session_manager`) \
         can be retired.",
        follow_up.status()
    );

    release.cancel();
    server.stop().await;
}

/// Canary for `rmcp` 2.1.0:
/// Sending `DELETE /mcp` closes the `LocalSessionWorker` but does **not**
/// cancel `RequestContext::ct` on in-flight `ServerHandler::call_tool` futures,
/// leaving parked `wait_for_message` handlers orphaned in `WakeupHub`.
///
/// When this canary fails (`context.ct` IS cancelled on `DELETE /mcp`), retire
/// `McpSessionCancellations` and `McpSessionCancelGuard` in `src/server/mcp.rs`
/// and the `cancel_waiters_on_mcp_delete` middleware in `src/server/http.rs`.
#[tokio::test]
async fn canary_rmcp_delete_mcp_does_not_cancel_inflight_call_tool_token() {
    let entered = Arc::new(Notify::new());
    let ct_cancelled = Arc::new(AtomicBool::new(false));
    let ct_cancelled_notify = Arc::new(Notify::new());
    let release = CancellationToken::new();
    let handler = CanaryHandler::new(
        Arc::clone(&entered),
        Arc::clone(&ct_cancelled),
        Arc::clone(&ct_cancelled_notify),
        release.clone(),
    );
    let server = BareRmcpServer::start(handler, None, Some(Duration::from_millis(50))).await;

    let http = Client::builder().no_proxy().build().unwrap();
    let session_id = initialize_session(&http, &server.mcp_url).await;

    let entered_wait = entered.notified();
    let call_http = http.clone();
    let call_url = server.mcp_url.clone();
    let call_sid = session_id.clone();
    let call_task = tokio::spawn(async move {
        let _ = call_http
            .post(&call_url)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
            .header("Mcp-Session-Id", &call_sid)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "park",
                    "arguments": {}
                }
            }))
            .send()
            .await;
    });

    tokio::time::timeout(Duration::from_secs(1), entered_wait)
        .await
        .expect("park tool handler must enter before DELETE /mcp");

    let delete_resp = http
        .delete(&server.mcp_url)
        .header("Mcp-Session-Id", &session_id)
        .send()
        .await
        .unwrap();
    assert!(
        delete_resp.status().is_success(),
        "DELETE /mcp failed with HTTP {}",
        delete_resp.status()
    );

    let cancel_observed =
        tokio::time::timeout(Duration::from_millis(250), ct_cancelled_notify.notified())
            .await
            .is_ok();
    assert!(
        !cancel_observed && !ct_cancelled.load(Ordering::SeqCst),
        "UPSTREAM FIX DETECTED (rmcp): DELETE /mcp now cancels RequestContext::ct for in-flight \
         call_tool handlers! Retire `McpSessionCancellations` and `McpSessionCancelGuard` in \
         `src/server/mcp.rs` and `cancel_waiters_on_mcp_delete` in `src/server/http.rs`."
    );

    release.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(1), call_task).await;
    server.stop().await;
}
