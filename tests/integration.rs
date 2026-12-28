#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[path = "integration/common/mod.rs"]
mod common;
#[path = "integration/config_cli.rs"]
mod config_cli;
#[path = "integration/e2e_broker/mod.rs"]
mod e2e_broker;
#[path = "integration/federation.rs"]
mod federation;
#[path = "integration/launch_cli.rs"]
mod launch_cli;
#[path = "integration/mcp_proxy.rs"]
mod mcp_proxy;
#[path = "integration/mux_e2e_driver/mod.rs"]
mod mux_e2e_driver;
#[path = "integration/preview_cli.rs"]
mod preview_cli;
#[path = "integration/push_channels.rs"]
mod push_channels;
#[path = "integration/store_differential/mod.rs"]
mod store_differential;
#[path = "integration/workarounds/mod.rs"]
mod workarounds;
