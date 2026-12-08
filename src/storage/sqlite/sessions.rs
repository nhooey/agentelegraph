//! Session registration, lookup, secret verification, listing, and expiry pruning SQL.

use rusqlite::{OptionalExtension, TransactionBehavior, params};

use crate::core::{
    ClientVendor, ExistingSession, PeerSummary, RegisterInput, RegisterMode, SessionId,
    SessionRecord, SessionSecret, TimestampMs, Workspace, normalize_optional_text,
    resolve_registration,
};
use crate::storage::{StorageError, StoredRegistration};

use super::SqliteStore;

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

    pub(super) fn get_session_sql(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<SessionRecord>, StorageError> {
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

        let existing = match existing_parsed.as_ref() {
            Some((registered_at, last_seen_at, secret)) => ExistingSession::Present {
                registered_at: *registered_at,
                last_seen_at: *last_seen_at,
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
