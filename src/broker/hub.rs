use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::core::{SessionId, normalize_optional_text};

#[derive(Debug)]
struct ActiveWaiter {
    generation: u64,
    owner_mcp_session_id: Option<String>,
    notify: Arc<Notify>,
    cancel: CancellationToken,
}

#[derive(Debug)]
struct ActiveReplyWaiter {
    id: u64,
    owner_mcp_session_id: Option<String>,
    expected_peer: SessionId,
    expected_thread_id: Option<String>,
    notify: Arc<Notify>,
    cancel: CancellationToken,
}

impl ActiveReplyWaiter {
    fn matches(&self, from_session: &SessionId, normalized_thread: Option<&str>) -> bool {
        !self.cancel.is_cancelled()
            && self.expected_peer == *from_session
            && self
                .expected_thread_id
                .as_deref()
                .is_none_or(|expected| normalized_thread == Some(expected))
    }
}

#[derive(Debug)]
struct DeliveryNotifierEntry {
    notify: Arc<Notify>,
    waiters: usize,
}

#[derive(Debug, Default)]
struct HubState {
    waiters: BTreeMap<SessionId, ActiveWaiter>,
    reply_waiters: BTreeMap<SessionId, Vec<ActiveReplyWaiter>>,
    delivery_notifiers: BTreeMap<SessionId, DeliveryNotifierEntry>,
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

/// RAII registration for a non-superseding scoped reply waiter belonging to a synchronous
/// `send_message(..., wait_reply_seconds)` call.
///
/// Dropping the guard removes only this reply waiter without disturbing any general
/// `wait_for_message` listener or sibling reply waiters on the same session.
#[derive(Debug)]
pub struct ReplyWaiterGuard {
    hub: WakeupHub,
    session_id: SessionId,
    id: u64,
    notifier: Arc<Notify>,
    cancel: CancellationToken,
}

impl ReplyWaiterGuard {
    pub fn notifier(&self) -> &Arc<Notify> {
        &self.notifier
    }

    pub fn token(&self) -> &CancellationToken {
        &self.cancel
    }
}

impl Drop for ReplyWaiterGuard {
    fn drop(&mut self) {
        let mut state = self
            .hub
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entries) = state.reply_waiters.get_mut(&self.session_id) {
            entries.retain(|entry| entry.id != self.id);
            if entries.is_empty() {
                state.reply_waiters.remove(&self.session_id);
            }
        }
    }
}

/// RAII subscription to a session's in-broker delivery handoff notifier.
///
/// Dropping the guard decrements the session's active subscriber count and removes
/// the map entry once the last subscriber finishes.
#[derive(Debug)]
pub struct DeliveryGuard {
    hub: WakeupHub,
    session_id: SessionId,
    notify: Arc<Notify>,
}

impl DeliveryGuard {
    /// Returns a borrowed reference to the underlying [`Notify`].
    pub fn notifier(&self) -> &Arc<Notify> {
        &self.notify
    }

    /// Returns a cloned owned [`Arc<Notify>`] suitable for [`Notify::notified_owned`].
    pub fn notifier_owned(&self) -> Arc<Notify> {
        Arc::clone(&self.notify)
    }
}

impl Drop for DeliveryGuard {
    fn drop(&mut self) {
        let mut state = self
            .hub
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = state.delivery_notifiers.get_mut(&self.session_id) {
            entry.waiters = entry.waiters.saturating_sub(1);
            if entry.waiters == 0 {
                state.delivery_notifiers.remove(&self.session_id);
            }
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
        self.register_waiter_with_owner(session_id, None)
    }

    /// Registers a new active waiter for `session_id` tagged with an optional owning
    /// `Mcp-Session-Id`, cancelling any previously registered waiter for the same session.
    pub fn register_waiter_with_owner(
        &self,
        session_id: &SessionId,
        owner_mcp_session_id: Option<String>,
    ) -> WaiterGuard {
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
                    owner_mcp_session_id,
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

    /// Registers a non-superseding scoped reply waiter for `sender` awaiting a reply from
    /// `expected_peer` (optionally scoped to `expected_thread_id`).
    ///
    /// Unlike [`Self::register_waiter`], this never cancels or replaces an active general
    /// `wait_for_message` listener on `sender`.
    pub fn register_reply_waiter(
        &self,
        sender: &SessionId,
        expected_peer: &SessionId,
        expected_thread_id: Option<&str>,
    ) -> ReplyWaiterGuard {
        self.register_reply_waiter_with_owner(sender, expected_peer, expected_thread_id, None)
    }

    /// Registers a non-superseding scoped reply waiter for `sender` tagged with an optional
    /// owning `Mcp-Session-Id`.
    pub fn register_reply_waiter_with_owner(
        &self,
        sender: &SessionId,
        expected_peer: &SessionId,
        expected_thread_id: Option<&str>,
        owner_mcp_session_id: Option<String>,
    ) -> ReplyWaiterGuard {
        let notifier = Arc::new(Notify::new());
        let cancel = CancellationToken::new();
        let normalized_thread = normalize_optional_text(expected_thread_id);
        let id = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.next_generation = state.next_generation.wrapping_add(1);
            let id = state.next_generation;
            state
                .reply_waiters
                .entry(sender.clone())
                .or_default()
                .push(ActiveReplyWaiter {
                    id,
                    owner_mcp_session_id,
                    expected_peer: expected_peer.clone(),
                    expected_thread_id: normalized_thread,
                    notify: Arc::clone(&notifier),
                    cancel: cancel.clone(),
                });
            id
        };

        ReplyWaiterGuard {
            hub: self.clone(),
            session_id: sender.clone(),
            id,
            notifier,
            cancel,
        }
    }

    /// Wakes any active scoped reply waiters on `to_session` expecting a reply from
    /// `from_session` on `thread_id`, returning `true` if at least one reply waiter was woken.
    pub fn notify_reply_waiters(
        &self,
        to_session: &SessionId,
        from_session: &SessionId,
        thread_id: Option<&str>,
    ) -> bool {
        let normalized_thread = normalize_optional_text(thread_id);
        let notifiers: Vec<Arc<Notify>> = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state
                .reply_waiters
                .get(to_session)
                .map(|entries| {
                    entries
                        .iter()
                        .filter(|entry| entry.matches(from_session, normalized_thread.as_deref()))
                        .map(|entry| Arc::clone(&entry.notify))
                        .collect()
                })
                .unwrap_or_default()
        };
        let woke = !notifiers.is_empty();
        for notifier in notifiers {
            notifier.notify_waiters();
        }
        woke
    }

    /// Cancels the active waiter and any scoped reply waiters for `session_id`,
    /// returning `true` if at least one was cancelled.
    pub fn cancel_waiter(&self, session_id: &SessionId) -> bool {
        let (removed_waiter, removed_reply_waiters) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                state.waiters.remove(session_id),
                state.reply_waiters.remove(session_id).unwrap_or_default(),
            )
        };
        let mut cancelled = false;
        if let Some(waiter) = removed_waiter {
            waiter.cancel.cancel();
            cancelled = true;
        }
        for reply_waiter in removed_reply_waiters {
            reply_waiter.cancel.cancel();
            cancelled = true;
        }
        cancelled
    }

    /// Cancels any active waiter or scoped reply waiters for `session_id` that are owned by
    /// `mcp_session_id`, leaving waiters owned by other connections untouched.
    pub fn cancel_waiter_if_owner(&self, session_id: &SessionId, mcp_session_id: &str) -> bool {
        let (removed_waiter, removed_reply_waiters) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let removed_waiter = if state
                .waiters
                .get(session_id)
                .is_some_and(|w| w.owner_mcp_session_id.as_deref() == Some(mcp_session_id))
            {
                state.waiters.remove(session_id)
            } else {
                None
            };
            let mut removed_replies = Vec::new();
            if let Some(entries) = state.reply_waiters.get_mut(session_id) {
                let mut i = 0;
                while i < entries.len() {
                    if entries[i].owner_mcp_session_id.as_deref() == Some(mcp_session_id) {
                        removed_replies.push(entries.remove(i));
                    } else {
                        i += 1;
                    }
                }
                if entries.is_empty() {
                    state.reply_waiters.remove(session_id);
                }
            }
            (removed_waiter, removed_replies)
        };
        let mut cancelled = false;
        if let Some(waiter) = removed_waiter {
            waiter.cancel.cancel();
            cancelled = true;
        }
        for reply_waiter in removed_reply_waiters {
            reply_waiter.cancel.cancel();
            cancelled = true;
        }
        cancelled
    }

    /// Cancels all active waiters and scoped reply waiters across all sessions,
    /// returning the number cancelled.
    pub fn cancel_all_waiters(&self) -> usize {
        let (waiters, reply_waiters): (Vec<ActiveWaiter>, Vec<ActiveReplyWaiter>) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let waiters = std::mem::take(&mut state.waiters).into_values().collect();
            let reply_waiters = std::mem::take(&mut state.reply_waiters)
                .into_values()
                .flatten()
                .collect();
            (waiters, reply_waiters)
        };
        let count = waiters.len() + reply_waiters.len();
        for waiter in waiters {
            waiter.cancel.cancel();
        }
        for reply_waiter in reply_waiters {
            reply_waiter.cancel.cancel();
        }
        count
    }

    /// Returns `true` when `session_id` currently has an active parked `wait_for_message`
    /// listener or scoped `wait_reply_seconds` reply waiter.
    pub fn has_active_waiter(&self, session_id: &SessionId) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.waiters.contains_key(session_id)
            || state
                .reply_waiters
                .get(session_id)
                .is_some_and(|entries| entries.iter().any(|entry| !entry.cancel.is_cancelled()))
    }

    /// Returns the number of currently parked `wait_for_message` listeners across all sessions.
    pub fn active_waiter_count(&self) -> usize {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.waiters.len()
    }

    /// Returns a snapshot of all session IDs currently holding an active parked
    /// `wait_for_message` listener or scoped `wait_reply_seconds` reply waiter.
    pub fn active_waiter_ids(&self) -> BTreeSet<SessionId> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut ids: BTreeSet<SessionId> = state.waiters.keys().cloned().collect();
        for (session_id, entries) in &state.reply_waiters {
            if entries.iter().any(|entry| !entry.cancel.is_cancelled()) {
                ids.insert(session_id.clone());
            }
        }
        ids
    }

    /// Returns `true` when `to_session` currently has a non-cancelled parked `wait`
    /// listener or a non-cancelled scoped reply waiter matching `(from_session, thread_id)`.
    pub fn has_matching_waiter(
        &self,
        to_session: &SessionId,
        from_session: &SessionId,
        thread_id: Option<&str>,
    ) -> bool {
        let normalized_thread = normalize_optional_text(thread_id);
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let has_general = state
            .waiters
            .get(to_session)
            .is_some_and(|waiter| !waiter.cancel.is_cancelled());
        if has_general {
            return true;
        }
        state.reply_waiters.get(to_session).is_some_and(|entries| {
            entries
                .iter()
                .any(|entry| entry.matches(from_session, normalized_thread.as_deref()))
        })
    }

    /// Subscribes to delivery handoff notifications for `session_id`, returning an RAII
    /// [`DeliveryGuard`] that cleans up the entry when the last subscriber drops.
    #[must_use]
    pub fn subscribe_delivery(&self, session_id: &SessionId) -> DeliveryGuard {
        let notify = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = state
                .delivery_notifiers
                .entry(session_id.clone())
                .or_insert_with(|| DeliveryNotifierEntry {
                    notify: Arc::new(Notify::new()),
                    waiters: 0,
                });
            entry.waiters = entry.waiters.saturating_add(1);
            Arc::clone(&entry.notify)
        };
        DeliveryGuard {
            hub: self.clone(),
            session_id: session_id.clone(),
            notify,
        }
    }

    /// Notifies any active in-broker send handoff subscribers waiting on `session_id`
    /// that one or more messages have been committed as `delivered`.
    pub fn notify_delivery(&self, session_id: &SessionId) {
        let notifier = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state
                .delivery_notifiers
                .get(session_id)
                .map(|entry| Arc::clone(&entry.notify))
        };
        if let Some(notifier) = notifier {
            notifier.notify_waiters();
        }
    }

    /// Wakes the active waiter for `session_id`, if a non-cancelled one is currently parked,
    /// returning `true` if a waiter was woken.
    pub fn notify(&self, session_id: &SessionId) -> bool {
        let notifier = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state
                .waiters
                .get(session_id)
                .filter(|waiter| !waiter.cancel.is_cancelled())
                .map(|waiter| Arc::clone(&waiter.notify))
        };
        if let Some(notifier) = notifier {
            notifier.notify_waiters();
            true
        } else {
            false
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

        assert_eq!(
            hub.active_waiter_ids(),
            BTreeSet::from([agy.clone(), codex.clone()])
        );
        assert_eq!(hub.cancel_all_waiters(), 2);
        assert!(hub.active_waiter_ids().is_empty());
        assert_eq!(hub.cancel_all_waiters(), 0);
        assert!(agy_guard.token().is_cancelled());
        assert!(codex_guard.token().is_cancelled());

        drop(agy_guard);
        drop(codex_guard);
    }

    #[tokio::test]
    async fn reply_waiter_does_not_supersede_general_waiter_and_routes_by_peer_and_thread() {
        let hub = WakeupHub::new();
        let sender = SessionId::parse("sender").unwrap();
        let peer_a = SessionId::parse("peer-a").unwrap();
        let peer_b = SessionId::parse("peer-b").unwrap();

        let general = hub.register_waiter(&sender);
        let reply_a_t1 = hub.register_reply_waiter(&sender, &peer_a, Some("t1"));
        let reply_b_any = hub.register_reply_waiter(&sender, &peer_b, None);

        assert!(
            !general.token().is_cancelled(),
            "registering scoped reply waiters must never supersede general waiter"
        );
        assert!(hub.has_active_waiter(&sender));
        assert_eq!(hub.active_waiter_count(), 1);

        // Wrong thread from peer_a does not match reply_a_t1.
        assert!(!hub.notify_reply_waiters(&sender, &peer_a, Some("t2")));
        assert!(!hub.notify_reply_waiters(&sender, &peer_a, None));

        // Matching peer_a + thread t1 wakes reply_a_t1.
        {
            let notified_a = reply_a_t1.notifier().notified();
            tokio::pin!(notified_a);
            notified_a.as_mut().enable();
            assert!(hub.notify_reply_waiters(&sender, &peer_a, Some("t1")));
            tokio::time::timeout(Duration::from_millis(200), notified_a)
                .await
                .expect("matching reply waiter must wake");
        }

        // Wildcard thread (None) matches any thread from peer_b.
        {
            let notified_b = reply_b_any.notifier().notified();
            tokio::pin!(notified_b);
            notified_b.as_mut().enable();
            assert!(hub.notify_reply_waiters(&sender, &peer_b, Some("any-thread")));
            tokio::time::timeout(Duration::from_millis(200), notified_b)
                .await
                .expect("unthreaded reply waiter must wake for any thread");
        }

        // Dropping reply guards leaves the general waiter intact.
        drop(reply_a_t1);
        drop(reply_b_any);
        assert!(hub.has_active_waiter(&sender));
        assert!(!general.token().is_cancelled());
        {
            let state = hub
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(state.reply_waiters.is_empty());
        }

        // cancel_all_waiters cancels both general and scoped reply waiters.
        let reply_after = hub.register_reply_waiter(&sender, &peer_a, None);
        assert_eq!(hub.active_waiter_ids(), BTreeSet::from([sender.clone()]));
        assert_eq!(hub.cancel_all_waiters(), 2);
        assert!(hub.active_waiter_ids().is_empty());
        assert!(general.token().is_cancelled());
        assert!(reply_after.token().is_cancelled());
        drop(general);
        drop(reply_after);
    }

    #[test]
    fn reply_waiters_count_in_active_waiters_and_cancel_if_owner_is_scoped() {
        let hub = WakeupHub::new();
        let sender = SessionId::parse("sender-only-reply").unwrap();
        let peer = SessionId::parse("peer-a").unwrap();

        let reply_guard = hub.register_reply_waiter_with_owner(
            &sender,
            &peer,
            Some("t1"),
            Some("mcp-reply".to_owned()),
        );
        assert!(hub.has_active_waiter(&sender));
        assert_eq!(hub.active_waiter_ids(), BTreeSet::from([sender.clone()]));

        // Stale owner cannot cancel the active reply waiter.
        assert!(!hub.cancel_waiter_if_owner(&sender, "mcp-stale"));
        assert!(!reply_guard.token().is_cancelled());
        assert!(hub.has_active_waiter(&sender));

        // Matching owner cancels only its own reply waiter.
        assert!(hub.cancel_waiter_if_owner(&sender, "mcp-reply"));
        assert!(reply_guard.token().is_cancelled());
        assert!(!hub.has_active_waiter(&sender));
        assert!(hub.active_waiter_ids().is_empty());
        drop(reply_guard);

        // Same owner scoping for general wait_for_message listeners.
        let waiter = hub.register_waiter_with_owner(&sender, Some("mcp-live".to_owned()));
        assert!(!hub.cancel_waiter_if_owner(&sender, "mcp-stale"));
        assert!(!waiter.token().is_cancelled());
        assert!(hub.cancel_waiter_if_owner(&sender, "mcp-live"));
        assert!(waiter.token().is_cancelled());
        drop(waiter);
    }

    #[tokio::test]
    async fn delivery_notifier_wakes_multiple_subscribers_and_cleans_up_on_drop() {
        let hub = WakeupHub::new();
        let target = SessionId::parse("peer-delivery").unwrap();

        // Notifying without subscribers must not leak an entry.
        hub.notify_delivery(&target);
        {
            let state = hub
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(state.delivery_notifiers.is_empty());
        }

        let sub1 = hub.subscribe_delivery(&target);
        let sub2 = hub.subscribe_delivery(&target);
        let mut n1 = Box::pin(sub1.notifier_owned().notified_owned());
        let mut n2 = Box::pin(sub2.notifier_owned().notified_owned());
        n1.as_mut().enable();
        n2.as_mut().enable();

        hub.notify_delivery(&target);

        tokio::time::timeout(Duration::from_millis(200), n1)
            .await
            .expect("first delivery subscriber must wake");
        tokio::time::timeout(Duration::from_millis(200), n2)
            .await
            .expect("second delivery subscriber must wake");

        // Dropping one subscriber keeps the entry alive until the final subscriber drops.
        drop(sub1);
        {
            let state = hub
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert_eq!(
                state.delivery_notifiers.get(&target).map(|e| e.waiters),
                Some(1)
            );
        }
        drop(sub2);
        {
            let state = hub
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(state.delivery_notifiers.is_empty());
        }
    }

    #[test]
    fn notify_and_has_matching_waiter_respect_cancellation_and_reply_scope() {
        let hub = WakeupHub::new();
        let receiver = SessionId::parse("receiver").unwrap();
        let peer_a = SessionId::parse("peer-a").unwrap();
        let peer_b = SessionId::parse("peer-b").unwrap();

        assert!(!hub.notify(&receiver));
        assert!(!hub.has_matching_waiter(&receiver, &peer_a, Some("t1")));

        // Scoped reply waiter matches only its expected peer and thread.
        let reply = hub.register_reply_waiter(&receiver, &peer_a, Some("t1"));
        assert!(hub.has_matching_waiter(&receiver, &peer_a, Some("t1")));
        assert!(!hub.has_matching_waiter(&receiver, &peer_a, Some("t2")));
        assert!(!hub.has_matching_waiter(&receiver, &peer_b, Some("t1")));
        assert!(!hub.notify(&receiver));

        reply.token().cancel();
        assert!(!hub.has_matching_waiter(&receiver, &peer_a, Some("t1")));
        drop(reply);

        // General waiter matches any sender/thread until cancelled.
        let general = hub.register_waiter(&receiver);
        assert!(hub.has_matching_waiter(&receiver, &peer_b, None));
        assert!(hub.notify(&receiver));

        general.token().cancel();
        assert!(!hub.has_matching_waiter(&receiver, &peer_b, None));
        assert!(!hub.notify(&receiver));
        drop(general);
    }
}
