//! Command-line argument definitions and subcommand dispatch.

mod broker;
mod config;
mod daemon;
mod harness;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand, ValueEnum};

use agentelegraph::client::DEFAULT_LAUNCH_HEALTHZ_TIMEOUT_MS;
use agentelegraph::config::{FlagOverrides, PromptNamePolicy};
use agentelegraph::core::{AckStatus, Harness, PreviewMode, RegisterMode};
use agentelegraph::setup::SetupClient;

#[derive(Debug, Parser)]
#[command(name = "agentelegraph", version, about)]
pub struct Cli {
    #[command(flatten)]
    serve: ServeOverrides,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Args, Default)]
pub struct ServeOverrides {
    /// Path to an optional system YAML config file (defaults to $AGENTELEGRAPH_SYSTEM_CONFIG or /etc/agentelegraph/config.yaml).
    #[arg(long)]
    pub system_config: Option<PathBuf>,

    /// Path to a sparse user YAML config file (defaults to $XDG_CONFIG_HOME/agentelegraph/config.yaml).
    #[arg(long)]
    pub config: Option<PathBuf>,

    /// Loopback host address to bind (overrides server.host).
    #[arg(long)]
    pub host: Option<String>,

    /// TCP port to bind (overrides server.port).
    #[arg(long)]
    pub port: Option<u16>,

    /// HTTP mount path for the Streamable HTTP MCP endpoint (overrides server.mcp_path).
    #[arg(long)]
    pub mcp_path: Option<String>,

    /// Storage backend alias to activate (overrides plugins.storage.backend).
    #[arg(long)]
    pub storage_backend: Option<String>,

    /// SQLite database path or ":memory:" (overrides plugins.storage.backends.sqlite.options.db_path).
    #[arg(long)]
    pub db_path: Option<String>,

    /// Session TTL in seconds (overrides sessions.ttl_seconds).
    #[arg(long)]
    pub ttl_seconds: Option<u64>,

    /// Log level filter (overrides logging.level).
    #[arg(long)]
    pub log_level: Option<String>,
}

impl From<&ServeOverrides> for FlagOverrides {
    fn from(value: &ServeOverrides) -> Self {
        Self {
            system_config: value.system_config.clone(),
            host: value.host.clone(),
            port: value.port,
            mcp_path: value.mcp_path.clone(),
            storage_backend: value.storage_backend.clone(),
            db_path: value.db_path.clone(),
            ttl_seconds: value.ttl_seconds,
            log_level: value.log_level.clone(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Args, Default)]
pub struct BrokerEndpointArgs {
    /// Path to a sparse user YAML config file (defaults to $XDG_CONFIG_HOME/agentelegraph/config.yaml).
    #[arg(long)]
    pub config: Option<PathBuf>,

    /// Loopback host address of the running broker (overrides server.host).
    #[arg(long)]
    pub host: Option<String>,

    /// TCP port of the running broker (overrides server.port).
    #[arg(long)]
    pub port: Option<u16>,
}

impl From<&BrokerEndpointArgs> for FlagOverrides {
    fn from(value: &BrokerEndpointArgs) -> Self {
        Self {
            host: value.host.clone(),
            port: value.port,
            ..Self::default()
        }
    }
}

#[derive(Debug, Args, Default)]
pub struct BrokerUrlArgs {
    /// Path to a sparse user YAML config file (defaults to $XDG_CONFIG_HOME/agentelegraph/config.yaml).
    #[arg(long)]
    pub config: Option<PathBuf>,

    /// Loopback host address to embed in generated client configs (overrides server.host).
    #[arg(long)]
    pub host: Option<String>,

    /// TCP port to embed in generated client configs (overrides server.port).
    #[arg(long)]
    pub port: Option<u16>,

    /// Streamable HTTP MCP path to embed in generated client configs (overrides server.mcp_path).
    #[arg(long)]
    pub mcp_path: Option<String>,
}

impl From<&BrokerUrlArgs> for FlagOverrides {
    fn from(value: &BrokerUrlArgs) -> Self {
        Self {
            host: value.host.clone(),
            port: value.port,
            mcp_path: value.mcp_path.clone(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Args)]
pub struct SendCommandArgs {
    #[command(flatten)]
    broker: BrokerEndpointArgs,
    /// Target session ID (or message body when using `--to-filter` / `--filter-*`).
    to_session: Option<String>,
    /// Message body text (omit when passing `--body` or `--stdin`).
    body_positional: Option<String>,
    /// Explicit message body text (conflicts with `--stdin`).
    #[arg(long = "body", value_name = "TEXT", conflicts_with = "stdin")]
    body_flag: Option<String>,
    /// Read message body from stdin.
    #[arg(long)]
    stdin: bool,
    /// Raw JSON `SessionFilter` object for multi-recipient dispatch.
    #[arg(long = "to-filter", value_name = "JSON")]
    to_filter_json: Option<String>,
    /// Session ID glob facet for filtered sends (`*` / `?`).
    #[arg(long = "filter-session-id", value_name = "GLOB")]
    filter_session_id: Option<String>,
    /// Vendor facet for filtered sends (repeatable or comma-delimited).
    #[arg(long = "filter-vendor", value_delimiter = ',', value_name = "VENDOR")]
    filter_vendor: Vec<String>,
    /// Workspace glob facet for filtered sends (`*` / `?`).
    #[arg(long = "filter-workspace", value_name = "GLOB")]
    filter_workspace: Option<String>,
    /// Registration mode facet for filtered sends (`listen`, `on-demand`, `send-only`).
    #[arg(long = "filter-mode", value_delimiter = ',', value_name = "MODE")]
    filter_mode: Vec<String>,
    /// Live status facet for filtered sends (`listening`, `idle`, `stale`).
    #[arg(long = "filter-status", value_delimiter = ',', value_name = "STATUS")]
    filter_status: Vec<String>,
    /// Session ID to exclude from filtered sends (repeatable).
    #[arg(long = "exclude-session", value_name = "SESSION_ID")]
    exclude_sessions: Vec<String>,
    /// Include the caller's own session in filtered sends (`exclude_self: false`).
    #[arg(long = "include-self")]
    include_self: bool,
    /// Required upper bound on matched recipients for filtered sends.
    #[arg(long = "max-recipients", value_name = "N")]
    max_recipients: Option<usize>,
    /// Optional lower bound on matched recipients for filtered sends (defaults to 1).
    #[arg(long = "min-recipients", value_name = "N")]
    min_recipients: Option<usize>,
    /// Human-readable subject for the message thread.
    #[arg(long, value_name = "SUBJECT")]
    thread: Option<String>,
    /// Optional idempotency key (`<= 128` UTF-8 bytes) for deduplicating single-recipient retries.
    #[arg(long = "idempotency-key", value_name = "KEY")]
    idempotency_key: Option<String>,
    /// Require explicit recipient acknowledgment with an expiry lease.
    #[arg(long = "require-ack")]
    require_ack: bool,
    /// Optional acknowledgment timeout in seconds (`>= 1`; requires `--require-ack`).
    #[arg(
        long = "ack-timeout-seconds",
        value_name = "SECONDS",
        requires = "require_ack"
    )]
    ack_timeout_seconds: Option<u64>,
    /// Wait up to `<SECONDS>` for a correlated reply on a single-recipient send.
    #[arg(long = "wait-reply", value_name = "SECONDS")]
    wait_reply: Option<u64>,
    /// Caller session ID (defaults to env or local conversation/surface cache).
    #[arg(long, value_name = "SESSION_ID")]
    from: Option<String>,
    /// Caller `session_secret` (defaults to env or local conversation/surface cache).
    #[arg(long, value_name = "SECRET")]
    secret: Option<String>,
    /// Preview matched filtered recipients without enqueueing messages.
    #[arg(long)]
    dry_run: bool,
    /// Output raw JSON from the broker's `/messages/send` endpoint.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run the local Streamable HTTP MCP broker (default when no subcommand is given).
    Serve {
        #[command(flatten)]
        overrides: ServeOverrides,
    },
    /// Check whether the local broker is running, or inspect a single message's status.
    Status {
        #[command(flatten)]
        broker: BrokerEndpointArgs,
        /// Inspect delivery and acknowledgment status for a single message ID (`GET /messages/{id}`).
        #[arg(long, value_name = "MESSAGE_ID")]
        message: Option<i64>,
        /// Caller session ID when inspecting `--message` (defaults to env or local conversation/surface cache).
        #[arg(long, value_name = "SESSION_ID", requires = "message")]
        from: Option<String>,
        /// Caller `session_secret` when inspecting `--message` (defaults to env or local conversation/surface cache).
        #[arg(long, value_name = "SECRET", requires = "message")]
        secret: Option<String>,
        /// Output raw JSON from the broker's `/healthz` or `/messages/{id}` endpoint.
        #[arg(long)]
        json: bool,
    },
    /// Inspect active peer conversations and requests waiting for acknowledgment or reply.
    Activity {
        #[command(flatten)]
        broker: BrokerEndpointArgs,
        /// Lookback window in seconds for active conversations (default 3600).
        #[arg(long = "window-seconds", value_name = "SECONDS")]
        window_seconds: Option<u64>,
        /// Show only waiting requests and omit the active conversations table.
        #[arg(long = "waiting-only")]
        waiting_only: bool,
        /// Maximum number of rows returned per section (default 50, capped at 200).
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
        /// Output raw JSON from the broker's `GET /activity` endpoint.
        #[arg(long)]
        json: bool,
    },
    /// List active registered sessions from the local broker.
    #[command(visible_alias = "list")]
    Sessions {
        #[command(flatten)]
        broker: BrokerEndpointArgs,
        /// Output raw JSON from the broker's /sessions endpoint.
        #[arg(long)]
        json: bool,
    },
    /// Send a peer message over loopback HTTP in zero LLM turns.
    Send(Box<SendCommandArgs>),
    /// Drain or wait for inbound messages over loopback HTTP in zero LLM turns.
    Wait {
        #[command(flatten)]
        broker: BrokerEndpointArgs,
        /// Session ID to drain or wait on (defaults to env or local conversation/surface cache).
        #[arg(long, value_name = "SESSION_ID")]
        session: Option<String>,
        /// Wait timeout in seconds (`0` non-blocking drain, `> 0` bounded wait, `-1` block indefinitely).
        #[arg(
            long,
            default_value_t = 0,
            allow_hyphen_values = true,
            value_name = "SECONDS"
        )]
        timeout: i64,
        /// Caller `session_secret` (defaults to env or local conversation/surface cache).
        #[arg(long, value_name = "SECRET")]
        secret: Option<String>,
        /// Output raw JSON from the broker's `/messages/wait` endpoint.
        #[arg(long)]
        json: bool,
    },
    /// Revoke an unread message over loopback HTTP in zero LLM turns.
    Revoke {
        #[command(flatten)]
        broker: BrokerEndpointArgs,
        /// Numeric ID of the unread message to revoke.
        message_id: i64,
        /// Caller session ID (defaults to env or local conversation/surface cache).
        #[arg(long, value_name = "SESSION_ID")]
        from: Option<String>,
        /// Caller `session_secret` (defaults to env or local conversation/surface cache).
        #[arg(long, value_name = "SECRET")]
        secret: Option<String>,
        /// Output raw JSON from the broker's `/messages/revoke` endpoint.
        #[arg(long)]
        json: bool,
    },
    /// Report recipient acknowledgment status (`accepted`, `started`, `finished`, `failed`) for a message.
    Ack {
        #[command(flatten)]
        broker: BrokerEndpointArgs,
        /// Numeric ID of the message to acknowledge.
        message_id: i64,
        /// Recipient acknowledgment transition status.
        #[arg(value_enum)]
        status: AckStatusArg,
        /// Optional short note (`<= 500` UTF-8 bytes) describing progress or failure details.
        #[arg(long, value_name = "TEXT")]
        note: Option<String>,
        /// Caller session ID (defaults to env or local conversation/surface cache).
        #[arg(long, value_name = "SESSION_ID")]
        from: Option<String>,
        /// Caller `session_secret` (defaults to env or local conversation/surface cache).
        #[arg(long, value_name = "SECRET")]
        secret: Option<String>,
        /// Output raw JSON from the broker's `POST /messages/{id}/status` endpoint.
        #[arg(long)]
        json: bool,
    },
    /// Retrieve conversation history scoped to the caller session over loopback HTTP.
    Messages {
        #[command(flatten)]
        broker: BrokerEndpointArgs,
        /// Filter to messages exchanged with a specific peer session (either direction).
        #[arg(long, value_name = "SESSION_ID")]
        peer: Option<String>,
        /// Filter to messages matching an exact thread subject.
        #[arg(long, value_name = "SUBJECT")]
        thread: Option<String>,
        /// Return messages with ID strictly greater than `<ID>` for forward pagination.
        #[arg(long = "since-id", value_name = "ID")]
        since_id: Option<i64>,
        /// Maximum number of messages to return (default 50, capped at 200).
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
        /// Caller session ID (defaults to env or local conversation/surface cache).
        #[arg(long, value_name = "SESSION_ID")]
        from: Option<String>,
        /// Caller `session_secret` (defaults to env or local conversation/surface cache).
        #[arg(long, value_name = "SECRET")]
        secret: Option<String>,
        /// Output raw JSON from the broker's `GET /messages` endpoint.
        #[arg(long)]
        json: bool,
    },
    /// Cancel parked `wait_for_message` listeners on the local broker.
    CancelWaiter {
        #[command(flatten)]
        broker: BrokerEndpointArgs,
        /// Session ID whose parked `wait_for_message` listener should be cancelled.
        #[arg(required_unless_present = "all", conflicts_with = "all")]
        session_id: Option<String>,
        /// Cancel all parked `wait_for_message` listeners across all sessions.
        #[arg(long, conflicts_with = "session_id")]
        all: bool,
        /// Output raw JSON from the broker's /waiters/cancel endpoint.
        #[arg(long)]
        json: bool,
    },
    /// Inspect shipped defaults, YAML schema, or effective merged configuration.
    Config {
        #[command(subcommand)]
        action: ConfigCommand,
    },
    /// Run a client PreToolUse / session-name parity hook.
    Hook {
        #[command(subcommand)]
        action: HookCommand,
    },
    /// Install plugins, shared skill, and optional launchd plist for non-Nix setups.
    Setup {
        #[command(flatten)]
        broker: BrokerUrlArgs,
        /// Preview planned writes without modifying disk.
        #[arg(long)]
        dry_run: bool,
        /// Clients to configure (auto-detects installed CLIs on PATH and Claude Desktop when omitted).
        #[arg(long, value_delimiter = ',')]
        clients: Option<Vec<SetupClientArg>>,
        /// Also write ~/Library/LaunchAgents/io.github.nhooey.agentelegraph.plist.
        #[arg(long)]
        service: bool,
        /// Write direct Streamable HTTP URLs instead of stdio `agentelegraph mcp-proxy` commands into generated client configs.
        #[arg(long = "direct-http")]
        direct_http: bool,
    },
    /// Launch a supported AI CLI pre-named and registered with agentelegraph.
    Launch {
        /// AI CLI harness to exec (resolved from PATH unless `--bin` is given).
        harness: HarnessArg,
        #[command(flatten)]
        broker: BrokerEndpointArgs,
        /// Explicit path to the target executable to exec instead of resolving `<harness>` from PATH.
        #[arg(long = "bin", value_name = "PATH")]
        bin: Option<PathBuf>,
        /// Session name / conversation title to register under (defaults to `<cwd-basename>`).
        #[arg(long, visible_alias = "session-title", value_name = "NAME")]
        name: Option<String>,
        /// Registration mode controlling how inbound messages are handled (defaults to `listen`, or inherits `AGENTELEGRAPH_LAUNCH_MODE` on wrapper re-entry).
        #[arg(long, value_enum)]
        mode: Option<RegisterModeArg>,
        /// Always prompt on `/dev/tty` for a session name on eligible fresh launches (overrides `launch.prompt_name`).
        #[arg(long = "prompt-name", conflicts_with = "no_prompt_name")]
        prompt_name: bool,
        /// Never prompt for a session name (overrides `launch.prompt_name`).
        #[arg(long = "no-prompt-name", conflicts_with = "prompt_name")]
        no_prompt_name: bool,
        /// Bypass agentelegraph completely (skips broker lookup, prompt, PTY proxy, and registration) and exec the underlying harness directly.
        #[arg(long = "no-agentelegraph", visible_alias = "no-register")]
        no_agentelegraph: bool,
        /// Probe the broker's `/healthz` endpoint before launching and fail fast if unreachable or unhealthy.
        #[arg(long = "check-broker", alias = "require-broker")]
        check_broker: bool,
        /// Timeout in milliseconds for the `--check-broker` `/healthz` probe.
        #[arg(
            long = "healthz-timeout-ms",
            default_value_t = DEFAULT_LAUNCH_HEALTHZ_TIMEOUT_MS,
            value_parser = clap::value_parser!(u64).range(1..),
            value_name = "MS"
        )]
        healthz_timeout_ms: u64,
        /// Print the resolved command without executing it.
        #[arg(long)]
        dry_run: bool,
        /// Extra arguments passed through to the underlying CLI (place after `--`).
        #[arg(last = true)]
        extra_args: Vec<String>,
    },
    /// Run a stdio-to-Streamable-HTTP MCP reconnect proxy shielding listeners across broker restarts.
    McpProxy {
        #[command(flatten)]
        broker: BrokerUrlArgs,
        /// Maximum seconds to wait for broker `/healthz` recovery before surfacing an error (overrides `proxy.reconnect_timeout_seconds`).
        #[arg(
            long = "reconnect-timeout-seconds",
            value_parser = clap::value_parser!(u64).range(1..),
            value_name = "SECS"
        )]
        reconnect_timeout_seconds: Option<u64>,
    },
    /// Render a sample peer exchange using the effective `display` configuration.
    Preview {
        /// Path to a sparse user YAML config file (defaults to $XDG_CONFIG_HOME/agentelegraph/config.yaml).
        #[arg(long)]
        config: Option<PathBuf>,
        /// Output rendering target (`auto` detects Antigravity/agent context vs interactive TTY).
        #[arg(long, value_enum, default_value_t = PreviewFormatArg::Auto)]
        format: PreviewFormatArg,
    },
    /// Read or update the current Antigravity conversation title via local ConversationService.
    SessionTitle {
        /// Unconditionally set the conversation title to `<NAME>`.
        #[arg(long, value_name = "NAME", conflicts_with = "ensure")]
        set: Option<String>,
        /// Set the conversation title to `<DEFAULT>` only if it is currently unset.
        #[arg(long, value_name = "DEFAULT", conflicts_with = "set")]
        ensure: Option<String>,
        /// Output structured JSON (`{"title": ..., "updated": ...}`).
        #[arg(long)]
        json: bool,
    },
    /// Run an opt-in sidecar bridge forwarding inbound broker messages to a desktop harness.
    PushBridge {
        /// Target harness adapter for the push bridge.
        #[arg(long, value_enum, default_value_t = PushBridgeHarnessArg::AntigravityApp)]
        harness: PushBridgeHarnessArg,
        #[command(flatten)]
        broker: BrokerUrlArgs,
        /// Override directory containing Antigravity conversation state cache files.
        #[arg(long, value_name = "DIR")]
        state_dir: Option<PathBuf>,
        /// Poll interval in milliseconds between broker inbox checks.
        #[arg(
            long = "poll-interval-ms",
            default_value_t = daemon::push_bridge::DEFAULT_POLL_INTERVAL_MS,
            value_parser = clap::value_parser!(u64).range(10..),
            value_name = "MS"
        )]
        poll_interval_ms: u64,
        /// Bounded timeout in milliseconds for each `agentapi send-message` invocation.
        #[arg(
            long = "agentapi-timeout-ms",
            default_value_t = daemon::push_bridge::DEFAULT_AGENTAPI_TIMEOUT_MS,
            value_parser = clap::value_parser!(u64).range(100..),
            value_name = "MS"
        )]
        agentapi_timeout_ms: u64,
        /// Run a single discovery and delivery cycle and then exit.
        #[arg(long)]
        once: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PushBridgeHarnessArg {
    #[value(name = "antigravity-app")]
    AntigravityApp,
}

impl From<PushBridgeHarnessArg> for daemon::push_bridge::PushBridgeHarness {
    fn from(value: PushBridgeHarnessArg) -> Self {
        match value {
            PushBridgeHarnessArg::AntigravityApp => Self::AntigravityApp,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum HarnessArg {
    Agy,
    Claude,
    Codex,
    Opencode,
}

impl From<HarnessArg> for Harness {
    fn from(value: HarnessArg) -> Self {
        match value {
            HarnessArg::Agy => Self::Antigravity,
            HarnessArg::Claude => Self::ClaudeCode,
            HarnessArg::Codex => Self::Codex,
            HarnessArg::Opencode => Self::OpenCode,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SetupClientArg {
    Agy,
    Claude,
    #[value(name = "claude-desktop")]
    ClaudeDesktop,
    Codex,
    Opencode,
}

impl From<SetupClientArg> for SetupClient {
    fn from(value: SetupClientArg) -> Self {
        match value {
            SetupClientArg::Agy => Self::Harness(Harness::Antigravity),
            SetupClientArg::Claude => Self::Harness(Harness::ClaudeCode),
            SetupClientArg::ClaudeDesktop => Self::ClaudeDesktop,
            SetupClientArg::Codex => Self::Harness(Harness::Codex),
            SetupClientArg::Opencode => Self::Harness(Harness::OpenCode),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RegisterModeArg {
    Listen,
    OnDemand,
    SendOnly,
}

impl From<RegisterModeArg> for RegisterMode {
    fn from(value: RegisterModeArg) -> Self {
        match value {
            RegisterModeArg::Listen => Self::Listen,
            RegisterModeArg::OnDemand => Self::OnDemand,
            RegisterModeArg::SendOnly => Self::SendOnly,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum AckStatusArg {
    Accepted,
    Started,
    Finished,
    Failed,
}

impl From<AckStatusArg> for AckStatus {
    fn from(value: AckStatusArg) -> Self {
        match value {
            AckStatusArg::Accepted => Self::Accepted,
            AckStatusArg::Started => Self::Started,
            AckStatusArg::Finished => Self::Finished,
            AckStatusArg::Failed => Self::Failed,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PreviewFormatArg {
    Auto,
    Terminal,
    Markdown,
}

impl From<PreviewFormatArg> for PreviewMode {
    fn from(value: PreviewFormatArg) -> Self {
        match value {
            PreviewFormatArg::Auto => Self::Auto,
            PreviewFormatArg::Terminal => Self::Terminal,
            PreviewFormatArg::Markdown => Self::Markdown,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Print effective merged YAML configuration.
    Show {
        #[command(flatten)]
        overrides: ServeOverrides,
    },
    /// Validate configuration and exit 0 on success or 2 on error.
    Check {
        #[command(flatten)]
        overrides: ServeOverrides,
    },
    /// Print the complete shipped defaults YAML verbatim.
    PrintDefault,
    /// Print the JSON Schema (serialized as YAML) for editor autocomplete and validation.
    Schema,
}

#[derive(Debug, Subcommand)]
pub enum HookCommand {
    /// Emit resolved session context on Claude Code SessionStart (reads SessionStart JSON from stdin).
    ClaudeSessionStart,
    /// Record `/agentelegraph register` start timestamp on Claude Code UserPromptSubmit (reads JSON from stdin).
    ClaudePromptSubmit,
    /// Enforce Claude Code session custom-title parity and auto-populate missing `register` inputs (reads PreToolUse JSON from stdin).
    ClaudePreRegister,
    /// Cache `session_secret` and surface reconnect unread counts after Claude Code `register` (reads PostToolUse JSON from stdin).
    ClaudePostRegister,
    /// Display inbound `wait_for_message` results via Claude Code's PostToolUse `systemMessage`.
    ClaudePostWaitForMessage,
    /// Sync multiplexer tab title and (when ConversationService env is available) pre-set Antigravity conversation title on SessionStart.
    AntigravitySessionStart,
    /// Record `/agentelegraph register` start timestamp on Antigravity PreInvocation (reads JSON from stdin).
    AntigravityPromptSubmit,
    /// Enforce Antigravity conversation title parity and inject cached `session_secret` on `register` / `wait_for_message`.
    AntigravityPreRegister,
    /// Cache `session_id` and `session_secret` after Antigravity `register` (reads PostToolUse JSON from stdin).
    AntigravityPostRegister,
    /// Drain queued broker Markdown cards on Antigravity PostInvocation and emit inline `metadata.user_markdown`.
    AntigravityPostInvocation,
    /// Opt-in guarded Antigravity `Stop` hook checking whether a `listen`-mode session needs to re-park `wait_for_message`.
    AntigravityStop,
    /// Verify a Codex rollout JSONL file's title matches `session_id`.
    CodexCheckSession {
        /// Path to the Codex rollout JSONL file.
        #[arg(long)]
        rollout: PathBuf,
        /// Requested `session_id` to verify.
        #[arg(long)]
        session_id: String,
    },
}

/// Dispatches the parsed CLI invocation and returns the process exit code.
pub async fn run(cli: Cli) -> ExitCode {
    match cli.command {
        Some(Command::Config { action }) => config::manage::run(action),
        Some(Command::Hook { action }) => harness::hook::run(action).await,
        Some(Command::Setup {
            broker,
            dry_run,
            clients,
            service,
            direct_http,
        }) => {
            let setup_clients =
                clients.map(|items| items.into_iter().map(SetupClient::from).collect::<Vec<_>>());
            config::setup::run(&broker, dry_run, setup_clients, service, direct_http)
        }
        Some(Command::Launch {
            harness,
            broker,
            bin,
            name,
            mode,
            prompt_name,
            no_prompt_name,
            no_agentelegraph,
            check_broker,
            healthz_timeout_ms,
            dry_run,
            extra_args,
        }) => {
            let prompt_name_override = if prompt_name {
                Some(PromptNamePolicy::Always)
            } else if no_prompt_name {
                Some(PromptNamePolicy::Never)
            } else {
                None
            };
            harness::launch::run(harness::launch::LaunchRequest {
                harness: harness.into(),
                broker: &broker,
                bin: bin.as_deref(),
                name: name.as_deref(),
                mode: mode.map(RegisterMode::from),
                prompt_name_override,
                no_agentelegraph,
                check_broker,
                healthz_timeout_ms,
                dry_run,
                extra_args: &extra_args,
            })
            .await
        }
        Some(Command::McpProxy {
            broker,
            reconnect_timeout_seconds,
        }) => daemon::mcp_proxy::run(&broker, reconnect_timeout_seconds).await,
        Some(Command::Preview { config, format }) => {
            config::preview::run(config.as_deref(), format)
        }
        Some(Command::SessionTitle { set, ensure, json }) => {
            harness::session_title::run(set.as_deref(), ensure.as_deref(), json).await
        }
        Some(Command::PushBridge {
            harness,
            broker,
            state_dir,
            poll_interval_ms,
            agentapi_timeout_ms,
            once,
        }) => {
            let flags = FlagOverrides::from(&broker);
            daemon::push_bridge::run(
                harness.into(),
                broker.config.as_deref(),
                &flags,
                state_dir,
                poll_interval_ms,
                agentapi_timeout_ms,
                once,
            )
            .await
        }
        Some(Command::Status {
            broker,
            message,
            from,
            secret,
            json,
        }) => {
            let flags = FlagOverrides::from(&broker);
            let args = broker::status::StatusCliArgs {
                message_id: message,
                from,
                secret,
                json,
            };
            broker::status::run(broker.config.as_deref(), &flags, &args).await
        }
        Some(Command::Activity {
            broker,
            window_seconds,
            waiting_only,
            limit,
            json,
        }) => {
            let flags = FlagOverrides::from(&broker);
            let args = broker::activity::ActivityCliArgs {
                window_seconds,
                waiting_only,
                limit,
                json,
            };
            broker::activity::run(broker.config.as_deref(), &flags, &args).await
        }
        Some(Command::Sessions { broker, json }) => {
            let flags = FlagOverrides::from(&broker);
            broker::sessions::run(broker.config.as_deref(), &flags, json).await
        }
        Some(Command::Send(send_cmd)) => {
            let SendCommandArgs {
                broker,
                to_session,
                body_positional,
                body_flag,
                stdin,
                to_filter_json,
                filter_session_id,
                filter_vendor,
                filter_workspace,
                filter_mode,
                filter_status,
                exclude_sessions,
                include_self,
                max_recipients,
                min_recipients,
                thread,
                idempotency_key,
                require_ack,
                ack_timeout_seconds,
                wait_reply,
                from,
                secret,
                dry_run,
                json,
            } = *send_cmd;
            let flags = FlagOverrides::from(&broker);
            let args = broker::send::SendCliArgs {
                to_session,
                body_positional,
                body_flag,
                stdin,
                to_filter_json,
                filter_session_id,
                filter_vendor,
                filter_workspace,
                filter_mode,
                filter_status,
                exclude_sessions,
                include_self,
                max_recipients,
                min_recipients,
                thread,
                idempotency_key,
                require_ack,
                ack_timeout_seconds,
                wait_reply,
                from,
                secret,
                dry_run,
                json,
            };
            broker::send::run(broker.config.as_deref(), &flags, &args).await
        }
        Some(Command::Wait {
            broker,
            session,
            timeout,
            secret,
            json,
        }) => {
            let flags = FlagOverrides::from(&broker);
            broker::wait::run(
                broker.config.as_deref(),
                &flags,
                session.as_deref(),
                timeout,
                secret.as_deref(),
                json,
            )
            .await
        }
        Some(Command::Revoke {
            broker,
            message_id,
            from,
            secret,
            json,
        }) => {
            let flags = FlagOverrides::from(&broker);
            broker::revoke::run(
                broker.config.as_deref(),
                &flags,
                message_id,
                from.as_deref(),
                secret.as_deref(),
                json,
            )
            .await
        }
        Some(Command::Ack {
            broker,
            message_id,
            status,
            note,
            from,
            secret,
            json,
        }) => {
            let flags = FlagOverrides::from(&broker);
            let args = broker::ack::AckCliArgs {
                message_id,
                status: status.into(),
                note,
                from,
                secret,
                json,
            };
            broker::ack::run(broker.config.as_deref(), &flags, &args).await
        }
        Some(Command::Messages {
            broker,
            peer,
            thread,
            since_id,
            limit,
            from,
            secret,
            json,
        }) => {
            let flags = FlagOverrides::from(&broker);
            let args = broker::messages::MessagesCliArgs {
                peer,
                thread,
                since_id,
                limit,
                from,
                secret,
                json,
            };
            broker::messages::run(broker.config.as_deref(), &flags, &args).await
        }
        Some(Command::CancelWaiter {
            broker,
            session_id,
            all,
            json,
        }) => {
            let flags = FlagOverrides::from(&broker);
            broker::cancel_waiter::run(
                broker.config.as_deref(),
                &flags,
                session_id.as_deref(),
                all,
                json,
            )
            .await
        }
        Some(Command::Serve { overrides }) => daemon::serve::run(&overrides).await,
        None => daemon::serve::run(&cli.serve).await,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn cli_scopes_server_overrides_per_subcommand() {
        assert!(Cli::try_parse_from(["agentelegraph", "--port", "8080"]).is_ok());
        assert!(Cli::try_parse_from(["agentelegraph", "serve", "--port", "8080"]).is_ok());
        assert!(Cli::try_parse_from(["agentelegraph", "status", "--port", "8080"]).is_ok());
        assert!(
            Cli::try_parse_from(["agentelegraph", "sessions", "--port", "8080", "--json"]).is_ok()
        );
        assert!(Cli::try_parse_from(["agentelegraph", "list", "--port", "8080"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "cancel-waiter",
                "agy-main",
                "--port",
                "8080",
                "--json"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "send",
                "peer-1",
                "hello",
                "--idempotency-key",
                "req-42",
                "--json"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from(["agentelegraph", "cancel-waiter", "--all", "--port", "8080"])
                .is_ok()
        );
        assert!(Cli::try_parse_from(["agentelegraph", "cancel-waiter"]).is_err());
        assert!(
            Cli::try_parse_from(["agentelegraph", "cancel-waiter", "agy-main", "--all"]).is_err()
        );
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "setup",
                "--port",
                "8080",
                "--mcp-path",
                "/custom",
                "--direct-http"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "setup",
                "--clients",
                "claude-desktop",
                "--dry-run"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "setup",
                "--clients",
                "claude,claude-desktop,agy,codex,opencode"
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["agentelegraph", "launch", "agy", "--port", "8080"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "launch",
                "agy",
                "--bin",
                "/opt/wrappers/agy-env",
                "--check-broker",
                "--healthz-timeout-ms",
                "250",
                "--port",
                "8080",
                "--dry-run"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from(["agentelegraph", "launch", "agy", "--require-broker"]).is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "launch",
                "agy",
                "--session-title",
                "My Task"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "launch",
                "agy",
                "--healthz-timeout-ms",
                "0"
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from(["agentelegraph", "launch", "agy", "--db-path", ":memory:"])
                .is_err()
        );
        assert!(Cli::try_parse_from(["agentelegraph", "launch", "agy", "--prompt-name"]).is_ok());
        assert!(
            Cli::try_parse_from(["agentelegraph", "launch", "agy", "--no-prompt-name"]).is_ok()
        );
        assert!(
            Cli::try_parse_from(["agentelegraph", "launch", "agy", "--no-agentelegraph"]).is_ok()
        );
        assert!(Cli::try_parse_from(["agentelegraph", "launch", "agy", "--no-register"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "launch",
                "agy",
                "--prompt-name",
                "--no-prompt-name"
            ])
            .is_err()
        );
        assert!(Cli::try_parse_from(["agentelegraph", "hook", "claude-session-start"]).is_ok());
        assert!(Cli::try_parse_from(["agentelegraph", "hook", "claude-prompt-submit"]).is_ok());
        assert!(Cli::try_parse_from(["agentelegraph", "hook", "claude-post-register"]).is_ok());
        assert!(
            Cli::try_parse_from(["agentelegraph", "hook", "antigravity-session-start"]).is_ok()
        );
        assert!(
            Cli::try_parse_from(["agentelegraph", "hook", "antigravity-prompt-submit"]).is_ok()
        );
        assert!(
            Cli::try_parse_from(["agentelegraph", "hook", "antigravity-post-register"]).is_ok()
        );
        assert!(Cli::try_parse_from(["agentelegraph", "hook", "antigravity-stop"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "send",
                "peer-1",
                "hello",
                "--thread",
                "Greeting",
                "--wait-reply",
                "15",
                "--from",
                "me",
                "--secret",
                "sec",
                "--port",
                "8080",
                "--json"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "send",
                "peer-1",
                "hello",
                "--idempotency-key",
                "req-42",
                "--json"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "send",
                "--filter-vendor",
                "codex",
                "--max-recipients",
                "3",
                "--dry-run",
                "--stdin"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "wait",
                "--session",
                "me",
                "--timeout",
                "-1",
                "--secret",
                "sec",
                "--json"
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["agentelegraph", "wait"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "revoke",
                "42",
                "--from",
                "me",
                "--secret",
                "sec",
                "--json"
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["agentelegraph", "revoke"]).is_err());
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "hook",
                "claude-pre-register",
                "--port",
                "8080"
            ])
            .is_err()
        );
        assert!(Cli::try_parse_from(["agentelegraph", "mcp-proxy"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "mcp-proxy",
                "--host",
                "127.0.0.1",
                "--port",
                "8080",
                "--mcp-path",
                "/custom",
                "--reconnect-timeout-seconds",
                "15"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "mcp-proxy",
                "--reconnect-timeout-seconds",
                "0"
            ])
            .is_err()
        );
        assert!(Cli::try_parse_from(["agentelegraph", "preview"]).is_ok());
        assert!(Cli::try_parse_from(["agentelegraph", "preview", "--format", "markdown"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "preview",
                "--format",
                "terminal",
                "--config",
                "/tmp/config.yaml"
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["agentelegraph", "preview", "--format", "invalid"]).is_err());
        assert!(Cli::try_parse_from(["agentelegraph", "config", "show"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "config",
                "show",
                "--system-config",
                "/etc/agentelegraph/config.yaml",
                "--config",
                "/tmp/config.yaml",
                "--storage-backend",
                "sqlite",
                "--db-path",
                ":memory:"
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["agentelegraph", "config", "check"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "config",
                "check",
                "--system-config",
                "/etc/agentelegraph/config.yaml",
                "--config",
                "/tmp/config.yaml",
                "--storage-backend",
                "datalevin"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "serve",
                "--system-config",
                "/etc/agentelegraph/config.yaml",
                "--storage-backend",
                "sqlite"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "launch",
                "agy",
                "--storage-backend",
                "sqlite"
            ])
            .is_err()
        );
        assert!(Cli::try_parse_from(["agentelegraph", "config", "print-default"]).is_ok());
        assert!(Cli::try_parse_from(["agentelegraph", "config", "schema"]).is_ok());
        assert!(Cli::try_parse_from(["agentelegraph", "session-title"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "session-title",
                "--ensure",
                "agentelegraph"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "session-title",
                "--set",
                "agy-main",
                "--json"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "session-title",
                "--set",
                "a",
                "--ensure",
                "b"
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "push-bridge",
                "--harness",
                "antigravity-app"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "push-bridge",
                "--harness",
                "antigravity-app",
                "--port",
                "8080",
                "--poll-interval-ms",
                "250",
                "--agentapi-timeout-ms",
                "5000",
                "--once"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from(["agentelegraph", "push-bridge", "--harness", "unknown"]).is_err()
        );
        assert!(
            Cli::try_parse_from(["agentelegraph", "push-bridge", "--poll-interval-ms", "5"])
                .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "messages",
                "--peer",
                "agnes",
                "--thread",
                "Deploy",
                "--since-id",
                "12",
                "--limit",
                "25",
                "--from",
                "hank",
                "--secret",
                "sec-hank",
                "--port",
                "8080",
                "--json"
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["agentelegraph", "messages"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "ack",
                "42",
                "accepted",
                "--note",
                "on it",
                "--from",
                "agnes",
                "--secret",
                "sec-agnes",
                "--port",
                "8080",
                "--json"
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["agentelegraph", "ack", "42", "started"]).is_ok());
        assert!(Cli::try_parse_from(["agentelegraph", "ack", "42", "finished"]).is_ok());
        assert!(Cli::try_parse_from(["agentelegraph", "ack", "42", "failed"]).is_ok());
        assert!(Cli::try_parse_from(["agentelegraph", "ack", "42", "unacked"]).is_err());
        assert!(Cli::try_parse_from(["agentelegraph", "ack", "42"]).is_err());
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "status",
                "--message",
                "42",
                "--from",
                "hank",
                "--secret",
                "sec-hank",
                "--port",
                "8080",
                "--json"
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["agentelegraph", "status", "--from", "hank"]).is_err());
        assert!(Cli::try_parse_from(["agentelegraph", "activity"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "agentelegraph",
                "activity",
                "--window-seconds",
                "300",
                "--waiting-only",
                "--limit",
                "25",
                "--port",
                "8080",
                "--json"
            ])
            .is_ok()
        );
    }
}
