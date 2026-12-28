//! `schema_migrations` tracking and ordered SQLite migration runner.

use std::collections::BTreeSet;

use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};

use crate::storage::StorageError;

use super::SqliteStore;

pub(super) const MIGRATIONS: &[(i64, &str)] = &[
    (1, include_str!("../../../migrations/0001_initial.sql")),
    (
        2,
        include_str!("../../../migrations/0002_session_secrets.sql"),
    ),
    (
        3,
        include_str!("../../../migrations/0003_revoked_state.sql"),
    ),
    (4, include_str!("../../../migrations/0004_session_mode.sql")),
    (5, include_str!("../../../migrations/0005_mcp_sessions.sql")),
    (
        6,
        include_str!("../../../migrations/0006_session_exited_at.sql"),
    ),
    (
        7,
        include_str!("../../../migrations/0007_idempotency_keys.sql"),
    ),
    (
        8,
        include_str!("../../../migrations/0008_message_history_indexes.sql"),
    ),
    (
        9,
        include_str!("../../../migrations/0009_message_ack_status.sql"),
    ),
    (10, include_str!("../../../migrations/0010_ack_leases.sql")),
    (
        11,
        include_str!("../../../migrations/0011_query_indexes.sql"),
    ),
    (
        12,
        include_str!("../../../migrations/0012_unread_timeout_alerts.sql"),
    ),
    (
        13,
        include_str!("../../../migrations/0013_session_metadata.sql"),
    ),
    (
        14,
        include_str!("../../../migrations/0014_ack_expiry_alerts.sql"),
    ),
    (
        15,
        include_str!("../../../migrations/0015_session_epoch.sql"),
    ),
    (
        16,
        include_str!("../../../migrations/0016_unread_surfaced_tracking.sql"),
    ),
    (
        17,
        include_str!("../../../migrations/0017_federation_outbox.sql"),
    ),
];

impl SqliteStore {
    pub(super) fn migrate(&mut self) -> Result<(), StorageError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
                version INTEGER PRIMARY KEY,
                applied_at_ms INTEGER NOT NULL
            );",
        )?;

        let applied: BTreeSet<i64> = {
            let mut stmt = tx.prepare("SELECT version FROM schema_migrations")?;
            let mapped = stmt.query_map([], |row| row.get::<_, i64>(0))?;
            mapped.collect::<Result<BTreeSet<_>, _>>()?
        };

        let latest_known = MIGRATIONS.iter().map(|(v, _)| *v).max().unwrap_or(0);
        if let Some(&max_applied) = applied.iter().next_back()
            && max_applied > latest_known
        {
            return Err(StorageError::SchemaVersionTooNew {
                found: max_applied,
                supported: latest_known,
            });
        }

        for &(version, sql) in MIGRATIONS {
            if !applied.contains(&version) {
                let prev_messages_seq = read_sqlite_sequence(&tx, "messages")?;
                tx.execute_batch(sql)?;
                if let Some(prev_seq) = prev_messages_seq {
                    preserve_sqlite_sequence(&tx, "messages", prev_seq)?;
                }
                tx.execute(
                    "INSERT OR IGNORE INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
                    params![version, current_unix_ms()],
                )?;
            }
        }

        tx.commit()?;
        Ok(())
    }
}

fn read_sqlite_sequence(
    tx: &Transaction<'_>,
    table_name: &str,
) -> Result<Option<i64>, StorageError> {
    let has_seq_table: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'sqlite_sequence'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if has_seq_table.is_none() {
        return Ok(None);
    }
    Ok(tx
        .query_row(
            "SELECT seq FROM sqlite_sequence WHERE name = ?1",
            params![table_name],
            |row| row.get(0),
        )
        .optional()?)
}

fn preserve_sqlite_sequence(
    tx: &Transaction<'_>,
    table_name: &str,
    min_seq: i64,
) -> Result<(), StorageError> {
    let updated = tx.execute(
        "UPDATE sqlite_sequence SET seq = MAX(seq, ?1) WHERE name = ?2",
        params![min_seq, table_name],
    )?;
    if updated == 0 {
        tx.execute(
            "INSERT INTO sqlite_sequence (name, seq) VALUES (?1, ?2)",
            params![table_name, min_seq],
        )?;
    }
    Ok(())
}

fn current_unix_ms() -> i64 {
    crate::util::now_unix_ms()
}
