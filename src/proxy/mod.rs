//! Zero-LLM stdio-to-Streamable-HTTP MCP reconnect proxy (`agentelegraph mcp-proxy`).
//!
//! Speaks JSON-RPC 2.0 NDJSON over `stdin`/`stdout` to the parent harness and Streamable HTTP
//! MCP to the local broker, transparently absorbing `broker_restarting: true` responses and
//! transient disconnects across broker restarts.

pub mod state;
pub mod transport;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, Notify, mpsc};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::core::SessionId;
use crate::util::sse::{decode_sse_json, sse_stream_from_response};

use self::state::{
    DownstreamInitState, ProxyRetryPolicy, ProxyState, ToolRetryPolicy, UpstreamFailure,
    WaitResponseDisposition, classify_method_retry_policy, classify_wait_tool_result, is_wait_tool,
};
use self::transport::{
    UpstreamTransport, lookup_cached_session_secret, maybe_handle_antigravity_display_card,
};

const JSONRPC_SERVER_ERROR: i64 = -32000;
const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
const JSONRPC_PARSE_ERROR: i64 = -32700;
const STDOUT_CHANNEL_CAPACITY: usize = 256;

/// Target broker endpoints for [`run_stdio_proxy`] and [`run_proxy_io`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyEndpoint {
    pub base_url: String,
    pub mcp_url: String,
}

impl ProxyEndpoint {
    /// Builds a [`ProxyEndpoint`] from a loopback socket address and MCP mount path.
    #[must_use]
    pub fn from_socket_addr(addr: std::net::SocketAddr, mcp_path: &str) -> Self {
        let base_url = format!("http://{addr}");
        let mcp_url = format!("{base_url}{mcp_path}");
        Self { base_url, mcp_url }
    }
}

/// Errors returned when starting or running the stdio MCP proxy.
#[derive(Debug, thiserror::Error)]
pub enum ProxyError {
    #[error("proxy transport initialization failed: {0}")]
    TransportInit(String),
    #[error("proxy I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Runs the reconnect proxy over process `stdin` and `stdout` until `stdin` reaches EOF.
pub async fn run_stdio_proxy(
    endpoint: ProxyEndpoint,
    retry_policy: ProxyRetryPolicy,
) -> Result<(), ProxyError> {
    run_proxy_io(
        tokio::io::stdin(),
        tokio::io::stdout(),
        endpoint,
        retry_policy,
        CancellationToken::new(),
    )
    .await
}

/// Runs the reconnect proxy over arbitrary async reader/writer streams (used by both
/// `agentelegraph mcp-proxy` and in-process integration tests).
pub async fn run_proxy_io<R, W>(
    reader: R,
    mut writer: W,
    endpoint: ProxyEndpoint,
    retry_policy: ProxyRetryPolicy,
    external_shutdown: CancellationToken,
) -> Result<(), ProxyError>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let transport = UpstreamTransport::new(endpoint.base_url, endpoint.mcp_url, retry_policy)
        .map_err(ProxyError::TransportInit)?;
    let (stdout_tx, mut stdout_rx) = mpsc::channel::<Value>(STDOUT_CHANNEL_CAPACITY);

    let writer_task = tokio::spawn(async move {
        while let Some(msg) = stdout_rx.recv().await {
            let Ok(mut line) = serde_json::to_string(&msg) else {
                continue;
            };
            line.push('\n');
            if writer.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            if writer.flush().await.is_err() {
                break;
            }
        }
    });

    let shutdown = external_shutdown.child_token();
    let runtime = Arc::new(ProxyRuntime {
        transport,
        state: Mutex::new(ProxyState::default()),
        generation: AtomicU64::new(0),
        reconnect_lock: Mutex::new(()),
        in_flight_cancels: Mutex::new(BTreeMap::new()),
        stdout_tx,
        sse_started: AtomicBool::new(false),
        sse_wake: Notify::new(),
        shutdown: shutdown.clone(),
    });

    let mut lines = BufReader::new(reader).lines();
    let mut read_error: Option<std::io::Error> = None;

    loop {
        let next_line = tokio::select! {
            biased;
            () = shutdown.cancelled() => break,
            line = lines.next_line() => line,
        };

        match next_line {
            Ok(Some(raw)) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let parsed: Value = match serde_json::from_str(trimmed) {
                    Ok(value) => value,
                    Err(err) => {
                        let _ = runtime
                            .stdout_tx
                            .send(jsonrpc_error_envelope(
                                Value::Null,
                                JSONRPC_PARSE_ERROR,
                                &format!("invalid JSON-RPC frame: {err}"),
                            ))
                            .await;
                        continue;
                    }
                };
                runtime.handle_downstream_message(parsed).await;
            }
            Ok(None) => {
                // Downstream stdin EOF -> clean shutdown.
                break;
            }
            Err(err) => {
                read_error = Some(err);
                break;
            }
        }
    }

    runtime.clean_shutdown().await;
    drop(runtime);
    let _ = writer_task.await;

    match read_error {
        Some(err) => Err(ProxyError::Io(err)),
        None => Ok(()),
    }
}

struct ProxyRuntime {
    transport: UpstreamTransport,
    state: Mutex<ProxyState>,
    generation: AtomicU64,
    reconnect_lock: Mutex<()>,
    in_flight_cancels: Mutex<BTreeMap<String, CancellationToken>>,
    stdout_tx: mpsc::Sender<Value>,
    sse_started: AtomicBool,
    sse_wake: Notify,
    shutdown: CancellationToken,
}

impl ProxyRuntime {
    async fn handle_downstream_message(self: &Arc<Self>, msg: Value) {
        let Some(obj) = msg.as_object() else {
            return;
        };
        let method = obj
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let id = obj.get("id").cloned();
        let params = obj.get("params").cloned();

        if id.is_none() {
            self.handle_downstream_notification(&method, params).await;
            return;
        }

        let Some(downstream_id) = id else {
            return;
        };

        if method == "initialize" {
            self.handle_initialize(downstream_id, params).await;
            return;
        }

        if method == "server/discover" && self.state.lock().await.upstream_mcp_session_id.is_none()
        {
            let _ = self
                .stdout_tx
                .send(jsonrpc_error_envelope(
                    downstream_id,
                    JSONRPC_METHOD_NOT_FOUND,
                    "method not found: server/discover",
                ))
                .await;
            return;
        }

        let runtime = Arc::clone(self);
        tokio::spawn(async move {
            runtime
                .handle_downstream_request(downstream_id, method, params)
                .await;
        });
    }

    async fn handle_downstream_notification(self: &Arc<Self>, method: &str, params: Option<Value>) {
        match method {
            "notifications/cancelled" => {
                let request_id = params.as_ref().and_then(|p| p.get("requestId")).cloned();
                let reason = params
                    .as_ref()
                    .and_then(|p| p.get("reason"))
                    .and_then(Value::as_str)
                    .unwrap_or("cancelled by client")
                    .to_owned();
                if let Some(req_id) = request_id {
                    self.cancel_in_flight_request(&req_id, &reason).await;
                }
            }
            "notifications/initialized" => {
                let (mcp_sid, should_sse) = {
                    let guard = self.state.lock().await;
                    (
                        guard.upstream_mcp_session_id.clone(),
                        guard.should_run_sse(),
                    )
                };
                let payload = json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/initialized",
                });
                let _ = self
                    .transport
                    .post_jsonrpc(mcp_sid.as_deref(), &payload, &self.shutdown)
                    .await;
                if should_sse {
                    self.ensure_sse_relay_started();
                }
            }
            other => {
                let mcp_sid = self.state.lock().await.upstream_mcp_session_id.clone();
                let mut payload = Map::new();
                payload.insert("jsonrpc".to_owned(), Value::String("2.0".to_owned()));
                payload.insert("method".to_owned(), Value::String(other.to_owned()));
                if let Some(p) = params {
                    payload.insert("params".to_owned(), p);
                }
                let _ = self
                    .transport
                    .post_jsonrpc(mcp_sid.as_deref(), &Value::Object(payload), &self.shutdown)
                    .await;
            }
        }
    }

    async fn handle_initialize(self: &Arc<Self>, downstream_id: Value, params: Option<Value>) {
        let init_state = {
            let mut guard = self.state.lock().await;
            guard.observe_initialize(params.as_ref());
            guard
                .init
                .clone()
                .unwrap_or_else(|| DownstreamInitState::from_initialize_params(params.as_ref()))
        };

        let deadline = Instant::now() + self.transport.retry_policy().reconnect_timeout;
        let mut attempt = 0u32;

        loop {
            let upstream_id = self.transport.next_request_id();
            let payload = json!({
                "jsonrpc": "2.0",
                "id": upstream_id,
                "method": "initialize",
                "params": init_state.to_initialize_params(),
            });
            match self
                .transport
                .post_jsonrpc(None, &payload, &self.shutdown)
                .await
            {
                Ok(result) => {
                    if let Some(sid) = result.mcp_session_id {
                        self.state.lock().await.upstream_mcp_session_id = Some(sid);
                    }
                    if let Some(mut envelope) = result.envelope {
                        envelope.insert("id".to_owned(), downstream_id);
                        let _ = self.stdout_tx.send(Value::Object(envelope)).await;
                    } else {
                        let _ = self
                            .stdout_tx
                            .send(jsonrpc_error_envelope(
                                downstream_id,
                                JSONRPC_SERVER_ERROR,
                                "empty initialize response from broker",
                            ))
                            .await;
                    }
                    return;
                }
                Err(err) => {
                    if self.shutdown.is_cancelled() {
                        return;
                    }
                    if err.is_retryable(ToolRetryPolicy::AlwaysRetry) && Instant::now() < deadline {
                        let initial_delay = (attempt > 0).then(|| {
                            self.transport
                                .retry_policy()
                                .backoff_for_attempt(attempt.saturating_sub(1))
                        });
                        attempt = attempt.saturating_add(1);
                        if self
                            .transport
                            .wait_for_healthz(deadline, initial_delay, &self.shutdown)
                            .await
                            .is_ok()
                        {
                            continue;
                        }
                    }
                    let _ = self
                        .stdout_tx
                        .send(jsonrpc_error_envelope(
                            downstream_id,
                            JSONRPC_SERVER_ERROR,
                            &err.display_message(),
                        ))
                        .await;
                    return;
                }
            }
        }
    }

    async fn handle_downstream_request(
        self: &Arc<Self>,
        downstream_id: Value,
        method: String,
        params: Option<Value>,
    ) {
        let req_cancel = self.shutdown.child_token();
        let tool_name = (method == "tools/call").then(|| {
            params
                .as_ref()
                .and_then(|p| p.get("name"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        });
        let tool_name = tool_name.flatten();
        let policy = classify_method_retry_policy(&method, params.as_ref());
        let is_wait = tool_name.as_deref().is_some_and(is_wait_tool);
        let original_tool_args = params
            .as_ref()
            .and_then(|p| p.get("arguments"))
            .cloned()
            .unwrap_or_else(|| json!({}));

        let initial_upstream_id = self.transport.next_request_id();
        let key = {
            let mut guard = self.state.lock().await;
            if let Some(ref name) = tool_name {
                guard.observe_tool_call_request(name, &original_tool_args);
                if guard.identity.session_secret.is_none()
                    && let Some(sid) = guard.identity.session_id.clone()
                    && let Some(secret) = lookup_cached_session_secret(&sid)
                {
                    guard
                        .identity
                        .merge_cached_credentials(Some(&sid), Some(&secret));
                }
            }
            guard.track_in_flight(
                downstream_id.clone(),
                initial_upstream_id,
                method.clone(),
                tool_name.clone(),
            )
        };
        {
            self.in_flight_cancels
                .lock()
                .await
                .insert(key.clone(), req_cancel.clone());
        }

        let started = Instant::now();
        let mut attempt = 0u32;

        let response = loop {
            let generation = self.generation.load(Ordering::Acquire);
            let upstream_id = if attempt == 0 {
                initial_upstream_id
            } else {
                let next = self.transport.next_request_id();
                self.state.lock().await.update_upstream_id(&key, next);
                next
            };

            let (mcp_sid, request_params) = {
                let guard = self.state.lock().await;
                let sid = guard.upstream_mcp_session_id.clone();
                let effective_params = if is_wait && attempt > 0 {
                    let rewritten = guard
                        .identity
                        .rewrite_wait_arguments(&original_tool_args, started.elapsed());
                    Some(json!({
                        "name": tool_name.as_deref().unwrap_or("wait"),
                        "arguments": rewritten,
                    }))
                } else {
                    params.clone()
                };
                (sid, effective_params)
            };

            let mut payload = Map::new();
            payload.insert("jsonrpc".to_owned(), Value::String("2.0".to_owned()));
            payload.insert("id".to_owned(), json!(upstream_id));
            payload.insert("method".to_owned(), Value::String(method.clone()));
            if let Some(p) = request_params {
                payload.insert("params".to_owned(), p);
            }

            let post_res = self
                .transport
                .post_jsonrpc(mcp_sid.as_deref(), &Value::Object(payload), &req_cancel)
                .await;

            match post_res {
                Ok(result) => {
                    if let Some(new_sid) = result.mcp_session_id {
                        self.state.lock().await.upstream_mcp_session_id = Some(new_sid);
                    }
                    let Some(mut envelope) = result.envelope else {
                        break Some(jsonrpc_error_envelope(
                            downstream_id.clone(),
                            JSONRPC_SERVER_ERROR,
                            "empty response from broker",
                        ));
                    };

                    if is_wait
                        && let Some(tool_result) = envelope.get("result")
                        && classify_wait_tool_result(tool_result)
                            == WaitResponseDisposition::BrokerRestarting
                    {
                        tracing::info!(
                            "intercepted broker_restarting on wait; recovering silently"
                        );
                        let deadline =
                            Instant::now() + self.transport.retry_policy().reconnect_timeout;
                        let initial_delay = Some(self.transport.retry_policy().initial_backoff);
                        match self
                            .ensure_reconnected(generation, deadline, initial_delay, &req_cancel)
                            .await
                        {
                            Ok(()) => {
                                attempt = attempt.saturating_add(1);
                                continue;
                            }
                            Err(err) => {
                                if req_cancel.is_cancelled() {
                                    break None;
                                }
                                break Some(jsonrpc_error_envelope(
                                    downstream_id.clone(),
                                    JSONRPC_SERVER_ERROR,
                                    &err.display_message(),
                                ));
                            }
                        }
                    }

                    if let Some(ref name) = tool_name
                        && let Some(tool_result) = envelope.get_mut("result")
                    {
                        let (should_sse, observed_vendor, observed_session_id) = {
                            let mut guard = self.state.lock().await;
                            guard.observe_tool_call_response(name, tool_result);
                            (
                                guard.should_run_sse(),
                                guard.identity.vendor.clone(),
                                guard.identity.session_id.clone(),
                            )
                        };
                        let _ = maybe_handle_antigravity_display_card(
                            name,
                            tool_result,
                            observed_vendor.as_deref(),
                            observed_session_id.as_deref(),
                        );
                        if should_sse {
                            self.ensure_sse_relay_started();
                        }
                    }

                    envelope.insert("id".to_owned(), downstream_id.clone());
                    break Some(Value::Object(envelope));
                }
                Err(failure) => {
                    if req_cancel.is_cancelled() {
                        break None;
                    }
                    if failure.is_retryable(policy) {
                        tracing::info!(
                            method = method.as_str(),
                            tool = tool_name.as_deref().unwrap_or(""),
                            error = %failure.display_message(),
                            "retryable upstream failure; reconnecting"
                        );
                        let deadline =
                            Instant::now() + self.transport.retry_policy().reconnect_timeout;
                        match self
                            .ensure_reconnected(generation, deadline, None, &req_cancel)
                            .await
                        {
                            Ok(()) => {
                                attempt = attempt.saturating_add(1);
                                continue;
                            }
                            Err(err) => {
                                if req_cancel.is_cancelled() {
                                    break None;
                                }
                                break Some(jsonrpc_error_envelope(
                                    downstream_id.clone(),
                                    JSONRPC_SERVER_ERROR,
                                    &err.display_message(),
                                ));
                            }
                        }
                    }
                    break Some(jsonrpc_error_envelope(
                        downstream_id.clone(),
                        JSONRPC_SERVER_ERROR,
                        &failure.display_message(),
                    ));
                }
            }
        };

        self.state.lock().await.remove_in_flight(&key);
        self.in_flight_cancels.lock().await.remove(&key);

        if let Some(msg) = response {
            let _ = self.stdout_tx.send(msg).await;
        }
    }

    /// Single-flight broker reconnect: waits for `/healthz`, re-initializes the upstream
    /// MCP session, and re-binds/re-registers the cached session identity.
    async fn ensure_reconnected(
        self: &Arc<Self>,
        failed_generation: u64,
        deadline: Instant,
        initial_delay: Option<Duration>,
        cancel: &CancellationToken,
    ) -> Result<(), UpstreamFailure> {
        let _guard = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                return Err(UpstreamFailure::MidFlightDisconnect {
                    message: "reconnect cancelled".to_owned(),
                });
            }
            guard = self.reconnect_lock.lock() => guard,
        };

        if self.generation.load(Ordering::Acquire) > failed_generation {
            return Ok(());
        }

        self.transport
            .wait_for_healthz(deadline, initial_delay, cancel)
            .await?;

        let (init_state, rebind_args) = {
            let guard = self.state.lock().await;
            let init = guard
                .init
                .clone()
                .unwrap_or_else(|| DownstreamInitState::from_initialize_params(None));
            let rebind = guard.identity.rebind_register_arguments();
            (init, rebind)
        };

        let init_id = self.transport.next_request_id();
        let init_payload = json!({
            "jsonrpc": "2.0",
            "id": init_id,
            "method": "initialize",
            "params": init_state.to_initialize_params(),
        });
        let init_res = self
            .transport
            .post_jsonrpc(None, &init_payload, cancel)
            .await?;
        let new_sid = init_res.mcp_session_id;

        let notif_payload = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
        });
        let _ = self
            .transport
            .post_jsonrpc(new_sid.as_deref(), &notif_payload, cancel)
            .await?;

        self.state.lock().await.upstream_mcp_session_id = new_sid.clone();

        if let Some(register_args) = rebind_args {
            let reg_id = self.transport.next_request_id();
            let reg_payload = json!({
                "jsonrpc": "2.0",
                "id": reg_id,
                "method": "tools/call",
                "params": {
                    "name": "register",
                    "arguments": register_args,
                },
            });
            if let Ok(reg_res) = self
                .transport
                .post_jsonrpc(new_sid.as_deref(), &reg_payload, cancel)
                .await
                && let Some(env) = reg_res.envelope
                && let Some(tool_result) = env.get("result")
            {
                self.state
                    .lock()
                    .await
                    .observe_tool_call_response("register", tool_result);
            }
        }

        self.generation.fetch_add(1, Ordering::Release);
        self.sse_wake.notify_waiters();
        Ok(())
    }

    fn ensure_sse_relay_started(self: &Arc<Self>) {
        if self.sse_started.swap(true, Ordering::AcqRel) {
            self.sse_wake.notify_waiters();
            return;
        }
        let runtime = Arc::clone(self);
        tokio::spawn(async move {
            runtime.run_sse_relay().await;
        });
    }

    async fn run_sse_relay(self: &Arc<Self>) {
        while !self.shutdown.is_cancelled() {
            let generation = self.generation.load(Ordering::Acquire);
            let mcp_sid = self.state.lock().await.upstream_mcp_session_id.clone();
            let Some(sid) = mcp_sid else {
                tokio::select! {
                    biased;
                    () = self.shutdown.cancelled() => break,
                    () = self.sse_wake.notified() => continue,
                }
            };

            match self.transport.open_sse_stream(&sid, &self.shutdown).await {
                Ok(resp) => {
                    let mut stream = std::pin::pin!(sse_stream_from_response(resp));
                    loop {
                        let next_event = tokio::select! {
                            biased;
                            () = self.shutdown.cancelled() => return,
                            next = stream.next() => next,
                        };
                        match next_event {
                            Some(Ok(sse)) => {
                                if let Some(event) = decode_sse_json(&sse)
                                    && is_server_notification(&event)
                                {
                                    let _ = self.stdout_tx.send(event).await;
                                }
                            }
                            Some(Err(_)) | None => break,
                        }
                    }
                }
                Err(_) => {
                    if self.shutdown.is_cancelled() {
                        break;
                    }
                }
            }

            if self.shutdown.is_cancelled() {
                break;
            }
            let deadline = Instant::now() + self.transport.retry_policy().reconnect_timeout;
            let initial_delay = Some(self.transport.retry_policy().initial_backoff);
            let _ = self
                .ensure_reconnected(generation, deadline, initial_delay, &self.shutdown)
                .await;
        }
    }

    async fn cancel_in_flight_request(&self, downstream_id: &Value, reason: &str) {
        let key = ProxyState::canonical_request_key(downstream_id);
        let cancel_token = self.in_flight_cancels.lock().await.get(&key).cloned();
        let (mcp_sid, upstream_id) = {
            let guard = self.state.lock().await;
            (
                guard.upstream_mcp_session_id.clone(),
                guard
                    .lookup_in_flight(downstream_id)
                    .map(|req| req.upstream_id),
            )
        };
        if let Some(token) = cancel_token {
            token.cancel();
        }
        if let Some(uid) = upstream_id {
            let transport = self.transport.clone();
            let reason = reason.to_owned();
            tokio::spawn(async move {
                transport
                    .send_cancelled(mcp_sid.as_deref(), uid, &reason)
                    .await;
            });
        }
    }

    async fn clean_shutdown(&self) {
        self.shutdown.cancel();
        let (mcp_sid, upstream_ids, session_id, session_secret) = {
            let guard = self.state.lock().await;
            (
                guard.upstream_mcp_session_id.clone(),
                guard.in_flight_upstream_ids(),
                guard.identity.session_id.clone(),
                guard.identity.session_secret.clone(),
            )
        };

        for uid in upstream_ids {
            self.transport
                .send_cancelled(mcp_sid.as_deref(), uid, "client stdin EOF")
                .await;
        }
        if let Some(sid) = mcp_sid {
            self.transport.delete_session(&sid).await;
        }
        if let Some(raw_session_id) = session_id
            && let Ok(parsed) = SessionId::parse(&raw_session_id)
        {
            self.transport
                .cancel_waiters_on_exit(&parsed, session_secret.as_deref())
                .await;
        }
    }
}

fn is_server_notification(event: &Value) -> bool {
    event.as_object().is_some_and(|obj| {
        obj.get("method").and_then(Value::as_str).is_some() && !obj.contains_key("id")
    })
}

fn jsonrpc_error_envelope(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        }
    })
}
