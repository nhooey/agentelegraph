//! Message insert, idempotent deduplication, atomic FIFO drain, acknowledgment, and revocation SQL queries.

use std::collections::BTreeMap;

use rusqlite::{OptionalExtension, Row, TransactionBehavior, params};

use crate::core::{
    AckMessageInput, AckState, ActivityQuery, ActivitySnapshot, AlertDecision, AlertSweepKind,
    AlertSweepOutcome, ConversationActivityRow, DeliveryState, DeliveryStatus, DomainError,
    IdempotencyKey, MessageBody, MessageHistoryQuery, MessageId, MessageRecord, RedeliveryPolicy,
    SendMessageInput, SessionId, SuppressedAlert, TimestampMs, WaitingRequestRow,
    classify_live_session_status, classify_stored_recipient_status, decide_unread_alert,
    elapsed_ms_since, is_ack_lease_expired, next_ack_deadline_on_ack, normalize_optional_text,
    validate_ack_note, validate_ack_parts, validate_ack_timeout_seconds, validate_ack_transition,
    validate_send_ack_lease,
};
use crate::storage::{AlertSweepContext, StorageError, StoredMessage};

use super::SqliteStore;
use super::sessions::get_session_in_conn;

pub(super) fn decode_ack_timeout_seconds(raw: Option<i64>) -> Result<Option<u64>, DomainError> {
    let parsed = raw
        .map(|value| {
            u64::try_from(value).map_err(|_| DomainError::InvalidAckTimeout {
                reason: format!("stored ack_timeout_seconds must be non-negative (got {value})"),
            })
        })
        .transpose()?;
    validate_ack_timeout_seconds(parsed)
}

pub(super) fn decode_delivery_attempts(raw: i64) -> Result<u32, DomainError> {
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
    unread_alert_at_ms: Option<i64>,
    unread_alert_sent_at_ms: Option<i64>,
    ack_expiry_alert_sent_at_ms: Option<i64>,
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
            unread_alert_at_ms: row.get(14)?,
            unread_alert_sent_at_ms: row.get(15)?,
            ack_expiry_alert_sent_at_ms: row.get(16)?,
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
        let ack_deadline_at_ms = next_ack_deadline_on_ack(
            DeliveryState::Delivered,
            require_ack,
            ack_timeout_seconds,
            ack_state,
            delivered_at,
        );
        let delivery_attempts = decode_delivery_attempts(self.delivery_attempts)?.saturating_add(1);
        let unread_alert_at = self.unread_alert_at_ms.map(TimestampMs::new).transpose()?;
        let unread_alert_sent_at = self
            .unread_alert_sent_at_ms
            .map(TimestampMs::new)
            .transpose()?;
        let ack_expiry_alert_sent_at = self
            .ack_expiry_alert_sent_at_ms
            .map(TimestampMs::new)
            .transpose()?;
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
            unread_alert_at,
            unread_alert_sent_at,
            ack_expiry_alert_sent_at,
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
    unread_alert_at_ms: Option<i64>,
    unread_alert_sent_at_ms: Option<i64>,
    ack_expiry_alert_sent_at_ms: Option<i64>,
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
            unread_alert_at_ms: row.get(18)?,
            unread_alert_sent_at_ms: row.get(19)?,
            ack_expiry_alert_sent_at_ms: row.get(20)?,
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
        let unread_alert_at = self.unread_alert_at_ms.map(TimestampMs::new).transpose()?;
        let unread_alert_sent_at = self
            .unread_alert_sent_at_ms
            .map(TimestampMs::new)
            .transpose()?;
        let ack_expiry_alert_sent_at = self
            .ack_expiry_alert_sent_at_ms
            .map(TimestampMs::new)
            .transpose()?;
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
            unread_alert_at,
            unread_alert_sent_at,
            ack_expiry_alert_sent_at,
        })
    }

    fn into_record(self) -> Result<MessageRecord, StorageError> {
        let from_session = SessionId::parse(&self.from_session)?;
        let status = self.decode_status()?;
        self.into_record_with_status(from_session, status)
    }
}

pub(super) const SQL_REQUEUE_EXPIRED_PRE_START_LEASES: &str = "
UPDATE messages
SET delivery_state = 'pending',
    delivered_at_ms = NULL,
    ack_state = 'unacked',
    ack_updated_at_ms = NULL,
    ack_note = NULL,
    ack_deadline_at_ms = NULL,
    ack_expiry_alert_sent_at_ms = NULL
WHERE to_session = ?1
  AND delivery_state = 'delivered'
  AND require_ack = 1
  AND ack_state IN ('unacked', 'accepted')
  AND ack_deadline_at_ms IS NOT NULL
  AND ack_deadline_at_ms <= ?2
  AND delivery_attempts < ?3";

pub(super) const SQL_SELECT_DUE_UNREAD_ALERTS: &str = "
SELECT
    id, from_session, to_session, thread_id, idempotency_key,
    body, metadata_json, delivery_state, created_at_ms, delivered_at_ms, revoked_at_ms,
    ack_state, ack_updated_at_ms, ack_note,
    require_ack, ack_timeout_seconds, ack_deadline_at_ms, delivery_attempts,
    unread_alert_at_ms, unread_alert_sent_at_ms, ack_expiry_alert_sent_at_ms
FROM messages
WHERE delivery_state = 'pending'
  AND unread_alert_at_ms IS NOT NULL
  AND unread_alert_at_ms <= ?1
  AND unread_alert_sent_at_ms IS NULL
ORDER BY unread_alert_at_ms ASC, id ASC
LIMIT ?2";

pub(super) const SQL_SELECT_DUE_ACK_EXPIRY_ALERTS: &str = "
SELECT
    id, from_session, to_session, thread_id, idempotency_key,
    body, metadata_json, delivery_state, created_at_ms, delivered_at_ms, revoked_at_ms,
    ack_state, ack_updated_at_ms, ack_note,
    require_ack, ack_timeout_seconds, ack_deadline_at_ms, delivery_attempts,
    unread_alert_at_ms, unread_alert_sent_at_ms, ack_expiry_alert_sent_at_ms
FROM messages
WHERE delivery_state = 'delivered'
  AND require_ack = 1
  AND ack_state = 'started'
  AND ack_deadline_at_ms IS NOT NULL
  AND ack_deadline_at_ms <= ?1
  AND ack_expiry_alert_sent_at_ms IS NULL
ORDER BY ack_deadline_at_ms ASC, id ASC
LIMIT ?2";

pub(super) const SQL_LIST_HISTORY_CALLER_RECENT: &str = "
SELECT
    id, from_session, to_session, thread_id, idempotency_key,
    body, metadata_json, delivery_state, created_at_ms, delivered_at_ms, revoked_at_ms,
    ack_state, ack_updated_at_ms, ack_note,
    require_ack, ack_timeout_seconds, ack_deadline_at_ms, delivery_attempts,
    unread_alert_at_ms, unread_alert_sent_at_ms, ack_expiry_alert_sent_at_ms
FROM (
    SELECT * FROM (
        SELECT
            id, from_session, to_session, thread_id, idempotency_key,
            body, metadata_json, delivery_state, created_at_ms, delivered_at_ms, revoked_at_ms,
            ack_state, ack_updated_at_ms, ack_note,
            require_ack, ack_timeout_seconds, ack_deadline_at_ms, delivery_attempts,
            unread_alert_at_ms, unread_alert_sent_at_ms, ack_expiry_alert_sent_at_ms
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
            require_ack, ack_timeout_seconds, ack_deadline_at_ms, delivery_attempts,
            unread_alert_at_ms, unread_alert_sent_at_ms, ack_expiry_alert_sent_at_ms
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
        require_ack, ack_timeout_seconds, ack_deadline_at_ms, delivery_attempts,
        unread_alert_at_ms, unread_alert_sent_at_ms, ack_expiry_alert_sent_at_ms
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
        require_ack, ack_timeout_seconds, ack_deadline_at_ms, delivery_attempts,
        unread_alert_at_ms, unread_alert_sent_at_ms, ack_expiry_alert_sent_at_ms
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
    require_ack, ack_timeout_seconds, ack_deadline_at_ms, delivery_attempts,
    unread_alert_at_ms, unread_alert_sent_at_ms, ack_expiry_alert_sent_at_ms
FROM (
    SELECT * FROM (
        SELECT
            id, from_session, to_session, thread_id, idempotency_key,
            body, metadata_json, delivery_state, created_at_ms, delivered_at_ms, revoked_at_ms,
            ack_state, ack_updated_at_ms, ack_note,
            require_ack, ack_timeout_seconds, ack_deadline_at_ms, delivery_attempts,
            unread_alert_at_ms, unread_alert_sent_at_ms, ack_expiry_alert_sent_at_ms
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
            require_ack, ack_timeout_seconds, ack_deadline_at_ms, delivery_attempts,
            unread_alert_at_ms, unread_alert_sent_at_ms, ack_expiry_alert_sent_at_ms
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
        require_ack, ack_timeout_seconds, ack_deadline_at_ms, delivery_attempts,
        unread_alert_at_ms, unread_alert_sent_at_ms, ack_expiry_alert_sent_at_ms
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
        require_ack, ack_timeout_seconds, ack_deadline_at_ms, delivery_attempts,
        unread_alert_at_ms, unread_alert_sent_at_ms, ack_expiry_alert_sent_at_ms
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

struct RawConversationActivityRow {
    from_session: String,
    to_session: String,
    thread_id: Option<String>,
    message_count: i64,
    latest_status: String,
    last_activity_at_ms: i64,
}

impl RawConversationActivityRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            from_session: row.get(0)?,
            to_session: row.get(1)?,
            thread_id: row.get(2)?,
            message_count: row.get(3)?,
            latest_status: row.get(4)?,
            last_activity_at_ms: row.get(5)?,
        })
    }

    fn into_row(self, now: TimestampMs) -> Result<ConversationActivityRow, StorageError> {
        let last_activity_at = TimestampMs::new(self.last_activity_at_ms)?;
        let message_count = usize::try_from(self.message_count.max(0)).unwrap_or(usize::MAX);
        Ok(ConversationActivityRow {
            from_session: SessionId::parse(&self.from_session)?,
            to_session: SessionId::parse(&self.to_session)?,
            thread_id: self.thread_id,
            message_count,
            latest_status: DeliveryState::parse(&self.latest_status)?,
            last_activity_at,
            idle_ms: elapsed_ms_since(now, last_activity_at),
        })
    }
}

struct RawWaitingRequestRow {
    id: i64,
    from_session: String,
    to_session: String,
    thread_id: Option<String>,
    delivery_state: String,
    ack_state: String,
    require_ack: i64,
    ack_deadline_at_ms: Option<i64>,
    delivery_attempts: i64,
    created_at_ms: i64,
    recipient_last_seen_at_ms: Option<i64>,
    recipient_exited_at_ms: Option<i64>,
}

impl RawWaitingRequestRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            from_session: row.get(1)?,
            to_session: row.get(2)?,
            thread_id: row.get(3)?,
            delivery_state: row.get(4)?,
            ack_state: row.get(5)?,
            require_ack: row.get(6)?,
            ack_deadline_at_ms: row.get(7)?,
            delivery_attempts: row.get(8)?,
            created_at_ms: row.get(9)?,
            recipient_last_seen_at_ms: row.get(10)?,
            recipient_exited_at_ms: row.get(11)?,
        })
    }

    fn into_row(
        self,
        now: TimestampMs,
        session_ttl_seconds: u64,
    ) -> Result<WaitingRequestRow, StorageError> {
        let delivery_state = DeliveryState::parse(&self.delivery_state)?;
        let ack_state = AckState::parse(&self.ack_state)?;
        let require_ack = self.require_ack != 0;
        let ack_deadline_at_ms = self.ack_deadline_at_ms.map(TimestampMs::new).transpose()?;
        let delivery_attempts = decode_delivery_attempts(self.delivery_attempts)?;
        let created_at = TimestampMs::new(self.created_at_ms)?;
        let recipient_last_seen = self
            .recipient_last_seen_at_ms
            .map(TimestampMs::new)
            .transpose()?;
        let recipient_exited = self
            .recipient_exited_at_ms
            .map(TimestampMs::new)
            .transpose()?;
        let recipient_status = classify_stored_recipient_status(
            recipient_last_seen,
            recipient_exited,
            now,
            session_ttl_seconds,
        );
        Ok(WaitingRequestRow {
            message_id: MessageId::new(self.id)?,
            from_session: SessionId::parse(&self.from_session)?,
            to_session: SessionId::parse(&self.to_session)?,
            thread_id: self.thread_id,
            delivery_state,
            ack_state,
            ack_expired: is_ack_lease_expired(
                delivery_state,
                require_ack,
                ack_state,
                ack_deadline_at_ms,
                now,
            ),
            delivery_attempts,
            waiting_ms: elapsed_ms_since(now, created_at),
            recipient_status,
        })
    }
}

const SQL_ACTIVITY_CONVERSATIONS: &str = "
WITH windowed AS (
    SELECT
        id,
        from_session,
        to_session,
        thread_id,
        delivery_state,
        MAX(
            created_at_ms,
            COALESCE(delivered_at_ms, 0),
            COALESCE(revoked_at_ms, 0),
            COALESCE(ack_updated_at_ms, 0)
        ) AS activity_at_ms
    FROM messages
    WHERE MAX(
        created_at_ms,
        COALESCE(delivered_at_ms, 0),
        COALESCE(revoked_at_ms, 0),
        COALESCE(ack_updated_at_ms, 0)
    ) >= ?1
),
ranked AS (
    SELECT
        from_session,
        to_session,
        thread_id,
        delivery_state,
        activity_at_ms,
        COUNT(*) OVER (PARTITION BY from_session, to_session, thread_id) AS message_count,
        ROW_NUMBER() OVER (
            PARTITION BY from_session, to_session, thread_id
            ORDER BY activity_at_ms DESC, id DESC
        ) AS rn
    FROM windowed
)
SELECT
    from_session,
    to_session,
    thread_id,
    message_count,
    delivery_state,
    activity_at_ms
FROM ranked
WHERE rn = 1
ORDER BY activity_at_ms DESC, from_session ASC, to_session ASC, thread_id ASC
LIMIT ?2";

const SQL_ACTIVITY_WAITING: &str = "
SELECT
    m.id,
    m.from_session,
    m.to_session,
    m.thread_id,
    m.delivery_state,
    m.ack_state,
    m.require_ack,
    m.ack_deadline_at_ms,
    m.delivery_attempts,
    m.created_at_ms,
    s.last_seen_at_ms,
    s.exited_at_ms
FROM messages m
LEFT JOIN sessions s ON s.session_id = m.to_session
WHERE (
    m.delivery_state = 'pending'
    OR (
        m.delivery_state = 'delivered'
        AND m.ack_state NOT IN ('finished', 'failed')
        AND (
            m.require_ack = 1
            OR (
                m.thread_id IS NOT NULL
                AND NOT EXISTS (
                    SELECT 1
                    FROM messages r
                    WHERE r.from_session = m.to_session
                      AND r.to_session = m.from_session
                      AND r.thread_id = m.thread_id
                      AND r.delivery_state != 'revoked'
                      AND r.id > m.id
                      AND r.created_at_ms >= m.created_at_ms
                )
            )
        )
    )
)
ORDER BY MAX(0, ?1 - m.created_at_ms) DESC, m.id ASC
LIMIT ?2";

impl SqliteStore {
    pub(super) fn activity_snapshot_sql(
        &self,
        query: &ActivityQuery,
        now: TimestampMs,
        session_ttl_seconds: u64,
    ) -> Result<ActivitySnapshot, StorageError> {
        let limit = query.effective_limit();
        if limit == 0 {
            return Ok(ActivitySnapshot {
                generated_at: now,
                window_seconds: query.window_seconds,
                waiting_only: query.waiting_only,
                conversations: Vec::new(),
                waiting_requests: Vec::new(),
            });
        }
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);

        let conversations = if query.waiting_only {
            Vec::new()
        } else {
            let cutoff = query.cutoff(now);
            let mut stmt = self.conn.prepare(SQL_ACTIVITY_CONVERSATIONS)?;
            let mapped = stmt.query_map(
                params![cutoff.as_i64(), limit_i64],
                RawConversationActivityRow::from_row,
            )?;
            let raw_rows = mapped.collect::<Result<Vec<_>, _>>()?;
            raw_rows
                .into_iter()
                .map(|row| row.into_row(now))
                .collect::<Result<Vec<_>, _>>()?
        };

        let waiting_requests = {
            let mut stmt = self.conn.prepare(SQL_ACTIVITY_WAITING)?;
            let mapped = stmt.query_map(
                params![now.as_i64(), limit_i64],
                RawWaitingRequestRow::from_row,
            )?;
            let raw_rows = mapped.collect::<Result<Vec<_>, _>>()?;
            raw_rows
                .into_iter()
                .map(|row| row.into_row(now, session_ttl_seconds))
                .collect::<Result<Vec<_>, _>>()?
        };

        Ok(ActivitySnapshot {
            generated_at: now,
            window_seconds: query.window_seconds,
            waiting_only: query.waiting_only,
            conversations,
            waiting_requests,
        })
    }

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
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let stored = insert_message_in_tx(&tx, input)?;
        tx.commit()?;
        Ok(stored)
    }

    pub(super) fn send_messages_batch_sql(
        &mut self,
        inputs: Vec<SendMessageInput>,
    ) -> Result<Vec<StoredMessage>, StorageError> {
        if inputs.is_empty() {
            return Ok(Vec::new());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut stored = Vec::with_capacity(inputs.len());
        for input in inputs {
            stored.push(insert_message_in_tx(&tx, input)?);
        }
        tx.commit()?;
        Ok(stored)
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
                SQL_REQUEUE_EXPIRED_PRE_START_LEASES,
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
                    delivery_attempts,
                    unread_alert_at_ms,
                    unread_alert_sent_at_ms,
                    ack_expiry_alert_sent_at_ms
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

        touch_session_activity_in_tx(&tx, session_id, now)?;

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

        let matched_row: Option<RawFullMessageRow> = tx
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
                    delivery_attempts,
                    unread_alert_at_ms,
                    unread_alert_sent_at_ms,
                    ack_expiry_alert_sent_at_ms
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
                           AND ack_state IN ('unacked', 'accepted')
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
                RawFullMessageRow::from_row,
            )
            .optional()?;

        let delivered = matched_row
            .map(|row| -> Result<MessageRecord, StorageError> {
                let record = row.into_record()?;
                let pending = if record.status.is_pending() {
                    record
                } else {
                    record.requeue_expired().map_err(|state| {
                        StorageError::Domain(DomainError::InvalidDeliveryState {
                            value: state.as_str().to_owned(),
                        })
                    })?
                };
                pending.deliver(now).map_err(|state| {
                    StorageError::Domain(DomainError::InvalidDeliveryState {
                        value: state.as_str().to_owned(),
                    })
                })
            })
            .transpose()?;

        if let Some(ref msg) = delivered {
            tx.execute(
                "UPDATE messages
                 SET delivery_state = 'delivered',
                     delivered_at_ms = ?1,
                     ack_state = ?2,
                     ack_updated_at_ms = ?3,
                     ack_note = ?4,
                     ack_deadline_at_ms = ?5,
                     delivery_attempts = ?6,
                     ack_expiry_alert_sent_at_ms = ?7
                 WHERE id = ?8",
                params![
                    now.as_i64(),
                    msg.ack_state.as_str(),
                    msg.ack_updated_at_ms.map(TimestampMs::as_i64),
                    msg.ack_note.as_deref(),
                    msg.ack_deadline_at_ms.map(TimestampMs::as_i64),
                    i64::from(msg.delivery_attempts),
                    msg.ack_expiry_alert_sent_at.map(TimestampMs::as_i64),
                    msg.id.as_i64(),
                ],
            )?;
        }

        touch_session_activity_in_tx(&tx, to_session, now)?;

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
                    delivery_attempts,
                    unread_alert_at_ms,
                    unread_alert_sent_at_ms,
                    ack_expiry_alert_sent_at_ms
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
             SET delivery_state = 'revoked',
                 revoked_at_ms = ?1,
                 ack_deadline_at_ms = NULL
             WHERE id = ?2 AND delivery_state = 'pending'",
            params![now.as_i64(), message_id.as_i64()],
        )?;
        touch_session_activity_in_tx(&tx, from_session, now)?;
        tx.commit()?;

        let mut revoked = row.into_record_with_status(row_from, revoked_status)?;
        revoked.ack_deadline_at_ms = None;
        revoked.ack_expired = false;
        Ok(revoked)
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
                    delivery_attempts,
                    unread_alert_at_ms,
                    unread_alert_sent_at_ms,
                    ack_expiry_alert_sent_at_ms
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
                    delivery_attempts,
                    unread_alert_at_ms,
                    unread_alert_sent_at_ms,
                    ack_expiry_alert_sent_at_ms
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
        let (next_status, next_delivery_attempts) = match record.status {
            DeliveryStatus::Pending => (
                DeliveryStatus::Delivered { at: input.now },
                record.delivery_attempts.saturating_add(1),
            ),
            other @ (DeliveryStatus::Delivered { .. } | DeliveryStatus::Revoked { .. }) => {
                (other, record.delivery_attempts)
            }
        };
        let (next_delivery_state, next_delivered_at, _) = next_status.to_parts();
        let ack_deadline_at_ms = next_ack_deadline_on_ack(
            next_delivery_state,
            record.require_ack,
            record.ack_timeout_seconds,
            next_ack_state,
            input.now,
        );
        let ack_expiry_alert_sent_at = if next_ack_state.is_terminal() {
            record.ack_expiry_alert_sent_at
        } else {
            None
        };

        tx.execute(
            "UPDATE messages
             SET delivery_state = ?1,
                 delivered_at_ms = ?2,
                 delivery_attempts = ?3,
                 ack_state = ?4,
                 ack_updated_at_ms = ?5,
                 ack_note = ?6,
                 ack_deadline_at_ms = ?7,
                 ack_expiry_alert_sent_at_ms = ?8
             WHERE id = ?9",
            params![
                next_delivery_state.as_str(),
                next_delivered_at.map(TimestampMs::as_i64),
                i64::from(next_delivery_attempts),
                next_ack_state.as_str(),
                input.now.as_i64(),
                ack_note.as_deref(),
                ack_deadline_at_ms.map(TimestampMs::as_i64),
                ack_expiry_alert_sent_at.map(TimestampMs::as_i64),
                input.message_id.as_i64(),
            ],
        )?;
        touch_session_activity_in_tx(&tx, &input.caller_session, input.now)?;
        tx.commit()?;

        Ok(MessageRecord {
            status: next_status,
            delivery_attempts: next_delivery_attempts,
            ack_state: next_ack_state,
            ack_updated_at_ms: Some(input.now),
            ack_note,
            ack_deadline_at_ms,
            ack_expired: false,
            ack_expiry_alert_sent_at,
            ..record
        })
    }

    pub(super) fn claim_due_ack_expiry_alerts_sql(
        &mut self,
        now: TimestampMs,
        limit: usize,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let claimed = claim_due_alerts_in_tx(&tx, AlertSweepKind::AckExpiry, now, limit)?;
        tx.commit()?;
        Ok(claimed)
    }

    pub(super) fn claim_due_unread_alerts_sql(
        &mut self,
        now: TimestampMs,
        limit: usize,
    ) -> Result<Vec<MessageRecord>, StorageError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let claimed = claim_due_alerts_in_tx(&tx, AlertSweepKind::UnreadTimeout, now, limit)?;
        tx.commit()?;
        Ok(claimed)
    }

    pub(super) fn claim_and_enqueue_due_alerts_sql(
        &mut self,
        kind: AlertSweepKind,
        ctx: &AlertSweepContext<'_>,
    ) -> Result<AlertSweepOutcome, StorageError> {
        if ctx.limit == 0 {
            return Ok(AlertSweepOutcome::default());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let claimed = claim_due_alerts_in_tx(&tx, kind, ctx.now, ctx.limit)?;
        let claimed_count = claimed.len();
        let mut enqueued = Vec::with_capacity(claimed_count);
        let mut suppressed = Vec::new();

        for original in claimed {
            kind.assert_claimed(&original, ctx.now);

            let sender = get_session_in_conn(&tx, &original.from_session)?;
            let sender_has_listener = ctx.active_listeners.contains(&original.from_session);
            match decide_unread_alert(
                &original,
                sender.as_ref(),
                sender_has_listener,
                ctx.now,
                ctx.session_ttl_seconds,
            ) {
                AlertDecision::Suppress(reason) => {
                    suppressed.push(SuppressedAlert {
                        original_message_id: original.id,
                        from_session: original.from_session,
                        to_session: original.to_session,
                        reason,
                    });
                    continue;
                }
                AlertDecision::Enqueue => {}
            }

            let recipient = get_session_in_conn(&tx, &original.to_session)?;
            let recipient_status = classify_live_session_status(
                recipient.as_ref(),
                ctx.active_listeners.contains(&original.to_session),
                ctx.now,
                ctx.session_ttl_seconds,
            );
            let alert_input = kind.build_input(&original, recipient_status, ctx.now)?;
            let stored = insert_message_in_tx(&tx, alert_input)?;
            kind.assert_stored(&stored.message);
            debug_assert!(
                !stored.deduplicated,
                "synthetic broker alert must never collide on idempotency_key"
            );
            enqueued.push(stored.message);
        }

        tx.commit()?;
        Ok(AlertSweepOutcome {
            claimed_count,
            enqueued,
            suppressed,
        })
    }
}

fn claim_due_alerts_in_tx(
    tx: &rusqlite::Transaction<'_>,
    kind: AlertSweepKind,
    now: TimestampMs,
    limit: usize,
) -> Result<Vec<MessageRecord>, StorageError> {
    let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
    let select_sql = match kind {
        AlertSweepKind::UnreadTimeout => SQL_SELECT_DUE_UNREAD_ALERTS,
        AlertSweepKind::AckExpiry => SQL_SELECT_DUE_ACK_EXPIRY_ALERTS,
    };

    let due_rows: Vec<RawFullMessageRow> = {
        let mut stmt = tx.prepare(select_sql)?;
        let mapped = stmt.query_map(
            params![now.as_i64(), limit_i64],
            RawFullMessageRow::from_row,
        )?;
        mapped.collect::<Result<Vec<_>, _>>()?
    };

    let claimed: Vec<MessageRecord> = due_rows
        .into_iter()
        .map(|row| {
            let mut record = row.into_record()?;
            match kind {
                AlertSweepKind::UnreadTimeout => record.unread_alert_sent_at = Some(now),
                AlertSweepKind::AckExpiry => record.ack_expiry_alert_sent_at = Some(now),
            }
            Ok(record)
        })
        .collect::<Result<Vec<_>, StorageError>>()?;

    if !claimed.is_empty() {
        let update_sql = match kind {
            AlertSweepKind::UnreadTimeout => {
                "UPDATE messages
                 SET unread_alert_sent_at_ms = ?1
                 WHERE id = ?2
                   AND delivery_state = 'pending'
                   AND unread_alert_sent_at_ms IS NULL"
            }
            AlertSweepKind::AckExpiry => {
                "UPDATE messages
                 SET ack_expiry_alert_sent_at_ms = ?1
                 WHERE id = ?2
                   AND delivery_state = 'delivered'
                   AND require_ack = 1
                   AND ack_state = 'started'
                   AND ack_expiry_alert_sent_at_ms IS NULL"
            }
        };
        let mut update = tx.prepare(update_sql)?;
        for msg in &claimed {
            update.execute(params![now.as_i64(), msg.id.as_i64()])?;
        }
    }

    Ok(claimed)
}

fn insert_message_in_tx(
    tx: &rusqlite::Transaction<'_>,
    input: SendMessageInput,
) -> Result<StoredMessage, StorageError> {
    let body = MessageBody::parse(&input.body)?;
    let thread_id = normalize_optional_text(input.thread_id.as_deref());
    let ack_timeout_seconds =
        validate_send_ack_lease(input.require_ack, input.ack_timeout_seconds)?;
    let ack_timeout_sql = ack_timeout_seconds.map(|secs| i64::try_from(secs).unwrap_or(i64::MAX));
    let metadata_json = serde_json::to_string(&input.metadata)?;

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
                    delivery_attempts,
                    unread_alert_at_ms,
                    unread_alert_sent_at_ms,
                    ack_expiry_alert_sent_at_ms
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
            touch_session_activity_in_tx(tx, &input.from_session, input.now)?;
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
            delivery_attempts,
            unread_alert_at_ms,
            unread_alert_sent_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', ?7, NULL, ?8, ?9, NULL, 0, ?10, NULL)",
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
            input.unread_alert_at.map(TimestampMs::as_i64),
        ],
    )?;

    let row_id = tx.last_insert_rowid();
    touch_session_activity_in_tx(tx, &input.from_session, input.now)?;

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
            unread_alert_at: input.unread_alert_at,
            unread_alert_sent_at: None,
            ack_expiry_alert_sent_at: None,
        },
        deduplicated: false,
    })
}

fn touch_session_activity_in_tx(
    tx: &rusqlite::Transaction<'_>,
    session_id: &SessionId,
    now: TimestampMs,
) -> Result<(), StorageError> {
    tx.execute(
        "UPDATE sessions
         SET last_seen_at_ms = MAX(last_seen_at_ms, ?1),
             exited_at_ms = NULL
         WHERE session_id = ?2",
        params![now.as_i64(), session_id.as_str()],
    )?;
    Ok(())
}
