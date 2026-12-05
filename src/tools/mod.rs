//! MCP tool schemas and broker tool handlers.

pub mod handlers;
pub mod schema;

pub use handlers::{BrokerService, ToolError};
pub use schema::{
    ListSessionsParams, ListSessionsResponse, RegisterParams, RegisterResponse, SendMessageParams,
    SendMessageResponse, WaitForMessageParams, WaitForMessageResponse,
};
