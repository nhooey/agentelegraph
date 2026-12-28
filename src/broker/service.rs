//! `BrokerService` struct definition, constructors, health metrics, session listing, and shared helpers.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};

use rmcp::service::{Peer, RoleServer};
use tokio::sync::{Mutex, Notify};
use tokio_util::sync::CancellationToken;

use crate::channels::{PushChannelRegistry, PushDriver, PushDriverKind};
use crate::config::{MessagesConfig, PolicyConfig, SessionsConfig};
use crate::core::{
    BROKER_SYSTEM_SESSION_ID, ClientVendor, DeliveryState, DisplayFormat, DomainError, Harness,
    MAX_QUERY_LIMIT, MessageFilter, NodeId, OutboxId, ProgrammaticRenderPolicy, Query,
    QueryResponse, QueryView, RedeliveryPolicy, RoleBindings, SessionId, SummaryGroupBy,
};
use crate::storage::{BrokerStore, StorageError, StorageQueryContext, StoredMcpSession};

use super::clock::Clock;
use super::federation_config::ResolvedFederationConfig;
use super::hub::WakeupHub;
use super::identities::ResolvedStaticIdentity;
use super::options::BrokerOptions;
use super::wake::{ProcessWakeExecutor, WakeDispatchStatus, WakeDispatcher, WakeReadinessProbe};

/// Typed errors produced by broker operations.
#[derive(Debug, thiserror::Error)]
pub enum BrokerError {
    #[error(transparent)]
    Domain(#[from] DomainError),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error("invalid timeout_seconds ({value}): must be -1 or >= 0")]
    InvalidTimeout { value: i64 },
    #[error("{}", format_unknown_target_with_peers(target, active_sessions))]
    UnknownTargetSession {
        target: SessionId,
        active_sessions: Vec<SessionId>,
    },
}

fn format_unknown_target_with_peers(target: &SessionId, active_sessions: &[SessionId]) -> String {
    if active_sessions.is_empty() {
        format!("target session \"{target}\" is not registered; no active sessions are registered")
    } else {
        let peers = active_sessions
            .iter()
            .map(|id| format!("\"{id}\""))
            .collect::<Vec<_>>()
            .join(", ");
        format!("target session \"{target}\" is not registered; active sessions: {peers}")
    }
}

/// Snapshot of live broker health counters reported by `/healthz`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HealthMetrics {
    pub active_sessions: usize,
    pub pending_messages: usize,
    pub channel_subscribers: usize,
    pub mcp_tools_listed_count: u64,
}

#[derive(Debug, Default)]
struct FederationInFlightState {
    /// Outbox IDs currently claimed by the background push forwarder and in flight over HTTP.
    push_in_flight: BTreeSet<OutboxId>,
    /// Relay outbox IDs handed out to a peer via `POST /federation/pull` that have not yet been
    /// acknowledged via `POST /federation/pull/ack` (or cancelled).
    relay_pulled_unacked: BTreeMap<OutboxId, NodeId>,
}

/// Shared non-async tracker synchronizing in-flight forwarder push attempts and unacknowledged
/// relay pulls with concurrent `revoke` operations (never held across `.await`).
#[derive(Debug, Clone, Default)]
pub(super) struct FederationInFlightTracker {
    state: Arc<StdMutex<FederationInFlightState>>,
}

/// RAII drop guard removing an outbox ID from `push_in_flight` once delivery persistence finishes
/// or the forwarder task is cancelled.
#[derive(Debug)]
pub(super) struct OutboxInFlightGuard {
    tracker: FederationInFlightTracker,
    outbox_id: OutboxId,
}

impl Drop for OutboxInFlightGuard {
    fn drop(&mut self) {
        let mut guard = self
            .tracker
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.push_in_flight.remove(&self.outbox_id);
    }
}

/// Shared broker service coordinating storage, in-process wakeups, and multi-driver push channels.
///
/// # Storage locking invariants (Design It Twice)
///
/// `store` wraps `Box<dyn BrokerStore>` in a `tokio::sync::Mutex` and executes synchronous
/// `rusqlite` calls inside strictly scoped non-awaiting blocks:
///
/// - **Never `.await` while holding `self.store.lock()`:** every critical section computes its
///   storage read/write and drops the guard before any channel push, timer, or wakeup `.await`.
/// - **Why documented loopback acceptance over `spawn_blocking` or a dedicated SQLite actor:**
///   `agentelegraph` is a single-host loopback daemon serving a small number of local interactive
///   AI coding agent sessions over WAL-mode SQLite (`journal_mode = WAL`, configurable `synchronous`)
///   with indexed sub-millisecond queries. Wrapping each call in `tokio::task::spawn_blocking`
///   would require `'static` cloning of inputs and `WakeupHub`/`PushChannelRegistry`/`CancellationToken`
///   state or splitting atomic check-and-act sequences (`register` + `list_sessions`,
///   `send_filtered_message` guard + enqueue, `wait_for_message` cancellation + `drain_unread`).
///   A dedicated SQLite actor thread would add a command enum, oneshot allocations, and thread
///   shutdown lifecycle to every `BrokerService::new` and `InMemoryStore` test without improving
///   tail latency at local-loopback concurrency. `tokio::sync::Mutex` yields contending tasks to
///   the runtime without lock poisoning while preserving atomic composite store operations.
/// - **Revisit trigger:** if the broker is ever deployed for high-concurrency multi-host traffic
///   or multi-millisecond analytical queries, move `Box<dyn BrokerStore>` behind a dedicated
///   SQLite actor thread with a bounded command channel.
#[derive(Clone)]
pub struct BrokerService {
    pub(super) store: Arc<Mutex<Box<dyn BrokerStore>>>,
    pub(super) hub: WakeupHub,
    pub(super) channels: PushChannelRegistry,
    pub(super) sessions_config: SessionsConfig,
    pub(super) messages_config: MessagesConfig,
    pub(super) static_identities: Arc<BTreeMap<SessionId, ResolvedStaticIdentity>>,
    pub(super) identity_roles: Arc<RoleBindings>,
    pub(super) policy: Arc<PolicyConfig>,
    pub(super) federation: Option<Arc<ResolvedFederationConfig>>,
    pub(super) display: DisplayFormat,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) antigravity_user_markdown_safe: bool,
    pub(super) timing_dir: Option<PathBuf>,
    pub(super) mcp_tools_listed_count: Arc<AtomicU64>,
    pub(super) shutdown_token: CancellationToken,
    pub(super) wake_dispatcher: WakeDispatcher,
    pub(super) federation_outbox_notify: Arc<Notify>,
    pub(super) federation_in_flight: FederationInFlightTracker,
}

struct BrokerWakeProbe {
    store: Arc<Mutex<Box<dyn BrokerStore>>>,
    hub: WakeupHub,
    channels: PushChannelRegistry,
    clock: Arc<dyn Clock>,
    ttl_seconds: u64,
}

impl fmt::Debug for BrokerWakeProbe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BrokerWakeProbe").finish_non_exhaustive()
    }
}

impl WakeReadinessProbe for BrokerWakeProbe {
    fn has_pending_messages(
        &self,
        session_id: SessionId,
    ) -> Pin<Box<dyn Future<Output = bool> + Send>> {
        let store = Arc::clone(&self.store);
        let clock = Arc::clone(&self.clock);
        let ttl_seconds = self.ttl_seconds;
        Box::pin(async move {
            let Ok(now) = clock.now_ms() else {
                return false;
            };
            let ctx = StorageQueryContext::new(now, ttl_seconds);
            let pending_query = Query {
                view: QueryView::Messages,
                messages: Some(MessageFilter {
                    to_session: Some(session_id.as_str().to_owned()),
                    state: vec![DeliveryState::Pending],
                    ..MessageFilter::default()
                }),
                limit: Some(MAX_QUERY_LIMIT),
                include_body: false,
                ..Query::default()
            };
            let store_guard = store.lock().await;
            match store_guard.query(&pending_query, &ctx) {
                Ok(QueryResponse::Messages(rows)) => rows.iter().any(|row| {
                    row.to_session == session_id
                        && row.from_session.as_str() != BROKER_SYSTEM_SESSION_ID
                }),
                Ok(
                    QueryResponse::Sessions(_)
                    | QueryResponse::Threads(_)
                    | QueryResponse::Summary(_),
                )
                | Err(_) => false,
            }
        })
    }

    fn has_active_listener(&self, session_id: &SessionId) -> bool {
        self.hub.has_active_waiter(session_id) || self.channels.has_subscriber(session_id)
    }

    fn now_ms(&self) -> Option<crate::core::TimestampMs> {
        self.clock.now_ms().ok()
    }
}

impl BrokerService {
    /// Constructs a [`BrokerService`] from a backing [`BrokerStore`] and consolidated [`BrokerOptions`].
    pub fn with_options(store: Box<dyn BrokerStore>, options: BrokerOptions) -> Self {
        let BrokerOptions {
            sessions_config,
            messages_config,
            display,
            clock,
            timing_dir,
            antigravity_user_markdown_safe,
            static_identities,
            policy,
            federation,
            wake_executor,
            wake_endpoint,
            shutdown_token,
        } = options;
        let identity_roles: RoleBindings = static_identities
            .iter()
            .filter(|(_, identity)| !identity.roles.is_empty())
            .map(|(session_id, identity)| (session_id.clone(), identity.roles.clone()))
            .collect();
        let all_secret_env_vars: BTreeSet<String> = static_identities
            .values()
            .filter_map(|identity| identity.secret_env.clone())
            .chain(
                federation
                    .iter()
                    .flat_map(|cfg| cfg.peers.values())
                    .filter_map(|peer| peer.secret_env.clone()),
            )
            .collect();
        let store = Arc::new(Mutex::new(store));
        let hub = WakeupHub::new();
        let channels = PushChannelRegistry::with_display_format(display.clone());
        let shutdown_token = shutdown_token.unwrap_or_default();
        let probe: Arc<dyn WakeReadinessProbe> = Arc::new(BrokerWakeProbe {
            store: Arc::clone(&store),
            hub: hub.clone(),
            channels: channels.clone(),
            clock: Arc::clone(&clock),
            ttl_seconds: sessions_config.ttl_seconds,
        });
        let wake_dispatcher = WakeDispatcher::with_context(
            wake_executor.unwrap_or_else(|| Arc::new(ProcessWakeExecutor)),
            wake_endpoint,
            all_secret_env_vars,
            Some(probe),
            shutdown_token.clone(),
        );
        Self {
            store,
            hub,
            channels,
            sessions_config,
            messages_config,
            static_identities: Arc::new(static_identities),
            identity_roles: Arc::new(identity_roles),
            policy: Arc::new(policy),
            federation: federation.map(Arc::new),
            display,
            clock,
            antigravity_user_markdown_safe,
            timing_dir,
            mcp_tools_listed_count: Arc::new(AtomicU64::new(0)),
            shutdown_token,
            wake_dispatcher,
            federation_outbox_notify: Arc::new(Notify::new()),
            federation_in_flight: FederationInFlightTracker::default(),
        }
    }

    pub fn new(
        store: Box<dyn BrokerStore>,
        sessions_config: SessionsConfig,
        display_format: DisplayFormat,
    ) -> Self {
        Self::with_options(store, BrokerOptions::new(sessions_config, display_format))
    }

    pub fn with_display_format(
        store: Box<dyn BrokerStore>,
        sessions_config: SessionsConfig,
        display_format: DisplayFormat,
    ) -> Self {
        Self::new(store, sessions_config, display_format)
    }

    /// Increments and returns the monotonic count of completed MCP `tools/list` requests.
    pub fn record_mcp_tools_listed(&self) -> u64 {
        self.mcp_tools_listed_count
            .fetch_add(1, Ordering::AcqRel)
            .saturating_add(1)
    }

    /// Returns the monotonic count of completed MCP `tools/list` requests.
    #[must_use]
    pub fn mcp_tools_listed_count(&self) -> u64 {
        self.mcp_tools_listed_count.load(Ordering::Acquire)
    }

    /// Overrides the directory used to look up and consume prompt-submit registration timestamps.
    #[must_use]
    pub fn with_timing_dir(mut self, timing_dir: Option<PathBuf>) -> Self {
        self.timing_dir = timing_dir;
        self
    }

    /// Configures whether the local Antigravity CLI supports inline `metadata.user_markdown`
    /// without protobuf scrubbing panics (`agy >= 1.5.29`).
    ///
    /// When `false` and `display.programmatic_render` is `Auto`, Antigravity tool responses
    /// fall back to `echo_rendered: true` with `rendered` populated so cards display reliably
    /// across both `mcp-proxy` and direct HTTP transports.
    #[must_use]
    pub const fn with_antigravity_user_markdown_safe(mut self, safe: bool) -> Self {
        self.antigravity_user_markdown_safe = safe;
        self
    }

    /// Returns the effective [`PolicyConfig`] enforced on outbound sends.
    pub fn policy(&self) -> &PolicyConfig {
        &self.policy
    }

    /// Returns the startup-resolved federation configuration when federation is enabled,
    /// or `None` in single-host mode (`federation.mode == disabled`).
    #[must_use]
    pub fn federation(&self) -> Option<&ResolvedFederationConfig> {
        self.federation.as_deref()
    }

    /// Returns this broker's local [`NodeId`] when federation is enabled, or `None` in
    /// single-host mode.
    #[must_use]
    pub fn local_node(&self) -> Option<&NodeId> {
        self.federation.as_ref().map(|cfg| &cfg.local_node)
    }

    /// Returns the effective [`MessagesConfig`] governing acknowledgment leases and redelivery.
    pub const fn messages_config(&self) -> &MessagesConfig {
        &self.messages_config
    }

    /// Marks `outbox_id` as in flight for an outbound HTTP push attempt and returns an RAII guard
    /// that clears it upon completion or task cancellation.
    pub(super) fn mark_outbox_push_in_flight(&self, outbox_id: OutboxId) -> OutboxInFlightGuard {
        let mut guard = self
            .federation_in_flight
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.push_in_flight.insert(outbox_id);
        drop(guard);
        OutboxInFlightGuard {
            tracker: self.federation_in_flight.clone(),
            outbox_id,
        }
    }

    /// Snapshots all outbox IDs currently in flight via the outbound push forwarder.
    pub(super) fn snapshot_push_in_flight(&self) -> BTreeSet<OutboxId> {
        let guard = self
            .federation_in_flight
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.push_in_flight.clone()
    }

    /// Records relay outbox IDs handed to `target_node` via `POST /federation/pull` until acked.
    pub(super) fn record_relay_pulled(
        &self,
        target_node: &NodeId,
        ids: impl IntoIterator<Item = OutboxId>,
    ) {
        let mut guard = self
            .federation_in_flight
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for id in ids {
            guard.relay_pulled_unacked.insert(id, target_node.clone());
        }
    }

    /// Clears pulled-unacked tracking for `ids` acknowledged by `target_node`.
    pub(super) fn clear_relay_pulled(&self, target_node: &NodeId, ids: &[OutboxId]) {
        let mut guard = self
            .federation_in_flight
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for id in ids {
            if guard.relay_pulled_unacked.get(id) == Some(target_node) {
                guard.relay_pulled_unacked.remove(id);
            }
        }
    }

    /// Clears a single cancelled relay outbox ID from pulled-unacked tracking.
    pub(super) fn clear_relay_pulled_id(&self, id: OutboxId) {
        let mut guard = self
            .federation_in_flight
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.relay_pulled_unacked.remove(&id);
    }

    /// Snapshots all relay outbox IDs that may already be in flight (either pushed over HTTP or
    /// handed out via an unacknowledged `POST /federation/pull`).
    pub(super) fn snapshot_relay_live_outbox_ids(&self) -> BTreeSet<OutboxId> {
        let guard = self
            .federation_in_flight
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard
            .push_in_flight
            .iter()
            .copied()
            .chain(guard.relay_pulled_unacked.keys().copied())
            .collect()
    }

    /// Projects the configured [`RedeliveryPolicy`] passed into storage drain operations.
    pub(super) const fn redelivery_policy(&self) -> RedeliveryPolicy {
        if self.messages_config.redeliver_on_ack_timeout {
            RedeliveryPolicy::enabled(self.messages_config.max_delivery_attempts)
        } else {
            RedeliveryPolicy::DISABLED
        }
    }

    /// Returns the effective [`DisplayFormat`] configured on this broker.
    pub const fn display_format(&self) -> &DisplayFormat {
        &self.display
    }

    /// Returns the [`Clock`] used by this broker for timestamp generation.
    pub const fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    /// Returns the transport-agnostic [`PushChannelRegistry`] backing live push delivery.
    pub const fn push_channels(&self) -> &PushChannelRegistry {
        &self.channels
    }

    /// Returns the in-process [`WakeupHub`] coordinating parked waiters and scoped reply waiters.
    pub const fn wakeup_hub(&self) -> &WakeupHub {
        &self.hub
    }

    /// Returns the shared [`Notify`] handle signalled whenever a new entry is written to
    /// `federation_outbox` (such as outbound federated sends and relay custody ingests) so
    /// outbound forwarders wake promptly.
    #[must_use]
    pub fn federation_outbox_notify(&self) -> Arc<Notify> {
        Arc::clone(&self.federation_outbox_notify)
    }

    /// Signals any waiting federation outbox forwarder that new queued work is ready.
    pub fn notify_federation_outbox(&self) {
        self.federation_outbox_notify.notify_one();
    }

    /// Builds a caller-injected [`crate::core::ReverseSyncContext`] carrying a fresh CSPRNG
    /// envelope seed and pre-resolved reverse routes when federation is enabled, or `Ok(None)` in
    /// single-host mode.
    pub(super) fn reverse_sync_context(
        &self,
        now: crate::core::TimestampMs,
    ) -> Result<Option<crate::core::ReverseSyncContext>, BrokerError> {
        let Some(federation) = self.federation() else {
            return Ok(None);
        };
        let seed_envelope = crate::core::EnvelopeId::generate_at(now)?;
        let raw = seed_envelope.as_bytes();
        let envelope_seed = [
            raw[6], raw[7], raw[8], raw[9], raw[10], raw[11], raw[12], raw[13], raw[14], raw[15],
        ];

        let mut peer_next_hops = BTreeMap::new();
        for peer in federation.peers.values() {
            if peer.trusted_relay {
                for origin in &peer.relay_for_nodes {
                    peer_next_hops
                        .entry(origin.clone())
                        .or_insert_with(|| peer.node_id.clone());
                }
            }
        }
        for peer in federation.peers.values() {
            peer_next_hops.insert(peer.node_id.clone(), peer.node_id.clone());
        }

        Ok(Some(crate::core::ReverseSyncContext {
            local_node: federation.local_node.clone(),
            peer_next_hops,
            default_relay: federation.default_relay.clone(),
            envelope_seed,
        }))
    }

    /// Evaluates per-identity `wake_command` eligibility for `message` and spawns a supervised
    /// wake subprocess when the recipient is configured, idle, and outside its cooldown window.
    pub(super) async fn maybe_wake_recipient(
        &self,
        message: &crate::core::MessageRecord,
        has_active_listener: bool,
        now: crate::core::TimestampMs,
    ) -> WakeDispatchStatus {
        let identity = self.static_identities.get(&message.to_session);
        let wake_config = identity.and_then(|id| id.wake.as_ref());
        let target_secret_env = identity.and_then(|id| id.secret_env.as_deref());
        self.wake_dispatcher
            .maybe_wake_with_secret_env(
                message,
                wake_config,
                target_secret_env,
                has_active_listener,
                now,
            )
            .await
    }

    /// Cancels all in-flight per-identity wake tasks and awaits their clean termination.
    pub async fn shutdown_wake_tasks(&self) {
        self.wake_dispatcher.shutdown().await;
    }

    /// Awaits all currently spawned per-identity wake tasks without cancelling them.
    pub async fn drain_wake_tasks(&self) {
        self.wake_dispatcher.drain_tasks().await;
    }

    /// Returns the number of identities with an in-flight wake process.
    pub async fn in_flight_wake_count(&self) -> usize {
        self.wake_dispatcher.in_flight_count().await
    }

    /// Checks storage readiness and returns live session, pending message, and channel counts
    /// using lightweight [`QueryView::Summary`] aggregations.
    pub async fn health_metrics(&self) -> Result<HealthMetrics, BrokerError> {
        let now = self.clock.now_ms()?;
        let ttl = self.sessions_config.ttl_seconds;
        let active_listeners = self.active_listeners();
        let ctx = StorageQueryContext::new(now, ttl).with_active_listeners(&active_listeners);
        let vendor_query = Query {
            view: QueryView::Summary,
            group_by: Some(SummaryGroupBy::CountsByVendor),
            limit: Some(MAX_QUERY_LIMIT),
            ..Query::default()
        };
        let pending_query = Query {
            view: QueryView::Summary,
            messages: Some(MessageFilter {
                state: vec![DeliveryState::Pending],
                ..MessageFilter::default()
            }),
            group_by: Some(SummaryGroupBy::CountsByState),
            ..Query::default()
        };

        let (active_sessions, pending_messages) = {
            let store = self.store.lock().await;
            store.health_check()?;
            match store.query(&vendor_query, &ctx)? {
                QueryResponse::Summary(vendor_buckets) => {
                    let active_sessions = vendor_buckets.iter().map(|b| b.count).sum();
                    let pending_messages = match store.query(&pending_query, &ctx)? {
                        QueryResponse::Summary(state_buckets) => state_buckets
                            .iter()
                            .find(|b| b.key == DeliveryState::Pending.as_str())
                            .map_or(0, |b| b.count),
                        QueryResponse::Sessions(_)
                        | QueryResponse::Messages(_)
                        | QueryResponse::Threads(_) => 0,
                    };
                    (active_sessions, pending_messages)
                }
                QueryResponse::Sessions(_)
                | QueryResponse::Messages(_)
                | QueryResponse::Threads(_) => (0, 0),
            }
        };
        Ok(HealthMetrics {
            active_sessions,
            pending_messages,
            channel_subscribers: self.channels.subscriber_count(),
            mcp_tools_listed_count: self.mcp_tools_listed_count(),
        })
    }

    /// Returns `true` when `session_id` has an active parked `wait_for_message` waiter
    /// or an active Claude MCP Channel push subscriber.
    #[must_use]
    pub fn has_active_listener(&self, session_id: &SessionId) -> bool {
        self.hub.has_active_waiter(session_id) || self.channels.has_subscriber(session_id)
    }

    /// Returns a live snapshot of all session IDs currently holding an active parked
    /// `wait_for_message` waiter or push channel subscription.
    #[must_use]
    pub fn active_listeners(&self) -> BTreeSet<SessionId> {
        let mut listeners = self.hub.active_waiter_ids();
        listeners.extend(self.channels.subscriber_session_ids());
        listeners
    }

    pub(super) fn should_echo_rendered_for_vendor(&self, vendor: &ClientVendor) -> bool {
        let policy = self.display.programmatic_render;
        match policy {
            ProgrammaticRenderPolicy::Always => false,
            ProgrammaticRenderPolicy::Never => true,
            ProgrammaticRenderPolicy::Auto => {
                if *vendor == ClientVendor::Known(Harness::Antigravity)
                    && !self.antigravity_user_markdown_safe
                {
                    true
                } else {
                    vendor.display_capability().should_echo_rendered(policy)
                }
            }
        }
    }

    pub(super) async fn echo_rendered_for(
        &self,
        session_id: &SessionId,
    ) -> Result<bool, BrokerError> {
        self.echo_rendered_for_optional(Some(session_id)).await
    }

    pub(super) async fn echo_rendered_for_optional(
        &self,
        session_id: Option<&SessionId>,
    ) -> Result<bool, BrokerError> {
        let policy = self.display.programmatic_render;
        match policy {
            ProgrammaticRenderPolicy::Always => return Ok(false),
            ProgrammaticRenderPolicy::Never => return Ok(true),
            ProgrammaticRenderPolicy::Auto => {}
        }
        let Some(sid) = session_id else {
            return Ok(true);
        };
        let store = self.store.lock().await;
        Ok(store
            .get_session(sid)?
            .is_none_or(|s| self.should_echo_rendered_for_vendor(&s.vendor)))
    }

    pub const fn session_ttl_seconds(&self) -> u64 {
        self.sessions_config.ttl_seconds
    }

    /// Loads persisted Streamable HTTP MCP transport session state for restart recovery.
    pub async fn load_mcp_session(
        &self,
        mcp_session_id: &str,
    ) -> Result<Option<StoredMcpSession>, BrokerError> {
        let store = self.store.lock().await;
        Ok(store.load_mcp_session(mcp_session_id)?)
    }

    /// Persists Streamable HTTP MCP transport session state for transparent restart recovery.
    pub async fn save_mcp_session(&self, session: &StoredMcpSession) -> Result<(), BrokerError> {
        let mut store = self.store.lock().await;
        store.save_mcp_session(session)?;
        Ok(())
    }

    /// Returns the active ownership epoch for `session_id` if present.
    pub async fn session_epoch(&self, session_id: &SessionId) -> Result<Option<u64>, BrokerError> {
        let store = self.store.lock().await;
        Ok(store.get_session(session_id)?.map(|s| s.session_epoch))
    }

    /// Associates a persisted `Mcp-Session-Id` with its bound broker `(SessionId, session_epoch)`.
    pub async fn bind_mcp_session(
        &self,
        mcp_session_id: &str,
        bound_session_id: &SessionId,
        session_epoch: u64,
    ) -> Result<(), BrokerError> {
        let now = self.clock.now_ms()?;
        let mut store = self.store.lock().await;
        store.bind_mcp_session(mcp_session_id, bound_session_id, session_epoch, now)?;
        Ok(())
    }

    /// Removes a persisted `Mcp-Session-Id` (for example on explicit `DELETE /mcp`),
    /// cancelling only the waiter or push channel subscriber owned by `mcp_session_id`
    /// and marking the bound session cleanly exited only when no live `mcp_sessions`
    /// binding or active listener remains.
    pub async fn delete_mcp_session(&self, mcp_session_id: &str) -> Result<(), BrokerError> {
        let now = self.clock.now_ms()?;
        let mut store = self.store.lock().await;
        let bound = store
            .load_mcp_session(mcp_session_id)?
            .and_then(|stored| stored.bound_session_id.map(|id| (id, stored.session_epoch)));
        store.delete_mcp_session(mcp_session_id)?;
        if let Some((session_id, bound_epoch)) = bound {
            let active_epoch = store.get_session(&session_id)?.map(|s| s.session_epoch);
            if active_epoch == Some(bound_epoch) {
                self.channels
                    .unregister_by_mcp_session(&session_id, mcp_session_id);
                self.hub.cancel_waiter_if_owner(&session_id, mcp_session_id);
                let remaining_bindings =
                    store.count_mcp_sessions_for_binding(&session_id, bound_epoch)?;
                if remaining_bindings == 0 && !self.has_active_listener(&session_id) {
                    store.mark_session_exited(&session_id, now)?;
                }
            }
        }
        Ok(())
    }

    /// Re-registers `PushDriver::ClaudeMcpChannel(peer)` for `(session_id, bound_epoch)` when
    /// the stored session still matches `bound_epoch`, is not exited, and has
    /// `supports_claude_channel == true`.
    pub async fn reregister_claude_channel_if_supported(
        &self,
        session_id: &SessionId,
        bound_epoch: u64,
        mcp_session_id: &str,
        peer: Peer<RoleServer>,
    ) -> Result<bool, BrokerError> {
        let should_register = {
            let store = self.store.lock().await;
            store.get_session(session_id)?.is_some_and(|record| {
                record.session_epoch == bound_epoch
                    && record.exited_at.is_none()
                    && record.supports_claude_channel
            })
        };
        if should_register {
            let _ = self.channels.register_with_owner(
                session_id.clone(),
                Some(mcp_session_id.to_owned()),
                PushDriver::ClaudeMcpChannel(peer),
            );
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Unregisters any `ClaudeMcpChannel` push subscriber owned by `mcp_session_id`.
    pub fn unregister_claude_channel_by_mcp_session(&self, mcp_session_id: &str) -> Vec<SessionId> {
        self.channels
            .unregister_by_mcp_session_and_kind(mcp_session_id, PushDriverKind::ClaudeMcpChannel)
    }

    /// Prunes detached `mcp_sessions` rows older than `ttl_seconds` relative to `now` and caps
    /// remaining detached rows at `max_detached`.
    pub async fn prune_detached_mcp_sessions(
        &self,
        now: crate::core::TimestampMs,
        ttl_seconds: u64,
        max_detached: usize,
    ) -> Result<usize, BrokerError> {
        let mut store = self.store.lock().await;
        Ok(store.prune_detached_mcp_sessions(now, ttl_seconds, max_detached)?)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::broker::ManualClock;
    use crate::core::{
        ALERT_KIND_UNREAD_TIMEOUT, ALERT_META_KIND_KEY, RegisterInput, SendMessageInput,
        SessionSecret, TimestampMs,
    };
    use crate::storage::sqlite::SqliteStore;

    #[tokio::test]
    async fn broker_wake_probe_excludes_synthetic_alerts_even_with_redacted_metadata() {
        let mut store = SqliteStore::open_in_memory().unwrap();
        let now = TimestampMs::new(10_000).unwrap();
        let worker = SessionId::parse("worker").unwrap();
        let coord = SessionId::parse("coord").unwrap();
        let secret = SessionSecret::parse("sec-1").unwrap();

        for id in [&worker, &coord] {
            store
                .register(RegisterInput {
                    session_id: id.clone(),
                    vendor: ClientVendor::Known(Harness::Codex),
                    workspace: "/repo".to_owned(),
                    description: None,
                    conversation_id: None,
                    metadata: BTreeMap::new(),
                    supports_claude_channel: false,
                    mode: crate::core::RegisterMode::Listen,
                    caller_already_bound: false,
                    provided_secret: None,
                    generated_secret: secret.clone(),
                    has_active_listener: false,
                    session_ttl_seconds: 300,
                    static_identity: None,
                    now,
                })
                .unwrap();
        }

        // Enqueue a synthetic broker alert from BROKER_SYSTEM_SESSION_ID to worker.
        store
            .send_message(SendMessageInput {
                from_session: SessionId::parse(BROKER_SYSTEM_SESSION_ID).unwrap(),
                to_session: worker.clone(),
                thread_id: None,
                idempotency_key: None,
                body: "Unread after 5m".to_owned(),
                metadata: BTreeMap::from([(
                    ALERT_META_KIND_KEY.to_owned(),
                    ALERT_KIND_UNREAD_TIMEOUT.to_owned(),
                )]),
                require_ack: false,
                ack_timeout_seconds: None,
                unread_alert_at: None,
                now,
            })
            .unwrap();

        let store_arc: Arc<Mutex<Box<dyn BrokerStore>>> = Arc::new(Mutex::new(Box::new(store)));
        let probe = BrokerWakeProbe {
            store: Arc::clone(&store_arc),
            hub: WakeupHub::new(),
            channels: PushChannelRegistry::with_display_format(
                crate::config::load_shipped_defaults()
                    .unwrap()
                    .config
                    .display,
            ),
            clock: Arc::new(ManualClock::new(now)),
            ttl_seconds: 300,
        };

        // Synthetic broker alert must NOT count as a pending message even with redacted metadata.
        assert!(!probe.has_pending_messages(worker.clone()).await);

        // A real peer message DOES report pending messages.
        {
            let mut guard = store_arc.lock().await;
            guard
                .send_message(SendMessageInput {
                    from_session: coord,
                    to_session: worker.clone(),
                    thread_id: None,
                    idempotency_key: None,
                    body: "real work".to_owned(),
                    metadata: BTreeMap::new(),
                    require_ack: false,
                    ack_timeout_seconds: None,
                    unread_alert_at: None,
                    now,
                })
                .unwrap();
        }
        assert!(probe.has_pending_messages(worker).await);
    }
}
