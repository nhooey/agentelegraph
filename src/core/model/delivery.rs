//! Delivery lifecycle state machine and wire/storage projection helpers.

use serde::{Deserialize, Serialize};

use super::DomainError;
use super::ids::TimestampMs;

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
