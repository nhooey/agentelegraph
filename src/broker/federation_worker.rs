//! Pure backoff/route-selection policy and supervised background forwarder + relay-pull worker
//! driving `federation_outbox` delivery across direct peers and always-on relays.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use tokio::task::{Id as TaskId, JoinSet};
use tokio_util::sync::CancellationToken;

use crate::client::{FederationClient, FederationClientError, IngestDeliveryOutcome};
use crate::core::{
    ApplyDeliveryReceiptInput, ClaimOutboxEntriesInput, DeliveryState, DomainError,
    EnqueueRelayEnvelopeInput, FederationEnvelopeKind, FederationOutboxEntry,
    FederationOutboxState, FederationRevokeAction, FederationRevokePayload,
    MarkOutboxDeliveredInput, MarkOutboxFailedInput, MarkOutboxRetryInput, NodeId, OutboxId,
    ReconcileOriginRevokeInput, TimestampMs,
};
use crate::protocol::http::{
    DEFAULT_FEDERATION_PULL_LIMIT, FederationEnvelope, MAX_FEDERATION_PULL_LIMIT, PullAckRequest,
    PullRequest,
};
use crate::storage::StorageError;

use super::federation::FederationIngestError;
use super::federation_config::ResolvedFederationConfig;
use super::service::BrokerService;

/// Maximum pending outbox rows scanned per scheduler dispatch pass.
pub const DEFAULT_OUTBOX_DISCOVERY_LIMIT: usize = 4_096;

/// Maximum due entries drained by a single per-peer worker sweep before yielding back to
/// the supervisor so other queued peers receive fair concurrency slots.
pub const MAX_ENTRIES_PER_PEER_SWEEP: usize = 64;

/// Maximum paginated `POST /federation/pull` batches drained from a single relay per sweep
/// so a huge or adversarial relay stream cannot starve other configured relays.
pub const MAX_RELAY_PULL_PAGES_PER_SWEEP: usize = 256;

/// Maximum extra margin added to in-flight claim leases beyond worst-case HTTP timeouts.
const CLAIM_LEASE_MAX_BUFFER_MS: u64 = 5_000;

/// Minimum claim lease duration in milliseconds for claimed outbox rows.
const MIN_CLAIM_LEASE_MS: u64 = 1_000;

/// Short sleep before retrying after a transient clock or storage error in the supervisor loop.
const TRANSIENT_ERROR_SLEEP: Duration = Duration::from_millis(500);

/// Candidate HTTP hop selected for delivering a `federation_outbox` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DeliveryHop {
    /// Direct POST to the destination node (`target_node`).
    Direct(NodeId),
    /// Indirect POST to a configured relay peer for custody (`202 Accepted`).
    Relay(NodeId),
}

impl DeliveryHop {
    #[must_use]
    pub(crate) const fn node_id(&self) -> &NodeId {
        match self {
            Self::Direct(node) | Self::Relay(node) => node,
        }
    }

    #[must_use]
    pub(crate) const fn is_direct(&self) -> bool {
        matches!(self, Self::Direct(_))
    }
}

/// In-memory per-hop retry cooldown recorded after a retryable peer sweep failure so queued
/// backlogs for an offline peer do not spin while waiting for backoff expiry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HopCooldown {
    pub last_failed_at: TimestampMs,
    pub cooldown_until: TimestampMs,
}

/// Pure dispatch plan computed from pending outbox rows, active peer tasks, and per-hop cooldowns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OutboxDispatchPlan {
    /// Distinct hops eligible to spawn immediately, ordered fairly by earliest `(due_at, id)`
    /// and bounded by remaining `max_concurrent_peers` slots.
    pub due_hops: Vec<NodeId>,
    /// Earliest future wakeup timestamp (`> now`) among pending entries for non-in-flight hops.
    pub next_wakeup_at: Option<TimestampMs>,
}

/// Authoritative origin-side reconciliation derived from a `200 OK` response to an outbound
/// `revoke` tombstone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RevokeReconciliation {
    /// Destination revoked an unread `pending` message or relay cancelled a buffered message.
    ConfirmedRevoked,
    /// Recipient already drained the message before the tombstone arrived.
    RacedDelivered { delivered_at: TimestampMs },
}

/// Mutually exclusive durable outbox mutation chosen after attempting delivery hops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EntryDeliveryDecision {
    /// Mark outbox entry `Delivered` (`destination_confirmed = true`) or `Relayed` (`false`),
    /// recording the hop node that accepted delivery and optionally reconciling the local origin
    /// message after a `revoke` tombstone response.
    Delivered {
        destination_confirmed: bool,
        accepted_hop: NodeId,
        revoke_reconciliation: Option<RevokeReconciliation>,
    },
    /// Permanently transition outbox entry to `DeadLetter`.
    DeadLetter { reason: String },
    /// Reschedule outbox entry with exponential backoff and optional `next_hop_node` repair.
    Retry {
        reason: String,
        next_hop_node: Option<NodeId>,
    },
}

/// Pure single-hop evaluation outcome guiding direct-first fallback vs terminal persistence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HopStep {
    /// Direct attempt failed retryably and a fallback relay is configured; try relay immediately.
    TryFallback { direct_reason: String },
    /// Delivery decision is complete and ready to persist to SQLite.
    Done(EntryDeliveryDecision),
}

/// Computes a deterministic 64-bit jitter seed for `(outbox_id, attempt)` via SplitMix64 mixing.
#[must_use]
pub(crate) fn backoff_jitter_seed(outbox_id: OutboxId, attempt: u32) -> u64 {
    let raw_id = u64::try_from(outbox_id.as_i64()).unwrap_or(0);
    let mut z = raw_id
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(u64::from(attempt).wrapping_mul(0xBF58_476D_1CE4_E5B9));
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Computes deterministic jittered exponential backoff in milliseconds, strictly clamped to
/// `[initial_backoff_ms.max(1), max_backoff_ms.max(initial_backoff_ms.max(1))]`.
///
/// Uses ±20% deterministic jitter derived from `jitter_seed` so retries spread cleanly both
/// on initial attempts and at `max_backoff_ms` saturation without external RNG state.
#[must_use]
pub(crate) fn compute_retry_backoff_ms(
    attempt: u32,
    initial_backoff_ms: u64,
    max_backoff_ms: u64,
    jitter_seed: u64,
) -> u64 {
    let min_ms = initial_backoff_ms.max(1);
    let max_ms = max_backoff_ms.max(min_ms);
    let shift = attempt.saturating_sub(1).min(30);
    let multiplier = 1u64 << shift;
    let base = min_ms.saturating_mul(multiplier).min(max_ms);
    let spread = base / 5;
    if spread == 0 {
        return base.clamp(min_ms, max_ms);
    }
    let span = spread.saturating_mul(2).saturating_add(1);
    let offset = jitter_seed % span;
    base.saturating_sub(spread)
        .saturating_add(offset)
        .clamp(min_ms, max_ms)
}

/// Computes the outbox claim lease duration in milliseconds covering worst-case sequential
/// direct + fallback HTTP timeouts plus a bounded buffer.
#[must_use]
pub(crate) fn compute_claim_lease_ms(request_timeout_ms: u64, hop_count: usize) -> u64 {
    let hops = u64::try_from(hop_count.clamp(1, 2)).unwrap_or(2);
    let buffer = request_timeout_ms.min(CLAIM_LEASE_MAX_BUFFER_MS);
    request_timeout_ms
        .saturating_mul(hops)
        .saturating_add(buffer)
        .max(MIN_CLAIM_LEASE_MS)
}

/// Pure route-selection policy returning ordered candidate HTTP hops (`[direct?, fallback_relay?]`)
/// for `entry` under `federation`.
///
/// - When `entry.next_hop_node == entry.target_node`, tries the direct peer first and adds
///   `federation.fallback_relay_for(&entry.target_node)` in `peer` mode so offline targets hand
///   off to a relay immediately.
/// - In `federation.mode: relay`, forwards strictly to `target_node` without relay chaining.
/// - When `entry.next_hop_node != entry.target_node`, uses the configured relay hop (or repairs
///   to direct/fallback routes if the original relay peer is no longer configured).
#[must_use]
pub(crate) fn select_delivery_hops(
    federation: &ResolvedFederationConfig,
    entry: &FederationOutboxEntry,
) -> Vec<DeliveryHop> {
    let mut hops = Vec::with_capacity(2);
    let append_fallback_relay = |hops: &mut Vec<DeliveryHop>| {
        if !federation.is_relay()
            && let Some(relay) = federation.fallback_relay_for(&entry.target_node)
            && relay != &entry.target_node
            && federation.peer(relay).is_some()
            && !hops.iter().any(|existing| existing.node_id() == relay)
        {
            hops.push(DeliveryHop::Relay(relay.clone()));
        }
    };

    if entry.next_hop_node == entry.target_node {
        if federation.peer(&entry.target_node).is_some() {
            hops.push(DeliveryHop::Direct(entry.target_node.clone()));
        }
        append_fallback_relay(&mut hops);
    } else if federation.peer(&entry.next_hop_node).is_some() {
        hops.push(DeliveryHop::Relay(entry.next_hop_node.clone()));
    } else {
        if federation.peer(&entry.target_node).is_some() {
            hops.push(DeliveryHop::Direct(entry.target_node.clone()));
        }
        append_fallback_relay(&mut hops);
    }

    hops
}

/// Evaluates the outcome of attempting a single [`DeliveryHop`] and decides whether to fall back
/// to a configured relay or persist a terminal/retry outbox update.
///
/// Only a direct `200 OK` from `entry_target` sets `destination_confirmed: true` (or a relay
/// `200 OK { revoked: true }` cancelling its own buffered message for a `Revoke` tombstone).
/// `RacedDelivered` is accepted strictly from a direct `entry_target` hop on a `Revoke` envelope;
/// relayed drain races must arrive via an authenticated reverse `DeliveryReceipt` envelope.
/// A permanent error from a fallback relay after a transient direct failure schedules a retry
/// rather than dead-lettering so direct delivery still succeeds when the destination reconnects.
#[must_use]
pub(crate) fn evaluate_hop_outcome(
    entry_kind: FederationEnvelopeKind,
    entry_target: &NodeId,
    hop: &DeliveryHop,
    outcome: &IngestDeliveryOutcome,
    has_fallback: bool,
    prior_direct_retryable: bool,
    repaired_next_hop: Option<NodeId>,
) -> HopStep {
    match outcome {
        IngestDeliveryOutcome::Accepted {
            revoked,
            state,
            delivered_at,
            ..
        } => {
            let is_direct_target = hop.is_direct() && hop.node_id() == entry_target;
            let revoke_reconciliation = if entry_kind == FederationEnvelopeKind::Revoke {
                match (revoked, state, delivered_at) {
                    (Some(true), _, _) => Some(RevokeReconciliation::ConfirmedRevoked),
                    (Some(false), Some(DeliveryState::Delivered), Some(at)) if is_direct_target => {
                        Some(RevokeReconciliation::RacedDelivered { delivered_at: *at })
                    }
                    _ => None,
                }
            } else {
                None
            };
            let destination_confirmed = is_direct_target
                || (entry_kind == FederationEnvelopeKind::Revoke
                    && matches!(
                        revoke_reconciliation,
                        Some(RevokeReconciliation::ConfirmedRevoked)
                    ));
            HopStep::Done(EntryDeliveryDecision::Delivered {
                destination_confirmed,
                accepted_hop: hop.node_id().clone(),
                revoke_reconciliation,
            })
        }
        IngestDeliveryOutcome::Relayed { .. } => HopStep::Done(EntryDeliveryDecision::Delivered {
            destination_confirmed: false,
            accepted_hop: hop.node_id().clone(),
            revoke_reconciliation: None,
        }),
        IngestDeliveryOutcome::Permanent { status, reason } => {
            if prior_direct_retryable {
                HopStep::Done(EntryDeliveryDecision::Retry {
                    reason: format!(
                        "direct unreachable and fallback relay \"{}\" rejected (HTTP {status}): {reason}",
                        hop.node_id()
                    ),
                    next_hop_node: repaired_next_hop,
                })
            } else {
                HopStep::Done(EntryDeliveryDecision::DeadLetter {
                    reason: format!("HTTP {status}: {reason}"),
                })
            }
        }
        IngestDeliveryOutcome::Retryable { status, reason } => {
            let formatted = match status {
                Some(code) => format!("HTTP {code}: {reason}"),
                None => reason.clone(),
            };
            if hop.is_direct() && has_fallback {
                HopStep::TryFallback {
                    direct_reason: formatted,
                }
            } else {
                HopStep::Done(EntryDeliveryDecision::Retry {
                    reason: formatted,
                    next_hop_node: repaired_next_hop,
                })
            }
        }
    }
}

/// Returns the deterministic sorted list of relay peers from which this daemon should pull
/// buffered envelopes on startup and periodic intervals.
///
/// Empty in `federation.mode: relay`; in `peer` mode includes every configured peer with
/// `trusted_relay == true` plus `default_relay` when present in `peers`.
#[must_use]
pub(crate) fn collect_relay_pull_peers(federation: &ResolvedFederationConfig) -> Vec<NodeId> {
    if federation.is_relay() {
        return Vec::new();
    }
    let mut relays: BTreeSet<NodeId> = federation
        .peers
        .values()
        .filter(|peer| peer.trusted_relay)
        .map(|peer| peer.node_id.clone())
        .collect();
    if let Some(default_relay) = &federation.default_relay
        && federation.peer(default_relay).is_some()
    {
        relays.insert(default_relay.clone());
    }
    relays.into_iter().collect()
}

/// Returns `true` when a local ingest error for a pulled relay envelope is permanent
/// (`400`/`403`/`404` anti-spoofing, policy denial, invalid payload, or unknown target session)
/// and should be acknowledged on the relay to prevent infinite redelivery.
///
/// Returns `false` for transient storage/clock errors and unsupported envelope kinds so
/// crash-interrupted or upgrade-pending envelopes remain buffered on the relay safely.
#[must_use]
pub(crate) fn should_ack_pulled_envelope_error(err: &FederationIngestError) -> bool {
    match err {
        FederationIngestError::SpoofedOriginNode { .. }
        | FederationIngestError::ForbiddenSenderSession { .. }
        | FederationIngestError::ForbiddenTargetSession { .. }
        | FederationIngestError::ForbiddenMetadata { .. }
        | FederationIngestError::PolicyDenied { .. }
        | FederationIngestError::UnroutableTargetNode { .. }
        | FederationIngestError::RelaySelfLoop { .. }
        | FederationIngestError::InvalidPayload { .. }
        | FederationIngestError::UnknownTargetSession { .. }
        | FederationIngestError::Storage(StorageError::Domain(_)) => true,
        FederationIngestError::FederationDisabled
        | FederationIngestError::RelayModeRequired
        | FederationIngestError::UnknownPeerNode
        | FederationIngestError::UnsupportedEnvelopeKind { .. }
        | FederationIngestError::Clock(_)
        | FederationIngestError::Storage(
            StorageError::Sqlite(_)
            | StorageError::Serialization(_)
            | StorageError::Io { .. }
            | StorageError::SchemaVersionTooNew { .. }
            | StorageError::Unsupported(_),
        ) => false,
    }
}

/// Computes which pending `next_hop_node` peers can be dispatched immediately under
/// `max_concurrent_peers` and when the supervisor should next wake for scheduled retries.
#[must_use]
pub(crate) fn plan_outbox_dispatch(
    pending_entries: &[FederationOutboxEntry],
    in_flight_hops: &BTreeSet<NodeId>,
    hop_cooldowns: &BTreeMap<NodeId, HopCooldown>,
    now: TimestampMs,
    max_concurrent_peers: usize,
) -> OutboxDispatchPlan {
    let mut earliest_by_hop: BTreeMap<&NodeId, (TimestampMs, OutboxId)> = BTreeMap::new();

    for entry in pending_entries {
        if !entry.state.is_pending() || in_flight_hops.contains(&entry.next_hop_node) {
            continue;
        }
        let effective_due_at = match hop_cooldowns.get(&entry.next_hop_node) {
            Some(cooldown) if cooldown.cooldown_until > entry.next_attempt_at => {
                // Allow brand-new messages enqueued after the last failure to probe immediately
                // so a recently reconnected peer does not wait out an old backoff window.
                if entry.attempts == 0 && entry.created_at > cooldown.last_failed_at {
                    entry.next_attempt_at
                } else {
                    cooldown.cooldown_until
                }
            }
            Some(_) | None => entry.next_attempt_at,
        };
        let candidate = (effective_due_at, entry.id);
        earliest_by_hop
            .entry(&entry.next_hop_node)
            .and_modify(|existing| {
                if candidate < *existing {
                    *existing = candidate;
                }
            })
            .or_insert(candidate);
    }

    let mut due_candidates: Vec<(TimestampMs, OutboxId, NodeId)> = Vec::new();
    let mut next_wakeup_at: Option<TimestampMs> = None;

    for (hop, (effective_due_at, id)) in earliest_by_hop {
        if effective_due_at <= now {
            due_candidates.push((effective_due_at, id, hop.clone()));
        } else {
            next_wakeup_at = Some(match next_wakeup_at {
                Some(current) => current.min(effective_due_at),
                None => effective_due_at,
            });
        }
    }

    due_candidates.sort_unstable();
    let available_slots = max_concurrent_peers.saturating_sub(in_flight_hops.len());
    let due_hops = due_candidates
        .into_iter()
        .take(available_slots)
        .map(|(_, _, hop)| hop)
        .collect();

    OutboxDispatchPlan {
        due_hops,
        next_wakeup_at,
    }
}

/// Summary returned by a per-peer forwarding worker task when its sweep completes.
#[derive(Debug)]
struct PeerSweepResult {
    hop: NodeId,
    cooldown: Option<HopCooldown>,
}

/// Supervised per-peer federation outbox forwarder and startup/periodic relay-pull worker.
///
/// Drives outbound `federation_outbox` delivery with bounded concurrency (`max_concurrent_peers`),
/// deterministic jittered exponential backoff, direct-first with immediate fallback relay handoff,
/// and cooperative cancellation honoring both the task [`CancellationToken`] and
/// [`BrokerService`]'s shutdown token.
#[derive(Clone)]
pub struct FederationForwarder {
    broker: BrokerService,
    federation: Arc<ResolvedFederationConfig>,
    client: FederationClient,
    pull_batch_limit: usize,
}

impl FederationForwarder {
    /// Constructs a [`FederationForwarder`] for `broker` when federation is enabled, returning
    /// `Ok(None)` in single-host mode (`federation.mode == disabled`).
    ///
    /// # Errors
    ///
    /// Returns [`FederationClientError`] if constructing the underlying `reqwest::Client` fails.
    pub fn new(broker: BrokerService) -> Result<Option<Self>, FederationClientError> {
        let Some(federation) = broker.federation.as_ref().map(Arc::clone) else {
            return Ok(None);
        };
        let client = FederationClient::new(federation.request_timeout())?;
        Ok(Some(Self {
            broker,
            federation,
            client,
            pull_batch_limit: DEFAULT_FEDERATION_PULL_LIMIT,
        }))
    }

    /// Overrides the `limit` requested per `POST /federation/pull` batch (clamped to
    /// `1..=MAX_FEDERATION_PULL_LIMIT`).
    #[must_use]
    pub fn with_pull_batch_limit(mut self, limit: usize) -> Self {
        self.pull_batch_limit = limit.clamp(1, MAX_FEDERATION_PULL_LIMIT);
        self
    }

    /// Spawns this forwarder as a supervised Tokio task observing `cancel` and broker shutdown.
    #[must_use]
    pub fn spawn(self, cancel: CancellationToken) -> tokio::task::JoinHandle<()> {
        tokio::spawn(self.run(cancel))
    }

    /// Runs the supervised outbox forwarder and (in `peer` mode with configured relays) the
    /// startup/periodic relay-pull worker until either `cancel` or broker shutdown fires,
    /// cancelling all in-flight HTTP tasks and awaiting every spawned task before returning.
    pub async fn run(self, cancel: CancellationToken) {
        let worker_cancel = CancellationToken::new();
        let _drop_guard = worker_cancel.clone().drop_guard();

        let relay_pull_peers = collect_relay_pull_peers(&self.federation);
        let mut relay_pull_tasks: JoinSet<()> = JoinSet::new();
        if !relay_pull_peers.is_empty() {
            let pull_broker = self.broker.clone();
            let pull_federation = Arc::clone(&self.federation);
            let pull_client = self.client.clone();
            let pull_limit = self.pull_batch_limit;
            let pull_cancel = worker_cancel.clone();
            relay_pull_tasks.spawn(async move {
                run_relay_pull_loop(
                    pull_broker,
                    pull_federation,
                    pull_client,
                    relay_pull_peers,
                    pull_limit,
                    pull_cancel,
                )
                .await;
            });
        }

        let outbox_notify = self.broker.federation_outbox_notify();
        let shutdown_token = self.broker.shutdown_token.clone();
        let mut peer_tasks: JoinSet<PeerSweepResult> = JoinSet::new();
        let mut in_flight_hops: BTreeSet<NodeId> = BTreeSet::new();
        let mut in_flight_task_ids: HashMap<TaskId, NodeId> = HashMap::new();
        let mut hop_cooldowns: BTreeMap<NodeId, HopCooldown> = BTreeMap::new();

        loop {
            if cancel.is_cancelled() || shutdown_token.is_cancelled() {
                break;
            }

            // Enable notification BEFORE reading storage so concurrent enqueues cannot be lost.
            let notified = outbox_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let sleep_duration = match self.broker.clock.now_ms() {
                Ok(now) => {
                    hop_cooldowns.retain(|_, cooldown| cooldown.cooldown_until > now);
                    let pending_result = {
                        let store = self.broker.store.lock().await;
                        store.list_outbox_entries(
                            Some(FederationOutboxState::Pending),
                            DEFAULT_OUTBOX_DISCOVERY_LIMIT,
                        )
                    };
                    match pending_result {
                        Ok(pending) => {
                            let plan = plan_outbox_dispatch(
                                &pending,
                                &in_flight_hops,
                                &hop_cooldowns,
                                now,
                                self.federation.max_concurrent_peers,
                            );
                            for hop in plan.due_hops {
                                in_flight_hops.insert(hop.clone());
                                let broker = self.broker.clone();
                                let federation = Arc::clone(&self.federation);
                                let client = self.client.clone();
                                let task_cancel = worker_cancel.clone();
                                let task_hop = hop.clone();
                                let abort_handle = peer_tasks.spawn(async move {
                                    sweep_peer_outbox(
                                        broker,
                                        federation,
                                        client,
                                        task_hop,
                                        task_cancel,
                                    )
                                    .await
                                });
                                in_flight_task_ids.insert(abort_handle.id(), hop);
                            }
                            plan.next_wakeup_at.map(|wake_at| {
                                let delta_ms =
                                    u64::try_from(wake_at.as_i64().saturating_sub(now.as_i64()))
                                        .unwrap_or(1)
                                        .max(1);
                                Duration::from_millis(delta_ms)
                            })
                        }
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "federation outbox forwarder failed to list pending entries"
                            );
                            Some(TRANSIENT_ERROR_SLEEP)
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "federation outbox forwarder failed to read broker clock"
                    );
                    Some(TRANSIENT_ERROR_SLEEP)
                }
            };

            let sleep_fut = async {
                match sleep_duration {
                    Some(dur) => tokio::time::sleep(dur).await,
                    None => std::future::pending::<()>().await,
                }
            };

            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    break;
                }
                () = shutdown_token.cancelled() => {
                    break;
                }
                Some(joined) = peer_tasks.join_next_with_id(), if !peer_tasks.is_empty() => {
                    match joined {
                        Ok((task_id, result)) => {
                            in_flight_task_ids.remove(&task_id);
                            in_flight_hops.remove(&result.hop);
                            match result.cooldown {
                                Some(cooldown) => {
                                    hop_cooldowns.insert(result.hop, cooldown);
                                }
                                None => {
                                    hop_cooldowns.remove(&result.hop);
                                }
                            }
                        }
                        Err(err) => {
                            let failed_hop = in_flight_task_ids.remove(&err.id());
                            if let Some(ref hop) = failed_hop {
                                in_flight_hops.remove(hop);
                            }
                            tracing::warn!(
                                hop = ?failed_hop,
                                error = %err,
                                "federation peer forwarder task exited abnormally"
                            );
                        }
                    }
                }
                () = &mut notified => {}
                () = sleep_fut => {}
            }
        }

        // Cooperatively cancel and drain every spawned peer forwarder and relay-pull task.
        worker_cancel.cancel();
        while let Some(joined) = peer_tasks.join_next().await {
            if let Err(err) = joined {
                tracing::warn!(
                    error = %err,
                    "federation peer forwarder task failed during shutdown"
                );
            }
        }
        while let Some(joined) = relay_pull_tasks.join_next().await {
            if let Err(err) = joined {
                tracing::warn!(
                    error = %err,
                    "federation relay pull worker failed during shutdown"
                );
            }
        }
    }
}

impl BrokerService {
    /// Spawns a supervised background task running [`FederationForwarder`] when federation is
    /// enabled (or a no-op completed task when `federation.mode == disabled`).
    #[must_use]
    pub fn spawn_federation_forwarder(
        &self,
        cancel: CancellationToken,
    ) -> tokio::task::JoinHandle<()> {
        let broker = self.clone();
        tokio::spawn(async move {
            match FederationForwarder::new(broker) {
                Ok(Some(forwarder)) => forwarder.run(cancel).await,
                Ok(None) => {}
                Err(err) => {
                    tracing::error!(
                        error = %err,
                        "failed to initialize federation HTTP client; outbox forwarder disabled"
                    );
                }
            }
        })
    }
}

async fn sweep_peer_outbox(
    broker: BrokerService,
    federation: Arc<ResolvedFederationConfig>,
    client: FederationClient,
    hop: NodeId,
    cancel: CancellationToken,
) -> PeerSweepResult {
    let claim_lease_ms = compute_claim_lease_ms(federation.request_timeout_ms, 2);
    let mut processed = 0usize;

    while processed < MAX_ENTRIES_PER_PEER_SWEEP && !cancel.is_cancelled() {
        let Ok(now) = broker.clock.now_ms() else {
            break;
        };
        let claimed = {
            let mut store = broker.store.lock().await;
            store
                .claim_due_outbox_entries(&ClaimOutboxEntriesInput {
                    next_hop_node: Some(hop.clone()),
                    now,
                    claim_lease_ms,
                    limit: 1,
                })
                .map(|mut entries| {
                    entries.pop().map(|entry| {
                        let guard = broker.mark_outbox_push_in_flight(entry.id);
                        (entry, guard)
                    })
                })
        };
        let (entry, _in_flight_guard) = match claimed {
            Ok(Some(pair)) => pair,
            Ok(None) => break,
            Err(err) => {
                tracing::warn!(
                    hop = %hop,
                    error = %err,
                    "failed to claim due federation outbox entry"
                );
                break;
            }
        };
        processed = processed.saturating_add(1);

        let decision = match execute_entry_delivery(&federation, &client, &entry, &cancel).await {
            Some(decision) => decision,
            None => {
                // Cancelled mid-HTTP-attempt during shutdown; exit cleanly without mutating row.
                return PeerSweepResult {
                    hop,
                    cooldown: None,
                };
            }
        };

        let Ok(done_now) = broker.clock.now_ms() else {
            break;
        };
        if let Some(cooldown) =
            persist_entry_decision(&broker, &federation, &entry, decision, done_now).await
        {
            return PeerSweepResult {
                hop,
                cooldown: Some(cooldown),
            };
        }
    }

    PeerSweepResult {
        hop,
        cooldown: None,
    }
}

async fn execute_entry_delivery(
    federation: &ResolvedFederationConfig,
    client: &FederationClient,
    entry: &FederationOutboxEntry,
    cancel: &CancellationToken,
) -> Option<EntryDeliveryDecision> {
    let envelope = match FederationEnvelope::from_outbox_entry(entry) {
        Ok(env) => env,
        Err(err) => {
            return Some(EntryDeliveryDecision::DeadLetter {
                reason: format!("corrupt outbox payload_json: {err}"),
            });
        }
    };

    let hops = select_delivery_hops(federation, entry);
    if hops.is_empty() {
        return Some(EntryDeliveryDecision::Retry {
            reason: format!(
                "no configured federation route for target \"{}\" (next_hop \"{}\")",
                entry.target_node, entry.next_hop_node
            ),
            next_hop_node: None,
        });
    }

    let repaired_next_hop = if federation.peer(&entry.next_hop_node).is_some() {
        None
    } else {
        hops.first().map(|hop| hop.node_id().clone())
    };

    let mut prior_direct_retryable = false;
    for (idx, hop) in hops.iter().enumerate() {
        if cancel.is_cancelled() {
            return None;
        }
        let Some(peer) = federation.peer(hop.node_id()) else {
            continue;
        };
        let outcome = tokio::select! {
            biased;
            () = cancel.cancelled() => return None,
            outcome = client.ingest(&federation.local_node, peer, &envelope) => outcome,
        };
        let has_fallback = idx + 1 < hops.len();
        match evaluate_hop_outcome(
            entry.envelope_kind,
            &entry.target_node,
            hop,
            &outcome,
            has_fallback,
            prior_direct_retryable,
            repaired_next_hop.clone(),
        ) {
            HopStep::TryFallback { direct_reason } => {
                tracing::debug!(
                    outbox_id = entry.id.as_i64(),
                    target_node = %entry.target_node,
                    direct_reason = %direct_reason,
                    "direct federation delivery failed retryably; falling back to relay"
                );
                prior_direct_retryable = true;
            }
            HopStep::Done(decision) => return Some(decision),
        }
    }

    Some(EntryDeliveryDecision::Retry {
        reason: format!(
            "exhausted configured federation routes for target \"{}\"",
            entry.target_node
        ),
        next_hop_node: repaired_next_hop,
    })
}

async fn persist_entry_decision(
    broker: &BrokerService,
    federation: &ResolvedFederationConfig,
    entry: &FederationOutboxEntry,
    decision: EntryDeliveryDecision,
    now: TimestampMs,
) -> Option<HopCooldown> {
    match decision {
        EntryDeliveryDecision::Delivered {
            destination_confirmed,
            accepted_hop,
            revoke_reconciliation,
        } => {
            if entry.envelope_kind == FederationEnvelopeKind::Revoke
                && entry.origin_node == federation.local_node
                && let Some(reconciliation) = revoke_reconciliation
                && let Ok(payload) =
                    serde_json::from_str::<FederationRevokePayload>(&entry.payload_json)
                && payload.action == FederationRevokeAction::Request
            {
                let reconcile_result: Result<(), StorageError> = {
                    let mut store = broker.store.lock().await;
                    match reconciliation {
                        RevokeReconciliation::ConfirmedRevoked => store
                            .reconcile_origin_revoke(ReconcileOriginRevokeInput {
                                local_node: federation.local_node.clone(),
                                reporting_node: None,
                                original_envelope_id: payload.original_envelope_id,
                                revoke_outbox_id: Some(entry.id),
                                revoked_at: now,
                                now,
                            })
                            .map(|_| ()),
                        RevokeReconciliation::RacedDelivered { delivered_at } => store
                            .apply_federated_delivery_receipt(ApplyDeliveryReceiptInput {
                                local_node: federation.local_node.clone(),
                                reporting_node: entry.target_node.clone(),
                                original_envelope_id: payload.original_envelope_id,
                                revoke_outbox_id: Some(entry.id),
                                delivered_at,
                                now,
                            })
                            .map(|_| ()),
                    }
                };
                if let Err(err) = reconcile_result {
                    tracing::warn!(
                        outbox_id = entry.id.as_i64(),
                        target_node = %entry.target_node,
                        error = %err,
                        "failed to reconcile origin message after remote revoke response"
                    );
                }
                return None;
            }

            let mut wake_outbox = false;
            let result = {
                let mut store = broker.store.lock().await;
                let res = store.mark_outbox_delivered(MarkOutboxDeliveredInput {
                    outbox_id: entry.id,
                    destination_confirmed,
                    next_hop_node: (!destination_confirmed).then_some(accepted_hop.clone()),
                    now,
                });
                match &res {
                    Ok(_) if entry.envelope_kind == FederationEnvelopeKind::Message => {
                        if let Some(msg_id) = entry.local_message_id
                            && store
                                .list_outbox_entries(
                                    Some(FederationOutboxState::Pending),
                                    DEFAULT_OUTBOX_DISCOVERY_LIMIT,
                                )
                                .is_ok_and(|rows| {
                                    rows.iter().any(|row| {
                                        row.local_message_id == Some(msg_id)
                                            && row.envelope_kind == FederationEnvelopeKind::Revoke
                                    })
                                })
                        {
                            wake_outbox = true;
                        }
                    }
                    Err(StorageError::Domain(DomainError::InvalidOutboxTransition {
                        current: FederationOutboxState::Cancelled,
                        ..
                    })) if entry.envelope_kind == FederationEnvelopeKind::Message => {
                        // Defense-in-depth: if a `Message` row was cancelled concurrently after
                        // its HTTP attempt already succeeded at `accepted_hop`, enqueue a
                        // compensating `Revoke (Request)` tombstone targeting `accepted_hop`.
                        let payload = FederationRevokePayload {
                            original_envelope_id: entry.envelope_id.clone(),
                            revoked_at: now,
                            action: FederationRevokeAction::Request,
                        };
                        if let Ok(payload_json) = serde_json::to_string(&payload) {
                            match store.enqueue_relay_envelope(EnqueueRelayEnvelopeInput {
                                envelope_kind: FederationEnvelopeKind::Revoke,
                                target_node: entry.target_node.clone(),
                                next_hop_node: accepted_hop.clone(),
                                origin_node: entry.origin_node.clone(),
                                origin_message_id: entry.origin_message_id,
                                envelope_id: entry.envelope_id.clone(),
                                payload_json,
                                now,
                            }) {
                                Ok(_) => {
                                    wake_outbox = true;
                                }
                                Err(err) => {
                                    tracing::warn!(
                                        outbox_id = entry.id.as_i64(),
                                        target_node = %entry.target_node,
                                        error = %err,
                                        "failed to enqueue compensating revoke tombstone after cancelled in-flight message"
                                    );
                                }
                            }
                        }
                    }
                    Ok(_) | Err(_) => {}
                }
                res
            };
            if wake_outbox {
                broker.notify_federation_outbox();
            }
            match result {
                Ok(_) => {
                    tracing::debug!(
                        outbox_id = entry.id.as_i64(),
                        target_node = %entry.target_node,
                        destination_confirmed,
                        "federation outbox entry delivered"
                    );
                }
                Err(StorageError::Domain(DomainError::InvalidOutboxTransition {
                    current, ..
                })) => {
                    tracing::debug!(
                        outbox_id = entry.id.as_i64(),
                        current_state = %current,
                        "outbox entry transitioned concurrently while delivery was in flight"
                    );
                }
                Err(err) => {
                    tracing::warn!(
                        outbox_id = entry.id.as_i64(),
                        error = %err,
                        "failed to mark federation outbox entry delivered"
                    );
                }
            }
            None
        }
        EntryDeliveryDecision::DeadLetter { reason } => {
            if entry.envelope_kind == FederationEnvelopeKind::Message
                && entry.origin_node == federation.local_node
            {
                let settled = {
                    let mut store = broker.store.lock().await;
                    store.settle_aborted_send_with_queued_revoke(entry.id, now)
                };
                if matches!(settled, Ok(Some(_))) {
                    tracing::debug!(
                        outbox_id = entry.id.as_i64(),
                        target_node = %entry.target_node,
                        "settled aborted in-flight message locally after concurrent revoke"
                    );
                    return None;
                }
            }
            let result = {
                let mut store = broker.store.lock().await;
                store.mark_outbox_failed(MarkOutboxFailedInput {
                    outbox_id: entry.id,
                    last_error: reason.clone(),
                    now,
                })
            };
            match result {
                Ok(_) => {
                    tracing::warn!(
                        outbox_id = entry.id.as_i64(),
                        target_node = %entry.target_node,
                        reason = %reason,
                        "dead-lettered federation outbox entry after permanent rejection"
                    );
                }
                Err(StorageError::Domain(DomainError::InvalidOutboxTransition {
                    current, ..
                })) => {
                    tracing::debug!(
                        outbox_id = entry.id.as_i64(),
                        current_state = %current,
                        "outbox entry transitioned concurrently before dead-letter update"
                    );
                }
                Err(err) => {
                    tracing::warn!(
                        outbox_id = entry.id.as_i64(),
                        error = %err,
                        "failed to dead-letter federation outbox entry"
                    );
                }
            }
            None
        }
        EntryDeliveryDecision::Retry {
            reason,
            next_hop_node,
        } => {
            if entry.envelope_kind == FederationEnvelopeKind::Message
                && entry.origin_node == federation.local_node
            {
                let settled = {
                    let mut store = broker.store.lock().await;
                    store.settle_aborted_send_with_queued_revoke(entry.id, now)
                };
                if matches!(settled, Ok(Some(_))) {
                    tracing::debug!(
                        outbox_id = entry.id.as_i64(),
                        target_node = %entry.target_node,
                        "settled failed in-flight message locally after concurrent revoke"
                    );
                    return None;
                }
            }
            let next_attempt = entry.attempts.saturating_add(1);
            let delay_ms = compute_retry_backoff_ms(
                next_attempt,
                federation.initial_backoff_ms,
                federation.max_backoff_ms,
                backoff_jitter_seed(entry.id, next_attempt),
            );
            let next_attempt_at = now.saturating_add_ms(delay_ms);
            let result = {
                let mut store = broker.store.lock().await;
                store.mark_outbox_retry(MarkOutboxRetryInput {
                    outbox_id: entry.id,
                    next_attempt_at,
                    last_error: reason.clone(),
                    next_hop_node,
                    now,
                })
            };
            match result {
                Ok(_) => {
                    tracing::debug!(
                        outbox_id = entry.id.as_i64(),
                        target_node = %entry.target_node,
                        attempts = next_attempt,
                        backoff_ms = delay_ms,
                        reason = %reason,
                        "scheduled federation outbox retry"
                    );
                    Some(HopCooldown {
                        last_failed_at: now,
                        cooldown_until: next_attempt_at,
                    })
                }
                Err(StorageError::Domain(DomainError::InvalidOutboxTransition {
                    current, ..
                })) => {
                    tracing::debug!(
                        outbox_id = entry.id.as_i64(),
                        current_state = %current,
                        "outbox entry transitioned concurrently before retry reschedule"
                    );
                    None
                }
                Err(err) => {
                    tracing::warn!(
                        outbox_id = entry.id.as_i64(),
                        error = %err,
                        "failed to schedule federation outbox retry"
                    );
                    Some(HopCooldown {
                        last_failed_at: now,
                        cooldown_until: next_attempt_at,
                    })
                }
            }
        }
    }
}

async fn run_relay_pull_loop(
    broker: BrokerService,
    federation: Arc<ResolvedFederationConfig>,
    client: FederationClient,
    relays: Vec<NodeId>,
    pull_batch_limit: usize,
    cancel: CancellationToken,
) {
    let interval = federation.relay_pull_interval();

    loop {
        if cancel.is_cancelled() {
            break;
        }
        for relay_node in &relays {
            if cancel.is_cancelled() {
                return;
            }
            drain_relay_peer(
                &broker,
                &federation,
                &client,
                relay_node,
                pull_batch_limit,
                &cancel,
            )
            .await;
        }

        tokio::select! {
            biased;
            () = cancel.cancelled() => break,
            () = tokio::time::sleep(interval) => {}
        }
    }
}

async fn drain_relay_peer(
    broker: &BrokerService,
    federation: &ResolvedFederationConfig,
    client: &FederationClient,
    relay_node: &NodeId,
    pull_batch_limit: usize,
    cancel: &CancellationToken,
) {
    let Some(relay_peer) = federation.peer(relay_node) else {
        return;
    };

    let mut after_id: Option<OutboxId> = None;
    for _page_idx in 0..MAX_RELAY_PULL_PAGES_PER_SWEEP {
        if cancel.is_cancelled() {
            return;
        }
        let request = PullRequest {
            after_id,
            limit: Some(pull_batch_limit),
            ack_outbox_ids: Vec::new(),
        };
        let page = tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            res = client.pull(&federation.local_node, relay_peer, &request) => match res {
                Ok(page) => page,
                Err(err) => {
                    tracing::debug!(
                        relay = %relay_node,
                        error = %err,
                        "federation relay pull failed; will retry on next pull interval"
                    );
                    return;
                }
            }
        };

        if page.envelopes.is_empty() {
            return;
        }

        let last_id = page.envelopes.last().map(|item| item.outbox_id);
        let mut ack_ids = Vec::with_capacity(page.envelopes.len());

        for pulled in page.envelopes {
            if cancel.is_cancelled() {
                return;
            }
            match broker
                .ingest_federation_envelope(relay_node, pulled.envelope)
                .await
            {
                Ok(_) => {
                    ack_ids.push(pulled.outbox_id);
                }
                Err(err) if should_ack_pulled_envelope_error(&err) => {
                    tracing::warn!(
                        relay = %relay_node,
                        outbox_id = pulled.outbox_id.as_i64(),
                        error = %err,
                        "permanently rejected pulled relay envelope; acknowledging on relay"
                    );
                    ack_ids.push(pulled.outbox_id);
                }
                Err(err) => {
                    tracing::warn!(
                        relay = %relay_node,
                        outbox_id = pulled.outbox_id.as_i64(),
                        error = %err,
                        "transient failure ingesting pulled relay envelope; leaving unacknowledged"
                    );
                }
            }
        }

        if !ack_ids.is_empty() && !cancel.is_cancelled() {
            let ack_req = PullAckRequest {
                outbox_ids: ack_ids,
            };
            let ack_result = tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                res = client.ack_pull(&federation.local_node, relay_peer, &ack_req) => res,
            };
            if let Err(err) = ack_result {
                tracing::debug!(
                    relay = %relay_node,
                    error = %err,
                    "federation relay pull ack failed; unacked envelopes will redeliver safely"
                );
                return;
            }
        }

        if !page.has_more {
            return;
        }
        match (after_id, last_id) {
            (Some(prev), Some(next)) if next <= prev => return,
            (_, Some(next)) => after_id = Some(next),
            (_, None) => return,
        }
    }

    tracing::warn!(
        relay = %relay_node,
        max_pages = MAX_RELAY_PULL_PAGES_PER_SWEEP,
        "reached per-sweep relay pull page cap; remaining envelopes will drain on next interval"
    );
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use url::Url;

    use crate::broker::ResolvedFederationPeer;
    use crate::config::FederationMode;
    use crate::core::{EnvelopeId, FederationEnvelopeKind, MessageId, SessionId, SessionSecret};

    use super::*;

    fn node(raw: &str) -> NodeId {
        NodeId::parse(raw).unwrap()
    }

    fn peer(
        id: &str,
        via: Option<&str>,
        trusted_relay: bool,
        relay_for: &[&str],
    ) -> ResolvedFederationPeer {
        ResolvedFederationPeer {
            node_id: node(id),
            url: Url::parse("http://127.0.0.1:7337").unwrap(),
            secret: SessionSecret::parse("peer-secret").unwrap(),
            secret_env: None,
            via: via.map(node),
            trusted_relay,
            relay_for_nodes: relay_for.iter().map(|n| node(n)).collect(),
        }
    }

    fn federation_cfg(
        local: &str,
        mode: FederationMode,
        peers: Vec<ResolvedFederationPeer>,
        default_relay: Option<&str>,
    ) -> ResolvedFederationConfig {
        ResolvedFederationConfig {
            local_node: node(local),
            mode,
            peers: peers.into_iter().map(|p| (p.node_id.clone(), p)).collect(),
            default_relay: default_relay.map(node),
            max_concurrent_peers: 4,
            request_timeout_ms: 10_000,
            initial_backoff_ms: 500,
            max_backoff_ms: 30_000,
            relay_pull_interval_seconds: 30,
        }
    }

    fn outbox_entry(
        id: i64,
        target: &str,
        next_hop: &str,
        attempts: u32,
        next_attempt_ms: i64,
        created_ms: i64,
    ) -> FederationOutboxEntry {
        let created_at = TimestampMs::new(created_ms).unwrap();
        let next_attempt_at = TimestampMs::new(next_attempt_ms).unwrap();
        FederationOutboxEntry {
            id: OutboxId::new(id).unwrap(),
            envelope_kind: FederationEnvelopeKind::Message,
            target_node: node(target),
            next_hop_node: node(next_hop),
            origin_node: node("laptop-1"),
            origin_message_id: Some(MessageId::new(id).unwrap()),
            envelope_id: EnvelopeId::from_timestamp_and_counter(
                created_at,
                u64::try_from(id).unwrap(),
            )
            .unwrap(),
            local_message_id: Some(MessageId::new(id).unwrap()),
            payload_json: "{}".to_owned(),
            state: FederationOutboxState::Pending,
            attempts,
            next_attempt_at,
            last_error: None,
            created_at,
            updated_at: created_at,
        }
    }

    #[test]
    fn compute_retry_backoff_ms_is_deterministic_exponential_and_clamped() {
        let initial = 500;
        let max = 30_000;

        for attempt in [0, 1, 2, 3, 4, 8, 20, u32::MAX] {
            for id in 1..=25 {
                let seed = backoff_jitter_seed(OutboxId::new(id).unwrap(), attempt);
                let delay = compute_retry_backoff_ms(attempt, initial, max, seed);
                assert!(
                    (initial..=max).contains(&delay),
                    "attempt={attempt} id={id} produced out-of-bounds delay {delay}"
                );
                // Deterministic across repeated invocations.
                assert_eq!(delay, compute_retry_backoff_ms(attempt, initial, max, seed));
            }
        }

        // Fixed equal bounds always return exact value.
        assert_eq!(compute_retry_backoff_ms(1, 50, 50, 12345), 50);
        assert_eq!(compute_retry_backoff_ms(6, 50, 50, 99999), 50);

        // Exponential growth: attempt 4 base (4000ms ±20%) strictly exceeds attempt 1 base (500ms ±20%).
        let seed_a = backoff_jitter_seed(OutboxId::new(1).unwrap(), 1);
        let seed_b = backoff_jitter_seed(OutboxId::new(1).unwrap(), 4);
        assert!(
            compute_retry_backoff_ms(4, initial, max, seed_b)
                > compute_retry_backoff_ms(1, initial, max, seed_a)
        );
    }

    #[test]
    fn compute_claim_lease_ms_covers_direct_plus_fallback_timeouts() {
        assert_eq!(compute_claim_lease_ms(10_000, 2), 25_000);
        assert_eq!(compute_claim_lease_ms(10_000, 1), 15_000);
        assert_eq!(compute_claim_lease_ms(500, 2), 1_500);
        assert_eq!(compute_claim_lease_ms(100, 1), MIN_CLAIM_LEASE_MS);
    }

    #[test]
    fn select_delivery_hops_orders_direct_then_fallback_and_disables_relay_chaining() {
        let cfg = federation_cfg(
            "laptop-1",
            FederationMode::Peer,
            vec![
                peer("laptop-2", Some("relay"), false, &[]),
                peer("laptop-3", None, false, &[]),
                peer("relay", None, true, &["laptop-2", "laptop-3"]),
            ],
            Some("relay"),
        );

        // Direct peer + explicit via relay -> [Direct(laptop-2), Relay(relay)].
        let entry_direct_via = outbox_entry(1, "laptop-2", "laptop-2", 0, 1_000, 1_000);
        assert_eq!(
            select_delivery_hops(&cfg, &entry_direct_via),
            vec![
                DeliveryHop::Direct(node("laptop-2")),
                DeliveryHop::Relay(node("relay")),
            ]
        );

        // Direct peer + default_relay -> [Direct(laptop-3), Relay(relay)].
        let entry_direct_default = outbox_entry(2, "laptop-3", "laptop-3", 0, 1_000, 1_000);
        assert_eq!(
            select_delivery_hops(&cfg, &entry_direct_default),
            vec![
                DeliveryHop::Direct(node("laptop-3")),
                DeliveryHop::Relay(node("relay")),
            ]
        );

        // Target is the relay itself -> [Direct(relay)] only (no self fallback).
        let entry_to_relay = outbox_entry(3, "relay", "relay", 0, 1_000, 1_000);
        assert_eq!(
            select_delivery_hops(&cfg, &entry_to_relay),
            vec![DeliveryHop::Direct(node("relay"))]
        );

        // Remote target reachable only via default_relay -> [Relay(relay)].
        let entry_relay_only = outbox_entry(4, "laptop-9", "relay", 0, 1_000, 1_000);
        assert_eq!(
            select_delivery_hops(&cfg, &entry_relay_only),
            vec![DeliveryHop::Relay(node("relay"))]
        );

        // Relay mode never chains to another fallback relay.
        let relay_cfg = federation_cfg(
            "relay",
            FederationMode::Relay,
            vec![
                peer("laptop-2", Some("other-relay"), false, &[]),
                peer("other-relay", None, true, &[]),
            ],
            Some("other-relay"),
        );
        let relay_entry = outbox_entry(5, "laptop-2", "laptop-2", 0, 1_000, 1_000);
        assert_eq!(
            select_delivery_hops(&relay_cfg, &relay_entry),
            vec![DeliveryHop::Direct(node("laptop-2"))]
        );
    }

    #[test]
    fn evaluate_hop_outcome_handles_direct_fallback_permanent_and_relay_custody() {
        let target = node("laptop-2");
        let direct_hop = DeliveryHop::Direct(target.clone());
        let relay_hop = DeliveryHop::Relay(node("relay"));

        // Direct 200 OK on Message -> destination_confirmed = true.
        assert_eq!(
            evaluate_hop_outcome(
                FederationEnvelopeKind::Message,
                &target,
                &direct_hop,
                &IngestDeliveryOutcome::Accepted {
                    deduplicated: false,
                    remote_message_id: Some(MessageId::new(1).unwrap()),
                    revoked: None,
                    state: None,
                    delivered_at: None,
                },
                true,
                false,
                None,
            ),
            HopStep::Done(EntryDeliveryDecision::Delivered {
                destination_confirmed: true,
                accepted_hop: target.clone(),
                revoke_reconciliation: None,
            })
        );

        // Relay 200 OK cancelling buffered message on Revoke -> destination_confirmed = true + ConfirmedRevoked.
        assert_eq!(
            evaluate_hop_outcome(
                FederationEnvelopeKind::Revoke,
                &target,
                &relay_hop,
                &IngestDeliveryOutcome::Accepted {
                    deduplicated: false,
                    remote_message_id: None,
                    revoked: Some(true),
                    state: Some(DeliveryState::Revoked),
                    delivered_at: None,
                },
                false,
                true,
                None,
            ),
            HopStep::Done(EntryDeliveryDecision::Delivered {
                destination_confirmed: true,
                accepted_hop: node("relay"),
                revoke_reconciliation: Some(RevokeReconciliation::ConfirmedRevoked),
            })
        );

        // Negative F3 check: Relay 200 OK carrying `revoked: true` on a `Message` envelope
        // MUST NOT promote `destination_confirmed` or produce `revoke_reconciliation`!
        assert_eq!(
            evaluate_hop_outcome(
                FederationEnvelopeKind::Message,
                &target,
                &relay_hop,
                &IngestDeliveryOutcome::Accepted {
                    deduplicated: false,
                    remote_message_id: None,
                    revoked: Some(true),
                    state: Some(DeliveryState::Revoked),
                    delivered_at: None,
                },
                false,
                true,
                None,
            ),
            HopStep::Done(EntryDeliveryDecision::Delivered {
                destination_confirmed: false,
                accepted_hop: node("relay"),
                revoke_reconciliation: None,
            })
        );

        // Direct 200 OK revoke racing recipient delivery -> RacedDelivered.
        let delivered_at = TimestampMs::new(42_000).unwrap();
        assert_eq!(
            evaluate_hop_outcome(
                FederationEnvelopeKind::Revoke,
                &target,
                &direct_hop,
                &IngestDeliveryOutcome::Accepted {
                    deduplicated: false,
                    remote_message_id: Some(MessageId::new(2).unwrap()),
                    revoked: Some(false),
                    state: Some(DeliveryState::Delivered),
                    delivered_at: Some(delivered_at),
                },
                true,
                false,
                None,
            ),
            HopStep::Done(EntryDeliveryDecision::Delivered {
                destination_confirmed: true,
                accepted_hop: target.clone(),
                revoke_reconciliation: Some(RevokeReconciliation::RacedDelivered { delivered_at }),
            })
        );

        // Negative F3 check: Relay 200 OK carrying `revoked: false, state: "delivered", delivered_at`
        // on a `Revoke` envelope MUST NOT produce `RacedDelivered` or `destination_confirmed: true`!
        assert_eq!(
            evaluate_hop_outcome(
                FederationEnvelopeKind::Revoke,
                &target,
                &relay_hop,
                &IngestDeliveryOutcome::Accepted {
                    deduplicated: false,
                    remote_message_id: None,
                    revoked: Some(false),
                    state: Some(DeliveryState::Delivered),
                    delivered_at: Some(delivered_at),
                },
                false,
                true,
                None,
            ),
            HopStep::Done(EntryDeliveryDecision::Delivered {
                destination_confirmed: false,
                accepted_hop: node("relay"),
                revoke_reconciliation: None,
            })
        );

        // Direct permanent 403 -> DeadLetter immediately without trying fallback relay!
        assert_eq!(
            evaluate_hop_outcome(
                FederationEnvelopeKind::Message,
                &target,
                &direct_hop,
                &IngestDeliveryOutcome::Permanent {
                    status: 403,
                    reason: "policy denied".to_owned(),
                },
                true,
                false,
                None,
            ),
            HopStep::Done(EntryDeliveryDecision::DeadLetter {
                reason: "HTTP 403: policy denied".to_owned(),
            })
        );

        // Direct retryable with fallback relay -> TryFallback immediately.
        assert_eq!(
            evaluate_hop_outcome(
                FederationEnvelopeKind::Message,
                &target,
                &direct_hop,
                &IngestDeliveryOutcome::Retryable {
                    status: None,
                    reason: "connection refused".to_owned(),
                },
                true,
                false,
                None,
            ),
            HopStep::TryFallback {
                direct_reason: "connection refused".to_owned(),
            }
        );

        // Fallback relay 202 Accepted -> Delivered { destination_confirmed: false }.
        assert_eq!(
            evaluate_hop_outcome(
                FederationEnvelopeKind::Message,
                &target,
                &relay_hop,
                &IngestDeliveryOutcome::Relayed {
                    deduplicated: false,
                },
                false,
                true,
                None,
            ),
            HopStep::Done(EntryDeliveryDecision::Delivered {
                destination_confirmed: false,
                accepted_hop: node("relay"),
                revoke_reconciliation: None,
            })
        );

        // Fallback relay 403 after direct was only transiently unreachable -> Retry (not DeadLetter).
        assert!(matches!(
            evaluate_hop_outcome(
                FederationEnvelopeKind::Message,
                &target,
                &relay_hop,
                &IngestDeliveryOutcome::Permanent {
                    status: 403,
                    reason: "relay misconfigured".to_owned(),
                },
                false,
                true,
                None,
            ),
            HopStep::Done(EntryDeliveryDecision::Retry { .. })
        ));

        // Relay-only route (no direct peer) 403 -> DeadLetter immediately.
        assert_eq!(
            evaluate_hop_outcome(
                FederationEnvelopeKind::Message,
                &target,
                &relay_hop,
                &IngestDeliveryOutcome::Permanent {
                    status: 403,
                    reason: "unknown downstream peer".to_owned(),
                },
                false,
                false,
                None,
            ),
            HopStep::Done(EntryDeliveryDecision::DeadLetter {
                reason: "HTTP 403: unknown downstream peer".to_owned(),
            })
        );
    }

    #[test]
    fn collect_relay_pull_peers_and_pull_ack_error_classification() {
        let peer_cfg = federation_cfg(
            "laptop-2",
            FederationMode::Peer,
            vec![
                peer("laptop-1", None, false, &[]),
                peer("relay-b", None, true, &["laptop-1"]),
                peer("relay-a", None, false, &[]),
            ],
            Some("relay-a"),
        );
        assert_eq!(
            collect_relay_pull_peers(&peer_cfg),
            vec![node("relay-a"), node("relay-b")]
        );

        let relay_cfg = federation_cfg(
            "relay-a",
            FederationMode::Relay,
            vec![peer("relay-b", None, true, &[])],
            Some("relay-b"),
        );
        assert!(collect_relay_pull_peers(&relay_cfg).is_empty());

        // Permanent rejections ack cleanly.
        assert!(should_ack_pulled_envelope_error(
            &FederationIngestError::PolicyDenied {
                from_session: SessionId::parse("hank@laptop-1").unwrap(),
                reason: "denied".to_owned(),
            }
        ));
        assert!(should_ack_pulled_envelope_error(
            &FederationIngestError::SpoofedOriginNode {
                authenticated_peer: node("relay"),
                origin_node: node("rogue"),
            }
        ));
        assert!(should_ack_pulled_envelope_error(
            &FederationIngestError::UnknownTargetSession {
                target: SessionId::parse("ghost").unwrap(),
            }
        ));

        // Transient storage/clock errors MUST NOT ack.
        assert!(!should_ack_pulled_envelope_error(
            &FederationIngestError::Storage(StorageError::Io {
                path: "db".to_owned(),
                message: "disk busy".to_owned(),
            })
        ));
        assert!(!should_ack_pulled_envelope_error(
            &FederationIngestError::UnsupportedEnvelopeKind {
                kind: FederationEnvelopeKind::Revoke,
            }
        ));
    }

    #[test]
    fn plan_outbox_dispatch_enforces_concurrency_cooldowns_and_fresh_send_probes() {
        let now = TimestampMs::new(10_000).unwrap();
        let entries = vec![
            outbox_entry(1, "peer-a", "peer-a", 1, 10_000, 9_000),
            outbox_entry(2, "peer-b", "peer-b", 0, 9_500, 9_500),
            outbox_entry(3, "peer-c", "peer-c", 0, 10_000, 10_000),
            outbox_entry(4, "peer-d", "peer-d", 1, 12_500, 9_000),
        ];

        // Cap concurrency at 2: earliest due peers `peer-b` (9500) and `peer-a` (10000, id 1) win.
        let plan = plan_outbox_dispatch(&entries, &BTreeSet::new(), &BTreeMap::new(), now, 2);
        assert_eq!(plan.due_hops, vec![node("peer-b"), node("peer-a")]);
        assert_eq!(plan.next_wakeup_at, Some(TimestampMs::new(12_500).unwrap()));

        // Cooldown suppresses old backlog on `peer-a`, while a brand-new entry created after
        // `last_failed_at` probes immediately.
        let cooldowns = BTreeMap::from([(
            node("peer-a"),
            HopCooldown {
                last_failed_at: TimestampMs::new(10_000).unwrap(),
                cooldown_until: TimestampMs::new(15_000).unwrap(),
            },
        )]);
        let old_backlog = vec![
            outbox_entry(1, "peer-a", "peer-a", 1, 15_000, 9_000),
            outbox_entry(2, "peer-a", "peer-a", 0, 9_500, 9_500),
        ];
        let suppressed = plan_outbox_dispatch(
            &old_backlog,
            &BTreeSet::new(),
            &cooldowns,
            TimestampMs::new(10_100).unwrap(),
            4,
        );
        assert!(suppressed.due_hops.is_empty());
        assert_eq!(
            suppressed.next_wakeup_at,
            Some(TimestampMs::new(15_000).unwrap())
        );

        let mut with_fresh = old_backlog;
        with_fresh.push(outbox_entry(3, "peer-a", "peer-a", 0, 10_100, 10_100));
        let fresh_probe = plan_outbox_dispatch(
            &with_fresh,
            &BTreeSet::new(),
            &cooldowns,
            TimestampMs::new(10_100).unwrap(),
            4,
        );
        assert_eq!(fresh_probe.due_hops, vec![node("peer-a")]);
    }
}
