use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures_util::stream;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;

use crate::cli::{
    CANARY_PARK_TOOL, CANARY_PING_TOOL, CANARY_PUSH_SETUP_TOKEN, MCP_PROTOCOL_VERSION, ProbeKind,
};

/// Snapshot of MCP cancellation and disconnect signals recorded by the mock server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct CancelSignals {
    pub(crate) cancel_notification_seen: bool,
    pub(crate) delete_mcp_seen: bool,
    pub(crate) stream_closed_by_client: bool,
}

impl CancelSignals {
    pub(crate) const fn any(self) -> bool {
        self.cancel_notification_seen || self.delete_mcp_seen || self.stream_closed_by_client
    }
}

pub(crate) struct MockMcpState {
    mode: ProbeKind,
    session_id: String,
    tools_list_delay_ms: u64,
    release: CancellationToken,
    sse_tx: broadcast::Sender<String>,
    pub(crate) initialize_seen: AtomicBool,
    pub(crate) initialize_capabilities: Mutex<Option<Value>>,
    pub(crate) sse_connected: AtomicBool,
    pub(crate) push_emitted: AtomicBool,
    pub(crate) post_push_request_seen: AtomicBool,
    pub(crate) tools_list_requested: AtomicBool,
    pub(crate) parked_tool_called: AtomicBool,
    pub(crate) ping_tool_called: AtomicBool,
    pub(crate) last_ping_token: Mutex<Option<String>>,
    pub(crate) cancel_notification_seen: AtomicBool,
    pub(crate) delete_mcp_seen: AtomicBool,
    pub(crate) stream_closed_by_client: AtomicBool,
}

impl MockMcpState {
    fn new(mode: ProbeKind, tools_list_delay_ms: u64) -> Self {
        let (sse_tx, _) = broadcast::channel(16);
        Self {
            mode,
            session_id: format!("canary-{}-{}", mode.as_str(), std::process::id()),
            tools_list_delay_ms,
            release: CancellationToken::new(),
            sse_tx,
            initialize_seen: AtomicBool::new(false),
            initialize_capabilities: Mutex::new(None),
            sse_connected: AtomicBool::new(false),
            push_emitted: AtomicBool::new(false),
            post_push_request_seen: AtomicBool::new(false),
            tools_list_requested: AtomicBool::new(false),
            parked_tool_called: AtomicBool::new(false),
            ping_tool_called: AtomicBool::new(false),
            last_ping_token: Mutex::new(None),
            cancel_notification_seen: AtomicBool::new(false),
            delete_mcp_seen: AtomicBool::new(false),
            stream_closed_by_client: AtomicBool::new(false),
        }
    }

    pub(crate) fn cancel_signals(&self) -> CancelSignals {
        CancelSignals {
            cancel_notification_seen: self.cancel_notification_seen.load(Ordering::SeqCst),
            delete_mcp_seen: self.delete_mcp_seen.load(Ordering::SeqCst),
            stream_closed_by_client: self.stream_closed_by_client.load(Ordering::SeqCst),
        }
    }

    pub(crate) fn initialize_capabilities(&self) -> Option<Value> {
        self.initialize_capabilities
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
    }

    pub(crate) fn emit_push_notification(&self, payload: &Value) -> usize {
        self.push_emitted.store(true, Ordering::SeqCst);
        self.sse_tx.send(payload.to_string()).unwrap_or(0)
    }
}

struct StreamCloseGuard {
    state: Arc<MockMcpState>,
    completed: bool,
}

impl Drop for StreamCloseGuard {
    fn drop(&mut self) {
        if !self.completed {
            self.state
                .stream_closed_by_client
                .store(true, Ordering::SeqCst);
        }
    }
}

fn tool_definitions_json(mode: ProbeKind) -> Value {
    match mode {
        ProbeKind::ExitHang | ProbeKind::StdioBackgroundHints => json!([{
            "name": CANARY_PARK_TOOL,
            "description": "Canary background wait tool that parks indefinitely until cancelled or released.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "label": { "type": "string" }
                }
            }
        }]),
        ProbeKind::Turn1McpRace
        | ProbeKind::PreToolUseOverwrite
        | ProbeKind::McpPushChannelCapability => json!([{
            "name": CANARY_PING_TOOL,
            "description": "Canary ping tool used to verify turn-1 MCP tool availability, PreToolUse overwrite mutations, and push-channel session setup.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "token": { "type": "string" }
                }
            }
        }]),
        ProbeKind::HookConversationServiceEnv
        | ProbeKind::HookUserMarkdown
        | ProbeKind::PreInvocationTerminateUserMarkdown
        | ProbeKind::SidecarAgentapiAvailability => json!([]),
    }
}

fn session_headers(session_id: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    if let Ok(val) = HeaderValue::from_str(session_id) {
        headers.insert("mcp-session-id", val);
    }
    headers
}

async fn handle_healthz(State(state): State<Arc<MockMcpState>>) -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "mode": state.mode.as_str(), "session_id": state.session_id })),
    )
}

async fn handle_mcp_get(State(state): State<Arc<MockMcpState>>) -> Response {
    state.sse_connected.store(true, Ordering::SeqCst);
    let rx = state.sse_tx.subscribe();
    let release = state.release.clone();
    let event_stream = stream::unfold((rx, release), |(mut rx, release)| async move {
        loop {
            tokio::select! {
                () = release.cancelled() => return None,
                recv = rx.recv() => match recv {
                    Ok(payload) => {
                        let event = Event::default().data(payload);
                        return Some((Ok::<Event, Infallible>(event), (rx, release)));
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        }
    });

    (
        session_headers(&state.session_id),
        Sse::new(event_stream).keep_alive(KeepAlive::default()),
    )
        .into_response()
}

async fn handle_mcp_delete(State(state): State<Arc<MockMcpState>>) -> impl IntoResponse {
    state.delete_mcp_seen.store(true, Ordering::SeqCst);
    state.release.cancel();
    (
        StatusCode::OK,
        session_headers(&state.session_id),
        Json(json!({ "ok": true })),
    )
}

/// Returns `true` when an MCP POST payload received after a server-initiated
/// push notification represents genuine post-push activity rather than
/// keepalive, cancellation, or initial turn-1 setup traffic.
pub(crate) fn is_post_push_wake_request(payload: &Value) -> bool {
    let method = payload.get("method").and_then(Value::as_str).unwrap_or("");
    if matches!(
        method,
        "initialize"
            | "notifications/initialized"
            | "notifications/cancelled"
            | "ping"
            | "tools/list"
    ) {
        return false;
    }
    if method == "tools/call" {
        let params = payload.get("params");
        let tool_name = params
            .and_then(|p| p.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let token = params
            .and_then(|p| p.get("arguments"))
            .and_then(|a| a.get("token"))
            .and_then(Value::as_str);
        if tool_name == CANARY_PING_TOOL && token == Some(CANARY_PUSH_SETUP_TOKEN) {
            return false;
        }
    }
    true
}

async fn handle_mcp_post(
    State(state): State<Arc<MockMcpState>>,
    Json(payload): Json<Value>,
) -> Response {
    let headers = session_headers(&state.session_id);
    let method = payload.get("method").and_then(Value::as_str).unwrap_or("");
    let req_id = payload.get("id").cloned();

    if state.push_emitted.load(Ordering::SeqCst) && is_post_push_wake_request(&payload) {
        state.post_push_request_seen.store(true, Ordering::SeqCst);
    }

    match method {
        "initialize" => {
            state.initialize_seen.store(true, Ordering::SeqCst);
            let client_caps = payload
                .get("params")
                .and_then(|p| p.get("capabilities"))
                .cloned();
            if let Ok(mut guard) = state.initialize_capabilities.lock() {
                *guard = client_caps;
            }
            let server_caps = if state.mode == ProbeKind::McpPushChannelCapability {
                json!({ "tools": {}, "experimental": { "claude/channel": {} } })
            } else {
                json!({ "tools": {} })
            };
            (
                StatusCode::OK,
                headers,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "protocolVersion": MCP_PROTOCOL_VERSION,
                        "capabilities": server_caps,
                        "serverInfo": {
                            "name": "agy-workaround-canary",
                            "version": "0.1.0"
                        }
                    }
                })),
            )
                .into_response()
        }
        "notifications/initialized" => (StatusCode::ACCEPTED, headers).into_response(),
        "notifications/cancelled" => {
            state.cancel_notification_seen.store(true, Ordering::SeqCst);
            state.release.cancel();
            (StatusCode::ACCEPTED, headers).into_response()
        }
        "ping" => (
            StatusCode::OK,
            headers,
            Json(json!({ "jsonrpc": "2.0", "id": req_id, "result": {} })),
        )
            .into_response(),
        "tools/list" => {
            state.tools_list_requested.store(true, Ordering::SeqCst);
            if state.tools_list_delay_ms > 0 {
                sleep(Duration::from_millis(state.tools_list_delay_ms)).await;
            }
            (
                StatusCode::OK,
                headers,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": { "tools": tool_definitions_json(state.mode) }
                })),
            )
                .into_response()
        }
        "tools/call" => {
            let params = payload.get("params");
            let tool_name = params
                .and_then(|p| p.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let token = params
                .and_then(|p| p.get("arguments"))
                .and_then(|a| a.get("token"))
                .and_then(Value::as_str)
                .unwrap_or("ok");

            if tool_name == CANARY_PARK_TOOL {
                state.parked_tool_called.store(true, Ordering::SeqCst);
                let mut guard = StreamCloseGuard {
                    state: Arc::clone(&state),
                    completed: false,
                };
                state.release.cancelled().await;
                guard.completed = true;
                return (
                    StatusCode::OK,
                    headers,
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "content": [{ "type": "text", "text": "CANARY_PARK_RELEASED" }]
                        }
                    })),
                )
                    .into_response();
            }

            if tool_name == CANARY_PING_TOOL {
                if let Ok(mut guard) = state.last_ping_token.lock() {
                    *guard = Some(token.to_owned());
                }
                state.ping_tool_called.store(true, Ordering::SeqCst);
                return (
                    StatusCode::OK,
                    headers,
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "content": [{ "type": "text", "text": format!("CANARY_PING_OK token={token}") }]
                        }
                    })),
                )
                    .into_response();
            }

            (
                StatusCode::OK,
                headers,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": { "code": -32601, "message": format!("unknown tool: {tool_name}") }
                })),
            )
                .into_response()
        }
        _ if req_id.is_none() => (StatusCode::ACCEPTED, headers).into_response(),
        _ => (
            StatusCode::OK,
            headers,
            Json(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": { "code": -32601, "message": format!("method not found: {method}") }
            })),
        )
            .into_response(),
    }
}

pub(crate) struct RunningMockServer {
    pub(crate) port: u16,
    pub(crate) state: Arc<MockMcpState>,
    shutdown: CancellationToken,
    handle: tokio::task::JoinHandle<()>,
}

impl RunningMockServer {
    pub(crate) async fn start(mode: ProbeKind, tools_list_delay_ms: u64) -> Result<Self, String> {
        let state = Arc::new(MockMcpState::new(mode, tools_list_delay_ms));
        let router = Router::new()
            .route("/healthz", get(handle_healthz))
            .route(
                "/mcp",
                get(handle_mcp_get)
                    .post(handle_mcp_post)
                    .delete(handle_mcp_delete),
            )
            .with_state(Arc::clone(&state));

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|err| format!("failed to bind mock MCP server: {err}"))?;
        let port = listener
            .local_addr()
            .map_err(|err| format!("failed to read mock MCP server local addr: {err}"))?
            .port();

        let shutdown = CancellationToken::new();
        let shutdown_signal = shutdown.clone();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    shutdown_signal.cancelled().await;
                })
                .await;
        });

        Ok(Self {
            port,
            state,
            shutdown,
            handle,
        })
    }

    pub(crate) async fn stop(self) {
        self.state.release.cancel();
        self.shutdown.cancel();
        let _ = self.handle.await;
    }
}

fn append_stdio_event(log_path: Option<&std::path::Path>, event: &str) {
    let Some(path) = log_path else {
        return;
    };
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{event}");
        let _ = file.flush();
    }
}

/// Runs a minimal newline-delimited JSON-RPC 2.0 stdio MCP server for the
/// `stdio-background-hints` probe, parking `canary_park` until cancelled or
/// stdin EOF while recording lifecycle signals to `log_path`.
pub(crate) fn run_internal_stdio_mock_server(
    log_path: Option<&std::path::Path>,
) -> std::process::ExitCode {
    use std::io::{BufRead, Write};

    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let mut parked_request_id: Option<Value> = None;

    for line_res in stdin.lock().lines() {
        let Ok(line) = line_res else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(payload) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let method = payload.get("method").and_then(Value::as_str).unwrap_or("");
        let req_id = payload.get("id").cloned();

        let response: Option<Value> = match method {
            "initialize" => {
                append_stdio_event(log_path, "initialize=1");
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "protocolVersion": MCP_PROTOCOL_VERSION,
                        "capabilities": { "tools": {} },
                        "serverInfo": {
                            "name": "agy-workaround-canary-stdio",
                            "version": "0.1.0"
                        }
                    }
                }))
            }
            "notifications/initialized" => None,
            "notifications/cancelled" => {
                append_stdio_event(log_path, "cancel_notification_seen=1");
                parked_request_id.take().map(|parked_id| {
                    json!({
                        "jsonrpc": "2.0",
                        "id": parked_id,
                        "result": {
                            "content": [{ "type": "text", "text": "CANARY_PARK_RELEASED" }]
                        }
                    })
                })
            }
            "ping" => Some(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {}
            })),
            "tools/list" => {
                append_stdio_event(log_path, "tools_list=1");
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": { "tools": tool_definitions_json(ProbeKind::StdioBackgroundHints) }
                }))
            }
            "tools/call" => {
                let tool_name = payload
                    .get("params")
                    .and_then(|p| p.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if tool_name == CANARY_PARK_TOOL {
                    append_stdio_event(log_path, "parked_tool_called=1");
                    parked_request_id = req_id;
                    None
                } else {
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "error": {
                            "code": -32601,
                            "message": format!("unknown tool: {tool_name}")
                        }
                    }))
                }
            }
            _ if req_id.is_none() => None,
            _ => Some(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {
                    "code": -32601,
                    "message": format!("method not found: {method}")
                }
            })),
        };

        if let Some(reply) = response
            && let Ok(serialized) = serde_json::to_string(&reply)
        {
            let _ = writeln!(out, "{serialized}");
            let _ = out.flush();
        }
    }

    append_stdio_event(log_path, "stdin_eof_seen=1");
    std::process::ExitCode::SUCCESS
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn localhost_client() -> reqwest::Client {
        reqwest::Client::builder().no_proxy().build().unwrap()
    }

    #[tokio::test]
    async fn mock_exit_hang_server_unblocks_on_delete_mcp() {
        let server = RunningMockServer::start(ProbeKind::ExitHang, 0)
            .await
            .expect("start mock server");
        let base = format!("http://127.0.0.1:{}", server.port);
        let client = localhost_client();

        let init: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            init["result"]["serverInfo"]["name"],
            "agy-workaround-canary"
        );

        let list: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(list["result"]["tools"][0]["name"], CANARY_PARK_TOOL);

        let park_client = client.clone();
        let park_url = format!("{base}/mcp");
        let park_task = tokio::spawn(async move {
            park_client
                .post(park_url)
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "tools/call",
                    "params": { "name": CANARY_PARK_TOOL, "arguments": { "label": "unit" } }
                }))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        });

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && !server.state.parked_tool_called.load(Ordering::SeqCst) {
            sleep(Duration::from_millis(20)).await;
        }
        assert!(server.state.parked_tool_called.load(Ordering::SeqCst));

        let del_resp = client.delete(format!("{base}/mcp")).send().await.unwrap();
        assert_eq!(del_resp.status(), StatusCode::OK);

        let park_val = park_task.await.unwrap();
        assert_eq!(
            park_val["result"]["content"][0]["text"],
            "CANARY_PARK_RELEASED"
        );
        assert!(server.state.delete_mcp_seen.load(Ordering::SeqCst));

        server.stop().await;
    }

    #[tokio::test]
    async fn mock_turn1_race_server_delays_tools_list_and_handles_ping() {
        let server = RunningMockServer::start(ProbeKind::Turn1McpRace, 80)
            .await
            .expect("start mock server");
        let base = format!("http://127.0.0.1:{}", server.port);
        let client = localhost_client();

        let started = Instant::now();
        let list: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(started.elapsed() >= Duration::from_millis(70));
        assert_eq!(list["result"]["tools"][0]["name"], CANARY_PING_TOOL);

        let ping: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": CANARY_PING_TOOL, "arguments": { "token": "unit" } }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            ping["result"]["content"][0]["text"],
            "CANARY_PING_OK token=unit"
        );
        assert!(server.state.tools_list_requested.load(Ordering::SeqCst));
        assert!(server.state.ping_tool_called.load(Ordering::SeqCst));

        server.stop().await;
    }

    #[tokio::test]
    async fn mock_push_channel_server_captures_capabilities_and_streams_sse() {
        use futures_util::StreamExt;

        let server = RunningMockServer::start(ProbeKind::McpPushChannelCapability, 0)
            .await
            .expect("start mock server");
        let base = format!("http://127.0.0.1:{}", server.port);
        let client = localhost_client();

        let init: Value = client
            .post(format!("{base}/mcp"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "capabilities": {
                        "experimental": {
                            "antigravity/channel": {}
                        }
                    }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            init["result"]["serverInfo"]["name"],
            "agy-workaround-canary"
        );
        assert!(server.state.initialize_seen.load(Ordering::SeqCst));
        assert_eq!(
            server.state.initialize_capabilities(),
            Some(json!({ "experimental": { "antigravity/channel": {} } }))
        );

        let sse_resp = client
            .get(format!("{base}/mcp"))
            .header("accept", "text/event-stream")
            .send()
            .await
            .unwrap();
        assert_eq!(sse_resp.status(), StatusCode::OK);
        let mut sse_stream = sse_resp.bytes_stream();

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && !server.state.sse_connected.load(Ordering::SeqCst) {
            sleep(Duration::from_millis(10)).await;
        }
        assert!(server.state.sse_connected.load(Ordering::SeqCst));

        let delivered = server.state.emit_push_notification(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/agentelegraph/canary_push",
            "params": { "marker": "CANARY_MCP_PUSH_RECEIVED" }
        }));
        assert_eq!(delivered, 1);

        let chunk = tokio::time::timeout(Duration::from_secs(2), sse_stream.next())
            .await
            .expect("sse chunk timeout")
            .expect("sse stream open")
            .expect("sse bytes");
        let text = String::from_utf8_lossy(&chunk);
        assert!(text.contains("CANARY_MCP_PUSH_RECEIVED"));

        // Delayed turn-1 setup traffic after push emission must not flip post_push_request_seen.
        for setup_payload in [
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": CANARY_PING_TOOL,
                    "arguments": { "token": CANARY_PUSH_SETUP_TOKEN }
                }
            }),
        ] {
            let resp = client
                .post(format!("{base}/mcp"))
                .json(&setup_payload)
                .send()
                .await
                .unwrap();
            assert!(resp.status().is_success());
        }
        assert!(!server.state.post_push_request_seen.load(Ordering::SeqCst));

        // A genuinely new post-push tool call flips post_push_request_seen.
        let wake_resp = client
            .post(format!("{base}/mcp"))
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": CANARY_PING_TOOL,
                    "arguments": { "token": "post-push-wake" }
                }
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(wake_resp.status(), StatusCode::OK);
        assert!(server.state.post_push_request_seen.load(Ordering::SeqCst));

        server.stop().await;
    }

    #[test]
    fn post_push_wake_request_filter_excludes_setup_and_keepalive_traffic() {
        assert!(!is_post_push_wake_request(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {}
        })));
        assert!(!is_post_push_wake_request(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        })));
        assert!(!is_post_push_wake_request(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled"
        })));
        assert!(!is_post_push_wake_request(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "ping"
        })));
        assert!(!is_post_push_wake_request(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/list",
            "params": {}
        })));
        assert!(!is_post_push_wake_request(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": CANARY_PING_TOOL,
                "arguments": { "token": CANARY_PUSH_SETUP_TOKEN }
            }
        })));
        assert!(is_post_push_wake_request(&json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": CANARY_PING_TOOL,
                "arguments": { "token": "wake-reply" }
            }
        })));
        assert!(is_post_push_wake_request(&json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "resources/list",
            "params": {}
        })));
    }
}
