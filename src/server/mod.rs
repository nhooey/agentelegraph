//! Streamable HTTP MCP server and management HTTP endpoints.

pub mod http;
pub mod mcp;

pub use http::{
    AdminTokenError, DEFAULT_SSE_DROP_GRACE_WINDOW, DEFAULT_SSE_KEEP_ALIVE, MAX_HTTP_BODY_BYTES,
    build_allowed_hosts, build_mcp_server_config, build_router, build_router_with_sse_keep_alive,
    build_session_manager, resolve_admin_token, serve, serve_with_sse_keep_alive,
    serve_with_unread_alert_sweeper,
};
pub use mcp::BrokerMcpHandler;
