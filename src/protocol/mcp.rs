//! MCP tool parameter/response schemas and `Tool` definitions.

use std::collections::BTreeMap;

use rmcp::model::{JsonObject, Tool};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::core::{
    DisplayFormat, MessageRecord, PeerSummary, RecipientStatus, RegisterMode, SessionFilter,
    SessionId, SessionRecord, TimestampMs,
};

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct RegisterParams {
    /// Optional caller-supplied session identifier. Auto-generated when omitted. When PreToolUse session-name parity hooks are active, must match the host CLI's native session title.
    pub session_id: Option<String>,
    /// Client vendor label (e.g. "antigravity", "claude-code", "codex", "opencode").
    pub vendor: String,
    /// Workspace path or repository label for peer discovery.
    pub workspace: String,
    /// Optional human-readable description of what this session is working on.
    pub description: Option<String>,
    /// Whether this client accepts `notifications/claude/channel` push notifications (defaults to true when vendor is "claude-code", false otherwise).
    #[serde(default)]
    pub supports_claude_channel: Option<bool>,
    /// Optional capability secret from a prior `register` call to re-bind an existing session across reconnects.
    #[serde(default)]
    pub session_secret: Option<String>,
    /// Registration mode controlling how this session handles inbound messages ("listen", "on-demand", or "send-only"; defaults to "listen").
    #[serde(default)]
    pub mode: Option<RegisterMode>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RegisterResponse {
    pub session: SessionRecord,
    pub session_secret: String,
    pub created: bool,
    pub mode: RegisterMode,
    pub rendered: String,
    pub echo_inbound_rendered: bool,
    pub unread_count: usize,
    pub active_peers: Vec<PeerSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct ListSessionsParams {
    /// Optional override for the session liveness window in seconds.
    pub ttl_seconds: Option<u64>,
    /// Optional faceted filter to narrow returned sessions by session_id glob, vendor, workspace glob, mode, live status, or exclusions.
    #[serde(default)]
    pub filter: Option<SessionFilter>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ListSessionsResponse {
    pub sessions: Vec<PeerSummary>,
    pub rendered: String,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct SendMessageParams {
    /// Registered session identifier of the sender (optional when this MCP connection is already registered; must match the bound session when provided).
    #[serde(default)]
    pub from_session: Option<String>,
    /// Registered session identifier of a single target peer (mutually exclusive with `to_filter`).
    #[serde(default)]
    pub to_session: Option<String>,
    /// Faceted filter selecting one or more target peers (mutually exclusive with `to_session`; requires `max_recipients`).
    #[serde(default)]
    pub to_filter: Option<SessionFilter>,
    /// Maximum number of recipients allowed when using `to_filter` (required with `to_filter`; fails atomically with zero messages enqueued if matched count exceeds this limit).
    #[serde(default)]
    pub max_recipients: Option<usize>,
    /// Minimum number of recipients required when using `to_filter` (defaults to 1 when `to_filter` is set; pass 0 to allow zero matches without error).
    #[serde(default)]
    pub min_recipients: Option<usize>,
    /// When true with `to_filter`, evaluates the filter and count guards and returns matched recipients without enqueueing any messages.
    #[serde(default)]
    pub dry_run: bool,
    /// Message text payload.
    pub body: String,
    /// Optional short, human-readable email-style subject (for example "Round-trip check" or "Release switch") rather than snake_case or kebab-case.
    pub thread_id: Option<String>,
    /// Optional string key-value metadata attached to the message.
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    /// Optional capability secret when sending from an unbound secondary connection.
    #[serde(default)]
    pub session_secret: Option<String>,
}

/// Per-recipient delivery outcome included in multi-recipient `send_message` responses.
#[derive(Debug, Clone, Serialize)]
pub struct RecipientDelivery {
    pub message: MessageRecord,
    pub pushed_via_claude_channel: bool,
    pub recipient_status: RecipientStatus,
    pub recipient_last_seen_at: TimestampMs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_warning: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SendMessageResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<MessageRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pushed_via_claude_channel: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_status: Option<RecipientStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_last_seen_at: Option<TimestampMs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_warning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliveries: Option<Vec<RecipientDelivery>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_sessions: Option<Vec<SessionId>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipients_count: Option<usize>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dry_run: bool,
    pub rendered: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct RevokeMessageParams {
    /// Positive message identifier returned by `send_message`.
    pub message_id: i64,
    /// Registered session identifier of the original sender (optional when this MCP connection is already registered; must match the bound session when provided).
    #[serde(default)]
    pub from_session: Option<String>,
    /// Optional capability secret when revoking from an unbound secondary connection.
    #[serde(default)]
    pub session_secret: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RevokeMessageResponse {
    pub message: MessageRecord,
    pub rendered: String,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct WaitForMessageParams {
    /// Calling session identifier whose inbox is awaited (optional when this MCP connection is already registered; must match the bound session when provided).
    #[serde(default)]
    pub session_id: Option<String>,
    /// Optional wait timeout in seconds. Pass 0 for an immediate non-blocking drain, > 0 for a bounded wait, or omit / pass -1 to wait indefinitely.
    pub timeout_seconds: Option<i64>,
    /// Optional capability secret when waiting from an unbound secondary or reconnected connection.
    #[serde(default)]
    pub session_secret: Option<String>,
    /// Optional client vendor label to auto-register an unbound connection before waiting (requires `session_id` and `workspace`).
    #[serde(default)]
    pub vendor: Option<String>,
    /// Optional workspace path or repository label when auto-registering an unbound connection before waiting.
    #[serde(default)]
    pub workspace: Option<String>,
    /// Optional human-readable description when auto-registering an unbound connection before waiting.
    #[serde(default)]
    pub description: Option<String>,
    /// Optional registration mode when auto-registering an unbound connection (defaults to "listen").
    #[serde(default)]
    pub mode: Option<RegisterMode>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WaitForMessageResponse {
    pub messages: Vec<MessageRecord>,
    pub timed_out: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cancelled: bool,
    pub echo_rendered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendered: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendered_plain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_secret: Option<String>,
}

/// Builds the five MCP `Tool` definitions with generated JSON Schemas and dynamic `[display]` `toolSummary` hints.
pub fn tool_definitions(display: &DisplayFormat) -> Vec<Tool> {
    vec![
        Tool::new(
            "register",
            format!(
                "Register or refresh the calling agent session with vendor, workspace, and optional description. When PreToolUse parity hooks are active, session_id must match the native session title; supports_claude_channel defaults to true when vendor is \"claude-code\". When your client accepts toolSummary, pass \"{} agentelegraph: Registering session\".",
                display.register_prefix
            ),
            schema_object::<RegisterParams>(),
        ),
        Tool::new(
            "list_sessions",
            format!(
                "List active and recently seen peer sessions with liveness timestamps and unread message counts, optionally narrowed with a faceted/glob `filter`. When your client accepts toolSummary, pass \"{} agentelegraph: Listing active sessions\".",
                display.sessions_prefix
            ),
            schema_object::<ListSessionsParams>(),
        ),
        Tool::new(
            "send_message",
            format!(
                "Enqueue a durable message to a single peer (`to_session`) or to sessions matching a faceted/glob `to_filter` (which requires `max_recipients` and supports `min_recipients` and `dry_run`), immediately notifying any blocked listener or Claude channel subscriber. Call directly when `to_session` is already known; only call `list_sessions` to discover unknown peers or recover from an unknown target. When your client accepts toolSummary, pass \"{} agentelegraph: Sending message\".",
                display.outbound_prefix
            ),
            schema_object::<SendMessageParams>(),
        ),
        Tool::new(
            "revoke_message",
            "Revoke a previously sent pending message by message_id so it is never delivered to the recipient while preserving the audit record. Only the original sender may revoke a message, and already-delivered messages cannot be revoked. When your client accepts toolSummary, pass \"↩️ ❯ agentelegraph: Revoking message\".",
            schema_object::<RevokeMessageParams>(),
        ),
        Tool::new(
            "wait_for_message",
            format!(
                "Return unread messages for the calling session and mark them delivered; pass timeout_seconds: 0 for an immediate non-blocking drain, > 0 for a bounded wait, or omit / pass -1 to block until messages arrive. Unbound connections may also supply session_id, vendor, and workspace to auto-register and wait in a single call. When your client accepts toolSummary, pass \"{} agentelegraph: Listening for inbound messages\" when parking a listener or \"{} agentelegraph: Checking inbox\" for a non-blocking drain.",
                display.register_prefix, display.inbound_prefix
            ),
            schema_object::<WaitForMessageParams>(),
        ),
    ]
}

fn schema_object<T: JsonSchema>() -> JsonObject {
    let schema = schemars::schema_for!(T);
    match serde_json::to_value(schema) {
        Ok(serde_json::Value::Object(map)) => map,
        _ => JsonObject::new(),
    }
}
