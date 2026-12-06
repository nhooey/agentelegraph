#![forbid(unsafe_code)]

//! Lightweight local Streamable HTTP MCP broker for peer-to-peer messaging
//! across interactive AI coding agent sessions.

pub mod channels;
pub mod config;
pub mod core;
pub mod healthz;
pub mod hooks;
pub mod launch;
pub mod server;
pub mod setup;
pub mod storage;
pub mod tools;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
