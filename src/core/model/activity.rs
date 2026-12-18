//! Strictly metadata-only activity and wait-time snapshot models and pure helpers.
//!
//! No type in this module carries message bodies, message metadata maps, or acknowledgment notes,
//! preserving session-level content privacy on operator observability surfaces.

use serde::{Deserialize, Serialize};

use super::delivery::{AckState, DeliveryState, DeliveryStatus};
use super::ids::{MessageId, SessionId, TimestampMs};
use super::session::RecipientStatus;

/// Default lookback window in seconds for active peer conversations (1 hour).
pub const DEFAULT_ACTIVITY_WINDOW_SECONDS: u64 = 3_600;

/// Default maximum number of rows returned per section in an activity snapshot.
pub const DEFAULT_ACTIVITY_LIMIT: usize = 50;

/// Hard upper bound on rows returned per section in an activity snapshot.
pub const MAX_ACTIVITY_LIMIT: usize = 200;

/// Read-only query parameters for projecting an [`ActivitySnapshot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityQuery {
    /// Lookback window in seconds for active conversations (`activity_at >= now - window_seconds`).
    pub window_seconds: u64,
    /// When `true`, omits active conversations (`conversations` is empty) and returns only waiting requests.
    pub waiting_only: bool,
    /// Maximum number of rows returned per section (clamped to [`MAX_ACTIVITY_LIMIT`]).
    pub limit: usize,
}

impl Default for ActivityQuery {
    fn default() -> Self {
        Self {
            window_seconds: DEFAULT_ACTIVITY_WINDOW_SECONDS,
            waiting_only: false,
            limit: DEFAULT_ACTIVITY_LIMIT,
        }
    }
}

impl ActivityQuery {
    /// Returns `limit` clamped to [`MAX_ACTIVITY_LIMIT`].
    #[must_use]
    pub fn effective_limit(&self) -> usize {
        self.limit.min(MAX_ACTIVITY_LIMIT)
    }

    /// Computes the inclusive activity cutoff timestamp `now - window_seconds` (clamped at 0).
    #[must_use]
    pub fn cutoff(&self, now: TimestampMs) -> TimestampMs {
        now.saturating_sub_secs(self.window_seconds)
    }
}

/// Strictly metadata-only summary of a distinct `(from_session, to_session, thread_id)`
/// conversation with activity inside the requested window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationActivityRow {
    pub from_session: SessionId,
    pub to_session: SessionId,
    pub thread_id: Option<String>,
    pub message_count: usize,
    pub latest_status: DeliveryState,
    pub last_activity_at: TimestampMs,
    pub idle_ms: u64,
}

/// Strictly metadata-only summary of a message currently waiting for delivery, explicit
/// acknowledgment, or a threaded reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitingRequestRow {
    pub message_id: MessageId,
    pub from_session: SessionId,
    pub to_session: SessionId,
    pub thread_id: Option<String>,
    pub delivery_state: DeliveryState,
    pub ack_state: AckState,
    pub ack_expired: bool,
    pub delivery_attempts: u32,
    pub waiting_ms: u64,
    pub recipient_status: RecipientStatus,
}

/// Strictly metadata-only operator snapshot of active conversations and waiting requests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivitySnapshot {
    pub generated_at: TimestampMs,
    pub window_seconds: u64,
    pub waiting_only: bool,
    pub conversations: Vec<ConversationActivityRow>,
    pub waiting_requests: Vec<WaitingRequestRow>,
}

/// Computes elapsed milliseconds `now - then`, clamped at `0` when `then > now`.
#[must_use]
pub fn elapsed_ms_since(now: TimestampMs, then: TimestampMs) -> u64 {
    let diff = now.as_i64().saturating_sub(then.as_i64()).max(0);
    u64::try_from(diff).unwrap_or(0)
}

/// Computes a message's latest activity timestamp across creation, delivery, revocation, and ack updates.
#[must_use]
pub fn message_activity_at(
    created_at: TimestampMs,
    status: DeliveryStatus,
    ack_updated_at_ms: Option<TimestampMs>,
) -> TimestampMs {
    let mut latest = created_at;
    if let Some(at) = status.delivered_at() {
        latest = latest.max(at);
    }
    if let Some(at) = status.revoked_at() {
        latest = latest.max(at);
    }
    if let Some(at) = ack_updated_at_ms {
        latest = latest.max(at);
    }
    latest
}

/// Classifies a recipient's storage-level liveness without live in-process listener state
/// (missing or cleanly exited sessions are `Stale`; otherwise `Idle` or `Stale` by TTL).
#[must_use]
pub fn classify_stored_recipient_status(
    last_seen_at: Option<TimestampMs>,
    exited_at: Option<TimestampMs>,
    now: TimestampMs,
    session_ttl_seconds: u64,
) -> RecipientStatus {
    match (last_seen_at, exited_at) {
        (Some(last_seen), None) => {
            RecipientStatus::classify(false, last_seen, now, session_ttl_seconds)
        }
        (None, _) | (Some(_), Some(_)) => RecipientStatus::Stale,
    }
}
