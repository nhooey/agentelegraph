//! Transactional SQLite persistence for `federation_outbox` and cross-node message ingest.

use std::collections::BTreeSet;

use rusqlite::{OptionalExtension, Row, TransactionBehavior, params};

use crate::core::state::verify_outbound_target_node;
use crate::core::{
    AckRelayEnvelopesInput, AckState, ApplyDeliveryReceiptInput, ApplyDeliveryReceiptStatus,
    ApplyFederatedAckInput, ApplyFederatedAckStatus, ApplyRemoteRevokeRequestInput,
    ApplyRemoteRevokeStatus, ClaimOutboxEntriesInput, DeliveryState, DeliveryStatus, DomainError,
    EnqueueFederatedSendInput, EnqueueRelayEnvelopeInput, EnvelopeId,
    FederationDeliveryReceiptPayload, FederationEnvelopeKind, FederationOutboxEntry,
    FederationOutboxState, FederationRevokeAction, FederationRevokePayload, IdempotencyKey,
    IngestFederatedMessageInput, MarkOutboxDeliveredInput, MarkOutboxFailedInput,
    MarkOutboxRetryInput, MessageBody, MessageId, MessageRecord, NodeId, OutboxId,
    PullRelayEnvelopesInput, ReconcileOriginRevokeInput, ReconcileOriginRevokeStatus,
    RelayRevokeInput, RelayRevokeStatus, TimestampMs, next_ack_deadline_on_ack,
    normalize_optional_text, validate_ack_note, validate_ack_transition,
    validate_outbox_payload_json, validate_send_ack_lease,
};
use crate::storage::{
    OutboxDeliveryOutcome, StorageError, StoredFederatedSend, StoredMessage, StoredOutboxEntry,
};

use super::SqliteStore;
use super::messages::{
    RawMessageRow, SQL_SELECT_MESSAGE_BY_ID, SQL_SELECT_MESSAGE_BY_IDEMPOTENCY,
    SQL_SELECT_MESSAGE_BY_ORIGIN_ENVELOPE, touch_session_activity_in_tx,
};

macro_rules! outbox_cols {
    () => {
        "id, envelope_kind, target_node, next_hop_node, origin_node, origin_message_id, envelope_id, local_message_id, payload_json, state, attempts, next_attempt_at_ms, last_error, created_at_ms, updated_at_ms"
    };
}

pub(super) const SQL_SELECT_OUTBOX_BY_ID: &str = concat!(
    "SELECT ",
    outbox_cols!(),
    " FROM federation_outbox WHERE id = ?1"
);

pub(super) const SQL_SELECT_OUTBOX_BY_DEDUP: &str = concat!(
    "SELECT ",
    outbox_cols!(),
    " FROM federation_outbox
WHERE origin_node = ?1
  AND envelope_id = ?2
  AND envelope_kind = ?3
  AND target_node = ?4
LIMIT 1"
);

const SQL_SELECT_OUTBOX_BY_LOCAL_MESSAGE: &str = concat!(
    "SELECT ",
    outbox_cols!(),
    " FROM federation_outbox
WHERE local_message_id = ?1
  AND envelope_kind = ?2
  AND target_node = ?3
LIMIT 1"
);

const SQL_SELECT_PENDING_REVERSE_OUTBOX: &str = concat!(
    "SELECT ",
    outbox_cols!(),
    " FROM federation_outbox
WHERE local_message_id = ?1
  AND envelope_kind = ?2
  AND target_node = ?3
  AND state = 'pending'
ORDER BY id ASC
LIMIT 1"
);

const SQL_SELECT_PAIRED_MESSAGE_OUTBOX: &str = concat!(
    "SELECT ",
    outbox_cols!(),
    " FROM federation_outbox
WHERE local_message_id = ?1
  AND envelope_kind = 'message'
ORDER BY id ASC
LIMIT 1"
);

pub(super) struct OutboxInsertParams {
    pub(super) envelope_kind: FederationEnvelopeKind,
    pub(super) target_node: NodeId,
    pub(super) next_hop_node: NodeId,
    pub(super) origin_node: NodeId,
    pub(super) origin_message_id: Option<MessageId>,
    pub(super) envelope_id: EnvelopeId,
    pub(super) local_message_id: Option<MessageId>,
    pub(super) payload_json: String,
    pub(super) now: TimestampMs,
}

pub(super) fn select_paired_message_outbox_in_tx(
    tx: &rusqlite::Transaction<'_>,
    local_message_id: MessageId,
) -> Result<Option<FederationOutboxEntry>, StorageError> {
    tx.query_row(
        SQL_SELECT_PAIRED_MESSAGE_OUTBOX,
        params![local_message_id.as_i64()],
        RawOutboxRow::from_row,
    )
    .optional()?
    .map(RawOutboxRow::into_entry)
    .transpose()
}

pub(super) fn insert_outbox_entry_in_tx(
    tx: &rusqlite::Transaction<'_>,
    input: OutboxInsertParams,
) -> Result<(FederationOutboxEntry, bool), StorageError> {
    if let Some(existing_row) = tx
        .query_row(
            SQL_SELECT_OUTBOX_BY_DEDUP,
            params![
                input.origin_node.as_str(),
                input.envelope_id.as_str(),
                input.envelope_kind.as_str(),
                input.target_node.as_str(),
            ],
            RawOutboxRow::from_row,
        )
        .optional()?
    {
        return Ok((existing_row.into_entry()?, true));
    }

    tx.execute(
        "INSERT INTO federation_outbox (
            envelope_kind,
            target_node,
            next_hop_node,
            origin_node,
            origin_message_id,
            envelope_id,
            local_message_id,
            payload_json,
            state,
            attempts,
            next_attempt_at_ms,
            last_error,
            created_at_ms,
            updated_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'pending', 0, ?9, NULL, ?9, ?9)",
        params![
            input.envelope_kind.as_str(),
            input.target_node.as_str(),
            input.next_hop_node.as_str(),
            input.origin_node.as_str(),
            input.origin_message_id.map(MessageId::as_i64),
            input.envelope_id.as_str(),
            input.local_message_id.map(MessageId::as_i64),
            &input.payload_json,
            input.now.as_i64(),
        ],
    )?;
    let outbox_id = OutboxId::new(tx.last_insert_rowid())?;

    Ok((
        FederationOutboxEntry {
            id: outbox_id,
            envelope_kind: input.envelope_kind,
            target_node: input.target_node,
            next_hop_node: input.next_hop_node,
            origin_node: input.origin_node,
            origin_message_id: input.origin_message_id,
            envelope_id: input.envelope_id,
            local_message_id: input.local_message_id,
            payload_json: input.payload_json,
            state: FederationOutboxState::Pending,
            attempts: 0,
            next_attempt_at: input.now,
            last_error: None,
            created_at: input.now,
            updated_at: input.now,
        },
        false,
    ))
}

fn reuse_pending_or_insert_reverse_outbox_in_tx(
    tx: &rusqlite::Transaction<'_>,
    local_message_id: MessageId,
    input: OutboxInsertParams,
) -> Result<FederationOutboxEntry, StorageError> {
    if let Some(existing_row) = tx
        .query_row(
            SQL_SELECT_PENDING_REVERSE_OUTBOX,
            params![
                local_message_id.as_i64(),
                input.envelope_kind.as_str(),
                input.target_node.as_str(),
            ],
            RawOutboxRow::from_row,
        )
        .optional()?
    {
        return existing_row.into_entry();
    }
    let (entry, _dedup) = insert_outbox_entry_in_tx(tx, input)?;
    Ok(entry)
}

fn settle_origin_outbox_for_delivery_in_tx(
    tx: &rusqlite::Transaction<'_>,
    message_id: MessageId,
    revoke_outbox_id: Option<OutboxId>,
    now: TimestampMs,
) -> Result<(), StorageError> {
    mark_optional_revoke_outbox_delivered_in_tx(tx, revoke_outbox_id, now)?;
    tx.execute(
        "UPDATE federation_outbox
         SET state = 'delivered',
             last_error = NULL,
             updated_at_ms = ?1
         WHERE local_message_id = ?2
           AND envelope_kind = 'message'
           AND state IN ('pending', 'relayed')",
        params![now.as_i64(), message_id.as_i64()],
    )?;
    tx.execute(
        "UPDATE federation_outbox
         SET state = 'cancelled',
             updated_at_ms = ?1
         WHERE local_message_id = ?2
           AND envelope_kind = 'revoke'
           AND state IN ('pending', 'relayed')",
        params![now.as_i64(), message_id.as_i64()],
    )?;
    Ok(())
}

fn settle_origin_outbox_for_revoke_in_tx(
    tx: &rusqlite::Transaction<'_>,
    message_id: MessageId,
    revoke_outbox_id: Option<OutboxId>,
    now: TimestampMs,
) -> Result<(), StorageError> {
    if let Some(oid) = revoke_outbox_id {
        tx.execute(
            "UPDATE federation_outbox
             SET state = 'delivered',
                 last_error = NULL,
                 updated_at_ms = ?1
             WHERE id = ?2
               AND state IN ('pending', 'relayed')",
            params![now.as_i64(), oid.as_i64()],
        )?;
    }
    tx.execute(
        "UPDATE federation_outbox
         SET state = 'cancelled',
             updated_at_ms = ?1
         WHERE local_message_id = ?2
           AND envelope_kind = 'message'
           AND state IN ('pending', 'relayed')",
        params![now.as_i64(), message_id.as_i64()],
    )?;
    tx.execute(
        "UPDATE federation_outbox
         SET state = 'delivered',
             last_error = NULL,
             updated_at_ms = ?1
         WHERE local_message_id = ?2
           AND envelope_kind = 'revoke'
           AND state IN ('pending', 'relayed')",
        params![now.as_i64(), message_id.as_i64()],
    )?;
    Ok(())
}

fn mark_optional_revoke_outbox_delivered_in_tx(
    tx: &rusqlite::Transaction<'_>,
    revoke_outbox_id: Option<OutboxId>,
    now: TimestampMs,
) -> Result<(), StorageError> {
    if let Some(oid) = revoke_outbox_id {
        tx.execute(
            "UPDATE federation_outbox
             SET state = 'delivered',
                 last_error = NULL,
                 updated_at_ms = ?1
             WHERE id = ?2
               AND state IN ('pending', 'relayed')",
            params![now.as_i64(), oid.as_i64()],
        )?;
    }
    Ok(())
}

pub(super) const SQL_CLAIM_DUE_OUTBOX_FOR_HOP: &str = concat!(
    "SELECT ",
    outbox_cols!(),
    " FROM federation_outbox
WHERE next_hop_node = ?1
  AND state = 'pending'
  AND next_attempt_at_ms <= ?2
ORDER BY next_attempt_at_ms ASC, id ASC
LIMIT ?3"
);

pub(super) const SQL_CLAIM_DUE_OUTBOX_ALL: &str = concat!(
    "SELECT ",
    outbox_cols!(),
    " FROM federation_outbox
WHERE state = 'pending'
  AND next_attempt_at_ms <= ?1
ORDER BY next_attempt_at_ms ASC, id ASC
LIMIT ?2"
);

pub(super) const SQL_PULL_RELAY_ENVELOPES: &str = concat!(
    "SELECT ",
    outbox_cols!(),
    " FROM federation_outbox
WHERE target_node = ?1
  AND next_hop_node = ?1
  AND state = 'pending'
  AND (?2 IS NULL OR id > ?2)
ORDER BY id ASC
LIMIT ?3"
);

const SQL_LIST_OUTBOX_ALL: &str = concat!(
    "SELECT ",
    outbox_cols!(),
    " FROM federation_outbox ORDER BY id ASC LIMIT ?1"
);

const SQL_LIST_OUTBOX_BY_STATE: &str = concat!(
    "SELECT ",
    outbox_cols!(),
    " FROM federation_outbox WHERE state = ?1 ORDER BY id ASC LIMIT ?2"
);

struct RawOutboxRow {
    id: i64,
    envelope_kind: String,
    target_node: String,
    next_hop_node: String,
    origin_node: String,
    origin_message_id: Option<i64>,
    envelope_id: String,
    local_message_id: Option<i64>,
    payload_json: String,
    state: String,
    attempts: i64,
    next_attempt_at_ms: i64,
    last_error: Option<String>,
    created_at_ms: i64,
    updated_at_ms: i64,
}

impl RawOutboxRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            envelope_kind: row.get(1)?,
            target_node: row.get(2)?,
            next_hop_node: row.get(3)?,
            origin_node: row.get(4)?,
            origin_message_id: row.get(5)?,
            envelope_id: row.get(6)?,
            local_message_id: row.get(7)?,
            payload_json: row.get(8)?,
            state: row.get(9)?,
            attempts: row.get(10)?,
            next_attempt_at_ms: row.get(11)?,
            last_error: row.get(12)?,
            created_at_ms: row.get(13)?,
            updated_at_ms: row.get(14)?,
        })
    }

    fn into_entry(self) -> Result<FederationOutboxEntry, StorageError> {
        if self.attempts < 0 {
            return Err(StorageError::Domain(
                DomainError::InvalidFederationOutboxState {
                    value: format!("negative attempts ({})", self.attempts),
                },
            ));
        }
        Ok(FederationOutboxEntry {
            id: OutboxId::new(self.id)?,
            envelope_kind: FederationEnvelopeKind::parse(&self.envelope_kind)?,
            target_node: NodeId::parse(&self.target_node)?,
            next_hop_node: NodeId::parse(&self.next_hop_node)?,
            origin_node: NodeId::parse(&self.origin_node)?,
            origin_message_id: self.origin_message_id.map(MessageId::new).transpose()?,
            envelope_id: EnvelopeId::parse(&self.envelope_id)?,
            local_message_id: self.local_message_id.map(MessageId::new).transpose()?,
            payload_json: self.payload_json,
            state: FederationOutboxState::parse(&self.state)?,
            attempts: u32::try_from(self.attempts).unwrap_or(u32::MAX),
            next_attempt_at: TimestampMs::new(self.next_attempt_at_ms)?,
            last_error: self.last_error,
            created_at: TimestampMs::new(self.created_at_ms)?,
            updated_at: TimestampMs::new(self.updated_at_ms)?,
        })
    }
}

impl SqliteStore {
    pub(super) fn enqueue_federated_send_sql(
        &mut self,
        input: EnqueueFederatedSendInput,
    ) -> Result<StoredFederatedSend, StorageError> {
        let body = MessageBody::parse(&input.body)?;
        let thread_id = normalize_optional_text(input.thread_id.as_deref());
        let ack_timeout_seconds =
            validate_send_ack_lease(input.require_ack, input.ack_timeout_seconds)?;
        validate_outbox_payload_json(&input.payload_json)?;
        let ack_timeout_sql =
            ack_timeout_seconds.map(|secs| i64::try_from(secs).unwrap_or(i64::MAX));
        let metadata_json = serde_json::to_string(&input.metadata)?;

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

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
            ) && existing.origin_node.as_ref() == Some(&input.origin_node)
                && let Some(existing_outbox_row) = tx
                    .query_row(
                        SQL_SELECT_OUTBOX_BY_LOCAL_MESSAGE,
                        params![
                            existing.id.as_i64(),
                            FederationEnvelopeKind::Message.as_str(),
                            input.target_node.as_str(),
                        ],
                        RawOutboxRow::from_row,
                    )
                    .optional()?
            {
                let existing_outbox = existing_outbox_row.into_entry()?;
                touch_session_activity_in_tx(&tx, &input.from_session, input.now)?;
                tx.commit()?;
                return Ok(StoredFederatedSend {
                    message: existing,
                    outbox: existing_outbox,
                    deduplicated: true,
                });
            }
            return Err(StorageError::Domain(DomainError::IdempotencyConflict {
                idempotency_key: key.clone(),
                existing_message_id: existing.id,
            }));
        }

        let duplicate_in_messages: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM messages
                 WHERE origin_node = ?1
                   AND envelope_id = ?2
                   AND origin_node IS NOT NULL
                   AND envelope_id IS NOT NULL
                 LIMIT 1",
                params![input.origin_node.as_str(), input.envelope_id.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        let duplicate_in_outbox: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM federation_outbox
                 WHERE origin_node = ?1
                   AND envelope_id = ?2
                   AND envelope_kind = ?3
                   AND target_node = ?4
                 LIMIT 1",
                params![
                    input.origin_node.as_str(),
                    input.envelope_id.as_str(),
                    FederationEnvelopeKind::Message.as_str(),
                    input.target_node.as_str(),
                ],
                |row| row.get(0),
            )
            .optional()?;
        if duplicate_in_messages.is_some() || duplicate_in_outbox.is_some() {
            return Err(StorageError::Domain(DomainError::DuplicateEnvelope {
                origin_node: input.origin_node,
                envelope_id: input.envelope_id,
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
                unread_alert_sent_at_ms,
                origin_node,
                origin_message_id,
                envelope_id
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'queued_for_peer', ?7, NULL, ?8, ?9, NULL, 0, ?10, NULL, ?11, NULL, ?12)",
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
                input.origin_node.as_str(),
                input.envelope_id.as_str(),
            ],
        )?;
        let message_id = MessageId::new(tx.last_insert_rowid())?;

        tx.execute(
            "INSERT INTO federation_outbox (
                envelope_kind,
                target_node,
                next_hop_node,
                origin_node,
                origin_message_id,
                envelope_id,
                local_message_id,
                payload_json,
                state,
                attempts,
                next_attempt_at_ms,
                last_error,
                created_at_ms,
                updated_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'pending', 0, ?9, NULL, ?9, ?9)",
            params![
                FederationEnvelopeKind::Message.as_str(),
                input.target_node.as_str(),
                input.next_hop_node.as_str(),
                input.origin_node.as_str(),
                message_id.as_i64(),
                input.envelope_id.as_str(),
                message_id.as_i64(),
                &input.payload_json,
                input.now.as_i64(),
            ],
        )?;
        let outbox_id = OutboxId::new(tx.last_insert_rowid())?;

        touch_session_activity_in_tx(&tx, &input.from_session, input.now)?;
        tx.commit()?;

        let message = MessageRecord {
            id: message_id,
            from_session: input.from_session,
            to_session: input.to_session,
            thread_id,
            idempotency_key: input.idempotency_key,
            body: body.into_inner(),
            metadata: input.metadata,
            status: DeliveryStatus::QueuedForPeer,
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
            origin_node: Some(input.origin_node.clone()),
            origin_message_id: None,
            envelope_id: Some(input.envelope_id.clone()),
        };

        let outbox = FederationOutboxEntry {
            id: outbox_id,
            envelope_kind: FederationEnvelopeKind::Message,
            target_node: input.target_node,
            next_hop_node: input.next_hop_node,
            origin_node: input.origin_node,
            origin_message_id: Some(message_id),
            envelope_id: input.envelope_id,
            local_message_id: Some(message_id),
            payload_json: input.payload_json,
            state: FederationOutboxState::Pending,
            attempts: 0,
            next_attempt_at: input.now,
            last_error: None,
            created_at: input.now,
            updated_at: input.now,
        };

        Ok(StoredFederatedSend {
            message,
            outbox,
            deduplicated: false,
        })
    }

    pub(super) fn ingest_federated_message_sql(
        &mut self,
        input: IngestFederatedMessageInput,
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

        if let Some(existing_row) = tx
            .query_row(
                SQL_SELECT_MESSAGE_BY_ORIGIN_ENVELOPE,
                params![input.origin_node.as_str(), input.envelope_id.as_str()],
                RawMessageRow::from_row,
            )
            .optional()?
        {
            let existing = existing_row.into_record()?;
            tx.commit()?;
            return Ok(StoredMessage {
                message: existing,
                deduplicated: true,
            });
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
                unread_alert_sent_at_ms,
                origin_node,
                origin_message_id,
                envelope_id
             ) VALUES (?1, ?2, ?3, NULL, ?4, ?5, 'pending', ?6, NULL, ?7, ?8, NULL, 0, NULL, NULL, ?9, ?10, ?11)",
            params![
                input.from_session.as_str(),
                input.to_session.as_str(),
                thread_id.as_deref(),
                body.as_str(),
                &metadata_json,
                input.now.as_i64(),
                i64::from(input.require_ack),
                ack_timeout_sql,
                input.origin_node.as_str(),
                input.origin_message_id.map(MessageId::as_i64),
                input.envelope_id.as_str(),
            ],
        )?;
        let message_id = MessageId::new(tx.last_insert_rowid())?;
        tx.commit()?;

        Ok(StoredMessage {
            message: MessageRecord {
                id: message_id,
                from_session: input.from_session,
                to_session: input.to_session,
                thread_id,
                idempotency_key: None,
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
                unread_alert_at: None,
                unread_alert_sent_at: None,
                ack_expiry_alert_sent_at: None,
                unread_surfaced_at: None,
                unread_resolved_notified_at: None,
                origin_node: Some(input.origin_node),
                origin_message_id: input.origin_message_id,
                envelope_id: Some(input.envelope_id),
            },
            deduplicated: false,
        })
    }

    pub(super) fn enqueue_relay_envelope_sql(
        &mut self,
        input: EnqueueRelayEnvelopeInput,
    ) -> Result<StoredOutboxEntry, StorageError> {
        validate_outbox_payload_json(&input.payload_json)?;

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        if let Some(existing_row) = tx
            .query_row(
                SQL_SELECT_OUTBOX_BY_DEDUP,
                params![
                    input.origin_node.as_str(),
                    input.envelope_id.as_str(),
                    input.envelope_kind.as_str(),
                    input.target_node.as_str(),
                ],
                RawOutboxRow::from_row,
            )
            .optional()?
        {
            let existing = existing_row.into_entry()?;
            tx.commit()?;
            return Ok(StoredOutboxEntry {
                entry: existing,
                deduplicated: true,
            });
        }

        tx.execute(
            "INSERT INTO federation_outbox (
                envelope_kind,
                target_node,
                next_hop_node,
                origin_node,
                origin_message_id,
                envelope_id,
                local_message_id,
                payload_json,
                state,
                attempts,
                next_attempt_at_ms,
                last_error,
                created_at_ms,
                updated_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, 'pending', 0, ?8, NULL, ?8, ?8)",
            params![
                input.envelope_kind.as_str(),
                input.target_node.as_str(),
                input.next_hop_node.as_str(),
                input.origin_node.as_str(),
                input.origin_message_id.map(MessageId::as_i64),
                input.envelope_id.as_str(),
                &input.payload_json,
                input.now.as_i64(),
            ],
        )?;
        let outbox_id = OutboxId::new(tx.last_insert_rowid())?;
        tx.commit()?;

        Ok(StoredOutboxEntry {
            entry: FederationOutboxEntry {
                id: outbox_id,
                envelope_kind: input.envelope_kind,
                target_node: input.target_node,
                next_hop_node: input.next_hop_node,
                origin_node: input.origin_node,
                origin_message_id: input.origin_message_id,
                envelope_id: input.envelope_id,
                local_message_id: None,
                payload_json: input.payload_json,
                state: FederationOutboxState::Pending,
                attempts: 0,
                next_attempt_at: input.now,
                last_error: None,
                created_at: input.now,
                updated_at: input.now,
            },
            deduplicated: false,
        })
    }

    pub(super) fn claim_due_outbox_entries_sql(
        &mut self,
        input: &ClaimOutboxEntriesInput,
    ) -> Result<Vec<FederationOutboxEntry>, StorageError> {
        if input.limit == 0 {
            return Ok(Vec::new());
        }
        let limit_i64 = i64::try_from(input.limit).unwrap_or(i64::MAX);
        let lease_until = input.now.saturating_add_ms(input.claim_lease_ms);

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let due_rows: Vec<RawOutboxRow> = match input.next_hop_node.as_ref() {
            Some(hop) => {
                let mut stmt = tx.prepare(SQL_CLAIM_DUE_OUTBOX_FOR_HOP)?;
                let mapped = stmt.query_map(
                    params![hop.as_str(), input.now.as_i64(), limit_i64],
                    RawOutboxRow::from_row,
                )?;
                mapped.collect::<Result<Vec<_>, _>>()?
            }
            None => {
                let mut stmt = tx.prepare(SQL_CLAIM_DUE_OUTBOX_ALL)?;
                let mapped = stmt.query_map(
                    params![input.now.as_i64(), limit_i64],
                    RawOutboxRow::from_row,
                )?;
                mapped.collect::<Result<Vec<_>, _>>()?
            }
        };

        let claimed: Vec<FederationOutboxEntry> = due_rows
            .into_iter()
            .map(|row| {
                let mut entry = row.into_entry()?;
                entry.next_attempt_at = lease_until;
                entry.updated_at = input.now;
                Ok(entry)
            })
            .collect::<Result<Vec<_>, StorageError>>()?;

        if !claimed.is_empty() {
            let mut update = tx.prepare(
                "UPDATE federation_outbox
                 SET next_attempt_at_ms = ?1,
                     updated_at_ms = ?2
                 WHERE id = ?3 AND state = 'pending'",
            )?;
            for entry in &claimed {
                update.execute(params![
                    lease_until.as_i64(),
                    input.now.as_i64(),
                    entry.id.as_i64(),
                ])?;
            }
        }

        tx.commit()?;
        Ok(claimed)
    }

    pub(super) fn mark_outbox_delivered_sql(
        &mut self,
        input: MarkOutboxDeliveredInput,
    ) -> Result<OutboxDeliveryOutcome, StorageError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let Some(row) = tx
            .query_row(
                SQL_SELECT_OUTBOX_BY_ID,
                params![input.outbox_id.as_i64()],
                RawOutboxRow::from_row,
            )
            .optional()?
        else {
            return Err(StorageError::Domain(DomainError::UnknownOutboxEntry {
                outbox_id: input.outbox_id,
            }));
        };
        let existing = row.into_entry()?;
        let target_state = if input.destination_confirmed {
            FederationOutboxState::Delivered
        } else {
            FederationOutboxState::Relayed
        };
        existing
            .state
            .validate_transition(input.outbox_id, target_state)?;

        let relayed_hop = (!input.destination_confirmed)
            .then_some(input.next_hop_node)
            .flatten();
        let effective_next_hop = relayed_hop
            .clone()
            .unwrap_or_else(|| existing.next_hop_node.clone());

        tx.execute(
            "UPDATE federation_outbox
             SET state = ?1,
                 next_hop_node = ?2,
                 last_error = NULL,
                 updated_at_ms = ?3
             WHERE id = ?4",
            params![
                target_state.as_str(),
                effective_next_hop.as_str(),
                input.now.as_i64(),
                input.outbox_id.as_i64(),
            ],
        )?;

        if let Some(ref hop) = relayed_hop
            && existing.envelope_kind == FederationEnvelopeKind::Message
            && let Some(msg_id) = existing.local_message_id
        {
            tx.execute(
                "UPDATE federation_outbox
                 SET next_hop_node = ?1,
                     updated_at_ms = ?2
                 WHERE local_message_id = ?3
                   AND envelope_kind = 'revoke'
                   AND state = 'pending'",
                params![hop.as_str(), input.now.as_i64(), msg_id.as_i64()],
            )?;
        }

        let local_message = if let Some(msg_id) = existing.local_message_id {
            if input.destination_confirmed
                && existing.envelope_kind == FederationEnvelopeKind::Message
            {
                tx.execute(
                    "UPDATE messages
                     SET delivery_state = 'pending',
                         ack_deadline_at_ms = NULL
                     WHERE id = ?1 AND delivery_state = 'queued_for_peer'",
                    params![msg_id.as_i64()],
                )?;
            }
            tx.query_row(
                SQL_SELECT_MESSAGE_BY_ID,
                params![msg_id.as_i64()],
                RawMessageRow::from_row,
            )
            .optional()?
            .map(RawMessageRow::into_record)
            .transpose()?
        } else {
            None
        };

        tx.commit()?;

        Ok(OutboxDeliveryOutcome {
            entry: FederationOutboxEntry {
                state: target_state,
                next_hop_node: effective_next_hop,
                last_error: None,
                updated_at: input.now,
                ..existing
            },
            local_message,
        })
    }

    pub(super) fn mark_outbox_retry_sql(
        &mut self,
        input: MarkOutboxRetryInput,
    ) -> Result<FederationOutboxEntry, StorageError> {
        let last_error = normalize_optional_text(Some(&input.last_error));
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let Some(row) = tx
            .query_row(
                SQL_SELECT_OUTBOX_BY_ID,
                params![input.outbox_id.as_i64()],
                RawOutboxRow::from_row,
            )
            .optional()?
        else {
            return Err(StorageError::Domain(DomainError::UnknownOutboxEntry {
                outbox_id: input.outbox_id,
            }));
        };
        let existing = row.into_entry()?;
        existing
            .state
            .validate_transition(input.outbox_id, FederationOutboxState::Pending)?;

        let next_attempts = existing.attempts.saturating_add(1);
        let next_hop_node = input
            .next_hop_node
            .unwrap_or_else(|| existing.next_hop_node.clone());

        tx.execute(
            "UPDATE federation_outbox
             SET next_hop_node = ?1,
                 attempts = ?2,
                 next_attempt_at_ms = ?3,
                 last_error = ?4,
                 updated_at_ms = ?5
             WHERE id = ?6 AND state = 'pending'",
            params![
                next_hop_node.as_str(),
                i64::from(next_attempts),
                input.next_attempt_at.as_i64(),
                last_error.as_deref(),
                input.now.as_i64(),
                input.outbox_id.as_i64(),
            ],
        )?;
        tx.commit()?;

        Ok(FederationOutboxEntry {
            next_hop_node,
            attempts: next_attempts,
            next_attempt_at: input.next_attempt_at,
            last_error,
            updated_at: input.now,
            ..existing
        })
    }

    pub(super) fn mark_outbox_failed_sql(
        &mut self,
        input: MarkOutboxFailedInput,
    ) -> Result<FederationOutboxEntry, StorageError> {
        let last_error = normalize_optional_text(Some(&input.last_error));
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let Some(row) = tx
            .query_row(
                SQL_SELECT_OUTBOX_BY_ID,
                params![input.outbox_id.as_i64()],
                RawOutboxRow::from_row,
            )
            .optional()?
        else {
            return Err(StorageError::Domain(DomainError::UnknownOutboxEntry {
                outbox_id: input.outbox_id,
            }));
        };
        let existing = row.into_entry()?;
        existing
            .state
            .validate_transition(input.outbox_id, FederationOutboxState::DeadLetter)?;

        let next_attempts = existing.attempts.saturating_add(1);
        tx.execute(
            "UPDATE federation_outbox
             SET state = 'dead_letter',
                 attempts = ?1,
                 last_error = ?2,
                 updated_at_ms = ?3
             WHERE id = ?4 AND state = 'pending'",
            params![
                i64::from(next_attempts),
                last_error.as_deref(),
                input.now.as_i64(),
                input.outbox_id.as_i64(),
            ],
        )?;
        tx.commit()?;

        Ok(FederationOutboxEntry {
            state: FederationOutboxState::DeadLetter,
            attempts: next_attempts,
            last_error,
            updated_at: input.now,
            ..existing
        })
    }

    pub(super) fn pull_relay_envelopes_sql(
        &self,
        input: &PullRelayEnvelopesInput,
    ) -> Result<Vec<FederationOutboxEntry>, StorageError> {
        if input.limit == 0 {
            return Ok(Vec::new());
        }
        let limit_i64 = i64::try_from(input.limit).unwrap_or(i64::MAX);
        let mut stmt = self.conn.prepare(SQL_PULL_RELAY_ENVELOPES)?;
        let mapped = stmt.query_map(
            params![
                input.target_node.as_str(),
                input.after_id.map(OutboxId::as_i64),
                limit_i64,
            ],
            RawOutboxRow::from_row,
        )?;
        let rows = mapped.collect::<Result<Vec<_>, _>>()?;
        rows.into_iter().map(RawOutboxRow::into_entry).collect()
    }

    pub(super) fn ack_relay_envelopes_sql(
        &mut self,
        input: AckRelayEnvelopesInput,
    ) -> Result<usize, StorageError> {
        let targets: BTreeSet<OutboxId> = input.outbox_ids.into_iter().collect();
        if targets.is_empty() {
            return Ok(0);
        }

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut acked_count = 0usize;
        {
            let mut select_stmt = tx.prepare(
                "SELECT envelope_kind, local_message_id
                 FROM federation_outbox
                 WHERE id = ?1
                   AND target_node = ?2
                   AND next_hop_node = ?2
                   AND state = 'pending'",
            )?;
            let mut update_outbox = tx.prepare(
                "UPDATE federation_outbox
                 SET state = 'delivered',
                     last_error = NULL,
                     updated_at_ms = ?1
                 WHERE id = ?2
                   AND target_node = ?3
                   AND next_hop_node = ?3
                   AND state = 'pending'",
            )?;
            let mut promote_msg = tx.prepare(
                "UPDATE messages
                 SET delivery_state = 'pending',
                     ack_deadline_at_ms = NULL
                 WHERE id = ?1 AND delivery_state = 'queued_for_peer'",
            )?;

            for outbox_id in targets {
                let matched: Option<(String, Option<i64>)> = select_stmt
                    .query_row(
                        params![outbox_id.as_i64(), input.target_node.as_str()],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                let Some((kind_raw, local_message_id)) = matched else {
                    continue;
                };
                let updated = update_outbox.execute(params![
                    input.now.as_i64(),
                    outbox_id.as_i64(),
                    input.target_node.as_str(),
                ])?;
                if updated > 0 {
                    acked_count = acked_count.saturating_add(updated);
                    if FederationEnvelopeKind::parse(&kind_raw)? == FederationEnvelopeKind::Message
                        && let Some(msg_id) = local_message_id
                    {
                        promote_msg.execute(params![msg_id])?;
                    }
                }
            }
        }
        tx.commit()?;
        Ok(acked_count)
    }

    pub(super) fn get_outbox_entry_sql(
        &self,
        outbox_id: OutboxId,
    ) -> Result<Option<FederationOutboxEntry>, StorageError> {
        self.conn
            .query_row(
                SQL_SELECT_OUTBOX_BY_ID,
                params![outbox_id.as_i64()],
                RawOutboxRow::from_row,
            )
            .optional()?
            .map(RawOutboxRow::into_entry)
            .transpose()
    }

    pub(super) fn list_outbox_entries_sql(
        &self,
        state: Option<FederationOutboxState>,
        limit: usize,
    ) -> Result<Vec<FederationOutboxEntry>, StorageError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows: Vec<RawOutboxRow> = match state {
            Some(expected) => {
                let mut stmt = self.conn.prepare(SQL_LIST_OUTBOX_BY_STATE)?;
                let mapped = stmt.query_map(
                    params![expected.as_str(), limit_i64],
                    RawOutboxRow::from_row,
                )?;
                mapped.collect::<Result<Vec<_>, _>>()?
            }
            None => {
                let mut stmt = self.conn.prepare(SQL_LIST_OUTBOX_ALL)?;
                let mapped = stmt.query_map(params![limit_i64], RawOutboxRow::from_row)?;
                mapped.collect::<Result<Vec<_>, _>>()?
            }
        };
        rows.into_iter().map(RawOutboxRow::into_entry).collect()
    }

    pub(super) fn apply_federated_delivery_receipt_sql(
        &mut self,
        input: ApplyDeliveryReceiptInput,
    ) -> Result<ApplyDeliveryReceiptStatus, StorageError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let Some(row) = tx
            .query_row(
                SQL_SELECT_MESSAGE_BY_ORIGIN_ENVELOPE,
                params![
                    input.local_node.as_str(),
                    input.original_envelope_id.as_str(),
                ],
                RawMessageRow::from_row,
            )
            .optional()?
        else {
            mark_optional_revoke_outbox_delivered_in_tx(&tx, input.revoke_outbox_id, input.now)?;
            tx.commit()?;
            return Ok(ApplyDeliveryReceiptStatus::NotFound);
        };

        let existing = row.into_record()?;
        verify_outbound_target_node(&existing, &input.reporting_node)?;

        if matches!(existing.status, DeliveryStatus::Delivered { .. }) {
            settle_origin_outbox_for_delivery_in_tx(
                &tx,
                existing.id,
                input.revoke_outbox_id,
                input.now,
            )?;
            tx.commit()?;
            return Ok(ApplyDeliveryReceiptStatus::AlreadyApplied(existing));
        }

        let ack_deadline_at_ms = next_ack_deadline_on_ack(
            DeliveryState::Delivered,
            existing.require_ack,
            existing.ack_timeout_seconds,
            existing.ack_state,
            input.delivered_at,
        );
        let next_delivery_attempts = existing.delivery_attempts.max(1);

        tx.execute(
            "UPDATE messages
             SET delivery_state = 'delivered',
                 delivered_at_ms = ?1,
                 revoked_at_ms = NULL,
                 ack_deadline_at_ms = ?2,
                 delivery_attempts = ?3
             WHERE id = ?4",
            params![
                input.delivered_at.as_i64(),
                ack_deadline_at_ms.map(TimestampMs::as_i64),
                i64::from(next_delivery_attempts),
                existing.id.as_i64(),
            ],
        )?;
        settle_origin_outbox_for_delivery_in_tx(
            &tx,
            existing.id,
            input.revoke_outbox_id,
            input.now,
        )?;
        tx.commit()?;

        Ok(ApplyDeliveryReceiptStatus::Applied(MessageRecord {
            status: DeliveryStatus::Delivered {
                at: input.delivered_at,
            },
            delivery_attempts: next_delivery_attempts,
            ack_deadline_at_ms,
            ack_expired: false,
            ..existing
        }))
    }

    pub(super) fn apply_federated_ack_sql(
        &mut self,
        input: ApplyFederatedAckInput,
    ) -> Result<ApplyFederatedAckStatus, StorageError> {
        let ack_note = validate_ack_note(input.ack_note.as_deref())?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let Some(row) = tx
            .query_row(
                SQL_SELECT_MESSAGE_BY_ORIGIN_ENVELOPE,
                params![
                    input.local_node.as_str(),
                    input.original_envelope_id.as_str(),
                ],
                RawMessageRow::from_row,
            )
            .optional()?
        else {
            tx.commit()?;
            return Ok(ApplyFederatedAckStatus::NotFound);
        };

        let existing = row.into_record()?;
        verify_outbound_target_node(&existing, &input.reporting_node)?;

        let (delivered_status, delivery_attempts, advanced_delivery) = match existing.status {
            DeliveryStatus::Delivered { at } => (
                DeliveryStatus::Delivered { at },
                existing.delivery_attempts,
                false,
            ),
            DeliveryStatus::QueuedForPeer
            | DeliveryStatus::Pending
            | DeliveryStatus::Revoked { .. } => (
                DeliveryStatus::Delivered {
                    at: input.delivered_at.unwrap_or(input.updated_at),
                },
                existing.delivery_attempts.max(1),
                true,
            ),
        };

        let Ok(next_ack_state) = validate_ack_transition(
            delivered_status.state(),
            existing.ack_state,
            input.ack_status,
            existing.id,
        ) else {
            tx.commit()?;
            return Ok(ApplyFederatedAckStatus::Deduplicated(existing));
        };

        if !advanced_delivery && existing.ack_state == next_ack_state {
            let stale_timestamp = existing
                .ack_updated_at_ms
                .is_some_and(|prev| input.updated_at < prev);
            let exact_duplicate = existing.ack_updated_at_ms == Some(input.updated_at)
                && existing.ack_note == ack_note;
            if stale_timestamp || exact_duplicate {
                tx.commit()?;
                return Ok(ApplyFederatedAckStatus::Deduplicated(existing));
            }
        }

        let ack_deadline_at_ms = next_ack_deadline_on_ack(
            delivered_status.state(),
            existing.require_ack,
            existing.ack_timeout_seconds,
            next_ack_state,
            input.updated_at,
        );
        let ack_expiry_alert_sent_at = if next_ack_state.is_terminal() {
            existing.ack_expiry_alert_sent_at
        } else {
            None
        };
        let delivered_at = delivered_status.delivered_at().map(TimestampMs::as_i64);

        tx.execute(
            "UPDATE messages
             SET delivery_state = 'delivered',
                 delivered_at_ms = ?1,
                 revoked_at_ms = NULL,
                 delivery_attempts = ?2,
                 ack_state = ?3,
                 ack_updated_at_ms = ?4,
                 ack_note = ?5,
                 ack_deadline_at_ms = ?6,
                 ack_expiry_alert_sent_at_ms = ?7
             WHERE id = ?8",
            params![
                delivered_at,
                i64::from(delivery_attempts),
                next_ack_state.as_str(),
                input.updated_at.as_i64(),
                ack_note.as_deref(),
                ack_deadline_at_ms.map(TimestampMs::as_i64),
                ack_expiry_alert_sent_at.map(TimestampMs::as_i64),
                existing.id.as_i64(),
            ],
        )?;
        settle_origin_outbox_for_delivery_in_tx(&tx, existing.id, None, input.now)?;
        tx.commit()?;

        Ok(ApplyFederatedAckStatus::Applied(MessageRecord {
            status: delivered_status,
            delivery_attempts,
            ack_state: next_ack_state,
            ack_updated_at_ms: Some(input.updated_at),
            ack_note,
            ack_deadline_at_ms,
            ack_expired: false,
            ack_expiry_alert_sent_at,
            ..existing
        }))
    }

    pub(super) fn apply_remote_revoke_request_sql(
        &mut self,
        input: ApplyRemoteRevokeRequestInput,
    ) -> Result<ApplyRemoteRevokeStatus, StorageError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let Some(row) = tx
            .query_row(
                SQL_SELECT_MESSAGE_BY_ORIGIN_ENVELOPE,
                params![
                    input.origin_node.as_str(),
                    input.original_envelope_id.as_str(),
                ],
                RawMessageRow::from_row,
            )
            .optional()?
        else {
            tx.commit()?;
            return Ok(ApplyRemoteRevokeStatus::NotFound);
        };

        let existing = row.into_record()?;
        match existing.status {
            DeliveryStatus::Pending => {
                tx.execute(
                    "UPDATE messages
                     SET delivery_state = 'revoked',
                         revoked_at_ms = ?1,
                         ack_deadline_at_ms = NULL
                     WHERE id = ?2 AND delivery_state = 'pending'",
                    params![input.now.as_i64(), existing.id.as_i64()],
                )?;

                let mut reverse_outbox = None;
                if let Some(cfg) = input.reverse_reply
                    && cfg.enqueue_reverse_confirm
                {
                    let payload = FederationRevokePayload {
                        original_envelope_id: input.original_envelope_id,
                        revoked_at: input.now,
                        action: FederationRevokeAction::Confirm,
                    };
                    let payload_json = serde_json::to_string(&payload)?;
                    let entry = reuse_pending_or_insert_reverse_outbox_in_tx(
                        &tx,
                        existing.id,
                        OutboxInsertParams {
                            envelope_kind: FederationEnvelopeKind::Revoke,
                            target_node: input.origin_node,
                            next_hop_node: cfg.next_hop_node,
                            origin_node: cfg.local_node,
                            origin_message_id: existing.origin_message_id,
                            envelope_id: cfg.reverse_envelope_id,
                            local_message_id: Some(existing.id),
                            payload_json,
                            now: input.now,
                        },
                    )?;
                    reverse_outbox = Some(entry);
                }

                tx.commit()?;
                Ok(ApplyRemoteRevokeStatus::Revoked {
                    message: MessageRecord {
                        status: DeliveryStatus::Revoked { at: input.now },
                        ack_deadline_at_ms: None,
                        ack_expired: false,
                        ..existing
                    },
                    reverse_outbox,
                })
            }
            DeliveryStatus::Delivered { at } => {
                let mut reverse_outbox = None;
                if let Some(cfg) = input.reverse_reply {
                    let payload = FederationDeliveryReceiptPayload {
                        original_envelope_id: input.original_envelope_id,
                        delivered_at: at,
                    };
                    let payload_json = serde_json::to_string(&payload)?;
                    let entry = reuse_pending_or_insert_reverse_outbox_in_tx(
                        &tx,
                        existing.id,
                        OutboxInsertParams {
                            envelope_kind: FederationEnvelopeKind::DeliveryReceipt,
                            target_node: input.origin_node,
                            next_hop_node: cfg.next_hop_node,
                            origin_node: cfg.local_node,
                            origin_message_id: existing.origin_message_id,
                            envelope_id: cfg.reverse_envelope_id,
                            local_message_id: Some(existing.id),
                            payload_json,
                            now: input.now,
                        },
                    )?;
                    reverse_outbox = Some(entry);
                }
                tx.commit()?;
                Ok(ApplyRemoteRevokeStatus::AlreadyDelivered {
                    message: existing,
                    delivered_at: at,
                    reverse_outbox,
                })
            }
            DeliveryStatus::Revoked { at } => {
                let mut reverse_outbox = None;
                if let Some(cfg) = input.reverse_reply
                    && cfg.enqueue_reverse_confirm
                {
                    let payload = FederationRevokePayload {
                        original_envelope_id: input.original_envelope_id,
                        revoked_at: at,
                        action: FederationRevokeAction::Confirm,
                    };
                    let payload_json = serde_json::to_string(&payload)?;
                    let entry = reuse_pending_or_insert_reverse_outbox_in_tx(
                        &tx,
                        existing.id,
                        OutboxInsertParams {
                            envelope_kind: FederationEnvelopeKind::Revoke,
                            target_node: input.origin_node,
                            next_hop_node: cfg.next_hop_node,
                            origin_node: cfg.local_node,
                            origin_message_id: existing.origin_message_id,
                            envelope_id: cfg.reverse_envelope_id,
                            local_message_id: Some(existing.id),
                            payload_json,
                            now: input.now,
                        },
                    )?;
                    reverse_outbox = Some(entry);
                }
                tx.commit()?;
                Ok(ApplyRemoteRevokeStatus::AlreadyRevoked {
                    message: existing,
                    reverse_outbox,
                })
            }
            DeliveryStatus::QueuedForPeer => {
                tx.commit()?;
                Ok(ApplyRemoteRevokeStatus::NotFound)
            }
        }
    }

    pub(super) fn reconcile_origin_revoke_sql(
        &mut self,
        input: ReconcileOriginRevokeInput,
    ) -> Result<ReconcileOriginRevokeStatus, StorageError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let Some(row) = tx
            .query_row(
                SQL_SELECT_MESSAGE_BY_ORIGIN_ENVELOPE,
                params![
                    input.local_node.as_str(),
                    input.original_envelope_id.as_str(),
                ],
                RawMessageRow::from_row,
            )
            .optional()?
        else {
            mark_optional_revoke_outbox_delivered_in_tx(&tx, input.revoke_outbox_id, input.now)?;
            tx.commit()?;
            return Ok(ReconcileOriginRevokeStatus::NotFound);
        };

        let existing = row.into_record()?;
        if let Some(ref reporter) = input.reporting_node {
            verify_outbound_target_node(&existing, reporter)?;
        }

        match existing.status {
            DeliveryStatus::QueuedForPeer | DeliveryStatus::Pending => {
                tx.execute(
                    "UPDATE messages
                     SET delivery_state = 'revoked',
                         revoked_at_ms = ?1,
                         ack_deadline_at_ms = NULL
                     WHERE id = ?2 AND delivery_state IN ('queued_for_peer', 'pending')",
                    params![input.revoked_at.as_i64(), existing.id.as_i64()],
                )?;
                settle_origin_outbox_for_revoke_in_tx(
                    &tx,
                    existing.id,
                    input.revoke_outbox_id,
                    input.now,
                )?;
                tx.commit()?;
                Ok(ReconcileOriginRevokeStatus::Revoked(MessageRecord {
                    status: DeliveryStatus::Revoked {
                        at: input.revoked_at,
                    },
                    ack_deadline_at_ms: None,
                    ack_expired: false,
                    ..existing
                }))
            }
            DeliveryStatus::Revoked { .. } => {
                settle_origin_outbox_for_revoke_in_tx(
                    &tx,
                    existing.id,
                    input.revoke_outbox_id,
                    input.now,
                )?;
                tx.commit()?;
                Ok(ReconcileOriginRevokeStatus::AlreadyRevoked(existing))
            }
            DeliveryStatus::Delivered { at } => {
                mark_optional_revoke_outbox_delivered_in_tx(
                    &tx,
                    input.revoke_outbox_id,
                    input.now,
                )?;
                tx.commit()?;
                Ok(ReconcileOriginRevokeStatus::AlreadyDelivered {
                    message: existing,
                    delivered_at: at,
                })
            }
        }
    }

    pub(super) fn cancel_relay_message_or_enqueue_revoke_sql(
        &mut self,
        input: RelayRevokeInput,
    ) -> Result<RelayRevokeStatus, StorageError> {
        validate_outbox_payload_json(&input.payload_json)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        if let Some(buffered_row) = tx
            .query_row(
                SQL_SELECT_OUTBOX_BY_DEDUP,
                params![
                    input.origin_node.as_str(),
                    input.original_envelope_id.as_str(),
                    FederationEnvelopeKind::Message.as_str(),
                    input.target_node.as_str(),
                ],
                RawOutboxRow::from_row,
            )
            .optional()?
        {
            let buffered = buffered_row.into_entry()?;
            match buffered.state {
                FederationOutboxState::Pending => {
                    tx.execute(
                        "UPDATE federation_outbox
                         SET state = 'cancelled',
                             updated_at_ms = ?1
                         WHERE id = ?2 AND state = 'pending'",
                        params![input.now.as_i64(), buffered.id.as_i64()],
                    )?;
                    if !input.buffered_message_in_flight_or_pulled {
                        tx.commit()?;
                        return Ok(RelayRevokeStatus::CancelledBuffered {
                            cancelled_outbox_id: buffered.id,
                            deduplicated: false,
                        });
                    }
                }
                FederationOutboxState::Cancelled => {
                    if let Some(existing_revoke) = tx
                        .query_row(
                            SQL_SELECT_OUTBOX_BY_DEDUP,
                            params![
                                input.origin_node.as_str(),
                                input.revoke_envelope_id.as_str(),
                                FederationEnvelopeKind::Revoke.as_str(),
                                input.target_node.as_str(),
                            ],
                            RawOutboxRow::from_row,
                        )
                        .optional()?
                    {
                        let entry = existing_revoke.into_entry()?;
                        tx.commit()?;
                        return Ok(RelayRevokeStatus::EnqueuedForward {
                            entry: Box::new(entry),
                            deduplicated: true,
                        });
                    }
                    tx.commit()?;
                    return Ok(RelayRevokeStatus::CancelledBuffered {
                        cancelled_outbox_id: buffered.id,
                        deduplicated: true,
                    });
                }
                FederationOutboxState::Relayed
                | FederationOutboxState::Delivered
                | FederationOutboxState::DeadLetter => {}
            }
        }

        let (entry, deduplicated) = insert_outbox_entry_in_tx(
            &tx,
            OutboxInsertParams {
                envelope_kind: FederationEnvelopeKind::Revoke,
                target_node: input.target_node.clone(),
                next_hop_node: input.target_node,
                origin_node: input.origin_node,
                origin_message_id: input.origin_message_id,
                envelope_id: input.revoke_envelope_id,
                local_message_id: None,
                payload_json: input.payload_json,
                now: input.now,
            },
        )?;
        tx.commit()?;
        Ok(RelayRevokeStatus::EnqueuedForward {
            entry: Box::new(entry),
            deduplicated,
        })
    }

    pub(super) fn settle_aborted_send_with_queued_revoke_sql(
        &mut self,
        message_outbox_id: OutboxId,
        now: TimestampMs,
    ) -> Result<Option<MessageRecord>, StorageError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let Some(outbox_row) = tx
            .query_row(
                SQL_SELECT_OUTBOX_BY_ID,
                params![message_outbox_id.as_i64()],
                RawOutboxRow::from_row,
            )
            .optional()?
        else {
            tx.commit()?;
            return Ok(None);
        };
        let msg_outbox = outbox_row.into_entry()?;
        if msg_outbox.envelope_kind != FederationEnvelopeKind::Message
            || !msg_outbox.state.is_pending()
        {
            tx.commit()?;
            return Ok(None);
        }
        let Some(msg_id) = msg_outbox.local_message_id else {
            tx.commit()?;
            return Ok(None);
        };
        let Some(msg_row) = tx
            .query_row(
                SQL_SELECT_MESSAGE_BY_ID,
                params![msg_id.as_i64()],
                RawMessageRow::from_row,
            )
            .optional()?
        else {
            tx.commit()?;
            return Ok(None);
        };
        let existing_msg = msg_row.into_record()?;
        if !existing_msg.status.is_queued_for_peer() {
            tx.commit()?;
            return Ok(None);
        }
        let has_pending_revoke: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM federation_outbox
                 WHERE local_message_id = ?1
                   AND envelope_kind = 'revoke'
                   AND state = 'pending'
                 LIMIT 1",
                params![msg_id.as_i64()],
                |row| row.get(0),
            )
            .optional()?;
        if has_pending_revoke.is_none() {
            tx.commit()?;
            return Ok(None);
        }

        tx.execute(
            "UPDATE messages
             SET delivery_state = 'revoked',
                 revoked_at_ms = ?1,
                 ack_deadline_at_ms = NULL
             WHERE id = ?2 AND delivery_state = 'queued_for_peer'",
            params![now.as_i64(), msg_id.as_i64()],
        )?;
        tx.execute(
            "UPDATE federation_outbox
             SET state = 'cancelled',
                 updated_at_ms = ?1
             WHERE (id = ?2 OR (local_message_id = ?3 AND envelope_kind = 'revoke'))
               AND state = 'pending'",
            params![now.as_i64(), message_outbox_id.as_i64(), msg_id.as_i64()],
        )?;
        tx.commit()?;

        Ok(Some(MessageRecord {
            status: DeliveryStatus::Revoked { at: now },
            ack_deadline_at_ms: None,
            ack_expired: false,
            ..existing_msg
        }))
    }
}
