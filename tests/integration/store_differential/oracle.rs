//! Lockstep differential execution oracle comparing a reference [`RestartableStore`]
//! against any candidate [`RestartableStore`].

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;
use std::path::PathBuf;

use agentelegraph::config::SqliteSynchronous;
use agentelegraph::core::{
    AckMessageInput, AckRelayEnvelopesInput, AlertSweepKind, AlertSweepOutcome,
    ApplyDeliveryReceiptInput, ApplyDeliveryReceiptStatus, ApplyFederatedAckInput,
    ApplyFederatedAckStatus, ApplyRemoteRevokeRequestInput, ApplyRemoteRevokeStatus,
    ClaimOutboxEntriesInput, DeliveryStatus, DomainError, EnqueueFederatedSendInput,
    EnqueueRelayEnvelopeInput, EnvelopeId, FederationOutboxEntry, IngestFederatedMessageInput,
    MAX_HISTORY_LIMIT, MarkOutboxDeliveredInput, MarkOutboxFailedInput, MarkOutboxRetryInput,
    MessageFilter, MessageHistoryQuery, MessageId, MessageRecord, OutboxId,
    PullRelayEnvelopesInput, Query, QueryResponse, QueryView, ReconcileOriginRevokeInput,
    ReconcileOriginRevokeStatus, RedeliveryPolicy, RegisterInput, RelayRevokeInput,
    RelayRevokeStatus, ResolvedOutboundState, ReverseRevokeReplyConfig, ReverseSyncContext,
    RevokeMessageInput, SendMessageInput, SessionId, SessionSecret, SummaryGroupBy, TimestampMs,
};
use agentelegraph::storage::sqlite::SqliteStore;
use agentelegraph::storage::{
    AlertSweepContext, BrokerStore, CallerAwarenessOrder, CallerAwarenessRequest, InMemoryStore,
    RawCallerAwareness, StorageError, StorageQueryContext, StoredAck, StoredDrainReply,
    StoredDrainUnread, StoredMcpSession, StoredMessage, StoredRevoke,
};
use proptest::test_runner::TestCaseError;
use tempfile::TempDir;

use super::ops::{
    ALL_SESSIONS, MCP_INIT_PAYLOADS, MCP_SESSIONS, MessageTarget, NODE_IDS, OutboxTarget,
    REMOTE_SESSIONS, RecipientChoice, SecretChoice, StoreOp, TTL_BUCKETS_SECS,
    UNKNOWN_TARGET_SESSION, make_envelope_id, parse_idempotency_key, parse_node_id, parse_secret,
    parse_session_id, static_policy_for,
};

/// Extension of [`BrokerStore`] supporting simulated process restarts.
///
/// External `StorageBackend` plugins (Plan `08`) and durable backends can implement this trait
/// to run the full differential sequence oracle without rewriting any step logic.
pub trait RestartableStore: BrokerStore {
    fn restart(&mut self) -> Result<(), StorageError>;
}

impl RestartableStore for InMemoryStore {
    fn restart(&mut self) -> Result<(), StorageError> {
        Ok(())
    }
}

/// In-memory SQLite wrapper implementing [`RestartableStore`] (no-op restart).
pub struct InMemorySqliteStore(SqliteStore);

impl InMemorySqliteStore {
    pub fn new() -> Self {
        Self(SqliteStore::open_in_memory().unwrap())
    }
}

impl BrokerStore for InMemorySqliteStore {
    fn health_check(&self) -> Result<(), StorageError> {
        self.0.health_check()
    }

    fn list_sessions(
        &self,
        now: TimestampMs,
        ttl_seconds: u64,
    ) -> Result<Vec<agentelegraph::core::PeerSummary>, StorageError> {
        self.0.list_sessions(now, ttl_seconds)
    }

    fn get_session(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<agentelegraph::core::SessionRecord>, StorageError> {
        self.0.get_session(session_id)
    }

    fn verify_session_secret(
        &self,
        session_id: &SessionId,
        secret: &SessionSecret,
    ) -> Result<bool, StorageError> {
        self.0.verify_session_secret(session_id, secret)
    }

    fn list_messages(
        &self,
        query: &MessageHistoryQuery,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        self.0.list_messages(query)
    }

    fn get_message(
        &self,
        caller_session: &SessionId,
        message_id: MessageId,
    ) -> Result<MessageRecord, StorageError> {
        self.0.get_message(caller_session, message_id)
    }

    fn query(
        &self,
        query: &Query,
        ctx: &StorageQueryContext<'_>,
    ) -> Result<QueryResponse, StorageError> {
        self.0.query(query, ctx)
    }

    fn caller_awareness(
        &self,
        request: &CallerAwarenessRequest<'_>,
    ) -> Result<RawCallerAwareness, StorageError> {
        self.0.caller_awareness(request)
    }

    fn mark_outbound_unread_surfaced(
        &mut self,
        from_session: &SessionId,
        message_ids: &[MessageId],
        now: TimestampMs,
    ) -> Result<usize, StorageError> {
        self.0
            .mark_outbound_unread_surfaced(from_session, message_ids, now)
    }

    fn claim_resolved_outbound_unreads(
        &mut self,
        from_session: &SessionId,
        now: TimestampMs,
    ) -> Result<Vec<agentelegraph::core::ResolvedOutboundSummary>, StorageError> {
        self.0.claim_resolved_outbound_unreads(from_session, now)
    }

    fn ack_message(&mut self, input: AckMessageInput) -> Result<MessageRecord, StorageError> {
        self.0.ack_message(input)
    }

    fn ack_message_with_reverse_sync(
        &mut self,
        input: AckMessageInput,
        reverse_sync: Option<&ReverseSyncContext>,
    ) -> Result<StoredAck, StorageError> {
        self.0.ack_message_with_reverse_sync(input, reverse_sync)
    }

    fn register(
        &mut self,
        input: RegisterInput,
    ) -> Result<agentelegraph::storage::StoredRegistration, StorageError> {
        self.0.register(input)
    }

    fn mark_session_exited(
        &mut self,
        session_id: &SessionId,
        exited_at: TimestampMs,
    ) -> Result<bool, StorageError> {
        self.0.mark_session_exited(session_id, exited_at)
    }

    fn send_message(&mut self, input: SendMessageInput) -> Result<StoredMessage, StorageError> {
        self.0.send_message(input)
    }

    fn send_messages_batch(
        &mut self,
        inputs: Vec<SendMessageInput>,
    ) -> Result<Vec<StoredMessage>, StorageError> {
        self.0.send_messages_batch(inputs)
    }

    fn enqueue_federated_send(
        &mut self,
        input: agentelegraph::core::EnqueueFederatedSendInput,
    ) -> Result<agentelegraph::storage::StoredFederatedSend, StorageError> {
        self.0.enqueue_federated_send(input)
    }

    fn ingest_federated_message(
        &mut self,
        input: agentelegraph::core::IngestFederatedMessageInput,
    ) -> Result<StoredMessage, StorageError> {
        self.0.ingest_federated_message(input)
    }

    fn enqueue_relay_envelope(
        &mut self,
        input: agentelegraph::core::EnqueueRelayEnvelopeInput,
    ) -> Result<agentelegraph::storage::StoredOutboxEntry, StorageError> {
        self.0.enqueue_relay_envelope(input)
    }

    fn claim_due_outbox_entries(
        &mut self,
        input: &agentelegraph::core::ClaimOutboxEntriesInput,
    ) -> Result<Vec<agentelegraph::core::FederationOutboxEntry>, StorageError> {
        self.0.claim_due_outbox_entries(input)
    }

    fn mark_outbox_delivered(
        &mut self,
        input: agentelegraph::core::MarkOutboxDeliveredInput,
    ) -> Result<agentelegraph::storage::OutboxDeliveryOutcome, StorageError> {
        self.0.mark_outbox_delivered(input)
    }

    fn mark_outbox_retry(
        &mut self,
        input: agentelegraph::core::MarkOutboxRetryInput,
    ) -> Result<agentelegraph::core::FederationOutboxEntry, StorageError> {
        self.0.mark_outbox_retry(input)
    }

    fn mark_outbox_failed(
        &mut self,
        input: agentelegraph::core::MarkOutboxFailedInput,
    ) -> Result<agentelegraph::core::FederationOutboxEntry, StorageError> {
        self.0.mark_outbox_failed(input)
    }

    fn pull_relay_envelopes(
        &self,
        input: &agentelegraph::core::PullRelayEnvelopesInput,
    ) -> Result<Vec<agentelegraph::core::FederationOutboxEntry>, StorageError> {
        self.0.pull_relay_envelopes(input)
    }

    fn ack_relay_envelopes(
        &mut self,
        input: agentelegraph::core::AckRelayEnvelopesInput,
    ) -> Result<usize, StorageError> {
        self.0.ack_relay_envelopes(input)
    }

    fn get_outbox_entry(
        &self,
        outbox_id: agentelegraph::core::OutboxId,
    ) -> Result<Option<agentelegraph::core::FederationOutboxEntry>, StorageError> {
        self.0.get_outbox_entry(outbox_id)
    }

    fn list_outbox_entries(
        &self,
        state: Option<agentelegraph::core::FederationOutboxState>,
        limit: usize,
    ) -> Result<Vec<agentelegraph::core::FederationOutboxEntry>, StorageError> {
        self.0.list_outbox_entries(state, limit)
    }

    fn apply_federated_delivery_receipt(
        &mut self,
        input: ApplyDeliveryReceiptInput,
    ) -> Result<ApplyDeliveryReceiptStatus, StorageError> {
        self.0.apply_federated_delivery_receipt(input)
    }

    fn apply_federated_ack(
        &mut self,
        input: ApplyFederatedAckInput,
    ) -> Result<ApplyFederatedAckStatus, StorageError> {
        self.0.apply_federated_ack(input)
    }

    fn apply_remote_revoke_request(
        &mut self,
        input: ApplyRemoteRevokeRequestInput,
    ) -> Result<ApplyRemoteRevokeStatus, StorageError> {
        self.0.apply_remote_revoke_request(input)
    }

    fn reconcile_origin_revoke(
        &mut self,
        input: ReconcileOriginRevokeInput,
    ) -> Result<ReconcileOriginRevokeStatus, StorageError> {
        self.0.reconcile_origin_revoke(input)
    }

    fn cancel_relay_message_or_enqueue_revoke(
        &mut self,
        input: RelayRevokeInput,
    ) -> Result<RelayRevokeStatus, StorageError> {
        self.0.cancel_relay_message_or_enqueue_revoke(input)
    }

    fn settle_aborted_send_with_queued_revoke(
        &mut self,
        message_outbox_id: OutboxId,
        now: TimestampMs,
    ) -> Result<Option<MessageRecord>, StorageError> {
        self.0
            .settle_aborted_send_with_queued_revoke(message_outbox_id, now)
    }

    fn drain_unread(
        &mut self,
        session_id: &SessionId,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        self.0.drain_unread(session_id, now, redelivery)
    }

    fn drain_unread_with_reverse_sync(
        &mut self,
        session_id: &SessionId,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
        reverse_sync: Option<&ReverseSyncContext>,
    ) -> Result<StoredDrainUnread, StorageError> {
        self.0
            .drain_unread_with_reverse_sync(session_id, now, redelivery, reverse_sync)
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
        self.0
            .drain_matching_reply(to_session, from_session, thread_id, since, now, redelivery)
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
        self.0.drain_matching_reply_with_reverse_sync(
            to_session,
            from_session,
            thread_id,
            since,
            now,
            redelivery,
            reverse_sync,
        )
    }

    fn revoke_message(
        &mut self,
        from_session: &SessionId,
        message_id: MessageId,
        now: TimestampMs,
    ) -> Result<MessageRecord, StorageError> {
        self.0.revoke_message(from_session, message_id, now)
    }

    fn revoke_message_with_routing(
        &mut self,
        input: RevokeMessageInput,
    ) -> Result<StoredRevoke, StorageError> {
        self.0.revoke_message_with_routing(input)
    }

    fn claim_due_unread_alerts(
        &mut self,
        now: TimestampMs,
        limit: usize,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        self.0.claim_due_unread_alerts(now, limit)
    }

    fn claim_due_ack_expiry_alerts(
        &mut self,
        now: TimestampMs,
        limit: usize,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        self.0.claim_due_ack_expiry_alerts(now, limit)
    }

    fn claim_and_enqueue_due_alerts(
        &mut self,
        kind: AlertSweepKind,
        ctx: &AlertSweepContext<'_>,
    ) -> Result<AlertSweepOutcome, StorageError> {
        self.0.claim_and_enqueue_due_alerts(kind, ctx)
    }

    fn prune_expired(&mut self, now: TimestampMs, ttl_seconds: u64) -> Result<usize, StorageError> {
        self.0.prune_expired(now, ttl_seconds)
    }

    fn load_mcp_session(
        &self,
        mcp_session_id: &str,
    ) -> Result<Option<StoredMcpSession>, StorageError> {
        self.0.load_mcp_session(mcp_session_id)
    }

    fn save_mcp_session(&mut self, session: &StoredMcpSession) -> Result<(), StorageError> {
        self.0.save_mcp_session(session)
    }

    fn bind_mcp_session(
        &mut self,
        mcp_session_id: &str,
        bound_session_id: &SessionId,
        session_epoch: u64,
        updated_at_ms: TimestampMs,
    ) -> Result<(), StorageError> {
        self.0.bind_mcp_session(
            mcp_session_id,
            bound_session_id,
            session_epoch,
            updated_at_ms,
        )
    }

    fn delete_mcp_session(&mut self, mcp_session_id: &str) -> Result<(), StorageError> {
        self.0.delete_mcp_session(mcp_session_id)
    }

    fn count_mcp_sessions_for_binding(
        &self,
        session_id: &SessionId,
        session_epoch: u64,
    ) -> Result<usize, StorageError> {
        self.0
            .count_mcp_sessions_for_binding(session_id, session_epoch)
    }

    fn prune_detached_mcp_sessions(
        &mut self,
        now: TimestampMs,
        ttl_seconds: u64,
        max_detached: usize,
    ) -> Result<usize, StorageError> {
        self.0
            .prune_detached_mcp_sessions(now, ttl_seconds, max_detached)
    }
}

impl RestartableStore for InMemorySqliteStore {
    fn restart(&mut self) -> Result<(), StorageError> {
        Ok(())
    }
}

/// On-disk temporary WAL-mode [`SqliteStore`] that closes and reopens its database file on
/// [`RestartableStore::restart`].
pub struct TempSqliteStore {
    _dir: TempDir,
    db_path: PathBuf,
    synchronous: SqliteSynchronous,
    inner: Option<SqliteStore>,
}

impl TempSqliteStore {
    pub fn new(synchronous: SqliteSynchronous) -> Self {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("differential.sqlite3");
        let store = SqliteStore::open(&db_path, 5_000, synchronous).unwrap();
        Self {
            _dir: dir,
            db_path,
            synchronous,
            inner: Some(store),
        }
    }

    fn inner(&self) -> &SqliteStore {
        self.inner.as_ref().unwrap()
    }

    fn inner_mut(&mut self) -> &mut SqliteStore {
        self.inner.as_mut().unwrap()
    }
}

impl BrokerStore for TempSqliteStore {
    fn health_check(&self) -> Result<(), StorageError> {
        self.inner().health_check()
    }

    fn list_sessions(
        &self,
        now: TimestampMs,
        ttl_seconds: u64,
    ) -> Result<Vec<agentelegraph::core::PeerSummary>, StorageError> {
        self.inner().list_sessions(now, ttl_seconds)
    }

    fn get_session(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<agentelegraph::core::SessionRecord>, StorageError> {
        self.inner().get_session(session_id)
    }

    fn verify_session_secret(
        &self,
        session_id: &SessionId,
        secret: &SessionSecret,
    ) -> Result<bool, StorageError> {
        self.inner().verify_session_secret(session_id, secret)
    }

    fn list_messages(
        &self,
        query: &MessageHistoryQuery,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        self.inner().list_messages(query)
    }

    fn get_message(
        &self,
        caller_session: &SessionId,
        message_id: MessageId,
    ) -> Result<MessageRecord, StorageError> {
        self.inner().get_message(caller_session, message_id)
    }

    fn query(
        &self,
        query: &Query,
        ctx: &StorageQueryContext<'_>,
    ) -> Result<QueryResponse, StorageError> {
        self.inner().query(query, ctx)
    }

    fn caller_awareness(
        &self,
        request: &CallerAwarenessRequest<'_>,
    ) -> Result<RawCallerAwareness, StorageError> {
        self.inner().caller_awareness(request)
    }

    fn mark_outbound_unread_surfaced(
        &mut self,
        from_session: &SessionId,
        message_ids: &[MessageId],
        now: TimestampMs,
    ) -> Result<usize, StorageError> {
        self.inner_mut()
            .mark_outbound_unread_surfaced(from_session, message_ids, now)
    }

    fn claim_resolved_outbound_unreads(
        &mut self,
        from_session: &SessionId,
        now: TimestampMs,
    ) -> Result<Vec<agentelegraph::core::ResolvedOutboundSummary>, StorageError> {
        self.inner_mut()
            .claim_resolved_outbound_unreads(from_session, now)
    }

    fn ack_message(&mut self, input: AckMessageInput) -> Result<MessageRecord, StorageError> {
        self.inner_mut().ack_message(input)
    }

    fn ack_message_with_reverse_sync(
        &mut self,
        input: AckMessageInput,
        reverse_sync: Option<&ReverseSyncContext>,
    ) -> Result<StoredAck, StorageError> {
        self.inner_mut()
            .ack_message_with_reverse_sync(input, reverse_sync)
    }

    fn register(
        &mut self,
        input: RegisterInput,
    ) -> Result<agentelegraph::storage::StoredRegistration, StorageError> {
        self.inner_mut().register(input)
    }

    fn mark_session_exited(
        &mut self,
        session_id: &SessionId,
        exited_at: TimestampMs,
    ) -> Result<bool, StorageError> {
        self.inner_mut().mark_session_exited(session_id, exited_at)
    }

    fn send_message(&mut self, input: SendMessageInput) -> Result<StoredMessage, StorageError> {
        self.inner_mut().send_message(input)
    }

    fn send_messages_batch(
        &mut self,
        inputs: Vec<SendMessageInput>,
    ) -> Result<Vec<StoredMessage>, StorageError> {
        self.inner_mut().send_messages_batch(inputs)
    }

    fn enqueue_federated_send(
        &mut self,
        input: agentelegraph::core::EnqueueFederatedSendInput,
    ) -> Result<agentelegraph::storage::StoredFederatedSend, StorageError> {
        self.inner_mut().enqueue_federated_send(input)
    }

    fn ingest_federated_message(
        &mut self,
        input: agentelegraph::core::IngestFederatedMessageInput,
    ) -> Result<StoredMessage, StorageError> {
        self.inner_mut().ingest_federated_message(input)
    }

    fn enqueue_relay_envelope(
        &mut self,
        input: agentelegraph::core::EnqueueRelayEnvelopeInput,
    ) -> Result<agentelegraph::storage::StoredOutboxEntry, StorageError> {
        self.inner_mut().enqueue_relay_envelope(input)
    }

    fn claim_due_outbox_entries(
        &mut self,
        input: &agentelegraph::core::ClaimOutboxEntriesInput,
    ) -> Result<Vec<agentelegraph::core::FederationOutboxEntry>, StorageError> {
        self.inner_mut().claim_due_outbox_entries(input)
    }

    fn mark_outbox_delivered(
        &mut self,
        input: agentelegraph::core::MarkOutboxDeliveredInput,
    ) -> Result<agentelegraph::storage::OutboxDeliveryOutcome, StorageError> {
        self.inner_mut().mark_outbox_delivered(input)
    }

    fn mark_outbox_retry(
        &mut self,
        input: agentelegraph::core::MarkOutboxRetryInput,
    ) -> Result<agentelegraph::core::FederationOutboxEntry, StorageError> {
        self.inner_mut().mark_outbox_retry(input)
    }

    fn mark_outbox_failed(
        &mut self,
        input: agentelegraph::core::MarkOutboxFailedInput,
    ) -> Result<agentelegraph::core::FederationOutboxEntry, StorageError> {
        self.inner_mut().mark_outbox_failed(input)
    }

    fn pull_relay_envelopes(
        &self,
        input: &agentelegraph::core::PullRelayEnvelopesInput,
    ) -> Result<Vec<agentelegraph::core::FederationOutboxEntry>, StorageError> {
        self.inner().pull_relay_envelopes(input)
    }

    fn ack_relay_envelopes(
        &mut self,
        input: agentelegraph::core::AckRelayEnvelopesInput,
    ) -> Result<usize, StorageError> {
        self.inner_mut().ack_relay_envelopes(input)
    }

    fn get_outbox_entry(
        &self,
        outbox_id: agentelegraph::core::OutboxId,
    ) -> Result<Option<agentelegraph::core::FederationOutboxEntry>, StorageError> {
        self.inner().get_outbox_entry(outbox_id)
    }

    fn list_outbox_entries(
        &self,
        state: Option<agentelegraph::core::FederationOutboxState>,
        limit: usize,
    ) -> Result<Vec<agentelegraph::core::FederationOutboxEntry>, StorageError> {
        self.inner().list_outbox_entries(state, limit)
    }

    fn apply_federated_delivery_receipt(
        &mut self,
        input: ApplyDeliveryReceiptInput,
    ) -> Result<ApplyDeliveryReceiptStatus, StorageError> {
        self.inner_mut().apply_federated_delivery_receipt(input)
    }

    fn apply_federated_ack(
        &mut self,
        input: ApplyFederatedAckInput,
    ) -> Result<ApplyFederatedAckStatus, StorageError> {
        self.inner_mut().apply_federated_ack(input)
    }

    fn apply_remote_revoke_request(
        &mut self,
        input: ApplyRemoteRevokeRequestInput,
    ) -> Result<ApplyRemoteRevokeStatus, StorageError> {
        self.inner_mut().apply_remote_revoke_request(input)
    }

    fn reconcile_origin_revoke(
        &mut self,
        input: ReconcileOriginRevokeInput,
    ) -> Result<ReconcileOriginRevokeStatus, StorageError> {
        self.inner_mut().reconcile_origin_revoke(input)
    }

    fn cancel_relay_message_or_enqueue_revoke(
        &mut self,
        input: RelayRevokeInput,
    ) -> Result<RelayRevokeStatus, StorageError> {
        self.inner_mut()
            .cancel_relay_message_or_enqueue_revoke(input)
    }

    fn settle_aborted_send_with_queued_revoke(
        &mut self,
        message_outbox_id: OutboxId,
        now: TimestampMs,
    ) -> Result<Option<MessageRecord>, StorageError> {
        self.inner_mut()
            .settle_aborted_send_with_queued_revoke(message_outbox_id, now)
    }

    fn drain_unread(
        &mut self,
        session_id: &SessionId,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        self.inner_mut().drain_unread(session_id, now, redelivery)
    }

    fn drain_unread_with_reverse_sync(
        &mut self,
        session_id: &SessionId,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
        reverse_sync: Option<&ReverseSyncContext>,
    ) -> Result<StoredDrainUnread, StorageError> {
        self.inner_mut()
            .drain_unread_with_reverse_sync(session_id, now, redelivery, reverse_sync)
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
        self.inner_mut().drain_matching_reply(
            to_session,
            from_session,
            thread_id,
            since,
            now,
            redelivery,
        )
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
        self.inner_mut().drain_matching_reply_with_reverse_sync(
            to_session,
            from_session,
            thread_id,
            since,
            now,
            redelivery,
            reverse_sync,
        )
    }

    fn revoke_message(
        &mut self,
        from_session: &SessionId,
        message_id: MessageId,
        now: TimestampMs,
    ) -> Result<MessageRecord, StorageError> {
        self.inner_mut()
            .revoke_message(from_session, message_id, now)
    }

    fn revoke_message_with_routing(
        &mut self,
        input: RevokeMessageInput,
    ) -> Result<StoredRevoke, StorageError> {
        self.inner_mut().revoke_message_with_routing(input)
    }

    fn claim_due_unread_alerts(
        &mut self,
        now: TimestampMs,
        limit: usize,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        self.inner_mut().claim_due_unread_alerts(now, limit)
    }

    fn claim_due_ack_expiry_alerts(
        &mut self,
        now: TimestampMs,
        limit: usize,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        self.inner_mut().claim_due_ack_expiry_alerts(now, limit)
    }

    fn claim_and_enqueue_due_alerts(
        &mut self,
        kind: AlertSweepKind,
        ctx: &AlertSweepContext<'_>,
    ) -> Result<AlertSweepOutcome, StorageError> {
        self.inner_mut().claim_and_enqueue_due_alerts(kind, ctx)
    }

    fn prune_expired(&mut self, now: TimestampMs, ttl_seconds: u64) -> Result<usize, StorageError> {
        self.inner_mut().prune_expired(now, ttl_seconds)
    }

    fn load_mcp_session(
        &self,
        mcp_session_id: &str,
    ) -> Result<Option<StoredMcpSession>, StorageError> {
        self.inner().load_mcp_session(mcp_session_id)
    }

    fn save_mcp_session(&mut self, session: &StoredMcpSession) -> Result<(), StorageError> {
        self.inner_mut().save_mcp_session(session)
    }

    fn bind_mcp_session(
        &mut self,
        mcp_session_id: &str,
        bound_session_id: &SessionId,
        session_epoch: u64,
        updated_at_ms: TimestampMs,
    ) -> Result<(), StorageError> {
        self.inner_mut().bind_mcp_session(
            mcp_session_id,
            bound_session_id,
            session_epoch,
            updated_at_ms,
        )
    }

    fn delete_mcp_session(&mut self, mcp_session_id: &str) -> Result<(), StorageError> {
        self.inner_mut().delete_mcp_session(mcp_session_id)
    }

    fn count_mcp_sessions_for_binding(
        &self,
        session_id: &SessionId,
        session_epoch: u64,
    ) -> Result<usize, StorageError> {
        self.inner()
            .count_mcp_sessions_for_binding(session_id, session_epoch)
    }

    fn prune_detached_mcp_sessions(
        &mut self,
        now: TimestampMs,
        ttl_seconds: u64,
        max_detached: usize,
    ) -> Result<usize, StorageError> {
        self.inner_mut()
            .prune_detached_mcp_sessions(now, ttl_seconds, max_detached)
    }
}

impl RestartableStore for TempSqliteStore {
    fn restart(&mut self) -> Result<(), StorageError> {
        // Explicitly drop the live connection before reopening the same file path,
        // re-applying configured static-identity protections just like `serve.rs`.
        let protected = self
            .inner
            .take()
            .map(|store| store.protected_sessions().clone())
            .unwrap_or_default();
        let reopened = SqliteStore::open(&self.db_path, 5_000, self.synchronous)?
            .with_protected_sessions(protected);
        self.inner = Some(reopened);
        Ok(())
    }
}

/// Comparable projection of `Result<T, StorageError>` for parity assertions.
#[derive(Debug, PartialEq, Eq)]
enum ComparableResult<'a, T> {
    Ok(&'a T),
    DomainErr(&'a DomainError),
}

fn project_result<'a, T>(
    label: &str,
    step: usize,
    side: &str,
    res: &'a Result<T, StorageError>,
) -> Result<ComparableResult<'a, T>, TestCaseError> {
    match res {
        Ok(val) => Ok(ComparableResult::Ok(val)),
        Err(StorageError::Domain(err)) => Ok(ComparableResult::DomainErr(err)),
        Err(StorageError::Sqlite(err)) => Err(TestCaseError::fail(format!(
            "step {step} ({label}): unexpected {side} sqlite error: {err}"
        ))),
        Err(StorageError::Serialization(err)) => Err(TestCaseError::fail(format!(
            "step {step} ({label}): unexpected {side} serialization error: {err}"
        ))),
        Err(StorageError::Io { path, message }) => Err(TestCaseError::fail(format!(
            "step {step} ({label}): unexpected {side} I/O error at {path}: {message}"
        ))),
        Err(StorageError::SchemaVersionTooNew { found, supported }) => {
            Err(TestCaseError::fail(format!(
                "step {step} ({label}): unexpected {side} schema version {found} > {supported}"
            )))
        }
        Err(StorageError::Unsupported(reason)) => Err(TestCaseError::fail(format!(
            "step {step} ({label}): unexpected {side} unsupported error: {reason}"
        ))),
    }
}

fn compare_results<T: PartialEq + Debug>(
    label: &str,
    step: usize,
    reference: &Result<T, StorageError>,
    candidate: &Result<T, StorageError>,
) -> Result<(), TestCaseError> {
    let ref_proj = project_result(label, step, "reference", reference)?;
    let cand_proj = project_result(label, step, "candidate", candidate)?;
    if ref_proj != cand_proj {
        return Err(TestCaseError::fail(format!(
            "step {step} ({label}): store divergence\n  reference: {ref_proj:?}\n  candidate: {cand_proj:?}"
        )));
    }
    Ok(())
}

/// Mutable logical state tracked by the step driver to synthesize realistic secrets,
/// timestamps, and message-ID targets without depending on either store's internals.
struct OracleTracker {
    now_ms: i64,
    current_secrets: BTreeMap<SessionId, SessionSecret>,
    previous_secrets: BTreeMap<SessionId, SessionSecret>,
    seen_message_ids: Vec<MessageId>,
    seen_outbox_ids: Vec<OutboxId>,
    next_reverse_seed: u64,
}

impl OracleTracker {
    fn new() -> Self {
        Self {
            now_ms: 10_000,
            current_secrets: BTreeMap::new(),
            previous_secrets: BTreeMap::new(),
            seen_message_ids: Vec::new(),
            seen_outbox_ids: Vec::new(),
            next_reverse_seed: 1,
        }
    }

    fn next_reverse_context(&mut self, local_node_idx: usize) -> ReverseSyncContext {
        let seed_counter = self.next_reverse_seed;
        self.next_reverse_seed = self.next_reverse_seed.saturating_add(16);
        let mut envelope_seed = [0u8; 10];
        envelope_seed[2..10].copy_from_slice(&seed_counter.to_be_bytes());
        let local_node = parse_node_id(NODE_IDS[local_node_idx]);
        let peer_next_hops = NODE_IDS
            .iter()
            .map(|raw| parse_node_id(raw))
            .filter(|n| n != &local_node)
            .map(|n| (n.clone(), n))
            .collect();
        ReverseSyncContext {
            local_node,
            peer_next_hops,
            default_relay: Some(parse_node_id("relay-1")),
            envelope_seed,
        }
    }

    fn next_reverse_envelope_id(&mut self, now: TimestampMs) -> EnvelopeId {
        let counter = self.next_reverse_seed;
        self.next_reverse_seed = self.next_reverse_seed.saturating_add(1);
        EnvelopeId::from_timestamp_and_counter(now, counter).unwrap()
    }

    fn now(&self) -> TimestampMs {
        TimestampMs::new(self.now_ms).unwrap()
    }

    fn timestamp_minus(&self, back_ms: i64) -> TimestampMs {
        TimestampMs::new(self.now_ms.saturating_sub(back_ms).max(0)).unwrap()
    }

    fn resolve_secret(
        &self,
        session_name: &str,
        session_id: &SessionId,
        choice: SecretChoice,
    ) -> Option<SessionSecret> {
        match choice {
            SecretChoice::None => None,
            SecretChoice::CurrentStored => self.current_secrets.get(session_id).cloned(),
            SecretChoice::PreviousStale => self.previous_secrets.get(session_id).cloned(),
            SecretChoice::StaticConfigured => {
                static_policy_for(session_name).map(|policy| policy.secret)
            }
            SecretChoice::Wrong => Some(parse_secret("sec-wrong")),
        }
    }

    fn record_secret(&mut self, session_id: &SessionId, new_secret: SessionSecret) {
        if let Some(prev) = self
            .current_secrets
            .insert(session_id.clone(), new_secret.clone())
            && prev != new_secret
        {
            self.previous_secrets.insert(session_id.clone(), prev);
        }
    }

    fn resolve_message_target(&self, target: MessageTarget) -> MessageId {
        match target {
            MessageTarget::Earliest => self
                .seen_message_ids
                .first()
                .copied()
                .unwrap_or_else(|| MessageId::new(1).unwrap()),
            MessageTarget::Latest => self
                .seen_message_ids
                .last()
                .copied()
                .unwrap_or_else(|| MessageId::new(1).unwrap()),
            MessageTarget::ByIndex(idx) => {
                if self.seen_message_ids.is_empty() {
                    MessageId::new(1).unwrap()
                } else {
                    self.seen_message_ids[idx % self.seen_message_ids.len()]
                }
            }
            MessageTarget::Unknown(raw) => MessageId::new(raw.max(1)).unwrap(),
        }
    }

    fn record_message_id(&mut self, id: MessageId) {
        if !self.seen_message_ids.contains(&id) {
            self.seen_message_ids.push(id);
        }
    }

    fn resolve_outbox_target(&self, target: OutboxTarget) -> OutboxId {
        match target {
            OutboxTarget::Earliest => self
                .seen_outbox_ids
                .first()
                .copied()
                .unwrap_or_else(|| OutboxId::new(1).unwrap()),
            OutboxTarget::Latest => self
                .seen_outbox_ids
                .last()
                .copied()
                .unwrap_or_else(|| OutboxId::new(1).unwrap()),
            OutboxTarget::ByIndex(idx) => {
                if self.seen_outbox_ids.is_empty() {
                    OutboxId::new(1).unwrap()
                } else {
                    self.seen_outbox_ids[idx % self.seen_outbox_ids.len()]
                }
            }
            OutboxTarget::Unknown(raw) => OutboxId::new(raw.max(1)).unwrap(),
        }
    }

    fn record_outbox_id(&mut self, id: OutboxId) {
        if !self.seen_outbox_ids.contains(&id) {
            self.seen_outbox_ids.push(id);
        }
    }
}

/// Runs `ops` in lockstep against `reference` and `candidate`, asserting identical return values,
/// error variants, invariants, and full observable state after every step.
pub fn run_differential_sequence<R: RestartableStore, C: RestartableStore>(
    reference: &mut R,
    candidate: &mut C,
    ops: &[StoreOp],
) -> Result<(), TestCaseError> {
    let mut tracker = OracleTracker::new();

    for (step, op) in ops.iter().enumerate() {
        apply_op(step, op, &mut tracker, reference, candidate)?;
        assert_observable_state_parity(step, &tracker, reference, candidate)?;
    }
    Ok(())
}

fn apply_op<R: RestartableStore, C: RestartableStore>(
    step: usize,
    op: &StoreOp,
    tracker: &mut OracleTracker,
    reference: &mut R,
    candidate: &mut C,
) -> Result<(), TestCaseError> {
    match op {
        StoreOp::AdvanceClock { delta_ms } => {
            tracker.now_ms = tracker.now_ms.saturating_add(*delta_ms).max(0);
        }
        StoreOp::Register {
            session_idx,
            vendor,
            workspace,
            description,
            conversation_id,
            metadata,
            supports_claude_channel,
            mode,
            caller_already_bound,
            secret_choice,
            has_active_listener,
            ttl_seconds,
        } => {
            let session_name = ALL_SESSIONS[*session_idx];
            let session_id = parse_session_id(session_name);
            let provided_secret = tracker.resolve_secret(session_name, &session_id, *secret_choice);
            let generated_secret = parse_secret(&format!("sec-gen-{step}"));
            let input = RegisterInput {
                session_id: session_id.clone(),
                vendor: vendor.clone(),
                workspace: workspace.clone(),
                description: description.clone(),
                conversation_id: conversation_id.clone(),
                metadata: metadata.clone(),
                supports_claude_channel: *supports_claude_channel,
                mode: *mode,
                caller_already_bound: *caller_already_bound,
                provided_secret,
                generated_secret,
                has_active_listener: *has_active_listener,
                session_ttl_seconds: *ttl_seconds,
                static_identity: static_policy_for(session_name),
                now: tracker.now(),
            };
            let ref_res = reference.register(input.clone());
            let cand_res = candidate.register(input);
            compare_results("register", step, &ref_res, &cand_res)?;
            if let Ok(stored) = ref_res {
                tracker.record_secret(&session_id, stored.session_secret);
            }
        }
        StoreOp::MarkSessionExited { session_idx } => {
            let session_id = parse_session_id(ALL_SESSIONS[*session_idx]);
            let now = tracker.now();
            let ref_res = reference.mark_session_exited(&session_id, now);
            let cand_res = candidate.mark_session_exited(&session_id, now);
            compare_results("mark_session_exited", step, &ref_res, &cand_res)?;
        }
        StoreOp::SendMessage {
            from_idx,
            to,
            thread_id,
            idempotency_key,
            body,
            metadata,
            require_ack,
            ack_timeout_seconds,
            unread_alert_after_seconds,
        } => {
            let from_session = parse_session_id(ALL_SESSIONS[*from_idx]);
            let to_session = match *to {
                RecipientChoice::Pool(idx) => parse_session_id(ALL_SESSIONS[idx]),
                RecipientChoice::UnknownGhost => parse_session_id(UNKNOWN_TARGET_SESSION),
            };
            let now = tracker.now();
            let unread_alert_at = unread_alert_after_seconds
                .filter(|&secs| secs > 0)
                .map(|secs| now.saturating_add_secs(secs));
            let input = SendMessageInput {
                from_session,
                to_session,
                thread_id: thread_id.clone(),
                idempotency_key: idempotency_key.as_deref().map(parse_idempotency_key),
                body: body.clone(),
                metadata: metadata.clone(),
                require_ack: *require_ack,
                ack_timeout_seconds: *ack_timeout_seconds,
                unread_alert_at,
                now,
            };
            let ref_res = reference.send_message(input.clone());
            let cand_res = candidate.send_message(input);
            compare_results("send_message", step, &ref_res, &cand_res)?;
            if let Ok(stored) = ref_res {
                tracker.record_message_id(stored.message.id);
            }
        }
        StoreOp::DrainUnread {
            session_idx,
            backdate_ms,
            redelivery,
            verify_immediate_redrain_empty,
            reverse_sync_node_idx,
        } => {
            let session_id = parse_session_id(ALL_SESSIONS[*session_idx]);
            let drain_now = tracker.timestamp_minus(*backdate_ms);
            let reverse_ctx = reverse_sync_node_idx.map(|idx| tracker.next_reverse_context(idx));
            let ref_res = reference.drain_unread_with_reverse_sync(
                &session_id,
                drain_now,
                *redelivery,
                reverse_ctx.as_ref(),
            );
            let cand_res = candidate.drain_unread_with_reverse_sync(
                &session_id,
                drain_now,
                *redelivery,
                reverse_ctx.as_ref(),
            );
            compare_results("drain_unread_with_reverse_sync", step, &ref_res, &cand_res)?;
            if let Ok(ref outcome) = ref_res {
                assert_fifo_delivered(
                    step,
                    "drain_unread",
                    &session_id,
                    drain_now,
                    &outcome.delivered,
                )?;
                for entry in &outcome.reverse_outbox {
                    tracker.record_outbox_id(entry.id);
                }
            }
            if *verify_immediate_redrain_empty {
                let ref_again = reference.drain_unread(&session_id, drain_now, *redelivery);
                let cand_again = candidate.drain_unread(&session_id, drain_now, *redelivery);
                compare_results("drain_unread_redrain", step, &ref_again, &cand_again)?;
                if let Ok(ref redrained) = ref_again
                    && !redrained.is_empty()
                {
                    return Err(TestCaseError::fail(format!(
                        "step {step} (drain_unread_redrain): expected empty immediate re-drain, got {} messages",
                        redrained.len()
                    )));
                }
            }
        }
        StoreOp::DrainMatchingReply {
            to_idx,
            from_idx,
            thread_id,
            since_back_ms,
            backdate_ms,
            redelivery,
            reverse_sync_node_idx,
        } => {
            let to_session = parse_session_id(ALL_SESSIONS[*to_idx]);
            let from_session = parse_session_id(ALL_SESSIONS[*from_idx]);
            let since = tracker.timestamp_minus(*since_back_ms);
            let drain_now = tracker.timestamp_minus(*backdate_ms);
            let reverse_ctx = reverse_sync_node_idx.map(|idx| tracker.next_reverse_context(idx));
            let ref_res = reference.drain_matching_reply_with_reverse_sync(
                &to_session,
                &from_session,
                thread_id.as_deref(),
                since,
                drain_now,
                *redelivery,
                reverse_ctx.as_ref(),
            );
            let cand_res = candidate.drain_matching_reply_with_reverse_sync(
                &to_session,
                &from_session,
                thread_id.as_deref(),
                since,
                drain_now,
                *redelivery,
                reverse_ctx.as_ref(),
            );
            compare_results(
                "drain_matching_reply_with_reverse_sync",
                step,
                &ref_res,
                &cand_res,
            )?;
            if let Ok(ref outcome) = ref_res {
                if let Some(ref reply) = outcome.reply {
                    assert_fifo_delivered(
                        step,
                        "drain_matching_reply",
                        &to_session,
                        drain_now,
                        std::slice::from_ref(reply),
                    )?;
                }
                if let Some(ref entry) = outcome.reverse_outbox {
                    tracker.record_outbox_id(entry.id);
                }
            }
        }
        StoreOp::ListMessages {
            caller_idx,
            peer_idx,
            thread_id,
            since_target,
            limit,
        } => {
            let query = MessageHistoryQuery {
                caller_session: parse_session_id(ALL_SESSIONS[*caller_idx]),
                peer: peer_idx.map(|idx| parse_session_id(ALL_SESSIONS[idx])),
                thread_id: thread_id.clone(),
                since_id: since_target.map(|t| tracker.resolve_message_target(t)),
                limit: *limit,
            };
            let ref_res = reference.list_messages(&query);
            let cand_res = candidate.list_messages(&query);
            compare_results("list_messages", step, &ref_res, &cand_res)?;
            if let Ok(ref rows) = ref_res {
                assert_history_invariants(step, &query, rows)?;
            }
        }
        StoreOp::GetMessage { caller_idx, target } => {
            let caller = parse_session_id(ALL_SESSIONS[*caller_idx]);
            let message_id = tracker.resolve_message_target(*target);
            let ref_res = reference.get_message(&caller, message_id);
            let cand_res = candidate.get_message(&caller, message_id);
            compare_results("get_message", step, &ref_res, &cand_res)?;
            if let Ok(ref msg) = ref_res
                && msg.from_session != caller
                && msg.to_session != caller
            {
                return Err(TestCaseError::fail(format!(
                    "step {step} (get_message): returned out-of-scope message {} for caller {caller}",
                    msg.id
                )));
            }
        }
        StoreOp::AckMessage {
            caller_idx,
            target,
            status,
            note,
            reverse_sync_node_idx,
        } => {
            let caller = parse_session_id(ALL_SESSIONS[*caller_idx]);
            let message_id = tracker.resolve_message_target(*target);
            let now = tracker.now();
            let reverse_ctx = reverse_sync_node_idx.map(|idx| tracker.next_reverse_context(idx));
            let input = AckMessageInput {
                caller_session: caller.clone(),
                message_id,
                status: *status,
                note: note.clone(),
                now,
            };
            let ref_res =
                reference.ack_message_with_reverse_sync(input.clone(), reverse_ctx.as_ref());
            let cand_res = candidate.ack_message_with_reverse_sync(input, reverse_ctx.as_ref());
            compare_results("ack_message_with_reverse_sync", step, &ref_res, &cand_res)?;
            if let Ok(ref stored) = ref_res {
                let msg = &stored.message;
                if let Some(ref entry) = stored.reverse_outbox {
                    tracker.record_outbox_id(entry.id);
                }
                if msg.to_session != caller {
                    return Err(TestCaseError::fail(format!(
                        "step {step} (ack_message): allowed non-recipient {caller} to ack message {} addressed to {}",
                        msg.id, msg.to_session
                    )));
                }
                if msg.ack_state != status.into_ack_state() || msg.ack_updated_at_ms != Some(now) {
                    return Err(TestCaseError::fail(format!(
                        "step {step} (ack_message): unexpected post-ack fields on message {}: state={:?}, updated_at={:?}",
                        msg.id, msg.ack_state, msg.ack_updated_at_ms
                    )));
                }
                if !matches!(msg.status, DeliveryStatus::Delivered { .. }) {
                    return Err(TestCaseError::fail(format!(
                        "step {step} (ack_message): acknowledged message {} must be Delivered, got {:?}",
                        msg.id, msg.status
                    )));
                }
                if msg.delivery_attempts == 0 {
                    return Err(TestCaseError::fail(format!(
                        "step {step} (ack_message): acknowledged message {} had delivery_attempts == 0",
                        msg.id
                    )));
                }
                if msg.ack_state.is_terminal() && msg.ack_deadline_at_ms.is_some() {
                    return Err(TestCaseError::fail(format!(
                        "step {step} (ack_message): terminal message {} retained ack_deadline_at_ms={:?}",
                        msg.id, msg.ack_deadline_at_ms
                    )));
                }
            }
        }
        StoreOp::ListSessions { ttl_seconds } => {
            let now = tracker.now();
            let ref_res = reference.list_sessions(now, *ttl_seconds);
            let cand_res = candidate.list_sessions(now, *ttl_seconds);
            compare_results("list_sessions", step, &ref_res, &cand_res)?;
        }
        StoreOp::Query {
            view,
            sessions,
            messages,
            since_target,
            created_after_back_ms,
            created_before_back_ms,
            delivered_after_back_ms,
            delivered_before_back_ms,
            group_by,
            sort,
            limit,
            include_body,
            caller_idx,
            default_ttl_seconds,
            default_exclude_self,
            active_listener_mask,
        } => {
            let now = tracker.now();
            let caller = caller_idx.map(|idx| parse_session_id(ALL_SESSIONS[idx]));
            let active_listeners = active_listeners_from_mask(*active_listener_mask);
            let resolved_messages = messages.as_deref().cloned().map(|mut filter| {
                filter.since_id = since_target.map(|t| tracker.resolve_message_target(t));
                filter.created_after_ms =
                    created_after_back_ms.map(|back| tracker.timestamp_minus(back));
                filter.created_before_ms =
                    created_before_back_ms.map(|back| tracker.timestamp_minus(back));
                filter.delivered_after_ms =
                    delivered_after_back_ms.map(|back| tracker.timestamp_minus(back));
                filter.delivered_before_ms =
                    delivered_before_back_ms.map(|back| tracker.timestamp_minus(back));
                filter
            });
            let query = Query {
                view: *view,
                sessions: sessions.as_deref().cloned(),
                messages: resolved_messages,
                group_by: *group_by,
                sort: *sort,
                limit: *limit,
                include_body: *include_body,
            };
            let ctx = StorageQueryContext::new(now, *default_ttl_seconds)
                .with_caller(caller.as_ref())
                .with_default_exclude_self(*default_exclude_self)
                .with_active_listeners(&active_listeners);
            let ref_res = reference.query(&query, &ctx);
            let cand_res = candidate.query(&query, &ctx);
            compare_results("query", step, &ref_res, &cand_res)?;
        }
        StoreOp::CallerAwareness {
            session_idx,
            session_ttl_seconds,
            min_age_seconds,
            max_items,
            order,
        } => {
            let now = tracker.now();
            let session_id = parse_session_id(ALL_SESSIONS[*session_idx]);
            let request = CallerAwarenessRequest {
                session_id: &session_id,
                now,
                session_ttl_seconds: *session_ttl_seconds,
                min_age_seconds: *min_age_seconds,
                max_items: *max_items,
                order: *order,
            };
            let ref_res = reference.caller_awareness(&request);
            let cand_res = candidate.caller_awareness(&request);
            compare_results("caller_awareness", step, &ref_res, &cand_res)?;
        }
        StoreOp::RevokeMessage { caller_idx, target } => {
            let caller = parse_session_id(ALL_SESSIONS[*caller_idx]);
            let message_id = tracker.resolve_message_target(*target);
            let now = tracker.now();
            let ref_res = reference.revoke_message(&caller, message_id, now);
            let cand_res = candidate.revoke_message(&caller, message_id, now);
            compare_results("revoke_message", step, &ref_res, &cand_res)?;
            if let Ok(ref revoked) = ref_res
                && (revoked.ack_deadline_at_ms.is_some() || revoked.is_ack_expired(now))
            {
                return Err(TestCaseError::fail(format!(
                    "step {step} (revoke_message): revoked message {} must have no deadline and !is_ack_expired",
                    revoked.id
                )));
            }
        }
        StoreOp::ClaimDueUnreadAlerts { limit } => {
            let now = tracker.now();
            let ref_res = reference.claim_due_unread_alerts(now, *limit);
            let cand_res = candidate.claim_due_unread_alerts(now, *limit);
            compare_results("claim_due_unread_alerts", step, &ref_res, &cand_res)?;
            if let Ok(ref claimed) = ref_res {
                assert_claimed_alerts_invariants(step, now, *limit, claimed)?;
            }
        }
        StoreOp::ClaimDueAckExpiryAlerts { limit } => {
            let now = tracker.now();
            let ref_res = reference.claim_due_ack_expiry_alerts(now, *limit);
            let cand_res = candidate.claim_due_ack_expiry_alerts(now, *limit);
            compare_results("claim_due_ack_expiry_alerts", step, &ref_res, &cand_res)?;
            if let Ok(ref claimed) = ref_res {
                assert_claimed_ack_expiry_alerts_invariants(step, now, *limit, claimed)?;
            }
        }
        StoreOp::ClaimAndEnqueueDueAlerts {
            kind,
            limit,
            session_ttl_seconds,
            active_listener_mask,
        } => {
            let now = tracker.now();
            let active_listeners = active_listeners_from_mask(*active_listener_mask);
            let ctx = AlertSweepContext {
                now,
                limit: *limit,
                session_ttl_seconds: *session_ttl_seconds,
                active_listeners: &active_listeners,
            };
            let ref_res = reference.claim_and_enqueue_due_alerts(*kind, &ctx);
            let cand_res = candidate.claim_and_enqueue_due_alerts(*kind, &ctx);
            compare_results("claim_and_enqueue_due_alerts", step, &ref_res, &cand_res)?;
            if let Ok(ref outcome) = ref_res {
                for alert in &outcome.enqueued {
                    tracker.record_message_id(alert.id);
                }
            }
        }
        StoreOp::MarkOutboundUnreadSurfaced { from_idx, targets } => {
            let from_session = parse_session_id(ALL_SESSIONS[*from_idx]);
            let ids: Vec<MessageId> = targets
                .iter()
                .map(|target| tracker.resolve_message_target(*target))
                .collect();
            let now = tracker.now();
            let ref_res = reference.mark_outbound_unread_surfaced(&from_session, &ids, now);
            let cand_res = candidate.mark_outbound_unread_surfaced(&from_session, &ids, now);
            compare_results("mark_outbound_unread_surfaced", step, &ref_res, &cand_res)?;
        }
        StoreOp::ClaimResolvedOutboundUnreads { from_idx } => {
            let from_session = parse_session_id(ALL_SESSIONS[*from_idx]);
            let now = tracker.now();
            let ref_res = reference.claim_resolved_outbound_unreads(&from_session, now);
            let cand_res = candidate.claim_resolved_outbound_unreads(&from_session, now);
            compare_results("claim_resolved_outbound_unreads", step, &ref_res, &cand_res)?;
            if let Ok(ref resolved) = ref_res {
                for pair in resolved.windows(2) {
                    if pair[0].message_id >= pair[1].message_id {
                        return Err(TestCaseError::fail(format!(
                            "step {step} (claim_resolved_outbound_unreads): non-ascending IDs {:?} >= {:?}",
                            pair[0].message_id, pair[1].message_id
                        )));
                    }
                }
                for item in resolved {
                    match item.state {
                        ResolvedOutboundState::Delivered => {
                            if item.waited_seconds.is_none() {
                                return Err(TestCaseError::fail(format!(
                                    "step {step} (claim_resolved_outbound_unreads): delivered message {} missing waited_seconds",
                                    item.message_id
                                )));
                            }
                        }
                        ResolvedOutboundState::Revoked => {
                            if item.waited_seconds.is_some() {
                                return Err(TestCaseError::fail(format!(
                                    "step {step} (claim_resolved_outbound_unreads): revoked message {} must omit waited_seconds",
                                    item.message_id
                                )));
                            }
                        }
                    }
                }
                if !resolved.is_empty() {
                    let ref_again = reference.claim_resolved_outbound_unreads(&from_session, now);
                    let cand_again = candidate.claim_resolved_outbound_unreads(&from_session, now);
                    compare_results(
                        "claim_resolved_outbound_unreads.redrain",
                        step,
                        &ref_again,
                        &cand_again,
                    )?;
                    if !ref_again.as_ref().is_ok_and(Vec::is_empty) {
                        return Err(TestCaseError::fail(format!(
                            "step {step} (claim_resolved_outbound_unreads): immediate re-claim returned duplicates: {ref_again:?}"
                        )));
                    }
                }
            }
        }
        StoreOp::PruneExpired { ttl_seconds } => {
            let now = tracker.now();
            let ref_res = reference.prune_expired(now, *ttl_seconds);
            let cand_res = candidate.prune_expired(now, *ttl_seconds);
            compare_results("prune_expired", step, &ref_res, &cand_res)?;
        }
        StoreOp::SaveMcpSession {
            mcp_idx,
            payload_idx,
            bound_session_idx,
        } => {
            let bound_session_id = bound_session_idx.map(|idx| parse_session_id(ALL_SESSIONS[idx]));
            let session_epoch = bound_session_id
                .as_ref()
                .and_then(|id| reference.get_session(id).ok().flatten())
                .map_or(1, |s| s.session_epoch);
            let session = StoredMcpSession {
                mcp_session_id: MCP_SESSIONS[*mcp_idx].to_owned(),
                initialize_params_json: MCP_INIT_PAYLOADS[*payload_idx].to_owned(),
                bound_session_id,
                session_epoch,
                updated_at_ms: tracker.now(),
            };
            let ref_res = reference.save_mcp_session(&session);
            let cand_res = candidate.save_mcp_session(&session);
            compare_results("save_mcp_session", step, &ref_res, &cand_res)?;
        }
        StoreOp::BindMcpSession {
            mcp_idx,
            session_idx,
        } => {
            let mcp_id = MCP_SESSIONS[*mcp_idx];
            let bound = parse_session_id(ALL_SESSIONS[*session_idx]);
            let session_epoch = reference
                .get_session(&bound)
                .ok()
                .flatten()
                .map_or(1, |s| s.session_epoch);
            let now = tracker.now();
            let ref_res = reference.bind_mcp_session(mcp_id, &bound, session_epoch, now);
            let cand_res = candidate.bind_mcp_session(mcp_id, &bound, session_epoch, now);
            compare_results("bind_mcp_session", step, &ref_res, &cand_res)?;
        }
        StoreOp::DeleteMcpSession { mcp_idx } => {
            let mcp_id = MCP_SESSIONS[*mcp_idx];
            let ref_res = reference.delete_mcp_session(mcp_id);
            let cand_res = candidate.delete_mcp_session(mcp_id);
            compare_results("delete_mcp_session", step, &ref_res, &cand_res)?;
        }
        StoreOp::EnqueueFederatedSend {
            from_idx,
            remote_to_idx,
            origin_node_idx,
            target_node_idx,
            next_hop_node_idx,
            envelope_counter,
            thread_id,
            idempotency_key,
            body,
            metadata,
            require_ack,
            ack_timeout_seconds,
            unread_alert_after_seconds,
            payload_json,
        } => {
            let now = tracker.now();
            let unread_alert_at = unread_alert_after_seconds
                .filter(|&secs| secs > 0)
                .map(|secs| now.saturating_add_secs(secs));
            let input = EnqueueFederatedSendInput {
                from_session: parse_session_id(ALL_SESSIONS[*from_idx]),
                to_session: parse_session_id(REMOTE_SESSIONS[*remote_to_idx]),
                thread_id: thread_id.clone(),
                idempotency_key: idempotency_key.as_deref().map(parse_idempotency_key),
                body: body.clone(),
                metadata: metadata.clone(),
                require_ack: *require_ack,
                ack_timeout_seconds: *ack_timeout_seconds,
                unread_alert_at,
                origin_node: parse_node_id(NODE_IDS[*origin_node_idx]),
                target_node: parse_node_id(NODE_IDS[*target_node_idx]),
                next_hop_node: parse_node_id(NODE_IDS[*next_hop_node_idx]),
                envelope_id: make_envelope_id(*envelope_counter),
                payload_json: payload_json.clone(),
                now,
            };
            let ref_res = reference.enqueue_federated_send(input.clone());
            let cand_res = candidate.enqueue_federated_send(input);
            compare_results("enqueue_federated_send", step, &ref_res, &cand_res)?;
            if let Ok(stored) = ref_res {
                tracker.record_message_id(stored.message.id);
                tracker.record_outbox_id(stored.outbox.id);
                if stored.message.ack_deadline_at_ms.is_some()
                    && stored.message.status.is_queued_for_peer()
                {
                    return Err(TestCaseError::fail(format!(
                        "step {step} (enqueue_federated_send): QueuedForPeer message {} must never set ack_deadline_at_ms",
                        stored.message.id
                    )));
                }
            }
        }
        StoreOp::IngestFederatedMessage {
            origin_node_idx,
            origin_message_id,
            envelope_counter,
            remote_from_idx,
            to,
            thread_id,
            body,
            metadata,
            require_ack,
            ack_timeout_seconds,
        } => {
            let to_session = match *to {
                RecipientChoice::Pool(idx) => parse_session_id(ALL_SESSIONS[idx]),
                RecipientChoice::UnknownGhost => parse_session_id(UNKNOWN_TARGET_SESSION),
            };
            let input = IngestFederatedMessageInput {
                origin_node: parse_node_id(NODE_IDS[*origin_node_idx]),
                origin_message_id: origin_message_id.map(|id| MessageId::new(id).unwrap()),
                envelope_id: make_envelope_id(*envelope_counter),
                from_session: parse_session_id(REMOTE_SESSIONS[*remote_from_idx]),
                to_session,
                thread_id: thread_id.clone(),
                body: body.clone(),
                metadata: metadata.clone(),
                require_ack: *require_ack,
                ack_timeout_seconds: *ack_timeout_seconds,
                now: tracker.now(),
            };
            let ref_res = reference.ingest_federated_message(input.clone());
            let cand_res = candidate.ingest_federated_message(input);
            compare_results("ingest_federated_message", step, &ref_res, &cand_res)?;
            if let Ok(stored) = ref_res {
                tracker.record_message_id(stored.message.id);
            }
        }
        StoreOp::EnqueueRelayEnvelope {
            envelope_kind,
            origin_node_idx,
            target_node_idx,
            next_hop_node_idx,
            origin_message_id,
            envelope_counter,
            payload_json,
        } => {
            let input = EnqueueRelayEnvelopeInput {
                envelope_kind: *envelope_kind,
                target_node: parse_node_id(NODE_IDS[*target_node_idx]),
                next_hop_node: parse_node_id(NODE_IDS[*next_hop_node_idx]),
                origin_node: parse_node_id(NODE_IDS[*origin_node_idx]),
                origin_message_id: origin_message_id.map(|id| MessageId::new(id).unwrap()),
                envelope_id: make_envelope_id(*envelope_counter),
                payload_json: payload_json.clone(),
                now: tracker.now(),
            };
            let ref_res = reference.enqueue_relay_envelope(input.clone());
            let cand_res = candidate.enqueue_relay_envelope(input);
            compare_results("enqueue_relay_envelope", step, &ref_res, &cand_res)?;
            if let Ok(stored) = ref_res {
                tracker.record_outbox_id(stored.entry.id);
            }
        }
        StoreOp::ClaimDueOutboxEntries {
            next_hop_node_idx,
            claim_lease_ms,
            limit,
        } => {
            let now = tracker.now();
            let input = ClaimOutboxEntriesInput {
                next_hop_node: next_hop_node_idx.map(|idx| parse_node_id(NODE_IDS[idx])),
                now,
                claim_lease_ms: *claim_lease_ms,
                limit: *limit,
            };
            let ref_res = reference.claim_due_outbox_entries(&input);
            let cand_res = candidate.claim_due_outbox_entries(&input);
            compare_results("claim_due_outbox_entries", step, &ref_res, &cand_res)?;
            if let Ok(ref claimed) = ref_res {
                assert_claimed_outbox_invariants(step, &input, claimed)?;
            }
        }
        StoreOp::MarkOutboxDelivered {
            target,
            destination_confirmed,
            next_hop_node_idx,
        } => {
            let input = MarkOutboxDeliveredInput {
                outbox_id: tracker.resolve_outbox_target(*target),
                destination_confirmed: *destination_confirmed,
                next_hop_node: next_hop_node_idx.map(|i| parse_node_id(NODE_IDS[i])),
                now: tracker.now(),
            };
            let ref_res = reference.mark_outbox_delivered(input.clone());
            let cand_res = candidate.mark_outbox_delivered(input);
            compare_results("mark_outbox_delivered", step, &ref_res, &cand_res)?;
        }
        StoreOp::MarkOutboxRetry {
            target,
            backoff_ms,
            last_error,
            next_hop_node_idx,
        } => {
            let now = tracker.now();
            let input = MarkOutboxRetryInput {
                outbox_id: tracker.resolve_outbox_target(*target),
                next_attempt_at: now.saturating_add_ms(*backoff_ms),
                last_error: last_error.clone(),
                next_hop_node: next_hop_node_idx.map(|idx| parse_node_id(NODE_IDS[idx])),
                now,
            };
            let ref_res = reference.mark_outbox_retry(input.clone());
            let cand_res = candidate.mark_outbox_retry(input);
            compare_results("mark_outbox_retry", step, &ref_res, &cand_res)?;
        }
        StoreOp::MarkOutboxFailed { target, last_error } => {
            let input = MarkOutboxFailedInput {
                outbox_id: tracker.resolve_outbox_target(*target),
                last_error: last_error.clone(),
                now: tracker.now(),
            };
            let ref_res = reference.mark_outbox_failed(input.clone());
            let cand_res = candidate.mark_outbox_failed(input);
            compare_results("mark_outbox_failed", step, &ref_res, &cand_res)?;
        }
        StoreOp::PullRelayEnvelopes {
            target_node_idx,
            after_target,
            limit,
        } => {
            let input = PullRelayEnvelopesInput {
                target_node: parse_node_id(NODE_IDS[*target_node_idx]),
                after_id: after_target.map(|t| tracker.resolve_outbox_target(t)),
                limit: *limit,
            };
            let ref_res = reference.pull_relay_envelopes(&input);
            let cand_res = candidate.pull_relay_envelopes(&input);
            compare_results("pull_relay_envelopes", step, &ref_res, &cand_res)?;
        }
        StoreOp::AckRelayEnvelopes {
            target_node_idx,
            targets,
        } => {
            let input = AckRelayEnvelopesInput {
                target_node: parse_node_id(NODE_IDS[*target_node_idx]),
                outbox_ids: targets
                    .iter()
                    .map(|t| tracker.resolve_outbox_target(*t))
                    .collect(),
                now: tracker.now(),
            };
            let ref_res = reference.ack_relay_envelopes(input.clone());
            let cand_res = candidate.ack_relay_envelopes(input);
            compare_results("ack_relay_envelopes", step, &ref_res, &cand_res)?;
        }
        StoreOp::RevokeMessageWithRouting {
            caller_idx,
            target,
            remote_next_hop_idx,
            relayed_next_hop_idx,
            paired_outbox_in_flight,
        } => {
            let input = RevokeMessageInput {
                from_session: parse_session_id(ALL_SESSIONS[*caller_idx]),
                message_id: tracker.resolve_message_target(*target),
                now: tracker.now(),
                remote_revoke_next_hop: remote_next_hop_idx.map(|i| parse_node_id(NODE_IDS[i])),
                relayed_revoke_next_hop: relayed_next_hop_idx.map(|i| parse_node_id(NODE_IDS[i])),
                paired_outbox_in_flight: *paired_outbox_in_flight,
            };
            let ref_res = reference.revoke_message_with_routing(input.clone());
            let cand_res = candidate.revoke_message_with_routing(input);
            compare_results("revoke_message_with_routing", step, &ref_res, &cand_res)?;
            if let Ok(ref stored) = ref_res
                && let Some(ref entry) = stored.revoke_outbox
            {
                tracker.record_outbox_id(entry.id);
            }
        }
        StoreOp::ApplyDeliveryReceipt {
            local_node_idx,
            reporting_node_idx,
            envelope_counter,
            revoke_outbox,
            delivered_back_ms,
        } => {
            let now = tracker.now();
            let input = ApplyDeliveryReceiptInput {
                local_node: parse_node_id(NODE_IDS[*local_node_idx]),
                reporting_node: parse_node_id(NODE_IDS[*reporting_node_idx]),
                original_envelope_id: make_envelope_id(*envelope_counter),
                revoke_outbox_id: revoke_outbox.map(|t| tracker.resolve_outbox_target(t)),
                delivered_at: tracker.timestamp_minus(*delivered_back_ms),
                now,
            };
            let ref_res = reference.apply_federated_delivery_receipt(input.clone());
            let cand_res = candidate.apply_federated_delivery_receipt(input);
            compare_results(
                "apply_federated_delivery_receipt",
                step,
                &ref_res,
                &cand_res,
            )?;
        }
        StoreOp::ApplyFederatedAck {
            local_node_idx,
            reporting_node_idx,
            envelope_counter,
            ack_status,
            ack_note,
            updated_back_ms,
            delivered_back_ms,
        } => {
            let now = tracker.now();
            let input = ApplyFederatedAckInput {
                local_node: parse_node_id(NODE_IDS[*local_node_idx]),
                reporting_node: parse_node_id(NODE_IDS[*reporting_node_idx]),
                original_envelope_id: make_envelope_id(*envelope_counter),
                ack_status: *ack_status,
                ack_note: ack_note.clone(),
                updated_at: tracker.timestamp_minus(*updated_back_ms),
                delivered_at: delivered_back_ms.map(|b| tracker.timestamp_minus(b)),
                now,
            };
            let ref_res = reference.apply_federated_ack(input.clone());
            let cand_res = candidate.apply_federated_ack(input);
            compare_results("apply_federated_ack", step, &ref_res, &cand_res)?;
        }
        StoreOp::ApplyRemoteRevokeRequest {
            origin_node_idx,
            envelope_counter,
            local_node_idx,
            next_hop_idx,
            enqueue_reverse_confirm,
        } => {
            let now = tracker.now();
            let reverse_reply = local_node_idx.map(|local_idx| ReverseRevokeReplyConfig {
                local_node: parse_node_id(NODE_IDS[local_idx]),
                next_hop_node: parse_node_id(NODE_IDS[*next_hop_idx]),
                reverse_envelope_id: tracker.next_reverse_envelope_id(now),
                enqueue_reverse_confirm: *enqueue_reverse_confirm,
            });
            let input = ApplyRemoteRevokeRequestInput {
                origin_node: parse_node_id(NODE_IDS[*origin_node_idx]),
                original_envelope_id: make_envelope_id(*envelope_counter),
                now,
                reverse_reply,
            };
            let ref_res = reference.apply_remote_revoke_request(input.clone());
            let cand_res = candidate.apply_remote_revoke_request(input);
            compare_results("apply_remote_revoke_request", step, &ref_res, &cand_res)?;
            if let Ok(
                ApplyRemoteRevokeStatus::Revoked {
                    reverse_outbox: Some(ref entry),
                    ..
                }
                | ApplyRemoteRevokeStatus::AlreadyRevoked {
                    reverse_outbox: Some(ref entry),
                    ..
                }
                | ApplyRemoteRevokeStatus::AlreadyDelivered {
                    reverse_outbox: Some(ref entry),
                    ..
                },
            ) = ref_res
            {
                tracker.record_outbox_id(entry.id);
            }
        }
        StoreOp::ReconcileOriginRevoke {
            local_node_idx,
            reporting_node_idx,
            envelope_counter,
            revoke_outbox,
        } => {
            let now = tracker.now();
            let input = ReconcileOriginRevokeInput {
                local_node: parse_node_id(NODE_IDS[*local_node_idx]),
                reporting_node: reporting_node_idx.map(|i| parse_node_id(NODE_IDS[i])),
                original_envelope_id: make_envelope_id(*envelope_counter),
                revoke_outbox_id: revoke_outbox.map(|t| tracker.resolve_outbox_target(t)),
                revoked_at: now,
                now,
            };
            let ref_res = reference.reconcile_origin_revoke(input.clone());
            let cand_res = candidate.reconcile_origin_revoke(input);
            compare_results("reconcile_origin_revoke", step, &ref_res, &cand_res)?;
        }
        StoreOp::CancelRelayMessageOrEnqueueRevoke {
            origin_node_idx,
            target_node_idx,
            original_envelope_counter,
            revoke_envelope_counter,
            origin_message_id,
            payload_json,
            buffered_message_in_flight_or_pulled,
        } => {
            let input = RelayRevokeInput {
                origin_node: parse_node_id(NODE_IDS[*origin_node_idx]),
                target_node: parse_node_id(NODE_IDS[*target_node_idx]),
                original_envelope_id: make_envelope_id(*original_envelope_counter),
                revoke_envelope_id: make_envelope_id(*revoke_envelope_counter),
                origin_message_id: origin_message_id.map(|id| MessageId::new(id).unwrap()),
                payload_json: payload_json.clone(),
                buffered_message_in_flight_or_pulled: *buffered_message_in_flight_or_pulled,
                now: tracker.now(),
            };
            let ref_res = reference.cancel_relay_message_or_enqueue_revoke(input.clone());
            let cand_res = candidate.cancel_relay_message_or_enqueue_revoke(input);
            compare_results(
                "cancel_relay_message_or_enqueue_revoke",
                step,
                &ref_res,
                &cand_res,
            )?;
            if let Ok(RelayRevokeStatus::EnqueuedForward { ref entry, .. }) = ref_res {
                tracker.record_outbox_id(entry.id);
            }
        }
        StoreOp::SettleAbortedSendWithQueuedRevoke { target } => {
            let outbox_id = tracker.resolve_outbox_target(*target);
            let now = tracker.now();
            let ref_res = reference.settle_aborted_send_with_queued_revoke(outbox_id, now);
            let cand_res = candidate.settle_aborted_send_with_queued_revoke(outbox_id, now);
            compare_results(
                "settle_aborted_send_with_queued_revoke",
                step,
                &ref_res,
                &cand_res,
            )?;
        }
        StoreOp::Restart => {
            let ref_res = reference.restart();
            let cand_res = candidate.restart();
            compare_results("restart", step, &ref_res, &cand_res)?;
        }
    }
    Ok(())
}

fn assert_claimed_alerts_invariants(
    step: usize,
    now: TimestampMs,
    limit: usize,
    claimed: &[MessageRecord],
) -> Result<(), TestCaseError> {
    if claimed.len() > limit {
        return Err(TestCaseError::fail(format!(
            "step {step} (claim_due_unread_alerts): returned {} rows exceeding limit {limit}",
            claimed.len()
        )));
    }
    for pair in claimed.windows(2) {
        let lhs = (pair[0].unread_alert_at, pair[0].id);
        let rhs = (pair[1].unread_alert_at, pair[1].id);
        if lhs >= rhs {
            return Err(TestCaseError::fail(format!(
                "step {step} (claim_due_unread_alerts): expected strictly ascending (unread_alert_at, id), saw {lhs:?} then {rhs:?}"
            )));
        }
    }
    for msg in claimed {
        if !msg.status.is_pending() && !msg.status.is_queued_for_peer() {
            return Err(TestCaseError::fail(format!(
                "step {step} (claim_due_unread_alerts): claimed non-pending/non-queued message {} ({:?})",
                msg.id, msg.status
            )));
        }
        if msg.unread_alert_at.is_none_or(|at| at > now) {
            return Err(TestCaseError::fail(format!(
                "step {step} (claim_due_unread_alerts): claimed message {} with alert_at={:?} > now={now:?}",
                msg.id, msg.unread_alert_at
            )));
        }
        if msg.unread_alert_sent_at != Some(now) {
            return Err(TestCaseError::fail(format!(
                "step {step} (claim_due_unread_alerts): claimed message {} had unread_alert_sent_at={:?}, expected Some({now:?})",
                msg.id, msg.unread_alert_sent_at
            )));
        }
    }
    Ok(())
}

fn assert_claimed_ack_expiry_alerts_invariants(
    step: usize,
    now: TimestampMs,
    limit: usize,
    claimed: &[MessageRecord],
) -> Result<(), TestCaseError> {
    if claimed.len() > limit {
        return Err(TestCaseError::fail(format!(
            "step {step} (claim_due_ack_expiry_alerts): returned {} rows exceeding limit {limit}",
            claimed.len()
        )));
    }
    for pair in claimed.windows(2) {
        let lhs = (pair[0].ack_deadline_at_ms, pair[0].id);
        let rhs = (pair[1].ack_deadline_at_ms, pair[1].id);
        if lhs >= rhs {
            return Err(TestCaseError::fail(format!(
                "step {step} (claim_due_ack_expiry_alerts): expected strictly ascending (ack_deadline_at_ms, id), saw {lhs:?} then {rhs:?}"
            )));
        }
    }
    for msg in claimed {
        if !matches!(msg.status, DeliveryStatus::Delivered { .. }) {
            return Err(TestCaseError::fail(format!(
                "step {step} (claim_due_ack_expiry_alerts): claimed non-delivered message {} ({:?})",
                msg.id, msg.status
            )));
        }
        if !msg.require_ack {
            return Err(TestCaseError::fail(format!(
                "step {step} (claim_due_ack_expiry_alerts): claimed non-require_ack message {}",
                msg.id
            )));
        }
        if msg.ack_state != agentelegraph::core::AckState::Started {
            return Err(TestCaseError::fail(format!(
                "step {step} (claim_due_ack_expiry_alerts): claimed message {} with ack_state={:?}, expected Started",
                msg.id, msg.ack_state
            )));
        }
        if msg.ack_deadline_at_ms.is_none_or(|d| d > now) {
            return Err(TestCaseError::fail(format!(
                "step {step} (claim_due_ack_expiry_alerts): claimed message {} with deadline={:?} > now={now:?}",
                msg.id, msg.ack_deadline_at_ms
            )));
        }
        if msg.ack_expiry_alert_sent_at != Some(now) {
            return Err(TestCaseError::fail(format!(
                "step {step} (claim_due_ack_expiry_alerts): claimed message {} had ack_expiry_alert_sent_at={:?}, expected Some({now:?})",
                msg.id, msg.ack_expiry_alert_sent_at
            )));
        }
    }
    Ok(())
}

fn assert_fifo_delivered(
    step: usize,
    label: &str,
    recipient: &SessionId,
    delivered_at: TimestampMs,
    drained: &[MessageRecord],
) -> Result<(), TestCaseError> {
    for pair in drained.windows(2) {
        if pair[0].id >= pair[1].id {
            return Err(TestCaseError::fail(format!(
                "step {step} ({label}): expected strictly ascending FIFO message IDs, saw {} then {}",
                pair[0].id, pair[1].id
            )));
        }
    }
    for msg in drained {
        if msg.to_session != *recipient {
            return Err(TestCaseError::fail(format!(
                "step {step} ({label}): drained message {} belonged to {}, expected {}",
                msg.id, msg.to_session, recipient
            )));
        }
        if msg.status != (DeliveryStatus::Delivered { at: delivered_at }) {
            return Err(TestCaseError::fail(format!(
                "step {step} ({label}): drained message {} had status {:?}, expected Delivered({delivered_at:?})",
                msg.id, msg.status
            )));
        }
        if msg.delivery_attempts == 0 {
            return Err(TestCaseError::fail(format!(
                "step {step} ({label}): drained message {} had delivery_attempts == 0",
                msg.id
            )));
        }
        let expected_deadline = if msg.require_ack {
            msg.ack_timeout_seconds
                .map(|secs| delivered_at.saturating_add_secs(secs))
        } else {
            None
        };
        if msg.ack_deadline_at_ms != expected_deadline {
            return Err(TestCaseError::fail(format!(
                "step {step} ({label}): drained message {} had ack_deadline_at_ms {:?}, expected {:?}",
                msg.id, msg.ack_deadline_at_ms, expected_deadline
            )));
        }
    }
    Ok(())
}

fn assert_history_invariants(
    step: usize,
    query: &MessageHistoryQuery,
    rows: &[MessageRecord],
) -> Result<(), TestCaseError> {
    let effective_limit = query.effective_limit();
    if rows.len() > effective_limit {
        return Err(TestCaseError::fail(format!(
            "step {step} (list_messages): returned {} rows exceeding effective_limit {effective_limit}",
            rows.len()
        )));
    }
    for pair in rows.windows(2) {
        if pair[0].id >= pair[1].id {
            return Err(TestCaseError::fail(format!(
                "step {step} (list_messages): expected strictly ascending IDs, saw {} then {}",
                pair[0].id, pair[1].id
            )));
        }
    }
    let normalized_thread = query.normalized_thread_id();
    for msg in rows {
        if let Some(since_id) = query.since_id
            && msg.id <= since_id
        {
            return Err(TestCaseError::fail(format!(
                "step {step} (list_messages): returned message {} <= since_id {}",
                msg.id, since_id
            )));
        }
        if !query.matches_scope_and_filters(msg, normalized_thread.as_deref()) {
            return Err(TestCaseError::fail(format!(
                "step {step} (list_messages): returned out-of-scope message {} for query {query:?}",
                msg.id
            )));
        }
    }
    Ok(())
}

fn active_listeners_from_mask(mask: u8) -> BTreeSet<SessionId> {
    ALL_SESSIONS
        .iter()
        .enumerate()
        .filter(|(idx, _)| (mask & (1_u8 << idx)) != 0)
        .map(|(_, name)| parse_session_id(name))
        .collect()
}

/// Verifies full observable state equivalence across health, sessions, secrets,
/// non-destructive message history, older+latest `get_message`, uniform `query`,
/// `caller_awareness`, and persisted MCP sessions.
fn assert_observable_state_parity<R: RestartableStore, C: RestartableStore>(
    step: usize,
    tracker: &OracleTracker,
    reference: &R,
    candidate: &C,
) -> Result<(), TestCaseError> {
    let now = tracker.now();
    compare_results(
        "state.health_check",
        step,
        &reference.health_check(),
        &candidate.health_check(),
    )?;

    for &ttl in TTL_BUCKETS_SECS {
        compare_results(
            "state.list_sessions",
            step,
            &reference.list_sessions(now, ttl),
            &candidate.list_sessions(now, ttl),
        )?;
    }

    let wrong_secret = parse_secret("sec-wrong");
    for &name in ALL_SESSIONS {
        let sid = parse_session_id(name);
        compare_results(
            "state.get_session",
            step,
            &reference.get_session(&sid),
            &candidate.get_session(&sid),
        )?;

        compare_results(
            "state.verify_wrong_secret",
            step,
            &reference.verify_session_secret(&sid, &wrong_secret),
            &candidate.verify_session_secret(&sid, &wrong_secret),
        )?;
        if let Some(secret) = tracker.current_secrets.get(&sid) {
            compare_results(
                "state.verify_current_secret",
                step,
                &reference.verify_session_secret(&sid, secret),
                &candidate.verify_session_secret(&sid, secret),
            )?;
        }
        if let Some(secret) = tracker.previous_secrets.get(&sid) {
            compare_results(
                "state.verify_previous_secret",
                step,
                &reference.verify_session_secret(&sid, secret),
                &candidate.verify_session_secret(&sid, secret),
            )?;
        }

        let history_query = MessageHistoryQuery {
            limit: MAX_HISTORY_LIMIT,
            ..MessageHistoryQuery::new(sid.clone())
        };
        compare_results(
            "state.list_messages",
            step,
            &reference.list_messages(&history_query),
            &candidate.list_messages(&history_query),
        )?;

        // Exercise both oldest, middle, and latest seen message IDs on `get_message`.
        if let Some(&first_id) = tracker.seen_message_ids.first() {
            compare_results(
                "state.get_message.oldest",
                step,
                &reference.get_message(&sid, first_id),
                &candidate.get_message(&sid, first_id),
            )?;
        }
        if tracker.seen_message_ids.len() >= 3 {
            let mid_id = tracker.seen_message_ids[tracker.seen_message_ids.len() / 2];
            compare_results(
                "state.get_message.middle",
                step,
                &reference.get_message(&sid, mid_id),
                &candidate.get_message(&sid, mid_id),
            )?;
        }
        if let Some(&latest_id) = tracker.seen_message_ids.last() {
            compare_results(
                "state.get_message.latest",
                step,
                &reference.get_message(&sid, latest_id),
                &candidate.get_message(&sid, latest_id),
            )?;
        }

        let awareness_req = CallerAwarenessRequest {
            session_id: &sid,
            now,
            session_ttl_seconds: 60,
            min_age_seconds: 0,
            max_items: 5,
            order: CallerAwarenessOrder::OldestFirst,
        };
        compare_results(
            "state.caller_awareness",
            step,
            &reference.caller_awareness(&awareness_req),
            &candidate.caller_awareness(&awareness_req),
        )?;
    }

    let query_ctx = StorageQueryContext::new(now, 60);
    for (label, query) in [
        ("state.query.sessions", Query::default()),
        (
            "state.query.messages_redacted",
            Query {
                view: QueryView::Messages,
                messages: Some(MessageFilter::default()),
                include_body: false,
                ..Query::default()
            },
        ),
        (
            "state.query.messages_queued_for_peer",
            Query {
                view: QueryView::Messages,
                messages: Some(MessageFilter {
                    state: vec![agentelegraph::core::DeliveryState::QueuedForPeer],
                    ..MessageFilter::default()
                }),
                include_body: false,
                ..Query::default()
            },
        ),
        (
            "state.query.messages_stale_recipient",
            Query {
                view: QueryView::Messages,
                messages: Some(MessageFilter {
                    recipient_status: vec![agentelegraph::core::RecipientStatus::Stale],
                    ..MessageFilter::default()
                }),
                include_body: false,
                ..Query::default()
            },
        ),
        (
            "state.query.threads",
            Query::threads(MessageFilter::default()),
        ),
        (
            "state.query.summary_state",
            Query::summary(SummaryGroupBy::CountsByState),
        ),
        (
            "state.query.summary_unread_sender",
            Query::summary(SummaryGroupBy::UnreadBySender),
        ),
        (
            "state.query.summary_unread_recipient",
            Query::summary(SummaryGroupBy::UnreadByRecipient),
        ),
        (
            "state.query.summary_vendor",
            Query::summary(SummaryGroupBy::CountsByVendor),
        ),
    ] {
        compare_results(
            label,
            step,
            &reference.query(&query, &query_ctx),
            &candidate.query(&query, &query_ctx),
        )?;
    }

    for &mcp_id in MCP_SESSIONS {
        compare_results(
            "state.load_mcp_session",
            step,
            &reference.load_mcp_session(mcp_id),
            &candidate.load_mcp_session(mcp_id),
        )?;
    }

    compare_results(
        "state.list_outbox_entries",
        step,
        &reference.list_outbox_entries(None, 500),
        &candidate.list_outbox_entries(None, 500),
    )?;
    if let Some(&first_outbox) = tracker.seen_outbox_ids.first() {
        compare_results(
            "state.get_outbox_entry.oldest",
            step,
            &reference.get_outbox_entry(first_outbox),
            &candidate.get_outbox_entry(first_outbox),
        )?;
    }
    if let Some(&latest_outbox) = tracker.seen_outbox_ids.last() {
        compare_results(
            "state.get_outbox_entry.latest",
            step,
            &reference.get_outbox_entry(latest_outbox),
            &candidate.get_outbox_entry(latest_outbox),
        )?;
    }
    for &node_raw in NODE_IDS {
        let pull_req = PullRelayEnvelopesInput {
            target_node: parse_node_id(node_raw),
            after_id: None,
            limit: 100,
        };
        compare_results(
            "state.pull_relay_envelopes",
            step,
            &reference.pull_relay_envelopes(&pull_req),
            &candidate.pull_relay_envelopes(&pull_req),
        )?;
    }

    Ok(())
}

fn assert_claimed_outbox_invariants(
    step: usize,
    input: &ClaimOutboxEntriesInput,
    claimed: &[FederationOutboxEntry],
) -> Result<(), TestCaseError> {
    if claimed.len() > input.limit {
        return Err(TestCaseError::fail(format!(
            "step {step} (claim_due_outbox_entries): returned {} rows exceeding limit {}",
            claimed.len(),
            input.limit
        )));
    }
    let expected_lease = input.now.saturating_add_ms(input.claim_lease_ms);
    for entry in claimed {
        if !entry.state.is_pending() {
            return Err(TestCaseError::fail(format!(
                "step {step} (claim_due_outbox_entries): claimed non-pending outbox {} ({:?})",
                entry.id, entry.state
            )));
        }
        if let Some(ref hop) = input.next_hop_node
            && entry.next_hop_node != *hop
        {
            return Err(TestCaseError::fail(format!(
                "step {step} (claim_due_outbox_entries): claimed entry {} for hop {}, expected {hop}",
                entry.id, entry.next_hop_node
            )));
        }
        if entry.next_attempt_at != expected_lease || entry.updated_at != input.now {
            return Err(TestCaseError::fail(format!(
                "step {step} (claim_due_outbox_entries): claimed entry {} had next_attempt_at={:?}, updated_at={:?}",
                entry.id, entry.next_attempt_at, entry.updated_at
            )));
        }
    }
    Ok(())
}
