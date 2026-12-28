//! Durable message records, wire serialization, and send inputs.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::delivery::{
    AckState, AckStatus, DeliveryState, DeliveryStatus, is_ack_lease_expired,
    next_ack_deadline_on_ack, validate_ack_parts, validate_ack_timeout_seconds,
    validate_delivery_ack_invariants,
};
use super::ids::{
    EnvelopeId, IdempotencyKey, MessageBody, MessageId, NodeId, SessionId, TimestampMs,
};
use super::normalize_optional_text;

/// Default maximum number of messages returned by conversation history queries.
pub const DEFAULT_HISTORY_LIMIT: usize = 50;

/// Hard upper bound on messages returned by a single conversation history query.
pub const MAX_HISTORY_LIMIT: usize = 200;

/// Hard upper bound on recent messages attached to a `register` response.
pub const MAX_REGISTER_RECENT_MESSAGES: usize = 50;

/// Durable peer-to-peer message record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageRecord {
    pub id: MessageId,
    pub from_session: SessionId,
    pub to_session: SessionId,
    pub thread_id: Option<String>,
    pub idempotency_key: Option<IdempotencyKey>,
    pub body: String,
    pub metadata: BTreeMap<String, String>,
    pub status: DeliveryStatus,
    pub created_at: TimestampMs,
    pub ack_state: AckState,
    pub ack_updated_at_ms: Option<TimestampMs>,
    pub ack_note: Option<String>,
    pub require_ack: bool,
    pub ack_timeout_seconds: Option<u64>,
    pub ack_deadline_at_ms: Option<TimestampMs>,
    pub delivery_attempts: u32,
    pub ack_expired: bool,
    pub unread_alert_at: Option<TimestampMs>,
    pub unread_alert_sent_at: Option<TimestampMs>,
    pub ack_expiry_alert_sent_at: Option<TimestampMs>,
    pub unread_surfaced_at: Option<TimestampMs>,
    pub unread_resolved_notified_at: Option<TimestampMs>,
    pub origin_node: Option<NodeId>,
    pub origin_message_id: Option<MessageId>,
    pub envelope_id: Option<EnvelopeId>,
}

impl MessageRecord {
    /// Returns `true` when this stored record matches a retry's `(to_session, body, normalized
    /// thread_id, require_ack, ack_timeout_seconds)`.
    #[must_use]
    pub fn matches_idempotent_send(
        &self,
        to_session: &SessionId,
        body: &MessageBody,
        thread_id: Option<&str>,
        require_ack: bool,
        ack_timeout_seconds: Option<u64>,
    ) -> bool {
        self.to_session == *to_session
            && self.body == body.as_str()
            && self.thread_id.as_deref() == thread_id
            && self.require_ack == require_ack
            && self.ack_timeout_seconds == ack_timeout_seconds
    }

    /// Computes purely whether this delivered `require_ack` message is in a non-terminal
    /// acknowledgment state (`unacked`, `accepted`, or `started`) at or past its acknowledgment
    /// deadline at `now`.
    #[must_use]
    pub const fn is_ack_expired(&self, now: TimestampMs) -> bool {
        is_ack_lease_expired(
            self.status.state(),
            self.require_ack,
            self.ack_state,
            self.ack_deadline_at_ms,
            now,
        )
    }

    /// Returns a copy of this record with `ack_expired` projected purely against `now`.
    #[must_use]
    pub fn with_ack_expired(mut self, now: TimestampMs) -> Self {
        self.ack_expired = self.is_ack_expired(now);
        self
    }

    /// Transitions a `QueuedForPeer` outbound federated record to `Pending` once destination
    /// ingest is confirmed, leaving `ack_deadline_at_ms` unset.
    pub fn confirm_peer_ingest(self) -> Result<Self, DeliveryState> {
        let status = self.status.confirm_peer_ingest()?;
        Ok(Self {
            status,
            ack_deadline_at_ms: None,
            ack_expired: false,
            ..self
        })
    }

    /// Transitions this pending record to `Delivered { at }`, incrementing `delivery_attempts`
    /// and computing `ack_deadline_at_ms` when `require_ack` is enabled and `ack_state` is
    /// non-terminal.
    pub fn deliver(self, at: TimestampMs) -> Result<Self, DeliveryState> {
        let status = self.status.deliver(at)?;
        let ack_deadline_at_ms = next_ack_deadline_on_ack(
            DeliveryState::Delivered,
            self.require_ack,
            self.ack_timeout_seconds,
            self.ack_state,
            at,
        );
        let delivery_attempts = self.delivery_attempts.saturating_add(1);
        Ok(Self {
            status,
            ack_deadline_at_ms,
            delivery_attempts,
            ack_expired: false,
            ..self
        })
    }

    /// Transitions a delivered message whose acknowledgment lease expired back to `Pending`,
    /// clearing `delivered_at`, `ack_deadline_at_ms`, and any pre-start acknowledgment state
    /// (`ack_state` -> `Unacked`, `ack_updated_at_ms` -> `None`, `ack_note` -> `None`) while
    /// preserving `delivery_attempts`.
    pub fn requeue_expired(self) -> Result<Self, DeliveryState> {
        let status = self.status.requeue_expired()?;
        Ok(Self {
            status,
            ack_state: AckState::Unacked,
            ack_updated_at_ms: None,
            ack_note: None,
            ack_deadline_at_ms: None,
            ack_expired: false,
            ack_expiry_alert_sent_at: None,
            ..self
        })
    }
}

#[derive(Serialize)]
struct MessageRecordWireRef<'a> {
    id: MessageId,
    from_session: &'a SessionId,
    to_session: &'a SessionId,
    thread_id: &'a Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    idempotency_key: &'a Option<IdempotencyKey>,
    body: &'a str,
    metadata: &'a BTreeMap<String, String>,
    state: DeliveryState,
    created_at: TimestampMs,
    delivered_at: Option<TimestampMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revoked_at: Option<TimestampMs>,
    ack_state: AckState,
    #[serde(skip_serializing_if = "Option::is_none")]
    ack_updated_at_ms: Option<TimestampMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ack_note: &'a Option<String>,
    require_ack: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    ack_timeout_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ack_deadline_at_ms: Option<TimestampMs>,
    delivery_attempts: u32,
    ack_expired: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    unread_alert_at: Option<TimestampMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unread_alert_sent_at: Option<TimestampMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ack_expiry_alert_sent_at: Option<TimestampMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unread_surfaced_at: Option<TimestampMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unread_resolved_notified_at: Option<TimestampMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    origin_node: &'a Option<NodeId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    origin_message_id: Option<MessageId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    envelope_id: &'a Option<EnvelopeId>,
}

#[derive(Deserialize)]
struct MessageRecordWire {
    id: MessageId,
    from_session: SessionId,
    to_session: SessionId,
    thread_id: Option<String>,
    #[serde(default)]
    idempotency_key: Option<IdempotencyKey>,
    body: String,
    metadata: BTreeMap<String, String>,
    state: DeliveryState,
    created_at: TimestampMs,
    delivered_at: Option<TimestampMs>,
    #[serde(default)]
    revoked_at: Option<TimestampMs>,
    #[serde(default)]
    ack_state: AckState,
    #[serde(default)]
    ack_updated_at_ms: Option<TimestampMs>,
    #[serde(default)]
    ack_note: Option<String>,
    #[serde(default)]
    require_ack: bool,
    #[serde(default)]
    ack_timeout_seconds: Option<u64>,
    #[serde(default)]
    ack_deadline_at_ms: Option<TimestampMs>,
    #[serde(default)]
    delivery_attempts: u32,
    #[serde(default)]
    ack_expired: bool,
    #[serde(default)]
    unread_alert_at: Option<TimestampMs>,
    #[serde(default)]
    unread_alert_sent_at: Option<TimestampMs>,
    #[serde(default)]
    ack_expiry_alert_sent_at: Option<TimestampMs>,
    #[serde(default)]
    unread_surfaced_at: Option<TimestampMs>,
    #[serde(default)]
    unread_resolved_notified_at: Option<TimestampMs>,
    #[serde(default)]
    origin_node: Option<NodeId>,
    #[serde(default)]
    origin_message_id: Option<MessageId>,
    #[serde(default)]
    envelope_id: Option<EnvelopeId>,
}

impl Serialize for MessageRecord {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (state, delivered_at, revoked_at) = self.status.to_parts();
        MessageRecordWireRef {
            id: self.id,
            from_session: &self.from_session,
            to_session: &self.to_session,
            thread_id: &self.thread_id,
            idempotency_key: &self.idempotency_key,
            body: &self.body,
            metadata: &self.metadata,
            state,
            created_at: self.created_at,
            delivered_at,
            revoked_at,
            ack_state: self.ack_state,
            ack_updated_at_ms: self.ack_updated_at_ms,
            ack_note: &self.ack_note,
            require_ack: self.require_ack,
            ack_timeout_seconds: self.ack_timeout_seconds,
            ack_deadline_at_ms: self.ack_deadline_at_ms,
            delivery_attempts: self.delivery_attempts,
            ack_expired: self.ack_expired,
            unread_alert_at: self.unread_alert_at,
            unread_alert_sent_at: self.unread_alert_sent_at,
            ack_expiry_alert_sent_at: self.ack_expiry_alert_sent_at,
            unread_surfaced_at: self.unread_surfaced_at,
            unread_resolved_notified_at: self.unread_resolved_notified_at,
            origin_node: &self.origin_node,
            origin_message_id: self.origin_message_id,
            envelope_id: &self.envelope_id,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for MessageRecord {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = MessageRecordWire::deserialize(deserializer)?;
        let status = DeliveryStatus::from_parts(wire.state, wire.delivered_at, wire.revoked_at)
            .map_err(serde::de::Error::custom)?;
        let ack_note = validate_ack_parts(
            wire.ack_state,
            wire.ack_updated_at_ms,
            wire.ack_note.as_deref(),
        )
        .map_err(serde::de::Error::custom)?;
        validate_delivery_ack_invariants(status, wire.ack_state, wire.ack_deadline_at_ms)
            .map_err(serde::de::Error::custom)?;
        let ack_timeout_seconds = validate_ack_timeout_seconds(wire.ack_timeout_seconds)
            .map_err(serde::de::Error::custom)?;
        Ok(Self {
            id: wire.id,
            from_session: wire.from_session,
            to_session: wire.to_session,
            thread_id: wire.thread_id,
            idempotency_key: wire.idempotency_key,
            body: wire.body,
            metadata: wire.metadata,
            status,
            created_at: wire.created_at,
            ack_state: wire.ack_state,
            ack_updated_at_ms: wire.ack_updated_at_ms,
            ack_note,
            require_ack: wire.require_ack,
            ack_timeout_seconds,
            ack_deadline_at_ms: wire.ack_deadline_at_ms,
            delivery_attempts: wire.delivery_attempts,
            ack_expired: wire.ack_expired,
            unread_alert_at: wire.unread_alert_at,
            unread_alert_sent_at: wire.unread_alert_sent_at,
            ack_expiry_alert_sent_at: wire.ack_expiry_alert_sent_at,
            unread_surfaced_at: wire.unread_surfaced_at,
            unread_resolved_notified_at: wire.unread_resolved_notified_at,
            origin_node: wire.origin_node,
            origin_message_id: wire.origin_message_id,
            envelope_id: wire.envelope_id,
        })
    }
}

/// Input to `ack_message`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AckMessageInput {
    pub caller_session: SessionId,
    pub message_id: MessageId,
    pub status: AckStatus,
    pub note: Option<String>,
    pub now: TimestampMs,
}

/// Input to `send_message`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendMessageInput {
    pub from_session: SessionId,
    pub to_session: SessionId,
    pub thread_id: Option<String>,
    pub idempotency_key: Option<IdempotencyKey>,
    pub body: String,
    pub metadata: BTreeMap<String, String>,
    pub require_ack: bool,
    pub ack_timeout_seconds: Option<u64>,
    pub unread_alert_at: Option<TimestampMs>,
    pub now: TimestampMs,
}

/// Non-destructive conversation history query scoped strictly to `caller_session`.
///
/// Results are always ordered deterministically by `id ASC`:
/// - When `since_id` is `Some(cursor)`, returns up to `effective_limit()` earliest
///   matching messages with `id > cursor` for gapless forward pagination.
/// - When `since_id` is `None`, returns up to `effective_limit()` most recent matching
///   messages (still ordered `id ASC`) so harness takeovers recover the latest context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageHistoryQuery {
    pub caller_session: SessionId,
    pub peer: Option<SessionId>,
    pub thread_id: Option<String>,
    pub since_id: Option<MessageId>,
    pub limit: usize,
}

impl MessageHistoryQuery {
    /// Creates an unfiltered query for `caller_session` using [`DEFAULT_HISTORY_LIMIT`].
    #[must_use]
    pub const fn new(caller_session: SessionId) -> Self {
        Self {
            caller_session,
            peer: None,
            thread_id: None,
            since_id: None,
            limit: DEFAULT_HISTORY_LIMIT,
        }
    }

    /// Returns `limit` clamped to [`MAX_HISTORY_LIMIT`].
    #[must_use]
    pub fn effective_limit(&self) -> usize {
        self.limit.min(MAX_HISTORY_LIMIT)
    }

    /// Returns the trimmed optional `thread_id`, collapsing blank strings to `None`.
    #[must_use]
    pub fn normalized_thread_id(&self) -> Option<String> {
        normalize_optional_text(self.thread_id.as_deref())
    }

    /// Returns `true` when `msg` belongs to `caller_session` and matches optional `peer`
    /// (in either direction) and `normalized_thread` filters.
    #[must_use]
    pub fn matches_scope_and_filters(
        &self,
        msg: &MessageRecord,
        normalized_thread: Option<&str>,
    ) -> bool {
        let involves_caller_and_peer = match &self.peer {
            Some(peer) => {
                (msg.from_session == self.caller_session && msg.to_session == *peer)
                    || (msg.from_session == *peer && msg.to_session == self.caller_session)
            }
            None => {
                msg.from_session == self.caller_session || msg.to_session == self.caller_session
            }
        };
        if !involves_caller_and_peer {
            return false;
        }
        normalized_thread.is_none_or(|expected| msg.thread_id.as_deref() == Some(expected))
    }
}
