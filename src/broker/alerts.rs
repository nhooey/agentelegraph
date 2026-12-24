//! Unread-timeout alert sweeping, anti-loop suppression invariants, and background task lifecycle.

use std::time::Duration;

use tokio_util::sync::CancellationToken;

pub use crate::core::AlertSuppressionReason;
use crate::core::{AlertSweepKind, TimestampMs};
use crate::storage::AlertSweepContext;

use super::service::{BrokerError, BrokerService};

/// Maximum number of due unread-alert rows claimed per storage critical section.
pub const DEFAULT_UNREAD_ALERT_BATCH_LIMIT: usize = 64;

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
            let active_listeners = self.active_listeners();
            let outcome = {
                let mut store = self.store.lock().await;
                let ctx = AlertSweepContext {
                    now,
                    limit: batch_limit,
                    session_ttl_seconds: ttl_seconds,
                    active_listeners: &active_listeners,
                };
                store.claim_and_enqueue_due_alerts(kind, &ctx)?
            };

            for suppressed in &outcome.suppressed {
                tracing::debug!(
                    original_message_id = suppressed.original_message_id.as_i64(),
                    from_session = %suppressed.from_session,
                    to_session = %suppressed.to_session,
                    alert_kind = kind.label(),
                    reason = ?suppressed.reason,
                    "suppressing broker alert"
                );
            }

            for alert in &outcome.enqueued {
                self.hub.notify(&alert.to_session);
                let _ = self.channels.push_message(alert).await;
            }
            total_enqueued = total_enqueued.saturating_add(outcome.enqueued.len());

            if outcome.claimed_count < batch_limit {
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
