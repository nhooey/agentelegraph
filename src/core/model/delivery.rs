//! Delivery and explicit recipient acknowledgment lifecycle state machines and projection helpers.

use std::collections::BTreeMap;
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::DomainError;
use super::activity::elapsed_ms_since;
use super::ids::{MessageId, SessionId, TimestampMs};
use super::message::MessageRecord;
use super::session::RecipientStatus;

/// Hard upper bound on optional recipient acknowledgment notes (in UTF-8 bytes).
pub const MAX_ACK_NOTE_BYTES: usize = 500;

/// Maximum allowed acknowledgment timeout in seconds (`i64::MAX`, ensuring safe SQLite INTEGER storage).
pub const MAX_ACK_TIMEOUT_SECONDS: u64 = i64::MAX as u64;

/// Delivery lifecycle for a queued peer message.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    QueuedForPeer,
    Pending,
    Delivered,
    Revoked,
}

impl DeliveryState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::QueuedForPeer => "queued_for_peer",
            Self::Pending => "pending",
            Self::Delivered => "delivered",
            Self::Revoked => "revoked",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        match raw {
            "queued_for_peer" => Ok(Self::QueuedForPeer),
            "pending" => Ok(Self::Pending),
            "delivered" => Ok(Self::Delivered),
            "revoked" => Ok(Self::Revoked),
            other => Err(DomainError::InvalidDeliveryState {
                value: other.to_owned(),
            }),
        }
    }
}

/// Explicit delivery lifecycle state machine with its associated transition timestamp.
///
/// Impossible combinations (such as a message being both delivered and revoked, or delivered
/// without a timestamp) are unrepresentable by construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DeliveryStatus {
    QueuedForPeer,
    Pending,
    Delivered { at: TimestampMs },
    Revoked { at: TimestampMs },
}

impl DeliveryStatus {
    pub const fn state(self) -> DeliveryState {
        match self {
            Self::QueuedForPeer => DeliveryState::QueuedForPeer,
            Self::Pending => DeliveryState::Pending,
            Self::Delivered { .. } => DeliveryState::Delivered,
            Self::Revoked { .. } => DeliveryState::Revoked,
        }
    }

    pub const fn is_queued_for_peer(self) -> bool {
        matches!(self, Self::QueuedForPeer)
    }

    pub const fn is_pending(self) -> bool {
        matches!(self, Self::Pending)
    }

    pub const fn delivered_at(self) -> Option<TimestampMs> {
        match self {
            Self::Delivered { at } => Some(at),
            Self::QueuedForPeer | Self::Pending | Self::Revoked { .. } => None,
        }
    }

    pub const fn revoked_at(self) -> Option<TimestampMs> {
        match self {
            Self::Revoked { at } => Some(at),
            Self::QueuedForPeer | Self::Pending | Self::Delivered { .. } => None,
        }
    }

    /// Transitions a `QueuedForPeer` outbound federated message to `Pending` once the destination
    /// node confirms ingest, rejecting all other states.
    pub const fn confirm_peer_ingest(self) -> Result<Self, DeliveryState> {
        match self {
            Self::QueuedForPeer => Ok(Self::Pending),
            Self::Pending => Err(DeliveryState::Pending),
            Self::Delivered { .. } => Err(DeliveryState::Delivered),
            Self::Revoked { .. } => Err(DeliveryState::Revoked),
        }
    }

    /// Transitions a pending message to `Delivered { at }`, rejecting non-pending states.
    pub const fn deliver(self, at: TimestampMs) -> Result<Self, DeliveryState> {
        match self {
            Self::Pending => Ok(Self::Delivered { at }),
            Self::QueuedForPeer => Err(DeliveryState::QueuedForPeer),
            Self::Delivered { .. } => Err(DeliveryState::Delivered),
            Self::Revoked { .. } => Err(DeliveryState::Revoked),
        }
    }

    /// Transitions a `QueuedForPeer` or `Pending` message to `Revoked { at }`, rejecting terminal
    /// states.
    pub const fn revoke(self, at: TimestampMs) -> Result<Self, DeliveryState> {
        match self {
            Self::QueuedForPeer | Self::Pending => Ok(Self::Revoked { at }),
            Self::Delivered { .. } => Err(DeliveryState::Delivered),
            Self::Revoked { .. } => Err(DeliveryState::Revoked),
        }
    }

    /// Transitions a delivered message whose acknowledgment lease expired back to `Pending`,
    /// rejecting non-delivered states.
    pub const fn requeue_expired(self) -> Result<Self, DeliveryState> {
        match self {
            Self::Delivered { .. } => Ok(Self::Pending),
            Self::QueuedForPeer => Err(DeliveryState::QueuedForPeer),
            Self::Pending => Err(DeliveryState::Pending),
            Self::Revoked { .. } => Err(DeliveryState::Revoked),
        }
    }

    /// Reconstructs a validated [`DeliveryStatus`] from separate state and nullable timestamp columns.
    pub fn from_parts(
        state: DeliveryState,
        delivered_at: Option<TimestampMs>,
        revoked_at: Option<TimestampMs>,
    ) -> Result<Self, DomainError> {
        match (state, delivered_at, revoked_at) {
            (DeliveryState::QueuedForPeer, None, None) => Ok(Self::QueuedForPeer),
            (DeliveryState::Pending, None, None) => Ok(Self::Pending),
            (DeliveryState::Delivered, Some(at), None) => Ok(Self::Delivered { at }),
            (DeliveryState::Revoked, None, Some(at)) => Ok(Self::Revoked { at }),
            (state, delivered_at, revoked_at) => Err(DomainError::InvalidDeliveryState {
                value: format!(
                    "{} (delivered_at={:?}, revoked_at={:?})",
                    state.as_str(),
                    delivered_at.map(TimestampMs::as_i64),
                    revoked_at.map(TimestampMs::as_i64),
                ),
            }),
        }
    }

    /// Projects this status into its wire/SQLite `(state, delivered_at, revoked_at)` columns.
    pub const fn to_parts(self) -> (DeliveryState, Option<TimestampMs>, Option<TimestampMs>) {
        match self {
            Self::QueuedForPeer => (DeliveryState::QueuedForPeer, None, None),
            Self::Pending => (DeliveryState::Pending, None, None),
            Self::Delivered { at } => (DeliveryState::Delivered, Some(at), None),
            Self::Revoked { at } => (DeliveryState::Revoked, None, Some(at)),
        }
    }
}

/// Persisted orthogonal recipient acknowledgment lifecycle for a message.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AckState {
    #[default]
    Unacked,
    Accepted,
    Started,
    Finished,
    Failed,
}

impl AckState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unacked => "unacked",
            Self::Accepted => "accepted",
            Self::Started => "started",
            Self::Finished => "finished",
            Self::Failed => "failed",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        match raw {
            "unacked" => Ok(Self::Unacked),
            "accepted" => Ok(Self::Accepted),
            "started" => Ok(Self::Started),
            "finished" => Ok(Self::Finished),
            "failed" => Ok(Self::Failed),
            other => Err(DomainError::InvalidAckState {
                value: other.to_owned(),
            }),
        }
    }

    /// Returns `true` when this acknowledgment state is terminal (`finished` or `failed`).
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Finished | Self::Failed)
    }

    /// Returns `true` when an expired lease in this acknowledgment state may be auto-requeued
    /// (`unacked` or `accepted`; never `started`, `finished`, or `failed`).
    pub const fn is_requeueable_on_timeout(self) -> bool {
        matches!(self, Self::Unacked | Self::Accepted)
    }
}

impl fmt::Display for AckState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Recipient-settable acknowledgment progress transition target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AckStatus {
    Accepted,
    Started,
    Finished,
    Failed,
}

impl AckStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Started => "started",
            Self::Finished => "finished",
            Self::Failed => "failed",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        match raw {
            "accepted" => Ok(Self::Accepted),
            "started" => Ok(Self::Started),
            "finished" => Ok(Self::Finished),
            "failed" => Ok(Self::Failed),
            other => Err(DomainError::InvalidAckStatus {
                value: other.to_owned(),
            }),
        }
    }

    pub const fn into_ack_state(self) -> AckState {
        match self {
            Self::Accepted => AckState::Accepted,
            Self::Started => AckState::Started,
            Self::Finished => AckState::Finished,
            Self::Failed => AckState::Failed,
        }
    }
}

impl From<AckStatus> for AckState {
    fn from(status: AckStatus) -> Self {
        status.into_ack_state()
    }
}

impl fmt::Display for AckStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Validates and normalizes an optional recipient acknowledgment note.
///
/// Trims surrounding whitespace, collapses blank strings to `None`, and enforces
/// `<= MAX_ACK_NOTE_BYTES` UTF-8 bytes.
pub fn validate_ack_note(raw: Option<&str>) -> Result<Option<String>, DomainError> {
    let Some(text) = raw else {
        return Ok(None);
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > MAX_ACK_NOTE_BYTES {
        return Err(DomainError::InvalidAckNote {
            reason: format!(
                "ack_note exceeds {MAX_ACK_NOTE_BYTES} UTF-8 bytes (got {} bytes)",
                trimmed.len()
            ),
        });
    }
    Ok(Some(trimmed.to_owned()))
}

/// Validates a recipient acknowledgment state transition purely against delivery and ack state.
///
/// Valid transitions (when `delivery_state` is `Pending` or `Delivered`):
/// - `unacked` -> `accepted` | `started` | `finished` | `failed`
/// - `accepted` -> `accepted` | `started` | `finished` | `failed`
/// - `started` -> `started` | `finished` | `failed`
/// - `queued_for_peer`, `revoked`, and terminal `finished` / `failed` reject all further transitions.
pub fn validate_ack_transition(
    delivery_state: DeliveryState,
    current: AckState,
    requested: AckStatus,
    message_id: MessageId,
) -> Result<AckState, DomainError> {
    if matches!(
        delivery_state,
        DeliveryState::QueuedForPeer | DeliveryState::Revoked
    ) {
        return Err(DomainError::InvalidAckTransition {
            message_id,
            delivery_state,
            current,
            requested,
        });
    }

    let allowed = matches!(
        (current, requested),
        (
            AckState::Unacked,
            AckStatus::Accepted | AckStatus::Started | AckStatus::Finished | AckStatus::Failed
        ) | (
            AckState::Accepted,
            AckStatus::Accepted | AckStatus::Started | AckStatus::Finished | AckStatus::Failed
        ) | (
            AckState::Started,
            AckStatus::Started | AckStatus::Finished | AckStatus::Failed
        )
    );

    if allowed {
        Ok(requested.into_ack_state())
    } else {
        Err(DomainError::InvalidAckTransition {
            message_id,
            delivery_state,
            current,
            requested,
        })
    }
}

/// Validates persisted or wire `(ack_state, ack_updated_at_ms, ack_note)` columns for consistency.
pub fn validate_ack_parts(
    ack_state: AckState,
    ack_updated_at_ms: Option<TimestampMs>,
    ack_note: Option<&str>,
) -> Result<Option<String>, DomainError> {
    match ack_state {
        AckState::Unacked => {
            if ack_updated_at_ms.is_some() || ack_note.is_some() {
                return Err(DomainError::InvalidAckState {
                    value: format!(
                        "unacked (ack_updated_at_ms={:?}, ack_note_present={})",
                        ack_updated_at_ms.map(TimestampMs::as_i64),
                        ack_note.is_some(),
                    ),
                });
            }
            Ok(None)
        }
        AckState::Accepted | AckState::Started | AckState::Finished | AckState::Failed => {
            if ack_updated_at_ms.is_none() {
                return Err(DomainError::InvalidAckState {
                    value: format!("{} (missing ack_updated_at_ms)", ack_state.as_str()),
                });
            }
            validate_ack_note(ack_note)
        }
    }
}

/// Validates cross-field invariants between [`DeliveryStatus`], [`AckState`], and
/// `ack_deadline_at_ms` at construction/deserialization boundaries.
///
/// Rejects impossible combinations:
/// - `QueuedForPeer` must have `ack_deadline_at_ms = None` and `ack_state = AckState::Unacked`.
/// - `Pending` and `Revoked` must have `ack_deadline_at_ms = None`.
///
/// # Errors
///
/// Returns [`DomainError::InvalidDeliveryState`] when an impossible combination is present.
pub fn validate_delivery_ack_invariants(
    status: DeliveryStatus,
    ack_state: AckState,
    ack_deadline_at_ms: Option<TimestampMs>,
) -> Result<(), DomainError> {
    match status {
        DeliveryStatus::QueuedForPeer => {
            if ack_deadline_at_ms.is_some() {
                return Err(DomainError::InvalidDeliveryState {
                    value: format!(
                        "queued_for_peer must not carry ack_deadline_at_ms (got {:?})",
                        ack_deadline_at_ms.map(TimestampMs::as_i64)
                    ),
                });
            }
            if ack_state != AckState::Unacked {
                return Err(DomainError::InvalidDeliveryState {
                    value: format!(
                        "queued_for_peer must have ack_state \"unacked\" (got \"{}\")",
                        ack_state.as_str()
                    ),
                });
            }
            Ok(())
        }
        DeliveryStatus::Pending | DeliveryStatus::Revoked { .. } => {
            if ack_deadline_at_ms.is_some() {
                return Err(DomainError::InvalidDeliveryState {
                    value: format!(
                        "{} must not carry ack_deadline_at_ms (got {:?})",
                        status.state().as_str(),
                        ack_deadline_at_ms.map(TimestampMs::as_i64)
                    ),
                });
            }
            Ok(())
        }
        DeliveryStatus::Delivered { .. } => Ok(()),
    }
}

/// Policy controlling optional pre-drain re-queueing of expired unacknowledged `require_ack`
/// messages inside `drain_unread` and `drain_matching_reply`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RedeliveryPolicy {
    pub redeliver_on_ack_timeout: bool,
    pub max_delivery_attempts: u32,
}

impl RedeliveryPolicy {
    /// Default disabled redelivery policy: expired leases stay `delivered` with `ack_expired: true`
    /// surfaced on reads and are never re-queued.
    pub const DISABLED: Self = Self {
        redeliver_on_ack_timeout: false,
        max_delivery_attempts: 0,
    };

    /// Enables bounded redelivery up to `max_delivery_attempts` total delivery attempts.
    #[must_use]
    pub const fn enabled(max_delivery_attempts: u32) -> Self {
        Self {
            redeliver_on_ack_timeout: true,
            max_delivery_attempts,
        }
    }

    /// Returns `true` when `msg` is an expired, pre-start (`unacked` or `accepted`) `require_ack`
    /// delivered message still below `max_delivery_attempts` and eligible for atomic pre-drain
    /// re-queueing at `now`.
    ///
    /// Messages in `started` are never auto-requeued even when `redeliver_on_ack_timeout` is
    /// enabled, preventing duplicate execution of in-progress side effects.
    #[must_use]
    pub const fn should_requeue(&self, msg: &MessageRecord, now: TimestampMs) -> bool {
        self.redeliver_on_ack_timeout
            && matches!(msg.status, DeliveryStatus::Delivered { .. })
            && msg.ack_state.is_requeueable_on_timeout()
            && msg.is_ack_expired(now)
            && msg.delivery_attempts < self.max_delivery_attempts
    }
}

/// Validates an optional acknowledgment lease timeout (`>= 1` and `<= MAX_ACK_TIMEOUT_SECONDS`).
pub fn validate_ack_timeout_seconds(timeout: Option<u64>) -> Result<Option<u64>, DomainError> {
    match timeout {
        None => Ok(None),
        Some(0) => Err(DomainError::InvalidAckTimeout {
            reason: "ack_timeout_seconds must be >= 1".to_owned(),
        }),
        Some(secs) if secs > MAX_ACK_TIMEOUT_SECONDS => Err(DomainError::InvalidAckTimeout {
            reason: format!("ack_timeout_seconds must be <= {MAX_ACK_TIMEOUT_SECONDS}"),
        }),
        Some(secs) => Ok(Some(secs)),
    }
}

/// Resolves wire `(require_ack, ack_timeout_seconds)` against the configured default lease timeout.
///
/// Rejects `ack_timeout_seconds: Some(0)`, rejects passing `ack_timeout_seconds` when
/// `require_ack` is `false`, and resolves `None` to `default_ack_timeout_seconds` when
/// `require_ack` is `true`.
pub fn resolve_ack_lease(
    require_ack: bool,
    ack_timeout_seconds: Option<u64>,
    default_ack_timeout_seconds: u64,
) -> Result<(bool, Option<u64>), DomainError> {
    let validated = validate_ack_timeout_seconds(ack_timeout_seconds)?;
    if !require_ack {
        if validated.is_some() {
            return Err(DomainError::InvalidAckTimeout {
                reason: "`ack_timeout_seconds` requires `require_ack: true`".to_owned(),
            });
        }
        return Ok((false, None));
    }
    let effective = validated.unwrap_or(default_ack_timeout_seconds);
    validate_ack_timeout_seconds(Some(effective))?;
    Ok((true, Some(effective)))
}

/// Validates storage-layer `(require_ack, ack_timeout_seconds)` invariants on [`super::SendMessageInput`].
pub fn validate_send_ack_lease(
    require_ack: bool,
    ack_timeout_seconds: Option<u64>,
) -> Result<Option<u64>, DomainError> {
    let validated = validate_ack_timeout_seconds(ack_timeout_seconds)?;
    if require_ack {
        match validated {
            Some(secs) => Ok(Some(secs)),
            None => Err(DomainError::InvalidAckTimeout {
                reason: "`ack_timeout_seconds` is required when `require_ack` is true".to_owned(),
            }),
        }
    } else if validated.is_some() {
        Err(DomainError::InvalidAckTimeout {
            reason: "`ack_timeout_seconds` requires `require_ack: true`".to_owned(),
        })
    } else {
        Ok(None)
    }
}

/// Computes `delivered_at + ack_timeout_seconds * 1000` (saturating) when `require_ack` is enabled.
#[must_use]
pub fn compute_ack_deadline(
    require_ack: bool,
    ack_timeout_seconds: Option<u64>,
    delivered_at: TimestampMs,
) -> Option<TimestampMs> {
    if require_ack {
        ack_timeout_seconds.map(|secs| delivered_at.saturating_add_secs(secs))
    } else {
        None
    }
}

/// Computes the updated `ack_deadline_at_ms` for a message in `delivery_state` with
/// `next_ack_state` at `now`.
///
/// - Only delivered, non-terminal (`unacked`, `accepted`, `started`) `require_ack` messages
///   carry an active lease deadline (`now + ack_timeout_seconds`).
/// - Pending, revoked, and terminal (`finished`, `failed`) states clear the deadline to `None`.
#[must_use]
pub fn next_ack_deadline_on_ack(
    delivery_state: DeliveryState,
    require_ack: bool,
    ack_timeout_seconds: Option<u64>,
    next_ack_state: AckState,
    now: TimestampMs,
) -> Option<TimestampMs> {
    if !matches!(delivery_state, DeliveryState::Delivered) || next_ack_state.is_terminal() {
        None
    } else {
        compute_ack_deadline(require_ack, ack_timeout_seconds, now)
    }
}

/// Computes purely whether a delivered `require_ack` message is in a non-terminal acknowledgment
/// state (`unacked`, `accepted`, or `started`) at or past its acknowledgment deadline at `now`.
#[must_use]
pub const fn is_ack_lease_expired(
    delivery_state: DeliveryState,
    require_ack: bool,
    ack_state: AckState,
    ack_deadline_at_ms: Option<TimestampMs>,
    now: TimestampMs,
) -> bool {
    matches!(delivery_state, DeliveryState::Delivered)
        && require_ack
        && !ack_state.is_terminal()
        && match ack_deadline_at_ms {
            Some(deadline) => now.as_i64() >= deadline.as_i64(),
            None => false,
        }
}

/// Resolves wire `notify_if_unread_after_seconds` against the broker's configured
/// `default_unread_alert_after_seconds` and `now` into an optional alert deadline.
///
/// Three-way semantics:
/// - `None` (omitted): falls back to `default_unread_alert_after_seconds` (`0` disables alerts).
/// - `Some(0)`: explicitly disables the unread timeout alert for fire-and-forget messages.
/// - `Some(n)` (`n > 0`): schedules a single unread alert at `now.saturating_add_secs(n)`.
#[must_use]
pub fn resolve_unread_alert_deadline(
    notify_if_unread_after_seconds: Option<u64>,
    default_unread_alert_after_seconds: u64,
    now: TimestampMs,
) -> Option<TimestampMs> {
    let effective_seconds =
        notify_if_unread_after_seconds.unwrap_or(default_unread_alert_after_seconds);
    (effective_seconds > 0).then(|| now.saturating_add_secs(effective_seconds))
}

/// Computes remaining whole seconds until an unsent unread-timeout alert deadline at `now`.
///
/// Returns `None` when no deadline is set or an alert was already sent (`unread_alert_sent_at`
/// is `Some`), `Some(0)` once `now >= deadline`, and rounds sub-second remaining intervals up
/// so `"alert due"` (`0`) only surfaces at or past the deadline.
#[must_use]
pub fn compute_unread_alert_in_seconds(
    unread_alert_at: Option<TimestampMs>,
    unread_alert_sent_at: Option<TimestampMs>,
    now: TimestampMs,
) -> Option<u64> {
    if unread_alert_sent_at.is_some() {
        return None;
    }
    let deadline = unread_alert_at?;
    let remaining_ms = elapsed_ms_since(deadline, now);
    Some(remaining_ms.div_ceil(1_000))
}

/// System sender session identifier used on broker-originated synthetic notifications.
pub const BROKER_SYSTEM_SESSION_ID: &str = "_broker";

/// Metadata key tagging broker-originated synthetic notification records.
pub const ALERT_META_KIND_KEY: &str = "agentelegraph.kind";

/// Metadata value for [`ALERT_META_KIND_KEY`] identifying a synthetic unread-timeout alert.
pub const ALERT_KIND_UNREAD_TIMEOUT: &str = "unread_timeout_alert";

/// Metadata value for [`ALERT_META_KIND_KEY`] identifying a synthetic ack-timeout alert
/// emitted when a `started` message's acknowledgment lease expires.
pub const ALERT_KIND_ACK_TIMEOUT: &str = "ack_timeout_alert";

/// Metadata key recording the original pending message ID that triggered an alert.
pub const ALERT_META_ORIGINAL_MESSAGE_ID_KEY: &str = "agentelegraph.original_message_id";

/// Metadata key recording the original recipient session ID whose message triggered an alert.
pub const ALERT_META_ORIGINAL_TO_SESSION_KEY: &str = "agentelegraph.original_to_session";

/// Metadata key recording the original message's [`DeliveryState`] when an unread alert fired
/// (omitted for legacy/local `pending` alerts that carry `recipient_status`, always set for
/// `queued_for_peer` and remote-target unread alerts).
pub const ALERT_META_DELIVERY_STATE_KEY: &str = "agentelegraph.delivery_state";

/// Metadata key recording the original recipient's live [`RecipientStatus`] when the alert fired.
pub const ALERT_META_RECIPIENT_STATUS_KEY: &str = "agentelegraph.recipient_status";

/// Metadata key recording whole elapsed seconds when the alert fired.
pub const ALERT_META_WAITED_SECONDS_KEY: &str = "agentelegraph.waited_seconds";

/// Metadata key recording the original message's [`AckState`] when an ack-timeout alert fired.
pub const ALERT_META_ACK_STATE_KEY: &str = "agentelegraph.ack_state";

/// Structured metadata carried by broker-originated synthetic unread-timeout alert records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadTimeoutAlertMeta {
    pub original_message_id: MessageId,
    pub original_to_session: SessionId,
    pub delivery_state: DeliveryState,
    pub recipient_status: Option<RecipientStatus>,
    pub waited_seconds: u64,
}

impl UnreadTimeoutAlertMeta {
    /// Serializes this alert payload into canonical `BTreeMap<String, String>` message metadata.
    #[must_use]
    pub fn to_metadata(&self) -> BTreeMap<String, String> {
        let mut metadata = BTreeMap::from([
            (
                ALERT_META_KIND_KEY.to_owned(),
                ALERT_KIND_UNREAD_TIMEOUT.to_owned(),
            ),
            (
                ALERT_META_ORIGINAL_MESSAGE_ID_KEY.to_owned(),
                self.original_message_id.to_string(),
            ),
            (
                ALERT_META_ORIGINAL_TO_SESSION_KEY.to_owned(),
                self.original_to_session.as_str().to_owned(),
            ),
            (
                ALERT_META_WAITED_SECONDS_KEY.to_owned(),
                self.waited_seconds.to_string(),
            ),
        ]);
        if let Some(status) = self.recipient_status {
            metadata.insert(
                ALERT_META_RECIPIENT_STATUS_KEY.to_owned(),
                status.as_str().to_owned(),
            );
        }
        if self.delivery_state != DeliveryState::Pending || self.recipient_status.is_none() {
            metadata.insert(
                ALERT_META_DELIVERY_STATE_KEY.to_owned(),
                self.delivery_state.as_str().to_owned(),
            );
        }
        metadata
    }

    /// Parses structured unread-timeout alert metadata from a message's metadata map,
    /// returning `None` when the record is not a valid unread-timeout alert.
    #[must_use]
    pub fn from_metadata(metadata: &BTreeMap<String, String>) -> Option<Self> {
        if !is_unread_timeout_alert_metadata(metadata) {
            return None;
        }
        let original_message_id = metadata
            .get(ALERT_META_ORIGINAL_MESSAGE_ID_KEY)?
            .parse::<i64>()
            .ok()
            .and_then(|id| MessageId::new(id).ok())?;
        let original_to_session =
            SessionId::parse(metadata.get(ALERT_META_ORIGINAL_TO_SESSION_KEY)?.as_str()).ok()?;
        let recipient_status = match metadata.get(ALERT_META_RECIPIENT_STATUS_KEY) {
            Some(raw) => Some(RecipientStatus::parse(raw.as_str()).ok()?),
            None => None,
        };
        let parsed_delivery_state = match metadata.get(ALERT_META_DELIVERY_STATE_KEY) {
            Some(raw) => Some(DeliveryState::parse(raw.as_str()).ok()?),
            None => None,
        };
        if recipient_status.is_none() && parsed_delivery_state.is_none() {
            return None;
        }
        let delivery_state = parsed_delivery_state.unwrap_or(DeliveryState::Pending);
        let waited_seconds = metadata
            .get(ALERT_META_WAITED_SECONDS_KEY)?
            .parse::<u64>()
            .ok()?;
        Some(Self {
            original_message_id,
            original_to_session,
            delivery_state,
            recipient_status,
            waited_seconds,
        })
    }
}

/// Returns `true` when `metadata` is tagged as a synthetic unread-timeout alert.
#[must_use]
pub fn is_unread_timeout_alert_metadata(metadata: &BTreeMap<String, String>) -> bool {
    metadata.get(ALERT_META_KIND_KEY).map(String::as_str) == Some(ALERT_KIND_UNREAD_TIMEOUT)
}

/// Returns `true` when `msg` is a broker-originated synthetic unread-timeout alert.
#[must_use]
pub fn is_unread_timeout_alert(msg: &MessageRecord) -> bool {
    msg.from_session.as_str() == BROKER_SYSTEM_SESSION_ID
        && is_unread_timeout_alert_metadata(&msg.metadata)
}

/// Structured metadata carried by broker-originated synthetic ack-timeout alert records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AckTimeoutAlertMeta {
    pub original_message_id: MessageId,
    pub original_to_session: SessionId,
    pub ack_state: AckState,
    pub recipient_status: Option<RecipientStatus>,
    pub waited_seconds: u64,
}

impl AckTimeoutAlertMeta {
    /// Serializes this alert payload into canonical `BTreeMap<String, String>` message metadata.
    #[must_use]
    pub fn to_metadata(&self) -> BTreeMap<String, String> {
        let mut metadata = BTreeMap::from([
            (
                ALERT_META_KIND_KEY.to_owned(),
                ALERT_KIND_ACK_TIMEOUT.to_owned(),
            ),
            (
                ALERT_META_ORIGINAL_MESSAGE_ID_KEY.to_owned(),
                self.original_message_id.to_string(),
            ),
            (
                ALERT_META_ORIGINAL_TO_SESSION_KEY.to_owned(),
                self.original_to_session.as_str().to_owned(),
            ),
            (
                ALERT_META_ACK_STATE_KEY.to_owned(),
                self.ack_state.as_str().to_owned(),
            ),
            (
                ALERT_META_WAITED_SECONDS_KEY.to_owned(),
                self.waited_seconds.to_string(),
            ),
        ]);
        if let Some(status) = self.recipient_status {
            metadata.insert(
                ALERT_META_RECIPIENT_STATUS_KEY.to_owned(),
                status.as_str().to_owned(),
            );
        }
        metadata
    }

    /// Parses structured ack-timeout alert metadata from a message's metadata map,
    /// returning `None` when the record is not a valid ack-timeout alert.
    #[must_use]
    pub fn from_metadata(metadata: &BTreeMap<String, String>) -> Option<Self> {
        if !is_ack_timeout_alert_metadata(metadata) {
            return None;
        }
        let original_message_id = metadata
            .get(ALERT_META_ORIGINAL_MESSAGE_ID_KEY)?
            .parse::<i64>()
            .ok()
            .and_then(|id| MessageId::new(id).ok())?;
        let original_to_session =
            SessionId::parse(metadata.get(ALERT_META_ORIGINAL_TO_SESSION_KEY)?.as_str()).ok()?;
        let ack_state = AckState::parse(metadata.get(ALERT_META_ACK_STATE_KEY)?.as_str()).ok()?;
        let recipient_status = match metadata.get(ALERT_META_RECIPIENT_STATUS_KEY) {
            Some(raw) => Some(RecipientStatus::parse(raw.as_str()).ok()?),
            None => None,
        };
        let waited_seconds = metadata
            .get(ALERT_META_WAITED_SECONDS_KEY)?
            .parse::<u64>()
            .ok()?;
        Some(Self {
            original_message_id,
            original_to_session,
            ack_state,
            recipient_status,
            waited_seconds,
        })
    }
}

/// Returns `true` when `metadata` is tagged as a synthetic ack-timeout alert.
#[must_use]
pub fn is_ack_timeout_alert_metadata(metadata: &BTreeMap<String, String>) -> bool {
    metadata.get(ALERT_META_KIND_KEY).map(String::as_str) == Some(ALERT_KIND_ACK_TIMEOUT)
}

/// Returns `true` when `msg` is a broker-originated synthetic ack-timeout alert.
#[must_use]
pub fn is_ack_timeout_alert(msg: &MessageRecord) -> bool {
    msg.from_session.as_str() == BROKER_SYSTEM_SESSION_ID
        && is_ack_timeout_alert_metadata(&msg.metadata)
}

/// Returns `true` when `metadata` is tagged as any broker-originated synthetic alert
/// (`unread_timeout_alert` or `ack_timeout_alert`).
#[must_use]
pub fn is_broker_alert_metadata(metadata: &BTreeMap<String, String>) -> bool {
    is_unread_timeout_alert_metadata(metadata) || is_ack_timeout_alert_metadata(metadata)
}

/// Returns `true` when `msg` is a broker-originated synthetic alert.
#[must_use]
pub fn is_broker_alert(msg: &MessageRecord) -> bool {
    msg.from_session.as_str() == BROKER_SYSTEM_SESSION_ID && is_broker_alert_metadata(&msg.metadata)
}
