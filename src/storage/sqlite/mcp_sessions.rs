//! Streamable HTTP MCP transport session persistence for transparent restart recovery.

use rusqlite::{OptionalExtension, params};

use crate::core::{SessionId, TimestampMs};
use crate::storage::{StorageError, StoredMcpSession};

use super::SqliteStore;

impl SqliteStore {
    pub(super) fn load_mcp_session_sql(
        &self,
        mcp_session_id: &str,
    ) -> Result<Option<StoredMcpSession>, StorageError> {
        struct RawMcpSessionRow {
            mcp_session_id: String,
            initialize_params_json: String,
            bound_session_id: Option<String>,
            updated_at_ms: i64,
        }

        let raw: Option<RawMcpSessionRow> = self
            .conn
            .query_row(
                "SELECT mcp_session_id, initialize_params_json, bound_session_id, updated_at_ms
                 FROM mcp_sessions
                 WHERE mcp_session_id = ?1",
                params![mcp_session_id],
                |row| {
                    Ok(RawMcpSessionRow {
                        mcp_session_id: row.get(0)?,
                        initialize_params_json: row.get(1)?,
                        bound_session_id: row.get(2)?,
                        updated_at_ms: row.get(3)?,
                    })
                },
            )
            .optional()?;

        let Some(row) = raw else {
            return Ok(None);
        };

        let bound_session_id = row
            .bound_session_id
            .as_deref()
            .map(SessionId::parse)
            .transpose()?;

        Ok(Some(StoredMcpSession {
            mcp_session_id: row.mcp_session_id,
            initialize_params_json: row.initialize_params_json,
            bound_session_id,
            updated_at_ms: TimestampMs::new(row.updated_at_ms)?,
        }))
    }

    pub(super) fn save_mcp_session_sql(
        &mut self,
        session: &StoredMcpSession,
    ) -> Result<(), StorageError> {
        self.conn.execute(
            "INSERT INTO mcp_sessions (
                 mcp_session_id,
                 initialize_params_json,
                 bound_session_id,
                 updated_at_ms
             )
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(mcp_session_id) DO UPDATE SET
                 initialize_params_json = excluded.initialize_params_json,
                 bound_session_id = COALESCE(excluded.bound_session_id, mcp_sessions.bound_session_id),
                 updated_at_ms = excluded.updated_at_ms",
            params![
                session.mcp_session_id,
                session.initialize_params_json,
                session.bound_session_id.as_ref().map(SessionId::as_str),
                session.updated_at_ms.as_i64(),
            ],
        )?;
        Ok(())
    }

    pub(super) fn bind_mcp_session_sql(
        &mut self,
        mcp_session_id: &str,
        bound_session_id: &SessionId,
        updated_at_ms: TimestampMs,
    ) -> Result<(), StorageError> {
        self.conn.execute(
            "UPDATE mcp_sessions
             SET bound_session_id = ?2, updated_at_ms = ?3
             WHERE mcp_session_id = ?1",
            params![
                mcp_session_id,
                bound_session_id.as_str(),
                updated_at_ms.as_i64(),
            ],
        )?;
        Ok(())
    }

    pub(super) fn delete_mcp_session_sql(
        &mut self,
        mcp_session_id: &str,
    ) -> Result<(), StorageError> {
        self.conn.execute(
            "DELETE FROM mcp_sessions WHERE mcp_session_id = ?1",
            params![mcp_session_id],
        )?;
        Ok(())
    }
}
