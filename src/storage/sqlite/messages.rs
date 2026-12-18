//! Message insert, idempotent deduplication, atomic FIFO drain, acknowledgment, and revocation SQL queries.

use std::collections::BTreeMap;

use rusqlite::{OptionalExtension, Row, TransactionBehavior, params};

use crate::core::{
    AckMessageInput, AckState, DeliveryState, DeliveryStatus, DomainError, IdempotencyKey,
    MessageBody, MessageHistoryQuery, MessageId, MessageRecord, RedeliveryPolicy, SendMessageInput,
    SessionId, TimestampMs, compute_ack_deadline, normalize_optional_text, validate_ack_note,
    validate_ack_parts, validate_ack_timeout_seconds, validate_ack_transition,
    validate_send_ack_lease,
};
use crate::storage::{StorageError, StoredMessage};

use super::SqliteStore;

fn decode_ack_timeout_seconds(raw: Option<i64>) -> Result<Option<u64>, DomainError> {
    let parsed = raw
        .map(|value| {
            u64::try_from(value).map_err(|_| DomainError::InvalidAckTimeout {
                reason: format!("stored ack_timeout_seconds must be non-negative (got {value})"),
            })
        })
        .transpose()?;
    validate_ack_timeout_seconds(parsed)
}

fn decode_delivery_attempts(raw: i64) -> Result<u32, DomainError> {
    if raw < 0 {
        return Err(DomainError::InvalidDeliveryState {
            value: format!("negative delivery_attempts ({raw})"),
        });
    }
    Ok(u32::try_from(raw).unwrap_or(u32::MAX))
}

struct RawPendingRow {
    id: i64,
    from_session: String,
    to_session: String,
    thread_id: Option<String>,
    idempotency_key: Option<String>,
    body: String,
    metadata_json: String,
    created_at: i64,
    ack_state: String,
    ack_updated_at_ms: Option<i64>,
    ack_note: Option<String>,
    require_ack: i64,
    ack_timeout_seconds: Option<i64>,
    delivery_attempts: i64,
}

impl RawPendingRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            from_session: row.get(1)?,
            to_session: row.get(2)?,
            thread_id: row.get(3)?,
            idempotency_key: row.get(4)?,
            body: row.get(5)?,
            metadata_json: row.get(6)?,
            created_at: row.get(7)?,
            ack_state: row.get(8)?,
            ack_updated_at_ms: row.get(9)?,
            ack_note: row.get(10)?,
            require_ack: row.get(11)?,
            ack_timeout_seconds: row.get(12)?,
            delivery_attempts: row.get(13)?,
        })
    }

    fn into_delivered_record(
        self,
        delivered_at: TimestampMs,
    ) -> Result<MessageRecord, StorageError> {
        let metadata: BTreeMap<String, String> = serde_json::from_str(&self.metadata_json)?;
        let ack_state = AckState::parse(&self.ack_state)?;
        let ack_updated_at_ms = self.ack_updated_at_ms.map(TimestampMs::new).transpose()?;
        let ack_note = validate_ack_parts(ack_state, ack_updated_at_ms, self.ack_note.as_deref())?;
        let require_ack = self.require_ack != 0;
        let ack_timeout_seconds = decode_ack_timeout_seconds(self.ack_timeout_seconds)?;
        let ack_deadline_at_ms =
            compute_ack_deadline(require_ack, ack_timeout_seconds, delivered_at);
        let delivery_attempts = decode_delivery_attempts(self.delivery_attempts)?.saturating_add(1);
        Ok(MessageRecord {
            id: MessageId::new(self.id)?,
            from_session: SessionId::parse(&self.from_session)?,
            to_session: SessionId::parse(&self.to_session)?,
            thread_id: self.thread_id,
            idempotency_key: self
                .idempotency_key
                .as_deref()
                .map(IdempotencyKey::parse)
                .transpose()?,
            body: self.body,
            metadata,
            status: DeliveryStatus::Delivered { at: delivered_at },
            created_at: TimestampMs::new(self.created_at)?,
            ack_state,
            ack_updated_at_ms,
            ack_note,
            require_ack,
            ack_timeout_seconds,
            ack_deadline_at_ms,
            delivery_attempts,
            ack_expired: false,
        })
    }
}

struct RawFullMessageRow {
    id: i64,
    from_session: String,
    to_session: String,
    thread_id: Option<String>,
    idempotency_key: Option<String>,
    body: String,
    metadata_json: String,
    delivery_state: String,
    created_at: i64,
    delivered_at: Option<i64>,
    revoked_at: Option<i64>,
    ack_state: String,
    ack_updated_at_ms: Option<i64>,
    ack_note: Option<String>,
    require_ack: i64,
    ack_timeout_seconds: Option<i64>,
    ack_deadline_at_ms: Option<i64>,
    delivery_attempts: i64,
}

impl RawFullMessageRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            from_session: row.get(1)?,
            to_session: row.get(2)?,
            thread_id: row.get(3)?,
            idempotency_key: row.get(4)?,
            body: row.get(5)?,
            metadata_json: row.get(6)?,
            delivery_state: row.get(7)?,
            created_at: row.get(8)?,
            delivered_at: row.get(9)?,
            revoked_at: row.get(10)?,
            ack_state: row.get(11)?,
            ack_updated_at_ms: row.get(12)?,
            ack_note: row.get(13)?,
            require_ack: row.get(14)?,
            ack_timeout_seconds: row.get(15)?,
            ack_deadline_at_ms: row.get(16)?,
            delivery_attempts: row.get(17)?,
        })
    }

    fn decode_status(&self) -> Result<DeliveryStatus, DomainError> {
        DeliveryStatus::from_parts(
            DeliveryState::parse(&self.delivery_state)?,
            self.delivered_at.map(TimestampMs::new).transpose()?,
            self.revoked_at.map(TimestampMs::new).transpose()?,
        )
    }

    fn into_record_with_status(
        self,
        from_session: SessionId,
        status: DeliveryStatus,
    ) -> Result<MessageRecord, StorageError> {
        let metadata: BTreeMap<String, String> = serde_json::from_str(&self.metadata_json)?;
        let ack_state = AckState::parse(&self.ack_state)?;
        let ack_updated_at_ms = self.ack_updated_at_ms.map(TimestampMs::new).transpose()?;
        let ack_note = validate_ack_parts(ack_state, ack_updated_at_ms, self.ack_note.as_deref())?;
        let require_ack = self.require_ack != 0;
        let ack_timeout_seconds = decode_ack_timeout_seconds(self.ack_timeout_seconds)?;
        let ack_deadline_at_ms = self.ack_deadline_at_ms.map(TimestampMs::new).transpose()?;
        let delivery_attempts = decode_delivery_attempts(self.delivery_attempts)?;
        Ok(MessageRecord {
            id: MessageId::new(self.id)?,
            from_session,
            to_session: SessionId::parse(&self.to_session)?,
            thread_id: self.thread_id,
            idempotency_key: self
                .idempotency_key
                .as_deref()
                .map(IdempotencyKey::parse)
                .transpose()?,
            body: self.body,
            metadata,
            status,
            created_at: TimestampMs::new(self.created_at)?,
            ack_state,
            ack_updated_at_ms,
            ack_note,
            require_ack,
            ack_timeout_seconds,
            ack_deadline_at_ms,
            delivery_attempts,
            ack_expired: false,
        })
    }

    fn into_record(self) -> Result<MessageRecord, StorageError> {
        let from_session = SessionId::parse(&self.from_session)?;
        let status = self.decode_status()?;
        self.into_record_with_status(from_session, status)
    }
}

pub(super) const SQL_LIST_HISTORY_CALLER_RECENT: &str = "
SELECT
    id, from_session, to_session, thread_id, idempotency_key,
    body, metadata_json, delivery_state, created_at_ms, delivered_at_ms, revoked_at_ms,
    ack_state, ack_updated_at_ms, ack_note,
    require_ack, ack_timeout_seconds, ack_deadline_at_ms, delivery_attempts
FROM (
    SELECT * FROM (
        SELECT
            id, from_session, to_session, thread_id, idempotency_key,
            body, metadata_json, delivery_state, created_at_ms, delivered_at_ms, revoked_at_ms,
            ack_state, ack_updated_at_ms, ack_note,
            require_ack, ack_timeout_seconds, ack_deadline_at_ms, delivery_attempts
        FROM messages
        WHERE from_session = ?1
          AND (?2 IS NULL OR thread_id = ?2)
        ORDER BY id DESC
        LIMIT ?3
    )
    UNION
    SELECT * FROM (
        SELECT
            id, from_session, to_session, thread_id, idempotency_key,
            body, metadata_json, delivery_state, created_at_ms, delivered_at_ms, revoked_at_ms,
            ack_state, ack_updated_at_ms, ack_note,
            require_ack, ack_timeout_seconds, ack_deadline_at_ms, delivery_attempts
        FROM messages
        WHERE to_session = ?1
          AND (?2 IS NULL OR thread_id = ?2)
        ORDER BY id DESC
        LIMIT ?3
    )
    ORDER BY id DESC
    LIMIT ?3
)
ORDER BY id ASC";

pub(super) const SQL_LIST_HISTORY_CALLER_SINCE: &str = "
SELECT * FROM (
    SELECT
        id, from_session, to_session, thread_id, idempotency_key,
        body, metadata_json, delivery_state, created_at_ms, delivered_at_ms, revoked_at_ms,
        ack_state, ack_updated_at_ms, ack_note,
        require_ack, ack_timeout_seconds, ack_deadline_at_ms, delivery_attempts
    FROM messages
    WHERE from_session = ?1
      AND id > ?2
      AND (?3 IS NULL OR thread_id = ?3)
    ORDER BY id ASC
    LIMIT ?4
)
UNION
SELECT * FROM (
    SELECT
        id, from_session, to_session, thread_id, idempotency_key,
        body, metadata_json, delivery_state, created_at_ms, delivered_at_ms, revoked_at_ms,
        ack_state, ack_updated_at_ms, ack_note,
        require_ack, ack_timeout_seconds, ack_deadline_at_ms, delivery_attempts
    FROM messages
    WHERE to_session = ?1
      AND id > ?2
      AND (?3 IS NULL OR thread_id = ?3)
    ORDER BY id ASC
    LIMIT ?4
)
ORDER BY id ASC
LIMIT ?4";

pub(super) const SQL_LIST_HISTORY_PEER_RECENT: &str = "
SELECT
    id, from_session, to_session, thread_id, idempotency_key,
    body, metadata_json, delivery_state, created_at_ms, delivered_at_ms, revoked_at_ms,
    ack_state, ack_updated_at_ms, ack_note,
    require_ack, ack_timeout_seconds, ack_deadline_at_ms, delivery_attempts
FROM (
    SELECT * FROM (
        SELECT
            id, from_session, to_session, thread_id, idempotency_key,
            body, metadata_json, delivery_state, created_at_ms, delivered_at_ms, revoked_at_ms,
            ack_state, ack_updated_at_ms, ack_note,
            require_ack, ack_timeout_seconds, ack_deadline_at_ms, delivery_attempts
        FROM messages
        WHERE from_session = ?1
          AND to_session = ?2
          AND (?3 IS NULL OR thread_id = ?3)
        ORDER BY id DESC
        LIMIT ?4
    )
    UNION
    SELECT * FROM (
        SELECT
            id, from_session, to_session, thread_id, idempotency_key,
            body, metadata_json, delivery_state, created_at_ms, delivered_at_ms, revoked_at_ms,
            ack_state, ack_updated_at_ms, ack_note,
            require_ack, ack_timeout_seconds, ack_deadline_at_ms, delivery_attempts
        FROM messages
        WHERE from_session = ?2
          AND to_session = ?1
          AND (?3 IS NULL OR thread_id = ?3)
        ORDER BY id DESC
        LIMIT ?4
    )
    ORDER BY id DESC
    LIMIT ?4
)
ORDER BY id ASC";

pub(super) const SQL_LIST_HISTORY_PEER_SINCE: &str = "
SELECT * FROM (
    SELECT
        id, from_session, to_session, thread_id, idempotency_key,
        body, metadata_json, delivery_state, created_at_ms, delivered_at_ms, revoked_at_ms,
        ack_state, ack_updated_at_ms, ack_note,
        require_ack, ack_timeout_seconds, ack_deadline_at_ms, delivery_attempts
    FROM messages
    WHERE from_session = ?1
      AND to_session = ?2
      AND id > ?3
      AND (?4 IS NULL OR thread_id = ?4)
    ORDER BY id ASC
    LIMIT ?5
)
UNION
SELECT * FROM (
    SELECT
        id, from_session, to_session, thread_id, idempotency_key,
        body, metadata_json, delivery_state, created_at_ms, delivered_at_ms, revoked_at_ms,
        ack_state, ack_updated_at_ms, ack_note,
        require_ack, ack_timeout_seconds, ack_deadline_at_ms, delivery_attempts
    FROM messages
    WHERE from_session = ?2
      AND to_session = ?1
      AND id > ?3
      AND (?4 IS NULL OR thread_id = ?4)
    ORDER BY id ASC
    LIMIT ?5
)
ORDER BY id ASC
LIMIT ?5";

impl SqliteStore {
    pub(super) fn list_messages_sql(
        &self,
        query: &MessageHistoryQuery,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        let limit = query.effective_limit();
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let thread = query.normalized_thread_id();
        let caller = query.caller_session.as_str();

        let rows: Vec<RawFullMessageRow> = match (&query.peer, query.since_id) {
            (None, None) => {
                let mut stmt = self.conn.prepare(SQL_LIST_HISTORY_CALLER_RECENT)?;
                let mapped = stmt.query_map(
                    params![caller, thread.as_deref(), limit_i64],
                    RawFullMessageRow::from_row,
                )?;
                mapped.collect::<Result<Vec<_>, _>>()?
            }
            (None, Some(since_id)) => {
                let mut stmt = self.conn.prepare(SQL_LIST_HISTORY_CALLER_SINCE)?;
                let mapped = stmt.query_map(
                    params![caller, since_id.as_i64(), thread.as_deref(), limit_i64],
                    RawFullMessageRow::from_row,
                )?;
                mapped.collect::<Result<Vec<_>, _>>()?
            }
            (Some(peer), None) => {
                let mut stmt = self.conn.prepare(SQL_LIST_HISTORY_PEER_RECENT)?;
                let mapped = stmt.query_map(
                    params![caller, peer.as_str(), thread.as_deref(), limit_i64],
                    RawFullMessageRow::from_row,
                )?;
                mapped.collect::<Result<Vec<_>, _>>()?
            }
            (Some(peer), Some(since_id)) => {
                let mut stmt = self.conn.prepare(SQL_LIST_HISTORY_PEER_SINCE)?;
                let mapped = stmt.query_map(
                    params![
                        caller,
                        peer.as_str(),
                        since_id.as_i64(),
                        thread.as_deref(),
                        limit_i64
                    ],
                    RawFullMessageRow::from_row,
                )?;
                mapped.collect::<Result<Vec<_>, _>>()?
            }
        };

        rows.into_iter()
            .map(RawFullMessageRow::into_record)
            .collect()
    }

    pub(super) fn send_message_sql(
        &mut self,
        input: SendMessageInput,
    ) -> Result<StoredMessage, StorageError> {
        let body = MessageBody::parse(&input.body)?;
        let thread_id = normalize_optional_text(input.thread_id.as_deref());
        let ack_timeout_seconds =
            validate_send_ack_lease(input.require_ack, input.ack_timeout_seconds)?;
        let ack_timeout_sql =
            ack_timeout_seconds.map(|secs| i64::try_from(secs).unwrap_or(i64::MAX));
        let metadata_json = serde_json::to_string(&input.metadata)?;

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        if let Some(ref key) = input.idempotency_key
            && let Some(existing_row) = tx
                .query_row(
                    "SELECT
                        id,
                        from_session,
                        to_session,
                        thread_id,
                        idempotency_key,
                        body,
                        metadata_json,
                        delivery_state,
                        created_at_ms,
                        delivered_at_ms,
                        revoked_at_ms,
                        ack_state,
                        ack_updated_at_ms,
                        ack_note,
                        require_ack,
                        ack_timeout_seconds,
                        ack_deadline_at_ms,
                        delivery_attempts
                     FROM messages
                     WHERE from_session = ?1 AND idempotency_key = ?2
                     LIMIT 1",
                    params![input.from_session.as_str(), key.as_str()],
                    RawFullMessageRow::from_row,
                )
                .optional()?
        {
            let existing = existing_row.into_record()?;
            if existing.matches_idempotent_send(
                &input.to_session,
                &body,
                thread_id.as_deref(),
                input.require_ack,
                ack_timeout_seconds,
            ) {
                return Ok(StoredMessage {
                    message: existing,
                    deduplicated: true,
                });
            }
            return Err(StorageError::Domain(DomainError::IdempotencyConflict {
                idempotency_key: key.clone(),
                existing_message_id: existing.id,
            }));
        }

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
                idempotency_key,
                body,
                metadata_json,
                delivery_state,
                created_at_ms,
                delivered_at_ms,
                require_ack,
                ack_timeout_seconds,
                ack_deadline_at_ms,
                delivery_attempts
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', ?7, NULL, ?8, ?9, NULL, 0)",
            params![
                input.from_session.as_str(),
                input.to_session.as_str(),
                thread_id.as_deref(),
                input.idempotency_key.as_ref().map(IdempotencyKey::as_str),
                body.as_str(),
                &metadata_json,
                input.now.as_i64(),
                i64::from(input.require_ack),
                ack_timeout_sql,
            ],
        )?;

        let row_id = tx.last_insert_rowid();
        tx.commit()?;

        Ok(StoredMessage {
            message: MessageRecord {
                id: MessageId::new(row_id)?,
                from_session: input.from_session,
                to_session: input.to_session,
                thread_id,
                idempotency_key: input.idempotency_key,
                body: body.into_inner(),
                metadata: input.metadata,
                status: DeliveryStatus::Pending,
                created_at: input.now,
                ack_state: AckState::Unacked,
                ack_updated_at_ms: None,
                ack_note: None,
                require_ack: input.require_ack,
                ack_timeout_seconds,
                ack_deadline_at_ms: None,
                delivery_attempts: 0,
                ack_expired: false,
            },
            deduplicated: false,
        })
    }

    pub(super) fn drain_unread_sql(
        &mut self,
        session_id: &SessionId,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        if redelivery.redeliver_on_ack_timeout && redelivery.max_delivery_attempts > 0 {
            tx.execute(
                "UPDATE messages
                 SET delivery_state = 'pending',
                     delivered_at_ms = NULL,
                     ack_deadline_at_ms = NULL
                 WHERE to_session = ?1
                   AND delivery_state = 'delivered'
                   AND require_ack = 1
                   AND ack_state = 'unacked'
                   AND ack_deadline_at_ms IS NOT NULL
                   AND ack_deadline_at_ms <= ?2
                   AND delivery_attempts < ?3",
                params![
                    session_id.as_str(),
                    now.as_i64(),
                    i64::from(redelivery.max_delivery_attempts),
                ],
            )?;
        }

        let pending_rows: Vec<RawPendingRow> = {
            let mut stmt = tx.prepare(
                "SELECT
                    id,
                    from_session,
                    to_session,
                    thread_id,
                    idempotency_key,
                    body,
                    metadata_json,
                    created_at_ms,
                    ack_state,
                    ack_updated_at_ms,
                    ack_note,
                    require_ack,
                    ack_timeout_seconds,
                    delivery_attempts
                 FROM messages
                 WHERE to_session = ?1 AND delivery_state = 'pending'
                 ORDER BY id ASC",
            )?;
            let mapped = stmt.query_map(params![session_id.as_str()], RawPendingRow::from_row)?;
            mapped.collect::<Result<Vec<_>, _>>()?
        };

        let delivered: Vec<MessageRecord> = pending_rows
            .into_iter()
            .map(|row| row.into_delivered_record(now))
            .collect::<Result<Vec<_>, _>>()?;

        if !delivered.is_empty() {
            let mut update = tx.prepare(
                "UPDATE messages
                 SET delivery_state = 'delivered',
                     delivered_at_ms = ?1,
                     ack_deadline_at_ms = ?2,
                     delivery_attempts = ?3
                 WHERE id = ?4 AND delivery_state = 'pending'",
            )?;
            for msg in &delivered {
                update.execute(params![
                    now.as_i64(),
                    msg.ack_deadline_at_ms.map(TimestampMs::as_i64),
                    i64::from(msg.delivery_attempts),
                    msg.id.as_i64(),
                ])?;
            }
        }

        tx.execute(
            "UPDATE sessions
             SET last_seen_at_ms = MAX(last_seen_at_ms, ?1),
                 exited_at_ms = NULL
             WHERE session_id = ?2",
            params![now.as_i64(), session_id.as_str()],
        )?;

        tx.commit()?;

        Ok(delivered)
    }

    pub(super) fn drain_matching_reply_sql(
        &mut self,
        to_session: &SessionId,
        from_session: &SessionId,
        thread_id: Option<&str>,
        since: TimestampMs,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
    ) -> Result<Option<MessageRecord>, StorageError> {
        let expected_thread = normalize_optional_text(thread_id);
        let redeliver_flag =
            i64::from(redelivery.redeliver_on_ack_timeout && redelivery.max_delivery_attempts > 0);
        let max_attempts = i64::from(redelivery.max_delivery_attempts);

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let matched_row: Option<RawPendingRow> = tx
            .query_row(
                "SELECT
                    id,
                    from_session,
                    to_session,
                    thread_id,
                    idempotency_key,
                    body,
                    metadata_json,
                    created_at_ms,
                    ack_state,
                    ack_updated_at_ms,
                    ack_note,
                    require_ack,
                    ack_timeout_seconds,
                    delivery_attempts
                 FROM messages
                 WHERE to_session = ?1
                   AND from_session = ?2
                   AND created_at_ms >= ?3
                   AND (?4 IS NULL OR thread_id = ?4)
                   AND (
                       delivery_state = 'pending'
                       OR (
                           ?5 != 0
                           AND delivery_state = 'delivered'
                           AND require_ack = 1
                           AND ack_state = 'unacked'
                           AND ack_deadline_at_ms IS NOT NULL
                           AND ack_deadline_at_ms <= ?6
                           AND delivery_attempts < ?7
                       )
                   )
                 ORDER BY id ASC
                 LIMIT 1",
                params![
                    to_session.as_str(),
                    from_session.as_str(),
                    since.as_i64(),
                    expected_thread.as_deref(),
                    redeliver_flag,
                    now.as_i64(),
                    max_attempts,
                ],
                RawPendingRow::from_row,
            )
            .optional()?;

        let delivered = matched_row
            .map(|row| row.into_delivered_record(now))
            .transpose()?;

        if let Some(ref msg) = delivered {
            tx.execute(
                "UPDATE messages
                 SET delivery_state = 'delivered',
                     delivered_at_ms = ?1,
                     ack_deadline_at_ms = ?2,
                     delivery_attempts = ?3
                 WHERE id = ?4",
                params![
                    now.as_i64(),
                    msg.ack_deadline_at_ms.map(TimestampMs::as_i64),
                    i64::from(msg.delivery_attempts),
                    msg.id.as_i64(),
                ],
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

        Ok(delivered)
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

        let row = tx
            .query_row(
                "SELECT
                    id,
                    from_session,
                    to_session,
                    thread_id,
                    idempotency_key,
                    body,
                    metadata_json,
                    delivery_state,
                    created_at_ms,
                    delivered_at_ms,
                    revoked_at_ms,
                    ack_state,
                    ack_updated_at_ms,
                    ack_note,
                    require_ack,
                    ack_timeout_seconds,
                    ack_deadline_at_ms,
                    delivery_attempts
                 FROM messages
                 WHERE id = ?1",
                params![message_id.as_i64()],
                RawFullMessageRow::from_row,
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

        let current_status = row.decode_status()?;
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

        row.into_record_with_status(row_from, revoked_status)
    }

    pub(super) fn get_message_sql(
        &self,
        caller_session: &SessionId,
        message_id: MessageId,
    ) -> Result<MessageRecord, StorageError> {
        let row = self
            .conn
            .query_row(
                "SELECT
                    id,
                    from_session,
                    to_session,
                    thread_id,
                    idempotency_key,
                    body,
                    metadata_json,
                    delivery_state,
                    created_at_ms,
                    delivered_at_ms,
                    revoked_at_ms,
                    ack_state,
                    ack_updated_at_ms,
                    ack_note,
                    require_ack,
                    ack_timeout_seconds,
                    ack_deadline_at_ms,
                    delivery_attempts
                 FROM messages
                 WHERE id = ?1",
                params![message_id.as_i64()],
                RawFullMessageRow::from_row,
            )
            .optional()?;

        let Some(row) = row else {
            return Err(StorageError::Domain(DomainError::UnknownMessage {
                message_id,
            }));
        };

        let record = row.into_record()?;
        if record.from_session != *caller_session && record.to_session != *caller_session {
            return Err(StorageError::Domain(DomainError::UnauthorizedSession {
                session_id: caller_session.clone(),
            }));
        }
        Ok(record)
    }

    pub(super) fn ack_message_sql(
        &mut self,
        input: AckMessageInput,
    ) -> Result<MessageRecord, StorageError> {
        let ack_note = validate_ack_note(input.note.as_deref())?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let row = tx
            .query_row(
                "SELECT
                    id,
                    from_session,
                    to_session,
                    thread_id,
                    idempotency_key,
                    body,
                    metadata_json,
                    delivery_state,
                    created_at_ms,
                    delivered_at_ms,
                    revoked_at_ms,
                    ack_state,
                    ack_updated_at_ms,
                    ack_note,
                    require_ack,
                    ack_timeout_seconds,
                    ack_deadline_at_ms,
                    delivery_attempts
                 FROM messages
                 WHERE id = ?1",
                params![input.message_id.as_i64()],
                RawFullMessageRow::from_row,
            )
            .optional()?;

        let Some(row) = row else {
            return Err(StorageError::Domain(DomainError::UnknownMessage {
                message_id: input.message_id,
            }));
        };

        let record = row.into_record()?;
        if record.to_session != input.caller_session {
            return Err(StorageError::Domain(DomainError::UnauthorizedAck {
                message_id: input.message_id,
                session_id: input.caller_session,
            }));
        }

        let next_ack_state = validate_ack_transition(
            record.status.state(),
            record.ack_state,
            input.status,
            input.message_id,
        )?;

        tx.execute(
            "UPDATE messages
             SET ack_state = ?1, ack_updated_at_ms = ?2, ack_note = ?3
             WHERE id = ?4",
            params![
                next_ack_state.as_str(),
                input.now.as_i64(),
                ack_note.as_deref(),
                input.message_id.as_i64(),
            ],
        )?;
        tx.commit()?;

        Ok(MessageRecord {
            ack_state: next_ack_state,
            ack_updated_at_ms: Some(input.now),
            ack_note,
            ..record
        })
    }
}
