#![forbid(unsafe_code)]

//! Lightweight local Streamable HTTP MCP broker for peer-to-peer messaging
//! across interactive AI coding agent sessions.

pub mod broker;
pub mod channels;
pub mod client;
pub mod config;
pub mod core;
pub mod healthz;
pub mod hooks;
pub mod launch;
pub mod plugins;
pub mod protocol;
pub mod server;
pub mod setup;
pub mod storage;
pub mod util;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
