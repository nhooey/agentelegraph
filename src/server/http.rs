use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, RawQuery, Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rmcp::model::InitializeRequestParams;
use rmcp::transport::streamable_http_server::session::local::{LocalSessionManager, SessionConfig};
use rmcp::transport::streamable_http_server::session::store::{
    SessionState, SessionStore, SessionStoreError,
};
use rmcp::transport::streamable_http_server::tower::{
    StreamableHttpServerConfig, StreamableHttpService,
};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use crate::broker::{BrokerError, BrokerService};
use crate::config::AppConfig;
use crate::core::{DomainError, RecipientStatus, SessionId, TimestampMs, glob_match};
use crate::protocol::http::{
    AckMessageParams, ActivityQueryParams, ApiErrorResponse, CancelTarget, CancelWaitersRequest,
    CancelWaitersResponse, HEADER_SESSION_ID, HEADER_SESSION_SECRET, HealthResponse,
    ListMessagesQueryParams, Query as BrokerQuery, RegisterSessionRequest, RevokeMessageRequest,
    SendMessageRequest, SessionSummaryDto, SessionsResponse, UpdateMessageStatusRequest,
    WaitForMessageRequest,
};
use crate::protocol::mcp::ListSessionsParams;
use crate::server::mcp::{BrokerMcpHandler, McpSessionCancellations};
use crate::storage::{StorageError, StoredMcpSession};
use crate::util::now_unix_ms;

/// Interval between SSE comment keep-alive frames (`:\n\n`) on both `GET /mcp`
/// and long-running `POST /mcp` (`wait_for_message`) streams.
pub const DEFAULT_SSE_KEEP_ALIVE: Duration = Duration::from_secs(15);

/// Builds the `rmcp` local session manager configured for long-lived parked listeners.
///
/// `rmcp`'s `SessionConfig::default()` sets `keep_alive` to 300 seconds, which terminates
/// the session worker (and any parked `wait_for_message` or standalone `GET /mcp` stream)
/// whenever no JSON-RPC traffic crosses the worker loop for 5 minutes — even while SSE
/// keep-alive comment frames are flushed on the HTTP response stream.
pub fn build_session_manager() -> LocalSessionManager {
    let mut session_config = SessionConfig::default();
    session_config.keep_alive = None;
    let mut manager = LocalSessionManager::default();
    manager.session_config = session_config;
    manager
}

/// Maximum time graceful shutdown waits for drained `wait_for_message` responses to flush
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

/// Builds the `rmcp` Streamable HTTP server configuration with explicit SSE keep-alive.
pub fn build_mcp_server_config(sse_keep_alive: Option<Duration>) -> StreamableHttpServerConfig {
    StreamableHttpServerConfig::default().with_sse_keep_alive(sse_keep_alive)
}

/// Builds the Axum router mounting Streamable HTTP MCP at `config.server.mcp_path`,
/// `/healthz` for liveness and SQLite readiness checks, `POST /query` for uniform read queries,
/// `/sessions` for active peer inspection, `POST /sessions/register` for loopback hook/wrapper
/// pre-registration, and `POST /waiters/cancel` for unblocking parked `wait_for_message` listeners.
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
    let mut mcp_server_config =
        build_mcp_server_config(sse_keep_alive).with_cancellation_token(mcp_cancellation_token);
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
    let delete_state = McpDeleteState {
        cancellations: session_cancellations,
        broker: broker.clone(),
    };
    let mcp_router =
        Router::new()
            .fallback_service(mcp_service)
            .layer(middleware::from_fn_with_state(
                delete_state,
                cancel_waiters_on_mcp_delete,
            ));

    Router::new()
        .route("/healthz", get(healthz_handler))
        .route("/query", post(query_handler))
        .route("/activity", get(activity_handler))
        .route("/sessions", get(sessions_handler))
        .route("/sessions/register", post(register_session_handler))
        .route("/messages", get(list_messages_handler))
        .route("/messages/{id}", get(get_message_handler))
        .route("/messages/{id}/status", post(update_message_status_handler))
        .route("/messages/send", post(send_message_handler))
        .route("/messages/wait", post(wait_for_message_handler))
        .route("/messages/revoke", post(revoke_message_handler))
        .route("/waiters/cancel", post(cancel_waiters_handler))
        .with_state(broker)
        .nest(&config.server.mcp_path, mcp_router)
}

#[derive(Clone)]
struct McpDeleteState {
    cancellations: McpSessionCancellations,
    broker: BrokerService,
}

async fn cancel_waiters_on_mcp_delete(
    State(state): State<McpDeleteState>,
    request: Request,
    next: Next,
) -> Response {
    let delete_mcp_session_id = if request.method() == Method::DELETE {
        request
            .headers()
            .get("mcp-session-id")
            .and_then(|val| val.to_str().ok())
            .map(str::to_owned)
    } else {
        None
    };
    if let Some(ref mcp_session_id) = delete_mcp_session_id {
        state.cancellations.cancel_session(mcp_session_id);
    }
    let response = next.run(request).await;
    if let Some(ref mcp_session_id) = delete_mcp_session_id
        && let Err(err) = state.broker.delete_mcp_session(mcp_session_id).await
    {
        tracing::warn!(
            mcp_session_id = mcp_session_id.as_str(),
            error = %err,
            "failed to clean up deleted MCP session"
        );
    }
    response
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
/// When `shutdown` fires, parked `wait_for_message` listeners are immediately drained with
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
    let graceful_shutdown = async move {
        shutdown.await;
        let drained = broker.begin_shutdown();
        tracing::info!(
            drained_waiters = drained,
            "broker shutdown requested; draining parked listeners"
        );
        if drained > 0 {
            let deadline = tokio::time::Instant::now() + SHUTDOWN_WAITER_DRAIN_TIMEOUT;
            while broker.active_waiter_count() > 0 && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            // Allow flushed JSON-RPC responses to finish writing before tearing down MCP streams.
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        mcp_cancellation.cancel();
    };
    axum::serve(listener, router)
        .with_graceful_shutdown(graceful_shutdown)
        .await
}

async fn healthz_handler(
    State(broker): State<BrokerService>,
) -> (StatusCode, Json<HealthResponse>) {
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

async fn activity_handler(
    State(broker): State<BrokerService>,
    query: Result<Query<ActivityQueryParams>, QueryRejection>,
) -> Response {
    let Query(params) = match query {
        Ok(parsed) => parsed,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(ApiErrorResponse::new(format!(
                    "invalid query parameters: {err}"
                ))),
            )
                .into_response();
        }
    };

    let activity_query = params.into_query();
    match broker.activity(&activity_query).await {
        Ok(snapshot) => (StatusCode::OK, Json(snapshot)).into_response(),
        Err(err) => {
            let status = message_error_status(&err, false);
            (status, Json(ApiErrorResponse::new(err.to_string()))).into_response()
        }
    }
}

async fn sessions_handler(State(broker): State<BrokerService>) -> Response {
    let ttl_seconds = broker.session_ttl_seconds();
    let now = TimestampMs::new(now_unix_ms()).ok();
    match broker
        .list_sessions(ListSessionsParams::default(), None)
        .await
    {
        Ok(resp) => {
            let sessions = resp
                .sessions
                .into_iter()
                .map(|peer| {
                    let status = now.map(|ts| {
                        RecipientStatus::classify(
                            broker.has_active_listener(&peer.session_id),
                            peer.last_seen_at,
                            ts,
                            ttl_seconds,
                        )
                    });
                    SessionSummaryDto::from_peer_with_status(peer, ttl_seconds, status)
                })
                .collect();
            (StatusCode::OK, Json(SessionsResponse { sessions })).into_response()
        }
        Err(err) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ApiErrorResponse::new(err.to_string())),
        )
            .into_response(),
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
        DomainError::PolicyDenied { .. } | DomainError::UnauthorizedAck { .. } => {
            StatusCode::FORBIDDEN
        }
        DomainError::SessionNotBound => StatusCode::UNAUTHORIZED,
        DomainError::UnknownTargetSession { .. } | DomainError::UnknownMessage { .. } => {
            StatusCode::NOT_FOUND
        }
        DomainError::MessageNotRevocable { .. }
        | DomainError::IdempotencyConflict { .. }
        | DomainError::InvalidAckTransition { .. } => StatusCode::CONFLICT,
        DomainError::InvalidSessionId { .. }
        | DomainError::InvalidSessionSecret { .. }
        | DomainError::InvalidIdempotencyKey { .. }
        | DomainError::IdempotencyKeyUnsupported { .. }
        | DomainError::InvalidMessageId { .. }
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
        | DomainError::EmptyWorkspace
        | DomainError::NixStoreWorkspace { .. }
        | DomainError::EmptyMessageBody
        | DomainError::MissingRecipientTarget
        | DomainError::AmbiguousRecipientTarget
        | DomainError::MissingMaxRecipients
        | DomainError::InvalidRecipientBounds { .. }
        | DomainError::RecipientCountGuardFailed { .. }
        | DomainError::WaitReplyUnsupported { .. }
        | DomainError::InvalidQueryTimeBounds { .. }
        | DomainError::InvalidQueryAgeBounds { .. }
        | DomainError::InvalidQueryLimit { .. }
        | DomainError::InvalidQueryGroupBy { .. } => StatusCode::BAD_REQUEST,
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
            StorageError::Sqlite(_) | StorageError::Serialization(_) | StorageError::Io { .. },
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
            StorageError::Sqlite(_) | StorageError::Serialization(_) | StorageError::Io { .. },
        ) => StatusCode::SERVICE_UNAVAILABLE,
        BrokerError::Storage(StorageError::Unsupported(_)) => StatusCode::NOT_IMPLEMENTED,
    }
}

async fn register_session_handler(State(broker): State<BrokerService>, body: Bytes) -> Response {
    let params = match serde_json::from_slice::<RegisterSessionRequest>(&body) {
        Ok(params) => params,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(ApiErrorResponse::new(format!(
                    "invalid request body: {err}"
                ))),
            )
                .into_response();
        }
    };

    let provided_secret = has_non_empty_secret(params.session_secret.as_deref());

    match broker.register(params, None, None).await {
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

fn query_error_status(err: &BrokerError) -> StatusCode {
    message_error_status(err, false)
}

fn validate_message_body_scope(query: &BrokerQuery, caller: &SessionId) -> Result<(), String> {
    if !query.effective_include_body() {
        return Ok(());
    }
    let Some(filter) = query.messages.as_ref() else {
        return Ok(());
    };
    let from_allows_caller = filter
        .from_session
        .as_deref()
        .is_none_or(|pattern| glob_match(pattern, caller.as_str()));
    let to_allows_caller = filter
        .to_session
        .as_deref()
        .is_none_or(|pattern| glob_match(pattern, caller.as_str()));
    if !from_allows_caller && !to_allows_caller {
        return Err(format!(
            "session \"{caller}\" is not a participant in the requested message filter and cannot read its bodies"
        ));
    }
    Ok(())
}

#[allow(clippy::result_large_err)]
fn extract_header_auth<'a>(
    headers: &'a HeaderMap,
    raw_query: Option<&str>,
    required: bool,
) -> Result<Option<(&'a str, &'a str)>, Response> {
    let session_id = match extract_auth_header(headers, HEADER_SESSION_ID) {
        Ok(id) => id,
        Err(msg) => {
            return Err((StatusCode::BAD_REQUEST, Json(ApiErrorResponse::new(msg))).into_response());
        }
    };
    let session_secret = match extract_auth_header(headers, HEADER_SESSION_SECRET) {
        Ok(secret) => secret,
        Err(msg) => {
            return Err((StatusCode::BAD_REQUEST, Json(ApiErrorResponse::new(msg))).into_response());
        }
    };

    let credentials = match (session_id, session_secret) {
        (Some(id), Some(secret)) => Some((id, secret)),
        (Some(_), None) => {
            return Err((
                StatusCode::UNAUTHORIZED,
                Json(ApiErrorResponse::new(
                    "missing required X-Agentelegraph-Session-Secret header",
                )),
            )
                .into_response());
        }
        (None, Some(_)) => {
            return Err((
                StatusCode::UNAUTHORIZED,
                Json(ApiErrorResponse::new(
                    "missing required X-Agentelegraph-Session-Id header",
                )),
            )
                .into_response());
        }
        (None, None) if required => {
            return Err((
                StatusCode::UNAUTHORIZED,
                Json(ApiErrorResponse::new(
                    "missing required X-Agentelegraph-Session-Id header",
                )),
            )
                .into_response());
        }
        (None, None) => None,
    };

    if query_contains_forbidden_secret_param(raw_query) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ApiErrorResponse::new(
                "session secrets must be passed via the X-Agentelegraph-Session-Secret header, never in query parameters",
            )),
        )
            .into_response());
    }

    Ok(credentials)
}

#[allow(clippy::result_large_err)]
fn extract_required_header_auth<'a>(
    headers: &'a HeaderMap,
    raw_query: Option<&str>,
) -> Result<(&'a str, &'a str), Response> {
    match extract_header_auth(headers, raw_query, true)? {
        Some(creds) => Ok(creds),
        None => Err((
            StatusCode::UNAUTHORIZED,
            Json(ApiErrorResponse::new(
                "missing required X-Agentelegraph-Session-Id header",
            )),
        )
            .into_response()),
    }
}

async fn query_handler(
    State(broker): State<BrokerService>,
    headers: HeaderMap,
    RawQuery(raw_query): RawQuery,
    body: Bytes,
) -> Response {
    let query = match serde_json::from_slice::<BrokerQuery>(&body) {
        Ok(query) => query,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(ApiErrorResponse::new(format!(
                    "invalid request body: {err}"
                ))),
            )
                .into_response();
        }
    };

    let requires_auth = query.effective_include_body();
    let header_creds = match extract_header_auth(&headers, raw_query.as_deref(), requires_auth) {
        Ok(creds) => creds,
        Err(resp) => return resp,
    };

    let caller = match header_creds {
        Some((session_id, session_secret)) => {
            match broker
                .resolve_authorized_session(None, Some(session_id), Some(session_secret))
                .await
            {
                Ok(caller) => Some(caller),
                Err(err) => {
                    let status = query_error_status(&err);
                    return (status, Json(ApiErrorResponse::new(err.to_string()))).into_response();
                }
            }
        }
        None => None,
    };

    if let Err(err) = query.validate() {
        let broker_err = BrokerError::Domain(err);
        let status = query_error_status(&broker_err);
        return (status, Json(ApiErrorResponse::new(broker_err.to_string()))).into_response();
    }

    if let Some(ref caller_id) = caller
        && let Err(msg) = validate_message_body_scope(&query, caller_id)
    {
        return (StatusCode::FORBIDDEN, Json(ApiErrorResponse::new(msg))).into_response();
    }

    match broker.query(query, caller.as_ref()).await {
        Ok(envelope) => (StatusCode::OK, Json(envelope)).into_response(),
        Err(err) => {
            let status = query_error_status(&err);
            (status, Json(ApiErrorResponse::new(err.to_string()))).into_response()
        }
    }
}

#[allow(clippy::result_large_err)]
fn parse_message_id_path(raw_id: &str) -> Result<i64, Response> {
    raw_id.trim().parse::<i64>().map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            Json(ApiErrorResponse::new(format!(
                "invalid message_id path segment: \"{raw_id}\""
            ))),
        )
            .into_response()
    })
}

async fn list_messages_handler(
    State(broker): State<BrokerService>,
    headers: HeaderMap,
    RawQuery(raw_query): RawQuery,
    query: Result<Query<ListMessagesQueryParams>, QueryRejection>,
) -> Response {
    let (session_id, session_secret) =
        match extract_required_header_auth(&headers, raw_query.as_deref()) {
            Ok(auth) => auth,
            Err(resp) => return resp,
        };

    let Query(params) = match query {
        Ok(parsed) => parsed,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(ApiErrorResponse::new(format!(
                    "invalid query parameters: {err}"
                ))),
            )
                .into_response();
        }
    };

    match broker
        .list_messages(Some(session_id), Some(session_secret), &params, None)
        .await
    {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => {
            let status = message_error_status(&err, true);
            (status, Json(ApiErrorResponse::new(err.to_string()))).into_response()
        }
    }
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
            Err(resp) => return resp,
        };
    let message_id = match parse_message_id_path(&raw_id) {
        Ok(id) => id,
        Err(resp) => return resp,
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
    body: Bytes,
) -> Response {
    let message_id = match parse_message_id_path(&raw_id) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let request = match serde_json::from_slice::<UpdateMessageStatusRequest>(&body) {
        Ok(req) => req,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(ApiErrorResponse::new(format!(
                    "invalid request body: {err}"
                ))),
            )
                .into_response();
        }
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

async fn send_message_handler(State(broker): State<BrokerService>, body: Bytes) -> Response {
    let params = match serde_json::from_slice::<SendMessageRequest>(&body) {
        Ok(params) => params,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(ApiErrorResponse::new(format!(
                    "invalid request body: {err}"
                ))),
            )
                .into_response();
        }
    };

    let provided_secret = has_non_empty_secret(params.session_secret.as_deref());
    let cancel = CancellationToken::new();
    let _drop_guard = CancelOnDrop(cancel.clone());

    match broker.send_message_with_cancel(params, None, cancel).await {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => {
            let status = message_error_status(&err, provided_secret);
            (status, Json(ApiErrorResponse::new(err.to_string()))).into_response()
        }
    }
}

async fn wait_for_message_handler(State(broker): State<BrokerService>, body: Bytes) -> Response {
    let params = match serde_json::from_slice::<WaitForMessageRequest>(&body) {
        Ok(params) => params,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(ApiErrorResponse::new(format!(
                    "invalid request body: {err}"
                ))),
            )
                .into_response();
        }
    };

    let provided_secret = has_non_empty_secret(params.session_secret.as_deref());
    let cancel = CancellationToken::new();
    let _drop_guard = CancelOnDrop(cancel.clone());

    match broker.wait_for_message(params, None, None, cancel).await {
        Ok((_session_id, resp)) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => {
            let status = message_error_status(&err, provided_secret);
            (status, Json(ApiErrorResponse::new(err.to_string()))).into_response()
        }
    }
}

async fn revoke_message_handler(State(broker): State<BrokerService>, body: Bytes) -> Response {
    let params = match serde_json::from_slice::<RevokeMessageRequest>(&body) {
        Ok(params) => params,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(ApiErrorResponse::new(format!(
                    "invalid request body: {err}"
                ))),
            )
                .into_response();
        }
    };

    let provided_secret = has_non_empty_secret(params.session_secret.as_deref());

    match broker.revoke_message(params, None).await {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(err) => {
            let status = message_error_status(&err, provided_secret);
            (status, Json(ApiErrorResponse::new(err.to_string()))).into_response()
        }
    }
}

async fn cancel_waiters_handler(State(broker): State<BrokerService>, body: Bytes) -> Response {
    let request = if body.iter().all(u8::is_ascii_whitespace) {
        CancelWaitersRequest::default()
    } else {
        match serde_json::from_slice::<CancelWaitersRequest>(&body) {
            Ok(req) => req,
            Err(err) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(ApiErrorResponse::new(format!(
                        "invalid request body: {err}"
                    ))),
                )
                    .into_response();
            }
        }
    };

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
        CancelTarget::Session(session_id) if clean_exit => {
            match broker.cancel_waiter_and_mark_exited(&session_id).await {
                Ok(was_cancelled) => usize::from(was_cancelled),
                Err(err) => {
                    return (
                        StatusCode::SERVICE_UNAVAILABLE,
                        Json(ApiErrorResponse::new(err.to_string())),
                    )
                        .into_response();
                }
            }
        }
        CancelTarget::Session(session_id) => usize::from(broker.cancel_waiter(&session_id)),
        CancelTarget::All => broker.cancel_all_waiters(),
    };

    (StatusCode::OK, Json(CancelWaitersResponse { cancelled })).into_response()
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
    fn mcp_server_config_sets_explicit_sse_keep_alive() {
        let config = build_mcp_server_config(Some(DEFAULT_SSE_KEEP_ALIVE));
        assert_eq!(config.sse_keep_alive, Some(Duration::from_secs(15)));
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
        use crate::storage::StorageError;

        let unauth = BrokerError::Domain(DomainError::UnauthorizedSession {
            session_id: SessionId::parse("hank").unwrap(),
        });
        assert_eq!(query_error_status(&unauth), StatusCode::UNAUTHORIZED);

        let unbound = BrokerError::Domain(DomainError::SessionNotBound);
        assert_eq!(query_error_status(&unbound), StatusCode::UNAUTHORIZED);

        let bad_limit = BrokerError::Domain(DomainError::InvalidQueryLimit {
            limit: 0,
            max_limit: 1_000,
        });
        assert_eq!(query_error_status(&bad_limit), StatusCode::BAD_REQUEST);

        let bad_time = BrokerError::Domain(DomainError::InvalidQueryTimeBounds {
            field: "created",
            after_ms: TimestampMs::new(200).unwrap(),
            before_ms: TimestampMs::new(100).unwrap(),
        });
        assert_eq!(query_error_status(&bad_time), StatusCode::BAD_REQUEST);

        let bad_group = BrokerError::Domain(DomainError::InvalidQueryGroupBy { view: "sessions" });
        assert_eq!(query_error_status(&bad_group), StatusCode::BAD_REQUEST);

        let bad_conv = BrokerError::Domain(DomainError::InvalidConversationId {
            reason: "exceeds limit".to_owned(),
        });
        assert_eq!(query_error_status(&bad_conv), StatusCode::BAD_REQUEST);

        let bad_meta = BrokerError::Domain(DomainError::InvalidSessionMetadata {
            reason: "too many entries".to_owned(),
        });
        assert_eq!(query_error_status(&bad_meta), StatusCode::BAD_REQUEST);

        let storage_io = BrokerError::Storage(StorageError::Io {
            path: "broker.db".to_owned(),
            message: "disk full".to_owned(),
        });
        assert_eq!(
            query_error_status(&storage_io),
            StatusCode::SERVICE_UNAVAILABLE
        );

        let unsupported = BrokerError::Storage(StorageError::Unsupported("not relational"));
        assert_eq!(
            query_error_status(&unsupported),
            StatusCode::NOT_IMPLEMENTED
        );
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn validate_message_body_scope_rejects_foreign_pairs_and_allows_participants() {
        use crate::core::{MessageFilter, QueryView};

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
}
