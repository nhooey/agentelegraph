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
use crate::tools::BrokerService;

/// Builds the Axum router mounting Streamable HTTP MCP at `config.server.mcp_path`
/// and `/healthz` for liveness and SQLite readiness checks.
pub fn build_router(broker: BrokerService, config: &AppConfig) -> Router {
    let mcp_broker = broker.clone();
    let mcp_service = StreamableHttpService::new(
        move || Ok(BrokerMcpHandler::new(mcp_broker.clone())),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default(),
    );

    Router::new()
        .route("/healthz", get(healthz_handler))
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
    match broker.health_check().await {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({
                "status": "ok",
                "version": crate::VERSION,
                "claude_channel_subscribers": broker.channel_subscriber_count(),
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
