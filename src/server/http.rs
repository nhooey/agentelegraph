use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use rmcp::transport::streamable_http_server::session::local::{LocalSessionManager, SessionConfig};
use rmcp::transport::streamable_http_server::tower::{
    StreamableHttpServerConfig, StreamableHttpService,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::config::AppConfig;
use crate::core::SessionId;
use crate::server::mcp::BrokerMcpHandler;
use crate::tools::{BrokerService, ListSessionsParams};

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
    let mcp_broker = broker.clone();
    let mcp_service = StreamableHttpService::new(
        move || Ok(BrokerMcpHandler::new(mcp_broker.clone())),
        Arc::new(build_session_manager()),
        build_mcp_server_config(sse_keep_alive),
    );

    Router::new()
        .route("/healthz", get(healthz_handler))
        .route("/sessions", get(sessions_handler))
        .route("/waiters/cancel", post(cancel_waiters_handler))
        .with_state(broker)
        .nest_service(&config.server.mcp_path, mcp_service)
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
    let router = build_router_with_sse_keep_alive(broker, config, sse_keep_alive);
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown)
        .await
}

async fn healthz_handler(State(broker): State<BrokerService>) -> (StatusCode, Json<Value>) {
    match broker.health_metrics().await {
        Ok(metrics) => (
            StatusCode::OK,
            Json(json!({
                "status": "ok",
                "version": crate::VERSION,
                "active_sessions": metrics.active_sessions,
                "pending_messages": metrics.pending_messages,
                "channel_subscribers": metrics.channel_subscribers,
            })),
        ),
        Err(err) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "status": "degraded",
                "error": err.to_string(),
            })),
        ),
    }
}

async fn sessions_handler(State(broker): State<BrokerService>) -> (StatusCode, Json<Value>) {
    let ttl_seconds = broker.session_ttl_seconds();
    match broker.list_sessions(ListSessionsParams::default()).await {
        Ok(resp) => {
            let sessions: Vec<Value> = resp
                .sessions
                .into_iter()
                .map(|s| {
                    let expires_at = s.last_seen_at.saturating_add_secs(ttl_seconds);
                    json!({
                        "session_id": s.session_id,
                        "vendor": s.vendor.as_label(),
                        "workspace": s.workspace,
                        "description": s.description,
                        "unread_count": s.unread_count,
                        "last_seen_at": s.last_seen_at,
                        "expires_at": expires_at,
                    })
                })
                .collect();
            (StatusCode::OK, Json(json!({ "sessions": sessions })))
        }
        Err(err) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": err.to_string(),
            })),
        ),
    }
}

#[derive(Debug, Default, Deserialize)]
struct CancelWaitersRequest {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    all: Option<bool>,
}

async fn cancel_waiters_handler(
    State(broker): State<BrokerService>,
    body: Bytes,
) -> (StatusCode, Json<Value>) {
    let request = if body.iter().all(u8::is_ascii_whitespace) {
        CancelWaitersRequest::default()
    } else {
        match serde_json::from_slice::<CancelWaitersRequest>(&body) {
            Ok(req) => req,
            Err(err) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": format!("invalid request body: {err}"),
                    })),
                );
            }
        }
    };

    if request.session_id.is_some() && request.all == Some(true) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "cannot specify both session_id and all: true",
            })),
        );
    }

    if request.session_id.is_none() && request.all == Some(false) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "specify session_id or all: true",
            })),
        );
    }

    let cancelled = match request.session_id {
        Some(raw_id) => match SessionId::parse(&raw_id) {
            Ok(session_id) => usize::from(broker.cancel_waiter(&session_id)),
            Err(err) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": err.to_string(),
                    })),
                );
            }
        },
        None => broker.cancel_all_waiters(),
    };

    (StatusCode::OK, Json(json!({ "cancelled": cancelled })))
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
