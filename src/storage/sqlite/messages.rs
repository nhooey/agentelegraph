//! Message insert, atomic FIFO drain, and revocation SQL queries.

use std::collections::BTreeMap;

use rusqlite::{OptionalExtension, TransactionBehavior, params};

use crate::core::{
    DeliveryState, DeliveryStatus, DomainError, MessageBody, MessageId, MessageRecord,
    SendMessageInput, SessionId, TimestampMs, normalize_optional_text,
};
use crate::storage::StorageError;

use super::SqliteStore;

impl SqliteStore {
    pub(super) fn send_message_sql(
        &mut self,
        input: SendMessageInput,
    ) -> Result<MessageRecord, StorageError> {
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
            status: DeliveryStatus::Pending,
            created_at: input.now,
        })
    }

    pub(super) fn drain_unread_sql(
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
             SET last_seen_at_ms = MAX(last_seen_at_ms, ?1),
                 exited_at_ms = NULL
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
                    status: DeliveryStatus::Delivered { at: now },
                    created_at: TimestampMs::new(row.created_at)?,
                })
            })
            .collect()
    }

    pub(super) fn drain_matching_reply_sql(
        &mut self,
        to_session: &SessionId,
        from_session: &SessionId,
        thread_id: Option<&str>,
        since: TimestampMs,
        now: TimestampMs,
    ) -> Result<Option<MessageRecord>, StorageError> {
        let expected_thread = normalize_optional_text(thread_id);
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

        let matched_row: Option<RawPendingRow> = tx
            .query_row(
                "SELECT id, from_session, to_session, thread_id, body, metadata_json, created_at_ms
                 FROM messages
                 WHERE to_session = ?1
                   AND delivery_state = 'pending'
                   AND from_session = ?2
                   AND created_at_ms >= ?3
                   AND (?4 IS NULL OR thread_id = ?4)
                 ORDER BY id ASC
                 LIMIT 1",
                params![
                    to_session.as_str(),
                    from_session.as_str(),
                    since.as_i64(),
                    expected_thread.as_deref(),
                ],
                |row| {
                    Ok(RawPendingRow {
                        id: row.get(0)?,
                        from_session: row.get(1)?,
                        to_session: row.get(2)?,
                        thread_id: row.get(3)?,
                        body: row.get(4)?,
                        metadata_json: row.get(5)?,
                        created_at: row.get(6)?,
                    })
                },
            )
            .optional()?;

        if let Some(ref row) = matched_row {
            tx.execute(
                "UPDATE messages
                 SET delivery_state = 'delivered', delivered_at_ms = ?1
                 WHERE id = ?2 AND delivery_state = 'pending'",
                params![now.as_i64(), row.id],
            )?;
        }

        tx.execute(
            "UPDATE sessions
             SET last_seen_at_ms = MAX(last_seen_at_ms, ?1),
                 exited_at_ms = NULL
             WHERE session_id = ?2",
            params![now.as_i64(), to_session.as_str()],
        )?;

        tx.commit()?;

        matched_row
            .map(|row| {
                let metadata: BTreeMap<String, String> = serde_json::from_str(&row.metadata_json)?;
                Ok(MessageRecord {
                    id: MessageId::new(row.id)?,
                    from_session: SessionId::parse(&row.from_session)?,
                    to_session: SessionId::parse(&row.to_session)?,
                    thread_id: row.thread_id,
                    body: row.body,
                    metadata,
                    status: DeliveryStatus::Delivered { at: now },
                    created_at: TimestampMs::new(row.created_at)?,
                })
            })
            .transpose()
    }

    pub(super) fn revoke_message_sql(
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
            revoked_at: Option<i64>,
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
                    delivered_at_ms,
                    revoked_at_ms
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
                        revoked_at: row.get(9)?,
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

        let current_status = DeliveryStatus::from_parts(
            DeliveryState::parse(&row.delivery_state)?,
            row.delivered_at.map(TimestampMs::new).transpose()?,
            row.revoked_at.map(TimestampMs::new).transpose()?,
        )?;
        let revoked_status = current_status.revoke(now).map_err(|state| {
            StorageError::Domain(DomainError::MessageNotRevocable { message_id, state })
        })?;

        tx.execute(
            "UPDATE messages
             SET delivery_state = 'revoked', revoked_at_ms = ?1
             WHERE id = ?2 AND delivery_state = 'pending'",
            params![now.as_i64(), message_id.as_i64()],
        )?;
        tx.commit()?;

        let metadata: BTreeMap<String, String> = serde_json::from_str(&row.metadata_json)?;
        Ok(MessageRecord {
            id: MessageId::new(row.id)?,
            from_session: row_from,
            to_session: SessionId::parse(&row.to_session)?,
            thread_id: row.thread_id,
            body: row.body,
            metadata,
            status: revoked_status,
            created_at: TimestampMs::new(row.created_at)?,
        })
    }
}
