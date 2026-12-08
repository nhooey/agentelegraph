use std::path::PathBuf;

use clap::{ArgAction, Parser, ValueEnum};
use serde::Serialize;

pub(crate) const AGY_EXIT_BANNER: &str = "Resume with -c (or command below):";
pub(crate) const CANARY_PARK_TOOL: &str = "canary_park";
pub(crate) const CANARY_PING_TOOL: &str = "canary_ping";
pub(crate) const CANARY_MUTATED_TOKEN: &str = "mutated-by-hook";
pub(crate) const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
pub(crate) const TURN1_TOOLS_LIST_DELAY_MS: u64 = 1500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum CheckSelection {
    All,
    ExitHang,
    Turn1McpRace,
    HookConversationServiceEnv,
    PreToolUseUpdatedInput,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProbeKind {
    ExitHang,
    Turn1McpRace,
    HookConversationServiceEnv,
    PreToolUseUpdatedInput,
}

impl ProbeKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::ExitHang => "exit-hang",
            Self::Turn1McpRace => "turn1-mcp-race",
            Self::HookConversationServiceEnv => "hook-conversation-service-env",
            Self::PreToolUseUpdatedInput => "pre-tool-use-updated-input",
        }
    }

    pub(crate) const fn spec(self) -> ProbeSpec {
        match self {
            Self::ExitHang => ProbeSpec {
                name: "exit-hang",
                summary: "Verify whether bare agy cancels parked background MCP tools on /exit instead of hanging.",
                pr_ref: "PR #49",
                workaround_files: &["src/launch/exit_banner.rs", "src/launch/pty.rs"],
                workaround_symbols: &["ExitBannerWatcher"],
                retirement_guidance: "Remove ExitBannerWatcher in src/launch/exit_banner.rs and its PTY cancel-waiter hook in src/launch/pty.rs (PR #49).",
            },
            Self::Turn1McpRace => ProbeSpec {
                name: "turn1-mcp-race",
                summary: "Verify whether bare agy waits for delayed MCP tools/list before executing turn 1 of --prompt-interactive.",
                pr_ref: "PR #50",
                workaround_files: &["src/launch/pty.rs"],
                workaround_symbols: &["PromptReadyWatcher", "post-tools/list PTY injector"],
                retirement_guidance: "Remove PromptReadyWatcher and the post-tools/list PTY prompt injector in src/launch/pty.rs (PR #50).",
            },
            Self::HookConversationServiceEnv => ProbeSpec {
                name: "hook-conversation-service-env",
                summary: "Verify whether bare agy injects ANTIGRAVITY_LS_ADDRESS and ANTIGRAVITY_CSRF_TOKEN into SessionStart hook subprocesses.",
                pr_ref: "antigravity-session-start",
                workaround_files: &["skills/agentelegraph/SKILL.md", "src/hooks/antigravity.rs"],
                workaround_symbols: &["agentelegraph session-title", "handle_session_start"],
                retirement_guidance: "Retire the Turn 1 `agentelegraph session-title` CLI fallback from default Antigravity startup guidance in skills/agentelegraph/SKILL.md.",
            },
            Self::PreToolUseUpdatedInput => ProbeSpec {
                name: "pre-tool-use-updated-input",
                summary: "Verify whether bare agy applies PreToolUse updatedInput mutations to MCP tool arguments.",
                pr_ref: "antigravity-resume-and-secret-cache",
                workaround_files: &["src/hooks/antigravity.rs", "src/hooks/mod.rs"],
                workaround_symbols: &[
                    "evaluate_pre_register_with_state",
                    "format_resumed_session_start_system_message",
                ],
                retirement_guidance: "Simplify resumed Antigravity SessionStart prose once bare agy applies PreToolUse updatedInput mutations to MCP tool arguments.",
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
            ProbeKind::PreToolUseUpdatedInput,
        ],
        CheckSelection::ExitHang => vec![ProbeKind::ExitHang],
        CheckSelection::Turn1McpRace => vec![ProbeKind::Turn1McpRace],
        CheckSelection::HookConversationServiceEnv => {
            vec![ProbeKind::HookConversationServiceEnv]
        }
        CheckSelection::PreToolUseUpdatedInput => vec![ProbeKind::PreToolUseUpdatedInput],
    }
}
