use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::core::SessionId;

#[derive(Debug)]
struct ActiveWaiter {
    generation: u64,
    notify: Arc<Notify>,
    cancel: CancellationToken,
}

#[derive(Debug, Default)]
struct HubState {
    waiters: BTreeMap<SessionId, ActiveWaiter>,
    next_generation: u64,
}

/// RAII registration for a single active `wait_for_message` listener on a session.
///
/// Dropping the guard removes this waiter's entry unless already superseded by a newer waiter.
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
            .waiters
            .get(&self.session_id)
            .is_some_and(|entry| entry.generation == self.generation)
        {
            state.waiters.remove(&self.session_id);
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
        let notifier = Arc::new(Notify::new());
        let cancel = CancellationToken::new();
        let (generation, previous) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.next_generation = state.next_generation.wrapping_add(1);
            let generation = state.next_generation;
            let previous = state.waiters.insert(
                session_id.clone(),
                ActiveWaiter {
                    generation,
                    notify: Arc::clone(&notifier),
                    cancel: cancel.clone(),
                },
            );
            (generation, previous)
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
            state.waiters.remove(session_id)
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
            std::mem::take(&mut state.waiters).into_values().collect()
        };
        let count = waiters.len();
        for waiter in waiters {
            waiter.cancel.cancel();
        }
        count
    }

    /// Returns `true` when `session_id` currently has an active parked `wait_for_message` listener.
    pub fn has_active_waiter(&self, session_id: &SessionId) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.waiters.contains_key(session_id)
    }

    /// Returns the number of currently parked `wait_for_message` listeners across all sessions.
    pub fn active_waiter_count(&self) -> usize {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.waiters.len()
    }

    /// Wakes the active waiter for `session_id`, if one is currently parked.
    pub fn notify(&self, session_id: &SessionId) {
        let notifier = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state
                .waiters
                .get(session_id)
                .map(|waiter| Arc::clone(&waiter.notify))
        };
        if let Some(notifier) = notifier {
            notifier.notify_waiters();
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
        let waiter = hub.register_waiter(&target);
        let notified = waiter.notifier().notified();

        let hub_clone = hub.clone();
        let target_clone = target.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            hub_clone.notify(&target_clone);
        });

        tokio::time::timeout(Duration::from_secs(1), notified)
            .await
            .expect("listener should wake up on notify");

        drop(waiter);
        let state = hub
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(state.waiters.is_empty());
    }

    #[test]
    fn notify_without_active_waiter_does_not_insert_entry() {
        let hub = WakeupHub::new();
        let session = SessionId::parse("claude-push-only").unwrap();

        hub.notify(&session);

        let state = hub
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(state.waiters.is_empty());
    }

    #[tokio::test]
    async fn concurrent_notify_and_guard_drop_leaves_waiters_empty() {
        let hub = WakeupHub::new();
        let session = SessionId::parse("agy-race").unwrap();

        let mut handles = Vec::new();
        for _ in 0..8 {
            let hub_notify = hub.clone();
            let session_notify = session.clone();
            handles.push(tokio::spawn(async move {
                for _ in 0..200 {
                    hub_notify.notify(&session_notify);
                    tokio::task::yield_now().await;
                }
            }));

            let hub_wait = hub.clone();
            let session_wait = session.clone();
            handles.push(tokio::spawn(async move {
                for _ in 0..200 {
                    let guard = hub_wait.register_waiter(&session_wait);
                    tokio::task::yield_now().await;
                    drop(guard);
                }
            }));
        }

        for handle in handles {
            handle.await.unwrap();
        }

        let state = hub
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(state.waiters.is_empty());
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
            assert!(state.waiters.contains_key(&session));
        }

        // Dropping the active second waiter cleans up the map.
        drop(second);
        {
            let state = hub
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(!state.waiters.contains_key(&session));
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
