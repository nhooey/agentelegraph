//! MCP tool parameter/response schemas and `Tool` definitions.

mod catalog;
mod query_params;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::core::{
    AckStatus, DeliveryState, DeliveryStatus, IdempotencyKey, MessageId, MessageRecord,
    PeerSummary, RecipientStatus, RegisterMode, SessionFilter, SessionId, SessionRecord,
    TimestampMs,
};

pub use self::catalog::tool_definitions;
pub use self::query_params::{QueryParams, QueryParamsError};

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RegisterParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub vendor: String,
    pub workspace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_null_as_default",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub metadata: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_claude_channel: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_secret: Option<String>,
    /// listen|on-demand|send-only
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub mode: Option<RegisterMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_recent_messages: Option<usize>,
}

impl fmt::Debug for RegisterParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegisterParams")
            .field("session_id", &self.session_id)
            .field("vendor", &self.vendor)
            .field("workspace", &self.workspace)
            .field("description", &self.description)
            .field("conversation_id", &self.conversation_id)
            .field("metadata", &self.metadata)
            .field("supports_claude_channel", &self.supports_claude_channel)
            .field(
                "session_secret",
                &self.session_secret.as_ref().map(|_| "<redacted>"),
            )
            .field("mode", &self.mode)
            .field("include_recent_messages", &self.include_recent_messages)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterResponse {
    pub session: SessionRecord,
    pub session_secret: String,
    pub created: bool,
    pub mode: RegisterMode,
    pub echo_rendered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendered: Option<String>,
    pub echo_inbound_rendered: bool,
    pub unread_count: usize,
    pub active_peers: Vec<PeerSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recent_messages: Option<Vec<MessageRecord>>,
}

impl fmt::Debug for RegisterResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegisterResponse")
            .field("session", &self.session)
            .field("session_secret", &"<redacted>")
            .field("created", &self.created)
            .field("mode", &self.mode)
            .field("echo_rendered", &self.echo_rendered)
            .field("rendered", &self.rendered)
            .field("echo_inbound_rendered", &self.echo_inbound_rendered)
            .field("unread_count", &self.unread_count)
            .field("active_peers", &self.active_peers)
            .field("duration_ms", &self.duration_ms)
            .field("recent_messages", &self.recent_messages)
            .finish()
    }
}

#[derive(Deserialize, JsonSchema)]
#[allow(dead_code)]
struct CompactSessionSelectorSchema {
    session_id: Option<String>,
    conversation_id: Option<String>,
    #[serde(default)]
    vendor: Vec<String>,
    workspace: Option<String>,
    #[serde(default)]
    mode: Vec<String>,
    #[serde(default)]
    status: Vec<String>,
    exclude_self: Option<bool>,
    #[serde(default)]
    exclude_sessions: Vec<String>,
    ttl_seconds: Option<u64>,
}

pub(super) fn deserialize_null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SendMessageParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<CompactSessionSelectorSchema>")]
    pub to_filter: Option<SessionFilter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_recipients: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_recipients: Option<usize>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dry_run: bool,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_reply_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_ack: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ack_timeout_seconds: Option<u64>,
    /// Unread alert secs (0=off)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_if_unread_after_seconds: Option<u64>,
}

impl fmt::Debug for SendMessageParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SendMessageParams")
            .field("from_session", &self.from_session)
            .field("to_session", &self.to_session)
            .field("to_filter", &self.to_filter)
            .field("max_recipients", &self.max_recipients)
            .field("min_recipients", &self.min_recipients)
            .field("dry_run", &self.dry_run)
            .field("body", &self.body)
            .field("thread_id", &self.thread_id)
            .field("idempotency_key", &self.idempotency_key)
            .field("metadata", &self.metadata)
            .field(
                "session_secret",
                &self.session_secret.as_ref().map(|_| "<redacted>"),
            )
            .field("wait_reply_seconds", &self.wait_reply_seconds)
            .field("require_ack", &self.require_ack)
            .field("ack_timeout_seconds", &self.ack_timeout_seconds)
            .field(
                "notify_if_unread_after_seconds",
                &self.notify_if_unread_after_seconds,
            )
            .finish()
    }
}

const fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

/// Lean delivery metadata for an outbound message in [`SendMessageResponse`].
///
/// Omits `body` because the caller just supplied it in the `send` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentMessageSummary {
    pub id: MessageId,
    pub from_session: SessionId,
    pub to_session: SessionId,
    pub thread_id: Option<String>,
    pub idempotency_key: Option<IdempotencyKey>,
    pub metadata: BTreeMap<String, String>,
    pub status: DeliveryStatus,
    pub created_at: TimestampMs,
    pub require_ack: bool,
    pub ack_timeout_seconds: Option<u64>,
    pub unread_alert_at: Option<TimestampMs>,
}

impl From<MessageRecord> for SentMessageSummary {
    fn from(msg: MessageRecord) -> Self {
        Self {
            id: msg.id,
            from_session: msg.from_session,
            to_session: msg.to_session,
            thread_id: msg.thread_id,
            idempotency_key: msg.idempotency_key,
            metadata: msg.metadata,
            status: msg.status,
            created_at: msg.created_at,
            require_ack: msg.require_ack,
            ack_timeout_seconds: msg.ack_timeout_seconds,
            unread_alert_at: msg.unread_alert_at,
        }
    }
}

#[derive(Serialize)]
struct SentMessageSummaryWireRef<'a> {
    id: MessageId,
    from_session: &'a SessionId,
    to_session: &'a SessionId,
    #[serde(skip_serializing_if = "Option::is_none")]
    thread_id: &'a Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    idempotency_key: &'a Option<IdempotencyKey>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    metadata: &'a BTreeMap<String, String>,
    state: DeliveryState,
    created_at: TimestampMs,
    #[serde(skip_serializing_if = "Option::is_none")]
    delivered_at: Option<TimestampMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revoked_at: Option<TimestampMs>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    require_ack: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    ack_timeout_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unread_alert_at: Option<TimestampMs>,
}

impl Serialize for SentMessageSummary {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (state, delivered_at, revoked_at) = self.status.to_parts();
        SentMessageSummaryWireRef {
            id: self.id,
            from_session: &self.from_session,
            to_session: &self.to_session,
            thread_id: &self.thread_id,
            idempotency_key: &self.idempotency_key,
            metadata: &self.metadata,
            state,
            created_at: self.created_at,
            delivered_at,
            revoked_at,
            require_ack: self.require_ack,
            ack_timeout_seconds: self.ack_timeout_seconds,
            unread_alert_at: self.unread_alert_at,
        }
        .serialize(serializer)
    }
}

#[derive(Deserialize)]
struct SentMessageSummaryWire {
    id: MessageId,
    from_session: SessionId,
    to_session: SessionId,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    idempotency_key: Option<IdempotencyKey>,
    #[serde(default)]
    metadata: BTreeMap<String, String>,
    state: DeliveryState,
    created_at: TimestampMs,
    #[serde(default)]
    delivered_at: Option<TimestampMs>,
    #[serde(default)]
    revoked_at: Option<TimestampMs>,
    #[serde(default)]
    require_ack: bool,
    #[serde(default)]
    ack_timeout_seconds: Option<u64>,
    #[serde(default)]
    unread_alert_at: Option<TimestampMs>,
}

impl<'de> Deserialize<'de> for SentMessageSummary {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = SentMessageSummaryWire::deserialize(deserializer)?;
        let status = DeliveryStatus::from_parts(wire.state, wire.delivered_at, wire.revoked_at)
            .map_err(serde::de::Error::custom)?;
        Ok(Self {
            id: wire.id,
            from_session: wire.from_session,
            to_session: wire.to_session,
            thread_id: wire.thread_id,
            idempotency_key: wire.idempotency_key,
            metadata: wire.metadata,
            status,
            created_at: wire.created_at,
            require_ack: wire.require_ack,
            ack_timeout_seconds: wire.ack_timeout_seconds,
            unread_alert_at: wire.unread_alert_at,
        })
    }
}

/// Per-recipient delivery outcome included in multi-recipient `send_message` responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipientDelivery {
    pub message: SentMessageSummary,
    pub pushed_via_claude_channel: bool,
    pub recipient_status: RecipientStatus,
    pub recipient_last_seen_at: TimestampMs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_warning: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendMessageResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<SentMessageSummary>,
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deduplicated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<WaitMessageItem>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reply_timed_out: bool,
    pub echo_rendered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendered: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RevokeMessageParams {
    pub message_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_secret: Option<String>,
}

impl fmt::Debug for RevokeMessageParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RevokeMessageParams")
            .field("message_id", &self.message_id)
            .field("from_session", &self.from_session)
            .field(
                "session_secret",
                &self.session_secret.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokeMessageResponse {
    pub message: MessageRecord,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub remote_revoke_queued: bool,
    pub echo_rendered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendered: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AckMessageParams {
    pub message_id: i64,
    /// accepted|started|finished|failed
    #[schemars(with = "String")]
    pub status: AckStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_secret: Option<String>,
}

impl fmt::Debug for AckMessageParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AckMessageParams")
            .field("message_id", &self.message_id)
            .field("status", &self.status)
            .field("note", &self.note)
            .field("session_id", &self.session_id)
            .field(
                "session_secret",
                &self.session_secret.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AckMessageResponse {
    pub message: MessageRecord,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WaitForMessageParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub mode: Option<RegisterMode>,
}

impl fmt::Debug for WaitForMessageParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WaitForMessageParams")
            .field("session_id", &self.session_id)
            .field("timeout_seconds", &self.timeout_seconds)
            .field(
                "session_secret",
                &self.session_secret.as_ref().map(|_| "<redacted>"),
            )
            .field("vendor", &self.vendor)
            .field("workspace", &self.workspace)
            .field("description", &self.description)
            .field("mode", &self.mode)
            .finish()
    }
}

/// Wire representation of an inbound message in [`WaitForMessageResponse`].
///
/// Carries compact delivery metadata and includes `body` only when the response
/// does not already carry a rendered Markdown card (`rendered: None`), ensuring
/// each inbound message body is serialized at most once per response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitMessageItem {
    pub id: MessageId,
    pub from_session: SessionId,
    pub to_session: SessionId,
    pub thread_id: Option<String>,
    pub body: Option<String>,
    pub metadata: BTreeMap<String, String>,
    pub status: DeliveryStatus,
    pub created_at: TimestampMs,
    pub require_ack: bool,
    pub ack_deadline_at_ms: Option<TimestampMs>,
    pub delivery_attempts: u32,
}

impl WaitMessageItem {
    /// Builds a wire item with `body` populated (used when `rendered` is omitted).
    pub fn with_body(msg: MessageRecord) -> Self {
        Self {
            id: msg.id,
            from_session: msg.from_session,
            to_session: msg.to_session,
            thread_id: msg.thread_id,
            body: Some(msg.body),
            metadata: msg.metadata,
            status: msg.status,
            created_at: msg.created_at,
            require_ack: msg.require_ack,
            ack_deadline_at_ms: msg.ack_deadline_at_ms,
            delivery_attempts: msg.delivery_attempts,
        }
    }

    /// Builds a metadata-only wire item omitting `body` (used when `rendered` carries the body).
    pub fn metadata_only(msg: MessageRecord) -> Self {
        Self {
            id: msg.id,
            from_session: msg.from_session,
            to_session: msg.to_session,
            thread_id: msg.thread_id,
            body: None,
            metadata: msg.metadata,
            status: msg.status,
            created_at: msg.created_at,
            require_ack: msg.require_ack,
            ack_deadline_at_ms: msg.ack_deadline_at_ms,
            delivery_attempts: msg.delivery_attempts,
        }
    }
}

#[derive(Serialize)]
struct WaitMessageItemWireRef<'a> {
    id: MessageId,
    from_session: &'a SessionId,
    to_session: &'a SessionId,
    #[serde(skip_serializing_if = "Option::is_none")]
    thread_id: &'a Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    body: &'a Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    metadata: &'a BTreeMap<String, String>,
    state: DeliveryState,
    created_at: TimestampMs,
    #[serde(skip_serializing_if = "Option::is_none")]
    delivered_at: Option<TimestampMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revoked_at: Option<TimestampMs>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    require_ack: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    ack_deadline_at_ms: Option<TimestampMs>,
    #[serde(skip_serializing_if = "is_zero_u32")]
    delivery_attempts: u32,
}

impl Serialize for WaitMessageItem {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (state, delivered_at, revoked_at) = self.status.to_parts();
        WaitMessageItemWireRef {
            id: self.id,
            from_session: &self.from_session,
            to_session: &self.to_session,
            thread_id: &self.thread_id,
            body: &self.body,
            metadata: &self.metadata,
            state,
            created_at: self.created_at,
            delivered_at,
            revoked_at,
            require_ack: self.require_ack,
            ack_deadline_at_ms: self.ack_deadline_at_ms,
            delivery_attempts: self.delivery_attempts,
        }
        .serialize(serializer)
    }
}

#[derive(Deserialize)]
struct WaitMessageItemWire {
    id: MessageId,
    from_session: SessionId,
    to_session: SessionId,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    metadata: BTreeMap<String, String>,
    state: DeliveryState,
    created_at: TimestampMs,
    #[serde(default)]
    delivered_at: Option<TimestampMs>,
    #[serde(default)]
    revoked_at: Option<TimestampMs>,
    #[serde(default)]
    require_ack: bool,
    #[serde(default)]
    ack_deadline_at_ms: Option<TimestampMs>,
    #[serde(default)]
    delivery_attempts: u32,
}

impl<'de> Deserialize<'de> for WaitMessageItem {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = WaitMessageItemWire::deserialize(deserializer)?;
        let status = DeliveryStatus::from_parts(wire.state, wire.delivered_at, wire.revoked_at)
            .map_err(serde::de::Error::custom)?;
        Ok(Self {
            id: wire.id,
            from_session: wire.from_session,
            to_session: wire.to_session,
            thread_id: wire.thread_id,
            body: wire.body,
            metadata: wire.metadata,
            status,
            created_at: wire.created_at,
            require_ack: wire.require_ack,
            ack_deadline_at_ms: wire.ack_deadline_at_ms,
            delivery_attempts: wire.delivery_attempts,
        })
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitForMessageResponse {
    pub messages: Vec<WaitMessageItem>,
    pub timed_out: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cancelled: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub broker_restarting: bool,
    pub echo_rendered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendered: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_secret: Option<String>,
}

impl fmt::Debug for WaitForMessageResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WaitForMessageResponse")
            .field("messages", &self.messages)
            .field("timed_out", &self.timed_out)
            .field("cancelled", &self.cancelled)
            .field("broker_restarting", &self.broker_restarting)
            .field("echo_rendered", &self.echo_rendered)
            .field("rendered", &self.rendered)
            .field(
                "session_secret",
                &self.session_secret.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}
