//! Durable message records, wire serialization, and send inputs.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::delivery::{DeliveryState, DeliveryStatus};
use super::ids::{IdempotencyKey, MessageBody, MessageId, SessionId, TimestampMs};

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
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for MessageRecord {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = MessageRecordWire::deserialize(deserializer)?;
        let status = DeliveryStatus::from_parts(wire.state, wire.delivered_at, wire.revoked_at)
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
        })
    }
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
