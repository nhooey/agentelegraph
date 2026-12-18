//! Durable message records, wire serialization, and send inputs.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::delivery::{AckState, AckStatus, DeliveryState, DeliveryStatus, validate_ack_parts};
use super::ids::{IdempotencyKey, MessageBody, MessageId, SessionId, TimestampMs};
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
}

impl MessageRecord {
    /// Returns `true` when this stored record matches a retry's `(to_session, body, normalized thread_id)`.
    #[must_use]
    pub fn matches_idempotent_send(
        &self,
        to_session: &SessionId,
        body: &MessageBody,
        thread_id: Option<&str>,
    ) -> bool {
        self.to_session == *to_session
            && self.body == body.as_str()
            && self.thread_id.as_deref() == thread_id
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
