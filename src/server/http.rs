use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rmcp::transport::streamable_http_server::session::local::{LocalSessionManager, SessionConfig};
use rmcp::transport::streamable_http_server::tower::{
    StreamableHttpServerConfig, StreamableHttpService,
};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use crate::broker::BrokerService;
use crate::config::AppConfig;
use crate::protocol::http::{
    ApiErrorResponse, CancelTarget, CancelWaitersRequest, CancelWaitersResponse, HealthResponse,
    SessionSummaryDto, SessionsResponse,
};
use crate::protocol::mcp::ListSessionsParams;
use crate::server::mcp::{BrokerMcpHandler, McpSessionCancellations};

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

/// Builds the `rmcp` Streamable HTTP server configuration with explicit SSE keep-alive.
pub fn build_mcp_server_config(sse_keep_alive: Option<Duration>) -> StreamableHttpServerConfig {
    StreamableHttpServerConfig::default().with_sse_keep_alive(sse_keep_alive)
}

/// Builds the Axum router mounting Streamable HTTP MCP at `config.server.mcp_path`,
/// `/healthz` for liveness and SQLite readiness checks, `/sessions` for active peer inspection,
/// and `POST /waiters/cancel` for unblocking parked `wait_for_message` listeners.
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
    let mcp_service = StreamableHttpService::new(
        move || {
            Ok(BrokerMcpHandler::with_session_cancellations(
                mcp_broker.clone(),
                handler_cancellations.clone(),
            ))
        },
        Arc::new(build_session_manager()),
        build_mcp_server_config(sse_keep_alive).with_cancellation_token(mcp_cancellation_token),
    );
    let mcp_router =
        Router::new()
            .fallback_service(mcp_service)
            .layer(middleware::from_fn_with_state(
                session_cancellations,
                cancel_waiters_on_mcp_delete,
            ));

    Router::new()
        .route("/healthz", get(healthz_handler))
        .route("/sessions", get(sessions_handler))
        .route("/waiters/cancel", post(cancel_waiters_handler))
        .with_state(broker)
        .nest(&config.server.mcp_path, mcp_router)
}

async fn cancel_waiters_on_mcp_delete(
    State(cancellations): State<McpSessionCancellations>,
    request: Request,
    next: Next,
) -> Response {
    if request.method() == Method::DELETE
        && let Some(mcp_session_id) = request
            .headers()
            .get("mcp-session-id")
            .and_then(|val| val.to_str().ok())
    {
        cancellations.cancel_session(mcp_session_id);
    }
    next.run(request).await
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

async fn sessions_handler(State(broker): State<BrokerService>) -> Response {
    let ttl_seconds = broker.session_ttl_seconds();
    match broker
        .list_sessions(ListSessionsParams::default(), None)
        .await
    {
        Ok(resp) => {
            let sessions = resp
                .sessions
                .into_iter()
                .map(|peer| SessionSummaryDto::from_peer(peer, ttl_seconds))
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
}
