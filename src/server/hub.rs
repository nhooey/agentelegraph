use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use tokio::sync::Notify;

use crate::core::SessionId;

/// In-process wakeup hub that immediately notifies blocked `wait_for_message`
/// listeners when a message is enqueued for their session.
#[derive(Debug, Default, Clone)]
pub struct WakeupHub {
    notifiers: Arc<Mutex<BTreeMap<SessionId, Arc<Notify>>>>,
}

impl WakeupHub {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the `Notify` handle for `session_id`, creating one if absent.
    pub fn notifier(&self, session_id: &SessionId) -> Arc<Notify> {
        let mut guard = self
            .notifiers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .entry(session_id.clone())
            .or_insert_with(|| Arc::new(Notify::new()))
            .clone()
    }

    /// Wakes all tasks waiting on `session_id`.
    pub fn notify(&self, session_id: &SessionId) {
        let notifier = self.notifier(session_id);
        notifier.notify_waiters();
    }

    /// Removes the `Notify` entry for `session_id` if no other clone holds it.
    pub fn gc_if_unused(&self, session_id: &SessionId) {
        let mut guard = self
            .notifiers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = guard.get(session_id)
            && Arc::strong_count(existing) == 1
        {
            guard.remove(session_id);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn notify_wakes_blocked_listener_immediately() {
        let hub = WakeupHub::new();
        let target = SessionId::parse("agy-waiter").unwrap();
        let notify = hub.notifier(&target);
        let notified = notify.notified();

        let hub_clone = hub.clone();
        let target_clone = target.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            hub_clone.notify(&target_clone);
        });

        tokio::time::timeout(Duration::from_secs(1), notified)
            .await
            .expect("listener should wake up on notify");

        drop(notify);
        hub.gc_if_unused(&target);
    }
}
