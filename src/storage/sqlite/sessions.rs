//! Session registration, lookup, secret verification, listing, and expiry pruning SQL.

use rusqlite::{OptionalExtension, TransactionBehavior, params};

use crate::core::{
    ClientVendor, ExistingSession, PeerSummary, RegisterInput, RegisterMode, SessionId,
    SessionRecord, SessionSecret, TimestampMs, Workspace, normalize_optional_text,
    resolve_registration,
};
use crate::storage::{StorageError, StoredRegistration};

use super::SqliteStore;

struct RawSessionRow {
    session_id: String,
    vendor: String,
    workspace: String,
    description: Option<String>,
    supports_channel: i64,
    mode: String,
    registered_at: i64,
    last_seen_at: i64,
    exited_at: Option<i64>,
}

impl RawSessionRow {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let exited_at = match row.as_ref().column_index("exited_at_ms") {
            Ok(idx) => row.get(idx)?,
            Err(rusqlite::Error::InvalidColumnName(_)) => None,
            Err(err) => return Err(err),
        };
        Ok(Self {
            session_id: row.get(0)?,
            vendor: row.get(1)?,
            workspace: row.get(2)?,
            description: row.get(3)?,
            supports_channel: row.get(4)?,
            mode: row.get(5)?,
            registered_at: row.get(6)?,
            last_seen_at: row.get(7)?,
            exited_at,
        })
    }
}

fn decode_session_record(raw: RawSessionRow) -> Result<SessionRecord, StorageError> {
    Ok(SessionRecord {
        session_id: SessionId::parse(&raw.session_id)?,
        vendor: ClientVendor::parse(&raw.vendor)?,
        workspace: raw.workspace,
        description: raw.description,
        supports_claude_channel: raw.supports_channel != 0,
        mode: RegisterMode::parse(&raw.mode)?,
        registered_at: TimestampMs::new(raw.registered_at)?,
        last_seen_at: TimestampMs::new(raw.last_seen_at)?,
        exited_at: raw.exited_at.map(TimestampMs::new).transpose()?,
    })
}

impl SqliteStore {
    pub(super) fn list_sessions_sql(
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
             WHERE s.exited_at_ms IS NULL
               AND s.last_seen_at_ms >= ?1
             ORDER BY s.session_id ASC",
        )?;

        let rows = stmt.query_map(params![cutoff], |row| {
            let session = RawSessionRow::from_row(row)?;
            let unread_count: i64 = row.get(8)?;
            Ok((session, unread_count))
        })?;

        rows.map(|row_res| {
            let (raw, unread_count) = row_res?;
            let session = decode_session_record(raw)?;
            Ok(PeerSummary {
                session_id: session.session_id,
                vendor: session.vendor,
                workspace: session.workspace,
                description: session.description,
                supports_claude_channel: session.supports_claude_channel,
                mode: session.mode,
                registered_at: session.registered_at,
                last_seen_at: session.last_seen_at,
                unread_count: usize::try_from(unread_count).unwrap_or(0),
            })
        })
        .collect()
    }

    pub(super) fn get_session_sql(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<SessionRecord>, StorageError> {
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
                    last_seen_at_ms,
                    exited_at_ms
                 FROM sessions
                 WHERE session_id = ?1",
                params![session_id.as_str()],
                RawSessionRow::from_row,
            )
            .optional()?;
        row.map(decode_session_record).transpose()
    }

    pub(super) fn verify_session_secret_sql(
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

    pub(super) fn register_sql(
        &mut self,
        input: RegisterInput,
    ) -> Result<StoredRegistration, StorageError> {
        let workspace = Workspace::parse(&input.workspace)?;
        let description = normalize_optional_text(input.description.as_deref());

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        type ExistingRow = (i64, i64, Option<i64>, Option<String>);
        let existing: Option<ExistingRow> = tx
            .query_row(
                "SELECT registered_at_ms, last_seen_at_ms, exited_at_ms, session_secret FROM sessions WHERE session_id = ?1",
                params![input.session_id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;

        let existing_parsed = match existing {
            Some((reg_ms, last_seen_ms, exited_ms, raw_secret)) => {
                let secret = raw_secret
                    .as_deref()
                    .map(SessionSecret::parse)
                    .transpose()?;
                let exited_at = exited_ms.map(TimestampMs::new).transpose()?;
                Some((
                    TimestampMs::new(reg_ms)?,
                    TimestampMs::new(last_seen_ms)?,
                    exited_at,
                    secret,
                ))
            }
            None => None,
        };

        let existing = match existing_parsed.as_ref() {
            Some((registered_at, last_seen_at, exited_at, secret)) => ExistingSession::Present {
                registered_at: *registered_at,
                last_seen_at: *last_seen_at,
                exited_at: *exited_at,
                secret: secret.as_ref(),
            },
            None => ExistingSession::Absent,
        };
        let resolution = resolve_registration(existing, &input)?;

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
                exited_at_ms,
                session_secret
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, ?9)
             ON CONFLICT(session_id) DO UPDATE SET
                vendor = excluded.vendor,
                workspace = excluded.workspace,
                description = excluded.description,
                supports_claude_channel = excluded.supports_claude_channel,
                mode = excluded.mode,
                registered_at_ms = excluded.registered_at_ms,
                last_seen_at_ms = excluded.last_seen_at_ms,
                exited_at_ms = NULL,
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
                exited_at: None,
            },
            session_secret: resolution.session_secret,
            created: resolution.created,
            superseded_existing: resolution.superseded_existing,
        })
    }

    pub(super) fn mark_session_exited_sql(
        &mut self,
        session_id: &SessionId,
        exited_at: TimestampMs,
    ) -> Result<bool, StorageError> {
        let updated = self.conn.execute(
            "UPDATE sessions
             SET exited_at_ms = ?1
             WHERE session_id = ?2",
            params![exited_at.as_i64(), session_id.as_str()],
        )?;
        Ok(updated > 0)
    }

    pub(super) fn prune_expired_sql(
        &mut self,
        now: TimestampMs,
        ttl_seconds: u64,
    ) -> Result<usize, StorageError> {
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
