//! Command-line argument structs and `ValueEnum` wrappers for `agentelegraph`.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

use agentelegraph::client::DEFAULT_LAUNCH_HEALTHZ_TIMEOUT_MS;
use agentelegraph::config::FlagOverrides;
use agentelegraph::core::{
    AckState, AckStatus, DeliveryState, Harness, PreviewMode, QuerySort, QueryView,
    RecipientStatus, RegisterMode, SummaryGroupBy,
};
use agentelegraph::setup::SetupClient;

use super::{broker, daemon};

fn parse_positive_usize(raw: &str) -> Result<usize, String> {
    let value: usize = raw
        .parse()
        .map_err(|err| format!("invalid integer `{raw}`: {err}"))?;
    if value == 0 {
        return Err("value must be at least 1".to_owned());
    }
    Ok(value)
}

#[derive(Debug, Parser)]
#[command(name = "agentelegraph", version, about)]
pub struct Cli {
    #[command(flatten)]
    pub(super) serve: ServeOverrides,

    #[command(subcommand)]
    pub(super) command: Option<Command>,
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

impl ServeOverrides {
    /// Returns the CLI flag names of any non-default top-level serve overrides that were supplied.
    #[must_use]
    pub fn provided_flags(&self) -> Vec<&'static str> {
        let mut flags = Vec::new();
        if self.system_config.is_some() {
            flags.push("--system-config");
        }
        if self.config.is_some() {
            flags.push("--config");
        }
        if self.host.is_some() {
            flags.push("--host");
        }
        if self.port.is_some() {
            flags.push("--port");
        }
        if self.mcp_path.is_some() {
            flags.push("--mcp-path");
        }
        if self.storage_backend.is_some() {
            flags.push("--storage-backend");
        }
        if self.db_path.is_some() {
            flags.push("--db-path");
        }
        if self.ttl_seconds.is_some() {
            flags.push("--ttl-seconds");
        }
        if self.log_level.is_some() {
            flags.push("--log-level");
        }
        flags
    }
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
    /// Path to an optional system YAML config file (defaults to $AGENTELEGRAPH_SYSTEM_CONFIG or /etc/agentelegraph/config.yaml).
    #[arg(long)]
    pub system_config: Option<PathBuf>,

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
            system_config: value.system_config.clone(),
            host: value.host.clone(),
            port: value.port,
            ..Self::default()
        }
    }
}

#[derive(Debug, Args, Default)]
pub struct BrokerUrlArgs {
    /// Path to an optional system YAML config file (defaults to $AGENTELEGRAPH_SYSTEM_CONFIG or /etc/agentelegraph/config.yaml).
    #[arg(long)]
    pub system_config: Option<PathBuf>,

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
            system_config: value.system_config.clone(),
            host: value.host.clone(),
            port: value.port,
            mcp_path: value.mcp_path.clone(),
            ..Self::default()
        }
    }
}

/// Shared message/query filter, sort, pagination, and body-inclusion flags flattened across
/// `query`, `unread`, and `messages`.
#[derive(Debug, Args)]
pub struct MessageFilterArgs {
    /// Filter messages/threads by recipient session ID or `*`/`?` glob.
    #[arg(long, value_name = "GLOB")]
    pub(super) to: Option<String>,
    /// Filter messages/threads by thread subject or `*`/`?` glob.
    #[arg(long, value_name = "GLOB")]
    pub(super) thread: Option<String>,
    /// Filter by live liveness status (`listening`, `idle`, `stale`; applies to session status on session views and recipient status on message/thread views).
    #[arg(long, value_enum, value_delimiter = ',', value_name = "STATUS")]
    pub(super) status: Vec<RecipientStatusArg>,
    /// Filter messages/threads by sender live liveness status (`listening`, `idle`, `stale`).
    #[arg(
        long = "sender-status",
        value_enum,
        value_delimiter = ',',
        value_name = "STATUS"
    )]
    pub(super) sender_status: Vec<RecipientStatusArg>,
    /// Filter messages/threads by acknowledgment state (`unacked`, `accepted`, `started`, `finished`, `failed`).
    #[arg(
        long = "ack-state",
        value_enum,
        value_delimiter = ',',
        value_name = "ACK_STATE"
    )]
    pub(super) ack_state: Vec<AckStateArg>,
    /// Filter messages/threads by whether their `require_ack` lease has expired (`true` or `false`).
    #[arg(
        long = "ack-expired",
        num_args = 0..=1,
        default_missing_value = "true",
        value_name = "BOOL"
    )]
    pub(super) ack_expired: Option<bool>,
    /// Minimum message age (seconds or human duration, e.g. `30s`, `5m`, `1h`).
    #[arg(long = "min-age", value_name = "DURATION")]
    pub(super) min_age: Option<String>,
    /// Maximum message age (seconds or human duration, e.g. `30s`, `5m`, `1h`).
    #[arg(long = "max-age", value_name = "DURATION")]
    pub(super) max_age: Option<String>,
    /// Inclusive lower bound on message creation timestamp (RFC 3339 or Unix milliseconds).
    #[arg(long = "created-after", value_name = "TIMESTAMP")]
    pub(super) created_after: Option<String>,
    /// Inclusive upper bound on message creation timestamp (RFC 3339 or Unix milliseconds).
    #[arg(long = "created-before", value_name = "TIMESTAMP")]
    pub(super) created_before: Option<String>,
    /// Explicit deterministic sort order for returned rows.
    #[arg(long, value_enum, value_name = "SORT")]
    pub(super) sort: Option<QuerySortArg>,
    /// Maximum number of rows returned (`1..=1000`, default `100`).
    #[arg(long, value_name = "N")]
    pub(super) limit: Option<usize>,
    /// Omit message bodies on `messages` views so queries run unauthenticated and metadata-only.
    #[arg(long = "no-body")]
    pub(super) no_body: bool,
}

impl MessageFilterArgs {
    pub(super) fn into_query_cli_args(
        self,
        view: QueryView,
        from: Option<String>,
        state: Vec<DeliveryState>,
        auth: QueryAuthArgs,
    ) -> broker::query::QueryCliArgs {
        broker::query::QueryCliArgs {
            view,
            from,
            to: self.to,
            thread: self.thread,
            state,
            status: self.status.into_iter().map(RecipientStatus::from).collect(),
            sender_status: self
                .sender_status
                .into_iter()
                .map(RecipientStatus::from)
                .collect(),
            ack_state: self.ack_state.into_iter().map(AckState::from).collect(),
            ack_expired: self.ack_expired,
            min_age: self.min_age,
            max_age: self.max_age,
            created_after: self.created_after,
            created_before: self.created_before,
            sort: self.sort.map(QuerySort::from),
            limit: self.limit,
            no_body: self.no_body,
            session_id: auth.session_id,
            session_secret: auth.session_secret,
            json: auth.json,
            ..broker::query::QueryCliArgs::default()
        }
    }
}

/// Shared caller credential and JSON formatting flags flattened across `query` and `unread`.
#[derive(Debug, Args)]
pub struct QueryAuthArgs {
    /// Caller session ID for authenticated message-body reads and caller awareness (defaults to env or local cache).
    #[arg(long = "session-id", value_name = "SESSION_ID")]
    pub(super) session_id: Option<String>,
    /// Caller `session_secret` for authenticated message-body reads and caller awareness (defaults to env or local cache).
    #[arg(long = "session-secret", alias = "secret", value_name = "SECRET")]
    pub(super) session_secret: Option<String>,
    /// Output pretty-formatted JSON from the broker's `POST /query` endpoint.
    #[arg(long)]
    pub(super) json: bool,
}

#[derive(Debug, Args)]
pub struct QueryCommandArgs {
    #[command(flatten)]
    pub(super) broker: BrokerEndpointArgs,
    /// Query view to project (`sessions`, `messages`, `threads`, or `summary`; defaults to `sessions`).
    #[arg(value_enum, default_value_t = QueryViewArg::Sessions)]
    pub(super) view: QueryViewArg,
    /// Filter messages/threads by sender session ID or `*`/`?` glob.
    #[arg(long, value_name = "GLOB")]
    pub(super) from: Option<String>,
    /// Filter sessions by session ID or `*`/`?` glob.
    #[arg(long, value_name = "GLOB")]
    pub(super) session: Option<String>,
    /// Filter sessions by harness conversation ID or `*`/`?` glob.
    #[arg(long = "conversation-id", value_name = "GLOB")]
    pub(super) conversation_id: Option<String>,
    /// Filter sessions by vendor (repeatable or comma-delimited).
    #[arg(long, value_delimiter = ',', value_name = "VENDOR")]
    pub(super) vendor: Vec<String>,
    /// Filter sessions by workspace path or `*`/`?` glob.
    #[arg(long, value_name = "GLOB")]
    pub(super) workspace: Option<String>,
    /// Filter sessions by registration mode (`listen`, `on-demand`, `send-only`).
    #[arg(long, value_enum, value_delimiter = ',', value_name = "MODE")]
    pub(super) mode: Vec<RegisterModeArg>,
    /// Filter messages/threads by delivery state (`queued-for-peer`, `pending`, `delivered`, `revoked`).
    #[arg(long, value_enum, value_delimiter = ',', value_name = "STATE")]
    pub(super) state: Vec<DeliveryStateArg>,
    /// Filter sessions seen within the last duration (seconds or human duration, e.g. `60s`, `5m`).
    #[arg(long = "last-seen-within", value_name = "DURATION")]
    pub(super) last_seen_within: Option<String>,
    /// Exclude the caller's own session from session views.
    #[arg(long = "exclude-self")]
    pub(super) exclude_self: bool,
    /// Explicit session ID to exclude from session views (repeatable or comma-delimited).
    #[arg(
        long = "exclude-session",
        value_delimiter = ',',
        value_name = "SESSION_ID"
    )]
    pub(super) exclude_sessions: Vec<String>,
    /// Summary grouping dimension (valid only for `summary` view).
    #[arg(long = "group-by", value_enum, value_name = "GROUP_BY")]
    pub(super) group_by: Option<SummaryGroupByArg>,
    /// Include extended session columns (such as conversation ID and metadata) in table output.
    #[arg(short = 'v', long)]
    pub(super) verbose: bool,
    #[command(flatten)]
    pub(super) filter: MessageFilterArgs,
    #[command(flatten)]
    pub(super) auth: QueryAuthArgs,
}

#[derive(Debug, Args)]
pub struct UnreadCommandArgs {
    #[command(flatten)]
    pub(super) broker: BrokerEndpointArgs,
    /// Filter pending messages by sender session ID or `*`/`?` glob.
    #[arg(long, value_name = "GLOB")]
    pub(super) from: Option<String>,
    /// Include message bodies (requires caller session credentials; defaults to metadata-only).
    #[arg(long = "include-body", conflicts_with = "no_body")]
    pub(super) include_body: bool,
    #[command(flatten)]
    pub(super) filter: MessageFilterArgs,
    #[command(flatten)]
    pub(super) auth: QueryAuthArgs,
}

#[derive(Debug, Args)]
pub struct MessagesCommandArgs {
    #[command(flatten)]
    pub(super) broker: BrokerEndpointArgs,
    /// Filter history to messages exchanged with a specific peer session (either direction).
    #[arg(
        long,
        value_name = "SESSION_ID",
        conflicts_with_all = [
            "to",
            "state",
            "status",
            "sender_status",
            "ack_state",
            "ack_expired",
            "min_age",
            "max_age",
            "created_after",
            "created_before",
            "sort",
            "no_body",
        ]
    )]
    pub(super) peer: Option<String>,
    /// Return messages with ID strictly greater than `<ID>` for forward pagination.
    #[arg(
        long = "since-id",
        value_name = "ID",
        conflicts_with_all = [
            "to",
            "state",
            "status",
            "sender_status",
            "ack_state",
            "ack_expired",
            "min_age",
            "max_age",
            "created_after",
            "created_before",
            "sort",
            "no_body",
        ]
    )]
    pub(super) since_id: Option<i64>,
    /// Sender filter glob in query mode, or caller session ID in legacy history mode.
    #[arg(long, value_name = "SESSION_ID")]
    pub(super) from: Option<String>,
    /// Filter messages by delivery state (`queued-for-peer`, `pending`, `delivered`, `revoked`; routes via `POST /query`).
    #[arg(long, value_enum, value_delimiter = ',', value_name = "STATE")]
    pub(super) state: Vec<DeliveryStateArg>,
    #[command(flatten)]
    pub(super) filter: MessageFilterArgs,
    /// Caller session ID for authenticated reads (defaults to env or local conversation/surface cache).
    #[arg(long = "session-id", value_name = "SESSION_ID")]
    pub(super) session_id: Option<String>,
    /// Caller `session_secret` (defaults to env or local conversation/surface cache).
    #[arg(long, alias = "session-secret", value_name = "SECRET")]
    pub(super) secret: Option<String>,
    /// Output raw JSON from the broker's `/messages` or `POST /query` endpoint.
    #[arg(long)]
    pub(super) json: bool,
}

#[derive(Debug, Args)]
pub struct SendCommandArgs {
    #[command(flatten)]
    pub(super) broker: BrokerEndpointArgs,
    /// Target session ID (or message body when using `--to-filter` / `--filter-*`).
    pub(super) to_session: Option<String>,
    /// Message body text (omit when passing `--body` or `--stdin`).
    pub(super) body_positional: Option<String>,
    /// Explicit message body text (conflicts with `--stdin`).
    #[arg(long = "body", value_name = "TEXT", conflicts_with = "stdin")]
    pub(super) body_flag: Option<String>,
    /// Read message body from stdin.
    #[arg(long)]
    pub(super) stdin: bool,
    /// Raw JSON `SessionFilter` object for multi-recipient dispatch.
    #[arg(long = "to-filter", value_name = "JSON")]
    pub(super) to_filter_json: Option<String>,
    /// Session ID glob facet for filtered sends (`*` / `?`).
    #[arg(long = "filter-session-id", value_name = "GLOB")]
    pub(super) filter_session_id: Option<String>,
    /// Harness conversation ID glob facet for filtered sends (`*` / `?`).
    #[arg(long = "filter-conversation-id", value_name = "GLOB")]
    pub(super) filter_conversation_id: Option<String>,
    /// Vendor facet for filtered sends (repeatable or comma-delimited).
    #[arg(long = "filter-vendor", value_delimiter = ',', value_name = "VENDOR")]
    pub(super) filter_vendor: Vec<String>,
    /// Workspace glob facet for filtered sends (`*` / `?`).
    #[arg(long = "filter-workspace", value_name = "GLOB")]
    pub(super) filter_workspace: Option<String>,
    /// Registration mode facet for filtered sends (`listen`, `on-demand`, `send-only`).
    #[arg(
        long = "filter-mode",
        value_enum,
        value_delimiter = ',',
        value_name = "MODE"
    )]
    pub(super) filter_mode: Vec<RegisterModeArg>,
    /// Live status facet for filtered sends (`listening`, `idle`, `stale`).
    #[arg(
        long = "filter-status",
        value_enum,
        value_delimiter = ',',
        value_name = "STATUS"
    )]
    pub(super) filter_status: Vec<RecipientStatusArg>,
    /// Session ID to exclude from filtered sends (repeatable or comma-delimited).
    #[arg(
        long = "exclude-session",
        alias = "exclude-sessions",
        value_delimiter = ',',
        value_name = "SESSION_ID"
    )]
    pub(super) exclude_sessions: Vec<String>,
    /// Include the caller's own session in filtered sends (`exclude_self: false`).
    #[arg(long = "include-self")]
    pub(super) include_self: bool,
    /// Required upper bound on matched recipients for filtered sends.
    #[arg(long = "max-recipients", value_name = "N")]
    pub(super) max_recipients: Option<usize>,
    /// Optional lower bound on matched recipients for filtered sends (defaults to 1).
    #[arg(long = "min-recipients", value_name = "N")]
    pub(super) min_recipients: Option<usize>,
    /// Human-readable subject for the message thread.
    #[arg(long, value_name = "SUBJECT")]
    pub(super) thread: Option<String>,
    /// Optional idempotency key (`<= 128` UTF-8 bytes) for deduplicating single-recipient retries.
    #[arg(long = "idempotency-key", value_name = "KEY")]
    pub(super) idempotency_key: Option<String>,
    /// Require explicit recipient acknowledgment with an expiry lease.
    #[arg(long = "require-ack")]
    pub(super) require_ack: bool,
    /// Optional acknowledgment timeout in seconds (`>= 1`; requires `--require-ack`).
    #[arg(
        long = "ack-timeout-seconds",
        value_name = "SECONDS",
        requires = "require_ack"
    )]
    pub(super) ack_timeout_seconds: Option<u64>,
    /// Alert sender if message stays unread after `<SECONDS>` (`0` disables alerts; defaults to broker config).
    #[arg(long = "notify-if-unread-after-seconds", value_name = "SECONDS")]
    pub(super) notify_if_unread_after_seconds: Option<u64>,
    /// Wait up to `<SECONDS>` for a correlated reply on a single-recipient send.
    #[arg(long = "wait-reply", value_name = "SECONDS")]
    pub(super) wait_reply: Option<u64>,
    /// Caller session ID (defaults to env or local conversation/surface cache).
    #[arg(long, value_name = "SESSION_ID")]
    pub(super) from: Option<String>,
    /// Caller `session_secret` (defaults to env or local conversation/surface cache).
    #[arg(long, value_name = "SECRET")]
    pub(super) secret: Option<String>,
    /// Preview matched filtered recipients without enqueueing messages.
    #[arg(long)]
    pub(super) dry_run: bool,
    /// Output raw JSON from the broker's `/messages/send` endpoint.
    #[arg(long)]
    pub(super) json: bool,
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
    /// Inspect active peer conversations and requests waiting for acknowledgment or reply over `POST /query`.
    Activity {
        #[command(flatten)]
        broker: BrokerEndpointArgs,
        /// Lookback window in seconds for active conversations (default 3600).
        #[arg(long = "window-seconds", value_name = "SECONDS")]
        window_seconds: Option<u64>,
        /// Show only waiting requests and omit the active conversations table.
        #[arg(long = "waiting-only")]
        waiting_only: bool,
        /// Maximum number of rows returned per section (default 50, capped at 200; must be >= 1).
        #[arg(long, value_parser = parse_positive_usize, value_name = "N")]
        limit: Option<usize>,
        /// Output pretty-formatted `ActivitySnapshot` JSON projected from `POST /query`.
        #[arg(long)]
        json: bool,
    },
    /// Query sessions, messages, threads, or summary aggregations over `POST /query`.
    Query(Box<QueryCommandArgs>),
    /// List pending (unread) messages (`query messages --state pending`).
    Unread(Box<UnreadCommandArgs>),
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
    /// Retrieve conversation history or filter messages over loopback HTTP.
    Messages(Box<MessagesCommandArgs>),
    /// Cancel parked `wait_for_message` listeners on the local broker.
    CancelWaiter {
        #[command(flatten)]
        broker: BrokerEndpointArgs,
        /// Session ID whose parked `wait_for_message` listener should be cancelled.
        #[arg(required_unless_present = "all", conflicts_with = "all")]
        session_id: Option<String>,
        /// Cancel all parked `wait_for_message` listeners across all sessions (requires configured admin token).
        #[arg(long, conflicts_with = "session_id")]
        all: bool,
        /// Caller `session_secret` for scoped cancellation (defaults to env or local state cache).
        #[arg(long, value_name = "SECRET", conflicts_with = "all")]
        secret: Option<String>,
        /// Operator admin token for `--all` (defaults to `AGENTELEGRAPH_ADMIN_TOKEN` or configured `server.admin_token_*`).
        #[arg(long, value_name = "TOKEN", conflicts_with = "session_id")]
        admin_token: Option<String>,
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
        /// Clients to configure (auto-detects installed CLIs on PATH and desktop MCP clients when omitted).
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
        /// Path to an optional system YAML config file (defaults to $AGENTELEGRAPH_SYSTEM_CONFIG or /etc/agentelegraph/config.yaml).
        #[arg(long)]
        system_config: Option<PathBuf>,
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
    Grok,
    Opencode,
}

impl From<HarnessArg> for Harness {
    fn from(value: HarnessArg) -> Self {
        match value {
            HarnessArg::Agy => Self::Antigravity,
            HarnessArg::Claude => Self::ClaudeCode,
            HarnessArg::Codex => Self::Codex,
            HarnessArg::Grok => Self::Grok,
            HarnessArg::Opencode => Self::OpenCode,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SetupClientArg {
    #[value(name = "agents-window", alias = "grok-desktop")]
    AgentsWindow,
    Agy,
    Claude,
    #[value(name = "claude-desktop")]
    ClaudeDesktop,
    Codex,
    Grok,
    Opencode,
}

impl From<SetupClientArg> for SetupClient {
    fn from(value: SetupClientArg) -> Self {
        match value {
            SetupClientArg::AgentsWindow => Self::AgentsWindow,
            SetupClientArg::Agy => Self::Harness(Harness::Antigravity),
            SetupClientArg::Claude => Self::Harness(Harness::ClaudeCode),
            SetupClientArg::ClaudeDesktop => Self::ClaudeDesktop,
            SetupClientArg::Codex => Self::Harness(Harness::Codex),
            SetupClientArg::Grok => Self::Harness(Harness::Grok),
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
pub enum QueryViewArg {
    Sessions,
    Messages,
    Threads,
    Summary,
}

impl From<QueryViewArg> for QueryView {
    fn from(value: QueryViewArg) -> Self {
        match value {
            QueryViewArg::Sessions => Self::Sessions,
            QueryViewArg::Messages => Self::Messages,
            QueryViewArg::Threads => Self::Threads,
            QueryViewArg::Summary => Self::Summary,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DeliveryStateArg {
    #[value(name = "queued-for-peer", alias = "queued_for_peer")]
    QueuedForPeer,
    Pending,
    Delivered,
    Revoked,
}

impl From<DeliveryStateArg> for DeliveryState {
    fn from(value: DeliveryStateArg) -> Self {
        match value {
            DeliveryStateArg::QueuedForPeer => Self::QueuedForPeer,
            DeliveryStateArg::Pending => Self::Pending,
            DeliveryStateArg::Delivered => Self::Delivered,
            DeliveryStateArg::Revoked => Self::Revoked,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RecipientStatusArg {
    Listening,
    Idle,
    Stale,
}

impl From<RecipientStatusArg> for RecipientStatus {
    fn from(value: RecipientStatusArg) -> Self {
        match value {
            RecipientStatusArg::Listening => Self::Listening,
            RecipientStatusArg::Idle => Self::Idle,
            RecipientStatusArg::Stale => Self::Stale,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum AckStateArg {
    Unacked,
    Accepted,
    Started,
    Finished,
    Failed,
}

impl From<AckStateArg> for AckState {
    fn from(value: AckStateArg) -> Self {
        match value {
            AckStateArg::Unacked => Self::Unacked,
            AckStateArg::Accepted => Self::Accepted,
            AckStateArg::Started => Self::Started,
            AckStateArg::Finished => Self::Finished,
            AckStateArg::Failed => Self::Failed,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SummaryGroupByArg {
    #[value(name = "unread-by-sender", alias = "unread_by_sender")]
    UnreadBySender,
    #[value(name = "unread-by-recipient", alias = "unread_by_recipient")]
    UnreadByRecipient,
    #[value(name = "counts-by-state", alias = "counts_by_state")]
    CountsByState,
    #[value(name = "counts-by-vendor", alias = "counts_by_vendor")]
    CountsByVendor,
}

impl From<SummaryGroupByArg> for SummaryGroupBy {
    fn from(value: SummaryGroupByArg) -> Self {
        match value {
            SummaryGroupByArg::UnreadBySender => Self::UnreadBySender,
            SummaryGroupByArg::UnreadByRecipient => Self::UnreadByRecipient,
            SummaryGroupByArg::CountsByState => Self::CountsByState,
            SummaryGroupByArg::CountsByVendor => Self::CountsByVendor,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum QuerySortArg {
    #[value(name = "id-asc", alias = "id_asc")]
    IdAsc,
    #[value(name = "created-asc", alias = "created_asc")]
    CreatedAsc,
    #[value(name = "created-desc", alias = "created_desc")]
    CreatedDesc,
    #[value(name = "age-desc", alias = "age_desc")]
    AgeDesc,
    #[value(name = "session-id-asc", alias = "session_id_asc")]
    SessionIdAsc,
    #[value(name = "last-seen-desc", alias = "last_seen_desc")]
    LastSeenDesc,
}

impl From<QuerySortArg> for QuerySort {
    fn from(value: QuerySortArg) -> Self {
        match value {
            QuerySortArg::IdAsc => Self::IdAsc,
            QuerySortArg::CreatedAsc => Self::CreatedAsc,
            QuerySortArg::CreatedDesc => Self::CreatedDesc,
            QuerySortArg::AgeDesc => Self::AgeDesc,
            QuerySortArg::SessionIdAsc => Self::SessionIdAsc,
            QuerySortArg::LastSeenDesc => Self::LastSeenDesc,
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
