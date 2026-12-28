//! Federation outbox and cross-node ingest domain models and validation helpers.

use std::collections::BTreeMap;
use std::fmt;

use schemars::JsonSchema;
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};

use super::DomainError;
use super::delivery::AckStatus;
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
            ) | (Self::Relayed, Self::Delivered | Self::Cancelled)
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
    /// Optional relay hop node that accepted custody (`destination_confirmed == false`); when
    /// provided, updates the entry's `next_hop_node` and retargets any paired `Pending` `Revoke`
    /// outbox row for the same `local_message_id` to target that relay first.
    pub next_hop_node: Option<NodeId>,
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

/// Canonical wire and `federation_outbox.payload_json` payload for a reverse `delivery_receipt`
/// envelope sent from a destination node back to the original sender node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FederationDeliveryReceiptPayload {
    pub original_envelope_id: EnvelopeId,
    pub delivered_at: TimestampMs,
}

/// Canonical wire and `federation_outbox.payload_json` payload for a reverse `ack` envelope
/// sent from a destination node back to the original sender node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FederationAckPayload {
    pub original_envelope_id: EnvelopeId,
    pub ack_status: AckStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ack_note: Option<String>,
    pub updated_at: TimestampMs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<TimestampMs>,
}

/// Direction and semantics of a `revoke` federation envelope.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FederationRevokeAction {
    /// Forward revocation tombstone from the origin node to the destination or relay.
    #[default]
    Request,
    /// Reverse revocation confirmation from the destination node back to the origin node.
    Confirm,
}

/// Canonical wire and `federation_outbox.payload_json` payload for a `revoke` federation
/// envelope (both forward tombstones and reverse confirmations).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FederationRevokePayload {
    pub original_envelope_id: EnvelopeId,
    pub revoked_at: TimestampMs,
    #[serde(default)]
    pub action: FederationRevokeAction,
}

/// Caller-injected deterministic context enabling atomic reverse `delivery_receipt` and `ack`
/// outbox enqueueing inside `drain_unread`, `drain_matching_reply`, and `ack_message` without
/// wall-clock or CSPRNG calls inside pure core or storage modules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReverseSyncContext {
    /// Local daemon `node.id` (becomes `origin_node` on emitted reverse envelopes).
    pub local_node: NodeId,
    /// Pre-resolved `next_hop_node` per known remote `origin_node` (direct peer or relay).
    pub peer_next_hops: BTreeMap<NodeId, NodeId>,
    /// Optional default fallback relay for remote `origin_node`s absent from `peer_next_hops`.
    pub default_relay: Option<NodeId>,
    /// Caller-injected 10-byte base entropy combined with the per-transaction sequence index to
    /// derive globally unique deterministic RFC 9562 UUIDv7 [`EnvelopeId`]s.
    pub envelope_seed: [u8; 10],
}

impl ReverseSyncContext {
    /// Resolves the outbound `next_hop_node` for sending a reverse envelope back to
    /// `target_origin_node`, returning `None` if `target_origin_node` is local or unroutable.
    #[must_use]
    pub fn next_hop_for(&self, target_origin_node: &NodeId) -> Option<NodeId> {
        if target_origin_node == &self.local_node {
            return None;
        }
        self.peer_next_hops
            .get(target_origin_node)
            .cloned()
            .or_else(|| {
                self.default_relay
                    .as_ref()
                    .filter(|relay| *relay != target_origin_node)
                    .cloned()
            })
    }

    /// Deterministically derives the `index`-th RFC 9562 UUIDv7 [`EnvelopeId`] at `now` from
    /// `self.envelope_seed`.
    ///
    /// # Errors
    ///
    /// Returns [`DomainError::InvalidEnvelopeId`] when `now` exceeds [`EnvelopeId::MAX_TIMESTAMP_MS`].
    pub fn envelope_id_at(&self, now: TimestampMs, index: u64) -> Result<EnvelopeId, DomainError> {
        let mut bytes = self.envelope_seed;
        let low = u64::from_be_bytes([
            bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7], bytes[8], bytes[9],
        ]);
        let mixed = low.wrapping_add(index).to_be_bytes();
        bytes[2..10].copy_from_slice(&mixed);
        EnvelopeId::from_timestamp_and_random(now, bytes)
    }
}

/// Input to `revoke_message_with_routing`, supporting both guaranteed local cancellation of
/// pre-handoff `queued_for_peer` sends and best-effort remote `revoke` tombstone enqueueing for
/// post-handoff (`relayed` or destination-`pending`) sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevokeMessageInput {
    pub from_session: SessionId,
    pub message_id: MessageId,
    pub now: TimestampMs,
    /// Resolved `next_hop_node` for a destination-`pending` federated message when enqueueing a
    /// remote `revoke` tombstone (`None` falls back to the paired outbox row's `next_hop_node`
    /// or `target_node`).
    pub remote_revoke_next_hop: Option<NodeId>,
    /// Resolved relay `next_hop_node` to target first when the paired `message` outbox row is
    /// currently in `relayed` custody (`None` falls back to `remote_revoke_next_hop` or the
    /// paired outbox row).
    pub relayed_revoke_next_hop: Option<NodeId>,
    /// `true` when the paired `Pending` `Message` outbox row is currently claimed in flight over
    /// HTTP by the outbox forwarder, requiring a best-effort remote `Revoke` tombstone rather than
    /// claiming guaranteed local pre-handoff cancellation.
    pub paired_outbox_in_flight: bool,
}

/// Input for idempotently applying an inbound reverse `delivery_receipt` on the origin node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyDeliveryReceiptInput {
    pub local_node: NodeId,
    pub reporting_node: NodeId,
    pub original_envelope_id: EnvelopeId,
    /// Optional origin `Revoke` outbox ID that discovered the drain race directly (`200 OK
    /// { revoked: false, state: "delivered", delivered_at }`), settled atomically to `Delivered`
    /// in the same transaction.
    pub revoke_outbox_id: Option<OutboxId>,
    pub delivered_at: TimestampMs,
    pub now: TimestampMs,
}

/// Input for idempotently and monotonically applying an inbound reverse `ack` on the origin node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyFederatedAckInput {
    pub local_node: NodeId,
    pub reporting_node: NodeId,
    pub original_envelope_id: EnvelopeId,
    pub ack_status: AckStatus,
    pub ack_note: Option<String>,
    pub updated_at: TimestampMs,
    pub delivered_at: Option<TimestampMs>,
    pub now: TimestampMs,
}

/// Optional reverse-outbox routing configuration supplied to destination `apply_remote_revoke_request`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReverseRevokeReplyConfig {
    pub local_node: NodeId,
    pub next_hop_node: NodeId,
    pub reverse_envelope_id: EnvelopeId,
    /// When `true` (for example, tombstone arrived via relay), atomically enqueues a reverse
    /// `Revoke (Confirm)` envelope on `Pending -> Revoked` so the origin reconciles across
    /// disjoint sleep windows. Reverse `DeliveryReceipt` on an already-`Delivered` race is
    /// always enqueued whenever `ReverseRevokeReplyConfig` is supplied.
    pub enqueue_reverse_confirm: bool,
}

/// Input for applying a forward `revoke` tombstone on the destination node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyRemoteRevokeRequestInput {
    pub origin_node: NodeId,
    pub original_envelope_id: EnvelopeId,
    pub now: TimestampMs,
    pub reverse_reply: Option<ReverseRevokeReplyConfig>,
}

/// Input for reconciling an origin outbound message after revoke confirmation (either from a
/// direct/relay `200 OK { revoked: true }` HTTP response or an inbound reverse `Revoke (Confirm)`
/// envelope).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconcileOriginRevokeInput {
    pub local_node: NodeId,
    /// Present for inbound reverse `Revoke (Confirm)` envelopes so target-node ownership is
    /// verified fail-closed (`403` on mismatch); `None` for trusted local forwarder responses.
    pub reporting_node: Option<NodeId>,
    pub original_envelope_id: EnvelopeId,
    pub revoke_outbox_id: Option<OutboxId>,
    pub revoked_at: TimestampMs,
    pub now: TimestampMs,
}

/// Input for handling a forward `revoke` tombstone on a `relay` node (`target_node != local_node`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayRevokeInput {
    pub origin_node: NodeId,
    pub target_node: NodeId,
    pub original_envelope_id: EnvelopeId,
    pub revoke_envelope_id: EnvelopeId,
    pub origin_message_id: Option<MessageId>,
    pub payload_json: String,
    /// `true` when the matching buffered `Pending` `Message` row on this relay is currently
    /// in flight via push forwarder or handed out via an unacknowledged `POST /federation/pull`;
    /// cancels the buffered row AND enqueues the forward `Revoke` tombstone (`202 Relayed`)
    /// rather than claiming guaranteed relay-side revocation (`200 OK`).
    pub buffered_message_in_flight_or_pulled: bool,
    pub now: TimestampMs,
}
