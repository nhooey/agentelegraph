//! Active waiter cancellation and graceful shutdown handling.

use crate::core::SessionId;

use super::service::BrokerService;

impl BrokerService {
    /// Signals graceful broker shutdown/restart, immediately unblocking all parked
    /// `wait_for_message` listeners with `broker_restarting: true` so callers can
    /// reconnect and re-bind cleanly instead of hanging until `SIGKILL`.
    pub fn begin_shutdown(&self) -> usize {
        self.shutdown_token.cancel();
        self.hub.cancel_all_waiters()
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

    /// Cancels all active `wait_for_message` listeners across all sessions.
    pub fn cancel_all_waiters(&self) -> usize {
        self.hub.cancel_all_waiters()
    }
}
