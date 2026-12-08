use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;

use crate::cli::{CANARY_PARK_TOOL, CANARY_PING_TOOL, MCP_PROTOCOL_VERSION, ProbeKind};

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
        Self {
            mode,
            session_id: format!("canary-{}-{}", mode.as_str(), std::process::id()),
            tools_list_delay_ms,
            release: CancellationToken::new(),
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
        ProbeKind::ExitHang => json!([{
            "name": CANARY_PARK_TOOL,
            "description": "Canary background wait tool that parks indefinitely until cancelled or released.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "label": { "type": "string" }
                }
            }
        }]),
        ProbeKind::Turn1McpRace | ProbeKind::PreToolUseUpdatedInput => json!([{
            "name": CANARY_PING_TOOL,
            "description": "Canary ping tool used to verify turn-1 MCP tool availability and PreToolUse updatedInput mutations.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "token": { "type": "string" }
                }
            }
        }]),
        ProbeKind::HookConversationServiceEnv => json!([]),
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

async fn handle_mcp_delete(State(state): State<Arc<MockMcpState>>) -> impl IntoResponse {
    state.delete_mcp_seen.store(true, Ordering::SeqCst);
    state.release.cancel();
    (
        StatusCode::OK,
        session_headers(&state.session_id),
        Json(json!({ "ok": true })),
    )
}

async fn handle_mcp_post(
    State(state): State<Arc<MockMcpState>>,
    Json(payload): Json<Value>,
) -> Response {
    let headers = session_headers(&state.session_id);
    let method = payload.get("method").and_then(Value::as_str).unwrap_or("");
    let req_id = payload.get("id").cloned();

    match method {
        "initialize" => (
            StatusCode::OK,
            headers,
            Json(json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "agy-workaround-canary",
                        "version": "0.1.0"
                    }
                }
            })),
        )
            .into_response(),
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
            .route("/mcp", post(handle_mcp_post).delete(handle_mcp_delete))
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[tokio::test]
    async fn mock_exit_hang_server_unblocks_on_delete_mcp() {
        let server = RunningMockServer::start(ProbeKind::ExitHang, 0)
            .await
            .expect("start mock server");
        let base = format!("http://127.0.0.1:{}", server.port);
        let client = reqwest::Client::new();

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
        let client = reqwest::Client::new();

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
}
