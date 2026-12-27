//! Storage effect boundary with an in-memory fake for tests and WAL-mode SQLite for runtime.

pub mod sqlite;

#[cfg(test)]
mod contract_tests;

use std::collections::{BTreeMap, BTreeSet};

use crate::core::{
    AckMessageInput, ActivityQuery, ActivitySnapshot, AlertSweepKind, AlertSweepOutcome,
    BrokerState, DomainError, MessageHistoryQuery, MessageId, MessageRecord, PeerSummary, Query,
    QueryResponse, RecipientStatus, RedeliveryPolicy, RegisterInput, SendMessageInput, SessionId,
    SessionRecord, SessionSecret, TimestampMs,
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

static EMPTY_ACTIVE_LISTENERS: BTreeSet<SessionId> = BTreeSet::new();

/// Read-only evaluation context passed to [`BrokerStore::query`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageQueryContext<'a> {
    /// Wall-clock evaluation timestamp in Unix milliseconds.
    pub now: TimestampMs,
    /// Default session liveness TTL in seconds (overridden by `SessionSelector::ttl_seconds` when present).
    pub default_ttl_seconds: u64,
    /// Optional authenticated or connection-bound caller session ID used for `exclude_self`.
    pub caller_session: Option<&'a SessionId>,
    /// Call-site default when `SessionSelector::exclude_self` is omitted
    /// (`false` on read queries, `true` on filtered sends).
    pub default_exclude_self: bool,
    /// Sessions currently holding an active in-process listener (`WakeupHub` waiter or push channel).
    pub active_listeners: &'a BTreeSet<SessionId>,
}

impl<'a> StorageQueryContext<'a> {
    /// Builds a read query context at `now` with `default_ttl_seconds` and no caller/listener overrides.
    #[must_use]
    pub const fn new(now: TimestampMs, default_ttl_seconds: u64) -> Self {
        Self {
            now,
            default_ttl_seconds,
            caller_session: None,
            default_exclude_self: false,
            active_listeners: &EMPTY_ACTIVE_LISTENERS,
        }
    }

    /// Sets the caller session used to evaluate `SessionSelector::exclude_self`.
    #[must_use]
    pub const fn with_caller(mut self, caller_session: Option<&'a SessionId>) -> Self {
        self.caller_session = caller_session;
        self
    }

    /// Sets the default `exclude_self` policy when `SessionSelector::exclude_self` is `None`.
    #[must_use]
    pub const fn with_default_exclude_self(mut self, default_exclude_self: bool) -> Self {
        self.default_exclude_self = default_exclude_self;
        self
    }

    /// Supplies the live set of sessions with an active in-process waiter or push channel subscriber.
    #[must_use]
    pub const fn with_active_listeners(
        mut self,
        active_listeners: &'a BTreeSet<SessionId>,
    ) -> Self {
        self.active_listeners = active_listeners;
        self
    }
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

/// Ordering for bounded pending outbound rows returned by [`BrokerStore::caller_awareness`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CallerAwarenessOrder {
    /// Oldest pending outbound messages first (`created_at_ms ASC, id ASC`).
    #[default]
    OldestFirst,
    /// Newest pending outbound messages first (`created_at_ms DESC, id DESC`).
    NewestFirst,
}

/// Read-only lookup parameters for [`BrokerStore::caller_awareness`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallerAwarenessRequest<'a> {
    pub session_id: &'a SessionId,
    pub now: TimestampMs,
    pub session_ttl_seconds: u64,
    pub min_age_seconds: u64,
    pub max_items: usize,
    pub order: CallerAwarenessOrder,
}

/// One bounded pending outbound message row returned by [`BrokerStore::caller_awareness`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawPendingOutbound {
    pub message_id: MessageId,
    pub to_session: SessionId,
    pub thread_id: Option<String>,
    pub created_at: TimestampMs,
    pub age_seconds: u64,
    /// Storage-level recipient liveness (`Idle` or `Stale`); callers with live in-process
    /// listener state upgrade this to [`RecipientStatus::Listening`] when active.
    pub recipient_status: RecipientStatus,
    pub unread_alert_at: Option<TimestampMs>,
    pub unread_alert_sent_at: Option<TimestampMs>,
}

/// Bounded pending outbound rows and pending counts returned by [`BrokerStore::caller_awareness`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawCallerAwareness {
    pub pending_outbound: Vec<RawPendingOutbound>,
    pub pending_outbound_total: usize,
    pub pending_inbound_count: usize,
}

impl RawCallerAwareness {
    /// Returns `true` when both `pending_outbound_total` and `pending_inbound_count` are zero.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.pending_outbound_total == 0 && self.pending_inbound_count == 0
    }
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

    fn activity_snapshot(
        &self,
        query: &ActivityQuery,
        now: TimestampMs,
        session_ttl_seconds: u64,
    ) -> Result<ActivitySnapshot, StorageError>;

    /// Executes a strictly read-only, non-destructive uniform [`Query`] against the store.
    fn query(
        &self,
        _query: &Query,
        _ctx: &StorageQueryContext<'_>,
    ) -> Result<QueryResponse, StorageError> {
        Err(StorageError::Unsupported(
            "uniform query is only supported by relational storage backends",
        ))
    }

    /// Returns a strictly read-only, bounded snapshot of the caller's still-pending outbound
    /// messages alongside total pending outbound and inbound counts.
    fn caller_awareness(
        &self,
        _request: &CallerAwarenessRequest<'_>,
    ) -> Result<RawCallerAwareness, StorageError> {
        Err(StorageError::Unsupported(
            "caller_awareness is only supported by relational storage backends",
        ))
    }

    fn ack_message(&mut self, input: AckMessageInput) -> Result<MessageRecord, StorageError>;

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

    fn drain_unread(
        &mut self,
        session_id: &SessionId,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
    ) -> Result<Vec<MessageRecord>, StorageError>;

    fn drain_matching_reply(
        &mut self,
        to_session: &SessionId,
        from_session: &SessionId,
        thread_id: Option<&str>,
        since: TimestampMs,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
    ) -> Result<Option<MessageRecord>, StorageError>;

    fn revoke_message(
        &mut self,
        from_session: &SessionId,
        message_id: MessageId,
        now: TimestampMs,
    ) -> Result<MessageRecord, StorageError>;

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

    fn activity_snapshot(
        &self,
        query: &ActivityQuery,
        now: TimestampMs,
        session_ttl_seconds: u64,
    ) -> Result<ActivitySnapshot, StorageError> {
        Ok(self
            .state
            .activity_snapshot(query, now, session_ttl_seconds))
    }

    fn query(
        &self,
        _query: &Query,
        _ctx: &StorageQueryContext<'_>,
    ) -> Result<QueryResponse, StorageError> {
        Err(StorageError::Unsupported(
            "InMemoryStore does not implement relational query; use SqliteStore",
        ))
    }

    fn caller_awareness(
        &self,
        _request: &CallerAwarenessRequest<'_>,
    ) -> Result<RawCallerAwareness, StorageError> {
        Err(StorageError::Unsupported(
            "InMemoryStore does not implement caller_awareness; use SqliteStore",
        ))
    }

    fn ack_message(&mut self, input: AckMessageInput) -> Result<MessageRecord, StorageError> {
        let outcome = self.state.ack_message(input)?;
        self.state = outcome.state;
        Ok(outcome.message)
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

    fn drain_unread(
        &mut self,
        session_id: &SessionId,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        let outcome = self.state.drain_unread(session_id, now, redelivery);
        self.state = outcome.state;
        Ok(outcome.delivered)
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
        let outcome = self.state.drain_matching_reply(
            to_session,
            from_session,
            thread_id,
            since,
            now,
            redelivery,
        );
        self.state = outcome.state;
        Ok(outcome.reply)
    }

    fn revoke_message(
        &mut self,
        from_session: &SessionId,
        message_id: MessageId,
        now: TimestampMs,
    ) -> Result<MessageRecord, StorageError> {
        let outcome = self.state.revoke_message(from_session, message_id, now)?;
        self.state = outcome.state;
        Ok(outcome.message)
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
