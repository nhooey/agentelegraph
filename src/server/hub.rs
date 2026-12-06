use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::core::SessionId;

#[derive(Debug)]
struct ActiveWaiter {
    generation: u64,
    cancel: CancellationToken,
}

#[derive(Debug, Default)]
struct HubState {
    notifiers: BTreeMap<SessionId, Arc<Notify>>,
    active_waiters: BTreeMap<SessionId, ActiveWaiter>,
    next_generation: u64,
}

/// RAII registration for a single active `wait_for_message` listener on a session.
///
/// Dropping the guard removes this waiter's entry (unless already superseded by a newer
/// waiter) and garbage-collects the session's `Notify` handle if no other clones remain.
#[derive(Debug)]
pub struct WaiterGuard {
    hub: WakeupHub,
    session_id: SessionId,
    generation: u64,
    notifier: Arc<Notify>,
    cancel: CancellationToken,
}

impl WaiterGuard {
    pub fn notifier(&self) -> &Arc<Notify> {
        &self.notifier
    }

    pub fn token(&self) -> &CancellationToken {
        &self.cancel
    }
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        let mut state = self
            .hub
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state
            .active_waiters
            .get(&self.session_id)
            .is_some_and(|entry| entry.generation == self.generation)
        {
            state.active_waiters.remove(&self.session_id);
        }
        if let Some(existing) = state.notifiers.get(&self.session_id)
            && Arc::ptr_eq(existing, &self.notifier)
            && Arc::strong_count(existing) == 2
        {
            state.notifiers.remove(&self.session_id);
        }
    }
}

/// In-process wakeup hub that immediately notifies blocked `wait_for_message`
/// listeners when a message is enqueued for their session and supersedes stale
/// waiters when a newer listener arrives for the same session.
#[derive(Debug, Default, Clone)]
pub struct WakeupHub {
    state: Arc<Mutex<HubState>>,
}

impl WakeupHub {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a new active waiter for `session_id`, cancelling any previously
    /// registered waiter for the same session.
    pub fn register_waiter(&self, session_id: &SessionId) -> WaiterGuard {
        let cancel = CancellationToken::new();
        let (generation, notifier, previous) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.next_generation = state.next_generation.wrapping_add(1);
            let generation = state.next_generation;
            let notifier = state
                .notifiers
                .entry(session_id.clone())
                .or_insert_with(|| Arc::new(Notify::new()))
                .clone();
            let previous = state.active_waiters.insert(
                session_id.clone(),
                ActiveWaiter {
                    generation,
                    cancel: cancel.clone(),
                },
            );
            (generation, notifier, previous)
        };

        if let Some(prev) = previous {
            prev.cancel.cancel();
        }

        WaiterGuard {
            hub: self.clone(),
            session_id: session_id.clone(),
            generation,
            notifier,
            cancel,
        }
    }

    /// Cancels the active waiter for `session_id`, if any, returning `true` if one was cancelled.
    pub fn cancel_waiter(&self, session_id: &SessionId) -> bool {
        let removed = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.active_waiters.remove(session_id)
        };
        if let Some(waiter) = removed {
            waiter.cancel.cancel();
            true
        } else {
            false
        }
    }

    /// Cancels all active waiters across all sessions, returning the number cancelled.
    pub fn cancel_all_waiters(&self) -> usize {
        let waiters: Vec<ActiveWaiter> = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut state.active_waiters)
                .into_values()
                .collect()
        };
        let count = waiters.len();
        for waiter in waiters {
            waiter.cancel.cancel();
        }
        count
    }

    /// Returns the `Notify` handle for `session_id`, creating one if absent.
    pub fn notifier(&self, session_id: &SessionId) -> Arc<Notify> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .notifiers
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
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = state.notifiers.get(session_id)
            && Arc::strong_count(existing) == 1
        {
            state.notifiers.remove(session_id);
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

    #[test]
    fn newer_waiter_cancels_previous_and_old_drop_preserves_new() {
        let hub = WakeupHub::new();
        let session = SessionId::parse("agy-session").unwrap();

        let first = hub.register_waiter(&session);
        assert!(!first.token().is_cancelled());

        let second = hub.register_waiter(&session);
        assert!(
            first.token().is_cancelled(),
            "first waiter must be cancelled when superseded"
        );
        assert!(
            !second.token().is_cancelled(),
            "second waiter must remain active"
        );

        // Dropping the superseded first waiter must not evict the second waiter.
        drop(first);
        {
            let state = hub
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(state.active_waiters.contains_key(&session));
            assert!(state.notifiers.contains_key(&session));
        }

        // Dropping the active second waiter cleans up both maps.
        drop(second);
        {
            let state = hub
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(!state.active_waiters.contains_key(&session));
            assert!(!state.notifiers.contains_key(&session));
        }
    }

    #[test]
    fn cancel_waiter_cancels_only_target_session_and_is_idempotent() {
        let hub = WakeupHub::new();
        let agy = SessionId::parse("agy-session").unwrap();
        let codex = SessionId::parse("codex-session").unwrap();
        let missing = SessionId::parse("no-waiter").unwrap();

        let agy_guard = hub.register_waiter(&agy);
        let codex_guard = hub.register_waiter(&codex);

        assert!(!hub.cancel_waiter(&missing));
        assert!(hub.cancel_waiter(&agy));
        assert!(!hub.cancel_waiter(&agy));
        assert!(agy_guard.token().is_cancelled());
        assert!(!codex_guard.token().is_cancelled());

        drop(agy_guard);
        drop(codex_guard);
    }

    #[test]
    fn cancel_all_waiters_cancels_every_active_session() {
        let hub = WakeupHub::new();
        let agy = SessionId::parse("agy-session").unwrap();
        let codex = SessionId::parse("codex-session").unwrap();

        assert_eq!(hub.cancel_all_waiters(), 0);

        let agy_guard = hub.register_waiter(&agy);
        let codex_guard = hub.register_waiter(&codex);

        assert_eq!(hub.cancel_all_waiters(), 2);
        assert_eq!(hub.cancel_all_waiters(), 0);
        assert!(agy_guard.token().is_cancelled());
        assert!(codex_guard.token().is_cancelled());

        drop(agy_guard);
        drop(codex_guard);
    }
}
