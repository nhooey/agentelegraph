//! Storage effect boundary with an in-memory fake for tests and WAL-mode SQLite for runtime.

pub mod sqlite;

use crate::core::{
    BrokerState, DomainError, MessageId, MessageRecord, PeerSummary, RegisterInput,
    SendMessageInput, SessionId, SessionRecord, SessionSecret, TimestampMs,
};

/// Result of registering or refreshing a session in the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredRegistration {
    pub session: SessionRecord,
    pub session_secret: SessionSecret,
    pub created: bool,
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

    fn register(&mut self, input: RegisterInput) -> Result<StoredRegistration, StorageError>;

    fn send_message(&mut self, input: SendMessageInput) -> Result<MessageRecord, StorageError>;

    fn drain_unread(
        &mut self,
        session_id: &SessionId,
        now: TimestampMs,
    ) -> Result<Vec<MessageRecord>, StorageError>;

    fn revoke_message(
        &mut self,
        from_session: &SessionId,
        message_id: MessageId,
        now: TimestampMs,
    ) -> Result<MessageRecord, StorageError>;

    fn prune_expired(&mut self, now: TimestampMs, ttl_seconds: u64) -> Result<usize, StorageError>;
}

/// In-memory fake backed directly by the pure `BrokerState` for fast unit tests.
#[derive(Debug, Default)]
pub struct InMemoryStore {
    state: BrokerState,
}

impl InMemoryStore {
    pub fn new() -> Self {
        Self {
            state: BrokerState::new(),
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

    fn register(&mut self, input: RegisterInput) -> Result<StoredRegistration, StorageError> {
        let outcome = self.state.register(input)?;
        self.state = outcome.state;
        Ok(StoredRegistration {
            session: outcome.session,
            session_secret: outcome.session_secret,
            created: outcome.created,
        })
    }

    fn send_message(&mut self, input: SendMessageInput) -> Result<MessageRecord, StorageError> {
        let outcome = self.state.send_message(input)?;
        self.state = outcome.state;
        Ok(outcome.message)
    }

    fn drain_unread(
        &mut self,
        session_id: &SessionId,
        now: TimestampMs,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        let outcome = self.state.drain_unread(session_id, now);
        self.state = outcome.state;
        Ok(outcome.delivered)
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
}
