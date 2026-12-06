use std::collections::BTreeMap;

use rmcp::model::{JsonObject, Tool};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::core::{MessageRecord, PeerSummary, SessionRecord};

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
}

#[derive(Debug, Clone, Serialize)]
pub struct RegisterResponse {
    pub session: SessionRecord,
    pub session_secret: String,
    pub created: bool,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct ListSessionsParams {
    /// Optional override for the session liveness window in seconds.
    pub ttl_seconds: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ListSessionsResponse {
    pub sessions: Vec<PeerSummary>,
    pub rendered: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct SendMessageParams {
    /// Registered session identifier of the sender (optional when this MCP connection is already registered; must match the bound session when provided).
    #[serde(default)]
    pub from_session: Option<String>,
    /// Registered session identifier of the target peer.
    pub to_session: String,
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

#[derive(Debug, Clone, Serialize)]
pub struct SendMessageResponse {
    pub message: MessageRecord,
    pub pushed_via_claude_channel: bool,
    pub rendered: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct WaitForMessageParams {
    /// Calling session identifier whose inbox is awaited (optional when this MCP connection is already registered; must match the bound session when provided).
    #[serde(default)]
    pub session_id: Option<String>,
    /// Optional wait timeout in seconds. Pass 0 for an immediate non-blocking drain, > 0 for a bounded wait, or omit / pass -1 to wait indefinitely.
    pub timeout_seconds: Option<i64>,
    /// Optional capability secret when waiting from an unbound secondary or reconnected connection.
    #[serde(default)]
    pub session_secret: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WaitForMessageResponse {
    pub messages: Vec<MessageRecord>,
    pub timed_out: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cancelled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendered: Option<String>,
}

impl WaitForMessageResponse {
    pub fn cancelled() -> Self {
        Self {
            messages: Vec::new(),
            timed_out: false,
            cancelled: true,
            rendered: None,
        }
    }
}

/// Builds the four MCP `Tool` definitions with generated JSON Schemas.
pub fn tool_definitions() -> Vec<Tool> {
    vec![
        Tool::new(
            "register",
            "Register or refresh the calling agent session with vendor, workspace, and optional description. When PreToolUse parity hooks are active, session_id must match the native session title; supports_claude_channel defaults to true when vendor is \"claude-code\".",
            schema_object::<RegisterParams>(),
        ),
        Tool::new(
            "list_sessions",
            "List active and recently seen peer sessions with liveness timestamps and unread message counts.",
            schema_object::<ListSessionsParams>(),
        ),
        Tool::new(
            "send_message",
            "Enqueue a durable message to a target peer session and immediately notify any blocked listener or Claude channel subscriber. Call directly when to_session is already known; only call list_sessions to discover unknown peers or recover from an unknown target.",
            schema_object::<SendMessageParams>(),
        ),
        Tool::new(
            "wait_for_message",
            "Return unread messages for the calling session and mark them delivered; pass timeout_seconds: 0 for an immediate non-blocking drain, > 0 for a bounded wait, or omit / pass -1 to block until messages arrive.",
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
