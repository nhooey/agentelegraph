//! Stateful randomized `proptest` differential harness asserting lockstep behavioral
//! parity between [`InMemoryStore`] and [`SqliteStore`] (including on-disk restarts).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod ops;
mod oracle;

use agentelegraph::config::SqliteSynchronous;
use agentelegraph::core::{
    AckMessageInput, AlertSweepKind, AlertSweepOutcome, MessageHistoryQuery, MessageId,
    MessageRecord, PeerSummary, Query, QueryResponse, RedeliveryPolicy, RegisterInput,
    SendMessageInput, SessionId, SessionRecord, SessionSecret, TimestampMs,
};
use agentelegraph::storage::{
    AlertSweepContext, BrokerStore, CallerAwarenessRequest, InMemoryStore, RawCallerAwareness,
    StorageError, StorageQueryContext, StoredMcpSession, StoredMessage, StoredRegistration,
};
use proptest::prelude::*;
use proptest::test_runner::{Config as ProptestRunnerConfig, TestError, TestRunner};

use self::ops::arb_store_ops;
use self::oracle::{
    InMemorySqliteStore, RestartableStore, TempSqliteStore, run_differential_sequence,
};

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 128,
        ..ProptestConfig::default()
    })]

    #[test]
    fn sqlite_in_memory_matches_in_memory_store_across_random_ops(
        ops in arb_store_ops(1..=60, false),
    ) {
        let mut reference = InMemoryStore::new();
        let mut candidate = InMemorySqliteStore::new();
        run_differential_sequence(&mut reference, &mut candidate, &ops)?;
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 48,
        ..ProptestConfig::default()
    })]

    #[test]
    fn sqlite_file_with_restarts_matches_in_memory_store_across_random_ops(
        ops in arb_store_ops(1..=45, true),
    ) {
        let mut reference = InMemoryStore::new();
        let mut candidate = TempSqliteStore::new(SqliteSynchronous::Normal);
        run_differential_sequence(&mut reference, &mut candidate, &ops)?;
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 8,
        ..ProptestConfig::default()
    })]

    #[test]
    fn sqlite_file_full_sync_with_restarts_matches_in_memory_store(
        ops in arb_store_ops(1..=25, true),
    ) {
        let mut reference = InMemoryStore::new();
        let mut candidate = TempSqliteStore::new(SqliteSynchronous::Full);
        run_differential_sequence(&mut reference, &mut candidate, &ops)?;
    }
}

/// Deliberately buggy store wrapper that omits `mark_session_exited` mutations so we can
/// verify the differential oracle catches divergences and shrinks them deterministically.
struct FaultyExitStore(InMemoryStore);

impl BrokerStore for FaultyExitStore {
    fn health_check(&self) -> Result<(), StorageError> {
        self.0.health_check()
    }

    fn list_sessions(
        &self,
        now: TimestampMs,
        ttl_seconds: u64,
    ) -> Result<Vec<PeerSummary>, StorageError> {
        self.0.list_sessions(now, ttl_seconds)
    }

    fn get_session(&self, session_id: &SessionId) -> Result<Option<SessionRecord>, StorageError> {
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

    fn register(&mut self, input: RegisterInput) -> Result<StoredRegistration, StorageError> {
        self.0.register(input)
    }

    fn mark_session_exited(
        &mut self,
        _session_id: &SessionId,
        _exited_at: TimestampMs,
    ) -> Result<bool, StorageError> {
        // Synthetic bug: ignores clean-exit updates and always reports false.
        Ok(false)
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

    fn drain_unread(
        &mut self,
        session_id: &SessionId,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        self.0.drain_unread(session_id, now, redelivery)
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

    fn revoke_message(
        &mut self,
        from_session: &SessionId,
        message_id: MessageId,
        now: TimestampMs,
    ) -> Result<MessageRecord, StorageError> {
        self.0.revoke_message(from_session, message_id, now)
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

impl RestartableStore for FaultyExitStore {
    fn restart(&mut self) -> Result<(), StorageError> {
        Ok(())
    }
}

#[test]
fn synthetic_fault_injection_detects_divergence_and_shrinks_deterministically() {
    let run_once = || {
        let mut runner = TestRunner::new_with_rng(
            ProptestRunnerConfig {
                cases: 256,
                failure_persistence: None,
                ..ProptestRunnerConfig::default()
            },
            proptest::test_runner::TestRng::deterministic_rng(
                proptest::test_runner::RngAlgorithm::ChaCha,
            ),
        );
        let result = runner.run(&arb_store_ops(1..=25, false), |ops| {
            let mut reference = InMemoryStore::new();
            let mut candidate = FaultyExitStore(InMemoryStore::new());
            run_differential_sequence(&mut reference, &mut candidate, &ops)
        });
        match result {
            Err(TestError::Fail(_, minimal_ops)) => minimal_ops,
            Ok(()) => panic!("expected synthetic fault to be detected by differential oracle"),
            Err(TestError::Abort(reason)) => panic!("unexpected proptest abort: {reason}"),
        }
    };

    let first = run_once();
    let second = run_once();
    assert_eq!(first, second, "shrinking must be deterministic");
    assert!(
        first.len() <= 2,
        "expected minimal failing sequence (register + mark_session_exited), got {} ops: {first:?}",
        first.len()
    );
}
