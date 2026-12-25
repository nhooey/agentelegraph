//! Active waiter cancellation and graceful shutdown handling.

use crate::core::SessionId;

use super::service::{BrokerError, BrokerService};

impl BrokerService {
    /// Signals graceful broker shutdown/restart, immediately unblocking all parked
    /// `wait_for_message` listeners with `broker_restarting: true` so callers can
    /// reconnect and re-bind cleanly instead of hanging until `SIGKILL`.
    pub fn begin_shutdown(&self) -> usize {
        self.shutdown_token.cancel();
        self.hub.cancel_all_waiters()
    }

    /// Returns `true` once graceful broker shutdown has been initiated.
    #[must_use]
    pub fn is_shutting_down(&self) -> bool {
        self.shutdown_token.is_cancelled()
    }

    /// Returns the number of currently parked `wait_for_message` listeners.
    #[must_use]
    pub fn active_waiter_count(&self) -> usize {
        self.hub.active_waiter_count()
    }

    /// Cancels the active `wait_for_message` listener for `session_id`, if any.
    pub fn cancel_waiter(&self, session_id: &SessionId) -> bool {
        self.hub.cancel_waiter(session_id)
    }

    /// Cancels any active `wait_for_message` listener and Claude channel subscriber for
    /// `session_id`, then marks the session cleanly exited when no other active listener
    /// remains so an immediate relaunch under the same `session_id` can reclaim it.
    pub async fn cancel_waiter_and_mark_exited(
        &self,
        session_id: &SessionId,
    ) -> Result<bool, BrokerError> {
        let now = self.clock.now_ms()?;
        let mut store = self.store.lock().await;
        self.channels.unregister_peer(session_id);
        let cancelled = self.hub.cancel_waiter(session_id);
        if !self.has_active_listener(session_id) {
            store.mark_session_exited(session_id, now)?;
        }
        Ok(cancelled)
    }

    /// Verifies session ownership via `session_secret`, then cancels any active waiter for
    /// `session_id` (and marks the session cleanly exited when `clean_exit` is `true`).
    pub async fn cancel_waiter_authorized(
        &self,
        session_id: &SessionId,
        session_secret: Option<&str>,
        clean_exit: bool,
    ) -> Result<bool, BrokerError> {
        let verified = self
            .resolve_authorized_session(None, Some(session_id.as_str()), session_secret)
            .await?;
        if clean_exit {
            self.cancel_waiter_and_mark_exited(&verified).await
        } else {
            Ok(self.cancel_waiter(&verified))
        }
    }

    /// Cancels all active `wait_for_message` listeners across all sessions.
    pub fn cancel_all_waiters(&self) -> usize {
        self.hub.cancel_all_waiters()
    }
}
