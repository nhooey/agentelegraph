//! SQLite telemetry queries for `agentelegraph-live-test`.

use std::path::Path;

use rusqlite::Connection;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoredSessionRow {
    pub(crate) session_id: String,
    pub(crate) vendor: String,
    pub(crate) registered_at_ms: i64,
    pub(crate) last_seen_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoredMessageRow {
    pub(crate) id: i64,
    pub(crate) from_session: String,
    pub(crate) to_session: String,
    pub(crate) body: String,
    pub(crate) delivery_state: String,
    pub(crate) created_at_ms: i64,
    pub(crate) delivered_at_ms: Option<i64>,
}

pub(crate) fn read_sqlite_telemetry(
    db_path: &Path,
) -> Result<(Vec<StoredSessionRow>, Vec<StoredMessageRow>), Box<dyn std::error::Error>> {
    let conn = Connection::open(db_path)?;

    let mut session_stmt = conn.prepare(
        "SELECT session_id, vendor, registered_at_ms, last_seen_at_ms
         FROM sessions
         ORDER BY session_id ASC",
    )?;
    let sessions: Vec<StoredSessionRow> = session_stmt
        .query_map([], |row| {
            Ok(StoredSessionRow {
                session_id: row.get(0)?,
                vendor: row.get(1)?,
                registered_at_ms: row.get(2)?,
                last_seen_at_ms: row.get(3)?,
            })
        })?
        .collect::<Result<_, _>>()?;

    let mut msg_stmt = conn.prepare(
        "SELECT id, from_session, to_session, body, delivery_state, created_at_ms, delivered_at_ms
         FROM messages
         ORDER BY id ASC",
    )?;
    let messages: Vec<StoredMessageRow> = msg_stmt
        .query_map([], |row| {
            Ok(StoredMessageRow {
                id: row.get(0)?,
                from_session: row.get(1)?,
                to_session: row.get(2)?,
                body: row.get(3)?,
                delivery_state: row.get(4)?,
                created_at_ms: row.get(5)?,
                delivered_at_ms: row.get(6)?,
            })
        })?
        .collect::<Result<_, _>>()?;

    Ok((sessions, messages))
}
