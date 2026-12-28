//! Message insert, idempotent deduplication, atomic FIFO drain, acknowledgment, and revocation SQL queries.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{OptionalExtension, Row, TransactionBehavior, params};

use crate::core::{
    AckMessageInput, AckState, AlertDecision, AlertSweepKind, AlertSweepOutcome, DeliveryState,
    DeliveryStatus, DomainError, EnvelopeId, FederationAckPayload,
    FederationDeliveryReceiptPayload, FederationEnvelopeKind, FederationOutboxEntry,
    FederationOutboxState, FederationRevokeAction, FederationRevokePayload, IdempotencyKey,
    MessageBody, MessageHistoryQuery, MessageId, MessageQueryRow, MessageRecord, NodeId,
    PeerAddress, RecipientStatus, RedeliveryPolicy, ResolvedOutboundState, ResolvedOutboundSummary,
    ReverseSyncContext, RevokeMessageInput, SendMessageInput, SessionId, SuppressedAlert,
    TimestampMs, classify_live_session_status, decide_unread_alert, elapsed_ms_since,
    is_ack_lease_expired, is_remote_recipient_session, next_ack_deadline_on_ack,
    normalize_optional_text, validate_ack_note, validate_ack_parts, validate_ack_timeout_seconds,
    validate_ack_transition, validate_delivery_ack_invariants, validate_send_ack_lease,
};
use crate::storage::{
    AlertSweepContext, StorageError, StoredAck, StoredDrainReply, StoredDrainUnread, StoredMessage,
    StoredRevoke,
};

use super::SqliteStore;
use super::federation::{
    OutboxInsertParams, insert_outbox_entry_in_tx, select_paired_message_outbox_in_tx,
};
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

/// Number of columns projected by [`msg_cols!`] and decoded by [`RawMessageRow::from_row`].
pub(super) const MESSAGE_COLUMN_COUNT: usize = 26;

/// Canonical 26-column `messages` projection shared across every raw SQL `SELECT` in this module.
macro_rules! msg_cols {
    () => {
        "id, from_session, to_session, thread_id, idempotency_key, body, metadata_json, delivery_state, created_at_ms, delivered_at_ms, revoked_at_ms, ack_state, ack_updated_at_ms, ack_note, require_ack, ack_timeout_seconds, ack_deadline_at_ms, delivery_attempts, unread_alert_at_ms, unread_alert_sent_at_ms, ack_expiry_alert_sent_at_ms, unread_surfaced_at_ms, unread_resolved_notified_at_ms, origin_node, origin_message_id, envelope_id"
    };
}

/// Single shared SQLite message row decoder used across both raw SQLite queries and `sea-query`
/// `QueryView::Messages` projections.
pub(super) struct RawMessageRow {
    pub(super) id: i64,
    pub(super) from_session: String,
    pub(super) to_session: String,
    pub(super) thread_id: Option<String>,
    pub(super) idempotency_key: Option<String>,
    pub(super) body: Option<String>,
    pub(super) metadata_json: String,
    pub(super) delivery_state: String,
    pub(super) created_at: i64,
    pub(super) delivered_at: Option<i64>,
    pub(super) revoked_at: Option<i64>,
    pub(super) ack_state: String,
    pub(super) ack_updated_at_ms: Option<i64>,
    pub(super) ack_note: Option<String>,
    pub(super) require_ack: i64,
    pub(super) ack_timeout_seconds: Option<i64>,
    pub(super) ack_deadline_at_ms: Option<i64>,
    pub(super) delivery_attempts: i64,
    pub(super) unread_alert_at_ms: Option<i64>,
    pub(super) unread_alert_sent_at_ms: Option<i64>,
    pub(super) ack_expiry_alert_sent_at_ms: Option<i64>,
    pub(super) unread_surfaced_at_ms: Option<i64>,
    pub(super) unread_resolved_notified_at_ms: Option<i64>,
    pub(super) origin_node: Option<String>,
    pub(super) origin_message_id: Option<i64>,
    pub(super) envelope_id: Option<String>,
}

struct DecodedMessageFields {
    id: MessageId,
    from_session: SessionId,
    to_session: SessionId,
    thread_id: Option<String>,
    idempotency_key: Option<IdempotencyKey>,
    body: Option<String>,
    metadata: BTreeMap<String, String>,
    created_at: TimestampMs,
    ack_state: AckState,
    ack_updated_at_ms: Option<TimestampMs>,
    ack_note: Option<String>,
    require_ack: bool,
    ack_timeout_seconds: Option<u64>,
    ack_deadline_at_ms: Option<TimestampMs>,
    delivery_attempts: u32,
    unread_alert_at: Option<TimestampMs>,
    unread_alert_sent_at: Option<TimestampMs>,
    ack_expiry_alert_sent_at: Option<TimestampMs>,
    unread_surfaced_at: Option<TimestampMs>,
    unread_resolved_notified_at: Option<TimestampMs>,
    origin_node: Option<NodeId>,
    origin_message_id: Option<MessageId>,
    envelope_id: Option<EnvelopeId>,
}

impl RawMessageRow {
    pub(super) fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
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
            unread_surfaced_at_ms: row.get(21)?,
            unread_resolved_notified_at_ms: row.get(22)?,
            origin_node: row.get(23)?,
            origin_message_id: row.get(24)?,
            envelope_id: row.get(25)?,
        })
    }

    pub(super) fn decode_status(&self) -> Result<DeliveryStatus, DomainError> {
        DeliveryStatus::from_parts(
            DeliveryState::parse(&self.delivery_state)?,
            self.delivered_at.map(TimestampMs::new).transpose()?,
            self.revoked_at.map(TimestampMs::new).transpose()?,
        )
    }

    fn decode_fields(self, from_session: SessionId) -> Result<DecodedMessageFields, StorageError> {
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
        let unread_surfaced_at = self
            .unread_surfaced_at_ms
            .map(TimestampMs::new)
            .transpose()?;
        let unread_resolved_notified_at = self
            .unread_resolved_notified_at_ms
            .map(TimestampMs::new)
            .transpose()?;
        let origin_node = self.origin_node.as_deref().map(NodeId::parse).transpose()?;
        let origin_message_id = self.origin_message_id.map(MessageId::new).transpose()?;
        let envelope_id = self
            .envelope_id
            .as_deref()
            .map(EnvelopeId::parse)
            .transpose()?;
        Ok(DecodedMessageFields {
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
            created_at: TimestampMs::new(self.created_at)?,
            ack_state,
            ack_updated_at_ms,
            ack_note,
            require_ack,
            ack_timeout_seconds,
            ack_deadline_at_ms,
            delivery_attempts,
            unread_alert_at,
            unread_alert_sent_at,
            ack_expiry_alert_sent_at,
            unread_surfaced_at,
            unread_resolved_notified_at,
            origin_node,
            origin_message_id,
            envelope_id,
        })
    }

    pub(super) fn into_record_with_status(
        self,
        from_session: SessionId,
        status: DeliveryStatus,
    ) -> Result<MessageRecord, StorageError> {
        let fields = self.decode_fields(from_session)?;
        validate_delivery_ack_invariants(status, fields.ack_state, fields.ack_deadline_at_ms)?;
        let body = fields.body.ok_or(DomainError::EmptyMessageBody)?;
        Ok(MessageRecord {
            id: fields.id,
            from_session: fields.from_session,
            to_session: fields.to_session,
            thread_id: fields.thread_id,
            idempotency_key: fields.idempotency_key,
            body,
            metadata: fields.metadata,
            status,
            created_at: fields.created_at,
            ack_state: fields.ack_state,
            ack_updated_at_ms: fields.ack_updated_at_ms,
            ack_note: fields.ack_note,
            require_ack: fields.require_ack,
            ack_timeout_seconds: fields.ack_timeout_seconds,
            ack_deadline_at_ms: fields.ack_deadline_at_ms,
            delivery_attempts: fields.delivery_attempts,
            ack_expired: false,
            unread_alert_at: fields.unread_alert_at,
            unread_alert_sent_at: fields.unread_alert_sent_at,
            ack_expiry_alert_sent_at: fields.ack_expiry_alert_sent_at,
            unread_surfaced_at: fields.unread_surfaced_at,
            unread_resolved_notified_at: fields.unread_resolved_notified_at,
            origin_node: fields.origin_node,
            origin_message_id: fields.origin_message_id,
            envelope_id: fields.envelope_id,
        })
    }

    pub(super) fn into_record(self) -> Result<MessageRecord, StorageError> {
        let from_session = SessionId::parse(&self.from_session)?;
        let status = self.decode_status()?;
        self.into_record_with_status(from_session, status)
    }

    pub(super) fn into_query_row(
        self,
        now: TimestampMs,
        sender_status: Option<String>,
        recipient_status: Option<String>,
    ) -> Result<MessageQueryRow, StorageError> {
        let from_session = SessionId::parse(&self.from_session)?;
        let status = self.decode_status()?;
        let (state, delivered_at, revoked_at) = status.to_parts();
        let fields = self.decode_fields(from_session)?;
        let sender_status = sender_status
            .as_deref()
            .map(RecipientStatus::parse)
            .transpose()?;
        let recipient_status = recipient_status
            .as_deref()
            .map(RecipientStatus::parse)
            .transpose()?;
        Ok(MessageQueryRow {
            id: fields.id,
            from_session: fields.from_session,
            to_session: fields.to_session,
            thread_id: fields.thread_id,
            idempotency_key: fields.idempotency_key,
            body: fields.body,
            metadata: fields.metadata,
            state,
            created_at: fields.created_at,
            delivered_at,
            revoked_at,
            age_seconds: elapsed_ms_since(now, fields.created_at) / 1_000,
            sender_status,
            recipient_status,
            ack_state: fields.ack_state,
            ack_updated_at_ms: fields.ack_updated_at_ms,
            ack_note: fields.ack_note,
            require_ack: fields.require_ack,
            ack_timeout_seconds: fields.ack_timeout_seconds,
            ack_deadline_at_ms: fields.ack_deadline_at_ms,
            delivery_attempts: fields.delivery_attempts,
            ack_expired: is_ack_lease_expired(
                state,
                fields.require_ack,
                fields.ack_state,
                fields.ack_deadline_at_ms,
                now,
            ),
            unread_alert_at: fields.unread_alert_at,
            unread_alert_sent_at: fields.unread_alert_sent_at,
            ack_expiry_alert_sent_at: fields.ack_expiry_alert_sent_at,
            unread_surfaced_at: fields.unread_surfaced_at,
            unread_resolved_notified_at: fields.unread_resolved_notified_at,
        })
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

pub(super) const SQL_SELECT_DUE_UNREAD_ALERTS: &str = concat!(
    "SELECT ",
    msg_cols!(),
    " FROM messages
WHERE delivery_state = 'pending'
  AND unread_alert_at_ms IS NOT NULL
  AND unread_alert_at_ms <= ?1
  AND unread_alert_sent_at_ms IS NULL
ORDER BY unread_alert_at_ms ASC, id ASC
LIMIT ?2"
);

pub(super) const SQL_SELECT_DUE_QUEUED_UNREAD_ALERTS: &str = concat!(
    "SELECT ",
    msg_cols!(),
    " FROM messages
WHERE delivery_state = 'queued_for_peer'
  AND unread_alert_at_ms IS NOT NULL
  AND unread_alert_at_ms <= ?1
  AND unread_alert_sent_at_ms IS NULL
ORDER BY unread_alert_at_ms ASC, id ASC
LIMIT ?2"
);

pub(super) const SQL_SELECT_DUE_ACK_EXPIRY_ALERTS: &str = concat!(
    "SELECT ",
    msg_cols!(),
    " FROM messages
WHERE delivery_state = 'delivered'
  AND require_ack = 1
  AND ack_state = 'started'
  AND ack_deadline_at_ms IS NOT NULL
  AND ack_deadline_at_ms <= ?1
  AND ack_expiry_alert_sent_at_ms IS NULL
ORDER BY ack_deadline_at_ms ASC, id ASC
LIMIT ?2"
);

// Pin `idx_messages_pending_unread_resolutions (from_session, id)` so SQLite deterministically
// seeks the sparse partial index in `id ASC` order with zero temp B-tree sort across builds
// and ANALYZE statistics (avoiding ties with `idx_messages_state_from_created`).
pub(super) const SQL_HAS_PENDING_UNREAD_RESOLUTIONS: &str = "
SELECT 1
FROM messages INDEXED BY idx_messages_pending_unread_resolutions
WHERE from_session = ?1
  AND unread_surfaced_at_ms IS NOT NULL
  AND unread_resolved_notified_at_ms IS NULL
  AND delivery_state IN ('delivered', 'revoked')
LIMIT 1";

pub(super) const SQL_SELECT_PENDING_UNREAD_RESOLUTIONS: &str = "
SELECT id, to_session, thread_id, delivery_state, created_at_ms, delivered_at_ms
FROM messages INDEXED BY idx_messages_pending_unread_resolutions
WHERE from_session = ?1
  AND unread_surfaced_at_ms IS NOT NULL
  AND unread_resolved_notified_at_ms IS NULL
  AND delivery_state IN ('delivered', 'revoked')
ORDER BY id ASC";

pub(super) const SQL_LIST_HISTORY_CALLER_RECENT: &str = concat!(
    "SELECT ",
    msg_cols!(),
    " FROM (
    SELECT * FROM (
        SELECT ",
    msg_cols!(),
    " FROM messages
        WHERE from_session = ?1
          AND (?2 IS NULL OR thread_id = ?2)
        ORDER BY id DESC
        LIMIT ?3
    )
    UNION
    SELECT * FROM (
        SELECT ",
    msg_cols!(),
    " FROM messages
        WHERE to_session = ?1
          AND (?2 IS NULL OR thread_id = ?2)
        ORDER BY id DESC
        LIMIT ?3
    )
    ORDER BY id DESC
    LIMIT ?3
)
ORDER BY id ASC"
);

pub(super) const SQL_LIST_HISTORY_CALLER_SINCE: &str = concat!(
    "SELECT * FROM (
    SELECT ",
    msg_cols!(),
    " FROM messages
    WHERE from_session = ?1
      AND id > ?2
      AND (?3 IS NULL OR thread_id = ?3)
    ORDER BY id ASC
    LIMIT ?4
)
UNION
SELECT * FROM (
    SELECT ",
    msg_cols!(),
    " FROM messages
    WHERE to_session = ?1
      AND id > ?2
      AND (?3 IS NULL OR thread_id = ?3)
    ORDER BY id ASC
    LIMIT ?4
)
ORDER BY id ASC
LIMIT ?4"
);

pub(super) const SQL_LIST_HISTORY_PEER_RECENT: &str = concat!(
    "SELECT ",
    msg_cols!(),
    " FROM (
    SELECT * FROM (
        SELECT ",
    msg_cols!(),
    " FROM messages
        WHERE from_session = ?1
          AND to_session = ?2
          AND (?3 IS NULL OR thread_id = ?3)
        ORDER BY id DESC
        LIMIT ?4
    )
    UNION
    SELECT * FROM (
        SELECT ",
    msg_cols!(),
    " FROM messages
        WHERE from_session = ?2
          AND to_session = ?1
          AND (?3 IS NULL OR thread_id = ?3)
        ORDER BY id DESC
        LIMIT ?4
    )
    ORDER BY id DESC
    LIMIT ?4
)
ORDER BY id ASC"
);

pub(super) const SQL_LIST_HISTORY_PEER_SINCE: &str = concat!(
    "SELECT * FROM (
    SELECT ",
    msg_cols!(),
    " FROM messages
    WHERE from_session = ?1
      AND to_session = ?2
      AND id > ?3
      AND (?4 IS NULL OR thread_id = ?4)
    ORDER BY id ASC
    LIMIT ?5
)
UNION
SELECT * FROM (
    SELECT ",
    msg_cols!(),
    " FROM messages
    WHERE from_session = ?2
      AND to_session = ?1
      AND id > ?3
      AND (?4 IS NULL OR thread_id = ?4)
    ORDER BY id ASC
    LIMIT ?5
)
ORDER BY id ASC
LIMIT ?5"
);

const SQL_SELECT_PENDING_FOR_SESSION: &str = concat!(
    "SELECT ",
    msg_cols!(),
    " FROM messages
WHERE to_session = ?1 AND delivery_state = 'pending'
ORDER BY id ASC"
);

// Pin `idx_messages_target_state_id (to_session, delivery_state, id)` so SQLite deterministically
// seeks pending rows for `to_session` in `id ASC` order with zero temp B-tree sort across builds
// and ANALYZE statistics (avoiding ties with `idx_messages_state_to_created`).
pub(super) const SQL_DRAIN_MATCHING_REPLY_PENDING: &str = concat!(
    "SELECT ",
    msg_cols!(),
    " FROM messages INDEXED BY idx_messages_target_state_id
WHERE to_session = ?1
  AND delivery_state = 'pending'
  AND from_session = ?2
  AND created_at_ms >= ?3
  AND (?4 IS NULL OR thread_id = ?4)
ORDER BY id ASC
LIMIT 1"
);

pub(super) const SQL_DRAIN_MATCHING_REPLY_WITH_REDELIVERY: &str = concat!(
    "SELECT ",
    msg_cols!(),
    " FROM messages
WHERE to_session = ?1
  AND from_session = ?2
  AND created_at_ms >= ?3
  AND (?4 IS NULL OR thread_id = ?4)
  AND (
      delivery_state = 'pending'
      OR (
          delivery_state = 'delivered'
          AND require_ack = 1
          AND ack_state IN ('unacked', 'accepted')
          AND ack_deadline_at_ms IS NOT NULL
          AND ack_deadline_at_ms <= ?5
          AND delivery_attempts < ?6
      )
  )
ORDER BY id ASC
LIMIT 1"
);

pub(super) const SQL_SELECT_MESSAGE_BY_ID: &str =
    concat!("SELECT ", msg_cols!(), " FROM messages WHERE id = ?1");

pub(super) const SQL_SELECT_MESSAGE_BY_IDEMPOTENCY: &str = concat!(
    "SELECT ",
    msg_cols!(),
    " FROM messages WHERE from_session = ?1 AND idempotency_key = ?2 LIMIT 1"
);

pub(super) const SQL_SELECT_MESSAGE_BY_ORIGIN_ENVELOPE: &str = concat!(
    "SELECT ",
    msg_cols!(),
    " FROM messages
WHERE origin_node = ?1
  AND envelope_id = ?2
  AND origin_node IS NOT NULL
  AND envelope_id IS NOT NULL
LIMIT 1"
);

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

        let rows: Vec<RawMessageRow> = match (&query.peer, query.since_id) {
            (None, None) => {
                let mut stmt = self.conn.prepare(SQL_LIST_HISTORY_CALLER_RECENT)?;
                let mapped = stmt.query_map(
                    params![caller, thread.as_deref(), limit_i64],
                    RawMessageRow::from_row,
                )?;
                mapped.collect::<Result<Vec<_>, _>>()?
            }
            (None, Some(since_id)) => {
                let mut stmt = self.conn.prepare(SQL_LIST_HISTORY_CALLER_SINCE)?;
                let mapped = stmt.query_map(
                    params![caller, since_id.as_i64(), thread.as_deref(), limit_i64],
                    RawMessageRow::from_row,
                )?;
                mapped.collect::<Result<Vec<_>, _>>()?
            }
            (Some(peer), None) => {
                let mut stmt = self.conn.prepare(SQL_LIST_HISTORY_PEER_RECENT)?;
                let mapped = stmt.query_map(
                    params![caller, peer.as_str(), thread.as_deref(), limit_i64],
                    RawMessageRow::from_row,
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
                    RawMessageRow::from_row,
                )?;
                mapped.collect::<Result<Vec<_>, _>>()?
            }
        };

        rows.into_iter().map(RawMessageRow::into_record).collect()
    }

    pub(super) fn send_message_sql(
        &mut self,
        input: SendMessageInput,
    ) -> Result<StoredMessage, StorageError> {
        if let Some(ref key) = input.idempotency_key {
            let body = MessageBody::parse(&input.body)?;
            let thread_id = normalize_optional_text(input.thread_id.as_deref());
            let ack_timeout_seconds =
                validate_send_ack_lease(input.require_ack, input.ack_timeout_seconds)?;

            if let Some(existing_row) = self
                .conn
                .query_row(
                    SQL_SELECT_MESSAGE_BY_IDEMPOTENCY,
                    params![input.from_session.as_str(), key.as_str()],
                    RawMessageRow::from_row,
                )
                .optional()?
            {
                let existing = existing_row.into_record()?;
                if !existing.matches_idempotent_send(
                    &input.to_session,
                    &body,
                    thread_id.as_deref(),
                    input.require_ack,
                    ack_timeout_seconds,
                ) {
                    return Err(StorageError::Domain(DomainError::IdempotencyConflict {
                        idempotency_key: key.clone(),
                        existing_message_id: existing.id,
                    }));
                }

                let needs_touch: Option<i64> = self
                    .conn
                    .query_row(
                        "SELECT 1 FROM sessions
                         WHERE session_id = ?1
                           AND (last_seen_at_ms < ?2 OR exited_at_ms IS NOT NULL)",
                        params![input.from_session.as_str(), input.now.as_i64()],
                        |row| row.get(0),
                    )
                    .optional()?;
                if needs_touch.is_some() {
                    let tx = self
                        .conn
                        .transaction_with_behavior(TransactionBehavior::Immediate)?;
                    touch_session_activity_in_tx(&tx, &input.from_session, input.now)?;
                    tx.commit()?;
                }
                return Ok(StoredMessage {
                    message: existing,
                    deduplicated: true,
                });
            }
        }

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

    pub(super) fn drain_unread_with_reverse_sync_sql(
        &mut self,
        session_id: &SessionId,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
        reverse_sync: Option<&ReverseSyncContext>,
    ) -> Result<StoredDrainUnread, StorageError> {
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

        let pending_rows: Vec<RawMessageRow> = {
            let mut stmt = tx.prepare(SQL_SELECT_PENDING_FOR_SESSION)?;
            let mapped = stmt.query_map(params![session_id.as_str()], RawMessageRow::from_row)?;
            mapped.collect::<Result<Vec<_>, _>>()?
        };

        let delivered: Vec<MessageRecord> = pending_rows
            .into_iter()
            .map(|row| {
                row.into_record()?.deliver(now).map_err(|state| {
                    StorageError::Domain(DomainError::InvalidDeliveryState {
                        value: state.as_str().to_owned(),
                    })
                })
            })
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

        let mut reverse_outbox = Vec::new();
        if let Some(ctx) = reverse_sync {
            let mut seq: u64 = 0;
            for msg in &delivered {
                if let (Some(orig_node), Some(orig_env_id)) = (&msg.origin_node, &msg.envelope_id)
                    && let Some(next_hop) = ctx.next_hop_for(orig_node)
                {
                    let delivered_at = msg.status.delivered_at().unwrap_or(now);
                    let payload = FederationDeliveryReceiptPayload {
                        original_envelope_id: orig_env_id.clone(),
                        delivered_at,
                    };
                    let payload_json = serde_json::to_string(&payload)?;
                    let envelope_id = ctx.envelope_id_at(now, seq)?;
                    seq = seq.saturating_add(1);
                    let (entry, _dedup) = insert_outbox_entry_in_tx(
                        &tx,
                        OutboxInsertParams {
                            envelope_kind: FederationEnvelopeKind::DeliveryReceipt,
                            target_node: orig_node.clone(),
                            next_hop_node: next_hop,
                            origin_node: ctx.local_node.clone(),
                            origin_message_id: msg.origin_message_id,
                            envelope_id,
                            local_message_id: Some(msg.id),
                            payload_json,
                            now,
                        },
                    )?;
                    reverse_outbox.push(entry);
                }
            }
        }

        touch_session_activity_in_tx(&tx, session_id, now)?;

        tx.commit()?;

        Ok(StoredDrainUnread {
            delivered,
            reverse_outbox,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn drain_matching_reply_with_reverse_sync_sql(
        &mut self,
        to_session: &SessionId,
        from_session: &SessionId,
        thread_id: Option<&str>,
        since: TimestampMs,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
        reverse_sync: Option<&ReverseSyncContext>,
    ) -> Result<StoredDrainReply, StorageError> {
        let expected_thread = normalize_optional_text(thread_id);
        let redelivery_enabled =
            redelivery.redeliver_on_ack_timeout && redelivery.max_delivery_attempts > 0;
        let max_attempts = i64::from(redelivery.max_delivery_attempts);

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let matched_row: Option<RawMessageRow> = if redelivery_enabled {
            tx.query_row(
                SQL_DRAIN_MATCHING_REPLY_WITH_REDELIVERY,
                params![
                    to_session.as_str(),
                    from_session.as_str(),
                    since.as_i64(),
                    expected_thread.as_deref(),
                    now.as_i64(),
                    max_attempts,
                ],
                RawMessageRow::from_row,
            )
            .optional()?
        } else {
            tx.query_row(
                SQL_DRAIN_MATCHING_REPLY_PENDING,
                params![
                    to_session.as_str(),
                    from_session.as_str(),
                    since.as_i64(),
                    expected_thread.as_deref(),
                ],
                RawMessageRow::from_row,
            )
            .optional()?
        };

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

        let mut reverse_outbox = None;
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

            if let Some(ctx) = reverse_sync
                && let (Some(orig_node), Some(orig_env_id)) = (&msg.origin_node, &msg.envelope_id)
                && let Some(next_hop) = ctx.next_hop_for(orig_node)
            {
                let delivered_at = msg.status.delivered_at().unwrap_or(now);
                let payload = FederationDeliveryReceiptPayload {
                    original_envelope_id: orig_env_id.clone(),
                    delivered_at,
                };
                let payload_json = serde_json::to_string(&payload)?;
                let envelope_id = ctx.envelope_id_at(now, 0)?;
                let (entry, _dedup) = insert_outbox_entry_in_tx(
                    &tx,
                    OutboxInsertParams {
                        envelope_kind: FederationEnvelopeKind::DeliveryReceipt,
                        target_node: orig_node.clone(),
                        next_hop_node: next_hop,
                        origin_node: ctx.local_node.clone(),
                        origin_message_id: msg.origin_message_id,
                        envelope_id,
                        local_message_id: Some(msg.id),
                        payload_json,
                        now,
                    },
                )?;
                reverse_outbox = Some(entry);
            }
        }

        touch_session_activity_in_tx(&tx, to_session, now)?;

        tx.commit()?;

        Ok(StoredDrainReply {
            reply: delivered,
            reverse_outbox,
        })
    }

    pub(super) fn revoke_message_with_routing_sql(
        &mut self,
        input: RevokeMessageInput,
    ) -> Result<StoredRevoke, StorageError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let row = tx
            .query_row(
                SQL_SELECT_MESSAGE_BY_ID,
                params![input.message_id.as_i64()],
                RawMessageRow::from_row,
            )
            .optional()?;

        let Some(row) = row else {
            return Err(StorageError::Domain(DomainError::UnknownMessage {
                message_id: input.message_id,
            }));
        };

        let existing = row.into_record()?;
        if existing.from_session != input.from_session {
            return Err(StorageError::Domain(DomainError::UnauthorizedSession {
                session_id: input.from_session,
            }));
        }

        let paired_message_outbox = select_paired_message_outbox_in_tx(&tx, input.message_id)?;
        let remote_target_node = paired_message_outbox
            .as_ref()
            .map(|entry| entry.target_node.clone())
            .or_else(|| {
                PeerAddress::parse(existing.to_session.as_str())
                    .ok()
                    .and_then(|addr| addr.node().cloned())
            });
        let is_outbound_federated = existing.origin_node.is_some()
            && existing.envelope_id.is_some()
            && remote_target_node.is_some();

        let needs_remote_tombstone = is_outbound_federated
            && match existing.status {
                DeliveryStatus::QueuedForPeer => {
                    paired_message_outbox.as_ref().is_some_and(|entry| {
                        matches!(
                            entry.state,
                            FederationOutboxState::Relayed | FederationOutboxState::Delivered
                        ) || (entry.state.is_pending() && input.paired_outbox_in_flight)
                    })
                }
                DeliveryStatus::Pending => true,
                DeliveryStatus::Delivered { .. } | DeliveryStatus::Revoked { .. } => false,
            };

        if needs_remote_tombstone {
            let Some(origin_node) = existing.origin_node.clone() else {
                return Err(StorageError::Domain(DomainError::MessageNotRevocable {
                    message_id: input.message_id,
                    state: existing.status.state(),
                }));
            };
            let Some(envelope_id) = existing.envelope_id.clone() else {
                return Err(StorageError::Domain(DomainError::MessageNotRevocable {
                    message_id: input.message_id,
                    state: existing.status.state(),
                }));
            };
            let Some(target_node) = remote_target_node else {
                return Err(StorageError::Domain(DomainError::MessageNotRevocable {
                    message_id: input.message_id,
                    state: existing.status.state(),
                }));
            };

            let next_hop_node = if paired_message_outbox
                .as_ref()
                .is_some_and(|entry| entry.state == FederationOutboxState::Relayed)
            {
                if let Some(ref paired) = paired_message_outbox
                    && paired.next_hop_node != target_node
                {
                    paired.next_hop_node.clone()
                } else {
                    input
                        .relayed_revoke_next_hop
                        .or(input.remote_revoke_next_hop)
                        .unwrap_or_else(|| target_node.clone())
                }
            } else {
                input
                    .remote_revoke_next_hop
                    .or_else(|| {
                        paired_message_outbox
                            .as_ref()
                            .map(|entry| entry.next_hop_node.clone())
                    })
                    .unwrap_or_else(|| target_node.clone())
            };

            let payload = FederationRevokePayload {
                original_envelope_id: envelope_id.clone(),
                revoked_at: input.now,
                action: FederationRevokeAction::Request,
            };
            let payload_json = serde_json::to_string(&payload)?;
            let (mut entry, dedup) = insert_outbox_entry_in_tx(
                &tx,
                OutboxInsertParams {
                    envelope_kind: FederationEnvelopeKind::Revoke,
                    target_node,
                    next_hop_node: next_hop_node.clone(),
                    origin_node,
                    origin_message_id: Some(existing.id),
                    envelope_id,
                    local_message_id: Some(existing.id),
                    payload_json,
                    now: input.now,
                },
            )?;
            if dedup
                && matches!(
                    entry.state,
                    FederationOutboxState::DeadLetter
                        | FederationOutboxState::Cancelled
                        | FederationOutboxState::Delivered
                )
            {
                tx.execute(
                    "UPDATE federation_outbox
                     SET state = 'pending',
                         next_hop_node = ?1,
                         attempts = 0,
                         next_attempt_at_ms = ?2,
                         last_error = NULL,
                         updated_at_ms = ?2
                     WHERE id = ?3",
                    params![
                        next_hop_node.as_str(),
                        input.now.as_i64(),
                        entry.id.as_i64(),
                    ],
                )?;
                entry = FederationOutboxEntry {
                    state: FederationOutboxState::Pending,
                    next_hop_node,
                    attempts: 0,
                    next_attempt_at: input.now,
                    last_error: None,
                    updated_at: input.now,
                    ..entry
                };
            }
            touch_session_activity_in_tx(&tx, &input.from_session, input.now)?;
            tx.commit()?;
            return Ok(StoredRevoke {
                message: existing,
                remote_revoke_queued: true,
                revoke_outbox: Some(entry),
            });
        }

        let was_queued_for_peer = existing.status.is_queued_for_peer();
        let revoked_status = existing.status.revoke(input.now).map_err(|state| {
            StorageError::Domain(DomainError::MessageNotRevocable {
                message_id: input.message_id,
                state,
            })
        })?;

        tx.execute(
            "UPDATE messages
             SET delivery_state = 'revoked',
                 revoked_at_ms = ?1,
                 ack_deadline_at_ms = NULL
             WHERE id = ?2 AND delivery_state IN ('queued_for_peer', 'pending')",
            params![input.now.as_i64(), input.message_id.as_i64()],
        )?;
        if was_queued_for_peer {
            tx.execute(
                "UPDATE federation_outbox
                 SET state = 'cancelled',
                     updated_at_ms = ?1
                 WHERE local_message_id = ?2
                   AND state = 'pending'",
                params![input.now.as_i64(), input.message_id.as_i64()],
            )?;
        }
        touch_session_activity_in_tx(&tx, &input.from_session, input.now)?;
        tx.commit()?;

        let revoked = MessageRecord {
            status: revoked_status,
            ack_deadline_at_ms: None,
            ack_expired: false,
            ..existing
        };
        Ok(StoredRevoke {
            message: revoked,
            remote_revoke_queued: false,
            revoke_outbox: None,
        })
    }

    pub(super) fn get_message_sql(
        &self,
        caller_session: &SessionId,
        message_id: MessageId,
    ) -> Result<MessageRecord, StorageError> {
        let row = self
            .conn
            .query_row(
                SQL_SELECT_MESSAGE_BY_ID,
                params![message_id.as_i64()],
                RawMessageRow::from_row,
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

    pub(super) fn ack_message_with_reverse_sync_sql(
        &mut self,
        input: AckMessageInput,
        reverse_sync: Option<&ReverseSyncContext>,
    ) -> Result<StoredAck, StorageError> {
        let ack_note = validate_ack_note(input.note.as_deref())?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let row = tx
            .query_row(
                SQL_SELECT_MESSAGE_BY_ID,
                params![input.message_id.as_i64()],
                RawMessageRow::from_row,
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
            other @ (DeliveryStatus::QueuedForPeer
            | DeliveryStatus::Delivered { .. }
            | DeliveryStatus::Revoked { .. }) => (other, record.delivery_attempts),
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

        let updated_message = MessageRecord {
            status: next_status,
            delivery_attempts: next_delivery_attempts,
            ack_state: next_ack_state,
            ack_updated_at_ms: Some(input.now),
            ack_note,
            ack_deadline_at_ms,
            ack_expired: false,
            ack_expiry_alert_sent_at,
            ..record
        };

        let mut reverse_outbox = None;
        if let Some(ctx) = reverse_sync
            && let (Some(orig_node), Some(orig_env_id)) =
                (&updated_message.origin_node, &updated_message.envelope_id)
            && let Some(next_hop) = ctx.next_hop_for(orig_node)
        {
            let payload = FederationAckPayload {
                original_envelope_id: orig_env_id.clone(),
                ack_status: input.status,
                ack_note: updated_message.ack_note.clone(),
                updated_at: input.now,
                delivered_at: updated_message.status.delivered_at(),
            };
            let payload_json = serde_json::to_string(&payload)?;
            let envelope_id = ctx.envelope_id_at(input.now, 0)?;
            let (entry, _dedup) = insert_outbox_entry_in_tx(
                &tx,
                OutboxInsertParams {
                    envelope_kind: FederationEnvelopeKind::Ack,
                    target_node: orig_node.clone(),
                    next_hop_node: next_hop,
                    origin_node: ctx.local_node.clone(),
                    origin_message_id: updated_message.origin_message_id,
                    envelope_id,
                    local_message_id: Some(updated_message.id),
                    payload_json,
                    now: input.now,
                },
            )?;
            reverse_outbox = Some(entry);
        }

        touch_session_activity_in_tx(&tx, &input.caller_session, input.now)?;
        tx.commit()?;

        Ok(StoredAck {
            message: updated_message,
            reverse_outbox,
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
            let recipient_status = if is_remote_recipient_session(
                &original.to_session,
                original.status.state(),
                recipient.is_some(),
            ) {
                None
            } else {
                Some(classify_live_session_status(
                    recipient.as_ref(),
                    ctx.active_listeners.contains(&original.to_session),
                    ctx.now,
                    ctx.session_ttl_seconds,
                ))
            };
            let alert_input = kind.build_input(&original, recipient_status, ctx.now)?;
            let stored = insert_message_in_tx(&tx, alert_input)?;
            kind.assert_stored(&stored.message);
            debug_assert!(
                !stored.deduplicated,
                "synthetic broker alert must never collide on idempotency_key"
            );
            if matches!(kind, AlertSweepKind::UnreadTimeout) {
                tx.execute(
                    "UPDATE messages
                     SET unread_surfaced_at_ms = ?1
                     WHERE id = ?2
                       AND from_session = ?3
                       AND delivery_state IN ('queued_for_peer', 'pending')
                       AND unread_surfaced_at_ms IS NULL",
                    params![
                        ctx.now.as_i64(),
                        original.id.as_i64(),
                        original.from_session.as_str(),
                    ],
                )?;
            }
            enqueued.push(stored.message);
        }

        tx.commit()?;
        Ok(AlertSweepOutcome {
            claimed_count,
            enqueued,
            suppressed,
        })
    }

    pub(super) fn mark_outbound_unread_surfaced_sql(
        &mut self,
        from_session: &SessionId,
        message_ids: &[MessageId],
        now: TimestampMs,
    ) -> Result<usize, StorageError> {
        let targets: BTreeSet<MessageId> = message_ids.iter().copied().collect();
        if targets.is_empty() {
            return Ok(0);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut marked_count = 0usize;
        {
            let mut stmt = tx.prepare(
                "UPDATE messages
                 SET unread_surfaced_at_ms = ?1
                 WHERE id = ?2
                   AND from_session = ?3
                   AND delivery_state IN ('queued_for_peer', 'pending')
                   AND unread_surfaced_at_ms IS NULL",
            )?;
            for id in targets {
                let updated =
                    stmt.execute(params![now.as_i64(), id.as_i64(), from_session.as_str(),])?;
                marked_count = marked_count.saturating_add(updated);
            }
        }
        tx.commit()?;
        Ok(marked_count)
    }

    pub(super) fn claim_resolved_outbound_unreads_sql(
        &mut self,
        from_session: &SessionId,
        now: TimestampMs,
    ) -> Result<Vec<ResolvedOutboundSummary>, StorageError> {
        // Fast read-only probe against `idx_messages_pending_unread_resolutions` avoids
        // opening a write transaction on the common hot path with zero pending resolutions.
        let has_pending: Option<i64> = self
            .conn
            .query_row(
                SQL_HAS_PENDING_UNREAD_RESOLUTIONS,
                params![from_session.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        if has_pending.is_none() {
            return Ok(Vec::new());
        }

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        struct RawResolvedOutboundRow {
            id: i64,
            to_session: String,
            thread_id: Option<String>,
            delivery_state: String,
            created_at_ms: i64,
            delivered_at_ms: Option<i64>,
        }

        let rows: Vec<RawResolvedOutboundRow> = {
            let mut stmt = tx.prepare(SQL_SELECT_PENDING_UNREAD_RESOLUTIONS)?;
            let mapped = stmt.query_map(params![from_session.as_str()], |row| {
                Ok(RawResolvedOutboundRow {
                    id: row.get(0)?,
                    to_session: row.get(1)?,
                    thread_id: row.get(2)?,
                    delivery_state: row.get(3)?,
                    created_at_ms: row.get(4)?,
                    delivered_at_ms: row.get(5)?,
                })
            })?;
            mapped.collect::<Result<Vec<_>, _>>()?
        };

        let resolved: Vec<ResolvedOutboundSummary> = rows
            .into_iter()
            .map(|row| {
                let message_id = MessageId::new(row.id)?;
                let to_session = SessionId::parse(&row.to_session)?;
                let created_at = TimestampMs::new(row.created_at_ms)?;
                let (state, waited_seconds) = match DeliveryState::parse(&row.delivery_state)? {
                    DeliveryState::Delivered => {
                        let delivered_raw = row.delivered_at_ms.ok_or_else(|| {
                            DomainError::InvalidDeliveryState {
                                value: "delivered without delivered_at".to_owned(),
                            }
                        })?;
                        let delivered_at = TimestampMs::new(delivered_raw)?;
                        (
                            ResolvedOutboundState::Delivered,
                            Some(elapsed_ms_since(delivered_at, created_at) / 1_000),
                        )
                    }
                    DeliveryState::Revoked => (ResolvedOutboundState::Revoked, None),
                    state @ (DeliveryState::QueuedForPeer | DeliveryState::Pending) => {
                        return Err(StorageError::Domain(DomainError::InvalidDeliveryState {
                            value: state.as_str().to_owned(),
                        }));
                    }
                };
                Ok(ResolvedOutboundSummary {
                    message_id,
                    to_session,
                    thread_id: row.thread_id,
                    state,
                    waited_seconds,
                })
            })
            .collect::<Result<Vec<_>, StorageError>>()?;

        if !resolved.is_empty() {
            let mut update = tx.prepare(
                "UPDATE messages
                 SET unread_resolved_notified_at_ms = ?1
                 WHERE id = ?2
                   AND from_session = ?3
                   AND unread_surfaced_at_ms IS NOT NULL
                   AND unread_resolved_notified_at_ms IS NULL
                   AND delivery_state IN ('delivered', 'revoked')",
            )?;
            for item in &resolved {
                update.execute(params![
                    now.as_i64(),
                    item.message_id.as_i64(),
                    from_session.as_str(),
                ])?;
            }
        }

        tx.commit()?;
        Ok(resolved)
    }
}

fn claim_due_alerts_in_tx(
    tx: &rusqlite::Transaction<'_>,
    kind: AlertSweepKind,
    now: TimestampMs,
    limit: usize,
) -> Result<Vec<MessageRecord>, StorageError> {
    let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);

    let due_rows: Vec<RawMessageRow> = match kind {
        AlertSweepKind::UnreadTimeout => {
            let mut rows = {
                let mut stmt = tx.prepare(SQL_SELECT_DUE_UNREAD_ALERTS)?;
                let mapped =
                    stmt.query_map(params![now.as_i64(), limit_i64], RawMessageRow::from_row)?;
                mapped.collect::<Result<Vec<_>, _>>()?
            };
            let queued_rows = {
                let mut stmt = tx.prepare(SQL_SELECT_DUE_QUEUED_UNREAD_ALERTS)?;
                let mapped =
                    stmt.query_map(params![now.as_i64(), limit_i64], RawMessageRow::from_row)?;
                mapped.collect::<Result<Vec<_>, _>>()?
            };
            rows.extend(queued_rows);
            rows
        }
        AlertSweepKind::AckExpiry => {
            let mut stmt = tx.prepare(SQL_SELECT_DUE_ACK_EXPIRY_ALERTS)?;
            let mapped =
                stmt.query_map(params![now.as_i64(), limit_i64], RawMessageRow::from_row)?;
            mapped.collect::<Result<Vec<_>, _>>()?
        }
    };

    let mut claimed: Vec<MessageRecord> = due_rows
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

    if matches!(kind, AlertSweepKind::UnreadTimeout) {
        claimed.sort_by(|a, b| {
            a.unread_alert_at
                .cmp(&b.unread_alert_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        claimed.truncate(limit);
    }

    if !claimed.is_empty() {
        let update_sql = match kind {
            AlertSweepKind::UnreadTimeout => {
                "UPDATE messages
                 SET unread_alert_sent_at_ms = ?1
                 WHERE id = ?2
                   AND delivery_state IN ('queued_for_peer', 'pending')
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
                SQL_SELECT_MESSAGE_BY_IDEMPOTENCY,
                params![input.from_session.as_str(), key.as_str()],
                RawMessageRow::from_row,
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
            unread_surfaced_at: None,
            unread_resolved_notified_at: None,
            origin_node: None,
            origin_message_id: None,
            envelope_id: None,
        },
        deduplicated: false,
    })
}

pub(super) fn touch_session_activity_in_tx(
    tx: &rusqlite::Transaction<'_>,
    session_id: &SessionId,
    now: TimestampMs,
) -> Result<(), StorageError> {
    tx.execute(
        "UPDATE sessions
         SET last_seen_at_ms = MAX(last_seen_at_ms, ?1),
             exited_at_ms = NULL
         WHERE session_id = ?2
           AND (last_seen_at_ms < ?1 OR exited_at_ms IS NOT NULL)",
        params![now.as_i64(), session_id.as_str()],
    )?;
    Ok(())
}
