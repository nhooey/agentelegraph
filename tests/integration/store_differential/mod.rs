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

    fn ack_message_with_reverse_sync(
        &mut self,
        input: AckMessageInput,
        reverse_sync: Option<&agentelegraph::core::ReverseSyncContext>,
    ) -> Result<agentelegraph::storage::StoredAck, StorageError> {
        self.0.ack_message_with_reverse_sync(input, reverse_sync)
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

    fn apply_federated_delivery_receipt(
        &mut self,
        input: agentelegraph::core::ApplyDeliveryReceiptInput,
    ) -> Result<agentelegraph::core::ApplyDeliveryReceiptStatus, StorageError> {
        self.0.apply_federated_delivery_receipt(input)
    }

    fn apply_federated_ack(
        &mut self,
        input: agentelegraph::core::ApplyFederatedAckInput,
    ) -> Result<agentelegraph::core::ApplyFederatedAckStatus, StorageError> {
        self.0.apply_federated_ack(input)
    }

    fn apply_remote_revoke_request(
        &mut self,
        input: agentelegraph::core::ApplyRemoteRevokeRequestInput,
    ) -> Result<agentelegraph::core::ApplyRemoteRevokeStatus, StorageError> {
        self.0.apply_remote_revoke_request(input)
    }

    fn reconcile_origin_revoke(
        &mut self,
        input: agentelegraph::core::ReconcileOriginRevokeInput,
    ) -> Result<agentelegraph::core::ReconcileOriginRevokeStatus, StorageError> {
        self.0.reconcile_origin_revoke(input)
    }

    fn cancel_relay_message_or_enqueue_revoke(
        &mut self,
        input: agentelegraph::core::RelayRevokeInput,
    ) -> Result<agentelegraph::core::RelayRevokeStatus, StorageError> {
        self.0.cancel_relay_message_or_enqueue_revoke(input)
    }

    fn settle_aborted_send_with_queued_revoke(
        &mut self,
        message_outbox_id: agentelegraph::core::OutboxId,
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
        reverse_sync: Option<&agentelegraph::core::ReverseSyncContext>,
    ) -> Result<agentelegraph::storage::StoredDrainUnread, StorageError> {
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
        reverse_sync: Option<&agentelegraph::core::ReverseSyncContext>,
    ) -> Result<agentelegraph::storage::StoredDrainReply, StorageError> {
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
        input: agentelegraph::core::RevokeMessageInput,
    ) -> Result<agentelegraph::storage::StoredRevoke, StorageError> {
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

#[test]
fn partition_aware_query_awareness_and_alerts_match_across_local_and_queued_messages_with_restart()
{
    use agentelegraph::core::{ClientVendor, DeliveryState, Harness, RegisterMode};
    use std::collections::BTreeMap;

    use self::ops::{MessageTarget, OutboxTarget, RecipientChoice, SecretChoice, StoreOp};

    let ops = vec![
        // Register local sessions `alpha` (idx 0) and `beta` (idx 1).
        StoreOp::Register {
            session_idx: 0,
            vendor: ClientVendor::Known(Harness::Codex),
            workspace: "/repo/a".to_owned(),
            description: None,
            conversation_id: None,
            metadata: BTreeMap::new(),
            supports_claude_channel: false,
            mode: RegisterMode::Listen,
            caller_already_bound: false,
            secret_choice: SecretChoice::None,
            has_active_listener: false,
            ttl_seconds: 60,
        },
        StoreOp::Register {
            session_idx: 1,
            vendor: ClientVendor::Known(Harness::ClaudeCode),
            workspace: "/repo/a".to_owned(),
            description: None,
            conversation_id: None,
            metadata: BTreeMap::new(),
            supports_claude_channel: false,
            mode: RegisterMode::OnDemand,
            caller_already_bound: false,
            secret_choice: SecretChoice::None,
            has_active_listener: false,
            ttl_seconds: 60,
        },
        // Local pending message with unread alert due in 5s.
        StoreOp::SendMessage {
            from_idx: 0,
            to: RecipientChoice::Pool(1),
            thread_id: Some("t1".to_owned()),
            idempotency_key: None,
            body: "local pending".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_after_seconds: Some(5),
        },
        // Outbound federated `queued_for_peer` message with require_ack=true and unread alert due in 5s.
        StoreOp::EnqueueFederatedSend {
            from_idx: 0,
            remote_to_idx: 0,
            origin_node_idx: 0,
            target_node_idx: 1,
            next_hop_node_idx: 1,
            envelope_counter: 1,
            thread_id: Some("t1".to_owned()),
            idempotency_key: None,
            body: "queued for remote".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: true,
            ack_timeout_seconds: Some(5),
            unread_alert_after_seconds: Some(5),
            payload_json: r#"{"kind":"message","body":"queued for remote"}"#.to_owned(),
        },
        // Second federated send that will be promoted to `pending` after destination ingest.
        StoreOp::EnqueueFederatedSend {
            from_idx: 0,
            remote_to_idx: 1,
            origin_node_idx: 0,
            target_node_idx: 1,
            next_hop_node_idx: 1,
            envelope_counter: 2,
            thread_id: Some("t2".to_owned()),
            idempotency_key: None,
            body: "promoted after ingest".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: true,
            ack_timeout_seconds: Some(5),
            unread_alert_after_seconds: Some(10),
            payload_json: r#"{"kind":"message","body":"promoted after ingest"}"#.to_owned(),
        },
        // Inbound federated message ingested from remote `rem-1@node-b` to local `alpha`.
        StoreOp::IngestFederatedMessage {
            origin_node_idx: 1,
            origin_message_id: Some(7),
            envelope_counter: 3,
            remote_from_idx: 0,
            to: RecipientChoice::Pool(0),
            thread_id: Some("t1".to_owned()),
            body: "inbound from remote".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
        },
        StoreOp::MarkOutboxDelivered {
            target: OutboxTarget::Latest,
            destination_confirmed: true,
            next_hop_node_idx: None,
        },
        // Advance past unread_alert_after_seconds (5s) and ack_timeout_seconds (5s).
        StoreOp::AdvanceClock { delta_ms: 6_000 },
        StoreOp::Restart,
        // Check caller_awareness, queries, and alert sweeps in lockstep.
        StoreOp::CallerAwareness {
            session_idx: 0,
            session_ttl_seconds: 60,
            min_age_seconds: 0,
            max_items: 5,
            order: agentelegraph::storage::CallerAwarenessOrder::OldestFirst,
        },
        StoreOp::CallerAwareness {
            session_idx: 0,
            session_ttl_seconds: 60,
            min_age_seconds: 0,
            max_items: 5,
            order: agentelegraph::storage::CallerAwarenessOrder::NewestFirst,
        },
        StoreOp::ClaimDueAckExpiryAlerts { limit: 10 },
        StoreOp::ClaimAndEnqueueDueAlerts {
            kind: AlertSweepKind::UnreadTimeout,
            limit: 10,
            session_ttl_seconds: 60,
            active_listener_mask: 0,
        },
        // Second sweep must be empty (at-most-once across restart).
        StoreOp::Restart,
        StoreOp::ClaimDueUnreadAlerts { limit: 10 },
        // Revoke the `queued_for_peer` message and claim one-time resolved outbound summary.
        StoreOp::RevokeMessage {
            caller_idx: 0,
            target: MessageTarget::ByIndex(1),
        },
        StoreOp::ClaimResolvedOutboundUnreads { from_idx: 0 },
        // Query messages explicitly for queued_for_peer vs revoked.
        StoreOp::Query {
            view: agentelegraph::core::QueryView::Messages,
            sessions: None,
            messages: Some(Box::new(agentelegraph::core::MessageFilter {
                state: vec![DeliveryState::QueuedForPeer, DeliveryState::Revoked],
                ..agentelegraph::core::MessageFilter::default()
            })),
            since_target: None,
            created_after_back_ms: None,
            created_before_back_ms: None,
            delivered_after_back_ms: None,
            delivered_before_back_ms: None,
            group_by: None,
            sort: None,
            limit: Some(50),
            include_body: false,
            caller_idx: Some(0),
            default_ttl_seconds: 60,
            default_exclude_self: false,
            active_listener_mask: 0,
        },
    ];

    let mut reference = InMemoryStore::new();
    let mut candidate = TempSqliteStore::new(SqliteSynchronous::Normal);
    run_differential_sequence(&mut reference, &mut candidate, &ops).unwrap();
}

#[test]
fn federated_revoke_tombstones_and_reverse_ack_sync_match_with_restarts() {
    use agentelegraph::core::{AckStatus, ClientVendor, Harness, RegisterMode};
    use std::collections::BTreeMap;

    use self::ops::{MessageTarget, OutboxTarget, RecipientChoice, SecretChoice, StoreOp};

    // NODE_IDS = ["node-a", "node-b", "relay-1"]
    // REMOTE_SESSIONS = ["rem-1@node-b", "rem-2@node-a", "rem-3@relay-1"]
    let ops = vec![
        StoreOp::Register {
            session_idx: 0,
            vendor: ClientVendor::Known(Harness::Codex),
            workspace: "/repo/a".to_owned(),
            description: None,
            conversation_id: None,
            metadata: BTreeMap::new(),
            supports_claude_channel: false,
            mode: RegisterMode::Listen,
            caller_already_bound: false,
            secret_choice: SecretChoice::None,
            has_active_listener: false,
            ttl_seconds: 60,
        },
        // 1. Pre-handoff queued_for_peer send -> guaranteed local revoke cancels outbox atomically.
        StoreOp::EnqueueFederatedSend {
            from_idx: 0,
            remote_to_idx: 0, // rem-1@node-b
            origin_node_idx: 0,
            target_node_idx: 1,
            next_hop_node_idx: 1,
            envelope_counter: 1,
            thread_id: Some("t1".to_owned()),
            idempotency_key: None,
            body: "cancel locally".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_after_seconds: None,
            payload_json: r#"{"kind":"message","body":"cancel locally"}"#.to_owned(),
        },
        StoreOp::RevokeMessageWithRouting {
            caller_idx: 0,
            target: MessageTarget::Latest,
            remote_next_hop_idx: Some(1),
            relayed_next_hop_idx: Some(2),
            paired_outbox_in_flight: false,
        },
        // 1b. Origin in-flight revoke (`paired_outbox_in_flight: true`) + aborted send settlement (F1).
        StoreOp::EnqueueFederatedSend {
            from_idx: 0,
            remote_to_idx: 0,
            origin_node_idx: 0,
            target_node_idx: 1,
            next_hop_node_idx: 1,
            envelope_counter: 8,
            thread_id: None,
            idempotency_key: None,
            body: "in flight then failed".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_after_seconds: None,
            payload_json: r#"{"kind":"message","body":"in flight then failed"}"#.to_owned(),
        },
        StoreOp::RevokeMessageWithRouting {
            caller_idx: 0,
            target: MessageTarget::Latest,
            remote_next_hop_idx: Some(1),
            relayed_next_hop_idx: Some(2),
            paired_outbox_in_flight: true,
        },
        StoreOp::SettleAbortedSendWithQueuedRevoke {
            target: OutboxTarget::ByIndex(1),
        },
        StoreOp::Restart,
        // 2. Post-handoff relayed send -> revoke enqueues remote revoke tombstone targeting relay,
        //    and dead-lettering + re-revoking re-arms the tombstone back to Pending (F6).
        StoreOp::EnqueueFederatedSend {
            from_idx: 0,
            remote_to_idx: 0, // rem-1@node-b
            origin_node_idx: 0,
            target_node_idx: 1,
            next_hop_node_idx: 1,
            envelope_counter: 2,
            thread_id: Some("t2".to_owned()),
            idempotency_key: None,
            body: "cancel after relay".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: true,
            ack_timeout_seconds: Some(10),
            unread_alert_after_seconds: None,
            payload_json: r#"{"kind":"message","body":"cancel after relay"}"#.to_owned(),
        },
        StoreOp::MarkOutboxDelivered {
            target: OutboxTarget::Latest,
            destination_confirmed: false,
            next_hop_node_idx: Some(2),
        },
        StoreOp::RevokeMessageWithRouting {
            caller_idx: 0,
            target: MessageTarget::Latest,
            remote_next_hop_idx: Some(1),
            relayed_next_hop_idx: Some(2),
            paired_outbox_in_flight: false,
        },
        StoreOp::MarkOutboxFailed {
            target: OutboxTarget::Latest,
            last_error: "temporary misconfig".to_owned(),
        },
        StoreOp::RevokeMessageWithRouting {
            caller_idx: 0,
            target: MessageTarget::Latest,
            remote_next_hop_idx: Some(1),
            relayed_next_hop_idx: Some(2),
            paired_outbox_in_flight: false,
        },
        StoreOp::Restart,
        // Reconcile revoke confirmation (spoofed node-c / relay-1 rejected; real node-b succeeds).
        StoreOp::ReconcileOriginRevoke {
            local_node_idx: 0,
            reporting_node_idx: Some(2), // relay-1 != node-b -> SpoofedFederationOrigin
            envelope_counter: 2,
            revoke_outbox: None,
        },
        StoreOp::ReconcileOriginRevoke {
            local_node_idx: 0,
            reporting_node_idx: Some(1), // node-b == target -> Revoked
            envelope_counter: 2,
            revoke_outbox: Some(OutboxTarget::Latest),
        },
        // 3. Outbound require_ack send + out-of-order reverse ack + late delivery_receipt + terminal replay.
        StoreOp::EnqueueFederatedSend {
            from_idx: 0,
            remote_to_idx: 0, // rem-1@node-b
            origin_node_idx: 0,
            target_node_idx: 1,
            next_hop_node_idx: 1,
            envelope_counter: 3,
            thread_id: Some("t3".to_owned()),
            idempotency_key: None,
            body: "reverse ack sync".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: true,
            ack_timeout_seconds: Some(10),
            unread_alert_after_seconds: None,
            payload_json: r#"{"kind":"message","body":"reverse ack sync"}"#.to_owned(),
        },
        // Spoofed receipt from relay-1 must fail closed.
        StoreOp::ApplyDeliveryReceipt {
            local_node_idx: 0,
            reporting_node_idx: 2,
            envelope_counter: 3,
            revoke_outbox: None,
            delivered_back_ms: 0,
        },
        // Out-of-order `Started` ack before `DeliveryReceipt` advances delivery + ack_deadline_at_ms.
        StoreOp::ApplyFederatedAck {
            local_node_idx: 0,
            reporting_node_idx: 1,
            envelope_counter: 3,
            ack_status: AckStatus::Started,
            ack_note: Some("working".to_owned()),
            updated_back_ms: 0,
            delivered_back_ms: Some(500),
        },
        StoreOp::Restart,
        // Late `Accepted` and late `DeliveryReceipt` are idempotent no-ops.
        StoreOp::ApplyFederatedAck {
            local_node_idx: 0,
            reporting_node_idx: 1,
            envelope_counter: 3,
            ack_status: AckStatus::Accepted,
            ack_note: Some("late accepted".to_owned()),
            updated_back_ms: 1_000,
            delivered_back_ms: Some(1_000),
        },
        StoreOp::ApplyDeliveryReceipt {
            local_node_idx: 0,
            reporting_node_idx: 1,
            envelope_counter: 3,
            revoke_outbox: None,
            delivered_back_ms: 500,
        },
        StoreOp::AdvanceClock { delta_ms: 2_000 },
        // Terminal `Finished` clears ack_deadline_at_ms; subsequent `Failed` does not regress.
        StoreOp::ApplyFederatedAck {
            local_node_idx: 0,
            reporting_node_idx: 1,
            envelope_counter: 3,
            ack_status: AckStatus::Finished,
            ack_note: Some("all good".to_owned()),
            updated_back_ms: 0,
            delivered_back_ms: Some(2_500),
        },
        StoreOp::ApplyFederatedAck {
            local_node_idx: 0,
            reporting_node_idx: 1,
            envelope_counter: 3,
            ack_status: AckStatus::Failed,
            ack_note: Some("should not regress".to_owned()),
            updated_back_ms: 0,
            delivered_back_ms: Some(2_500),
        },
        // 4. Destination ingest + drain_unread with reverse_sync + ack with reverse_sync + replayed revoke race (F5 dedup).
        StoreOp::IngestFederatedMessage {
            origin_node_idx: 1,
            origin_message_id: Some(99),
            envelope_counter: 4,
            remote_from_idx: 0,
            to: RecipientChoice::Pool(0),
            thread_id: Some("t4".to_owned()),
            body: "inbound to drain".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: true,
            ack_timeout_seconds: Some(15),
        },
        StoreOp::DrainUnread {
            session_idx: 0,
            backdate_ms: 0,
            redelivery: RedeliveryPolicy::DISABLED,
            verify_immediate_redrain_empty: true,
            reverse_sync_node_idx: Some(0),
        },
        StoreOp::AckMessage {
            caller_idx: 0,
            target: MessageTarget::Latest,
            status: AckStatus::Finished,
            note: Some("handled".to_owned()),
            reverse_sync_node_idx: Some(0),
        },
        StoreOp::ApplyRemoteRevokeRequest {
            origin_node_idx: 1,
            envelope_counter: 4,
            local_node_idx: Some(0),
            next_hop_idx: 1,
            enqueue_reverse_confirm: true,
        },
        StoreOp::ApplyRemoteRevokeRequest {
            origin_node_idx: 1,
            envelope_counter: 4,
            local_node_idx: Some(0),
            next_hop_idx: 1,
            enqueue_reverse_confirm: true,
        },
        // 4b. Destination direct revoke (`enqueue_reverse_confirm = false`) followed by relayed replay (`true`) -> F2 + F5.
        StoreOp::IngestFederatedMessage {
            origin_node_idx: 1,
            origin_message_id: Some(100),
            envelope_counter: 6,
            remote_from_idx: 0,
            to: RecipientChoice::Pool(0),
            thread_id: None,
            body: "direct revoke then relay replay".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
        },
        StoreOp::ApplyRemoteRevokeRequest {
            origin_node_idx: 1,
            envelope_counter: 6,
            local_node_idx: Some(0),
            next_hop_idx: 1,
            enqueue_reverse_confirm: false,
        },
        StoreOp::ApplyRemoteRevokeRequest {
            origin_node_idx: 1,
            envelope_counter: 6,
            local_node_idx: Some(0),
            next_hop_idx: 2,
            enqueue_reverse_confirm: true,
        },
        StoreOp::ApplyRemoteRevokeRequest {
            origin_node_idx: 1,
            envelope_counter: 6,
            local_node_idx: Some(0),
            next_hop_idx: 2,
            enqueue_reverse_confirm: true,
        },
        // 5. Relay revoke: (a) non-pulled buffered message cancels cleanly, (b) pulled/in-flight buffered
        //    message cancels buffered row AND enqueues forward Revoke (F1), replay returns EnqueuedForward!
        StoreOp::EnqueueRelayEnvelope {
            envelope_kind: agentelegraph::core::FederationEnvelopeKind::Message,
            origin_node_idx: 0,
            target_node_idx: 1,
            next_hop_node_idx: 1,
            origin_message_id: Some(77),
            envelope_counter: 5,
            payload_json: r#"{"kind":"message","body":"buffered on relay"}"#.to_owned(),
        },
        StoreOp::CancelRelayMessageOrEnqueueRevoke {
            origin_node_idx: 0,
            target_node_idx: 1,
            original_envelope_counter: 5,
            revoke_envelope_counter: 5,
            origin_message_id: Some(77),
            payload_json: r#"{"kind":"revoke"}"#.to_owned(),
            buffered_message_in_flight_or_pulled: false,
        },
        StoreOp::Restart,
        StoreOp::CancelRelayMessageOrEnqueueRevoke {
            origin_node_idx: 0,
            target_node_idx: 1,
            original_envelope_counter: 5,
            revoke_envelope_counter: 5,
            origin_message_id: Some(77),
            payload_json: r#"{"kind":"revoke"}"#.to_owned(),
            buffered_message_in_flight_or_pulled: false,
        },
        StoreOp::EnqueueRelayEnvelope {
            envelope_kind: agentelegraph::core::FederationEnvelopeKind::Message,
            origin_node_idx: 0,
            target_node_idx: 1,
            next_hop_node_idx: 1,
            origin_message_id: Some(78),
            envelope_counter: 7,
            payload_json: r#"{"kind":"message","body":"pulled unacked on relay"}"#.to_owned(),
        },
        StoreOp::CancelRelayMessageOrEnqueueRevoke {
            origin_node_idx: 0,
            target_node_idx: 1,
            original_envelope_counter: 7,
            revoke_envelope_counter: 7,
            origin_message_id: Some(78),
            payload_json: r#"{"kind":"revoke"}"#.to_owned(),
            buffered_message_in_flight_or_pulled: true,
        },
        StoreOp::CancelRelayMessageOrEnqueueRevoke {
            origin_node_idx: 0,
            target_node_idx: 1,
            original_envelope_counter: 7,
            revoke_envelope_counter: 7,
            origin_message_id: Some(78),
            payload_json: r#"{"kind":"revoke"}"#.to_owned(),
            buffered_message_in_flight_or_pulled: false,
        },
        StoreOp::Restart,
    ];

    let mut reference = InMemoryStore::new();
    let mut candidate = TempSqliteStore::new(SqliteSynchronous::Normal);
    run_differential_sequence(&mut reference, &mut candidate, &ops).unwrap();
}
