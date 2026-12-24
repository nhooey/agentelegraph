//! Safe Unix PTY proxy for `agentelegraph launch agy`.
//!
//! Antigravity CLI (`agy`) awaits in-flight `background: always` MCP tool calls
//! (`wait(timeout_seconds: -1)`) on `/exit` and `Ctrl+D Ctrl+D`
//! before sending `DELETE /mcp` or firing any hook. Wrapping `agy` in a PTY
//! lets `agentelegraph launch` detect `agy`'s immediate exit banner
//! (`Resume with -c (or command below):`) — as well as `SIGTERM`/`SIGHUP` —
//! and call `POST /waiters/cancel` for this session so `agy` exits cleanly
//! in milliseconds while preserving infinite `listen` mode.

mod cancel;
mod io;
mod state_machine;
#[cfg(test)]
mod tests;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

pub use cancel::{
    cancel_agy_session_waiters, cancel_agy_session_waiters_with_state_dir,
    record_pty_exit_surface_mapping_with_state_dir,
};
pub use io::{
    resolve_mcp_ready_fallback_timeout, run_pty_launch, should_use_pty_proxy,
    snapshot_mcp_tools_listed_count,
};
pub use state_machine::format_pty_prompt_payload;

/// Default maximum time to wait after `agy`'s TUI prompt is ready before injecting
/// the registration prompt even if `mcp_tools_listed_count` has not incremented.
pub const DEFAULT_MCP_READY_FALLBACK_TIMEOUT: Duration = Duration::from_secs(5);

/// Optional environment variable overriding [`DEFAULT_MCP_READY_FALLBACK_TIMEOUT`] in milliseconds.
pub const ENV_MCP_READY_FALLBACK_MS: &str = "AGENTELEGRAPH_MCP_READY_FALLBACK_MS";

/// Context needed by the PTY proxy to cancel the launched `agy` session's
/// parked `wait` listener on exit.
#[derive(Debug, Clone)]
pub struct PtyCancelContext {
    pub broker_addr: SocketAddr,
    pub workspace: PathBuf,
    pub session_name: Option<String>,
}

/// Distinguishes auto-injected `/agentelegraph register` prompts from explicit
/// user-supplied `-i` / `--prompt-interactive` prompts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PromptOrigin {
    #[default]
    AutoRegister,
    ExplicitUser,
}

/// Configuration for deterministic post-`tools/list` prompt injection into `agy`'s PTY.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtyPromptInjection {
    pub prompt: String,
    pub origin: PromptOrigin,
    pub baseline_tools_listed: u64,
    pub fallback_timeout: Duration,
}
