//! Canonical environment variable names shared across launch, hooks, CLI, and e2e drivers.
//!
//! Uses `std` alone as the single source of truth for agent context variables,
//! multiplexer surface identifiers, and `AGENTELEGRAPH_*` overrides.

/// Environment variable that disables `agentelegraph launch` wrapping when set to a truthy value.
pub const ENV_DISABLE: &str = "AGENTELEGRAPH_DISABLE";
/// Environment variable carrying the structured registration mode from `agentelegraph launch`.
pub const ENV_LAUNCH_MODE: &str = "AGENTELEGRAPH_LAUNCH_MODE";
/// Environment variable carrying the resolved session name from `agentelegraph launch`.
pub const ENV_LAUNCH_NAME: &str = "AGENTELEGRAPH_LAUNCH_NAME";
/// Environment variable carrying a unique per-launch token when `agentelegraph launch agy`
/// resumes an existing conversation.
pub const ENV_LAUNCH_RESUME_TOKEN: &str = "AGENTELEGRAPH_LAUNCH_RESUME_TOKEN";
/// Environment variable overriding the PTY MCP-ready fallback timeout in milliseconds.
pub const ENV_MCP_READY_FALLBACK_MS: &str = "AGENTELEGRAPH_MCP_READY_FALLBACK_MS";
/// Environment variable overriding the broker Streamable HTTP endpoint URL.
pub const ENV_URL: &str = "AGENTELEGRAPH_URL";
/// Environment variable overriding the broker bind host.
pub const ENV_HOST: &str = "AGENTELEGRAPH_HOST";
/// Environment variable overriding the broker bind port.
pub const ENV_PORT: &str = "AGENTELEGRAPH_PORT";
/// Environment variable overriding the broker MCP HTTP path.
pub const ENV_MCP_PATH: &str = "AGENTELEGRAPH_MCP_PATH";
/// Environment variable overriding the SQLite database path.
pub const ENV_DB_PATH: &str = "AGENTELEGRAPH_DB_PATH";
/// Environment variable specifying the directory for register timing records.
pub const ENV_REGISTER_TIMING_DIR: &str = "AGENTELEGRAPH_REGISTER_TIMING_DIR";
/// Layered config override for `server.host`.
pub const ENV_SERVER_HOST_OVERRIDE: &str = "AGENTELEGRAPH__SERVER__HOST";
/// Layered config override for `server.port`.
pub const ENV_SERVER_PORT_OVERRIDE: &str = "AGENTELEGRAPH__SERVER__PORT";
/// Layered config override for `launch.sync_mux_title`.
pub const ENV_LAUNCH_SYNC_MUX_TITLE: &str = "AGENTELEGRAPH__LAUNCH__SYNC_MUX_TITLE";
/// Environment variable carrying an explicit broker `session_id` for CLI commands and woken bots.
pub const ENV_SESSION_ID: &str = "AGENTELEGRAPH_SESSION_ID";
/// Environment variable carrying an explicit broker `session_secret` for CLI commands.
pub const ENV_SESSION_SECRET: &str = "AGENTELEGRAPH_SESSION_SECRET";
/// Environment variable carrying the triggering message ID for per-identity `wake_command`.
pub const ENV_WAKE_MESSAGE_ID: &str = "AGENTELEGRAPH_MESSAGE_ID";
/// Environment variable carrying the sender session ID for per-identity `wake_command`.
pub const ENV_WAKE_FROM_SESSION: &str = "AGENTELEGRAPH_FROM_SESSION";
/// Environment variable carrying the sanitized triggering thread ID for per-identity `wake_command`.
pub const ENV_WAKE_THREAD_ID: &str = "AGENTELEGRAPH_THREAD_ID";

/// Antigravity conversation ID injected by the host runtime.
pub const ENV_ANTIGRAVITY_CONVERSATION_ID: &str = "ANTIGRAVITY_CONVERSATION_ID";
/// Antigravity local language-server loopback address.
pub const ENV_ANTIGRAVITY_LS_ADDRESS: &str = "ANTIGRAVITY_LS_ADDRESS";
/// Antigravity local language-server CSRF token.
pub const ENV_ANTIGRAVITY_CSRF_TOKEN: &str = "ANTIGRAVITY_CSRF_TOKEN";
/// Antigravity product app-data directory (e.g. `~/.gemini/antigravity-cli`).
pub const ENV_ANTIGRAVITY_APP_DATA_DIR: &str = "ANTIGRAVITY_APP_DATA_DIR";
/// Antigravity language-server version string (e.g. `cli-1.5.29`).
pub const ENV_ANTIGRAVITY_LS_VERSION: &str = "ANTIGRAVITY_LS_VERSION";
/// Wrapper sentinel indicating `agy` was started through a CLI wrapper.
pub const ENV_AGY_WRAPPED: &str = "AGY_WRAPPED";

/// Environment variable set inside Claude Code sessions.
pub const ENV_CLAUDECODE: &str = "CLAUDECODE";
/// Claude Code entrypoint marker.
pub const ENV_CLAUDE_CODE_ENTRYPOINT: &str = "CLAUDE_CODE_ENTRYPOINT";
/// Claude Code SSE port marker.
pub const ENV_CLAUDE_CODE_SSE_PORT: &str = "CLAUDE_CODE_SSE_PORT";
/// Claude Code active session ID.
pub const ENV_CLAUDE_SESSION_ID: &str = "CLAUDE_SESSION_ID";
/// Environment variable set inside Codex sessions.
pub const ENV_CODEX_CI: &str = "CODEX_CI";
/// Codex active thread/conversation identifier when exposed by the harness.
pub const ENV_CODEX_THREAD_ID: &str = "CODEX_THREAD_ID";
/// Codex home directory containing `sessions/` rollout files (defaults to `$HOME/.codex`).
pub const ENV_CODEX_HOME: &str = "CODEX_HOME";
/// Environment variable set inside OpenCode sessions.
pub const ENV_OPENCODE: &str = "OPENCODE";

/// Environment variable set inside a `tmux` session.
pub const ENV_TMUX: &str = "TMUX";
/// Environment variable identifying the active `tmux` pane (e.g. `%0`).
pub const ENV_TMUX_PANE: &str = "TMUX_PANE";
/// Environment variable identifying the active `cmux` workspace.
pub const ENV_CMUX_WORKSPACE_ID: &str = "CMUX_WORKSPACE_ID";
/// Environment variable identifying the active `cmux` surface (tab/pane).
pub const ENV_CMUX_SURFACE_ID: &str = "CMUX_SURFACE_ID";
/// Environment variable identifying the active `cmux` tab.
pub const ENV_CMUX_TAB_ID: &str = "CMUX_TAB_ID";
/// Environment variable overriding the `cmux` control socket path.
pub const ENV_CMUX_SOCKET_PATH: &str = "CMUX_SOCKET_PATH";

/// Parent-agent, multiplexer, and `agentelegraph` environment variables scrubbed
/// before launching isolated role processes in multiplexer integration runs.
pub const SCRUBBED_ROLE_ENV_VARS: &[&str] = &[
    ENV_ANTIGRAVITY_CONVERSATION_ID,
    ENV_ANTIGRAVITY_LS_ADDRESS,
    ENV_ANTIGRAVITY_CSRF_TOKEN,
    ENV_CLAUDECODE,
    ENV_CLAUDE_CODE_ENTRYPOINT,
    ENV_CLAUDE_CODE_SSE_PORT,
    ENV_CODEX_CI,
    ENV_CODEX_THREAD_ID,
    ENV_OPENCODE,
    ENV_TMUX,
    ENV_TMUX_PANE,
    ENV_CMUX_WORKSPACE_ID,
    ENV_CMUX_SURFACE_ID,
    ENV_CMUX_TAB_ID,
    ENV_CMUX_SOCKET_PATH,
    ENV_LAUNCH_MODE,
    ENV_LAUNCH_NAME,
    ENV_LAUNCH_RESUME_TOKEN,
    ENV_URL,
    ENV_HOST,
    ENV_PORT,
    ENV_MCP_PATH,
    ENV_DB_PATH,
    ENV_REGISTER_TIMING_DIR,
    ENV_SERVER_HOST_OVERRIDE,
    ENV_SERVER_PORT_OVERRIDE,
];

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::collections::BTreeSet;

    use crate::core::harness::AGENT_CONTEXT_ENV_VARS;

    use super::*;

    #[test]
    fn scrubbed_role_env_vars_has_no_duplicates_and_covers_agent_context_vars() {
        let unique: BTreeSet<&str> = SCRUBBED_ROLE_ENV_VARS.iter().copied().collect();
        assert_eq!(unique.len(), SCRUBBED_ROLE_ENV_VARS.len());

        for var in AGENT_CONTEXT_ENV_VARS {
            assert!(
                unique.contains(var),
                "SCRUBBED_ROLE_ENV_VARS missing agent context var {var}"
            );
        }

        for expected in [
            ENV_LAUNCH_MODE,
            ENV_LAUNCH_NAME,
            ENV_LAUNCH_RESUME_TOKEN,
            ENV_TMUX,
            ENV_TMUX_PANE,
            ENV_CMUX_SURFACE_ID,
            ENV_URL,
            ENV_SERVER_PORT_OVERRIDE,
        ] {
            assert!(
                unique.contains(expected),
                "SCRUBBED_ROLE_ENV_VARS missing {expected}"
            );
        }
    }
}
