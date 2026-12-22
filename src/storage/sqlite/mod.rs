//! WAL-mode SQLite persistence backend for [`BrokerStore`].
//!
//! # Library boundary
//!
//! Schema migrations use a raw `schema_migrations` table rather than `rusqlite_migration`
//! to keep migration behavior minimal and preserve compatibility with existing user
//! databases.

mod mcp_sessions;
mod messages;
mod migrations;
mod query;
mod sessions;

#[cfg(test)]
mod query_tests;
#[cfg(test)]
mod tests;

use std::path::Path;
use std::time::Duration;

use rusqlite::Connection;

use crate::config::SqliteSynchronous;
use crate::core::{
    AckMessageInput, ActivityQuery, ActivitySnapshot, MessageHistoryQuery, MessageId,
    MessageRecord, PeerSummary, Query, QueryResponse, RedeliveryPolicy, RegisterInput,
    SendMessageInput, SessionId, SessionRecord, SessionSecret, TimestampMs,
};
use crate::storage::{
    BrokerStore, CallerAwarenessRequest, RawCallerAwareness, StorageError, StorageQueryContext,
    StoredMcpSession, StoredMessage, StoredRegistration,
};

/// WAL-mode SQLite implementation of `BrokerStore`.
pub struct SqliteStore {
    pub(super) conn: Connection,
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
                let existed = parent.exists();
                std::fs::create_dir_all(parent).map_err(|err| StorageError::Io {
                    path: parent.display().to_string(),
                    message: err.to_string(),
                })?;
                if !existed {
                    restrict_dir_permissions(parent)?;
                }
            }
            Connection::open(path)?
        };

        conn.busy_timeout(Duration::from_millis(busy_timeout_ms))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "synchronous", synchronous.as_pragma_value())?;

        let mut store = Self { conn };
        store.migrate()?;
        if !is_memory {
            restrict_db_file_permissions(path)?;
        }
        Ok(store)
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

    fn activity_snapshot(
        &self,
        query: &ActivityQuery,
        now: TimestampMs,
        session_ttl_seconds: u64,
    ) -> Result<ActivitySnapshot, StorageError> {
        self.activity_snapshot_sql(query, now, session_ttl_seconds)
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

    fn ack_message(&mut self, input: AckMessageInput) -> Result<MessageRecord, StorageError> {
        self.ack_message_sql(input)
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

    fn drain_unread(
        &mut self,
        session_id: &SessionId,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        self.drain_unread_sql(session_id, now, redelivery)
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
        self.drain_matching_reply_sql(to_session, from_session, thread_id, since, now, redelivery)
    }

    fn revoke_message(
        &mut self,
        from_session: &SessionId,
        message_id: MessageId,
        now: TimestampMs,
    ) -> Result<MessageRecord, StorageError> {
        self.revoke_message_sql(from_session, message_id, now)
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
        updated_at_ms: TimestampMs,
    ) -> Result<(), StorageError> {
        self.bind_mcp_session_sql(mcp_session_id, bound_session_id, updated_at_ms)
    }

    fn delete_mcp_session(&mut self, mcp_session_id: &str) -> Result<(), StorageError> {
        self.delete_mcp_session_sql(mcp_session_id)
    }
}

#[cfg(unix)]
fn restrict_dir_permissions(dir: &Path) -> Result<(), StorageError> {
    use std::os::unix::fs::PermissionsExt;
    // u=rwx,go= (owner-only directory access)
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(|err| {
        StorageError::Io {
            path: dir.display().to_string(),
            message: err.to_string(),
        }
    })
}

#[cfg(not(unix))]
fn restrict_dir_permissions(_dir: &Path) -> Result<(), StorageError> {
    Ok(())
}

#[cfg(unix)]
fn restrict_db_file_permissions(db_path: &Path) -> Result<(), StorageError> {
    use std::os::unix::fs::PermissionsExt;
    // u=rw,go= (owner-only read/write on SQLite database and WAL/SHM sidecars)
    let mode = std::fs::Permissions::from_mode(0o600);
    let mut paths = vec![db_path.to_path_buf()];
    let mut wal = db_path.as_os_str().to_os_string();
    wal.push("-wal");
    paths.push(wal.into());
    let mut shm = db_path.as_os_str().to_os_string();
    shm.push("-shm");
    paths.push(shm.into());

    for candidate in paths {
        if candidate.exists() {
            std::fs::set_permissions(&candidate, mode.clone()).map_err(|err| StorageError::Io {
                path: candidate.display().to_string(),
                message: err.to_string(),
            })?;
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn restrict_db_file_permissions(_db_path: &Path) -> Result<(), StorageError> {
    Ok(())
}
