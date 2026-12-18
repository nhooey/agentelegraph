//! Delivery and explicit recipient acknowledgment lifecycle state machines and projection helpers.

use std::fmt;

use serde::{Deserialize, Serialize};

use super::DomainError;
use super::ids::{MessageId, TimestampMs};

/// Hard upper bound on optional recipient acknowledgment notes (in UTF-8 bytes).
pub const MAX_ACK_NOTE_BYTES: usize = 500;

/// Delivery lifecycle for a queued peer message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    Pending,
    Delivered,
    Revoked,
}

impl DeliveryState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Delivered => "delivered",
            Self::Revoked => "revoked",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        match raw {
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
    Pending,
    Delivered { at: TimestampMs },
    Revoked { at: TimestampMs },
}

impl DeliveryStatus {
    pub const fn state(self) -> DeliveryState {
        match self {
            Self::Pending => DeliveryState::Pending,
            Self::Delivered { .. } => DeliveryState::Delivered,
            Self::Revoked { .. } => DeliveryState::Revoked,
        }
    }

    pub const fn is_pending(self) -> bool {
        matches!(self, Self::Pending)
    }

    pub const fn delivered_at(self) -> Option<TimestampMs> {
        match self {
            Self::Delivered { at } => Some(at),
            Self::Pending | Self::Revoked { .. } => None,
        }
    }

    pub const fn revoked_at(self) -> Option<TimestampMs> {
        match self {
            Self::Revoked { at } => Some(at),
            Self::Pending | Self::Delivered { .. } => None,
        }
    }

    /// Transitions a pending message to `Delivered { at }`, rejecting terminal states.
    pub const fn deliver(self, at: TimestampMs) -> Result<Self, DeliveryState> {
        match self {
            Self::Pending => Ok(Self::Delivered { at }),
            Self::Delivered { .. } => Err(DeliveryState::Delivered),
            Self::Revoked { .. } => Err(DeliveryState::Revoked),
        }
    }

    /// Transitions a pending message to `Revoked { at }`, rejecting terminal states.
    pub const fn revoke(self, at: TimestampMs) -> Result<Self, DeliveryState> {
        match self {
            Self::Pending => Ok(Self::Revoked { at }),
            Self::Delivered { .. } => Err(DeliveryState::Delivered),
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
            Self::Pending => (DeliveryState::Pending, None, None),
            Self::Delivered { at } => (DeliveryState::Delivered, Some(at), None),
            Self::Revoked { at } => (DeliveryState::Revoked, None, Some(at)),
        }
    }
}

/// Persisted orthogonal recipient acknowledgment lifecycle for a message.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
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
/// Valid transitions (when `delivery_state != DeliveryState::Revoked`):
/// - `unacked` -> `accepted` | `started` | `finished` | `failed`
/// - `accepted` -> `started` | `finished` | `failed`
/// - `started` -> `finished` | `failed`
/// - Terminal `finished` and `failed` reject all further transitions.
pub fn validate_ack_transition(
    delivery_state: DeliveryState,
    current: AckState,
    requested: AckStatus,
    message_id: MessageId,
) -> Result<AckState, DomainError> {
    if matches!(delivery_state, DeliveryState::Revoked) {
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
            AckStatus::Started | AckStatus::Finished | AckStatus::Failed
        ) | (AckState::Started, AckStatus::Finished | AckStatus::Failed)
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
