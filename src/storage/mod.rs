//! Storage effect boundary with an in-memory fake for tests and WAL-mode SQLite for runtime.

pub mod sqlite;

#[cfg(test)]
mod contract_tests;

use std::collections::BTreeMap;

use crate::core::{
    AckMessageInput, ActivityQuery, ActivitySnapshot, BrokerState, DomainError,
    MessageHistoryQuery, MessageId, MessageRecord, PeerSummary, RedeliveryPolicy, RegisterInput,
    SendMessageInput, SessionId, SessionRecord, SessionSecret, TimestampMs,
};

/// Persisted Streamable HTTP MCP transport session state used to transparently
/// restore `Mcp-Session-Id` connections across broker restarts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredMcpSession {
    pub mcp_session_id: String,
    pub initialize_params_json: String,
    pub bound_session_id: Option<SessionId>,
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

    fn ack_message(&mut self, input: AckMessageInput) -> Result<MessageRecord, StorageError>;

    fn register(&mut self, input: RegisterInput) -> Result<StoredRegistration, StorageError>;

    fn mark_session_exited(
        &mut self,
        session_id: &SessionId,
        exited_at: TimestampMs,
    ) -> Result<bool, StorageError>;

    fn send_message(&mut self, input: SendMessageInput) -> Result<StoredMessage, StorageError>;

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
        updated_at_ms: TimestampMs,
    ) -> Result<(), StorageError>;

    fn delete_mcp_session(&mut self, mcp_session_id: &str) -> Result<(), StorageError>;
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

    fn ack_message(&mut self, input: AckMessageInput) -> Result<MessageRecord, StorageError> {
        let outcome = self.state.ack_message(input)?;
        self.state = outcome.state;
        Ok(outcome.message)
    }

    fn register(&mut self, input: RegisterInput) -> Result<StoredRegistration, StorageError> {
        let outcome = self.state.register(input)?;
        self.state = outcome.state;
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
        let preserved_bound = session.bound_session_id.clone().or_else(|| {
            self.mcp_sessions
                .get(&session.mcp_session_id)
                .and_then(|existing| existing.bound_session_id.clone())
        });
        self.mcp_sessions.insert(
            session.mcp_session_id.clone(),
            StoredMcpSession {
                mcp_session_id: session.mcp_session_id.clone(),
                initialize_params_json: session.initialize_params_json.clone(),
                bound_session_id: preserved_bound,
                updated_at_ms: session.updated_at_ms,
            },
        );
        Ok(())
    }

    fn bind_mcp_session(
        &mut self,
        mcp_session_id: &str,
        bound_session_id: &SessionId,
        updated_at_ms: TimestampMs,
    ) -> Result<(), StorageError> {
        if let Some(existing) = self.mcp_sessions.get_mut(mcp_session_id) {
            existing.bound_session_id = Some(bound_session_id.clone());
            existing.updated_at_ms = updated_at_ms;
        }
        Ok(())
    }

    fn delete_mcp_session(&mut self, mcp_session_id: &str) -> Result<(), StorageError> {
        self.mcp_sessions.remove(mcp_session_id);
        Ok(())
    }
}
