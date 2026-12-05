use std::future::Future;
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::tower::{
    StreamableHttpServerConfig, StreamableHttpService,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::config::AppConfig;
use crate::server::mcp::BrokerMcpHandler;
use crate::tools::{BrokerService, ListSessionsParams};

/// Builds the Axum router mounting Streamable HTTP MCP at `config.server.mcp_path`,
/// `/healthz` for liveness and SQLite readiness checks, and `/sessions` for active peer inspection.
pub fn build_router(broker: BrokerService, config: &AppConfig) -> Router {
    let mcp_broker = broker.clone();
    let mcp_service = StreamableHttpService::new(
        move || Ok(BrokerMcpHandler::new(mcp_broker.clone())),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default(),
    );

    Router::new()
        .route("/healthz", get(healthz_handler))
        .route("/sessions", get(sessions_handler))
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
    let router = build_router(broker, config);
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
