//! Storage effect boundary with an in-memory fake for tests and WAL-mode SQLite for runtime.

pub mod sqlite;

#[cfg(test)]
mod contract_tests;

use std::collections::{BTreeMap, BTreeSet};

use crate::core::{
    AckMessageInput, AckRelayEnvelopesInput, AlertSweepKind, AlertSweepOutcome,
    ApplyDeliveryReceiptInput, ApplyDeliveryReceiptStatus, ApplyFederatedAckInput,
    ApplyFederatedAckStatus, ApplyRemoteRevokeRequestInput, ApplyRemoteRevokeStatus, BrokerState,
    ClaimOutboxEntriesInput, DomainError, EnqueueFederatedSendInput, EnqueueRelayEnvelopeInput,
    FederationOutboxEntry, FederationOutboxState, IngestFederatedMessageInput,
    MarkOutboxDeliveredInput, MarkOutboxFailedInput, MarkOutboxRetryInput, MessageHistoryQuery,
    MessageId, MessageRecord, OutboxId, PeerSummary, PullRelayEnvelopesInput, Query, QueryResponse,
    ReconcileOriginRevokeInput, ReconcileOriginRevokeStatus, RedeliveryPolicy, RegisterInput,
    RelayRevokeInput, RelayRevokeStatus, ResolvedOutboundSummary, ReverseSyncContext,
    RevokeMessageInput, SendMessageInput, SessionId, SessionRecord, SessionSecret, TimestampMs,
};
pub use crate::core::{
    CallerAwarenessOrder, CallerAwarenessRequest, RawCallerAwareness, RawPendingOutbound,
    StorageQueryContext,
};

/// Default TTL in seconds after which detached `mcp_sessions` rows are pruned.
pub const DEFAULT_DETACHED_MCP_SESSION_TTL_SECONDS: u64 = 3600;

/// Default maximum number of detached `mcp_sessions` rows retained before evicting the oldest.
pub const DEFAULT_MAX_DETACHED_MCP_SESSIONS: usize = 1024;

/// Persisted Streamable HTTP MCP transport session state used to transparently
/// restore `Mcp-Session-Id` connections across broker restarts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredMcpSession {
    pub mcp_session_id: String,
    pub initialize_params_json: String,
    pub bound_session_id: Option<SessionId>,
    pub session_epoch: u64,
    pub updated_at_ms: TimestampMs,
}

/// Result of registering or refreshing a session in the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredRegistration {
    pub session: SessionRecord,
    pub session_secret: SessionSecret,
    pub created: bool,
    pub superseded_existing: bool,
}

/// Result of storing (or deduplicating) a peer-to-peer message in the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredMessage {
    pub message: MessageRecord,
    pub deduplicated: bool,
}

/// Result of atomically storing (or deduplicating) an outbound federated message mirror and
/// its paired `federation_outbox` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredFederatedSend {
    pub message: MessageRecord,
    pub outbox: FederationOutboxEntry,
    pub deduplicated: bool,
}

/// Result of storing (or deduplicating) a relay-custody `federation_outbox` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredOutboxEntry {
    pub entry: FederationOutboxEntry,
    pub deduplicated: bool,
}

/// Result of marking a `federation_outbox` entry delivered or relayed, including any updated
/// local mirror message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxDeliveryOutcome {
    pub entry: FederationOutboxEntry,
    pub local_message: Option<MessageRecord>,
}

/// Result of revoking a message, distinguishing guaranteed local cancellation from best-effort
/// remote `revoke` tombstone queueing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredRevoke {
    pub message: MessageRecord,
    pub remote_revoke_queued: bool,
    pub revoke_outbox: Option<FederationOutboxEntry>,
}

/// Result of draining pending unread messages alongside any atomically enqueued reverse
/// `delivery_receipt` outbox entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredDrainUnread {
    pub delivered: Vec<MessageRecord>,
    pub reverse_outbox: Vec<FederationOutboxEntry>,
}

/// Result of claiming a matching correlated reply alongside any atomically enqueued reverse
/// `delivery_receipt` outbox entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredDrainReply {
    pub reply: Option<MessageRecord>,
    pub reverse_outbox: Option<FederationOutboxEntry>,
}

/// Result of acknowledging a message alongside any atomically enqueued reverse `ack` outbox entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredAck {
    pub message: MessageRecord,
    pub reverse_outbox: Option<FederationOutboxEntry>,
}

/// Evaluation context passed to [`BrokerStore::claim_and_enqueue_due_alerts`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlertSweepContext<'a> {
    /// Wall-clock sweep timestamp in Unix milliseconds.
    pub now: TimestampMs,
    /// Maximum number of due rows to claim in this batch.
    pub limit: usize,
    /// Session liveness TTL in seconds used to classify sender eligibility and recipient status.
    pub session_ttl_seconds: u64,
    /// Live set of sessions currently holding an active in-process waiter or push channel.
    pub active_listeners: &'a BTreeSet<SessionId>,
}

/// Typed storage errors.
#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error(transparent)]
    Domain(#[from] DomainError),
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("metadata serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("failed to create database directory {path}: {message}")]
    Io { path: String, message: String },
    #[error(
        "database schema version {found} is newer than supported version {supported}; upgrade agentelegraph before opening this database"
    )]
    SchemaVersionTooNew { found: i64, supported: i64 },
    #[error("unsupported storage operation: {0}")]
    Unsupported(&'static str),
}

/// Effect boundary separating persistence from the pure core and MCP handlers.
///
/// Reads take `&self` and mutations take `&mut self`.
pub trait BrokerStore: Send {
    fn health_check(&self) -> Result<(), StorageError>;

    fn list_sessions(
        &self,
        now: TimestampMs,
        ttl_seconds: u64,
    ) -> Result<Vec<PeerSummary>, StorageError>;

    fn get_session(&self, session_id: &SessionId) -> Result<Option<SessionRecord>, StorageError>;

    fn verify_session_secret(
        &self,
        session_id: &SessionId,
        secret: &SessionSecret,
    ) -> Result<bool, StorageError>;

    fn list_messages(
        &self,
        query: &MessageHistoryQuery,
    ) -> Result<Vec<MessageRecord>, StorageError>;

    fn get_message(
        &self,
        caller_session: &SessionId,
        message_id: MessageId,
    ) -> Result<MessageRecord, StorageError>;

    /// Executes a strictly read-only, non-destructive uniform [`Query`] against the store.
    fn query(
        &self,
        query: &Query,
        ctx: &StorageQueryContext<'_>,
    ) -> Result<QueryResponse, StorageError>;

    /// Returns a strictly read-only, bounded snapshot of the caller's still-pending outbound
    /// messages alongside total pending outbound and inbound counts.
    fn caller_awareness(
        &self,
        request: &CallerAwarenessRequest<'_>,
    ) -> Result<RawCallerAwareness, StorageError>;

    /// Idempotently stamps `unread_surfaced_at = Some(now)` on still-`pending` outbound
    /// messages owned by `from_session` whose `id` is in `message_ids` and whose
    /// `unread_surfaced_at` is currently `None`.
    ///
    /// Returns the number of newly marked rows.
    fn mark_outbound_unread_surfaced(
        &mut self,
        from_session: &SessionId,
        message_ids: &[MessageId],
        now: TimestampMs,
    ) -> Result<usize, StorageError>;

    /// Atomically selects all previously surfaced outbound messages sent by `from_session`
    /// (`unread_surfaced_at IS NOT NULL`, `unread_resolved_notified_at IS NULL`) that have
    /// reached `delivered` or `revoked`, ordered by `id ASC`, stamps
    /// `unread_resolved_notified_at = Some(now)` on those rows, and returns their summaries.
    fn claim_resolved_outbound_unreads(
        &mut self,
        from_session: &SessionId,
        now: TimestampMs,
    ) -> Result<Vec<ResolvedOutboundSummary>, StorageError>;

    fn ack_message(&mut self, input: AckMessageInput) -> Result<MessageRecord, StorageError>;

    /// Atomically acknowledges a message and, when acknowledging an inbound federated message
    /// with `reverse_sync` supplied, enqueues its reverse `ack` envelope in `federation_outbox`.
    fn ack_message_with_reverse_sync(
        &mut self,
        input: AckMessageInput,
        reverse_sync: Option<&ReverseSyncContext>,
    ) -> Result<StoredAck, StorageError>;

    fn register(&mut self, input: RegisterInput) -> Result<StoredRegistration, StorageError>;

    fn mark_session_exited(
        &mut self,
        session_id: &SessionId,
        exited_at: TimestampMs,
    ) -> Result<bool, StorageError>;

    fn send_message(&mut self, input: SendMessageInput) -> Result<StoredMessage, StorageError>;

    /// Atomically enqueues every message in `inputs` within a single transaction.
    ///
    /// If any message fails validation, target lookup, or persistence, the entire batch rolls back
    /// with zero partial writes.
    fn send_messages_batch(
        &mut self,
        inputs: Vec<SendMessageInput>,
    ) -> Result<Vec<StoredMessage>, StorageError>;

    /// Atomically persists an outbound federated message mirror (`DeliveryStatus::QueuedForPeer`)
    /// alongside its `federation_outbox` entry inside one transaction.
    fn enqueue_federated_send(
        &mut self,
        input: EnqueueFederatedSendInput,
    ) -> Result<StoredFederatedSend, StorageError>;

    /// Idempotently inserts an inbound remote message keyed by `(origin_node, envelope_id)`,
    /// validating local `to_session` existence inside the transaction.
    fn ingest_federated_message(
        &mut self,
        input: IngestFederatedMessageInput,
    ) -> Result<StoredMessage, StorageError>;

    /// Deduplicated relay-custody insertion into `federation_outbox` by
    /// `(origin_node, envelope_id, envelope_kind, target_node)` without touching local `messages`.
    fn enqueue_relay_envelope(
        &mut self,
        input: EnqueueRelayEnvelopeInput,
    ) -> Result<StoredOutboxEntry, StorageError>;

    /// Atomically claims bounded due `Pending` `federation_outbox` rows ordered by
    /// `(next_attempt_at ASC, id ASC)` and advances their lease (`next_attempt_at`).
    fn claim_due_outbox_entries(
        &mut self,
        input: &ClaimOutboxEntriesInput,
    ) -> Result<Vec<FederationOutboxEntry>, StorageError>;

    /// Marks an outbox row `Delivered` (`destination_confirmed = true`, transitioning any paired
    /// local `QueuedForPeer` message to `Pending`) or `Relayed` (`destination_confirmed = false`).
    fn mark_outbox_delivered(
        &mut self,
        input: MarkOutboxDeliveredInput,
    ) -> Result<OutboxDeliveryOutcome, StorageError>;

    /// Increments `attempts` and reschedules a `Pending` outbox row after a transient error.
    fn mark_outbox_retry(
        &mut self,
        input: MarkOutboxRetryInput,
    ) -> Result<FederationOutboxEntry, StorageError>;

    /// Transitions a `Pending` outbox row to `DeadLetter` after a permanent rejection.
    fn mark_outbox_failed(
        &mut self,
        input: MarkOutboxFailedInput,
    ) -> Result<FederationOutboxEntry, StorageError>;

    /// Non-destructively pulls bounded `Pending` relay envelopes addressed to `input.target_node`
    /// ordered by `id ASC` so crash-interrupted pulls redeliver safely until acknowledged.
    fn pull_relay_envelopes(
        &self,
        input: &PullRelayEnvelopesInput,
    ) -> Result<Vec<FederationOutboxEntry>, StorageError>;

    /// Idempotently marks acknowledged `Pending` relay envelopes for `input.target_node` as
    /// `Delivered`, returning the count of newly acknowledged entries.
    fn ack_relay_envelopes(&mut self, input: AckRelayEnvelopesInput)
    -> Result<usize, StorageError>;

    /// Retrieves a single `federation_outbox` entry by identifier.
    fn get_outbox_entry(
        &self,
        outbox_id: OutboxId,
    ) -> Result<Option<FederationOutboxEntry>, StorageError>;

    /// Lists up to `limit` `federation_outbox` entries (optionally filtered by `state`),
    /// ordered deterministically by `id ASC`.
    fn list_outbox_entries(
        &self,
        state: Option<FederationOutboxState>,
        limit: usize,
    ) -> Result<Vec<FederationOutboxEntry>, StorageError>;

    /// Idempotently applies an inbound reverse `delivery_receipt` on the origin node.
    fn apply_federated_delivery_receipt(
        &mut self,
        input: ApplyDeliveryReceiptInput,
    ) -> Result<ApplyDeliveryReceiptStatus, StorageError>;

    /// Idempotently and monotonically applies an inbound reverse `ack` on the origin node.
    fn apply_federated_ack(
        &mut self,
        input: ApplyFederatedAckInput,
    ) -> Result<ApplyFederatedAckStatus, StorageError>;

    /// Applies an inbound forward `revoke` tombstone on the destination node.
    fn apply_remote_revoke_request(
        &mut self,
        input: ApplyRemoteRevokeRequestInput,
    ) -> Result<ApplyRemoteRevokeStatus, StorageError>;

    /// Reconciles an origin outbound message after receiving revoke confirmation.
    fn reconcile_origin_revoke(
        &mut self,
        input: ReconcileOriginRevokeInput,
    ) -> Result<ReconcileOriginRevokeStatus, StorageError>;

    /// Cancels a still-buffered `message` on a `relay` or forwards the `revoke` tombstone onward.
    fn cancel_relay_message_or_enqueue_revoke(
        &mut self,
        input: RelayRevokeInput,
    ) -> Result<RelayRevokeStatus, StorageError>;

    /// Atomically settles an aborted origin `Message` send (`Retry` or `DeadLetter`, never handed
    /// off) when a concurrent `revoke_message` queued a `Pending` `Revoke` tombstone while the
    /// send was in flight.
    fn settle_aborted_send_with_queued_revoke(
        &mut self,
        message_outbox_id: OutboxId,
        now: TimestampMs,
    ) -> Result<Option<MessageRecord>, StorageError>;

    fn drain_unread(
        &mut self,
        session_id: &SessionId,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
    ) -> Result<Vec<MessageRecord>, StorageError>;

    /// Atomically drains pending messages and enqueues reverse `delivery_receipt` outbox entries
    /// for drained inbound federated messages when `reverse_sync` is supplied.
    fn drain_unread_with_reverse_sync(
        &mut self,
        session_id: &SessionId,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
        reverse_sync: Option<&ReverseSyncContext>,
    ) -> Result<StoredDrainUnread, StorageError>;

    fn drain_matching_reply(
        &mut self,
        to_session: &SessionId,
        from_session: &SessionId,
        thread_id: Option<&str>,
        since: TimestampMs,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
    ) -> Result<Option<MessageRecord>, StorageError>;

    /// Atomically claims a matching correlated reply and enqueues its reverse `delivery_receipt`
    /// outbox entry when the claimed reply is an inbound federated message.
    #[allow(clippy::too_many_arguments)]
    fn drain_matching_reply_with_reverse_sync(
        &mut self,
        to_session: &SessionId,
        from_session: &SessionId,
        thread_id: Option<&str>,
        since: TimestampMs,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
        reverse_sync: Option<&ReverseSyncContext>,
    ) -> Result<StoredDrainReply, StorageError>;

    fn revoke_message(
        &mut self,
        from_session: &SessionId,
        message_id: MessageId,
        now: TimestampMs,
    ) -> Result<MessageRecord, StorageError>;

    /// Revokes an outbound message locally when pre-handoff or atomically enqueues a best-effort
    /// remote `revoke` tombstone when post-handoff.
    fn revoke_message_with_routing(
        &mut self,
        input: RevokeMessageInput,
    ) -> Result<StoredRevoke, StorageError>;

    /// Atomically selects up to `limit` pending messages whose `unread_alert_at <= now` and
    /// `unread_alert_sent_at` is `None`, ordered by `(unread_alert_at ASC, id ASC)`, records
    /// `unread_alert_sent_at = Some(now)`, and returns the claimed records.
    fn claim_due_unread_alerts(
        &mut self,
        now: TimestampMs,
        limit: usize,
    ) -> Result<Vec<MessageRecord>, StorageError>;

    /// Atomically selects up to `limit` delivered `require_ack` messages in `AckState::Started`
    /// whose `ack_deadline_at_ms <= now` and `ack_expiry_alert_sent_at` is `None`, ordered by
    /// `(ack_deadline_at_ms ASC, id ASC)`, records `ack_expiry_alert_sent_at = Some(now)`, and
    /// returns the claimed records.
    fn claim_due_ack_expiry_alerts(
        &mut self,
        now: TimestampMs,
        limit: usize,
    ) -> Result<Vec<MessageRecord>, StorageError>;

    /// Atomically claims up to `ctx.limit` due alerts of `kind` and enqueues synthetic broker
    /// notifications for all eligible senders within a single transaction.
    ///
    /// If any notification build or insert fails, both the claim stamps and any synthetic alerts
    /// inserted in the batch roll back atomically.
    fn claim_and_enqueue_due_alerts(
        &mut self,
        kind: AlertSweepKind,
        ctx: &AlertSweepContext<'_>,
    ) -> Result<AlertSweepOutcome, StorageError>;

    fn prune_expired(&mut self, now: TimestampMs, ttl_seconds: u64) -> Result<usize, StorageError>;

    fn load_mcp_session(
        &self,
        mcp_session_id: &str,
    ) -> Result<Option<StoredMcpSession>, StorageError>;

    fn save_mcp_session(&mut self, session: &StoredMcpSession) -> Result<(), StorageError>;

    fn bind_mcp_session(
        &mut self,
        mcp_session_id: &str,
        bound_session_id: &SessionId,
        session_epoch: u64,
        updated_at_ms: TimestampMs,
    ) -> Result<(), StorageError>;

    fn delete_mcp_session(&mut self, mcp_session_id: &str) -> Result<(), StorageError>;

    /// Counts persisted `mcp_sessions` rows bound to `(session_id, session_epoch)`.
    fn count_mcp_sessions_for_binding(
        &self,
        session_id: &SessionId,
        session_epoch: u64,
    ) -> Result<usize, StorageError>;

    /// Prunes detached `mcp_sessions` rows (unbound or referencing a missing/exited/superseded
    /// session) older than `ttl_seconds` relative to `now`, then evicts the oldest remaining
    /// detached rows beyond `max_detached`.
    fn prune_detached_mcp_sessions(
        &mut self,
        now: TimestampMs,
        ttl_seconds: u64,
        max_detached: usize,
    ) -> Result<usize, StorageError>;
}

/// In-memory fake backed directly by the pure `BrokerState` for fast unit tests.
#[derive(Debug, Default)]
pub struct InMemoryStore {
    state: BrokerState,
    mcp_sessions: BTreeMap<String, StoredMcpSession>,
}

impl InMemoryStore {
    pub fn new() -> Self {
        Self {
            state: BrokerState::new(),
            mcp_sessions: BTreeMap::new(),
        }
    }
}

impl BrokerStore for InMemoryStore {
    fn health_check(&self) -> Result<(), StorageError> {
        Ok(())
    }

    fn list_sessions(
        &self,
        now: TimestampMs,
        ttl_seconds: u64,
    ) -> Result<Vec<PeerSummary>, StorageError> {
        Ok(self.state.list_sessions(now, ttl_seconds))
    }

    fn get_session(&self, session_id: &SessionId) -> Result<Option<SessionRecord>, StorageError> {
        Ok(self.state.sessions.get(session_id).cloned())
    }

    fn verify_session_secret(
        &self,
        session_id: &SessionId,
        secret: &SessionSecret,
    ) -> Result<bool, StorageError> {
        Ok(self.state.verify_session_secret(session_id, secret))
    }

    fn list_messages(
        &self,
        query: &MessageHistoryQuery,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        Ok(self.state.list_messages(query))
    }

    fn get_message(
        &self,
        caller_session: &SessionId,
        message_id: MessageId,
    ) -> Result<MessageRecord, StorageError> {
        Ok(self.state.get_message(caller_session, message_id)?)
    }

    fn query(
        &self,
        query: &Query,
        ctx: &StorageQueryContext<'_>,
    ) -> Result<QueryResponse, StorageError> {
        Ok(self.state.query(query, ctx)?)
    }

    fn caller_awareness(
        &self,
        request: &CallerAwarenessRequest<'_>,
    ) -> Result<RawCallerAwareness, StorageError> {
        Ok(self.state.caller_awareness(request))
    }

    fn mark_outbound_unread_surfaced(
        &mut self,
        from_session: &SessionId,
        message_ids: &[MessageId],
        now: TimestampMs,
    ) -> Result<usize, StorageError> {
        let outcome = self
            .state
            .mark_outbound_unread_surfaced(from_session, message_ids, now);
        self.state = outcome.state;
        Ok(outcome.marked_count)
    }

    fn claim_resolved_outbound_unreads(
        &mut self,
        from_session: &SessionId,
        now: TimestampMs,
    ) -> Result<Vec<ResolvedOutboundSummary>, StorageError> {
        let outcome = self
            .state
            .claim_resolved_outbound_unreads(from_session, now);
        self.state = outcome.state;
        Ok(outcome.resolved)
    }

    fn ack_message(&mut self, input: AckMessageInput) -> Result<MessageRecord, StorageError> {
        Ok(self.ack_message_with_reverse_sync(input, None)?.message)
    }

    fn ack_message_with_reverse_sync(
        &mut self,
        input: AckMessageInput,
        reverse_sync: Option<&ReverseSyncContext>,
    ) -> Result<StoredAck, StorageError> {
        let outcome = self
            .state
            .ack_message_with_reverse_sync(input, reverse_sync)?;
        self.state = outcome.state;
        Ok(StoredAck {
            message: outcome.message,
            reverse_outbox: outcome.reverse_outbox,
        })
    }

    fn register(&mut self, input: RegisterInput) -> Result<StoredRegistration, StorageError> {
        let outcome = self.state.register(input)?;
        self.state = outcome.state;
        if outcome.created || outcome.superseded_existing {
            self.mcp_sessions.retain(|_, stored| {
                stored.bound_session_id.as_ref() != Some(&outcome.session.session_id)
            });
        }
        Ok(StoredRegistration {
            session: outcome.session,
            session_secret: outcome.session_secret,
            created: outcome.created,
            superseded_existing: outcome.superseded_existing,
        })
    }

    fn mark_session_exited(
        &mut self,
        session_id: &SessionId,
        exited_at: TimestampMs,
    ) -> Result<bool, StorageError> {
        let (next_state, updated) = self.state.mark_session_exited(session_id, exited_at);
        self.state = next_state;
        Ok(updated)
    }

    fn send_message(&mut self, input: SendMessageInput) -> Result<StoredMessage, StorageError> {
        let outcome = self.state.send_message(input)?;
        self.state = outcome.state;
        Ok(StoredMessage {
            message: outcome.message,
            deduplicated: outcome.deduplicated,
        })
    }

    fn send_messages_batch(
        &mut self,
        inputs: Vec<SendMessageInput>,
    ) -> Result<Vec<StoredMessage>, StorageError> {
        let outcome = self.state.send_messages_batch(inputs)?;
        self.state = outcome.state;
        Ok(outcome
            .messages
            .into_iter()
            .map(|item| StoredMessage {
                message: item.message,
                deduplicated: item.deduplicated,
            })
            .collect())
    }

    fn enqueue_federated_send(
        &mut self,
        input: EnqueueFederatedSendInput,
    ) -> Result<StoredFederatedSend, StorageError> {
        let outcome = self.state.enqueue_federated_send(input)?;
        self.state = outcome.state;
        Ok(StoredFederatedSend {
            message: outcome.message,
            outbox: outcome.outbox,
            deduplicated: outcome.deduplicated,
        })
    }

    fn ingest_federated_message(
        &mut self,
        input: IngestFederatedMessageInput,
    ) -> Result<StoredMessage, StorageError> {
        let outcome = self.state.ingest_federated_message(input)?;
        self.state = outcome.state;
        Ok(StoredMessage {
            message: outcome.message,
            deduplicated: outcome.deduplicated,
        })
    }

    fn enqueue_relay_envelope(
        &mut self,
        input: EnqueueRelayEnvelopeInput,
    ) -> Result<StoredOutboxEntry, StorageError> {
        let outcome = self.state.enqueue_relay_envelope(input)?;
        self.state = outcome.state;
        Ok(StoredOutboxEntry {
            entry: outcome.entry,
            deduplicated: outcome.deduplicated,
        })
    }

    fn claim_due_outbox_entries(
        &mut self,
        input: &ClaimOutboxEntriesInput,
    ) -> Result<Vec<FederationOutboxEntry>, StorageError> {
        let outcome = self.state.claim_due_outbox_entries(input);
        self.state = outcome.state;
        Ok(outcome.claimed)
    }

    fn mark_outbox_delivered(
        &mut self,
        input: MarkOutboxDeliveredInput,
    ) -> Result<OutboxDeliveryOutcome, StorageError> {
        let outcome = self.state.mark_outbox_delivered(input)?;
        self.state = outcome.state;
        Ok(OutboxDeliveryOutcome {
            entry: outcome.entry,
            local_message: outcome.local_message,
        })
    }

    fn mark_outbox_retry(
        &mut self,
        input: MarkOutboxRetryInput,
    ) -> Result<FederationOutboxEntry, StorageError> {
        let outcome = self.state.mark_outbox_retry(input)?;
        self.state = outcome.state;
        Ok(outcome.entry)
    }

    fn mark_outbox_failed(
        &mut self,
        input: MarkOutboxFailedInput,
    ) -> Result<FederationOutboxEntry, StorageError> {
        let outcome = self.state.mark_outbox_failed(input)?;
        self.state = outcome.state;
        Ok(outcome.entry)
    }

    fn pull_relay_envelopes(
        &self,
        input: &PullRelayEnvelopesInput,
    ) -> Result<Vec<FederationOutboxEntry>, StorageError> {
        Ok(self.state.pull_relay_envelopes(input))
    }

    fn ack_relay_envelopes(
        &mut self,
        input: AckRelayEnvelopesInput,
    ) -> Result<usize, StorageError> {
        let outcome = self.state.ack_relay_envelopes(&input);
        self.state = outcome.state;
        Ok(outcome.acked_count)
    }

    fn get_outbox_entry(
        &self,
        outbox_id: OutboxId,
    ) -> Result<Option<FederationOutboxEntry>, StorageError> {
        Ok(self.state.get_outbox_entry(outbox_id))
    }

    fn list_outbox_entries(
        &self,
        state: Option<FederationOutboxState>,
        limit: usize,
    ) -> Result<Vec<FederationOutboxEntry>, StorageError> {
        Ok(self.state.list_outbox_entries(state, limit))
    }

    fn apply_federated_delivery_receipt(
        &mut self,
        input: ApplyDeliveryReceiptInput,
    ) -> Result<ApplyDeliveryReceiptStatus, StorageError> {
        let outcome = self.state.apply_federated_delivery_receipt(input)?;
        self.state = outcome.state;
        Ok(outcome.status)
    }

    fn apply_federated_ack(
        &mut self,
        input: ApplyFederatedAckInput,
    ) -> Result<ApplyFederatedAckStatus, StorageError> {
        let outcome = self.state.apply_federated_ack(input)?;
        self.state = outcome.state;
        Ok(outcome.status)
    }

    fn apply_remote_revoke_request(
        &mut self,
        input: ApplyRemoteRevokeRequestInput,
    ) -> Result<ApplyRemoteRevokeStatus, StorageError> {
        let outcome = self.state.apply_remote_revoke_request(input)?;
        self.state = outcome.state;
        Ok(outcome.status)
    }

    fn reconcile_origin_revoke(
        &mut self,
        input: ReconcileOriginRevokeInput,
    ) -> Result<ReconcileOriginRevokeStatus, StorageError> {
        let outcome = self.state.reconcile_origin_revoke(input)?;
        self.state = outcome.state;
        Ok(outcome.status)
    }

    fn cancel_relay_message_or_enqueue_revoke(
        &mut self,
        input: RelayRevokeInput,
    ) -> Result<RelayRevokeStatus, StorageError> {
        let outcome = self.state.cancel_relay_message_or_enqueue_revoke(input)?;
        self.state = outcome.state;
        Ok(outcome.status)
    }

    fn settle_aborted_send_with_queued_revoke(
        &mut self,
        message_outbox_id: OutboxId,
        now: TimestampMs,
    ) -> Result<Option<MessageRecord>, StorageError> {
        let outcome = self
            .state
            .settle_aborted_send_with_queued_revoke(message_outbox_id, now)?;
        self.state = outcome.state;
        Ok(outcome.revoked_message)
    }

    fn drain_unread(
        &mut self,
        session_id: &SessionId,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        Ok(self
            .drain_unread_with_reverse_sync(session_id, now, redelivery, None)?
            .delivered)
    }

    fn drain_unread_with_reverse_sync(
        &mut self,
        session_id: &SessionId,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
        reverse_sync: Option<&ReverseSyncContext>,
    ) -> Result<StoredDrainUnread, StorageError> {
        let outcome =
            self.state
                .drain_unread_with_reverse_sync(session_id, now, redelivery, reverse_sync)?;
        self.state = outcome.state;
        Ok(StoredDrainUnread {
            delivered: outcome.delivered,
            reverse_outbox: outcome.reverse_outbox,
        })
    }

    fn drain_matching_reply(
        &mut self,
        to_session: &SessionId,
        from_session: &SessionId,
        thread_id: Option<&str>,
        since: TimestampMs,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
    ) -> Result<Option<MessageRecord>, StorageError> {
        Ok(self
            .drain_matching_reply_with_reverse_sync(
                to_session,
                from_session,
                thread_id,
                since,
                now,
                redelivery,
                None,
            )?
            .reply)
    }

    fn drain_matching_reply_with_reverse_sync(
        &mut self,
        to_session: &SessionId,
        from_session: &SessionId,
        thread_id: Option<&str>,
        since: TimestampMs,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
        reverse_sync: Option<&ReverseSyncContext>,
    ) -> Result<StoredDrainReply, StorageError> {
        let outcome = self.state.drain_matching_reply_with_reverse_sync(
            to_session,
            from_session,
            thread_id,
            since,
            now,
            redelivery,
            reverse_sync,
        )?;
        self.state = outcome.state;
        Ok(StoredDrainReply {
            reply: outcome.reply,
            reverse_outbox: outcome.reverse_outbox,
        })
    }

    fn revoke_message(
        &mut self,
        from_session: &SessionId,
        message_id: MessageId,
        now: TimestampMs,
    ) -> Result<MessageRecord, StorageError> {
        Ok(self
            .revoke_message_with_routing(RevokeMessageInput {
                from_session: from_session.clone(),
                message_id,
                now,
                remote_revoke_next_hop: None,
                relayed_revoke_next_hop: None,
                paired_outbox_in_flight: false,
            })?
            .message)
    }

    fn revoke_message_with_routing(
        &mut self,
        input: RevokeMessageInput,
    ) -> Result<StoredRevoke, StorageError> {
        let outcome = self.state.revoke_message_with_routing(input)?;
        self.state = outcome.state;
        Ok(StoredRevoke {
            message: outcome.message,
            remote_revoke_queued: outcome.remote_revoke_queued,
            revoke_outbox: outcome.revoke_outbox,
        })
    }

    fn claim_due_unread_alerts(
        &mut self,
        now: TimestampMs,
        limit: usize,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        let outcome = self.state.claim_due_unread_alerts(now, limit);
        self.state = outcome.state;
        Ok(outcome.claimed)
    }

    fn claim_due_ack_expiry_alerts(
        &mut self,
        now: TimestampMs,
        limit: usize,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        let outcome = self.state.claim_due_ack_expiry_alerts(now, limit);
        self.state = outcome.state;
        Ok(outcome.claimed)
    }

    fn claim_and_enqueue_due_alerts(
        &mut self,
        kind: AlertSweepKind,
        ctx: &AlertSweepContext<'_>,
    ) -> Result<AlertSweepOutcome, StorageError> {
        let outcome = self.state.claim_and_enqueue_due_alerts(
            kind,
            ctx.now,
            ctx.limit,
            ctx.session_ttl_seconds,
            ctx.active_listeners,
        )?;
        self.state = outcome.state;
        Ok(outcome.sweep)
    }

    fn prune_expired(&mut self, now: TimestampMs, ttl_seconds: u64) -> Result<usize, StorageError> {
        let before = self.state.sessions.len();
        self.state = self.state.prune_expired(now, ttl_seconds);
        Ok(before.saturating_sub(self.state.sessions.len()))
    }

    fn load_mcp_session(
        &self,
        mcp_session_id: &str,
    ) -> Result<Option<StoredMcpSession>, StorageError> {
        Ok(self.mcp_sessions.get(mcp_session_id).cloned())
    }

    fn save_mcp_session(&mut self, session: &StoredMcpSession) -> Result<(), StorageError> {
        let (preserved_bound, preserved_epoch) = match &session.bound_session_id {
            Some(bound_id) => (Some(bound_id.clone()), session.session_epoch),
            None => match self.mcp_sessions.get(&session.mcp_session_id) {
                Some(existing) => (existing.bound_session_id.clone(), existing.session_epoch),
                None => (None, session.session_epoch),
            },
        };
        self.mcp_sessions.insert(
            session.mcp_session_id.clone(),
            StoredMcpSession {
                mcp_session_id: session.mcp_session_id.clone(),
                initialize_params_json: session.initialize_params_json.clone(),
                bound_session_id: preserved_bound,
                session_epoch: preserved_epoch,
                updated_at_ms: session.updated_at_ms,
            },
        );
        let _ = self.prune_detached_mcp_sessions(
            session.updated_at_ms,
            DEFAULT_DETACHED_MCP_SESSION_TTL_SECONDS,
            DEFAULT_MAX_DETACHED_MCP_SESSIONS,
        )?;
        Ok(())
    }

    fn bind_mcp_session(
        &mut self,
        mcp_session_id: &str,
        bound_session_id: &SessionId,
        session_epoch: u64,
        updated_at_ms: TimestampMs,
    ) -> Result<(), StorageError> {
        if let Some(existing) = self.mcp_sessions.get_mut(mcp_session_id) {
            existing.bound_session_id = Some(bound_session_id.clone());
            existing.session_epoch = session_epoch;
            existing.updated_at_ms = updated_at_ms;
        }
        Ok(())
    }

    fn delete_mcp_session(&mut self, mcp_session_id: &str) -> Result<(), StorageError> {
        self.mcp_sessions.remove(mcp_session_id);
        Ok(())
    }

    fn count_mcp_sessions_for_binding(
        &self,
        session_id: &SessionId,
        session_epoch: u64,
    ) -> Result<usize, StorageError> {
        Ok(self
            .mcp_sessions
            .values()
            .filter(|stored| {
                stored.bound_session_id.as_ref() == Some(session_id)
                    && stored.session_epoch == session_epoch
            })
            .count())
    }

    fn prune_detached_mcp_sessions(
        &mut self,
        now: TimestampMs,
        ttl_seconds: u64,
        max_detached: usize,
    ) -> Result<usize, StorageError> {
        let cutoff = now.saturating_sub_secs(ttl_seconds);
        let is_detached = |stored: &StoredMcpSession, state: &BrokerState| -> bool {
            let Some(ref bound_id) = stored.bound_session_id else {
                return true;
            };
            !state.sessions.get(bound_id).is_some_and(|session| {
                session.session_epoch == stored.session_epoch && session.exited_at.is_none()
            })
        };

        let mut removed = 0usize;
        let expired_keys: Vec<String> = self
            .mcp_sessions
            .iter()
            .filter(|(_, stored)| is_detached(stored, &self.state) && stored.updated_at_ms < cutoff)
            .map(|(k, _)| k.clone())
            .collect();
        for key in expired_keys {
            if self.mcp_sessions.remove(&key).is_some() {
                removed = removed.saturating_add(1);
            }
        }

        let mut remaining_detached: Vec<(TimestampMs, String)> = self
            .mcp_sessions
            .iter()
            .filter(|(_, stored)| is_detached(stored, &self.state))
            .map(|(k, stored)| (stored.updated_at_ms, k.clone()))
            .collect();
        if remaining_detached.len() > max_detached {
            // Sort newest first; evict everything past `max_detached`.
            remaining_detached.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
            for (_, key) in remaining_detached.into_iter().skip(max_detached) {
                if self.mcp_sessions.remove(&key).is_some() {
                    removed = removed.saturating_add(1);
                }
            }
        }
        Ok(removed)
    }
}
