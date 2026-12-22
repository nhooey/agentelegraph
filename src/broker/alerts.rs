//! Unread-timeout alert sweeping, anti-loop suppression invariants, and background task lifecycle.

use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::core::{
    AckTimeoutAlertMeta, BROKER_SYSTEM_SESSION_ID, DomainError, MessageRecord, RecipientStatus,
    RegisterMode, SendMessageInput, SessionId, SessionRecord, TimestampMs, UnreadTimeoutAlertMeta,
    elapsed_ms_since, format_humantime_ms, is_ack_timeout_alert, is_broker_alert,
    is_unread_timeout_alert,
};

use super::service::{BrokerError, BrokerService};

/// Maximum number of due unread-alert rows claimed per storage critical section.
pub const DEFAULT_UNREAD_ALERT_BATCH_LIMIT: usize = 64;

/// Pure reason a claimed due unread alert was suppressed rather than enqueued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertSuppressionReason {
    /// The claimed message is itself a synthetic unread-timeout alert (anti-loop invariant).
    SyntheticAlert,
    /// The original sender session is not registered in storage.
    SenderUnregistered,
    /// The original sender registered in `send-only` mode and does not receive inbound messages.
    SenderSendOnly,
    /// The original sender has no active listener and has exited or exceeded `sessions.ttl_seconds`.
    SenderInactive,
}

/// Pure eligibility decision for a claimed due unread alert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UnreadAlertDecision {
    Suppress(AlertSuppressionReason),
    Enqueue,
}

/// Pure liveness classifier joining live in-process listener presence with persisted session state.
pub(super) fn classify_live_session_status(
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
pub(super) fn decide_unread_alert(
    original: &MessageRecord,
    sender: Option<&SessionRecord>,
    sender_has_listener: bool,
    now: TimestampMs,
    ttl_seconds: u64,
) -> UnreadAlertDecision {
    if is_broker_alert(original) {
        return UnreadAlertDecision::Suppress(AlertSuppressionReason::SyntheticAlert);
    }
    let Some(sender_record) = sender else {
        return UnreadAlertDecision::Suppress(AlertSuppressionReason::SenderUnregistered);
    };
    if sender_record.mode == RegisterMode::SendOnly {
        return UnreadAlertDecision::Suppress(AlertSuppressionReason::SenderSendOnly);
    }
    let sender_status =
        classify_live_session_status(Some(sender_record), sender_has_listener, now, ttl_seconds);
    if sender_status == RecipientStatus::Stale {
        return UnreadAlertDecision::Suppress(AlertSuppressionReason::SenderInactive);
    }
    UnreadAlertDecision::Enqueue
}

/// Pure builder constructing the broker-originated synthetic unread-timeout notification
/// addressed back to `original.from_session`.
///
/// Unconditionally sets `unread_alert_at: None`, `idempotency_key: None`, `require_ack: false`,
/// and canonical [`UnreadTimeoutAlertMeta`] metadata so synthetic alerts can never schedule
/// follow-up alerts or collide with peer messages.
pub(super) fn build_unread_timeout_alert_input(
    original: &MessageRecord,
    recipient_status: RecipientStatus,
    now: TimestampMs,
) -> Result<SendMessageInput, DomainError> {
    let waited_ms = elapsed_ms_since(now, original.created_at);
    let waited_seconds = waited_ms / 1_000;
    let meta = UnreadTimeoutAlertMeta {
        original_message_id: original.id,
        original_to_session: original.to_session.clone(),
        recipient_status,
        waited_seconds,
    };
    let waited_label = format_humantime_ms(waited_ms);
    let body = format!(
        "Unread after {waited_label}: message #{} to \"{}\" is still pending (recipient status: {}).",
        original.id,
        original.to_session,
        recipient_status.as_str(),
    );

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
pub(super) fn build_ack_timeout_alert_input(
    original: &MessageRecord,
    recipient_status: RecipientStatus,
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
    let body = format!(
        "Ack lease expired after {waited_label}: message #{} to \"{}\" is still {} (recipient status: {}).",
        original.id,
        original.to_session,
        original.ack_state.as_str(),
        recipient_status.as_str(),
    );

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AlertSweepKind {
    UnreadTimeout,
    AckExpiry,
}

impl AlertSweepKind {
    const fn label(self) -> &'static str {
        match self {
            Self::UnreadTimeout => "unread timeout",
            Self::AckExpiry => "ack timeout",
        }
    }

    fn build_input(
        self,
        original: &MessageRecord,
        recipient_status: RecipientStatus,
        now: TimestampMs,
    ) -> Result<SendMessageInput, DomainError> {
        match self {
            Self::UnreadTimeout => {
                build_unread_timeout_alert_input(original, recipient_status, now)
            }
            Self::AckExpiry => build_ack_timeout_alert_input(original, recipient_status, now),
        }
    }

    fn assert_claimed(self, original: &MessageRecord, now: TimestampMs) {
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

    fn assert_stored(self, stored: &MessageRecord) {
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

impl BrokerService {
    /// Atomically claims all currently due unread-timeout alerts at `now` in bounded batches,
    /// suppresses ineligible or anti-loop candidates without retrying them, enqueues synthetic
    /// notifications for eligible senders, and wakes each eligible sender through both
    /// `WakeupHub` and `PushChannelRegistry`.
    ///
    /// Returns the total number of synthetic unread-timeout alert notifications enqueued.
    pub async fn process_due_unread_alerts(&self, now: TimestampMs) -> Result<usize, BrokerError> {
        self.process_due_unread_alerts_with_batch_limit(now, DEFAULT_UNREAD_ALERT_BATCH_LIMIT)
            .await
    }

    pub(super) async fn process_due_unread_alerts_with_batch_limit(
        &self,
        now: TimestampMs,
        batch_limit: usize,
    ) -> Result<usize, BrokerError> {
        self.process_due_alerts_of_kind(AlertSweepKind::UnreadTimeout, now, batch_limit)
            .await
    }

    /// Atomically claims all currently due `started` ack-expiry alerts at `now` in bounded
    /// batches, suppresses ineligible or anti-loop candidates without retrying them, enqueues
    /// synthetic `ack_timeout_alert` notifications for eligible senders, and wakes each eligible
    /// sender through both `WakeupHub` and `PushChannelRegistry`.
    ///
    /// Returns the total number of synthetic ack-timeout alert notifications enqueued.
    pub async fn process_due_ack_expiry_alerts(
        &self,
        now: TimestampMs,
    ) -> Result<usize, BrokerError> {
        self.process_due_ack_expiry_alerts_with_batch_limit(now, DEFAULT_UNREAD_ALERT_BATCH_LIMIT)
            .await
    }

    pub(super) async fn process_due_ack_expiry_alerts_with_batch_limit(
        &self,
        now: TimestampMs,
        batch_limit: usize,
    ) -> Result<usize, BrokerError> {
        self.process_due_alerts_of_kind(AlertSweepKind::AckExpiry, now, batch_limit)
            .await
    }

    async fn process_due_alerts_of_kind(
        &self,
        kind: AlertSweepKind,
        now: TimestampMs,
        batch_limit: usize,
    ) -> Result<usize, BrokerError> {
        if batch_limit == 0 {
            return Ok(0);
        }

        let mut total_enqueued = 0usize;
        let ttl_seconds = self.sessions_config.ttl_seconds;

        loop {
            let (claimed_count, enqueued_batch, batch_error) = {
                let mut store = self.store.lock().await;
                let claimed = match kind {
                    AlertSweepKind::UnreadTimeout => {
                        store.claim_due_unread_alerts(now, batch_limit)?
                    }
                    AlertSweepKind::AckExpiry => {
                        store.claim_due_ack_expiry_alerts(now, batch_limit)?
                    }
                };
                let claimed_count = claimed.len();
                let mut enqueued = Vec::with_capacity(claimed_count);
                let mut batch_error = None;

                for original in claimed {
                    kind.assert_claimed(&original, now);

                    let sender = match store.get_session(&original.from_session) {
                        Ok(session) => session,
                        Err(err) => {
                            batch_error = Some(BrokerError::Storage(err));
                            break;
                        }
                    };
                    let sender_has_listener = self.has_active_listener(&original.from_session);
                    match decide_unread_alert(
                        &original,
                        sender.as_ref(),
                        sender_has_listener,
                        now,
                        ttl_seconds,
                    ) {
                        UnreadAlertDecision::Suppress(reason) => {
                            tracing::debug!(
                                original_message_id = original.id.as_i64(),
                                from_session = %original.from_session,
                                to_session = %original.to_session,
                                alert_kind = kind.label(),
                                ?reason,
                                "suppressing broker alert"
                            );
                            continue;
                        }
                        UnreadAlertDecision::Enqueue => {}
                    }

                    let recipient = match store.get_session(&original.to_session) {
                        Ok(session) => session,
                        Err(err) => {
                            batch_error = Some(BrokerError::Storage(err));
                            break;
                        }
                    };
                    let recipient_status = classify_live_session_status(
                        recipient.as_ref(),
                        self.has_active_listener(&original.to_session),
                        now,
                        ttl_seconds,
                    );
                    let alert_input = match kind.build_input(&original, recipient_status, now) {
                        Ok(input) => input,
                        Err(err) => {
                            batch_error = Some(BrokerError::Domain(err));
                            break;
                        }
                    };

                    match store.send_message(alert_input) {
                        Ok(stored) => {
                            kind.assert_stored(&stored.message);
                            debug_assert!(
                                !stored.deduplicated,
                                "synthetic broker alert must never collide on idempotency_key"
                            );
                            enqueued.push(stored.message);
                        }
                        Err(err) => {
                            batch_error = Some(BrokerError::Storage(err));
                            break;
                        }
                    }
                }

                (claimed_count, enqueued, batch_error)
            };

            for alert in &enqueued_batch {
                self.hub.notify(&alert.to_session);
                let _ = self.channels.push_message(alert).await;
            }
            total_enqueued = total_enqueued.saturating_add(enqueued_batch.len());

            if let Some(err) = batch_error {
                return Err(err);
            }
            if claimed_count < batch_limit {
                break;
            }
        }

        Ok(total_enqueued)
    }

    /// Spawns a supervised background task that polls storage every
    /// `messages.unread_alert_poll_interval_ms` for due unread-timeout alerts and expired
    /// `started` acknowledgment leases until `cancel` (or broker shutdown) triggers.
    ///
    /// Non-fatal clock or storage errors are logged via `tracing::warn!` without terminating
    /// the sweeper loop.
    #[must_use]
    pub fn spawn_unread_alert_sweeper(
        &self,
        cancel: CancellationToken,
    ) -> tokio::task::JoinHandle<()> {
        let broker = self.clone();
        let poll_interval =
            Duration::from_millis(self.messages_config.unread_alert_poll_interval_ms.max(1));

        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(poll_interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

            loop {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => {
                        break;
                    }
                    () = broker.shutdown_token.cancelled() => {
                        break;
                    }
                    _ = ticker.tick() => {
                        match broker.clock.now_ms() {
                            Ok(now) => {
                                if let Err(err) = broker.process_due_unread_alerts(now).await {
                                    tracing::warn!(
                                        error = %err,
                                        "unread alert sweeper tick failed"
                                    );
                                }
                                if let Err(err) = broker.process_due_ack_expiry_alerts(now).await {
                                    tracing::warn!(
                                        error = %err,
                                        "ack expiry alert sweeper tick failed"
                                    );
                                }
                            }
                            Err(err) => {
                                tracing::warn!(
                                    error = %err,
                                    "unread alert sweeper failed to read broker clock"
                                );
                            }
                        }
                    }
                }
            }
        })
    }
}
