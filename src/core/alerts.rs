//! Pure alert-sweep decision logic and synthetic broker notification builders.

use crate::core::display::format_humantime_ms;
use crate::core::model::{
    AckTimeoutAlertMeta, BROKER_SYSTEM_SESSION_ID, DeliveryState, DomainError, MessageId,
    MessageRecord, PeerAddress, RecipientStatus, RegisterMode, SendMessageInput, SessionId,
    SessionRecord, TimestampMs, UnreadTimeoutAlertMeta, elapsed_ms_since, is_ack_timeout_alert,
    is_broker_alert, is_unread_timeout_alert,
};

/// Kind of broker-generated timeout alert sweep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertSweepKind {
    /// Pending message remained unread past `unread_alert_at`.
    UnreadTimeout,
    /// Delivered `require_ack` message in `started` state passed `ack_deadline_at_ms`.
    AckExpiry,
}

impl AlertSweepKind {
    /// Human-readable label used in structured tracing logs.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::UnreadTimeout => "unread timeout",
            Self::AckExpiry => "ack timeout",
        }
    }

    /// Constructs the synthetic broker notification input for a claimed due message.
    pub fn build_input(
        self,
        original: &MessageRecord,
        recipient_status: Option<RecipientStatus>,
        now: TimestampMs,
    ) -> Result<SendMessageInput, DomainError> {
        match self {
            Self::UnreadTimeout => {
                build_unread_timeout_alert_input(original, recipient_status, now)
            }
            Self::AckExpiry => build_ack_timeout_alert_input(original, recipient_status, now),
        }
    }

    /// Debug-checks that a claimed message carries the expected alert claim timestamp.
    pub fn assert_claimed(self, original: &MessageRecord, now: TimestampMs) {
        match self {
            Self::UnreadTimeout => debug_assert_eq!(
                original.unread_alert_sent_at,
                Some(now),
                "claimed unread alert must record unread_alert_sent_at = now"
            ),
            Self::AckExpiry => debug_assert_eq!(
                original.ack_expiry_alert_sent_at,
                Some(now),
                "claimed ack expiry alert must record ack_expiry_alert_sent_at = now"
            ),
        }
    }

    /// Debug-checks that a stored synthetic alert satisfies anti-loop and metadata invariants.
    pub fn assert_stored(self, stored: &MessageRecord) {
        debug_assert!(
            stored.unread_alert_at.is_none(),
            "synthetic broker alert must never schedule a follow-up alert"
        );
        debug_assert!(
            !stored.require_ack,
            "synthetic broker alert must never require ack"
        );
        match self {
            Self::UnreadTimeout => debug_assert!(
                is_unread_timeout_alert(stored),
                "synthetic unread alert must carry unread_timeout_alert metadata"
            ),
            Self::AckExpiry => debug_assert!(
                is_ack_timeout_alert(stored),
                "synthetic ack alert must carry ack_timeout_alert metadata"
            ),
        }
    }
}

/// Pure reason a claimed due alert was suppressed rather than enqueued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertSuppressionReason {
    /// The claimed message is itself a synthetic broker alert (anti-loop invariant).
    SyntheticAlert,
    /// The original sender session is not registered in storage.
    SenderUnregistered,
    /// The original sender registered in `send-only` mode and does not receive inbound messages.
    SenderSendOnly,
    /// The original sender has no active listener and has exited or exceeded `sessions.ttl_seconds`.
    SenderInactive,
}

/// Pure eligibility decision for a claimed due broker alert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertDecision {
    Suppress(AlertSuppressionReason),
    Enqueue,
}

/// Audit record for a claimed alert that was suppressed without enqueueing a notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuppressedAlert {
    pub original_message_id: MessageId,
    pub from_session: SessionId,
    pub to_session: SessionId,
    pub reason: AlertSuppressionReason,
}

/// Result of atomically claiming due alerts and enqueueing synthetic notifications for eligible
/// senders within a single storage transaction.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlertSweepOutcome {
    pub claimed_count: usize,
    pub enqueued: Vec<MessageRecord>,
    pub suppressed: Vec<SuppressedAlert>,
}

/// Pure liveness classifier joining live in-process listener presence with persisted session state.
#[must_use]
pub fn classify_live_session_status(
    session: Option<&SessionRecord>,
    has_active_listener: bool,
    now: TimestampMs,
    ttl_seconds: u64,
) -> RecipientStatus {
    if has_active_listener {
        return RecipientStatus::Listening;
    }
    match session {
        Some(record) if record.exited_at.is_none() => {
            RecipientStatus::classify(false, record.last_seen_at, now, ttl_seconds)
        }
        Some(_) | None => RecipientStatus::Stale,
    }
}

/// Pure anti-loop and sender-eligibility evaluator for a claimed due broker alert.
#[must_use]
pub fn decide_unread_alert(
    original: &MessageRecord,
    sender: Option<&SessionRecord>,
    sender_has_listener: bool,
    now: TimestampMs,
    ttl_seconds: u64,
) -> AlertDecision {
    if is_broker_alert(original) {
        return AlertDecision::Suppress(AlertSuppressionReason::SyntheticAlert);
    }
    let Some(sender_record) = sender else {
        return AlertDecision::Suppress(AlertSuppressionReason::SenderUnregistered);
    };
    if sender_record.mode == RegisterMode::SendOnly {
        return AlertDecision::Suppress(AlertSuppressionReason::SenderSendOnly);
    }
    let sender_status =
        classify_live_session_status(Some(sender_record), sender_has_listener, now, ttl_seconds);
    if sender_status == RecipientStatus::Stale {
        return AlertDecision::Suppress(AlertSuppressionReason::SenderInactive);
    }
    AlertDecision::Enqueue
}

/// Pure builder constructing the broker-originated synthetic unread-timeout notification
/// addressed back to `original.from_session`.
///
/// Unconditionally sets `unread_alert_at: None`, `idempotency_key: None`, `require_ack: false`,
/// and canonical [`UnreadTimeoutAlertMeta`] metadata so synthetic alerts can never schedule
/// follow-up alerts or collide with peer messages.
pub fn build_unread_timeout_alert_input(
    original: &MessageRecord,
    recipient_status: Option<RecipientStatus>,
    now: TimestampMs,
) -> Result<SendMessageInput, DomainError> {
    let waited_ms = elapsed_ms_since(now, original.created_at);
    let waited_seconds = waited_ms / 1_000;
    let delivery_state = original.status.state();
    let effective_recipient_status = match delivery_state {
        DeliveryState::QueuedForPeer => None,
        DeliveryState::Pending | DeliveryState::Delivered | DeliveryState::Revoked => {
            recipient_status
        }
    };
    let meta = UnreadTimeoutAlertMeta {
        original_message_id: original.id,
        original_to_session: original.to_session.clone(),
        delivery_state,
        recipient_status: effective_recipient_status,
        waited_seconds,
    };
    let waited_label = format_humantime_ms(waited_ms);
    let remote_node = PeerAddress::parse(original.to_session.as_str())
        .ok()
        .and_then(|addr| addr.node().cloned());
    let body = match (delivery_state, effective_recipient_status) {
        (DeliveryState::QueuedForPeer, _) => match remote_node {
            Some(node) => format!(
                "Unread after {waited_label}: message #{} to \"{}\" is still queued_for_peer; peer {node} unreachable or buffered.",
                original.id, original.to_session,
            ),
            None => format!(
                "Unread after {waited_label}: message #{} to \"{}\" is still queued_for_peer; remote peer unreachable or buffered.",
                original.id, original.to_session,
            ),
        },
        (DeliveryState::Pending, Some(status)) => format!(
            "Unread after {waited_label}: message #{} to \"{}\" is still pending (recipient status: {}).",
            original.id,
            original.to_session,
            status.as_str(),
        ),
        (DeliveryState::Pending, None) => match remote_node {
            Some(node) => format!(
                "Unread after {waited_label}: message #{} to \"{}\" is still pending on peer {node}.",
                original.id, original.to_session,
            ),
            None => format!(
                "Unread after {waited_label}: message #{} to \"{}\" is still pending.",
                original.id, original.to_session,
            ),
        },
        (state @ (DeliveryState::Delivered | DeliveryState::Revoked), _) => format!(
            "Unread after {waited_label}: message #{} to \"{}\" is still {}.",
            original.id,
            original.to_session,
            state.as_str(),
        ),
    };

    Ok(SendMessageInput {
        from_session: SessionId::parse(BROKER_SYSTEM_SESSION_ID)?,
        to_session: original.from_session.clone(),
        thread_id: original.thread_id.clone(),
        idempotency_key: None,
        body,
        metadata: meta.to_metadata(),
        require_ack: false,
        ack_timeout_seconds: None,
        unread_alert_at: None,
        now,
    })
}

/// Pure builder constructing the broker-originated synthetic ack-timeout notification
/// addressed back to `original.from_session` when a `started` message's lease expires.
///
/// Unconditionally sets `unread_alert_at: None`, `idempotency_key: None`, `require_ack: false`,
/// and canonical [`AckTimeoutAlertMeta`] metadata so synthetic alerts can never schedule
/// follow-up alerts or collide with peer messages.
pub fn build_ack_timeout_alert_input(
    original: &MessageRecord,
    recipient_status: Option<RecipientStatus>,
    now: TimestampMs,
) -> Result<SendMessageInput, DomainError> {
    let since = original
        .ack_updated_at_ms
        .or_else(|| original.status.delivered_at())
        .unwrap_or(original.created_at);
    let waited_ms = elapsed_ms_since(now, since);
    let waited_seconds = waited_ms / 1_000;
    let meta = AckTimeoutAlertMeta {
        original_message_id: original.id,
        original_to_session: original.to_session.clone(),
        ack_state: original.ack_state,
        recipient_status,
        waited_seconds,
    };
    let waited_label = format_humantime_ms(waited_ms);
    let remote_node = PeerAddress::parse(original.to_session.as_str())
        .ok()
        .and_then(|addr| addr.node().cloned());
    let body = match recipient_status {
        Some(status) => format!(
            "Ack lease expired after {waited_label}: message #{} to \"{}\" is still {} (recipient status: {}).",
            original.id,
            original.to_session,
            original.ack_state.as_str(),
            status.as_str(),
        ),
        None => match remote_node {
            Some(node) => format!(
                "Ack lease expired after {waited_label}: message #{} to \"{}\" is still {} on peer {node}.",
                original.id,
                original.to_session,
                original.ack_state.as_str(),
            ),
            None => format!(
                "Ack lease expired after {waited_label}: message #{} to \"{}\" is still {}.",
                original.id,
                original.to_session,
                original.ack_state.as_str(),
            ),
        },
    };

    Ok(SendMessageInput {
        from_session: SessionId::parse(BROKER_SYSTEM_SESSION_ID)?,
        to_session: original.from_session.clone(),
        thread_id: original.thread_id.clone(),
        idempotency_key: None,
        body,
        metadata: meta.to_metadata(),
        require_ack: false,
        ack_timeout_seconds: None,
        unread_alert_at: None,
        now,
    })
}
