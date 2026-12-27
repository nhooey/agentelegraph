use std::path::PathBuf;

use clap::{ArgAction, Parser, ValueEnum};
use serde::Serialize;

pub(crate) const AGY_EXIT_BANNER: &str = "Resume with -c (or command below):";
pub(crate) const CANARY_PARK_TOOL: &str = "canary_park";
pub(crate) const CANARY_PING_TOOL: &str = "canary_ping";
pub(crate) const CANARY_MUTATED_TOKEN: &str = "mutated-by-hook";
pub(crate) const CANARY_USER_MARKDOWN_MARKER: &str = "CANARY_PRE_INVOCATION_USER_MARKDOWN";
pub(crate) const CANARY_PLAIN_USER_MARKDOWN_MARKER: &str = "CANARY_HOOK_USER_MARKDOWN";
pub(crate) const CANARY_LLM_FALLBACK_MARKER: &str = "CANARY_LLM_FALLBACK_EXECUTED";
pub(crate) const CANARY_PUSH_NOTIFICATION_METHOD: &str = "notifications/agentelegraph/canary_push";
pub(crate) const CANARY_PUSH_NOTIFICATION_MARKER: &str = "CANARY_MCP_PUSH_RECEIVED";
pub(crate) const CANARY_PUSH_SETUP_TOKEN: &str = "push-setup";
pub(crate) const CANARY_STDIO_BG_ACK_MARKER: &str = "CANARY_STDIO_BG_ACK";
pub(crate) const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
pub(crate) const TURN1_TOOLS_LIST_DELAY_MS: u64 = 1500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum CheckSelection {
    All,
    ExitHang,
    Turn1McpRace,
    HookConversationServiceEnv,
    PreToolUseOverwrite,
    HookUserMarkdown,
    PreInvocationTerminateUserMarkdown,
    McpPushChannelCapability,
    SidecarAgentapiAvailability,
    StdioBackgroundHints,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProbeKind {
    ExitHang,
    Turn1McpRace,
    HookConversationServiceEnv,
    PreToolUseOverwrite,
    HookUserMarkdown,
    PreInvocationTerminateUserMarkdown,
    McpPushChannelCapability,
    SidecarAgentapiAvailability,
    StdioBackgroundHints,
}

impl ProbeKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::ExitHang => "exit-hang",
            Self::Turn1McpRace => "turn1-mcp-race",
            Self::HookConversationServiceEnv => "hook-conversation-service-env",
            Self::PreToolUseOverwrite => "pre-tool-use-overwrite",
            Self::HookUserMarkdown => "hook-user-markdown",
            Self::PreInvocationTerminateUserMarkdown => "pre-invocation-terminate-user-markdown",
            Self::McpPushChannelCapability => "mcp-push-channel-capability",
            Self::SidecarAgentapiAvailability => "sidecar-agentapi-availability",
            Self::StdioBackgroundHints => "stdio-background-hints",
        }
    }

    pub(crate) const fn requires_tmux(self) -> bool {
        match self {
            Self::ExitHang
            | Self::Turn1McpRace
            | Self::HookConversationServiceEnv
            | Self::PreToolUseOverwrite
            | Self::HookUserMarkdown
            | Self::PreInvocationTerminateUserMarkdown
            | Self::McpPushChannelCapability
            | Self::StdioBackgroundHints => true,
            Self::SidecarAgentapiAvailability => false,
        }
    }

    pub(crate) const fn spec(self) -> ProbeSpec {
        match self {
            Self::ExitHang => ProbeSpec {
                name: "exit-hang",
                summary: "Verify whether bare agy cancels parked background MCP tools on /exit instead of hanging.",
                pr_ref: "PR #49",
                workaround_files: &[
                    "src/launch/exit_banner.rs",
                    "src/launch/pty/io.rs",
                    "src/launch/pty/cancel.rs",
                ],
                workaround_symbols: &["ExitBannerWatcher"],
                retirement_guidance: "Remove ExitBannerWatcher in src/launch/exit_banner.rs and its PTY cancel-waiter hook in src/launch/pty/io.rs and src/launch/pty/cancel.rs (PR #49).",
            },
            Self::Turn1McpRace => ProbeSpec {
                name: "turn1-mcp-race",
                summary: "Verify whether bare agy waits for delayed MCP tools/list before executing turn 1 of --prompt-interactive.",
                pr_ref: "PR #50",
                workaround_files: &[
                    "src/launch/exit_banner.rs",
                    "src/launch/pty/io.rs",
                    "src/launch/pty/state_machine.rs",
                ],
                workaround_symbols: &["PromptReadyWatcher", "post-tools/list PTY injector"],
                retirement_guidance: "Remove PromptReadyWatcher in src/launch/exit_banner.rs and the post-tools/list PTY prompt injector in src/launch/pty/io.rs and src/launch/pty/state_machine.rs (PR #50).",
            },
            Self::HookConversationServiceEnv => ProbeSpec {
                name: "hook-conversation-service-env",
                summary: "Verify whether bare agy injects ANTIGRAVITY_LS_ADDRESS and ANTIGRAVITY_CSRF_TOKEN into SessionStart hook subprocesses.",
                pr_ref: "antigravity-session-start",
                workaround_files: &[
                    "skills/agentelegraph/SKILL.md",
                    "src/hooks/antigravity/session_start.rs",
                ],
                workaround_symbols: &["agentelegraph session-title", "handle_session_start"],
                retirement_guidance: "Retire the Turn 1 `agentelegraph session-title` CLI fallback from default Antigravity startup guidance in skills/agentelegraph/SKILL.md.",
            },
            Self::PreToolUseOverwrite => ProbeSpec {
                name: "pre-tool-use-overwrite",
                summary: "Verify whether bare agy applies PreToolUse overwrite mutations to MCP tool arguments.",
                pr_ref: "agy-push-and-hook-canaries",
                workaround_files: &[
                    "src/hooks/mod.rs",
                    "src/hooks/antigravity/pre_register.rs",
                    "src/hooks/antigravity/session_start.rs",
                ],
                workaround_symbols: &[
                    "HookDecision::to_antigravity_pre_tool_use_json",
                    "evaluate_pre_register_with_state",
                    "format_resumed_session_start_system_message",
                ],
                retirement_guidance: "Adopt PreToolUse overwrite argument injection in src/hooks/mod.rs and simplify resumed Antigravity SessionStart prose in src/hooks/antigravity/session_start.rs.",
            },
            Self::HookUserMarkdown => ProbeSpec {
                name: "hook-user-markdown",
                summary: "Verify whether bare agy handles plain hook systemMessage.metadata.user_markdown (without terminationBehavior='terminate') without ScrubInternalFields protobuf panics.",
                pr_ref: "optimize-agy-workflows",
                workaround_files: &[
                    "src/hooks/antigravity/version.rs",
                    "src/hooks/antigravity/session_start.rs",
                    "src/hooks/antigravity/prompt_submit.rs",
                    "src/hooks/antigravity/post_invocation.rs",
                    "src/proxy/transport.rs",
                    "src/broker/service.rs",
                ],
                workaround_symbols: &[
                    "MIN_SAFE_USER_MARKDOWN_AGY_VERSION",
                    "is_user_markdown_safe",
                    "with_antigravity_user_markdown_safe",
                ],
                retirement_guidance: "Remove the pre-1.5.29 metadata.user_markdown version gate in src/hooks/antigravity/version.rs, src/broker/service.rs, and src/proxy/transport.rs once all supported agy builds render metadata.user_markdown without panicking.",
            },
            Self::PreInvocationTerminateUserMarkdown => ProbeSpec {
                name: "pre-invocation-terminate-user-markdown",
                summary: "Verify whether bare agy handles PreInvocation terminationBehavior='terminate' with systemMessage.metadata.user_markdown without protobuf scrubbing panics.",
                pr_ref: "agy-push-and-hook-canaries",
                workaround_files: &[
                    "src/hooks/antigravity/prompt_submit.rs",
                    "src/hooks/antigravity/session_start.rs",
                ],
                workaround_symbols: &["handle_prompt_submit", "terminationBehavior"],
                retirement_guidance: "Enable PreInvocation terminationBehavior='terminate' paired with systemMessage.metadata.user_markdown in src/hooks/antigravity/prompt_submit.rs for zero-turn slash-command handling.",
            },
            Self::McpPushChannelCapability => ProbeSpec {
                name: "mcp-push-channel-capability",
                summary: "Verify whether bare agy advertises an MCP push-channel client capability or wakes an idle conversation on server-initiated GET /mcp SSE notifications.",
                pr_ref: "agy-push-and-hook-canaries",
                workaround_files: &[
                    "src/channels/mod.rs",
                    "src/server/mcp.rs",
                    "plugins/antigravity/mcp_config.json",
                ],
                workaround_symbols: &["ChannelRegistry", "BrokerMcpHandler::get_info", "wait"],
                retirement_guidance: "Implement an Antigravity MCP push driver in src/channels/mod.rs and src/server/mcp.rs and retire background='always' parked wait in plugins/antigravity/mcp_config.json.",
            },
            Self::SidecarAgentapiAvailability => ProbeSpec {
                name: "sidecar-agentapi-availability",
                summary: "Verify whether the installed Antigravity host runtime exposes documented Sidecars (sidecar.json) and agentapi send-message support.",
                pr_ref: "agy-push-and-hook-canaries",
                workaround_files: &[
                    "src/channels/mod.rs",
                    "src/launch/exit_banner.rs",
                    "plugins/antigravity/mcp_config.json",
                ],
                workaround_symbols: &["ExitBannerWatcher", "agentelegraph push-bridge", "agentapi"],
                retirement_guidance: "Enable the opt-in Antigravity sidecar agentapi send-message push bridge when running under a host runtime that supports sidecar.json and agentapi.",
            },
            Self::StdioBackgroundHints => ProbeSpec {
                name: "stdio-background-hints",
                summary: "Verify whether bare agy honors eager, background='always', and timeoutSeconds=-1 on command-based stdio mcp_config.json entries and closes stdio stdin cleanly on /exit.",
                pr_ref: "proxy-plugin-wiring-and-canary",
                workaround_files: &["plugins/antigravity/mcp_config.json", "src/setup/mod.rs"],
                workaround_symbols: &["agentelegraph mcp-proxy", "render_mcp_config"],
                retirement_guidance: "Switch plugins/antigravity/mcp_config.json default transport to stdio `agentelegraph mcp-proxy` with eager, background='always', and timeoutSeconds=-1.",
            },
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
pub(crate) struct ProbeSpec {
    pub(crate) name: &'static str,
    pub(crate) summary: &'static str,
    pub(crate) pr_ref: &'static str,
    pub(crate) workaround_files: &'static [&'static str],
    pub(crate) workaround_symbols: &'static [&'static str],
    pub(crate) retirement_guidance: &'static str,
}

/// Upstream Antigravity CLI (agy) workaround retirement canary.
#[derive(Debug, Parser)]
#[command(
    name = "check-agy-workarounds",
    about = "Run upstream Antigravity CLI (agy) workaround retirement canaries against a local mock MCP server",
    disable_help_flag = true,
    after_help = "EXIT CODES:\n  0  still-broken  All checked upstream bugs still reproduce; keep the workarounds.\n  1  fixed         One or more upstream bugs are FIXED in the installed agy version.\n  2  inconclusive  Missing agy/tmux, OAuth/network failure, invalid arguments, or unexpected error."
)]
pub(crate) struct Cli {
    /// Which upstream bug probe(s) to run.
    #[arg(long = "check", value_enum, default_value_t = CheckSelection::All)]
    pub(crate) check: CheckSelection,

    /// Explicit path to bare agy binary (default: resolve on PATH, skipping wrappers).
    #[arg(long = "agy-bin")]
    pub(crate) agy_bin: Option<PathBuf>,

    /// Per-probe timeout in seconds.
    #[arg(long = "timeout-seconds", default_value_t = 20, value_parser = parse_positive_u64)]
    pub(crate) timeout_seconds: u64,

    /// Emit machine-readable JSON report on stdout.
    #[arg(long = "json")]
    pub(crate) json: bool,

    /// Print planned probes and exit 0 without spawning agy or tmux.
    #[arg(long = "dry-run")]
    pub(crate) dry_run: bool,

    /// Internal mode: run as a throwaway newline-delimited JSON-RPC stdio MCP server for `stdio-background-hints`.
    #[arg(long = "internal-stdio-mock-server", hide = true)]
    pub(crate) internal_stdio_mock_server: bool,

    /// Internal mode: path where the stdio mock server writes newline-delimited key=value events.
    #[arg(long = "stdio-log-file", hide = true)]
    pub(crate) stdio_log_file: Option<PathBuf>,

    /// Print help information.
    #[arg(long = "help", action = ArgAction::Help)]
    pub(crate) help: Option<bool>,
}

fn parse_positive_u64(raw: &str) -> Result<u64, String> {
    let val = raw
        .parse::<u64>()
        .map_err(|err| format!("expected positive integer: {err}"))?;
    if val == 0 {
        return Err("must be greater than zero".to_owned());
    }
    Ok(val)
}

pub(crate) fn expand_checks(selection: CheckSelection) -> Vec<ProbeKind> {
    match selection {
        CheckSelection::All => vec![
            ProbeKind::ExitHang,
            ProbeKind::Turn1McpRace,
            ProbeKind::HookConversationServiceEnv,
            ProbeKind::PreToolUseOverwrite,
            ProbeKind::HookUserMarkdown,
            ProbeKind::PreInvocationTerminateUserMarkdown,
            ProbeKind::McpPushChannelCapability,
            ProbeKind::SidecarAgentapiAvailability,
            ProbeKind::StdioBackgroundHints,
        ],
        CheckSelection::ExitHang => vec![ProbeKind::ExitHang],
        CheckSelection::Turn1McpRace => vec![ProbeKind::Turn1McpRace],
        CheckSelection::HookConversationServiceEnv => {
            vec![ProbeKind::HookConversationServiceEnv]
        }
        CheckSelection::PreToolUseOverwrite => vec![ProbeKind::PreToolUseOverwrite],
        CheckSelection::HookUserMarkdown => vec![ProbeKind::HookUserMarkdown],
        CheckSelection::PreInvocationTerminateUserMarkdown => {
            vec![ProbeKind::PreInvocationTerminateUserMarkdown]
        }
        CheckSelection::McpPushChannelCapability => vec![ProbeKind::McpPushChannelCapability],
        CheckSelection::SidecarAgentapiAvailability => {
            vec![ProbeKind::SidecarAgentapiAvailability]
        }
        CheckSelection::StdioBackgroundHints => vec![ProbeKind::StdioBackgroundHints],
    }
}
