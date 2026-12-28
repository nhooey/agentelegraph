use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::net::IpAddr;
use std::path::{Path as FsPath, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::{Body, BodyDataStream, Bytes, HttpBody};
use axum::extract::rejection::JsonRejection;
use axum::extract::{Extension, FromRef, FromRequest, Path, RawQuery, Request, State};
use axum::http::header::{AUTHORIZATION, HOST, ORIGIN};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::Stream;
use rmcp::model::InitializeRequestParams;
use rmcp::transport::streamable_http_server::session::local::{LocalSessionManager, SessionConfig};
use rmcp::transport::streamable_http_server::session::store::{
    SessionState, SessionStore, SessionStoreError,
};
use rmcp::transport::streamable_http_server::tower::{
    StreamableHttpServerConfig, StreamableHttpService,
};
use serde::de::DeserializeOwned;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tower_http::limit::RequestBodyLimitLayer;

use crate::broker::{BrokerError, BrokerService, FederationIngestError, FederationIngestOutcome};
use crate::config::{
    AppConfig, SecretResolveError, SecretSourceValidationError, ServerConfig, resolve_secret_with,
};
use crate::core::{DomainError, NodeId, SessionSecret, TimestampMs};
use crate::protocol::http::{
    AckMessageParams, ApiErrorResponse, CancelTarget, CancelWaitersRequest, CancelWaitersResponse,
    HEADER_ADMIN_TOKEN, HEADER_FEDERATION_NODE_ID, HEADER_SESSION_ID, HEADER_SESSION_SECRET,
    HealthResponse, IngestRequest, PullAckRequest, PullRequest, Query as BrokerQuery,
    RegisterSessionRequest, RevokeMessageRequest, SendMessageRequest, UpdateMessageStatusRequest,
    WaitForMessageRequest,
};
use crate::server::mcp::{BrokerMcpHandler, McpRequestCancelToken, McpSessionCancellations};
use crate::storage::{StorageError, StoredMcpSession};
use crate::util::now_unix_ms;

/// Interval between SSE comment keep-alive frames (`:\n\n`) on both `GET /mcp`
/// and long-running `POST /mcp` (`wait`) streams.
pub const DEFAULT_SSE_KEEP_ALIVE: Duration = Duration::from_secs(15);

/// Grace window after the last `GET /mcp` SSE stream for an `Mcp-Session-Id` drops
/// before retiring that connection's `ClaudeMcpChannel` push subscriber.
pub const DEFAULT_SSE_DROP_GRACE_WINDOW: Duration = Duration::from_millis(500);

/// Maximum allowed HTTP request body size across all routes, including `/mcp` (512 KiB).
pub const MAX_HTTP_BODY_BYTES: usize = 512 * 1024;

/// Builds the `rmcp` local session manager configured for long-lived parked listeners.
///
/// `rmcp`'s `SessionConfig::default()` sets `keep_alive` to 300 seconds, which terminates
/// the session worker (and any parked `wait` or standalone `GET /mcp` stream)
/// whenever no JSON-RPC traffic crosses the worker loop for 5 minutes — even while SSE
/// keep-alive comment frames are flushed on the HTTP response stream.
pub fn build_session_manager() -> LocalSessionManager {
    let mut session_config = SessionConfig::default();
    session_config.keep_alive = None;
    let mut manager = LocalSessionManager::default();
    manager.session_config = session_config;
    manager
}

/// Maximum time graceful shutdown waits for drained `wait` responses to flush
/// before cancelling remaining MCP SSE streams.
const SHUTDOWN_WAITER_DRAIN_TIMEOUT: Duration = Duration::from_millis(200);

/// `rmcp::SessionStore` adapter backed by [`BrokerService`]'s SQLite store so
/// Streamable HTTP clients reconnecting after a broker restart transparently restore
/// their existing `Mcp-Session-Id` instead of receiving HTTP 404 (`Session not found`).
struct BrokerMcpSessionStore {
    broker: BrokerService,
}

impl SessionStore for BrokerMcpSessionStore {
    fn load<'life0, 'life1, 'async_trait>(
        &'life0 self,
        session_id: &'life1 str,
    ) -> Pin<
        Box<
            dyn Future<Output = Result<Option<SessionState>, SessionStoreError>>
                + Send
                + 'async_trait,
        >,
    >
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        let broker = self.broker.clone();
        let session_id = session_id.to_owned();
        Box::pin(async move {
            let Some(stored) = broker
                .load_mcp_session(&session_id)
                .await
                .map_err(|err| Box::new(err) as SessionStoreError)?
            else {
                return Ok(None);
            };
            let params: InitializeRequestParams =
                serde_json::from_str(&stored.initialize_params_json)
                    .map_err(|err| Box::new(err) as SessionStoreError)?;
            Ok(Some(SessionState::new(params)))
        })
    }

    fn store<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        session_id: &'life1 str,
        state: &'life2 SessionState,
    ) -> Pin<Box<dyn Future<Output = Result<(), SessionStoreError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        let broker = self.broker.clone();
        let session_id = session_id.to_owned();
        let init_params = state.initialize_params.clone();
        Box::pin(async move {
            let initialize_params_json = serde_json::to_string(&init_params)
                .map_err(|err| Box::new(err) as SessionStoreError)?;
            let updated_at_ms = TimestampMs::new(now_unix_ms())
                .map_err(|err| Box::new(err) as SessionStoreError)?;
            broker
                .save_mcp_session(&StoredMcpSession {
                    mcp_session_id: session_id,
                    initialize_params_json,
                    bound_session_id: None,
                    session_epoch: crate::core::DEFAULT_SESSION_EPOCH,
                    updated_at_ms,
                })
                .await
                .map_err(|err| Box::new(err) as SessionStoreError)
        })
    }

    fn delete<'life0, 'life1, 'async_trait>(
        &'life0 self,
        session_id: &'life1 str,
    ) -> Pin<Box<dyn Future<Output = Result<(), SessionStoreError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        let broker = self.broker.clone();
        let session_id = session_id.to_owned();
        Box::pin(async move {
            broker
                .delete_mcp_session(&session_id)
                .await
                .map_err(|err| Box::new(err) as SessionStoreError)
        })
    }
}

/// Typed error returned when resolving `server.admin_token_env` or `server.admin_token_file`.
///
/// Error messages never include raw token values.
#[derive(Debug, thiserror::Error)]
pub enum AdminTokenError {
    #[error("server must specify at most one of `admin_token_env` or `admin_token_file`")]
    ConflictingSources,
    #[error("invalid server admin token source: {0}")]
    InvalidSource(#[from] SecretSourceValidationError),
    #[error("server.admin_token_env references missing environment variable {env_var:?}")]
    MissingEnvVar { env_var: String },
    #[error("server.admin_token_file failed to read {path}: {source}")]
    FileIo {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("server admin token resolved from {source_desc} is invalid: {source}")]
    InvalidToken {
        source_desc: String,
        #[source]
        source: DomainError,
    },
}

/// Resolves the optional operator admin token configured on `server` using injectable
/// environment and file readers.
pub fn resolve_admin_token_with<EnvFn, FileFn>(
    server: &ServerConfig,
    home_dir: Option<&FsPath>,
    read_env: EnvFn,
    read_file: FileFn,
) -> Result<Option<SessionSecret>, AdminTokenError>
where
    EnvFn: FnOnce(&str) -> Option<String>,
    FileFn: FnOnce(&FsPath) -> Result<String, std::io::Error>,
{
    let source = match server.admin_token_source() {
        Ok(Some(source)) => source,
        Ok(None) => return Ok(None),
        Err(SecretSourceValidationError::Conflicting) => {
            return Err(AdminTokenError::ConflictingSources);
        }
        Err(err) => return Err(AdminTokenError::InvalidSource(err)),
    };
    resolve_secret_with(&source, home_dir, read_env, read_file)
        .map(Some)
        .map_err(|err| match err {
            SecretResolveError::MissingEnvVar { env_var } => {
                AdminTokenError::MissingEnvVar { env_var }
            }
            SecretResolveError::FileIo { path, source } => AdminTokenError::FileIo { path, source },
            SecretResolveError::InvalidSecret {
                source_desc,
                source,
            } => AdminTokenError::InvalidToken {
                source_desc,
                source,
            },
        })
}

/// Resolves the optional operator admin token configured on `server` from the live process
/// environment and filesystem.
pub fn resolve_admin_token(
    server: &ServerConfig,
    home_dir: Option<&FsPath>,
) -> Result<Option<SessionSecret>, AdminTokenError> {
    resolve_admin_token_with(
        server,
        home_dir,
        |var| std::env::var(var).ok(),
        |path| std::fs::read_to_string(path),
    )
}

fn push_unique_host(hosts: &mut Vec<String>, candidate: &str) {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return;
    }
    if !hosts
        .iter()
        .any(|existing| existing.eq_ignore_ascii_case(trimmed))
    {
        hosts.push(trimmed.to_owned());
    }
}

/// Computes the effective HTTP `Host` allow-list from loopback hosts, `server.host`, and
/// configured `server.allowed_hosts`.
#[must_use]
pub fn build_allowed_hosts(server: &ServerConfig) -> Vec<String> {
    let mut hosts = Vec::new();
    for loopback in ["localhost", "127.0.0.1", "::1", "[::1]"] {
        push_unique_host(&mut hosts, loopback);
    }
    let configured_host = server.host.trim();
    if !configured_host.is_empty() {
        push_unique_host(&mut hosts, configured_host);
        if let Ok(IpAddr::V6(v6)) = configured_host.parse::<IpAddr>() {
            push_unique_host(&mut hosts, &format!("[{v6}]"));
        }
    }
    for extra in &server.allowed_hosts {
        push_unique_host(&mut hosts, extra);
        if let Ok(IpAddr::V6(v6)) = extra.trim().parse::<IpAddr>() {
            push_unique_host(&mut hosts, &format!("[{v6}]"));
        }
    }
    hosts
}

/// Builds the `rmcp` Streamable HTTP server configuration with explicit SSE keep-alive,
/// `Host` allow-list, and optional `Origin` allow-list.
pub fn build_mcp_server_config(
    server: &ServerConfig,
    sse_keep_alive: Option<Duration>,
) -> StreamableHttpServerConfig {
    let mut cfg = StreamableHttpServerConfig::default()
        .with_sse_keep_alive(sse_keep_alive)
        .with_allowed_hosts(build_allowed_hosts(server));
    if !server.allowed_origins.is_empty() {
        cfg = cfg.with_allowed_origins(server.allowed_origins.clone());
    }
    cfg
}

/// Shared application state for Axum management routes.
#[derive(Clone)]
struct HttpAppState {
    broker: BrokerService,
    admin_token: Option<SessionSecret>,
}

impl FromRef<HttpAppState> for BrokerService {
    fn from_ref(state: &HttpAppState) -> Self {
        state.broker.clone()
    }
}

#[derive(Clone)]
struct HttpSecurityState {
    allowed_hosts: Arc<Vec<String>>,
    allowed_origins: Arc<Vec<String>>,
}

/// Splits a `Host` header value or URI authority into `(bare_host, optional_port)`.
/// Handles IPv6 bracketed forms like `[::1]:7337` and `[::1]` as well as unbracketed
/// IPv6 literals from config, failing closed (`None`) on trailing garbage or invalid ports.
fn split_host_and_port(raw: &str) -> Option<(&str, Option<u16>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(after_open) = trimmed.strip_prefix('[') {
        let close_idx = after_open.find(']')?;
        let host = &after_open[..close_idx];
        if host.is_empty() {
            return None;
        }
        let rest = &after_open[close_idx + 1..];
        if rest.is_empty() {
            return Some((host, None));
        }
        let port_str = rest.strip_prefix(':')?;
        if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let port = port_str.parse::<u16>().ok()?;
        return Some((host, Some(port)));
    }
    if trimmed.contains('[') || trimmed.contains(']') {
        return None;
    }
    match trimmed.matches(':').count() {
        0 => Some((trimmed, None)),
        1 => {
            let (host, port_str) = trimmed.split_once(':')?;
            if host.is_empty()
                || port_str.is_empty()
                || !port_str.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            let port = port_str.parse::<u16>().ok()?;
            Some((host, Some(port)))
        }
        _ => {
            // Unbracketed IPv6 literal (e.g. `::1` in config without port).
            trimmed.parse::<std::net::Ipv6Addr>().ok()?;
            Some((trimmed, None))
        }
    }
}

fn host_is_allowed(raw_host: &str, allowed_hosts: &[String]) -> bool {
    let Some((req_host, req_port)) = split_host_and_port(raw_host) else {
        return false;
    };
    allowed_hosts.iter().any(|allowed| {
        let Some((allowed_host, allowed_port)) = split_host_and_port(allowed) else {
            return false;
        };
        if !req_host.eq_ignore_ascii_case(allowed_host) {
            return false;
        }
        match allowed_port {
            Some(port) => req_port == Some(port),
            None => true,
        }
    })
}

fn origin_is_allowed(raw_origin: &str, allowed_origins: &[String]) -> bool {
    let trimmed = raw_origin.trim();
    if trimmed.is_empty() {
        return true;
    }
    allowed_origins
        .iter()
        .any(|allowed| allowed.eq_ignore_ascii_case(trimmed))
}

async fn http_security_middleware(
    State(security): State<HttpSecurityState>,
    request: Request,
    next: Next,
) -> Response {
    let mut host_headers = request.headers().get_all(HOST).iter();
    let host_value = match (host_headers.next(), host_headers.next()) {
        (Some(_), Some(_)) => {
            return (
                StatusCode::FORBIDDEN,
                Json(ApiErrorResponse::new(
                    "duplicate Host headers are not allowed",
                )),
            )
                .into_response();
        }
        (Some(val), None) => match val.to_str() {
            Ok(text) => Some(text.to_owned()),
            Err(_) => {
                return (
                    StatusCode::FORBIDDEN,
                    Json(ApiErrorResponse::new("invalid UTF-8 in Host header")),
                )
                    .into_response();
            }
        },
        (None, _) => request.uri().authority().map(|a| a.as_str().to_owned()),
    };

    let Some(ref host) = host_value else {
        return (
            StatusCode::FORBIDDEN,
            Json(ApiErrorResponse::new("missing Host header")),
        )
            .into_response();
    };
    if !host_is_allowed(host, &security.allowed_hosts) {
        return (
            StatusCode::FORBIDDEN,
            Json(ApiErrorResponse::new(format!("disallowed Host: {host}"))),
        )
            .into_response();
    }

    for raw_origin in request.headers().get_all(ORIGIN) {
        let Ok(origin) = raw_origin.to_str() else {
            return (
                StatusCode::FORBIDDEN,
                Json(ApiErrorResponse::new("invalid UTF-8 in Origin header")),
            )
                .into_response();
        };
        if !origin_is_allowed(origin, &security.allowed_origins) {
            return (
                StatusCode::FORBIDDEN,
                Json(ApiErrorResponse::new(format!(
                    "disallowed Origin: {}",
                    origin.trim()
                ))),
            )
                .into_response();
        }
    }

    next.run(request).await
}

/// Shared JSON request body extractor that enforces `Content-Type: application/json`
/// and maps Axum extraction rejections into [`ApiErrorResponse`] envelopes.
struct JsonBody<T>(T);

impl<S, T> FromRequest<S> for JsonBody<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = Response;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(value)) => Ok(Self(value)),
            Err(rejection) => {
                let (status, message) = match rejection {
                    JsonRejection::MissingJsonContentType(_) => (
                        StatusCode::UNSUPPORTED_MEDIA_TYPE,
                        "missing or invalid Content-Type header; expected application/json"
                            .to_owned(),
                    ),
                    JsonRejection::BytesRejection(err) => (err.status(), err.body_text()),
                    JsonRejection::JsonDataError(err) => (
                        StatusCode::BAD_REQUEST,
                        format!("invalid request body: {err}"),
                    ),
                    JsonRejection::JsonSyntaxError(err) => (
                        StatusCode::BAD_REQUEST,
                        format!("invalid request body: {err}"),
                    ),
                    other => (other.status(), other.body_text()),
                };
                Err((status, Json(ApiErrorResponse::new(message))).into_response())
            }
        }
    }
}

/// Builds the Axum router mounting Streamable HTTP MCP at `config.server.mcp_path`,
/// `/healthz` for liveness and SQLite readiness checks, `POST /query` for uniform read queries,
/// `POST /sessions/register` for loopback hook/wrapper pre-registration, `GET /messages/{id}` and
/// `POST /messages/{id}/status` for message inspection/acks, `POST /messages/{send,wait,revoke}`,
/// and `POST /waiters/cancel` for unblocking parked `wait` listeners.
pub fn build_router(broker: BrokerService, config: &AppConfig) -> Router {
    build_router_with_sse_keep_alive(broker, config, Some(DEFAULT_SSE_KEEP_ALIVE))
}

/// Builds the Axum router with a custom SSE keep-alive interval (primarily for tests).
pub fn build_router_with_sse_keep_alive(
    broker: BrokerService,
    config: &AppConfig,
    sse_keep_alive: Option<Duration>,
) -> Router {
    build_router_with_shutdown(broker, config, sse_keep_alive, CancellationToken::new())
}

fn build_router_with_shutdown(
    broker: BrokerService,
    config: &AppConfig,
    sse_keep_alive: Option<Duration>,
    mcp_cancellation_token: CancellationToken,
) -> Router {
    let mcp_broker = broker.clone();
    let session_cancellations = McpSessionCancellations::new();
    let handler_cancellations = session_cancellations.clone();
    let mut mcp_server_config = build_mcp_server_config(&config.server, sse_keep_alive)
        .with_cancellation_token(mcp_cancellation_token);
    mcp_server_config.session_store = Some(Arc::new(BrokerMcpSessionStore {
        broker: broker.clone(),
    }));
    let mcp_service = StreamableHttpService::new(
        move || {
            Ok(BrokerMcpHandler::with_session_cancellations(
                mcp_broker.clone(),
                handler_cancellations.clone(),
            ))
        },
        Arc::new(build_session_manager()),
        mcp_server_config,
    );
    let lifecycle_state = McpLifecycleState {
        cancellations: session_cancellations,
        broker: broker.clone(),
        streams: McpStreamTracker::new(DEFAULT_SSE_DROP_GRACE_WINDOW),
    };
    let mcp_router =
        Router::new()
            .fallback_service(mcp_service)
            .layer(middleware::from_fn_with_state(
                lifecycle_state,
                mcp_lifecycle_middleware,
            ));

    let home = std::env::var_os("HOME").map(PathBuf::from);
    let admin_token = match resolve_admin_token(&config.server, home.as_deref()) {
        Ok(token) => token,
        Err(err) => {
            tracing::warn!(
                error = %err,
                "failed to resolve server admin token; `POST /waiters/cancel` with `all: true` remains disabled"
            );
            None
        }
    };
    let federation_broker = broker.clone();
    let app_state = HttpAppState {
        broker,
        admin_token,
    };
    let security_state = HttpSecurityState {
        allowed_hosts: Arc::new(build_allowed_hosts(&config.server)),
        allowed_origins: Arc::new(config.server.allowed_origins.clone()),
    };

    let mut router = Router::new()
        .route("/healthz", get(healthz_handler))
        .route("/query", post(query_handler))
        .route("/sessions/register", post(register_session_handler))
        .route("/messages/{id}", get(get_message_handler))
        .route("/messages/{id}/status", post(update_message_status_handler))
        .route("/messages/send", post(send_message_handler))
        .route("/messages/wait", post(wait_for_message_handler))
        .route("/messages/revoke", post(revoke_message_handler))
        .route("/waiters/cancel", post(cancel_waiters_handler))
        .with_state(app_state);

    if let Some(federation) = federation_broker.federation() {
        let mut federation_router =
            Router::new().route("/federation/ingest", post(federation_ingest_handler));
        if federation.is_relay() {
            federation_router = federation_router
                .route("/federation/pull", post(federation_pull_handler))
                .route("/federation/pull/ack", post(federation_pull_ack_handler));
        }
        let federation_router = federation_router
            .route_layer(middleware::from_fn_with_state(
                federation_broker.clone(),
                federation_peer_auth_middleware,
            ))
            .with_state(federation_broker);
        router = router.merge(federation_router);
    }

    router
        .nest(&config.server.mcp_path, mcp_router)
        .layer(RequestBodyLimitLayer::new(MAX_HTTP_BODY_BYTES))
        .layer(middleware::from_fn_with_state(
            security_state,
            http_security_middleware,
        ))
}

#[derive(Clone)]
struct McpLifecycleState {
    cancellations: McpSessionCancellations,
    broker: BrokerService,
    streams: McpStreamTracker,
}

#[derive(Clone)]
struct McpStreamTracker {
    inner: Arc<Mutex<BTreeMap<String, McpStreamEntry>>>,
    grace_window: Duration,
}

struct McpStreamEntry {
    active_get_streams: usize,
    pending_cleanup: Option<(u64, CancellationToken)>,
    next_cleanup_id: u64,
}

impl McpStreamTracker {
    fn new(grace_window: Duration) -> Self {
        Self {
            inner: Arc::new(Mutex::new(BTreeMap::new())),
            grace_window,
        }
    }

    fn on_get_stream_open(&self, mcp_session_id: &str) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = guard
            .entry(mcp_session_id.to_owned())
            .or_insert(McpStreamEntry {
                active_get_streams: 0,
                pending_cleanup: None,
                next_cleanup_id: 0,
            });
        entry.active_get_streams = entry.active_get_streams.saturating_add(1);
        if let Some((_, token)) = entry.pending_cleanup.take() {
            token.cancel();
        }
    }

    fn cancel_cleanup(&self, mcp_session_id: &str) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(mut entry) = guard.remove(mcp_session_id)
            && let Some((_, token)) = entry.pending_cleanup.take()
        {
            token.cancel();
        }
    }

    fn on_get_stream_drop(&self, mcp_session_id: String, broker: BrokerService) {
        let scheduled = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = guard.get_mut(&mcp_session_id) {
                entry.active_get_streams = entry.active_get_streams.saturating_sub(1);
                if entry.active_get_streams == 0 {
                    entry.next_cleanup_id = entry.next_cleanup_id.wrapping_add(1);
                    let cleanup_id = entry.next_cleanup_id;
                    let token = CancellationToken::new();
                    if let Some((_, prev)) =
                        entry.pending_cleanup.replace((cleanup_id, token.clone()))
                    {
                        prev.cancel();
                    }
                    Some((cleanup_id, token))
                } else {
                    None
                }
            } else {
                None
            }
        };

        if let Some((cleanup_id, token)) = scheduled {
            let tracker = self.clone();
            let grace_window = self.grace_window;
            tokio::spawn(async move {
                tokio::select! {
                    biased;
                    () = token.cancelled() => return,
                    () = tokio::time::sleep(grace_window) => {}
                }
                if tracker.take_if_idle(&mcp_session_id, cleanup_id) {
                    let removed = broker.unregister_claude_channel_by_mcp_session(&mcp_session_id);
                    if !removed.is_empty() {
                        tracing::debug!(
                            mcp_session_id = mcp_session_id.as_str(),
                            sessions = ?removed,
                            "retired disconnected Claude MCP push channel after grace window"
                        );
                    }
                }
            });
        }
    }

    fn take_if_idle(&self, mcp_session_id: &str, cleanup_id: u64) -> bool {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let should_remove = guard.get(mcp_session_id).is_some_and(|entry| {
            entry.active_get_streams == 0
                && entry
                    .pending_cleanup
                    .as_ref()
                    .is_some_and(|(id, _)| *id == cleanup_id)
        });
        if should_remove {
            guard.remove(mcp_session_id);
            true
        } else {
            false
        }
    }
}

struct DropTrackingStream<F: FnOnce() + Send + Unpin + 'static> {
    inner: BodyDataStream,
    only_if_incomplete: bool,
    completed: bool,
    on_drop: Option<F>,
}

impl<F: FnOnce() + Send + Unpin + 'static> DropTrackingStream<F> {
    fn on_any_drop(inner: Body, on_drop: F) -> Self {
        Self {
            inner: inner.into_data_stream(),
            only_if_incomplete: false,
            completed: false,
            on_drop: Some(on_drop),
        }
    }

    fn on_aborted_drop(inner: Body, on_drop: F) -> Self {
        let completed = inner.is_end_stream();
        Self {
            inner: inner.into_data_stream(),
            only_if_incomplete: true,
            completed,
            on_drop: Some(on_drop),
        }
    }
}

impl<F: FnOnce() + Send + Unpin + 'static> Drop for DropTrackingStream<F> {
    fn drop(&mut self) {
        if (!self.only_if_incomplete || !self.completed)
            && let Some(on_drop) = self.on_drop.take()
        {
            on_drop();
        }
    }
}

impl<F: FnOnce() + Send + Unpin + 'static> Stream for DropTrackingStream<F> {
    type Item = Result<Bytes, axum::Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        let poll = Pin::new(&mut this.inner).poll_next(cx);
        if matches!(poll, Poll::Ready(None)) {
            this.completed = true;
        }
        poll
    }
}

struct PreResponseCancelGuard {
    token: Option<CancellationToken>,
}

impl PreResponseCancelGuard {
    const fn armed(token: CancellationToken) -> Self {
        Self { token: Some(token) }
    }

    fn disarm(&mut self) {
        self.token = None;
    }
}

impl Drop for PreResponseCancelGuard {
    fn drop(&mut self) {
        if let Some(token) = self.token.take() {
            token.cancel();
        }
    }
}

fn is_event_stream_content_type(headers: &HeaderMap) -> bool {
    headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|val| val.to_str().ok())
        .is_some_and(|raw| {
            raw.trim()
                .get(.."text/event-stream".len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("text/event-stream"))
        })
}

async fn mcp_lifecycle_middleware(
    State(state): State<McpLifecycleState>,
    mut request: Request,
    next: Next,
) -> Response {
    let method = request.method().clone();
    let mcp_session_id = request
        .headers()
        .get("mcp-session-id")
        .and_then(|val| val.to_str().ok())
        .map(str::to_owned);

    match method {
        Method::DELETE => {
            if let Some(ref mcp_session_id) = mcp_session_id {
                state.cancellations.cancel_session(mcp_session_id);
                state.streams.cancel_cleanup(mcp_session_id);
            }
            // `rmcp`'s `handle_delete` invokes `BrokerMcpSessionStore::delete` once; do not
            // duplicate `broker.delete_mcp_session` here.
            next.run(request).await
        }
        Method::GET => {
            let response = next.run(request).await;
            if let Some(mcp_id) = mcp_session_id
                && response.status().is_success()
            {
                state.streams.on_get_stream_open(&mcp_id);
                let streams = state.streams.clone();
                let broker = state.broker.clone();
                return response.map(|body| {
                    Body::from_stream(DropTrackingStream::on_any_drop(body, move || {
                        streams.on_get_stream_drop(mcp_id, broker);
                    }))
                });
            }
            response
        }
        Method::POST => {
            if mcp_session_id.is_some() {
                let req_cancel = CancellationToken::new();
                request
                    .extensions_mut()
                    .insert(McpRequestCancelToken(req_cancel.clone()));
                let mut pre_guard = PreResponseCancelGuard::armed(req_cancel.clone());
                let response = next.run(request).await;
                pre_guard.disarm();
                if response.status().is_success()
                    && is_event_stream_content_type(response.headers())
                {
                    return response.map(|body| {
                        Body::from_stream(DropTrackingStream::on_aborted_drop(body, move || {
                            req_cancel.cancel();
                        }))
                    });
                }
                return response;
            }
            next.run(request).await
        }
        _ => next.run(request).await,
    }
}

/// Runs the HTTP server on `listener` until `shutdown` completes.
pub async fn serve<F>(
    listener: TcpListener,
    broker: BrokerService,
    config: &AppConfig,
    shutdown: F,
) -> Result<(), std::io::Error>
where
    F: Future<Output = ()> + Send + 'static,
{
    serve_with_sse_keep_alive(
        listener,
        broker,
        config,
        Some(DEFAULT_SSE_KEEP_ALIVE),
        shutdown,
    )
    .await
}

/// Runs the HTTP server on `listener` with a custom SSE keep-alive interval until `shutdown` completes.
///
/// When `shutdown` fires, parked `wait` listeners are immediately drained with
/// `broker_restarting: true` and given a short grace window to flush their JSON-RPC responses
/// before lingering MCP SSE streams are closed.
pub async fn serve_with_sse_keep_alive<F>(
    listener: TcpListener,
    broker: BrokerService,
    config: &AppConfig,
    sse_keep_alive: Option<Duration>,
    shutdown: F,
) -> Result<(), std::io::Error>
where
    F: Future<Output = ()> + Send + 'static,
{
    let mcp_cancellation = CancellationToken::new();
    let router = build_router_with_shutdown(
        broker.clone(),
        config,
        sse_keep_alive,
        mcp_cancellation.clone(),
    );
    let shutdown_broker = broker.clone();
    let graceful_shutdown = async move {
        shutdown.await;
        let drained = shutdown_broker.begin_shutdown();
        tracing::info!(
            drained_waiters = drained,
            "broker shutdown requested; draining parked listeners"
        );
        if drained > 0 {
            let deadline = tokio::time::Instant::now() + SHUTDOWN_WAITER_DRAIN_TIMEOUT;
            while shutdown_broker.active_waiter_count() > 0
                && tokio::time::Instant::now() < deadline
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            // Allow flushed JSON-RPC responses to finish writing before tearing down MCP streams.
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        mcp_cancellation.cancel();
    };
    let serve_result = axum::serve(listener, router)
        .with_graceful_shutdown(graceful_shutdown)
        .await;
    broker.shutdown_wake_tasks().await;
    serve_result
}

type BackgroundTaskSpawner =
    Box<dyn FnOnce(CancellationToken) -> tokio::task::JoinHandle<()> + Send>;

/// Named [`CancellationToken`]-scoped background daemon task supervised by
/// [`serve_with_background_tasks`].
pub struct BackgroundTask {
    name: Cow<'static, str>,
    spawn: BackgroundTaskSpawner,
}

impl BackgroundTask {
    /// Creates a supervised background task from a closure that spawns a Tokio task
    /// observing the provided [`CancellationToken`].
    #[must_use]
    pub fn new<F>(name: impl Into<Cow<'static, str>>, spawn: F) -> Self
    where
        F: FnOnce(CancellationToken) -> tokio::task::JoinHandle<()> + Send + 'static,
    {
        Self {
            name: name.into(),
            spawn: Box::new(spawn),
        }
    }

    /// Creates a supervised background task from a factory returning a future that
    /// observes the provided [`CancellationToken`].
    #[must_use]
    pub fn from_future<F, Fut>(name: impl Into<Cow<'static, str>>, task: F) -> Self
    where
        F: FnOnce(CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        Self::new(name, move |cancel| tokio::spawn(task(cancel)))
    }

    /// Returns the diagnostic name of this background task.
    #[must_use]
    pub fn name(&self) -> &str {
        self.name.as_ref()
    }

    fn start(self) -> RunningBackgroundTask {
        let cancel = CancellationToken::new();
        let handle = (self.spawn)(cancel.clone());
        RunningBackgroundTask {
            name: self.name,
            _cancel_on_drop: CancelOnDrop(cancel.clone()),
            cancel,
            handle,
        }
    }
}

impl fmt::Debug for BackgroundTask {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BackgroundTask")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

struct RunningBackgroundTask {
    name: Cow<'static, str>,
    cancel: CancellationToken,
    _cancel_on_drop: CancelOnDrop,
    handle: tokio::task::JoinHandle<()>,
}

/// Builds the supervised [`BackgroundTask`] running [`BrokerService::spawn_unread_alert_sweeper`].
#[must_use]
pub fn unread_alert_sweeper_task(broker: &BrokerService) -> BackgroundTask {
    let sweeper_broker = broker.clone();
    BackgroundTask::new("unread-alert-sweeper", move |cancel| {
        sweeper_broker.spawn_unread_alert_sweeper(cancel)
    })
}

/// Builds the supervised [`BackgroundTask`] running [`BrokerService::spawn_federation_forwarder`].
#[must_use]
pub fn federation_forwarder_task(broker: &BrokerService) -> BackgroundTask {
    let forwarder_broker = broker.clone();
    BackgroundTask::new("federation-forwarder", move |cancel| {
        forwarder_broker.spawn_federation_forwarder(cancel)
    })
}

/// Runs the HTTP server on `listener` alongside an ordered list of supervised
/// [`CancellationToken`]-scoped background tasks until `shutdown` completes.
///
/// Tasks are spawned in list order (`[0, 1, ..., n - 1]`) before HTTP serving starts.
/// When `shutdown` fires (or if the HTTP server returns early), every task is cancelled and
/// awaited sequentially in reverse startup order (LIFO: `n - 1` down to `0`) so later-registered
/// workers finish cleanly before earlier foundational tasks are torn down.
pub async fn serve_with_background_tasks<F>(
    listener: TcpListener,
    broker: BrokerService,
    config: &AppConfig,
    sse_keep_alive: Option<Duration>,
    tasks: Vec<BackgroundTask>,
    shutdown: F,
) -> Result<(), std::io::Error>
where
    F: Future<Output = ()> + Send + 'static,
{
    let running: Vec<RunningBackgroundTask> =
        tasks.into_iter().map(BackgroundTask::start).collect();

    let serve_result =
        serve_with_sse_keep_alive(listener, broker, config, sse_keep_alive, shutdown).await;

    for task in running.into_iter().rev() {
        let RunningBackgroundTask {
            name,
            cancel,
            _cancel_on_drop,
            handle,
        } = task;
        cancel.cancel();
        if let Err(err) = handle.await {
            tracing::warn!(
                task = %name,
                error = %err,
                "background daemon task failed during shutdown"
            );
        }
    }

    serve_result
}

/// Runs the HTTP server on `listener` alongside a supervised background unread-alert sweeper
/// until `shutdown` completes.
///
/// Thin wrapper around [`serve_with_background_tasks`] supervising [`unread_alert_sweeper_task`].
pub async fn serve_with_unread_alert_sweeper<F>(
    listener: TcpListener,
    broker: BrokerService,
    config: &AppConfig,
    sse_keep_alive: Option<Duration>,
    shutdown: F,
) -> Result<(), std::io::Error>
where
    F: Future<Output = ()> + Send + 'static,
{
    let sweeper = unread_alert_sweeper_task(&broker);
    serve_with_background_tasks(
        listener,
        broker,
        config,
        sse_keep_alive,
        vec![sweeper],
        shutdown,
    )
    .await
}

async fn healthz_handler(
    State(broker): State<BrokerService>,
) -> (StatusCode, Json<HealthResponse>) {
    if broker.is_shutting_down() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(HealthResponse::degraded("broker shutting down".to_owned())),
        );
    }
    match broker.health_metrics().await {
        Ok(metrics) => (
            StatusCode::OK,
            Json(HealthResponse::ok(
                crate::VERSION,
                metrics.active_sessions,
                metrics.pending_messages,
                metrics.channel_subscribers,
                metrics.mcp_tools_listed_count,
            )),
        ),
        Err(err) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(HealthResponse::degraded(err.to_string())),
        ),
    }
}

/// Cancels an associated [`CancellationToken`] when dropped (e.g. when an HTTP client disconnects
/// mid-request on `POST /messages/wait` or `POST /messages/send` with `wait_reply_seconds`).
struct CancelOnDrop(CancellationToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

fn has_non_empty_secret(secret: Option<&str>) -> bool {
    secret.is_some_and(|value| !value.trim().is_empty())
}

fn message_domain_error_status(err: &DomainError, provided_secret: bool) -> StatusCode {
    match err {
        DomainError::UnauthorizedSession { .. } => {
            if provided_secret {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::UNAUTHORIZED
            }
        }
        DomainError::PolicyDenied { .. }
        | DomainError::UnauthorizedAck { .. }
        | DomainError::ForbiddenMessageBodyScope { .. }
        | DomainError::SpoofedFederationOrigin { .. } => StatusCode::FORBIDDEN,
        DomainError::SessionNotBound => StatusCode::UNAUTHORIZED,
        DomainError::UnknownTargetSession { .. }
        | DomainError::UnknownRemoteNode { .. }
        | DomainError::UnknownMessage { .. }
        | DomainError::UnknownOutboxEntry { .. } => StatusCode::NOT_FOUND,
        DomainError::MessageNotRevocable { .. }
        | DomainError::IdempotencyConflict { .. }
        | DomainError::InvalidAckTransition { .. }
        | DomainError::InvalidOutboxTransition { .. }
        | DomainError::DuplicateEnvelope { .. } => StatusCode::CONFLICT,
        DomainError::InvalidSessionId { .. }
        | DomainError::InvalidNodeId { .. }
        | DomainError::InvalidPeerAddress { .. }
        | DomainError::InvalidEnvelopeId { .. }
        | DomainError::InvalidSessionSecret { .. }
        | DomainError::InvalidIdempotencyKey { .. }
        | DomainError::IdempotencyKeyUnsupported { .. }
        | DomainError::InvalidMessageId { .. }
        | DomainError::InvalidOutboxId { .. }
        | DomainError::InvalidFederationEnvelopeKind { .. }
        | DomainError::InvalidFederationOutboxState { .. }
        | DomainError::InvalidOutboxPayload { .. }
        | DomainError::InvalidTimestamp { .. }
        | DomainError::InvalidVendor { .. }
        | DomainError::InvalidConversationId { .. }
        | DomainError::InvalidSessionMetadata { .. }
        | DomainError::InvalidDeliveryState { .. }
        | DomainError::InvalidAckState { .. }
        | DomainError::InvalidAckStatus { .. }
        | DomainError::InvalidAckNote { .. }
        | DomainError::InvalidAckTimeout { .. }
        | DomainError::InvalidRegisterMode { .. }
        | DomainError::InvalidRecipientStatus { .. }
        | DomainError::EmptyWorkspace
        | DomainError::NixStoreWorkspace { .. }
        | DomainError::EmptyMessageBody
        | DomainError::MessageBodyTooLarge { .. }
        | DomainError::InvalidMessageMetadata { .. }
        | DomainError::MissingRecipientTarget
        | DomainError::AmbiguousRecipientTarget
        | DomainError::MissingMaxRecipients
        | DomainError::InvalidRecipientBounds { .. }
        | DomainError::RecipientCountGuardFailed { .. }
        | DomainError::FederationDisabled { .. }
        | DomainError::CrossNodeFilterUnsupported { .. }
        | DomainError::WaitReplyUnsupported { .. }
        | DomainError::InvalidQueryTimeBounds { .. }
        | DomainError::InvalidQueryAgeBounds { .. }
        | DomainError::InvalidQueryLimit { .. }
        | DomainError::InvalidQueryGroupBy { .. }
        | DomainError::InvalidQuerySort { .. }
        | DomainError::InvalidQueryFilter { .. } => StatusCode::BAD_REQUEST,
    }
}

fn message_error_status(err: &BrokerError, provided_secret: bool) -> StatusCode {
    match err {
        BrokerError::Domain(domain) | BrokerError::Storage(StorageError::Domain(domain)) => {
            message_domain_error_status(domain, provided_secret)
        }
        BrokerError::InvalidTimeout { .. } => StatusCode::BAD_REQUEST,
        BrokerError::UnknownTargetSession { .. } => StatusCode::NOT_FOUND,
        BrokerError::Storage(
            StorageError::Sqlite(_)
            | StorageError::Serialization(_)
            | StorageError::Io { .. }
            | StorageError::SchemaVersionTooNew { .. },
        ) => StatusCode::SERVICE_UNAVAILABLE,
        BrokerError::Storage(StorageError::Unsupported(_)) => StatusCode::NOT_IMPLEMENTED,
    }
}

fn domain_error_status(err: &DomainError, provided_secret: bool) -> StatusCode {
    if matches!(err, DomainError::UnauthorizedSession { .. }) {
        if provided_secret {
            StatusCode::FORBIDDEN
        } else {
            StatusCode::CONFLICT
        }
    } else {
        StatusCode::BAD_REQUEST
    }
}

fn register_error_status(err: &BrokerError, provided_secret: bool) -> StatusCode {
    match err {
        BrokerError::Domain(domain) | BrokerError::Storage(StorageError::Domain(domain)) => {
            domain_error_status(domain, provided_secret)
        }
        BrokerError::InvalidTimeout { .. } => StatusCode::BAD_REQUEST,
        BrokerError::UnknownTargetSession { .. } => StatusCode::NOT_FOUND,
        BrokerError::Storage(
            StorageError::Sqlite(_)
            | StorageError::Serialization(_)
            | StorageError::Io { .. }
            | StorageError::SchemaVersionTooNew { .. },
        ) => StatusCode::SERVICE_UNAVAILABLE,
        BrokerError::Storage(StorageError::Unsupported(_)) => StatusCode::NOT_IMPLEMENTED,
    }
}

async fn register_session_handler(
    State(broker): State<BrokerService>,
    JsonBody(params): JsonBody<RegisterSessionRequest>,
) -> Response {
    let provided_secret = has_non_empty_secret(params.session_secret.as_deref());

    match broker
        .register_with_awareness_mode(params, None, None, None, false)
        .await
    {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => {
            let status = register_error_status(&err, provided_secret);
            (status, Json(ApiErrorResponse::new(err.to_string()))).into_response()
        }
    }
}

fn query_contains_forbidden_secret_param(raw_query: Option<&str>) -> bool {
    raw_query.is_some_and(|query| {
        query.split('&').any(|pair| {
            let key = pair.split('=').next().unwrap_or("");
            key.eq_ignore_ascii_case("session_secret") || key.eq_ignore_ascii_case("secret")
        })
    })
}

fn extract_auth_header<'a>(
    headers: &'a HeaderMap,
    name: &'static str,
) -> Result<Option<&'a str>, String> {
    let Some(raw) = headers.get(name) else {
        return Ok(None);
    };
    let text = raw
        .to_str()
        .map_err(|_| format!("invalid UTF-8 in {name} header"))?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(trimmed))
    }
}

fn query_error_status(err: &BrokerError, provided_secret: bool) -> StatusCode {
    message_error_status(err, provided_secret)
}

struct ApiError(StatusCode, String);

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self(status, message.into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(ApiErrorResponse::new(self.1))).into_response()
    }
}

fn extract_header_auth<'a>(
    headers: &'a HeaderMap,
    raw_query: Option<&str>,
    required: bool,
) -> Result<Option<(&'a str, &'a str)>, ApiError> {
    let session_id = extract_auth_header(headers, HEADER_SESSION_ID)
        .map_err(|msg| ApiError::new(StatusCode::BAD_REQUEST, msg))?;
    let session_secret = extract_auth_header(headers, HEADER_SESSION_SECRET)
        .map_err(|msg| ApiError::new(StatusCode::BAD_REQUEST, msg))?;

    let credentials = match (session_id, session_secret) {
        (Some(id), Some(secret)) => Some((id, secret)),
        (Some(_), None) => {
            return Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "missing required X-Agentelegraph-Session-Secret header",
            ));
        }
        (None, Some(_)) => {
            return Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "missing required X-Agentelegraph-Session-Id header",
            ));
        }
        (None, None) if required => {
            return Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "missing required X-Agentelegraph-Session-Id header",
            ));
        }
        (None, None) => None,
    };

    if query_contains_forbidden_secret_param(raw_query) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "session secrets must be passed via the X-Agentelegraph-Session-Secret header, never in query parameters",
        ));
    }

    Ok(credentials)
}

fn extract_required_header_auth<'a>(
    headers: &'a HeaderMap,
    raw_query: Option<&str>,
) -> Result<(&'a str, &'a str), ApiError> {
    match extract_header_auth(headers, raw_query, true)? {
        Some(creds) => Ok(creds),
        None => Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "missing required X-Agentelegraph-Session-Id header",
        )),
    }
}

async fn query_handler(
    State(broker): State<BrokerService>,
    headers: HeaderMap,
    RawQuery(raw_query): RawQuery,
    JsonBody(query): JsonBody<BrokerQuery>,
) -> Response {
    let requires_auth = query.effective_include_body();
    let header_creds = match extract_header_auth(&headers, raw_query.as_deref(), requires_auth) {
        Ok(creds) => creds,
        Err(err) => return err.into_response(),
    };

    let provided_secret = header_creds.is_some();
    let caller = match header_creds {
        Some((session_id, session_secret)) => {
            match broker
                .resolve_authorized_session(None, Some(session_id), Some(session_secret))
                .await
            {
                Ok(caller) => Some(caller),
                Err(err) => {
                    let status = query_error_status(&err, provided_secret);
                    return (status, Json(ApiErrorResponse::new(err.to_string()))).into_response();
                }
            }
        }
        None => None,
    };

    match broker.query(query, caller.as_ref()).await {
        Ok(envelope) => (StatusCode::OK, Json(envelope)).into_response(),
        Err(err) => {
            let status = query_error_status(&err, provided_secret);
            (status, Json(ApiErrorResponse::new(err.to_string()))).into_response()
        }
    }
}

fn parse_message_id_path(raw_id: &str) -> Result<i64, ApiError> {
    raw_id.trim().parse::<i64>().map_err(|_| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("invalid message_id path segment: \"{raw_id}\""),
        )
    })
}

async fn get_message_handler(
    State(broker): State<BrokerService>,
    Path(raw_id): Path<String>,
    headers: HeaderMap,
    RawQuery(raw_query): RawQuery,
) -> Response {
    let (session_id, session_secret) =
        match extract_required_header_auth(&headers, raw_query.as_deref()) {
            Ok(auth) => auth,
            Err(err) => return err.into_response(),
        };
    let message_id = match parse_message_id_path(&raw_id) {
        Ok(id) => id,
        Err(err) => return err.into_response(),
    };

    match broker
        .get_message(Some(session_id), Some(session_secret), message_id, None)
        .await
    {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => {
            let status = message_error_status(&err, true);
            (status, Json(ApiErrorResponse::new(err.to_string()))).into_response()
        }
    }
}

async fn update_message_status_handler(
    State(broker): State<BrokerService>,
    Path(raw_id): Path<String>,
    headers: HeaderMap,
    JsonBody(request): JsonBody<UpdateMessageStatusRequest>,
) -> Response {
    let message_id = match parse_message_id_path(&raw_id) {
        Ok(id) => id,
        Err(err) => return err.into_response(),
    };

    let header_session_id = match extract_auth_header(&headers, HEADER_SESSION_ID) {
        Ok(val) => val,
        Err(msg) => {
            return (StatusCode::BAD_REQUEST, Json(ApiErrorResponse::new(msg))).into_response();
        }
    };
    let header_secret = match extract_auth_header(&headers, HEADER_SESSION_SECRET) {
        Ok(val) => val,
        Err(msg) => {
            return (StatusCode::BAD_REQUEST, Json(ApiErrorResponse::new(msg))).into_response();
        }
    };

    let session_id = request
        .session_id
        .or_else(|| header_session_id.map(str::to_owned));
    let session_secret = request
        .session_secret
        .or_else(|| header_secret.map(str::to_owned));
    let provided_secret = has_non_empty_secret(session_secret.as_deref());

    let params = AckMessageParams {
        message_id,
        status: request.status,
        note: request.note,
        session_id,
        session_secret,
    };

    match broker.ack_message(params, None).await {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => {
            let status = message_error_status(&err, provided_secret);
            (status, Json(ApiErrorResponse::new(err.to_string()))).into_response()
        }
    }
}

async fn send_message_handler(
    State(broker): State<BrokerService>,
    JsonBody(params): JsonBody<SendMessageRequest>,
) -> Response {
    let provided_secret = has_non_empty_secret(params.session_secret.as_deref());
    let cancel = CancellationToken::new();
    let _drop_guard = CancelOnDrop(cancel.clone());

    match broker.send_message_http(params, cancel).await {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => {
            let status = message_error_status(&err, provided_secret);
            (status, Json(ApiErrorResponse::new(err.to_string()))).into_response()
        }
    }
}

async fn wait_for_message_handler(
    State(broker): State<BrokerService>,
    JsonBody(params): JsonBody<WaitForMessageRequest>,
) -> Response {
    let provided_secret = has_non_empty_secret(params.session_secret.as_deref());
    let cancel = CancellationToken::new();
    let _drop_guard = CancelOnDrop(cancel.clone());

    match broker.wait_for_message_http(params, cancel).await {
        Ok((_session_id, resp)) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => {
            let status = message_error_status(&err, provided_secret);
            (status, Json(ApiErrorResponse::new(err.to_string()))).into_response()
        }
    }
}

async fn revoke_message_handler(
    State(broker): State<BrokerService>,
    JsonBody(params): JsonBody<RevokeMessageRequest>,
) -> Response {
    let provided_secret = has_non_empty_secret(params.session_secret.as_deref());

    match broker.revoke_message(params, None).await {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => {
            let status = message_error_status(&err, provided_secret);
            (status, Json(ApiErrorResponse::new(err.to_string()))).into_response()
        }
    }
}

fn extract_admin_token_header(headers: &HeaderMap) -> Result<Option<String>, String> {
    if let Some(token) = extract_auth_header(headers, HEADER_ADMIN_TOKEN)? {
        return Ok(Some(token.to_owned()));
    }
    let Some(raw_auth) = headers.get(AUTHORIZATION) else {
        return Ok(None);
    };
    let text = raw_auth
        .to_str()
        .map_err(|_| "invalid UTF-8 in Authorization header".to_owned())?;
    let trimmed = text.trim();
    if let Some((scheme, rest)) = trimmed.split_once(' ')
        && scheme.eq_ignore_ascii_case("bearer")
    {
        let token = rest.trim();
        if !token.is_empty() {
            return Ok(Some(token.to_owned()));
        }
    }
    Ok(None)
}

async fn cancel_waiters_handler(
    State(state): State<HttpAppState>,
    headers: HeaderMap,
    JsonBody(mut request): JsonBody<CancelWaitersRequest>,
) -> Response {
    let header_session_id = match extract_auth_header(&headers, HEADER_SESSION_ID) {
        Ok(val) => val.map(str::to_owned),
        Err(msg) => {
            return (StatusCode::BAD_REQUEST, Json(ApiErrorResponse::new(msg))).into_response();
        }
    };
    let header_secret = match extract_auth_header(&headers, HEADER_SESSION_SECRET) {
        Ok(val) => val.map(str::to_owned),
        Err(msg) => {
            return (StatusCode::BAD_REQUEST, Json(ApiErrorResponse::new(msg))).into_response();
        }
    };

    if let (Some(body_id), Some(hdr_id)) =
        (request.session_id.as_deref(), header_session_id.as_deref())
        && body_id.trim() != hdr_id
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(ApiErrorResponse::new(
                "conflicting session_id between request body and X-Agentelegraph-Session-Id header",
            )),
        )
            .into_response();
    }
    if request.session_id.is_none() && request.all != Some(true) {
        request.session_id = header_session_id;
    }

    let session_secret = request.session_secret.take().or(header_secret);
    let provided_secret = has_non_empty_secret(session_secret.as_deref());
    let clean_exit = request.clean_exit;
    let target = match request.into_target() {
        Ok(target) => target,
        Err(err) => {
            let message = match std::error::Error::source(&err) {
                Some(source) => format!("{err}: {source}"),
                None => err.to_string(),
            };
            return (
                StatusCode::BAD_REQUEST,
                Json(ApiErrorResponse::new(message)),
            )
                .into_response();
        }
    };

    let cancelled = match target {
        CancelTarget::Session(session_id) => {
            match state
                .broker
                .cancel_waiter_authorized(&session_id, session_secret.as_deref(), clean_exit)
                .await
            {
                Ok(was_cancelled) => usize::from(was_cancelled),
                Err(err) => {
                    let status = message_error_status(&err, provided_secret);
                    return (status, Json(ApiErrorResponse::new(err.to_string()))).into_response();
                }
            }
        }
        CancelTarget::All => {
            let Some(ref expected_token) = state.admin_token else {
                return (
                    StatusCode::FORBIDDEN,
                    Json(ApiErrorResponse::new(
                        "cancelling all waiters is disabled; configure server.admin_token_env or server.admin_token_file to enable it",
                    )),
                )
                    .into_response();
            };
            let provided_token = match extract_admin_token_header(&headers) {
                Ok(token) => token,
                Err(msg) => {
                    return (StatusCode::BAD_REQUEST, Json(ApiErrorResponse::new(msg)))
                        .into_response();
                }
            };
            let Some(raw_token) = provided_token else {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(ApiErrorResponse::new(
                        "missing required admin token (X-Agentelegraph-Admin-Token header) for all: true",
                    )),
                )
                    .into_response();
            };
            let valid = SessionSecret::parse(&raw_token)
                .is_ok_and(|parsed| parsed.constant_time_eq(expected_token));
            if !valid {
                return (
                    StatusCode::FORBIDDEN,
                    Json(ApiErrorResponse::new("invalid admin token")),
                )
                    .into_response();
            }
            state.broker.cancel_all_waiters()
        }
    };

    (StatusCode::OK, Json(CancelWaitersResponse { cancelled })).into_response()
}

/// Verified remote peer [`NodeId`] injected into request extensions by
/// [`federation_peer_auth_middleware`].
#[derive(Debug, Clone, PartialEq, Eq)]
struct AuthenticatedPeerNode(NodeId);

fn extract_federation_peer_credentials(headers: &HeaderMap) -> Option<(NodeId, SessionSecret)> {
    let mut node_headers = headers.get_all(HEADER_FEDERATION_NODE_ID).iter();
    let raw_node_id = match (node_headers.next(), node_headers.next()) {
        (Some(val), None) => val.to_str().ok()?.trim(),
        _ => return None,
    };
    let peer_node = NodeId::parse(raw_node_id).ok()?;

    let mut auth_headers = headers.get_all(AUTHORIZATION).iter();
    let raw_auth = match (auth_headers.next(), auth_headers.next()) {
        (Some(val), None) => val.to_str().ok()?.trim(),
        _ => return None,
    };
    let (scheme, rest) = raw_auth.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let secret = SessionSecret::parse(rest).ok()?;
    Some((peer_node, secret))
}

async fn federation_peer_auth_middleware(
    State(broker): State<BrokerService>,
    mut request: Request,
    next: Next,
) -> Response {
    let Some(federation) = broker.federation() else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiErrorResponse::new("federation is disabled on this node")),
        )
            .into_response();
    };

    let Some((peer_node, candidate_secret)) =
        extract_federation_peer_credentials(request.headers())
    else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(ApiErrorResponse::new("unauthorized federation peer")),
        )
            .into_response();
    };

    let authorized = federation
        .peer(&peer_node)
        .is_some_and(|peer| peer.authenticates_secret(&candidate_secret));
    if !authorized {
        tracing::warn!(
            peer_node = %peer_node,
            "rejected federation request with unknown peer node or invalid bearer secret"
        );
        return (
            StatusCode::UNAUTHORIZED,
            Json(ApiErrorResponse::new("unauthorized federation peer")),
        )
            .into_response();
    }

    request
        .extensions_mut()
        .insert(AuthenticatedPeerNode(peer_node));
    next.run(request).await
}

fn federation_error_status(err: &FederationIngestError) -> StatusCode {
    match err {
        FederationIngestError::FederationDisabled
        | FederationIngestError::RelayModeRequired
        | FederationIngestError::UnknownTargetSession { .. } => StatusCode::NOT_FOUND,
        FederationIngestError::UnknownPeerNode => StatusCode::UNAUTHORIZED,
        FederationIngestError::SpoofedOriginNode { .. }
        | FederationIngestError::ForbiddenSenderSession { .. }
        | FederationIngestError::ForbiddenTargetSession { .. }
        | FederationIngestError::ForbiddenMetadata { .. }
        | FederationIngestError::PolicyDenied { .. }
        | FederationIngestError::UnroutableTargetNode { .. } => StatusCode::FORBIDDEN,
        FederationIngestError::RelaySelfLoop { .. }
        | FederationIngestError::InvalidPayload { .. } => StatusCode::BAD_REQUEST,
        FederationIngestError::UnsupportedEnvelopeKind { .. } => StatusCode::NOT_IMPLEMENTED,
        FederationIngestError::Clock(_) => StatusCode::SERVICE_UNAVAILABLE,
        FederationIngestError::Storage(StorageError::Unsupported(_)) => StatusCode::NOT_IMPLEMENTED,
        FederationIngestError::Storage(StorageError::Domain(_)) => StatusCode::BAD_REQUEST,
        FederationIngestError::Storage(
            StorageError::Sqlite(_)
            | StorageError::Serialization(_)
            | StorageError::Io { .. }
            | StorageError::SchemaVersionTooNew { .. },
        ) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

async fn federation_ingest_handler(
    State(broker): State<BrokerService>,
    Extension(AuthenticatedPeerNode(peer_node)): Extension<AuthenticatedPeerNode>,
    JsonBody(request): JsonBody<IngestRequest>,
) -> Response {
    match broker
        .ingest_federation_envelope(&peer_node, request.envelope)
        .await
    {
        Ok(FederationIngestOutcome::Local(resp)) => (StatusCode::OK, Json(resp)).into_response(),
        Ok(FederationIngestOutcome::Relayed(resp)) => {
            (StatusCode::ACCEPTED, Json(resp)).into_response()
        }
        Err(err) => {
            let status = federation_error_status(&err);
            (status, Json(ApiErrorResponse::new(err.to_string()))).into_response()
        }
    }
}

async fn federation_pull_handler(
    State(broker): State<BrokerService>,
    Extension(AuthenticatedPeerNode(peer_node)): Extension<AuthenticatedPeerNode>,
    JsonBody(request): JsonBody<PullRequest>,
) -> Response {
    match broker.pull_relay_envelopes(&peer_node, request).await {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => {
            let status = federation_error_status(&err);
            (status, Json(ApiErrorResponse::new(err.to_string()))).into_response()
        }
    }
}

async fn federation_pull_ack_handler(
    State(broker): State<BrokerService>,
    Extension(AuthenticatedPeerNode(peer_node)): Extension<AuthenticatedPeerNode>,
    JsonBody(request): JsonBody<PullAckRequest>,
) -> Response {
    match broker.ack_relay_envelopes(&peer_node, request).await {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => {
            let status = federation_error_status(&err);
            (status, Json(ApiErrorResponse::new(err.to_string()))).into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_manager_disables_idle_worker_timeout() {
        let manager = build_session_manager();
        assert_eq!(manager.session_config.keep_alive, None);
    }

    #[test]
    fn mcp_server_config_sets_explicit_sse_keep_alive_and_allowed_hosts() {
        let server = ServerConfig {
            host: "100.64.0.10".to_owned(),
            port: 7337,
            mcp_path: "/mcp".to_owned(),
            allowed_hosts: vec!["devbox.tailnet.ts.net".to_owned()],
            allowed_origins: vec!["https://console.example.com".to_owned()],
            admin_token_env: None,
            admin_token_file: None,
        };
        let config = build_mcp_server_config(&server, Some(DEFAULT_SSE_KEEP_ALIVE));
        assert_eq!(config.sse_keep_alive, Some(Duration::from_secs(15)));
        let hosts = build_allowed_hosts(&server);
        assert!(hosts.iter().any(|h| h == "127.0.0.1"));
        assert!(hosts.iter().any(|h| h == "localhost"));
        assert!(hosts.iter().any(|h| h == "100.64.0.10"));
        assert!(hosts.iter().any(|h| h == "devbox.tailnet.ts.net"));
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn register_error_status_maps_domain_auth_and_storage_errors() {
        use crate::core::SessionId;
        use crate::storage::StorageError;

        let unauth = BrokerError::Domain(DomainError::UnauthorizedSession {
            session_id: SessionId::parse("agy-main").unwrap(),
        });
        assert_eq!(register_error_status(&unauth, false), StatusCode::CONFLICT);
        assert_eq!(register_error_status(&unauth, true), StatusCode::FORBIDDEN);

        let wrapped_unauth =
            BrokerError::Storage(StorageError::Domain(DomainError::UnauthorizedSession {
                session_id: SessionId::parse("agy-main").unwrap(),
            }));
        assert_eq!(
            register_error_status(&wrapped_unauth, false),
            StatusCode::CONFLICT
        );
        assert_eq!(
            register_error_status(&wrapped_unauth, true),
            StatusCode::FORBIDDEN
        );

        let domain = BrokerError::Domain(DomainError::EmptyWorkspace);
        assert_eq!(
            register_error_status(&domain, false),
            StatusCode::BAD_REQUEST
        );

        let storage = BrokerError::Storage(StorageError::Io {
            path: "broker.db".to_owned(),
            message: "disk full".to_owned(),
        });
        assert_eq!(
            register_error_status(&storage, false),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn message_error_status_maps_idempotency_conflict_and_validation_errors() {
        use crate::core::{IdempotencyKey, MessageId};
        use crate::storage::StorageError;

        let conflict =
            BrokerError::Storage(StorageError::Domain(DomainError::IdempotencyConflict {
                idempotency_key: IdempotencyKey::parse("req-1").unwrap(),
                existing_message_id: MessageId::new(7).unwrap(),
            }));
        assert_eq!(message_error_status(&conflict, false), StatusCode::CONFLICT);

        let unsupported = BrokerError::Domain(DomainError::IdempotencyKeyUnsupported {
            reason: "to_filter unsupported",
        });
        assert_eq!(
            message_error_status(&unsupported, false),
            StatusCode::BAD_REQUEST
        );

        let invalid_key = BrokerError::Domain(DomainError::InvalidIdempotencyKey {
            reason: "empty".to_owned(),
        });
        assert_eq!(
            message_error_status(&invalid_key, false),
            StatusCode::BAD_REQUEST
        );
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn message_error_status_maps_policy_denied_to_forbidden() {
        use crate::core::SessionId;

        let denied = BrokerError::Domain(DomainError::PolicyDenied {
            from_session: SessionId::parse("hank").unwrap(),
            reason: "direct send denied by messaging policy (no matching grant)".to_owned(),
        });
        assert_eq!(message_error_status(&denied, false), StatusCode::FORBIDDEN);
        assert_eq!(message_error_status(&denied, true), StatusCode::FORBIDDEN);
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn message_error_status_maps_ack_errors_to_expected_http_statuses() {
        use crate::core::{AckState, AckStatus, DeliveryState, MessageId, SessionId};
        use crate::storage::StorageError;

        let invalid_transition =
            BrokerError::Storage(StorageError::Domain(DomainError::InvalidAckTransition {
                message_id: MessageId::new(11).unwrap(),
                delivery_state: DeliveryState::Delivered,
                current: AckState::Finished,
                requested: AckStatus::Started,
            }));
        assert_eq!(
            message_error_status(&invalid_transition, true),
            StatusCode::CONFLICT
        );

        let revoked_ack = BrokerError::Domain(DomainError::InvalidAckTransition {
            message_id: MessageId::new(12).unwrap(),
            delivery_state: DeliveryState::Revoked,
            current: AckState::Unacked,
            requested: AckStatus::Accepted,
        });
        assert_eq!(
            message_error_status(&revoked_ack, true),
            StatusCode::CONFLICT
        );

        let unauth_ack = BrokerError::Domain(DomainError::UnauthorizedAck {
            message_id: MessageId::new(13).unwrap(),
            session_id: SessionId::parse("hank").unwrap(),
        });
        assert_eq!(
            message_error_status(&unauth_ack, false),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            message_error_status(&unauth_ack, true),
            StatusCode::FORBIDDEN
        );

        let oversized_note = BrokerError::Domain(DomainError::InvalidAckNote {
            reason: "ack_note exceeds 500 UTF-8 bytes".to_owned(),
        });
        assert_eq!(
            message_error_status(&oversized_note, true),
            StatusCode::BAD_REQUEST
        );
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn query_error_status_maps_auth_validation_and_storage_errors() {
        use crate::core::SessionId;
        use crate::storage::StorageError;

        let unauth = BrokerError::Domain(DomainError::UnauthorizedSession {
            session_id: SessionId::parse("hank").unwrap(),
        });
        assert_eq!(query_error_status(&unauth, false), StatusCode::UNAUTHORIZED);
        assert_eq!(query_error_status(&unauth, true), StatusCode::FORBIDDEN);

        let forbidden_scope = BrokerError::Domain(DomainError::ForbiddenMessageBodyScope {
            session_id: SessionId::parse("eve").unwrap(),
        });
        assert_eq!(
            query_error_status(&forbidden_scope, true),
            StatusCode::FORBIDDEN
        );

        let unbound = BrokerError::Domain(DomainError::SessionNotBound);
        assert_eq!(
            query_error_status(&unbound, false),
            StatusCode::UNAUTHORIZED
        );

        let bad_limit = BrokerError::Domain(DomainError::InvalidQueryLimit {
            limit: 0,
            max_limit: 1_000,
        });
        assert_eq!(
            query_error_status(&bad_limit, false),
            StatusCode::BAD_REQUEST
        );

        let bad_time = BrokerError::Domain(DomainError::InvalidQueryTimeBounds {
            field: "created",
            after_ms: TimestampMs::new(200).unwrap(),
            before_ms: TimestampMs::new(100).unwrap(),
        });
        assert_eq!(
            query_error_status(&bad_time, false),
            StatusCode::BAD_REQUEST
        );

        let bad_group = BrokerError::Domain(DomainError::InvalidQueryGroupBy { view: "sessions" });
        assert_eq!(
            query_error_status(&bad_group, false),
            StatusCode::BAD_REQUEST
        );

        let bad_filter = BrokerError::Domain(DomainError::InvalidQueryFilter {
            field: "messages.peer",
            reason: "must not contain NUL bytes".to_owned(),
        });
        assert_eq!(
            query_error_status(&bad_filter, false),
            StatusCode::BAD_REQUEST
        );

        let bad_conv = BrokerError::Domain(DomainError::InvalidConversationId {
            reason: "exceeds limit".to_owned(),
        });
        assert_eq!(
            query_error_status(&bad_conv, false),
            StatusCode::BAD_REQUEST
        );

        let bad_meta = BrokerError::Domain(DomainError::InvalidSessionMetadata {
            reason: "too many entries".to_owned(),
        });
        assert_eq!(
            query_error_status(&bad_meta, false),
            StatusCode::BAD_REQUEST
        );

        let storage_io = BrokerError::Storage(StorageError::Io {
            path: "broker.db".to_owned(),
            message: "disk full".to_owned(),
        });
        assert_eq!(
            query_error_status(&storage_io, false),
            StatusCode::SERVICE_UNAVAILABLE
        );

        let unsupported = BrokerError::Storage(StorageError::Unsupported("not relational"));
        assert_eq!(
            query_error_status(&unsupported, false),
            StatusCode::NOT_IMPLEMENTED
        );
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn validate_message_body_scope_rejects_foreign_pairs_and_allows_participants() {
        use crate::broker::validate_message_body_scope;
        use crate::core::{MessageFilter, QueryView, SessionId};

        let hank = SessionId::parse("hank").unwrap();
        let agnes = SessionId::parse("agnes").unwrap();
        let eve = SessionId::parse("eve").unwrap();

        let hank_to_agnes = BrokerQuery::messages(MessageFilter {
            from_session: Some("hank".to_owned()),
            to_session: Some("agnes".to_owned()),
            ..MessageFilter::default()
        });
        assert!(validate_message_body_scope(&hank_to_agnes, &hank).is_ok());
        assert!(validate_message_body_scope(&hank_to_agnes, &agnes).is_ok());
        assert!(validate_message_body_scope(&hank_to_agnes, &eve).is_err());

        let foreign_glob = BrokerQuery::messages(MessageFilter {
            from_session: Some("h*".to_owned()),
            to_session: Some("a*".to_owned()),
            ..MessageFilter::default()
        });
        assert!(validate_message_body_scope(&foreign_glob, &hank).is_ok());
        assert!(validate_message_body_scope(&foreign_glob, &eve).is_err());

        let metadata_only = BrokerQuery {
            view: QueryView::Messages,
            messages: Some(MessageFilter {
                from_session: Some("hank".to_owned()),
                to_session: Some("agnes".to_owned()),
                ..MessageFilter::default()
            }),
            include_body: false,
            ..BrokerQuery::default()
        };
        assert!(validate_message_body_scope(&metadata_only, &eve).is_ok());

        let unscoped = BrokerQuery::messages(MessageFilter::default());
        assert!(validate_message_body_scope(&unscoped, &eve).is_ok());
    }

    #[test]
    fn split_host_and_port_rejects_malformed_brackets_and_non_numeric_ports() {
        assert_eq!(split_host_and_port("localhost"), Some(("localhost", None)));
        assert_eq!(
            split_host_and_port("localhost:7337"),
            Some(("localhost", Some(7337)))
        );
        assert_eq!(split_host_and_port("[::1]"), Some(("::1", None)));
        assert_eq!(split_host_and_port("[::1]:7337"), Some(("::1", Some(7337))));
        assert_eq!(split_host_and_port("::1"), Some(("::1", None)));

        for malformed in [
            "",
            "   ",
            "[::1]evil.example",
            "[::1]:notaport",
            "[::1]:",
            "[::1]:99999",
            "[::1]:+7337",
            "localhost:",
            "localhost:notaport",
            "localhost:7337/evil",
            ":7337",
            "a:b:c",
            "bad]host",
        ] {
            assert_eq!(
                split_host_and_port(malformed),
                None,
                "expected malformed host {malformed:?} to be rejected"
            );
        }

        let allowed = vec![
            "localhost".to_owned(),
            "127.0.0.1".to_owned(),
            "::1".to_owned(),
            "[::1]".to_owned(),
        ];
        assert!(host_is_allowed("[::1]:7337", &allowed));
        assert!(host_is_allowed("localhost:7337", &allowed));
        assert!(!host_is_allowed("[::1]evil.example", &allowed));
        assert!(!host_is_allowed("[::1]:notaport", &allowed));
        assert!(!host_is_allowed("localhost:notaport", &allowed));
        assert!(!host_is_allowed("localhost:7337/evil", &allowed));
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn extract_admin_token_header_accepts_case_insensitive_bearer_scheme() {
        for raw in [
            "Bearer tok-1",
            "bearer tok-1",
            "BEARER tok-1",
            "BeArEr  tok-1 ",
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(AUTHORIZATION, raw.parse().unwrap());
            assert_eq!(
                extract_admin_token_header(&headers).unwrap().as_deref(),
                Some("tok-1"),
                "failed for Authorization: {raw:?}"
            );
        }

        let mut basic = HeaderMap::new();
        basic.insert(AUTHORIZATION, "Basic dXNlcjpwYXNz".parse().unwrap());
        assert_eq!(extract_admin_token_header(&basic).unwrap(), None);
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn resolve_admin_token_with_delegates_to_shared_secret_source_and_redacts_errors() {
        let base_server = ServerConfig {
            host: "127.0.0.1".to_owned(),
            port: 7337,
            mcp_path: "/mcp".to_owned(),
            allowed_hosts: Vec::new(),
            allowed_origins: Vec::new(),
            admin_token_env: None,
            admin_token_file: None,
        };

        let no_env = |_: &str| None;
        let no_file = |_: &FsPath| {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "missing test file",
            ))
        };

        assert_eq!(
            resolve_admin_token_with(&base_server, None, no_env, no_file).unwrap(),
            None
        );

        let env_server = ServerConfig {
            admin_token_env: Some("ADMIN_TOKEN".to_owned()),
            ..base_server.clone()
        };
        let env_secret = resolve_admin_token_with(
            &env_server,
            None,
            |key| (key == "ADMIN_TOKEN").then(|| "  admin-secret-1\n".to_owned()),
            no_file,
        )
        .unwrap()
        .unwrap();
        assert_eq!(env_secret.as_str(), "admin-secret-1");
        assert!(!format!("{env_secret:?}").contains("admin-secret-1"));

        let file_server = ServerConfig {
            admin_token_file: Some(PathBuf::from("~/.config/agentelegraph/admin.token")),
            ..base_server.clone()
        };
        let file_secret = resolve_admin_token_with(
            &file_server,
            Some(FsPath::new("/home/tester")),
            no_env,
            |path| {
                if path == FsPath::new("/home/tester/.config/agentelegraph/admin.token") {
                    Ok("admin-file-secret\r\n".to_owned())
                } else {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        "unexpected path",
                    ))
                }
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(file_secret.as_str(), "admin-file-secret");

        let conflicting = ServerConfig {
            admin_token_env: Some("ADMIN_TOKEN".to_owned()),
            admin_token_file: Some(PathBuf::from("/etc/admin.token")),
            ..base_server.clone()
        };
        assert!(matches!(
            resolve_admin_token_with(&conflicting, None, no_env, no_file).unwrap_err(),
            AdminTokenError::ConflictingSources
        ));

        let bad_env_name = ServerConfig {
            admin_token_env: Some("ADMIN=TOKEN".to_owned()),
            ..base_server.clone()
        };
        assert!(matches!(
            resolve_admin_token_with(&bad_env_name, None, no_env, no_file).unwrap_err(),
            AdminTokenError::InvalidSource(SecretSourceValidationError::InvalidEnvVarName { .. })
        ));

        let nul_file = ServerConfig {
            admin_token_file: Some(PathBuf::from("/etc/admin\0.token")),
            ..base_server.clone()
        };
        assert!(matches!(
            resolve_admin_token_with(&nul_file, None, no_env, no_file).unwrap_err(),
            AdminTokenError::InvalidSource(SecretSourceValidationError::NulInFilePath { .. })
        ));

        assert!(matches!(
            resolve_admin_token_with(&env_server, None, no_env, no_file).unwrap_err(),
            AdminTokenError::MissingEnvVar { ref env_var } if env_var == "ADMIN_TOKEN"
        ));

        assert!(matches!(
            resolve_admin_token_with(&file_server, Some(FsPath::new("/home/tester")), no_env, no_file)
                .unwrap_err(),
            AdminTokenError::FileIo { ref path, .. }
                if path == FsPath::new("/home/tester/.config/agentelegraph/admin.token")
        ));

        let invalid_token = resolve_admin_token_with(
            &env_server,
            None,
            |_| Some("leaky-admin-part1\x07part2".to_owned()),
            no_file,
        )
        .unwrap_err();
        assert!(matches!(
            invalid_token,
            AdminTokenError::InvalidToken {
                source: DomainError::InvalidSessionSecret { .. },
                ..
            }
        ));
        let rendered = invalid_token.to_string();
        assert!(!rendered.contains("leaky-admin-part1"));
        assert!(!rendered.contains("part2"));
    }

    #[tokio::test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    async fn serve_with_background_tasks_spawns_in_order_and_cancels_in_reverse_order() {
        use crate::broker::BrokerOptions;
        use crate::config::load_shipped_defaults;
        use crate::storage::InMemoryStore;
        use tokio::sync::oneshot;

        let config = load_shipped_defaults().unwrap().config;
        let options = BrokerOptions::new(config.sessions.clone(), config.display.clone())
            .with_messages_config(config.messages.clone())
            .with_timing_dir(None);
        let broker = BrokerService::with_options(Box::new(InMemoryStore::new()), options);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();

        let events = Arc::new(Mutex::new(Vec::<String>::new()));
        let tokens = Arc::new(Mutex::new(Vec::<(&'static str, CancellationToken)>::new()));
        let mut ready_rxs = Vec::new();
        let mut tasks = Vec::new();

        for name in ["first", "second", "third"] {
            let (ready_tx, ready_rx) = oneshot::channel::<()>();
            ready_rxs.push(ready_rx);
            let events_for_start = Arc::clone(&events);
            let events_for_stop = Arc::clone(&events);
            let tokens_for_start = Arc::clone(&tokens);
            let tokens_for_check = Arc::clone(&tokens);

            tasks.push(BackgroundTask::new(name, move |cancel| {
                events_for_start
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(format!("spawn:{name}"));
                tokens_for_start
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push((name, cancel.clone()));

                tokio::spawn(async move {
                    let _ = ready_tx.send(());
                    cancel.cancelled().await;
                    // Pause briefly during cleanup to verify the supervisor awaits this task
                    // before cancelling earlier-registered tasks.
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    let earlier_cancelled = {
                        let guard = tokens_for_check
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard
                            .iter()
                            .take_while(|(entry_name, _)| *entry_name != name)
                            .any(|(_, tok)| tok.is_cancelled())
                    };
                    assert!(
                        !earlier_cancelled,
                        "earlier task must not be cancelled before `{name}` finishes shutdown"
                    );
                    events_for_stop
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(format!("stop:{name}"));
                })
            }));
        }

        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let server_handle = tokio::spawn(async move {
            serve_with_background_tasks(
                listener,
                broker,
                &config,
                Some(DEFAULT_SSE_KEEP_ALIVE),
                tasks,
                async move {
                    let _ = shutdown_rx.await;
                },
            )
            .await
            .unwrap();
        });

        for rx in ready_rxs {
            tokio::time::timeout(Duration::from_secs(2), rx)
                .await
                .expect("background task should start promptly")
                .unwrap();
        }

        let _ = shutdown_tx.send(());
        tokio::time::timeout(Duration::from_secs(3), server_handle)
            .await
            .expect("serve_with_background_tasks should exit cleanly after joining all tasks")
            .unwrap();

        let recorded = events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert_eq!(
            recorded,
            vec![
                "spawn:first",
                "spawn:second",
                "spawn:third",
                "stop:third",
                "stop:second",
                "stop:first",
            ]
        );
    }

    #[tokio::test]
    #[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    async fn serve_with_background_tasks_continues_shutdown_after_task_panic_and_supports_empty_list()
     {
        use crate::broker::BrokerOptions;
        use crate::config::load_shipped_defaults;
        use crate::storage::InMemoryStore;
        use tokio::sync::oneshot;

        let config = load_shipped_defaults().unwrap().config;

        // 1. Empty background task list shuts down cleanly.
        let empty_broker = BrokerService::with_options(
            Box::new(InMemoryStore::new()),
            BrokerOptions::new(config.sessions.clone(), config.display.clone())
                .with_messages_config(config.messages.clone())
                .with_timing_dir(None),
        );
        let empty_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (empty_tx, empty_rx) = oneshot::channel::<()>();
        let empty_cfg = config.clone();
        let empty_handle = tokio::spawn(async move {
            serve_with_background_tasks(
                empty_listener,
                empty_broker,
                &empty_cfg,
                None,
                Vec::new(),
                async move {
                    let _ = empty_rx.await;
                },
            )
            .await
            .unwrap();
        });
        let _ = empty_tx.send(());
        tokio::time::timeout(Duration::from_secs(2), empty_handle)
            .await
            .expect("empty task list should stop cleanly")
            .unwrap();

        // 2. A panicking later task does not prevent cancelling and awaiting earlier tasks.
        let broker = BrokerService::with_options(
            Box::new(InMemoryStore::new()),
            BrokerOptions::new(config.sessions.clone(), config.display.clone())
                .with_messages_config(config.messages.clone())
                .with_timing_dir(None),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (healthy_ready_tx, healthy_ready_rx) = oneshot::channel::<()>();
        let (healthy_stopped_tx, healthy_stopped_rx) = oneshot::channel::<()>();
        let (panicking_ready_tx, panicking_ready_rx) = oneshot::channel::<()>();

        let tasks = vec![
            BackgroundTask::from_future("healthy", move |cancel| async move {
                let _ = healthy_ready_tx.send(());
                cancel.cancelled().await;
                let _ = healthy_stopped_tx.send(());
            }),
            BackgroundTask::from_future("panicking", move |cancel| async move {
                let _ = panicking_ready_tx.send(());
                cancel.cancelled().await;
                panic!("simulated worker panic on shutdown");
            }),
        ];
        assert_eq!(tasks[0].name(), "healthy");
        assert!(format!("{:?}", tasks[0]).contains("healthy"));

        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let server_handle = tokio::spawn(async move {
            serve_with_background_tasks(listener, broker, &config, None, tasks, async move {
                let _ = shutdown_rx.await;
            })
            .await
            .unwrap();
        });

        tokio::time::timeout(Duration::from_secs(2), healthy_ready_rx)
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), panicking_ready_rx)
            .await
            .unwrap()
            .unwrap();

        let _ = shutdown_tx.send(());
        tokio::time::timeout(Duration::from_secs(3), server_handle)
            .await
            .expect("server should finish shutdown cleanly despite background task panic")
            .unwrap();
        tokio::time::timeout(Duration::from_secs(1), healthy_stopped_rx)
            .await
            .expect("earlier healthy task must still be cancelled and awaited")
            .unwrap();
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn extract_federation_peer_credentials_parses_valid_headers_and_rejects_malformed() {
        let mut valid = HeaderMap::new();
        valid.insert(HEADER_FEDERATION_NODE_ID, "laptop-1".parse().unwrap());
        valid.insert(AUTHORIZATION, "Bearer peer-secret-123".parse().unwrap());
        let (node, secret) = extract_federation_peer_credentials(&valid).unwrap();
        assert_eq!(node, NodeId::parse("laptop-1").unwrap());
        assert_eq!(secret.as_str(), "peer-secret-123");

        // Case-insensitive Bearer scheme is accepted.
        let mut lower_bearer = HeaderMap::new();
        lower_bearer.insert(HEADER_FEDERATION_NODE_ID, "laptop-1".parse().unwrap());
        lower_bearer.insert(AUTHORIZATION, "bearer  peer-secret-123 ".parse().unwrap());
        assert!(extract_federation_peer_credentials(&lower_bearer).is_some());

        // Missing node id, missing authorization, non-Bearer scheme, duplicate headers, invalid node id all fail closed.
        let mut missing_node = HeaderMap::new();
        missing_node.insert(AUTHORIZATION, "Bearer peer-secret-123".parse().unwrap());
        assert!(extract_federation_peer_credentials(&missing_node).is_none());

        let mut missing_auth = HeaderMap::new();
        missing_auth.insert(HEADER_FEDERATION_NODE_ID, "laptop-1".parse().unwrap());
        assert!(extract_federation_peer_credentials(&missing_auth).is_none());

        let mut basic_auth = HeaderMap::new();
        basic_auth.insert(HEADER_FEDERATION_NODE_ID, "laptop-1".parse().unwrap());
        basic_auth.insert(AUTHORIZATION, "Basic dXNlcjpwYXNz".parse().unwrap());
        assert!(extract_federation_peer_credentials(&basic_auth).is_none());

        let mut dup_node = HeaderMap::new();
        dup_node.append(HEADER_FEDERATION_NODE_ID, "laptop-1".parse().unwrap());
        dup_node.append(HEADER_FEDERATION_NODE_ID, "laptop-2".parse().unwrap());
        dup_node.insert(AUTHORIZATION, "Bearer peer-secret-123".parse().unwrap());
        assert!(extract_federation_peer_credentials(&dup_node).is_none());

        let mut bad_node = HeaderMap::new();
        bad_node.insert(HEADER_FEDERATION_NODE_ID, "UPPERCASE".parse().unwrap());
        bad_node.insert(AUTHORIZATION, "Bearer peer-secret-123".parse().unwrap());
        assert!(extract_federation_peer_credentials(&bad_node).is_none());
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn federation_error_status_maps_security_routing_and_storage_variants() {
        use crate::core::{FederationEnvelopeKind, SessionId};

        assert_eq!(
            federation_error_status(&FederationIngestError::FederationDisabled),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            federation_error_status(&FederationIngestError::RelayModeRequired),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            federation_error_status(&FederationIngestError::UnknownPeerNode),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            federation_error_status(&FederationIngestError::SpoofedOriginNode {
                authenticated_peer: NodeId::parse("laptop-1").unwrap(),
                origin_node: NodeId::parse("laptop-3").unwrap(),
            }),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            federation_error_status(&FederationIngestError::ForbiddenSenderSession {
                reason: "reserved".to_owned(),
            }),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            federation_error_status(&FederationIngestError::ForbiddenMetadata {
                reason: "reserved".to_owned(),
            }),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            federation_error_status(&FederationIngestError::PolicyDenied {
                from_session: SessionId::parse("hank@laptop-1").unwrap(),
                reason: "no matching grant".to_owned(),
            }),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            federation_error_status(&FederationIngestError::UnroutableTargetNode {
                target_node: NodeId::parse("laptop-3").unwrap(),
                reason: "not a relay",
            }),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            federation_error_status(&FederationIngestError::RelaySelfLoop {
                peer_node: NodeId::parse("laptop-1").unwrap(),
            }),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            federation_error_status(&FederationIngestError::UnknownTargetSession {
                target: SessionId::parse("missing").unwrap(),
            }),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            federation_error_status(&FederationIngestError::UnsupportedEnvelopeKind {
                kind: FederationEnvelopeKind::Revoke,
            }),
            StatusCode::NOT_IMPLEMENTED
        );
    }
}
