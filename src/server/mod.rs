//! Streamable HTTP MCP server, `/healthz` endpoint, and in-process wakeup hub.

pub mod http;
pub mod hub;
pub mod mcp;

pub use http::{build_router, serve};
pub use hub::WakeupHub;
pub use mcp::BrokerMcpHandler;
