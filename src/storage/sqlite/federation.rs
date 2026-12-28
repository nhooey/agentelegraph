//! Transactional SQLite persistence for `federation_outbox` and cross-node message ingest.

use std::collections::BTreeSet;

use rusqlite::{OptionalExtension, Row, TransactionBehavior, params};

use crate::core::{
    AckRelayEnvelopesInput, AckState, ClaimOutboxEntriesInput, DeliveryStatus, DomainError,
    EnqueueFederatedSendInput, EnqueueRelayEnvelopeInput, EnvelopeId, FederationEnvelopeKind,
    FederationOutboxEntry, FederationOutboxState, IdempotencyKey, IngestFederatedMessageInput,
    MarkOutboxDeliveredInput, MarkOutboxFailedInput, MarkOutboxRetryInput, MessageBody, MessageId,
    MessageRecord, NodeId, OutboxId, PullRelayEnvelopesInput, TimestampMs, normalize_optional_text,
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

        tx.execute(
            "UPDATE federation_outbox
             SET state = ?1,
                 last_error = NULL,
                 updated_at_ms = ?2
             WHERE id = ?3",
            params![
                target_state.as_str(),
                input.now.as_i64(),
                input.outbox_id.as_i64(),
            ],
        )?;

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
}
