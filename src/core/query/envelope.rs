//! Uniform command response envelope and piggybacked caller awareness DTOs.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::core::model::{DeliveryState, MessageId, RecipientStatus, SessionId};

const fn default_pending_delivery_state() -> DeliveryState {
    DeliveryState::Pending
}

const fn is_pending_delivery_state(state: &DeliveryState) -> bool {
    matches!(state, DeliveryState::Pending)
}

/// Compact summary of one still-pending or `queued_for_peer` outbound message sent by the caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PendingOutboundSummary {
    pub message_id: MessageId,
    pub to_session: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(
        default = "default_pending_delivery_state",
        skip_serializing_if = "is_pending_delivery_state"
    )]
    pub delivery_state: DeliveryState,
    pub age_seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_status: Option<RecipientStatus>,
    /// Remaining seconds until an unread-timeout alert fires, omitted when no deadline is active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread_alert_in_seconds: Option<u64>,
}

/// Terminal resolution state for a previously surfaced unread outbound message.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ResolvedOutboundState {
    Delivered,
    Revoked,
}

/// Compact one-time summary of a previously surfaced unread outbound message that has
/// since been delivered to its recipient or revoked by the sender.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResolvedOutboundSummary {
    pub message_id: MessageId,
    pub to_session: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    pub state: ResolvedOutboundState,
    /// Elapsed wait duration in whole seconds (`(delivered_at - created_at).max(0) / 1000`)
    /// when `state` is `delivered`; omitted when `state` is `revoked`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waited_seconds: Option<u64>,
}

/// Piggybacked synchronous snapshot of a caller's still-pending outbound messages,
/// waiting inbound queue count, and one-time resolutions for previously surfaced
/// unread outbound messages.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CallerAwareness {
    #[serde(default)]
    pub pending_outbound: Vec<PendingOutboundSummary>,
    #[serde(default)]
    pub pending_outbound_total: usize,
    /// Count of pending outbound messages meeting `display.outbound_unread_min_age_seconds`,
    /// populated only when truncated `pending_outbound` items all meet the threshold while
    /// younger messages inflate `pending_outbound_total`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_outbound_aged_total: Option<usize>,
    #[serde(default)]
    pub pending_inbound_count: usize,
    /// One-time resolutions for previously surfaced unread outbound messages that have
    /// since reached `delivered` or `revoked`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resolved_outbound: Vec<ResolvedOutboundSummary>,
}

impl CallerAwareness {
    /// Returns `true` when `pending_outbound_total`, `pending_inbound_count`, and
    /// `resolved_outbound` are all zero/empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.pending_outbound_total == 0
            && self.pending_inbound_count == 0
            && self.resolved_outbound.is_empty()
    }
}

/// Uniform command response wrapper flattening a command payload alongside optional
/// piggybacked [`CallerAwareness`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CommandEnvelope<T> {
    #[serde(flatten)]
    pub data: T,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_awareness: Option<CallerAwareness>,
}

impl<T> CommandEnvelope<T> {
    /// Wraps `data` with no piggybacked caller awareness (`caller_awareness: None`).
    #[must_use]
    pub const fn new(data: T) -> Self {
        Self {
            data,
            caller_awareness: None,
        }
    }

    /// Wraps `data` with optional `awareness`, collapsing empty awareness (`is_empty()`) to
    /// `None` so wire payloads carry zero noise when nothing is pending or awareness is disabled.
    #[must_use]
    pub fn with_awareness(data: T, awareness: impl Into<Option<CallerAwareness>>) -> Self {
        Self {
            data,
            caller_awareness: awareness.into().filter(|a| !a.is_empty()),
        }
    }
}

impl<T> From<T> for CommandEnvelope<T> {
    fn from(data: T) -> Self {
        Self::new(data)
    }
}
