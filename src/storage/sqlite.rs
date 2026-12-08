//! WAL-mode SQLite persistence backend for [`BrokerStore`].
//!
//! # Library boundary
//!
//! Schema migrations use a raw `schema_migrations` table rather than `rusqlite_migration`
//! to keep migration behavior minimal and preserve compatibility with existing user
//! databases.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::core::{
    ClientVendor, DeliveryState, DomainError, MessageBody, MessageId, MessageRecord, PeerSummary,
    RegisterInput, RegisterMode, SendMessageInput, SessionId, SessionRecord, SessionSecret,
    TimestampMs, Workspace, normalize_optional_text, resolve_registration,
};
use crate::storage::{BrokerStore, StorageError, StoredRegistration};

const MIGRATION_0001: &str = include_str!("../../migrations/0001_initial.sql");
const MIGRATION_0002: &str = include_str!("../../migrations/0002_session_secrets.sql");
const MIGRATION_0003: &str = include_str!("../../migrations/0003_revoked_state.sql");
const MIGRATION_0004: &str = include_str!("../../migrations/0004_session_mode.sql");

/// WAL-mode SQLite implementation of `BrokerStore`.
pub struct SqliteStore {
    conn: Connection,
}

impl SqliteStore {
    /// Opens or creates a SQLite database at `path` (or `:memory:`), enables WAL mode,
    /// and applies idempotent migrations.
    pub fn open(path: &Path, busy_timeout_ms: u64) -> Result<Self, StorageError> {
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
        conn.pragma_update(None, "synchronous", "NORMAL")?;

        let mut store = Self { conn };
        store.migrate()?;
        if !is_memory {
            restrict_db_file_permissions(path)?;
        }
        Ok(store)
    }

    fn migrate(&mut self) -> Result<(), StorageError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(MIGRATION_0001)?;
        tx.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
            params![1_i64, current_unix_ms()],
        )?;

        let current_version: i64 = tx.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )?;
        if current_version < 2 {
            tx.execute_batch(MIGRATION_0002)?;
            tx.execute(
                "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
                params![2_i64, current_unix_ms()],
            )?;
        }
        if current_version < 3 {
            tx.execute_batch(MIGRATION_0003)?;
            tx.execute(
                "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
                params![3_i64, current_unix_ms()],
            )?;
        }
        if current_version < 4 {
            tx.execute_batch(MIGRATION_0004)?;
            tx.execute(
                "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
                params![4_i64, current_unix_ms()],
            )?;
        }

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
                s.mode,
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

        struct RawPeerRow {
            session_id: String,
            vendor: String,
            workspace: String,
            description: Option<String>,
            supports_channel: i64,
            mode: String,
            registered_at: i64,
            last_seen_at: i64,
            unread_count: i64,
        }

        let rows = stmt.query_map(params![cutoff], |row| {
            Ok(RawPeerRow {
                session_id: row.get(0)?,
                vendor: row.get(1)?,
                workspace: row.get(2)?,
                description: row.get(3)?,
                supports_channel: row.get(4)?,
                mode: row.get(5)?,
                registered_at: row.get(6)?,
                last_seen_at: row.get(7)?,
                unread_count: row.get(8)?,
            })
        })?;

        rows.map(|row_res| {
            let row = row_res?;
            Ok(PeerSummary {
                session_id: SessionId::parse(&row.session_id)?,
                vendor: ClientVendor::parse(&row.vendor)?,
                workspace: row.workspace,
                description: row.description,
                supports_claude_channel: row.supports_channel != 0,
                mode: RegisterMode::parse(&row.mode)?,
                registered_at: TimestampMs::new(row.registered_at)?,
                last_seen_at: TimestampMs::new(row.last_seen_at)?,
                unread_count: usize::try_from(row.unread_count).unwrap_or(0),
            })
        })
        .collect()
    }

    fn get_session(&self, session_id: &SessionId) -> Result<Option<SessionRecord>, StorageError> {
        struct RawSessionRow {
            id: String,
            vendor: String,
            workspace: String,
            description: Option<String>,
            supports_channel: i64,
            mode: String,
            registered_at: i64,
            last_seen_at: i64,
        }
        let row = self
            .conn
            .query_row(
                "SELECT
                    session_id,
                    vendor,
                    workspace,
                    description,
                    supports_claude_channel,
                    mode,
                    registered_at_ms,
                    last_seen_at_ms
                 FROM sessions
                 WHERE session_id = ?1",
                params![session_id.as_str()],
                |row| {
                    Ok(RawSessionRow {
                        id: row.get(0)?,
                        vendor: row.get(1)?,
                        workspace: row.get(2)?,
                        description: row.get(3)?,
                        supports_channel: row.get(4)?,
                        mode: row.get(5)?,
                        registered_at: row.get(6)?,
                        last_seen_at: row.get(7)?,
                    })
                },
            )
            .optional()?;
        match row {
            Some(r) => Ok(Some(SessionRecord {
                session_id: SessionId::parse(&r.id)?,
                vendor: ClientVendor::parse(&r.vendor)?,
                workspace: r.workspace,
                description: r.description,
                supports_claude_channel: r.supports_channel != 0,
                mode: RegisterMode::parse(&r.mode)?,
                registered_at: TimestampMs::new(r.registered_at)?,
                last_seen_at: TimestampMs::new(r.last_seen_at)?,
            })),
            None => Ok(None),
        }
    }

    fn verify_session_secret(
        &self,
        session_id: &SessionId,
        secret: &SessionSecret,
    ) -> Result<bool, StorageError> {
        let stored: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT session_secret FROM sessions WHERE session_id = ?1",
                params![session_id.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        match stored.flatten() {
            Some(raw) => {
                let parsed = SessionSecret::parse(&raw)?;
                Ok(parsed.constant_time_eq(secret))
            }
            None => Ok(false),
        }
    }

    fn register(&mut self, input: RegisterInput) -> Result<StoredRegistration, StorageError> {
        let workspace = Workspace::parse(&input.workspace)?;
        let description = normalize_optional_text(input.description.as_deref());

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let existing: Option<(i64, i64, Option<String>)> = tx
            .query_row(
                "SELECT registered_at_ms, last_seen_at_ms, session_secret FROM sessions WHERE session_id = ?1",
                params![input.session_id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;

        let existing_parsed = match existing {
            Some((reg_ms, last_seen_ms, raw_secret)) => {
                let secret = raw_secret
                    .as_deref()
                    .map(SessionSecret::parse)
                    .transpose()?;
                Some((
                    TimestampMs::new(reg_ms)?,
                    TimestampMs::new(last_seen_ms)?,
                    secret,
                ))
            }
            None => None,
        };

        let resolution = resolve_registration(
            existing_parsed
                .as_ref()
                .map(|(reg, last_seen, secret)| (*reg, *last_seen, secret.as_ref())),
            &input,
        )?;

        tx.execute(
            "INSERT INTO sessions (
                session_id,
                vendor,
                workspace,
                description,
                supports_claude_channel,
                mode,
                registered_at_ms,
                last_seen_at_ms,
                session_secret
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(session_id) DO UPDATE SET
                vendor = excluded.vendor,
                workspace = excluded.workspace,
                description = excluded.description,
                supports_claude_channel = excluded.supports_claude_channel,
                mode = excluded.mode,
                registered_at_ms = excluded.registered_at_ms,
                last_seen_at_ms = excluded.last_seen_at_ms,
                session_secret = excluded.session_secret",
            params![
                input.session_id.as_str(),
                input.vendor.as_label(),
                workspace.as_str(),
                description.as_deref(),
                i64::from(input.supports_claude_channel),
                input.mode.as_str(),
                resolution.registered_at.as_i64(),
                input.now.as_i64(),
                resolution.session_secret.as_str(),
            ],
        )?;

        tx.commit()?;

        Ok(StoredRegistration {
            session: SessionRecord {
                session_id: input.session_id,
                vendor: input.vendor,
                workspace: workspace.into_inner(),
                description,
                supports_claude_channel: input.supports_claude_channel,
                mode: input.mode,
                registered_at: resolution.registered_at,
                last_seen_at: input.now,
            },
            session_secret: resolution.session_secret,
            created: resolution.created,
        })
    }

    fn send_message(&mut self, input: SendMessageInput) -> Result<MessageRecord, StorageError> {
        let body = MessageBody::parse(&input.body)?;
        let thread_id = normalize_optional_text(input.thread_id.as_deref());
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
                body.as_str(),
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
            body: body.into_inner(),
            metadata: input.metadata,
            state: DeliveryState::Pending,
            created_at: input.now,
            delivered_at: None,
            revoked_at: None,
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
                    revoked_at: None,
                })
            })
            .collect()
    }

    fn revoke_message(
        &mut self,
        from_session: &SessionId,
        message_id: MessageId,
        now: TimestampMs,
    ) -> Result<MessageRecord, StorageError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        struct RawMessageRow {
            id: i64,
            from_session: String,
            to_session: String,
            thread_id: Option<String>,
            body: String,
            metadata_json: String,
            delivery_state: String,
            created_at: i64,
            delivered_at: Option<i64>,
        }

        let row = tx
            .query_row(
                "SELECT
                    id,
                    from_session,
                    to_session,
                    thread_id,
                    body,
                    metadata_json,
                    delivery_state,
                    created_at_ms,
                    delivered_at_ms
                 FROM messages
                 WHERE id = ?1",
                params![message_id.as_i64()],
                |row| {
                    Ok(RawMessageRow {
                        id: row.get(0)?,
                        from_session: row.get(1)?,
                        to_session: row.get(2)?,
                        thread_id: row.get(3)?,
                        body: row.get(4)?,
                        metadata_json: row.get(5)?,
                        delivery_state: row.get(6)?,
                        created_at: row.get(7)?,
                        delivered_at: row.get(8)?,
                    })
                },
            )
            .optional()?;

        let Some(row) = row else {
            return Err(StorageError::Domain(DomainError::UnknownMessage {
                message_id,
            }));
        };

        let row_from = SessionId::parse(&row.from_session)?;
        if row_from != *from_session {
            return Err(StorageError::Domain(DomainError::UnauthorizedSession {
                session_id: from_session.clone(),
            }));
        }

        let state = DeliveryState::parse(&row.delivery_state)?;
        if state != DeliveryState::Pending {
            return Err(StorageError::Domain(DomainError::MessageNotRevocable {
                message_id,
                state,
            }));
        }

        tx.execute(
            "UPDATE messages
             SET delivery_state = 'revoked', revoked_at_ms = ?1
             WHERE id = ?2 AND delivery_state = 'pending'",
            params![now.as_i64(), message_id.as_i64()],
        )?;
        tx.commit()?;

        let metadata: BTreeMap<String, String> = serde_json::from_str(&row.metadata_json)?;
        let delivered_at = row.delivered_at.map(TimestampMs::new).transpose()?;
        Ok(MessageRecord {
            id: MessageId::new(row.id)?,
            from_session: row_from,
            to_session: SessionId::parse(&row.to_session)?,
            thread_id: row.thread_id,
            body: row.body,
            metadata,
            state: DeliveryState::Revoked,
            created_at: TimestampMs::new(row.created_at)?,
            delivered_at,
            revoked_at: Some(now),
        })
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
    crate::util::now_unix_ms()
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use tempfile::tempdir;

    use crate::core::Harness;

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
        let db_path = dir.path().join("nested").join("broker.sqlite3");

        {
            let mut store = SqliteStore::open(&db_path, 5000).unwrap();
            store.health_check().unwrap();
            store
                .register(RegisterInput {
                    session_id: sid("agy-1"),
                    vendor: ClientVendor::Known(Harness::Antigravity),
                    workspace: "/repo/app".to_owned(),
                    description: Some("main session".to_owned()),
                    supports_claude_channel: false,
                    mode: RegisterMode::OnDemand,
                    caller_already_bound: false,
                    provided_secret: None,
                    generated_secret: SessionSecret::parse("sec-agy-1").unwrap(),
                    has_active_listener: false,
                    session_ttl_seconds: 3600,
                    now: ts(1_000),
                })
                .unwrap();
            store
                .register(RegisterInput {
                    session_id: sid("claude-1"),
                    vendor: ClientVendor::Known(Harness::ClaudeCode),
                    workspace: "/repo/app".to_owned(),
                    description: None,
                    supports_claude_channel: true,
                    mode: RegisterMode::Listen,
                    caller_already_bound: false,
                    provided_secret: None,
                    generated_secret: SessionSecret::parse("sec-claude-1").unwrap(),
                    has_active_listener: false,
                    session_ttl_seconds: 3600,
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

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let db_mode = std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(db_mode, 0o600, "SQLite DB file must be u=rw,go=");
            let dir_mode = std::fs::metadata(db_path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700, "created DB directory must be u=rwx,go=");
        }

        let mut reopened = SqliteStore::open(&db_path, 5000).unwrap();
        assert!(
            reopened
                .verify_session_secret(&sid("agy-1"), &SessionSecret::parse("sec-agy-1").unwrap())
                .unwrap()
        );
        assert!(
            !reopened
                .verify_session_secret(&sid("agy-1"), &SessionSecret::parse("wrong").unwrap())
                .unwrap()
        );
        let peers = reopened.list_sessions(ts(2_000), 3600).unwrap();
        assert_eq!(peers.len(), 2);
        let agy = peers.iter().find(|p| p.session_id == sid("agy-1")).unwrap();
        assert_eq!(agy.unread_count, 1);
        assert_eq!(agy.mode, RegisterMode::OnDemand);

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

    #[test]
    fn sqlite_revoke_message_preserves_audit_row_and_blocks_delivery() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("revoke.sqlite3");
        let mut store = SqliteStore::open(&db_path, 5000).unwrap();

        store
            .register(RegisterInput {
                session_id: sid("sender"),
                vendor: ClientVendor::Known(Harness::Antigravity),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: SessionSecret::parse("sec-sender").unwrap(),
                has_active_listener: false,
                session_ttl_seconds: 3600,
                now: ts(1_000),
            })
            .unwrap();
        store
            .register(RegisterInput {
                session_id: sid("receiver"),
                vendor: ClientVendor::Known(Harness::Codex),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: SessionSecret::parse("sec-receiver").unwrap(),
                has_active_listener: false,
                session_ttl_seconds: 3600,
                now: ts(1_000),
            })
            .unwrap();

        let pending = store
            .send_message(SendMessageInput {
                from_session: sid("sender"),
                to_session: sid("receiver"),
                thread_id: Some("Cancel me".to_owned()),
                body: "oops wrong peer".to_owned(),
                metadata: BTreeMap::new(),
                now: ts(1_100),
            })
            .unwrap();
        let kept = store
            .send_message(SendMessageInput {
                from_session: sid("sender"),
                to_session: sid("receiver"),
                thread_id: None,
                body: "keep this".to_owned(),
                metadata: BTreeMap::new(),
                now: ts(1_200),
            })
            .unwrap();

        // Unauthorized revocation by recipient fails.
        let unauth = store
            .revoke_message(&sid("receiver"), pending.id, ts(1_250))
            .unwrap_err();
        assert!(matches!(
            unauth,
            StorageError::Domain(DomainError::UnauthorizedSession { .. })
        ));

        // Authorized revocation succeeds.
        let revoked = store
            .revoke_message(&sid("sender"), pending.id, ts(1_300))
            .unwrap();
        assert_eq!(revoked.state, DeliveryState::Revoked);
        assert_eq!(revoked.revoked_at, Some(ts(1_300)));

        // Audit row remains in SQLite with delivery_state = 'revoked' and revoked_at_ms set.
        let (state_str, revoked_at_ms): (String, Option<i64>) = store
            .conn
            .query_row(
                "SELECT delivery_state, revoked_at_ms FROM messages WHERE id = ?1",
                params![pending.id.as_i64()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(state_str, "revoked");
        assert_eq!(revoked_at_ms, Some(1_300));

        // Only the non-revoked message is counted as unread and delivered.
        let peers = store.list_sessions(ts(1_400), 3600).unwrap();
        let receiver = peers
            .iter()
            .find(|p| p.session_id == sid("receiver"))
            .unwrap();
        assert_eq!(receiver.unread_count, 1);

        let delivered = store.drain_unread(&sid("receiver"), ts(1_500)).unwrap();
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].id, kept.id);

        // Already-delivered message cannot be revoked.
        let delivered_err = store
            .revoke_message(&sid("sender"), kept.id, ts(1_600))
            .unwrap_err();
        assert!(matches!(
            delivered_err,
            StorageError::Domain(DomainError::MessageNotRevocable {
                state: DeliveryState::Delivered,
                ..
            })
        ));
    }

    #[test]
    fn sqlite_reclaims_expired_session_and_rotates_secret_while_blocking_live_duplicates() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("reclaim.sqlite3");
        let mut store = SqliteStore::open(&db_path, 5000).unwrap();

        let first = store
            .register(RegisterInput {
                session_id: sid("reclaim-me"),
                vendor: ClientVendor::Known(Harness::Antigravity),
                workspace: "/repo/old".to_owned(),
                description: Some("original".to_owned()),
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: SessionSecret::parse("sec-old").unwrap(),
                has_active_listener: false,
                session_ttl_seconds: 60,
                now: ts(1_000),
            })
            .unwrap();
        assert!(first.created);

        // Enqueue a pending message to verify reclaim keeps historical messages intact.
        store
            .send_message(SendMessageInput {
                from_session: sid("peer"),
                to_session: sid("reclaim-me"),
                thread_id: Some("Audit".to_owned()),
                body: "pending before expiry".to_owned(),
                metadata: BTreeMap::new(),
                now: ts(2_000),
            })
            .unwrap();

        // Live session (within TTL) rejects duplicate registration without matching secret.
        let live_err = store
            .register(RegisterInput {
                session_id: sid("reclaim-me"),
                vendor: ClientVendor::Known(Harness::Codex),
                workspace: "/repo/new".to_owned(),
                description: None,
                supports_claude_channel: false,
                mode: RegisterMode::OnDemand,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: SessionSecret::parse("sec-new").unwrap(),
                has_active_listener: false,
                session_ttl_seconds: 60,
                now: ts(61_000),
            })
            .unwrap_err();
        assert!(matches!(
            live_err,
            StorageError::Domain(DomainError::UnauthorizedSession { .. })
        ));

        // Past TTL with an active listener still rejects duplicate registration.
        let listener_err = store
            .register(RegisterInput {
                session_id: sid("reclaim-me"),
                vendor: ClientVendor::Known(Harness::Codex),
                workspace: "/repo/new".to_owned(),
                description: None,
                supports_claude_channel: false,
                mode: RegisterMode::OnDemand,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: SessionSecret::parse("sec-new").unwrap(),
                has_active_listener: true,
                session_ttl_seconds: 60,
                now: ts(120_000),
            })
            .unwrap_err();
        assert!(matches!(
            listener_err,
            StorageError::Domain(DomainError::UnauthorizedSession { .. })
        ));

        // Past TTL with no active listener reclaims the row and rotates session_secret in SQLite.
        let reclaimed = store
            .register(RegisterInput {
                session_id: sid("reclaim-me"),
                vendor: ClientVendor::Known(Harness::Codex),
                workspace: "/repo/new".to_owned(),
                description: Some("fresh owner".to_owned()),
                supports_claude_channel: true,
                mode: RegisterMode::OnDemand,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: SessionSecret::parse("sec-new").unwrap(),
                has_active_listener: false,
                session_ttl_seconds: 60,
                now: ts(61_001),
            })
            .unwrap();
        assert!(reclaimed.created);
        assert_eq!(reclaimed.session_secret.as_str(), "sec-new");
        assert_eq!(reclaimed.session.registered_at, ts(61_001));
        assert_eq!(reclaimed.session.last_seen_at, ts(61_001));
        assert_eq!(
            reclaimed.session.vendor,
            ClientVendor::Known(Harness::Codex)
        );
        assert_eq!(reclaimed.session.workspace, "/repo/new");
        assert_eq!(
            reclaimed.session.description.as_deref(),
            Some("fresh owner")
        );
        assert!(reclaimed.session.supports_claude_channel);
        assert_eq!(reclaimed.session.mode, RegisterMode::OnDemand);

        // Persisted secret is rotated: old secret fails, new secret succeeds.
        assert!(
            !store
                .verify_session_secret(
                    &sid("reclaim-me"),
                    &SessionSecret::parse("sec-old").unwrap()
                )
                .unwrap()
        );
        assert!(
            store
                .verify_session_secret(
                    &sid("reclaim-me"),
                    &SessionSecret::parse("sec-new").unwrap()
                )
                .unwrap()
        );

        let persisted = store.get_session(&sid("reclaim-me")).unwrap().unwrap();
        assert_eq!(persisted.registered_at, ts(61_001));
        assert_eq!(persisted.last_seen_at, ts(61_001));
        assert_eq!(persisted.vendor, ClientVendor::Known(Harness::Codex));

        // Historical pending message remains intact and drainable.
        let peers = store.list_sessions(ts(61_002), 60).unwrap();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].unread_count, 1);
        let drained = store.drain_unread(&sid("reclaim-me"), ts(61_003)).unwrap();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].body, "pending before expiry");
    }
}
