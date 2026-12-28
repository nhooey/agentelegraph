//! Read-only evaluation contexts, caller-awareness request/response types, and `i128` age math
//! shared between the pure `BrokerState` query engine and relational storage backends.

use std::collections::BTreeSet;

use crate::core::model::{DeliveryState, MessageId, RecipientStatus, SessionId, TimestampMs};

static EMPTY_ACTIVE_LISTENERS: BTreeSet<SessionId> = BTreeSet::new();

/// Read-only evaluation context passed to [`crate::storage::BrokerStore::query`] and
/// [`crate::core::BrokerState::query`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageQueryContext<'a> {
    /// Wall-clock evaluation timestamp in Unix milliseconds.
    pub now: TimestampMs,
    /// Default session liveness TTL in seconds (overridden by `SessionSelector::ttl_seconds` when present).
    pub default_ttl_seconds: u64,
    /// Optional authenticated or connection-bound caller session ID used for `exclude_self` and
    /// `include_body` caller scoping.
    pub caller_session: Option<&'a SessionId>,
    /// Call-site default when `SessionSelector::exclude_self` is omitted
    /// (`false` on read queries, `true` on filtered sends).
    pub default_exclude_self: bool,
    /// Sessions currently holding an active in-process listener (`WakeupHub` waiter or push channel).
    pub active_listeners: &'a BTreeSet<SessionId>,
}

impl<'a> StorageQueryContext<'a> {
    /// Builds a read query context at `now` with `default_ttl_seconds` and no caller/listener overrides.
    #[must_use]
    pub const fn new(now: TimestampMs, default_ttl_seconds: u64) -> Self {
        Self {
            now,
            default_ttl_seconds,
            caller_session: None,
            default_exclude_self: false,
            active_listeners: &EMPTY_ACTIVE_LISTENERS,
        }
    }

    /// Sets the caller session used to evaluate `SessionSelector::exclude_self` and `include_body`.
    #[must_use]
    pub const fn with_caller(mut self, caller_session: Option<&'a SessionId>) -> Self {
        self.caller_session = caller_session;
        self
    }

    /// Sets the default `exclude_self` policy when `SessionSelector::exclude_self` is `None`.
    #[must_use]
    pub const fn with_default_exclude_self(mut self, default_exclude_self: bool) -> Self {
        self.default_exclude_self = default_exclude_self;
        self
    }

    /// Supplies the live set of sessions with an active in-process waiter or push channel subscriber.
    #[must_use]
    pub const fn with_active_listeners(
        mut self,
        active_listeners: &'a BTreeSet<SessionId>,
    ) -> Self {
        self.active_listeners = active_listeners;
        self
    }
}

/// Ordering for bounded pending outbound rows returned by `caller_awareness`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CallerAwarenessOrder {
    /// Oldest pending outbound messages first (`created_at_ms ASC, id ASC`).
    #[default]
    OldestFirst,
    /// Newest pending outbound messages first (`created_at_ms DESC, id DESC`).
    NewestFirst,
}

/// Read-only lookup parameters for `caller_awareness`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallerAwarenessRequest<'a> {
    pub session_id: &'a SessionId,
    pub now: TimestampMs,
    pub session_ttl_seconds: u64,
    pub min_age_seconds: u64,
    pub max_items: usize,
    pub order: CallerAwarenessOrder,
}

/// One bounded pending or `queued_for_peer` outbound message row returned by `caller_awareness`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawPendingOutbound {
    pub message_id: MessageId,
    pub to_session: SessionId,
    pub thread_id: Option<String>,
    pub delivery_state: DeliveryState,
    pub created_at: TimestampMs,
    pub age_seconds: u64,
    /// Storage-level recipient liveness (`Idle` or `Stale`) for local targets, or `None` for
    /// remote `session@node` targets; callers with live in-process listener state upgrade
    /// local targets to [`RecipientStatus::Listening`] when active.
    pub recipient_status: Option<RecipientStatus>,
    pub unread_alert_at: Option<TimestampMs>,
    pub unread_alert_sent_at: Option<TimestampMs>,
    pub unread_surfaced_at: Option<TimestampMs>,
}

/// Bounded pending outbound rows and pending counts returned by `caller_awareness`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawCallerAwareness {
    pub pending_outbound: Vec<RawPendingOutbound>,
    pub pending_outbound_total: usize,
    pub pending_inbound_count: usize,
}

impl RawCallerAwareness {
    /// Returns `true` when both `pending_outbound_total` and `pending_inbound_count` are zero.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.pending_outbound_total == 0 && self.pending_inbound_count == 0
    }
}

/// Clamps an `i128` millisecond cutoff into signed 64-bit SQLite `INTEGER` range.
#[must_use]
fn clamp_i128_to_i64(value: i128) -> i64 {
    if value < i128::from(i64::MIN) {
        i64::MIN
    } else if value > i128::from(i64::MAX) {
        i64::MAX
    } else {
        i64::try_from(value).unwrap_or(i64::MIN)
    }
}

/// Computes the signed Unix millisecond threshold `now - age_seconds * 1000` in `i128` without
/// clamping at `0`, so `created_at_ms <= threshold` matches zero valid rows when `age_seconds`
/// exceeds `now` (including at `TimestampMs(i64::MAX)`).
#[must_use]
pub fn age_cutoff_ms(now: TimestampMs, age_seconds: u64) -> i64 {
    let cutoff = i128::from(now.as_i64()) - i128::from(age_seconds) * 1_000;
    clamp_i128_to_i64(cutoff)
}

/// Computes the inclusive lower bound `now - (max_age_seconds * 1000 + 999)` in `i128` for
/// whole-second `max_age_seconds` filtering so sub-second ages (e.g. `500 ms` with
/// `max_age_seconds: 0`) match `elapsed_ms_since(now, created_at) / 1000 <= max_age_seconds`.
#[must_use]
pub fn max_age_cutoff_ms(now: TimestampMs, max_age_seconds: u64) -> i64 {
    let cutoff = i128::from(now.as_i64()) - (i128::from(max_age_seconds) * 1_000 + 999);
    clamp_i128_to_i64(cutoff)
}
