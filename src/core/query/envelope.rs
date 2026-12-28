//! Uniform command response envelope and piggybacked caller awareness DTOs.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::core::model::{MessageId, RecipientStatus, SessionId};

/// Compact summary of one still-pending outbound message sent by the caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PendingOutboundSummary {
    pub message_id: MessageId,
    pub to_session: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    pub age_seconds: u64,
    pub recipient_status: RecipientStatus,
    /// Remaining seconds until an unread-timeout alert fires, omitted when no deadline is active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread_alert_in_seconds: Option<u64>,
}

/// Piggybacked synchronous snapshot of a caller's still-pending outbound messages
/// and waiting inbound queue count.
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
}

impl CallerAwareness {
    /// Returns `true` when both `pending_outbound_total` and `pending_inbound_count` are zero.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.pending_outbound_total == 0 && self.pending_inbound_count == 0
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
