use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::core::{
    ClientVendor, DeliveryState, DomainError, MessageId, MessageRecord, PeerSummary, RegisterInput,
    SendMessageInput, SessionId, SessionRecord, TimestampMs,
};
use crate::storage::{BrokerStore, StorageError, StoredRegistration};

const INITIAL_MIGRATION: &str = include_str!("../../migrations/0001_initial.sql");

/// WAL-mode SQLite implementation of `BrokerStore`.
pub struct SqliteStore {
    conn: Connection,
}

impl SqliteStore {
    /// Opens or creates a SQLite database at `path` (or `:memory:`), enables WAL mode,
    /// and applies idempotent migrations.
    pub fn open(path: &Path, busy_timeout_ms: u64) -> Result<Self, StorageError> {
        let conn = if path == Path::new(":memory:") {
            Connection::open_in_memory()?
        } else {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent).map_err(|err| StorageError::Io {
                    path: parent.display().to_string(),
                    message: err.to_string(),
                })?;
            }
            Connection::open(path)?
        };

        conn.busy_timeout(Duration::from_millis(busy_timeout_ms))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;

        let mut store = Self { conn };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&mut self) -> Result<(), StorageError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(INITIAL_MIGRATION)?;
        tx.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
            params![1_i64, current_unix_ms()],
        )?;
        tx.commit()?;
        Ok(())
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
        let cutoff = now.saturating_sub_secs(ttl_seconds).as_i64();
        let mut stmt = self.conn.prepare(
            "SELECT
                s.session_id,
                s.vendor,
                s.workspace,
                s.description,
                s.supports_claude_channel,
                s.registered_at_ms,
                s.last_seen_at_ms,
                (
                    SELECT COUNT(*)
                    FROM messages m
                    WHERE m.to_session = s.session_id
                      AND m.delivery_state = 'pending'
                ) AS unread_count
             FROM sessions s
             WHERE s.last_seen_at_ms >= ?1
             ORDER BY s.session_id ASC",
        )?;

        let rows = stmt.query_map(params![cutoff], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
            ))
        })?;

        rows.map(|row_res| {
            let (
                session_id,
                vendor,
                workspace,
                description,
                supports_channel,
                registered_at,
                last_seen_at,
                unread_count,
            ) = row_res?;
            Ok(PeerSummary {
                session_id: SessionId::parse(&session_id)?,
                vendor: ClientVendor::parse(&vendor)?,
                workspace,
                description,
                supports_claude_channel: supports_channel != 0,
                registered_at: TimestampMs::new(registered_at)?,
                last_seen_at: TimestampMs::new(last_seen_at)?,
                unread_count: usize::try_from(unread_count).unwrap_or(0),
            })
        })
        .collect()
    }

    fn session_exists(&self, session_id: &SessionId) -> Result<bool, StorageError> {
        let found: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM sessions WHERE session_id = ?1",
                params![session_id.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    fn register(&mut self, input: RegisterInput) -> Result<StoredRegistration, StorageError> {
        let workspace = input.workspace.trim();
        if workspace.is_empty() {
            return Err(StorageError::Domain(DomainError::EmptyWorkspace));
        }
        let description = input
            .description
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(ToOwned::to_owned);

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let existing_registered: Option<i64> = tx
            .query_row(
                "SELECT registered_at_ms FROM sessions WHERE session_id = ?1",
                params![input.session_id.as_str()],
                |row| row.get(0),
            )
            .optional()?;

        let created = existing_registered.is_none();
        let registered_at = match existing_registered {
            Some(ms) => TimestampMs::new(ms)?,
            None => input.now,
        };

        tx.execute(
            "INSERT INTO sessions (
                session_id,
                vendor,
                workspace,
                description,
                supports_claude_channel,
                registered_at_ms,
                last_seen_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(session_id) DO UPDATE SET
                vendor = excluded.vendor,
                workspace = excluded.workspace,
                description = excluded.description,
                supports_claude_channel = excluded.supports_claude_channel,
                last_seen_at_ms = excluded.last_seen_at_ms",
            params![
                input.session_id.as_str(),
                input.vendor.as_label(),
                workspace,
                description.as_deref(),
                i64::from(input.supports_claude_channel),
                registered_at.as_i64(),
                input.now.as_i64(),
            ],
        )?;

        tx.commit()?;

        Ok(StoredRegistration {
            session: SessionRecord {
                session_id: input.session_id,
                vendor: input.vendor,
                workspace: workspace.to_owned(),
                description,
                supports_claude_channel: input.supports_claude_channel,
                registered_at,
                last_seen_at: input.now,
            },
            created,
        })
    }

    fn send_message(&mut self, input: SendMessageInput) -> Result<MessageRecord, StorageError> {
        if input.body.trim().is_empty() {
            return Err(StorageError::Domain(DomainError::EmptyMessageBody));
        }

        let thread_id = input
            .thread_id
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(ToOwned::to_owned);
        let metadata_json = serde_json::to_string(&input.metadata)?;

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let target_exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM sessions WHERE session_id = ?1",
                params![input.to_session.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        if target_exists.is_none() {
            return Err(StorageError::Domain(DomainError::UnknownTargetSession {
                target: input.to_session,
            }));
        }

        tx.execute(
            "INSERT INTO messages (
                from_session,
                to_session,
                thread_id,
                body,
                metadata_json,
                delivery_state,
                created_at_ms,
                delivered_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6, NULL)",
            params![
                input.from_session.as_str(),
                input.to_session.as_str(),
                thread_id.as_deref(),
                &input.body,
                &metadata_json,
                input.now.as_i64(),
            ],
        )?;

        let row_id = tx.last_insert_rowid();
        tx.commit()?;

        Ok(MessageRecord {
            id: MessageId::new(row_id)?,
            from_session: input.from_session,
            to_session: input.to_session,
            thread_id,
            body: input.body,
            metadata: input.metadata,
            state: DeliveryState::Pending,
            created_at: input.now,
            delivered_at: None,
        })
    }

    fn drain_unread(
        &mut self,
        session_id: &SessionId,
        now: TimestampMs,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        struct RawPendingRow {
            id: i64,
            from_session: String,
            to_session: String,
            thread_id: Option<String>,
            body: String,
            metadata_json: String,
            created_at: i64,
        }

        let pending_rows: Vec<RawPendingRow> = {
            let mut stmt = tx.prepare(
                "SELECT id, from_session, to_session, thread_id, body, metadata_json, created_at_ms
                 FROM messages
                 WHERE to_session = ?1 AND delivery_state = 'pending'
                 ORDER BY id ASC",
            )?;
            let mapped = stmt.query_map(params![session_id.as_str()], |row| {
                Ok(RawPendingRow {
                    id: row.get(0)?,
                    from_session: row.get(1)?,
                    to_session: row.get(2)?,
                    thread_id: row.get(3)?,
                    body: row.get(4)?,
                    metadata_json: row.get(5)?,
                    created_at: row.get(6)?,
                })
            })?;
            mapped.collect::<Result<Vec<_>, _>>()?
        };

        if !pending_rows.is_empty() {
            tx.execute(
                "UPDATE messages
                 SET delivery_state = 'delivered', delivered_at_ms = ?1
                 WHERE to_session = ?2 AND delivery_state = 'pending'",
                params![now.as_i64(), session_id.as_str()],
            )?;
        }

        tx.execute(
            "UPDATE sessions
             SET last_seen_at_ms = MAX(last_seen_at_ms, ?1)
             WHERE session_id = ?2",
            params![now.as_i64(), session_id.as_str()],
        )?;

        tx.commit()?;

        pending_rows
            .into_iter()
            .map(|row| {
                let metadata: BTreeMap<String, String> = serde_json::from_str(&row.metadata_json)?;
                Ok(MessageRecord {
                    id: MessageId::new(row.id)?,
                    from_session: SessionId::parse(&row.from_session)?,
                    to_session: SessionId::parse(&row.to_session)?,
                    thread_id: row.thread_id,
                    body: row.body,
                    metadata,
                    state: DeliveryState::Delivered,
                    created_at: TimestampMs::new(row.created_at)?,
                    delivered_at: Some(now),
                })
            })
            .collect()
    }

    fn prune_expired(&mut self, now: TimestampMs, ttl_seconds: u64) -> Result<usize, StorageError> {
        let cutoff = now.saturating_sub_secs(ttl_seconds).as_i64();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let removed = tx.execute(
            "DELETE FROM sessions WHERE last_seen_at_ms < ?1",
            params![cutoff],
        )?;
        tx.commit()?;
        Ok(removed)
    }
}

fn current_unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    fn sid(s: &str) -> SessionId {
        SessionId::parse(s).unwrap()
    }

    fn ts(ms: i64) -> TimestampMs {
        TimestampMs::new(ms).unwrap()
    }

    #[test]
    fn sqlite_persists_sessions_and_messages_across_reopen() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("broker.sqlite3");

        {
            let mut store = SqliteStore::open(&db_path, 5000).unwrap();
            store.health_check().unwrap();
            store
                .register(RegisterInput {
                    session_id: sid("agy-1"),
                    vendor: ClientVendor::Antigravity,
                    workspace: "/repo/app".to_owned(),
                    description: Some("main session".to_owned()),
                    supports_claude_channel: false,
                    now: ts(1_000),
                })
                .unwrap();
            store
                .register(RegisterInput {
                    session_id: sid("claude-1"),
                    vendor: ClientVendor::ClaudeCode,
                    workspace: "/repo/app".to_owned(),
                    description: None,
                    supports_claude_channel: true,
                    now: ts(1_000),
                })
                .unwrap();
            store
                .send_message(SendMessageInput {
                    from_session: sid("claude-1"),
                    to_session: sid("agy-1"),
                    thread_id: Some("thread-42".to_owned()),
                    body: "hello across restart".to_owned(),
                    metadata: BTreeMap::from([("priority".to_owned(), "high".to_owned())]),
                    now: ts(1_500),
                })
                .unwrap();
        }

        let mut reopened = SqliteStore::open(&db_path, 5000).unwrap();
        let peers = reopened.list_sessions(ts(2_000), 3600).unwrap();
        assert_eq!(peers.len(), 2);
        let agy = peers.iter().find(|p| p.session_id == sid("agy-1")).unwrap();
        assert_eq!(agy.unread_count, 1);

        let delivered = reopened.drain_unread(&sid("agy-1"), ts(2_500)).unwrap();
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].body, "hello across restart");
        assert_eq!(delivered[0].thread_id.as_deref(), Some("thread-42"));
        assert_eq!(
            delivered[0].metadata.get("priority").map(String::as_str),
            Some("high")
        );

        let second_drain = reopened.drain_unread(&sid("agy-1"), ts(2_600)).unwrap();
        assert!(second_drain.is_empty());
    }
}
