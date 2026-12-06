//! Streamable HTTP MCP server, `/healthz` endpoint, and in-process wakeup hub.

pub mod http;
pub mod hub;
pub mod mcp;

pub use http::{
    DEFAULT_SSE_KEEP_ALIVE, build_mcp_server_config, build_router,
    build_router_with_sse_keep_alive, build_session_manager, serve, serve_with_sse_keep_alive,
};
pub use hub::WakeupHub;
pub use mcp::BrokerMcpHandler;
