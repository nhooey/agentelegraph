//! Zero-LLM stdio-to-Streamable-HTTP MCP reconnect proxy (`agentelegraph mcp-proxy`).
//!
//! Speaks JSON-RPC 2.0 NDJSON over `stdin`/`stdout` to the parent harness and Streamable HTTP
//! MCP to the local broker, transparently absorbing `broker_restarting: true` responses and
//! transient disconnects across broker restarts.

pub mod state;
pub mod transport;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, Notify, mpsc};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::client::mcp::unwrap_tool_call_result;
use crate::config::load_shipped_defaults;
use crate::core::{DisplayFormat, Harness, SessionId};
use crate::hooks::state_store::{SessionCredentialRecord, harness_state_dir, load_credential};
use crate::protocol::http::HEADER_INTERNAL_REBIND;
use crate::util::now_unix_ms;
use crate::util::sse::{decode_sse_json, sse_stream_from_response};
use crate::util::xdg::{app_state_dir, read_non_empty_env};

use self::state::{
    DownstreamInitState, MAX_RECONNECT_ATTEMPTS, ProxyRetryPolicy, ProxyState, ToolRetryPolicy,
    UpstreamFailure, WaitResponseDisposition, classify_method_retry_policy,
    classify_wait_tool_result, extract_explicit_tool_session, is_wait_tool,
    tool_args_have_session_secret,
};
use self::transport::{
    AntigravityDisplayQueueContext, UpstreamTransport, handle_antigravity_display_with_context,
    lookup_cached_credential_in_root, lookup_cached_session_secret_in_root,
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

/// Startup-resolved display, version, and local state configuration hoisted into
/// [`ProxyRuntime`] once at startup so hot-path tool calls perform zero YAML reloads
/// or subprocess version probes.
#[derive(Debug, Clone)]
pub struct ProxyRuntimeConfig {
    pub display: DisplayFormat,
    pub agy_version: Option<String>,
    pub state_root: Option<PathBuf>,
    pub antigravity_state_dir: Option<PathBuf>,
    pub antigravity_conversation_id: Option<String>,
}

impl ProxyRuntimeConfig {
    /// Builds startup configuration from a pre-loaded [`DisplayFormat`] and `agy` version,
    /// resolving XDG state directories and `ANTIGRAVITY_CONVERSATION_ID` once from process env.
    #[must_use]
    pub fn from_startup(display: DisplayFormat, agy_version: Option<String>) -> Self {
        let state_root = app_state_dir();
        let antigravity_state_dir = state_root
            .as_deref()
            .map(|root| harness_state_dir(root, Harness::Antigravity));
        let antigravity_conversation_id = read_non_empty_env("ANTIGRAVITY_CONVERSATION_ID");
        Self {
            display,
            agy_version,
            state_root,
            antigravity_state_dir,
            antigravity_conversation_id,
        }
    }

    /// Builds a hermetic default configuration backed by shipped display defaults and
    /// no process-environment state directories (suitable for isolated tests).
    pub fn from_shipped_defaults() -> Result<Self, ProxyError> {
        let display = load_shipped_defaults()
            .map_err(|err| {
                ProxyError::TransportInit(format!("failed to load display defaults: {err}"))
            })?
            .config
            .display;
        Ok(Self {
            display,
            agy_version: None,
            state_root: None,
            antigravity_state_dir: None,
            antigravity_conversation_id: None,
        })
    }
}

/// Runs the reconnect proxy over process `stdin` and `stdout` until `stdin` reaches EOF.
pub async fn run_stdio_proxy(
    endpoint: ProxyEndpoint,
    retry_policy: ProxyRetryPolicy,
    config: ProxyRuntimeConfig,
) -> Result<(), ProxyError> {
    run_proxy_io_with_config(
        tokio::io::stdin(),
        tokio::io::stdout(),
        endpoint,
        retry_policy,
        config,
        CancellationToken::new(),
    )
    .await
}

/// Runs the reconnect proxy over arbitrary async reader/writer streams with hermetic
/// shipped display defaults (used by in-process integration tests).
pub async fn run_proxy_io<R, W>(
    reader: R,
    writer: W,
    endpoint: ProxyEndpoint,
    retry_policy: ProxyRetryPolicy,
    external_shutdown: CancellationToken,
) -> Result<(), ProxyError>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let config = ProxyRuntimeConfig::from_shipped_defaults()?;
    run_proxy_io_with_config(
        reader,
        writer,
        endpoint,
        retry_policy,
        config,
        external_shutdown,
    )
    .await
}

/// Runs the reconnect proxy over arbitrary async reader/writer streams with an explicit
/// [`ProxyRuntimeConfig`].
pub async fn run_proxy_io_with_config<R, W>(
    reader: R,
    mut writer: W,
    endpoint: ProxyEndpoint,
    retry_policy: ProxyRetryPolicy,
    config: ProxyRuntimeConfig,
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
        config,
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
    config: ProxyRuntimeConfig,
    state: Mutex<ProxyState>,
    generation: AtomicU64,
    reconnect_lock: Mutex<()>,
    in_flight_cancels: Mutex<BTreeMap<(String, u64), CancellationToken>>,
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
        let method_opt = obj.get("method").and_then(Value::as_str);
        let id = obj.get("id").cloned();

        // Downstream client JSON-RPC response (replying to a server-initiated request):
        // forward cleanly without synthesizing an empty `"method": ""`.
        if method_opt.is_none() {
            if id.is_some() && (obj.contains_key("result") || obj.contains_key("error")) {
                let runtime = Arc::clone(self);
                tokio::spawn(async move {
                    let mcp_sid = runtime.state.lock().await.upstream_mcp_session_id.clone();
                    let _ = runtime
                        .transport
                        .post_jsonrpc(mcp_sid.as_deref(), &msg, &runtime.shutdown)
                        .await;
                });
            }
            return;
        }

        let Some(method_str) = method_opt else {
            return;
        };
        let method = method_str.to_owned();
        let params = obj.get("params").cloned();

        if id.is_none() {
            if !method.is_empty() {
                self.handle_downstream_notification(&method, params).await;
            }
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
                    if err.is_retryable(ToolRetryPolicy::AlwaysRetry)
                        && attempt < MAX_RECONNECT_ATTEMPTS
                        && Instant::now() < deadline
                    {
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
        let (key, bound_sid, bound_secret, preferred_vendor) = {
            let mut guard = self.state.lock().await;
            let key = guard.track_in_flight(
                downstream_id.clone(),
                initial_upstream_id,
                method.clone(),
                tool_name.clone(),
            );
            let preferred_vendor = original_tool_args
                .get("vendor")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .or_else(|| guard.identity.vendor.clone())
                .or_else(|| {
                    guard
                        .init
                        .as_ref()
                        .and_then(|init| init.client_info.get("name"))
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned)
                });
            (
                key,
                guard.identity.session_id.clone(),
                guard.identity.session_secret.clone(),
                preferred_vendor,
            )
        };
        {
            self.in_flight_cancels
                .lock()
                .await
                .insert(key.clone(), req_cancel.clone());
        }

        // Resolve cached credentials from state_store strictly OUTSIDE `self.state.lock()`.
        let fallback_record = tool_name.as_deref().and_then(|name| {
            self.resolve_cached_credential_for_tool(
                name,
                &original_tool_args,
                bound_sid.as_deref(),
                bound_secret.as_deref(),
                preferred_vendor.as_deref(),
            )
        });

        let started = Instant::now();
        let mut reconnect_deadline: Option<Instant> = None;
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

            let (mcp_sid, request_params, effective_tool_args) = {
                let guard = self.state.lock().await;
                let sid = guard.upstream_mcp_session_id.clone();
                if let Some(ref name) = tool_name {
                    let elapsed_for_wait = (is_wait && attempt > 0).then(|| started.elapsed());
                    let patched_args = guard.identity.apply_tool_credentials(
                        name,
                        &original_tool_args,
                        fallback_record.as_ref(),
                        elapsed_for_wait,
                    );
                    let mut effective = params
                        .as_ref()
                        .and_then(Value::as_object)
                        .cloned()
                        .unwrap_or_default();
                    effective.insert("name".to_owned(), Value::String(name.clone()));
                    effective.insert("arguments".to_owned(), patched_args.clone());
                    (sid, Some(Value::Object(effective)), Some(patched_args))
                } else {
                    (sid, params.clone(), None)
                }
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
                        let deadline = *reconnect_deadline.get_or_insert_with(|| {
                            Instant::now() + self.transport.retry_policy().reconnect_timeout
                        });
                        if attempt >= MAX_RECONNECT_ATTEMPTS || Instant::now() >= deadline {
                            break Some(jsonrpc_error_envelope(
                                downstream_id.clone(),
                                JSONRPC_SERVER_ERROR,
                                "broker remained in restarting state past reconnect budget",
                            ));
                        }
                        tracing::info!(
                            attempt,
                            "intercepted broker_restarting on wait; recovering silently"
                        );
                        let backoff = self.transport.retry_policy().backoff_for_attempt(attempt);
                        match self
                            .ensure_reconnected(generation, deadline, Some(backoff), &req_cancel)
                            .await
                        {
                            Ok(reconnected_freshly) => {
                                if !reconnected_freshly {
                                    sleep_backoff_cancellable(backoff, deadline, &req_cancel).await;
                                }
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
                        && tool_result.get("isError").and_then(Value::as_bool) != Some(true)
                    {
                        let committed_args =
                            effective_tool_args.as_ref().unwrap_or(&original_tool_args);
                        let (should_sse, observed_vendor, observed_session_id) = {
                            let mut guard = self.state.lock().await;
                            guard.observe_tool_call_request(name, committed_args);
                            guard.observe_tool_call_response(name, tool_result);
                            if let Some(ref rec) = fallback_record
                                && rec.session_id.as_deref() == guard.identity.session_id.as_deref()
                            {
                                guard.identity.merge_credential_record(rec);
                            }
                            (
                                guard.should_run_sse(),
                                guard.identity.vendor.clone(),
                                guard.identity.session_id.clone(),
                            )
                        };
                        let ctx = AntigravityDisplayQueueContext {
                            vendor: observed_vendor.as_deref(),
                            session_id: observed_session_id.as_deref(),
                            state_dir: self.config.antigravity_state_dir.as_deref(),
                            env_conv_id: self.config.antigravity_conversation_id.as_deref(),
                            display: &self.config.display,
                            now_ms: now_unix_ms(),
                        };
                        let _ = handle_antigravity_display_with_context(
                            name,
                            tool_result,
                            &ctx,
                            self.config.agy_version.as_deref(),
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
                        let deadline = *reconnect_deadline.get_or_insert_with(|| {
                            Instant::now() + self.transport.retry_policy().reconnect_timeout
                        });
                        if attempt >= MAX_RECONNECT_ATTEMPTS || Instant::now() >= deadline {
                            break Some(jsonrpc_error_envelope(
                                downstream_id.clone(),
                                JSONRPC_SERVER_ERROR,
                                &failure.display_message(),
                            ));
                        }
                        tracing::info!(
                            attempt,
                            method = method.as_str(),
                            tool = tool_name.as_deref().unwrap_or(""),
                            error = %failure.display_message(),
                            "retryable upstream failure; reconnecting"
                        );
                        let backoff = self.transport.retry_policy().backoff_for_attempt(attempt);
                        let initial_delay = (attempt > 0).then_some(backoff);
                        match self
                            .ensure_reconnected(generation, deadline, initial_delay, &req_cancel)
                            .await
                        {
                            Ok(reconnected_freshly) => {
                                if attempt > 0 && !reconnected_freshly {
                                    sleep_backoff_cancellable(backoff, deadline, &req_cancel).await;
                                }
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

    fn resolve_cached_credential_for_tool(
        &self,
        tool_name: &str,
        original_args: &Value,
        bound_sid: Option<&str>,
        bound_secret: Option<&str>,
        preferred_vendor: Option<&str>,
    ) -> Option<SessionCredentialRecord> {
        let state_root = self.config.state_root.as_deref()?;
        if tool_args_have_session_secret(original_args) {
            return None;
        }
        let explicit_target = extract_explicit_tool_session(tool_name, original_args);
        match (bound_sid, bound_secret) {
            (None, _) => {
                if let Some(target_sid) = explicit_target {
                    lookup_cached_credential_in_root(state_root, target_sid, preferred_vendor)
                } else if let Some(conv_id) = self.config.antigravity_conversation_id.as_deref() {
                    load_credential(state_root, Harness::Antigravity, conv_id)
                } else {
                    None
                }
            }
            (Some(sid), None) => {
                if explicit_target.is_none() || explicit_target == Some(sid) {
                    lookup_cached_credential_in_root(state_root, sid, preferred_vendor)
                } else {
                    None
                }
            }
            (Some(_), Some(_)) => None,
        }
    }

    /// Single-flight broker reconnect: waits for `/healthz`, probes any persisted
    /// `Mcp-Session-Id` before re-initializing, and re-binds/re-registers the cached
    /// session identity (propagating errors or `isError: true` from re-`register`).
    ///
    /// Returns `Ok(true)` when this call performed a fresh reconnect, or `Ok(false)` when
    /// a concurrent task had already advanced `self.generation`.
    async fn ensure_reconnected(
        self: &Arc<Self>,
        failed_generation: u64,
        deadline: Instant,
        initial_delay: Option<Duration>,
        cancel: &CancellationToken,
    ) -> Result<bool, UpstreamFailure> {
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
            return Ok(false);
        }

        self.transport
            .wait_for_healthz(deadline, initial_delay, cancel)
            .await?;

        let (existing_sid, init_state, should_sse, rebind_args, identity_sid, identity_secret) = {
            let guard = self.state.lock().await;
            let init = guard
                .init
                .clone()
                .unwrap_or_else(|| DownstreamInitState::from_initialize_params(None));
            (
                guard.upstream_mcp_session_id.clone(),
                init,
                guard.should_run_sse(),
                guard.identity.rebind_register_arguments(),
                guard.identity.session_id.clone(),
                guard.identity.session_secret.clone(),
            )
        };

        // Probe persisted Mcp-Session-Id before falling back to full initialize.
        if let Some(ref sid) = existing_sid
            && self.probe_mcp_session(sid, cancel).await
        {
            if should_sse {
                self.rebind_session_on_mcp(
                    Some(sid.as_str()),
                    rebind_args,
                    identity_sid,
                    identity_secret,
                    cancel,
                )
                .await?;
            }
            self.generation.fetch_add(1, Ordering::Release);
            self.sse_wake.notify_waiters();
            return Ok(true);
        }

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

        self.rebind_session_on_mcp(
            new_sid.as_deref(),
            rebind_args,
            identity_sid,
            identity_secret,
            cancel,
        )
        .await?;

        self.generation.fetch_add(1, Ordering::Release);
        self.sse_wake.notify_waiters();
        Ok(true)
    }

    async fn probe_mcp_session(&self, mcp_session_id: &str, cancel: &CancellationToken) -> bool {
        let ping_id = self.transport.next_request_id();
        let ping_payload = json!({
            "jsonrpc": "2.0",
            "id": ping_id,
            "method": "ping",
        });
        match self
            .transport
            .post_jsonrpc(Some(mcp_session_id), &ping_payload, cancel)
            .await
        {
            Ok(res) => res
                .envelope
                .is_some_and(|env| env.get("error").is_none() && env.get("result").is_some()),
            Err(_) => false,
        }
    }

    async fn rebind_session_on_mcp(
        &self,
        mcp_session_id: Option<&str>,
        rebind_args: Option<Value>,
        identity_sid: Option<String>,
        identity_secret: Option<String>,
        cancel: &CancellationToken,
    ) -> Result<(), UpstreamFailure> {
        let internal_rebind_headers = [(HEADER_INTERNAL_REBIND, "1")];
        let register_args = if let Some(args) = rebind_args {
            Some(args)
        } else if let (Some(sid), Some(secret)) = (identity_sid, identity_secret) {
            // HTTP-pre-registered session without observed vendor/workspace: query the
            // broker using (session_id, session_secret) to bind the fresh Mcp-Session-Id
            // and recover vendor/workspace metadata for re-registration.
            let query_id = self.transport.next_request_id();
            let query_payload = json!({
                "jsonrpc": "2.0",
                "id": query_id,
                "method": "tools/call",
                "params": {
                    "name": "query",
                    "arguments": {
                        "view": "sessions",
                        "session_id": sid,
                        "caller_session": sid,
                        "session_secret": secret,
                    },
                },
            });
            let query_res = self
                .transport
                .post_jsonrpc_with_headers(
                    mcp_session_id,
                    &query_payload,
                    &internal_rebind_headers,
                    cancel,
                )
                .await?;
            let tool_result = extract_successful_tool_result(query_res.envelope, "query")?;
            let mut guard = self.state.lock().await;
            guard.identity.observe_query_session_response(&tool_result);
            guard.identity.rebind_register_arguments()
        } else {
            None
        };

        if let Some(args) = register_args {
            let reg_id = self.transport.next_request_id();
            let reg_payload = json!({
                "jsonrpc": "2.0",
                "id": reg_id,
                "method": "tools/call",
                "params": {
                    "name": "register",
                    "arguments": args,
                },
            });
            let reg_res = self
                .transport
                .post_jsonrpc_with_headers(
                    mcp_session_id,
                    &reg_payload,
                    &internal_rebind_headers,
                    cancel,
                )
                .await?;
            let tool_result = extract_successful_tool_result(reg_res.envelope, "register")?;
            self.state
                .lock()
                .await
                .observe_tool_call_response("register", &tool_result);
        }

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
        let mut consecutive_failures = 0u32;
        let mut reconnect_deadline: Option<Instant> = None;

        while !self.shutdown.is_cancelled() {
            // Register `sse_wake` before sampling `generation` and `mcp_sid` so
            // notifications fired concurrently are never lost.
            let wake = self.sse_wake.notified();
            tokio::pin!(wake);
            wake.as_mut().enable();

            let generation = self.generation.load(Ordering::Acquire);
            let mcp_sid = self.state.lock().await.upstream_mcp_session_id.clone();
            let Some(sid) = mcp_sid else {
                tokio::select! {
                    biased;
                    () = self.shutdown.cancelled() => break,
                    () = &mut wake => continue,
                }
            };

            let open_fut = self.transport.open_sse_stream(&sid, &self.shutdown);
            tokio::pin!(open_fut);
            let open_res = loop {
                tokio::select! {
                    biased;
                    () = self.shutdown.cancelled() => return,
                    () = &mut wake => {
                        if self.generation.load(Ordering::Acquire) != generation {
                            break None;
                        }
                        wake.set(self.sse_wake.notified());
                        wake.as_mut().enable();
                    }
                    res = &mut open_fut => break Some(res),
                }
            };
            let Some(open_res) = open_res else {
                continue;
            };

            match open_res {
                Ok(resp) => {
                    consecutive_failures = 0;
                    reconnect_deadline = None;
                    let mut stream = std::pin::pin!(sse_stream_from_response(resp));
                    loop {
                        let stream_wake = self.sse_wake.notified();
                        tokio::pin!(stream_wake);
                        stream_wake.as_mut().enable();
                        if self.generation.load(Ordering::Acquire) != generation {
                            break;
                        }
                        let next_event = tokio::select! {
                            biased;
                            () = self.shutdown.cancelled() => return,
                            () = &mut stream_wake => {
                                if self.generation.load(Ordering::Acquire) != generation {
                                    break;
                                }
                                continue;
                            }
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
                Err(err) => {
                    if self.shutdown.is_cancelled() {
                        break;
                    }
                    if err.is_permanent_client_error() {
                        tracing::warn!(
                            error = %err.display_message(),
                            "stopping SSE relay on permanent 4xx response"
                        );
                        break;
                    }
                }
            }

            if self.shutdown.is_cancelled() {
                break;
            }
            if self.generation.load(Ordering::Acquire) != generation {
                continue;
            }

            let deadline = *reconnect_deadline.get_or_insert_with(|| {
                Instant::now() + self.transport.retry_policy().reconnect_timeout
            });
            if consecutive_failures >= MAX_RECONNECT_ATTEMPTS || Instant::now() >= deadline {
                tracing::warn!(
                    attempts = consecutive_failures,
                    "stopping SSE relay after exhausting reconnect budget"
                );
                break;
            }
            let backoff = self
                .transport
                .retry_policy()
                .backoff_for_attempt(consecutive_failures);
            consecutive_failures = consecutive_failures.saturating_add(1);

            match self
                .ensure_reconnected(generation, deadline, Some(backoff), &self.shutdown)
                .await
            {
                Ok(reconnected_freshly) => {
                    if !reconnected_freshly {
                        sleep_backoff_cancellable(backoff, deadline, &self.shutdown).await;
                    }
                }
                Err(err) => {
                    if self.shutdown.is_cancelled()
                        || err.is_permanent_client_error()
                        || matches!(err, UpstreamFailure::Protocol { .. })
                    {
                        tracing::warn!(
                            error = %err.display_message(),
                            "stopping SSE relay after non-retryable reconnect failure"
                        );
                        break;
                    }
                }
            }
        }
    }

    async fn cancel_in_flight_request(&self, downstream_id: &Value, reason: &str) {
        let target_key = ProxyState::canonical_request_key(downstream_id);
        let cancel_tokens: Vec<CancellationToken> = {
            let guard = self.in_flight_cancels.lock().await;
            guard
                .iter()
                .filter(|((key, _), _)| *key == target_key)
                .map(|(_, token)| token.clone())
                .collect()
        };
        let (mcp_sid, upstream_ids) = {
            let guard = self.state.lock().await;
            (
                guard.upstream_mcp_session_id.clone(),
                guard.lookup_in_flight_upstream_ids(downstream_id),
            )
        };
        for token in cancel_tokens {
            token.cancel();
        }
        for uid in upstream_ids {
            let transport = self.transport.clone();
            let mcp_sid = mcp_sid.clone();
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
        let (mcp_sid, upstream_ids, session_id, session_secret, vendor) = {
            let guard = self.state.lock().await;
            (
                guard.upstream_mcp_session_id.clone(),
                guard.in_flight_upstream_ids(),
                guard.identity.session_id.clone(),
                guard.identity.session_secret.clone(),
                guard.identity.vendor.clone(),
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
            let effective_secret = session_secret.or_else(|| {
                lookup_cached_session_secret_in_root(
                    self.config.state_root.as_deref(),
                    &raw_session_id,
                    vendor.as_deref(),
                )
            });
            self.transport
                .cancel_waiters_on_exit(&parsed, effective_secret.as_deref())
                .await;
        }
    }
}

async fn sleep_backoff_cancellable(
    backoff: Duration,
    deadline: Instant,
    cancel: &CancellationToken,
) {
    let remaining = deadline.saturating_duration_since(Instant::now());
    let delay = backoff.min(remaining);
    if delay.is_zero() {
        return;
    }
    tokio::select! {
        biased;
        () = cancel.cancelled() => {}
        () = tokio::time::sleep(delay) => {}
    }
}

fn extract_successful_tool_result(
    envelope: Option<Map<String, Value>>,
    tool_name: &str,
) -> Result<Value, UpstreamFailure> {
    let Some(env) = envelope else {
        return Err(UpstreamFailure::Protocol {
            message: format!("empty {tool_name} response during reconnect"),
        });
    };
    if let Some(err) = env.get("error")
        && !err.is_null()
    {
        return Err(UpstreamFailure::Protocol {
            message: format!("reconnect {tool_name} JSON-RPC error: {err}"),
        });
    }
    let Some(tool_result) = env.get("result") else {
        return Err(UpstreamFailure::Protocol {
            message: format!("missing result in reconnect {tool_name} response"),
        });
    };
    if tool_result.get("isError").and_then(Value::as_bool) == Some(true) {
        let detail = unwrap_tool_call_result(tool_result)
            .err()
            .unwrap_or_else(|| format!("reconnect {tool_name} returned isError=true"));
        return Err(UpstreamFailure::Protocol { message: detail });
    }
    Ok(tool_result.clone())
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
