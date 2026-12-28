//! WAL-mode SQLite persistence backend for [`BrokerStore`].
//!
//! # Library boundary
//!
//! Schema migrations use a raw `schema_migrations` table rather than `rusqlite_migration`
//! to keep migration behavior minimal and preserve compatibility with existing user
//! databases.

mod federation;
mod mcp_sessions;
mod messages;
mod migrations;
mod query;
mod sessions;

#[cfg(test)]
mod query_tests;
#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use rusqlite::Connection;

use crate::config::SqliteSynchronous;
use crate::core::{
    AckMessageInput, AckRelayEnvelopesInput, AlertSweepKind, AlertSweepOutcome,
    ApplyDeliveryReceiptInput, ApplyDeliveryReceiptStatus, ApplyFederatedAckInput,
    ApplyFederatedAckStatus, ApplyRemoteRevokeRequestInput, ApplyRemoteRevokeStatus,
    ClaimOutboxEntriesInput, EnqueueFederatedSendInput, EnqueueRelayEnvelopeInput,
    FederationOutboxEntry, FederationOutboxState, IngestFederatedMessageInput,
    MarkOutboxDeliveredInput, MarkOutboxFailedInput, MarkOutboxRetryInput, MessageHistoryQuery,
    MessageId, MessageRecord, OutboxId, PeerSummary, PullRelayEnvelopesInput, Query, QueryResponse,
    ReconcileOriginRevokeInput, ReconcileOriginRevokeStatus, RedeliveryPolicy, RegisterInput,
    RelayRevokeInput, RelayRevokeStatus, ResolvedOutboundSummary, ReverseSyncContext,
    RevokeMessageInput, SendMessageInput, SessionId, SessionRecord, SessionSecret, TimestampMs,
};
use crate::storage::{
    AlertSweepContext, BrokerStore, CallerAwarenessRequest, OutboxDeliveryOutcome,
    RawCallerAwareness, StorageError, StorageQueryContext, StoredAck, StoredDrainReply,
    StoredDrainUnread, StoredFederatedSend, StoredMcpSession, StoredMessage, StoredOutboxEntry,
    StoredRegistration, StoredRevoke,
};

/// WAL-mode SQLite implementation of `BrokerStore`.
pub struct SqliteStore {
    pub(super) conn: Connection,
    pub(super) protected_sessions: BTreeSet<SessionId>,
}

const DEFAULT_IN_MEMORY_BUSY_TIMEOUT_MS: u64 = 5_000;

impl SqliteStore {
    /// Opens an ephemeral in-memory SQLite database with the default `PRAGMA synchronous = FULL`
    /// setting and applies all schema migrations.
    pub fn open_in_memory() -> Result<Self, StorageError> {
        Self::open_in_memory_with_synchronous(SqliteSynchronous::Full)
    }

    /// Opens an ephemeral in-memory SQLite database with the requested `PRAGMA synchronous` mode
    /// and applies all schema migrations.
    pub fn open_in_memory_with_synchronous(
        synchronous: SqliteSynchronous,
    ) -> Result<Self, StorageError> {
        Self::open(
            Path::new(":memory:"),
            DEFAULT_IN_MEMORY_BUSY_TIMEOUT_MS,
            synchronous,
        )
    }

    /// Opens or creates a SQLite database at `path` (or `:memory:`), enables WAL mode,
    /// configures `PRAGMA synchronous`, and applies idempotent migrations.
    pub fn open(
        path: &Path,
        busy_timeout_ms: u64,
        synchronous: SqliteSynchronous,
    ) -> Result<Self, StorageError> {
        let is_memory = path == Path::new(":memory:");
        let conn = if is_memory {
            Connection::open_in_memory()?
        } else {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                crate::util::fs::ensure_owner_only_dir(parent).map_err(|err| StorageError::Io {
                    path: parent.display().to_string(),
                    message: err.to_string(),
                })?;
            }
            let conn = Connection::open(path)?;
            restrict_single_file_permissions(path)?;
            conn
        };

        conn.busy_timeout(Duration::from_millis(busy_timeout_ms))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "synchronous", synchronous.as_pragma_value())?;

        let mut store = Self {
            conn,
            protected_sessions: BTreeSet::new(),
        };
        store.migrate()?;
        if !is_memory {
            restrict_db_file_permissions(path)?;
        }
        Ok(store)
    }

    /// Configures session IDs (such as permanent static identities) that `prune_expired`
    /// must never delete so their rows and `ON DELETE CASCADE` message history remain intact.
    #[must_use]
    pub fn with_protected_sessions(mut self, sessions: BTreeSet<SessionId>) -> Self {
        self.protected_sessions.extend(sessions);
        self
    }

    /// Returns the set of session IDs protected from `prune_expired`.
    #[must_use]
    pub const fn protected_sessions(&self) -> &BTreeSet<SessionId> {
        &self.protected_sessions
    }
}

impl BrokerStore for SqliteStore {
    fn health_check(&self) -> Result<(), StorageError> {
        let value: i64 = self.conn.query_row("SELECT 1", [], |row| row.get(0))?;
        if value == 1 {
            Ok(())
        } else {
            Err(StorageError::Sqlite(rusqlite::Error::InvalidQuery))
        }
    }

    fn list_sessions(
        &self,
        now: TimestampMs,
        ttl_seconds: u64,
    ) -> Result<Vec<PeerSummary>, StorageError> {
        self.list_sessions_sql(now, ttl_seconds)
    }

    fn get_session(&self, session_id: &SessionId) -> Result<Option<SessionRecord>, StorageError> {
        self.get_session_sql(session_id)
    }

    fn verify_session_secret(
        &self,
        session_id: &SessionId,
        secret: &SessionSecret,
    ) -> Result<bool, StorageError> {
        self.verify_session_secret_sql(session_id, secret)
    }

    fn list_messages(
        &self,
        query: &MessageHistoryQuery,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        self.list_messages_sql(query)
    }

    fn get_message(
        &self,
        caller_session: &SessionId,
        message_id: MessageId,
    ) -> Result<MessageRecord, StorageError> {
        self.get_message_sql(caller_session, message_id)
    }

    fn query(
        &self,
        query: &Query,
        ctx: &StorageQueryContext<'_>,
    ) -> Result<QueryResponse, StorageError> {
        self.query_sql(query, ctx)
    }

    fn caller_awareness(
        &self,
        request: &CallerAwarenessRequest<'_>,
    ) -> Result<RawCallerAwareness, StorageError> {
        self.caller_awareness_sql(request)
    }

    fn mark_outbound_unread_surfaced(
        &mut self,
        from_session: &SessionId,
        message_ids: &[MessageId],
        now: TimestampMs,
    ) -> Result<usize, StorageError> {
        self.mark_outbound_unread_surfaced_sql(from_session, message_ids, now)
    }

    fn claim_resolved_outbound_unreads(
        &mut self,
        from_session: &SessionId,
        now: TimestampMs,
    ) -> Result<Vec<ResolvedOutboundSummary>, StorageError> {
        self.claim_resolved_outbound_unreads_sql(from_session, now)
    }

    fn ack_message(&mut self, input: AckMessageInput) -> Result<MessageRecord, StorageError> {
        Ok(self.ack_message_with_reverse_sync_sql(input, None)?.message)
    }

    fn ack_message_with_reverse_sync(
        &mut self,
        input: AckMessageInput,
        reverse_sync: Option<&ReverseSyncContext>,
    ) -> Result<StoredAck, StorageError> {
        self.ack_message_with_reverse_sync_sql(input, reverse_sync)
    }

    fn register(&mut self, input: RegisterInput) -> Result<StoredRegistration, StorageError> {
        self.register_sql(input)
    }

    fn mark_session_exited(
        &mut self,
        session_id: &SessionId,
        exited_at: TimestampMs,
    ) -> Result<bool, StorageError> {
        self.mark_session_exited_sql(session_id, exited_at)
    }

    fn send_message(&mut self, input: SendMessageInput) -> Result<StoredMessage, StorageError> {
        self.send_message_sql(input)
    }

    fn send_messages_batch(
        &mut self,
        inputs: Vec<SendMessageInput>,
    ) -> Result<Vec<StoredMessage>, StorageError> {
        self.send_messages_batch_sql(inputs)
    }

    fn enqueue_federated_send(
        &mut self,
        input: EnqueueFederatedSendInput,
    ) -> Result<StoredFederatedSend, StorageError> {
        self.enqueue_federated_send_sql(input)
    }

    fn ingest_federated_message(
        &mut self,
        input: IngestFederatedMessageInput,
    ) -> Result<StoredMessage, StorageError> {
        self.ingest_federated_message_sql(input)
    }

    fn enqueue_relay_envelope(
        &mut self,
        input: EnqueueRelayEnvelopeInput,
    ) -> Result<StoredOutboxEntry, StorageError> {
        self.enqueue_relay_envelope_sql(input)
    }

    fn claim_due_outbox_entries(
        &mut self,
        input: &ClaimOutboxEntriesInput,
    ) -> Result<Vec<FederationOutboxEntry>, StorageError> {
        self.claim_due_outbox_entries_sql(input)
    }

    fn mark_outbox_delivered(
        &mut self,
        input: MarkOutboxDeliveredInput,
    ) -> Result<OutboxDeliveryOutcome, StorageError> {
        self.mark_outbox_delivered_sql(input)
    }

    fn mark_outbox_retry(
        &mut self,
        input: MarkOutboxRetryInput,
    ) -> Result<FederationOutboxEntry, StorageError> {
        self.mark_outbox_retry_sql(input)
    }

    fn mark_outbox_failed(
        &mut self,
        input: MarkOutboxFailedInput,
    ) -> Result<FederationOutboxEntry, StorageError> {
        self.mark_outbox_failed_sql(input)
    }

    fn pull_relay_envelopes(
        &self,
        input: &PullRelayEnvelopesInput,
    ) -> Result<Vec<FederationOutboxEntry>, StorageError> {
        self.pull_relay_envelopes_sql(input)
    }

    fn ack_relay_envelopes(
        &mut self,
        input: AckRelayEnvelopesInput,
    ) -> Result<usize, StorageError> {
        self.ack_relay_envelopes_sql(input)
    }

    fn get_outbox_entry(
        &self,
        outbox_id: OutboxId,
    ) -> Result<Option<FederationOutboxEntry>, StorageError> {
        self.get_outbox_entry_sql(outbox_id)
    }

    fn list_outbox_entries(
        &self,
        state: Option<FederationOutboxState>,
        limit: usize,
    ) -> Result<Vec<FederationOutboxEntry>, StorageError> {
        self.list_outbox_entries_sql(state, limit)
    }

    fn apply_federated_delivery_receipt(
        &mut self,
        input: ApplyDeliveryReceiptInput,
    ) -> Result<ApplyDeliveryReceiptStatus, StorageError> {
        self.apply_federated_delivery_receipt_sql(input)
    }

    fn apply_federated_ack(
        &mut self,
        input: ApplyFederatedAckInput,
    ) -> Result<ApplyFederatedAckStatus, StorageError> {
        self.apply_federated_ack_sql(input)
    }

    fn apply_remote_revoke_request(
        &mut self,
        input: ApplyRemoteRevokeRequestInput,
    ) -> Result<ApplyRemoteRevokeStatus, StorageError> {
        self.apply_remote_revoke_request_sql(input)
    }

    fn reconcile_origin_revoke(
        &mut self,
        input: ReconcileOriginRevokeInput,
    ) -> Result<ReconcileOriginRevokeStatus, StorageError> {
        self.reconcile_origin_revoke_sql(input)
    }

    fn cancel_relay_message_or_enqueue_revoke(
        &mut self,
        input: RelayRevokeInput,
    ) -> Result<RelayRevokeStatus, StorageError> {
        self.cancel_relay_message_or_enqueue_revoke_sql(input)
    }

    fn settle_aborted_send_with_queued_revoke(
        &mut self,
        message_outbox_id: OutboxId,
        now: TimestampMs,
    ) -> Result<Option<MessageRecord>, StorageError> {
        self.settle_aborted_send_with_queued_revoke_sql(message_outbox_id, now)
    }

    fn drain_unread(
        &mut self,
        session_id: &SessionId,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        Ok(self
            .drain_unread_with_reverse_sync_sql(session_id, now, redelivery, None)?
            .delivered)
    }

    fn drain_unread_with_reverse_sync(
        &mut self,
        session_id: &SessionId,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
        reverse_sync: Option<&ReverseSyncContext>,
    ) -> Result<StoredDrainUnread, StorageError> {
        self.drain_unread_with_reverse_sync_sql(session_id, now, redelivery, reverse_sync)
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
            .drain_matching_reply_with_reverse_sync_sql(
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
        self.drain_matching_reply_with_reverse_sync_sql(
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
        Ok(self
            .revoke_message_with_routing_sql(RevokeMessageInput {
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
        self.revoke_message_with_routing_sql(input)
    }

    fn claim_due_unread_alerts(
        &mut self,
        now: TimestampMs,
        limit: usize,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        self.claim_due_unread_alerts_sql(now, limit)
    }

    fn claim_due_ack_expiry_alerts(
        &mut self,
        now: TimestampMs,
        limit: usize,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        self.claim_due_ack_expiry_alerts_sql(now, limit)
    }

    fn claim_and_enqueue_due_alerts(
        &mut self,
        kind: AlertSweepKind,
        ctx: &AlertSweepContext<'_>,
    ) -> Result<AlertSweepOutcome, StorageError> {
        self.claim_and_enqueue_due_alerts_sql(kind, ctx)
    }

    fn prune_expired(&mut self, now: TimestampMs, ttl_seconds: u64) -> Result<usize, StorageError> {
        self.prune_expired_sql(now, ttl_seconds)
    }

    fn load_mcp_session(
        &self,
        mcp_session_id: &str,
    ) -> Result<Option<StoredMcpSession>, StorageError> {
        self.load_mcp_session_sql(mcp_session_id)
    }

    fn save_mcp_session(&mut self, session: &StoredMcpSession) -> Result<(), StorageError> {
        self.save_mcp_session_sql(session)
    }

    fn bind_mcp_session(
        &mut self,
        mcp_session_id: &str,
        bound_session_id: &SessionId,
        session_epoch: u64,
        updated_at_ms: TimestampMs,
    ) -> Result<(), StorageError> {
        self.bind_mcp_session_sql(
            mcp_session_id,
            bound_session_id,
            session_epoch,
            updated_at_ms,
        )
    }

    fn delete_mcp_session(&mut self, mcp_session_id: &str) -> Result<(), StorageError> {
        self.delete_mcp_session_sql(mcp_session_id)
    }

    fn count_mcp_sessions_for_binding(
        &self,
        session_id: &SessionId,
        session_epoch: u64,
    ) -> Result<usize, StorageError> {
        self.count_mcp_sessions_for_binding_sql(session_id, session_epoch)
    }

    fn prune_detached_mcp_sessions(
        &mut self,
        now: TimestampMs,
        ttl_seconds: u64,
        max_detached: usize,
    ) -> Result<usize, StorageError> {
        self.prune_detached_mcp_sessions_sql(now, ttl_seconds, max_detached)
    }
}

#[cfg(unix)]
fn restrict_single_file_permissions(path: &Path) -> Result<(), StorageError> {
    use std::os::unix::fs::PermissionsExt;
    // u=rw,go= (owner-only read/write)
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(|err| {
        StorageError::Io {
            path: path.display().to_string(),
            message: err.to_string(),
        }
    })
}

#[cfg(not(unix))]
fn restrict_single_file_permissions(_path: &Path) -> Result<(), StorageError> {
    Ok(())
}

#[cfg(unix)]
fn restrict_db_file_permissions(db_path: &Path) -> Result<(), StorageError> {
    use std::os::unix::fs::OpenOptionsExt;

    restrict_single_file_permissions(db_path)?;

    for suffix in ["-wal", "-shm"] {
        let mut sidecar = db_path.as_os_str().to_os_string();
        sidecar.push(suffix);
        let candidate = std::path::PathBuf::from(sidecar);
        // Initialize missing WAL/SHM sidecars with `O_CREAT | O_EXCL` (`create_new`) so an
        // already-existing `-shm` inode is never opened and closed (which would release SQLite's
        // POSIX `fcntl` WAL locks held by `self.conn`). Then `chmod` by path enforces 0o600.
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&candidate)
        {
            Ok(_file) => {}
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => {
                return Err(StorageError::Io {
                    path: candidate.display().to_string(),
                    message: err.to_string(),
                });
            }
        }
        restrict_single_file_permissions(&candidate)?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn restrict_db_file_permissions(_db_path: &Path) -> Result<(), StorageError> {
    Ok(())
}
