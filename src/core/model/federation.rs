//! Federation outbox and cross-node ingest domain models and validation helpers.

use std::collections::BTreeMap;
use std::fmt;

use schemars::JsonSchema;
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};

use super::DomainError;
use super::ids::{EnvelopeId, IdempotencyKey, MessageId, NodeId, SessionId, TimestampMs};

/// Maximum UTF-8 byte length permitted for a serialized `federation_outbox.payload_json` entry
/// (aligned with the 512 KiB HTTP request body limit).
pub const MAX_OUTBOX_PAYLOAD_BYTES: usize = 512 * 1024;

/// Monotonic positive federation outbox row identifier assigned by the store.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(try_from = "i64")]
pub struct OutboxId(i64);

impl TryFrom<i64> for OutboxId {
    type Error = DomainError;

    fn try_from(value: i64) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl OutboxId {
    /// Creates a validated positive outbox identifier (`>= 1`).
    ///
    /// # Errors
    ///
    /// Returns [`DomainError::InvalidOutboxId`] when `id <= 0`.
    pub fn new(id: i64) -> Result<Self, DomainError> {
        if id <= 0 {
            Err(DomainError::InvalidOutboxId { value: id })
        } else {
            Ok(Self(id))
        }
    }

    #[must_use]
    pub const fn as_i64(self) -> i64 {
        self.0
    }
}

impl fmt::Display for OutboxId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Kind of durable federation envelope stored in `federation_outbox`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum FederationEnvelopeKind {
    Message,
    DeliveryReceipt,
    Ack,
    Revoke,
}

impl FederationEnvelopeKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::DeliveryReceipt => "delivery_receipt",
            Self::Ack => "ack",
            Self::Revoke => "revoke",
        }
    }

    /// Parses a persisted or wire envelope kind label.
    ///
    /// # Errors
    ///
    /// Returns [`DomainError::InvalidFederationEnvelopeKind`] for unknown values.
    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        match raw {
            "message" => Ok(Self::Message),
            "delivery_receipt" => Ok(Self::DeliveryReceipt),
            "ack" => Ok(Self::Ack),
            "revoke" => Ok(Self::Revoke),
            other => Err(DomainError::InvalidFederationEnvelopeKind {
                value: other.to_owned(),
            }),
        }
    }
}

impl fmt::Display for FederationEnvelopeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Persisted delivery lifecycle state for a `federation_outbox` row.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum FederationOutboxState {
    Pending,
    Relayed,
    Delivered,
    Cancelled,
    DeadLetter,
}

impl FederationOutboxState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Relayed => "relayed",
            Self::Delivered => "delivered",
            Self::Cancelled => "cancelled",
            Self::DeadLetter => "dead_letter",
        }
    }

    /// Parses a persisted or wire outbox state label.
    ///
    /// # Errors
    ///
    /// Returns [`DomainError::InvalidFederationOutboxState`] for unknown values.
    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        match raw {
            "pending" => Ok(Self::Pending),
            "relayed" => Ok(Self::Relayed),
            "delivered" => Ok(Self::Delivered),
            "cancelled" => Ok(Self::Cancelled),
            "dead_letter" => Ok(Self::DeadLetter),
            other => Err(DomainError::InvalidFederationOutboxState {
                value: other.to_owned(),
            }),
        }
    }

    #[must_use]
    pub const fn is_pending(self) -> bool {
        matches!(self, Self::Pending)
    }

    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Delivered | Self::Cancelled | Self::DeadLetter)
    }

    /// Validates a state transition on a `federation_outbox` row.
    ///
    /// # Errors
    ///
    /// Returns [`DomainError::InvalidOutboxTransition`] when transitioning out of a terminal
    /// state or attempting an illegal step.
    pub fn validate_transition(
        self,
        outbox_id: OutboxId,
        target: Self,
    ) -> Result<Self, DomainError> {
        let allowed = matches!(
            (self, target),
            (
                Self::Pending,
                Self::Pending
                    | Self::Relayed
                    | Self::Delivered
                    | Self::Cancelled
                    | Self::DeadLetter
            ) | (Self::Relayed, Self::Delivered)
        );
        if allowed {
            Ok(target)
        } else {
            Err(DomainError::InvalidOutboxTransition {
                outbox_id,
                current: self,
                target,
            })
        }
    }
}

impl fmt::Display for FederationOutboxState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Validates a serialized JSON payload stored in `federation_outbox.payload_json`.
///
/// # Errors
///
/// Returns [`DomainError::InvalidOutboxPayload`] when `raw` is empty, exceeds
/// [`MAX_OUTBOX_PAYLOAD_BYTES`], or is not syntactically valid JSON.
pub fn validate_outbox_payload_json(raw: &str) -> Result<(), DomainError> {
    if raw.trim().is_empty() {
        return Err(DomainError::InvalidOutboxPayload {
            reason: "outbox payload_json must not be empty".to_owned(),
        });
    }
    if raw.len() > MAX_OUTBOX_PAYLOAD_BYTES {
        return Err(DomainError::InvalidOutboxPayload {
            reason: format!(
                "outbox payload_json is {} bytes, exceeding maximum of {MAX_OUTBOX_PAYLOAD_BYTES} bytes",
                raw.len()
            ),
        });
    }
    serde_json::from_str::<IgnoredAny>(raw).map_err(|err| DomainError::InvalidOutboxPayload {
        reason: format!("outbox payload_json is not valid JSON: {err}"),
    })?;
    Ok(())
}

/// Durable row in the `federation_outbox` store-and-forward queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederationOutboxEntry {
    pub id: OutboxId,
    pub envelope_kind: FederationEnvelopeKind,
    pub target_node: NodeId,
    pub next_hop_node: NodeId,
    pub origin_node: NodeId,
    pub origin_message_id: Option<MessageId>,
    pub envelope_id: EnvelopeId,
    pub local_message_id: Option<MessageId>,
    pub payload_json: String,
    pub state: FederationOutboxState,
    pub attempts: u32,
    pub next_attempt_at: TimestampMs,
    pub last_error: Option<String>,
    pub created_at: TimestampMs,
    pub updated_at: TimestampMs,
}

/// Input for atomically persisting an outbound federated message mirror (`queued_for_peer`) and
/// its paired `federation_outbox` row inside one transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnqueueFederatedSendInput {
    pub from_session: SessionId,
    pub to_session: SessionId,
    pub thread_id: Option<String>,
    pub idempotency_key: Option<IdempotencyKey>,
    pub body: String,
    pub metadata: BTreeMap<String, String>,
    pub require_ack: bool,
    pub ack_timeout_seconds: Option<u64>,
    pub unread_alert_at: Option<TimestampMs>,
    pub origin_node: NodeId,
    pub target_node: NodeId,
    pub next_hop_node: NodeId,
    pub envelope_id: EnvelopeId,
    pub payload_json: String,
    pub now: TimestampMs,
}

/// Input for idempotently ingesting an inbound federated message by `(origin_node, envelope_id)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngestFederatedMessageInput {
    pub origin_node: NodeId,
    pub origin_message_id: Option<MessageId>,
    pub envelope_id: EnvelopeId,
    pub from_session: SessionId,
    pub to_session: SessionId,
    pub thread_id: Option<String>,
    pub body: String,
    pub metadata: BTreeMap<String, String>,
    pub require_ack: bool,
    pub ack_timeout_seconds: Option<u64>,
    pub now: TimestampMs,
}

/// Input for deduplicated relay-custody insertion into `federation_outbox` without touching local
/// `messages`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnqueueRelayEnvelopeInput {
    pub envelope_kind: FederationEnvelopeKind,
    pub target_node: NodeId,
    pub next_hop_node: NodeId,
    pub origin_node: NodeId,
    pub origin_message_id: Option<MessageId>,
    pub envelope_id: EnvelopeId,
    pub payload_json: String,
    pub now: TimestampMs,
}

/// Input for claiming bounded due rows (`state = pending`, `next_attempt_at <= now`) from
/// `federation_outbox`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimOutboxEntriesInput {
    pub next_hop_node: Option<NodeId>,
    pub now: TimestampMs,
    pub claim_lease_ms: u64,
    pub limit: usize,
}

/// Input for recording confirmed destination ingest (`destination_confirmed = true`) or relay
/// custody (`destination_confirmed = false`) for an outbox entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkOutboxDeliveredInput {
    pub outbox_id: OutboxId,
    pub destination_confirmed: bool,
    pub now: TimestampMs,
}

/// Input for scheduling an outbox retry after a transient failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkOutboxRetryInput {
    pub outbox_id: OutboxId,
    pub next_attempt_at: TimestampMs,
    pub last_error: String,
    pub next_hop_node: Option<NodeId>,
    pub now: TimestampMs,
}

/// Input for permanently dead-lettering an outbox entry after a non-retryable rejection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkOutboxFailedInput {
    pub outbox_id: OutboxId,
    pub last_error: String,
    pub now: TimestampMs,
}

/// Input for non-destructively pulling bounded pending relay envelopes addressed to `target_node`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRelayEnvelopesInput {
    pub target_node: NodeId,
    pub after_id: Option<OutboxId>,
    pub limit: usize,
}

/// Input for explicitly acknowledging pulled relay envelopes addressed to `target_node`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AckRelayEnvelopesInput {
    pub target_node: NodeId,
    pub outbox_ids: Vec<OutboxId>,
    pub now: TimestampMs,
}
