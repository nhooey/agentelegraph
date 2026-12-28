//! Session registration, lookup, secret verification, listing, and expiry pruning SQL.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{OptionalExtension, TransactionBehavior, params};
use sea_query::{Expr, ExprTrait, Iden, Query as SeaQuery, SqliteQueryBuilder};
use sea_query_rusqlite::RusqliteBinder;

use crate::core::{
    ClientVendor, DEFAULT_SESSION_EPOCH, ExistingSession, PeerSummary, RegisterInput, RegisterMode,
    SessionId, SessionRecord, SessionSecret, TimestampMs, Workspace, normalize_optional_text,
    resolve_registration, resolve_session_attributes, validate_conversation_id,
    validate_session_metadata,
};
use crate::storage::{StorageError, StoredRegistration};

use super::SqliteStore;
use super::query::schema::Sessions;

/// Maximum number of session IDs bound per `IN (...)` delete statement during `prune_expired`,
/// staying safely below SQLite's bind-parameter limit on every SQLite build.
const PRUNE_IN_CHUNK_SIZE: usize = 500;

/// Minimal `sea-query` table/column identifier for explicit `messages` cleanup in `prune_expired`.
#[derive(Debug, Clone, Copy)]
enum MessagesTarget {
    Table,
    ToSession,
}

impl MessagesTarget {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Table => "messages",
            Self::ToSession => "to_session",
        }
    }
}

impl Iden for MessagesTarget {
    fn quoted(&self) -> Cow<'static, str> {
        Cow::Borrowed(self.as_str())
    }

    fn unquoted(&self) -> &str {
        self.as_str()
    }
}

struct RawSessionRow {
    session_id: String,
    vendor: String,
    workspace: String,
    description: Option<String>,
    supports_channel: i64,
    mode: String,
    registered_at: i64,
    last_seen_at: i64,
    conversation_id: Option<String>,
    metadata_json: String,
    exited_at: Option<i64>,
    session_epoch: i64,
}

impl RawSessionRow {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let exited_at = match row.as_ref().column_index("exited_at_ms") {
            Ok(idx) => row.get(idx)?,
            Err(rusqlite::Error::InvalidColumnName(_)) => None,
            Err(err) => return Err(err),
        };
        let session_epoch = match row.as_ref().column_index("session_epoch") {
            Ok(idx) => row.get(idx)?,
            Err(rusqlite::Error::InvalidColumnName(_)) => {
                i64::try_from(DEFAULT_SESSION_EPOCH).unwrap_or(1)
            }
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
            conversation_id: row.get(8)?,
            metadata_json: row.get(9)?,
            exited_at,
            session_epoch,
        })
    }
}

fn decode_session_epoch(raw: i64) -> u64 {
    u64::try_from(raw).unwrap_or(0)
}

fn decode_session_record(raw: RawSessionRow) -> Result<SessionRecord, StorageError> {
    let metadata: BTreeMap<String, String> = serde_json::from_str(&raw.metadata_json)?;
    Ok(SessionRecord {
        session_id: SessionId::parse(&raw.session_id)?,
        vendor: ClientVendor::parse(&raw.vendor)?,
        workspace: raw.workspace,
        description: raw.description,
        conversation_id: raw.conversation_id,
        metadata,
        supports_claude_channel: raw.supports_channel != 0,
        mode: RegisterMode::parse(&raw.mode)?,
        registered_at: TimestampMs::new(raw.registered_at)?,
        last_seen_at: TimestampMs::new(raw.last_seen_at)?,
        exited_at: raw.exited_at.map(TimestampMs::new).transpose()?,
        session_epoch: decode_session_epoch(raw.session_epoch),
    })
}

pub(super) fn get_session_in_conn(
    conn: &rusqlite::Connection,
    session_id: &SessionId,
) -> Result<Option<SessionRecord>, StorageError> {
    let row = conn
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
                conversation_id,
                metadata_json,
                exited_at_ms,
                session_epoch
             FROM sessions
             WHERE session_id = ?1",
            params![session_id.as_str()],
            RawSessionRow::from_row,
        )
        .optional()?;
    row.map(decode_session_record).transpose()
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
                s.conversation_id,
                s.metadata_json,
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
            let unread_count: i64 = row.get(10)?;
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
                conversation_id: session.conversation_id,
                metadata: session.metadata,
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
        get_session_in_conn(&self.conn, session_id)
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
        let vendor = ClientVendor::parse(input.vendor.as_label())?;
        let workspace = Workspace::parse(&input.workspace)?;
        let description = normalize_optional_text(input.description.as_deref());
        let incoming_conversation_id = validate_conversation_id(input.conversation_id.as_deref())?;
        let incoming_metadata = validate_session_metadata(&input.metadata)?;

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        type ExistingRow = (
            i64,
            i64,
            Option<i64>,
            Option<String>,
            Option<String>,
            String,
            i64,
        );
        let existing: Option<ExistingRow> = tx
            .query_row(
                "SELECT registered_at_ms, last_seen_at_ms, exited_at_ms, session_secret, conversation_id, metadata_json, session_epoch
                 FROM sessions
                 WHERE session_id = ?1",
                params![input.session_id.as_str()],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                    ))
                },
            )
            .optional()?;

        struct ExistingParsed {
            registered_at: TimestampMs,
            last_seen_at: TimestampMs,
            exited_at: Option<TimestampMs>,
            secret: Option<SessionSecret>,
            conversation_id: Option<String>,
            metadata: BTreeMap<String, String>,
            session_epoch: u64,
        }

        let existing_parsed = match existing {
            Some((
                reg_ms,
                last_seen_ms,
                exited_ms,
                raw_secret,
                conversation_id,
                raw_metadata_json,
                raw_epoch,
            )) => {
                let secret = raw_secret
                    .as_deref()
                    .map(SessionSecret::parse)
                    .transpose()?;
                let exited_at = exited_ms.map(TimestampMs::new).transpose()?;
                let metadata: BTreeMap<String, String> = serde_json::from_str(&raw_metadata_json)?;
                Some(ExistingParsed {
                    registered_at: TimestampMs::new(reg_ms)?,
                    last_seen_at: TimestampMs::new(last_seen_ms)?,
                    exited_at,
                    secret,
                    conversation_id,
                    metadata,
                    session_epoch: decode_session_epoch(raw_epoch),
                })
            }
            None => None,
        };

        let existing = match existing_parsed.as_ref() {
            Some(parsed) => ExistingSession::Present {
                registered_at: parsed.registered_at,
                last_seen_at: parsed.last_seen_at,
                exited_at: parsed.exited_at,
                secret: parsed.secret.as_ref(),
                session_epoch: parsed.session_epoch,
            },
            None => ExistingSession::Absent,
        };
        let resolution = resolve_registration(existing, &input)?;
        let (conversation_id, metadata) = resolve_session_attributes(
            resolution.created,
            existing_parsed
                .as_ref()
                .and_then(|parsed| parsed.conversation_id.as_deref()),
            existing_parsed.as_ref().map(|parsed| &parsed.metadata),
            incoming_conversation_id,
            incoming_metadata,
        )?;
        let metadata_json = serde_json::to_string(&metadata)?;
        let session_epoch_sql = i64::try_from(resolution.session_epoch).unwrap_or(i64::MAX);

        tx.execute(
            "INSERT INTO sessions (
                session_id,
                vendor,
                workspace,
                description,
                conversation_id,
                metadata_json,
                supports_claude_channel,
                mode,
                registered_at_ms,
                last_seen_at_ms,
                exited_at_ms,
                session_secret,
                session_epoch
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL, ?11, ?12)
             ON CONFLICT(session_id) DO UPDATE SET
                vendor = excluded.vendor,
                workspace = excluded.workspace,
                description = excluded.description,
                conversation_id = excluded.conversation_id,
                metadata_json = excluded.metadata_json,
                supports_claude_channel = excluded.supports_claude_channel,
                mode = excluded.mode,
                registered_at_ms = excluded.registered_at_ms,
                last_seen_at_ms = excluded.last_seen_at_ms,
                exited_at_ms = NULL,
                session_secret = excluded.session_secret,
                session_epoch = excluded.session_epoch",
            params![
                input.session_id.as_str(),
                vendor.as_label(),
                workspace.as_str(),
                description.as_deref(),
                conversation_id.as_deref(),
                metadata_json,
                i64::from(input.supports_claude_channel),
                input.mode.as_str(),
                resolution.registered_at.as_i64(),
                input.now.as_i64(),
                resolution.session_secret.as_str(),
                session_epoch_sql,
            ],
        )?;

        if resolution.created || resolution.superseded_existing {
            tx.execute(
                "DELETE FROM mcp_sessions WHERE bound_session_id = ?1",
                params![input.session_id.as_str()],
            )?;
        }

        tx.commit()?;

        if input.static_identity.is_some() {
            self.protected_sessions.insert(input.session_id.clone());
        }

        Ok(StoredRegistration {
            session: SessionRecord {
                session_id: input.session_id,
                vendor,
                workspace: workspace.into_inner(),
                description,
                conversation_id,
                metadata,
                supports_claude_channel: input.supports_claude_channel,
                mode: input.mode,
                registered_at: resolution.registered_at,
                last_seen_at: input.now,
                exited_at: None,
                session_epoch: resolution.session_epoch,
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
        let protected: BTreeSet<&str> = self
            .protected_sessions
            .iter()
            .map(SessionId::as_str)
            .collect();
        let (select_sql, select_values) = SeaQuery::select()
            .column(Sessions::SessionId)
            .from(Sessions::Table)
            .and_where(Expr::col(Sessions::LastSeenAtMs).lt(cutoff))
            .and_where(Expr::col(Sessions::Vendor).ne("static"))
            .build_rusqlite(SqliteQueryBuilder);

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let expired_ids: Vec<String> = {
            let mut stmt = tx.prepare(&select_sql)?;
            let rows =
                stmt.query_map(&*select_values.as_params(), |row| row.get::<_, String>(0))?;
            rows.filter_map(|row| match row {
                Ok(id) if !protected.contains(id.as_str()) => Some(Ok(id)),
                Ok(_) => None,
                Err(err) => Some(Err(err)),
            })
            .collect::<Result<Vec<_>, _>>()?
        };

        if expired_ids.is_empty() {
            tx.commit()?;
            return Ok(0);
        }

        let mut removed = 0usize;
        for chunk in expired_ids.chunks(PRUNE_IN_CHUNK_SIZE) {
            let chunk_refs: Vec<&str> = chunk.iter().map(String::as_str).collect();

            let (delete_messages_sql, delete_messages_values) = SeaQuery::delete()
                .from_table(MessagesTarget::Table)
                .and_where(Expr::col(MessagesTarget::ToSession).is_in(chunk_refs.iter().copied()))
                .build_rusqlite(SqliteQueryBuilder);
            tx.execute(&delete_messages_sql, &*delete_messages_values.as_params())?;

            let (delete_sessions_sql, delete_sessions_values) = SeaQuery::delete()
                .from_table(Sessions::Table)
                .and_where(Expr::col(Sessions::SessionId).is_in(chunk_refs))
                .build_rusqlite(SqliteQueryBuilder);
            removed = removed.saturating_add(
                tx.execute(&delete_sessions_sql, &*delete_sessions_values.as_params())?,
            );
        }

        tx.commit()?;
        Ok(removed)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::core::{Harness, RedeliveryPolicy, SendMessageInput, StaticIdentityPolicy};
    use crate::storage::BrokerStore;

    fn sid(raw: &str) -> SessionId {
        SessionId::parse(raw).unwrap()
    }

    fn ts(ms: i64) -> TimestampMs {
        TimestampMs::new(ms).unwrap()
    }

    fn sec(raw: &str) -> SessionSecret {
        SessionSecret::parse(raw).unwrap()
    }

    #[test]
    fn prune_expired_sql_deletes_without_fk_cascade_and_keeps_unregistered_targets() {
        let mut store = SqliteStore::open_in_memory().unwrap();
        let static_secret = sec("sec-static");

        store
            .register(RegisterInput {
                session_id: sid("stale"),
                vendor: ClientVendor::Known(Harness::Codex),
                workspace: "/repo".to_owned(),
                description: None,
                conversation_id: None,
                metadata: BTreeMap::new(),
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec("sec-stale"),
                has_active_listener: false,
                session_ttl_seconds: 30,
                static_identity: None,
                now: ts(1_000),
            })
            .unwrap();
        store
            .register(RegisterInput {
                session_id: sid("static-protected"),
                vendor: ClientVendor::Known(Harness::ClaudeCode),
                workspace: "/repo".to_owned(),
                description: None,
                conversation_id: None,
                metadata: BTreeMap::new(),
                supports_claude_channel: false,
                mode: RegisterMode::OnDemand,
                caller_already_bound: false,
                provided_secret: Some(static_secret.clone()),
                generated_secret: static_secret.clone(),
                has_active_listener: false,
                session_ttl_seconds: 30,
                static_identity: Some(StaticIdentityPolicy {
                    secret: static_secret,
                    allow_takeover: true,
                    dormant_seed: false,
                }),
                now: ts(1_000),
            })
            .unwrap();
        store
            .register(RegisterInput {
                session_id: sid("dormant-static"),
                vendor: ClientVendor::parse("static").unwrap(),
                workspace: "/".to_owned(),
                description: None,
                conversation_id: None,
                metadata: BTreeMap::new(),
                supports_claude_channel: false,
                mode: RegisterMode::OnDemand,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec("sec-dormant"),
                has_active_listener: false,
                session_ttl_seconds: 30,
                static_identity: None,
                now: ts(1_000),
            })
            .unwrap();
        store
            .register(RegisterInput {
                session_id: sid("active"),
                vendor: ClientVendor::Known(Harness::OpenCode),
                workspace: "/repo".to_owned(),
                description: None,
                conversation_id: None,
                metadata: BTreeMap::new(),
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec("sec-active"),
                has_active_listener: false,
                session_ttl_seconds: 30,
                static_identity: None,
                now: ts(50_000),
            })
            .unwrap();

        let to_stale_pending = store
            .send_message(SendMessageInput {
                from_session: sid("active"),
                to_session: sid("stale"),
                thread_id: None,
                idempotency_key: None,
                body: "pending to stale".to_owned(),
                metadata: BTreeMap::new(),
                require_ack: false,
                ack_timeout_seconds: None,
                unread_alert_at: None,
                now: ts(50_100),
            })
            .unwrap()
            .message;
        let to_stale_revoked = store
            .send_message(SendMessageInput {
                from_session: sid("active"),
                to_session: sid("stale"),
                thread_id: None,
                idempotency_key: None,
                body: "revoked to stale".to_owned(),
                metadata: BTreeMap::new(),
                require_ack: false,
                ack_timeout_seconds: None,
                unread_alert_at: None,
                now: ts(50_200),
            })
            .unwrap()
            .message;
        store
            .revoke_message(&sid("active"), to_stale_revoked.id, ts(50_250))
            .unwrap();
        store
            .send_message(SendMessageInput {
                from_session: sid("stale"),
                to_session: sid("active"),
                thread_id: None,
                idempotency_key: None,
                body: "from stale to active".to_owned(),
                metadata: BTreeMap::new(),
                require_ack: false,
                ack_timeout_seconds: None,
                unread_alert_at: None,
                now: ts(1_500),
            })
            .unwrap();
        store
            .send_message(SendMessageInput {
                from_session: sid("active"),
                to_session: sid("static-protected"),
                thread_id: None,
                idempotency_key: None,
                body: "keep for static".to_owned(),
                metadata: BTreeMap::new(),
                require_ack: false,
                ack_timeout_seconds: None,
                unread_alert_at: None,
                now: ts(50_300),
            })
            .unwrap();
        store
            .send_message(SendMessageInput {
                from_session: sid("active"),
                to_session: sid("dormant-static"),
                thread_id: None,
                idempotency_key: None,
                body: "keep for dormant".to_owned(),
                metadata: BTreeMap::new(),
                require_ack: false,
                ack_timeout_seconds: None,
                unread_alert_at: None,
                now: ts(50_400),
            })
            .unwrap();

        // Disable SQLite foreign keys to prove `prune_expired_sql` deletes expired local session
        // messages explicitly rather than relying on `ON DELETE CASCADE`, and to insert a row
        // whose `to_session` is absent from `sessions` (simulating post-0017 remote outbound rows).
        store
            .conn
            .pragma_update(None, "foreign_keys", "OFF")
            .unwrap();
        store
            .conn
            .execute(
                "INSERT INTO messages (
                    from_session, to_session, thread_id, body, metadata_json,
                    delivery_state, created_at_ms
                 ) VALUES ('active', 'remote-peer@node-2', NULL, 'remote outbound', '{}', 'pending', 50500)",
                [],
            )
            .unwrap();

        let removed = store.prune_expired(ts(60_000), 30).unwrap();
        assert_eq!(removed, 1);

        assert!(store.get_session(&sid("stale")).unwrap().is_none());
        assert!(
            store
                .get_session(&sid("static-protected"))
                .unwrap()
                .is_some()
        );
        assert!(store.get_session(&sid("dormant-static")).unwrap().is_some());
        assert!(store.get_session(&sid("active")).unwrap().is_some());

        // Messages to expired local session `stale` were explicitly deleted without FK cascade.
        let stale_msg_count: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE to_session = 'stale'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            stale_msg_count, 0,
            "prune_expired_sql must explicitly delete messages for expired local sessions even with foreign_keys=OFF"
        );
        assert!(
            store
                .get_message(&sid("active"), to_stale_pending.id)
                .is_err()
        );
        assert!(
            store
                .get_message(&sid("active"), to_stale_revoked.id)
                .is_err()
        );

        // Messages to active, static, dormant-static, and non-session remote targets survive intact.
        let remote_msg_count: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE to_session = 'remote-peer@node-2'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            remote_msg_count, 1,
            "messages whose to_session is absent from local sessions must survive prune_expired"
        );
        assert_eq!(
            store
                .drain_unread(&sid("active"), ts(60_100), RedeliveryPolicy::DISABLED)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            store
                .drain_unread(
                    &sid("static-protected"),
                    ts(60_100),
                    RedeliveryPolicy::DISABLED
                )
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            store
                .drain_unread(
                    &sid("dormant-static"),
                    ts(60_100),
                    RedeliveryPolicy::DISABLED
                )
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn prune_expired_sql_chunks_large_expired_session_batches() {
        let mut store = SqliteStore::open_in_memory().unwrap();
        let total_expired = PRUNE_IN_CHUNK_SIZE + 17;

        {
            let tx = store
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            tx.execute(
                "INSERT INTO sessions (
                    session_id, vendor, workspace, description, conversation_id, metadata_json,
                    supports_claude_channel, mode, registered_at_ms, last_seen_at_ms, exited_at_ms,
                    session_secret, session_epoch
                 ) VALUES ('active', 'codex', '/repo', NULL, NULL, '{}', 0, 'listen', 50000, 50000, NULL, 'sec-active', 1)",
                [],
            )
            .unwrap();
            for idx in 0..total_expired {
                let id = format!("ephem-{idx:04}");
                tx.execute(
                    "INSERT INTO sessions (
                        session_id, vendor, workspace, description, conversation_id, metadata_json,
                        supports_claude_channel, mode, registered_at_ms, last_seen_at_ms, exited_at_ms,
                        session_secret, session_epoch
                     ) VALUES (?1, 'codex', '/repo', NULL, NULL, '{}', 0, 'listen', 1000, 1000, NULL, 'sec', 1)",
                    params![id],
                )
                .unwrap();
                tx.execute(
                    "INSERT INTO messages (
                        from_session, to_session, thread_id, body, metadata_json,
                        delivery_state, created_at_ms
                     ) VALUES ('active', ?1, NULL, 'chunked cleanup', '{}', 'pending', 1100)",
                    params![id],
                )
                .unwrap();
            }
            tx.commit().unwrap();
        }

        store
            .conn
            .pragma_update(None, "foreign_keys", "OFF")
            .unwrap();
        let removed = store.prune_expired(ts(60_000), 30).unwrap();
        assert_eq!(removed, total_expired);

        let remaining_messages: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))
            .unwrap();
        assert_eq!(remaining_messages, 0);
        assert!(store.get_session(&sid("active")).unwrap().is_some());
    }
}
