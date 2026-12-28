//! Pure deterministic federation outbox and cross-node ingest transitions for [`BrokerState`].
//!
//! All transitions accept caller-injected [`EnvelopeId`] and [`TimestampMs`] values and perform
//! zero wall-clock or CSPRNG calls.

use std::collections::{BTreeMap, BTreeSet};

use crate::core::model::{
    AckRelayEnvelopesInput, AckState, ApplyDeliveryReceiptInput, ApplyFederatedAckInput,
    ApplyRemoteRevokeRequestInput, ClaimOutboxEntriesInput, DeliveryState, DeliveryStatus,
    DomainError, EnqueueFederatedSendInput, EnqueueRelayEnvelopeInput, EnvelopeId,
    FederationDeliveryReceiptPayload, FederationEnvelopeKind, FederationOutboxEntry,
    FederationOutboxState, FederationRevokeAction, FederationRevokePayload,
    IngestFederatedMessageInput, MarkOutboxDeliveredInput, MarkOutboxFailedInput,
    MarkOutboxRetryInput, MessageBody, MessageId, MessageRecord, NodeId, OutboxId, PeerAddress,
    PullRelayEnvelopesInput, ReconcileOriginRevokeInput, RelayRevokeInput, TimestampMs,
    next_ack_deadline_on_ack, normalize_optional_text, validate_ack_note, validate_ack_transition,
    validate_outbox_payload_json, validate_send_ack_lease,
};

use super::{BrokerState, EnqueueOutcome, touch_session_activity};

/// Result of atomically enqueueing (or deduplicating) an outbound federated message mirror and
/// its paired `federation_outbox` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnqueueFederatedSendOutcome {
    pub state: BrokerState,
    pub message: MessageRecord,
    pub outbox: FederationOutboxEntry,
    pub deduplicated: bool,
}

/// Result of inserting (or deduplicating) a relay-custody `federation_outbox` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnqueueOutboxOutcome {
    pub state: BrokerState,
    pub entry: FederationOutboxEntry,
    pub deduplicated: bool,
}

/// Result of atomically claiming due `federation_outbox` entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimOutboxOutcome {
    pub state: BrokerState,
    pub claimed: Vec<FederationOutboxEntry>,
}

/// Result of recording destination ingest or relay custody for a `federation_outbox` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkOutboxDeliveredOutcome {
    pub state: BrokerState,
    pub entry: FederationOutboxEntry,
    pub local_message: Option<MessageRecord>,
}

/// Result of updating a `federation_outbox` entry (retry scheduling or dead-lettering).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateOutboxOutcome {
    pub state: BrokerState,
    pub entry: FederationOutboxEntry,
}

/// Result of explicitly acknowledging pulled relay envelopes for a peer node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AckRelayEnvelopesOutcome {
    pub state: BrokerState,
    pub acked_count: usize,
}

/// Outcome status of applying an inbound reverse `delivery_receipt` on the origin node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyDeliveryReceiptStatus {
    /// Transitioned `QueuedForPeer | Pending | Revoked` -> `Delivered { at: delivered_at }`.
    Applied(MessageRecord),
    /// Already `Delivered` (idempotent replay).
    AlreadyApplied(MessageRecord),
    /// No local outbound message matched `(local_node, original_envelope_id)`.
    NotFound,
}

/// Pure transition outcome of [`BrokerState::apply_federated_delivery_receipt`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyDeliveryReceiptOutcome {
    pub state: BrokerState,
    pub status: ApplyDeliveryReceiptStatus,
}

/// Outcome status of applying an inbound reverse `ack` on the origin node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyFederatedAckStatus {
    /// Applied a monotonic forward (or newer same-state) acknowledgment transition.
    Applied(MessageRecord),
    /// Duplicate, stale out-of-order, or post-terminal acknowledgment ignored idempotently.
    Deduplicated(MessageRecord),
    /// No local outbound message matched `(local_node, original_envelope_id)`.
    NotFound,
}

/// Pure transition outcome of [`BrokerState::apply_federated_ack`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyFederatedAckOutcome {
    pub state: BrokerState,
    pub status: ApplyFederatedAckStatus,
}

/// Outcome status of applying a forward `revoke` tombstone on the destination node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyRemoteRevokeStatus {
    /// Transitioned `Pending` -> `Revoked { at: now }`.
    Revoked {
        message: MessageRecord,
        reverse_outbox: Option<FederationOutboxEntry>,
    },
    /// Already `Revoked` (idempotent replay; optionally enqueues/reuses a reverse `Revoke (Confirm)`
    /// when `enqueue_reverse_confirm` is `true`, e.g. after a lost direct `200 OK` followed by relay fallback).
    AlreadyRevoked {
        message: MessageRecord,
        reverse_outbox: Option<FederationOutboxEntry>,
    },
    /// Already `Delivered { at }` before tombstone arrived — left intact and enqueued reverse receipt.
    AlreadyDelivered {
        message: MessageRecord,
        delivered_at: TimestampMs,
        reverse_outbox: Option<FederationOutboxEntry>,
    },
    /// No matching inbound `(origin_node, original_envelope_id)` message on this destination.
    NotFound,
}

/// Pure transition outcome of [`BrokerState::apply_remote_revoke_request`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyRemoteRevokeOutcome {
    pub state: BrokerState,
    pub status: ApplyRemoteRevokeStatus,
}

/// Outcome status of reconciling an origin outbound message after revoke confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconcileOriginRevokeStatus {
    /// Transitioned `QueuedForPeer | Pending` -> `Revoked { at: revoked_at }`.
    Revoked(MessageRecord),
    /// Already `Revoked` (idempotent replay).
    AlreadyRevoked(MessageRecord),
    /// Already `Delivered` — preserved intact (never regressed to `Revoked`).
    AlreadyDelivered {
        message: MessageRecord,
        delivered_at: TimestampMs,
    },
    /// No local outbound message matched `(local_node, original_envelope_id)`.
    NotFound,
}

/// Pure transition outcome of [`BrokerState::reconcile_origin_revoke`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconcileOriginRevokeOutcome {
    pub state: BrokerState,
    pub status: ReconcileOriginRevokeStatus,
}

/// Outcome status of handling a forward `revoke` tombstone on a `relay` node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayRevokeStatus {
    /// Cancelled a still-`Pending` (or already-`Cancelled`) buffered `Message` row atomically.
    CancelledBuffered {
        cancelled_outbox_id: OutboxId,
        deduplicated: bool,
    },
    /// Buffered message had already left the relay (or was sent direct); queued tombstone onward.
    EnqueuedForward {
        entry: Box<FederationOutboxEntry>,
        deduplicated: bool,
    },
}

/// Pure transition outcome of [`BrokerState::cancel_relay_message_or_enqueue_revoke`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayRevokeOutcome {
    pub state: BrokerState,
    pub status: RelayRevokeStatus,
}

/// Pure transition outcome of [`BrokerState::settle_aborted_send_with_queued_revoke`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettleAbortedSendOutcome {
    pub state: BrokerState,
    /// Populated with the locally `Revoked` message when an aborted in-flight `Message` send had
    /// a paired `Pending` `Revoke` tombstone and both outbox rows were cancelled atomically.
    pub revoked_message: Option<MessageRecord>,
}

pub(crate) fn verify_outbound_target_node(
    existing: &MessageRecord,
    reporting_node: &NodeId,
) -> Result<(), DomainError> {
    let expected_node = match PeerAddress::parse(existing.to_session.as_str()) {
        Ok(PeerAddress::Remote { node, .. }) => node,
        Ok(PeerAddress::Local(_)) | Err(_) => {
            return Err(DomainError::SpoofedFederationOrigin {
                reporting_node: reporting_node.clone(),
                expected_node: existing
                    .origin_node
                    .clone()
                    .unwrap_or_else(|| reporting_node.clone()),
            });
        }
    };
    if expected_node != *reporting_node {
        return Err(DomainError::SpoofedFederationOrigin {
            reporting_node: reporting_node.clone(),
            expected_node,
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn insert_or_dedup_outbox(
    federation_outbox: &mut BTreeMap<OutboxId, FederationOutboxEntry>,
    next_outbox_id: &mut i64,
    envelope_kind: FederationEnvelopeKind,
    target_node: NodeId,
    next_hop_node: NodeId,
    origin_node: NodeId,
    origin_message_id: Option<MessageId>,
    envelope_id: crate::core::EnvelopeId,
    local_message_id: Option<MessageId>,
    payload_json: String,
    now: TimestampMs,
) -> Result<(FederationOutboxEntry, bool), DomainError> {
    if let Some(existing) = federation_outbox.values().find(|entry| {
        entry.origin_node == origin_node
            && entry.envelope_id == envelope_id
            && entry.envelope_kind == envelope_kind
            && entry.target_node == target_node
    }) {
        return Ok((existing.clone(), true));
    }
    let outbox_id = OutboxId::new((*next_outbox_id).max(1))?;
    *next_outbox_id = outbox_id.as_i64().saturating_add(1);
    let entry = FederationOutboxEntry {
        id: outbox_id,
        envelope_kind,
        target_node,
        next_hop_node,
        origin_node,
        origin_message_id,
        envelope_id,
        local_message_id,
        payload_json,
        state: FederationOutboxState::Pending,
        attempts: 0,
        next_attempt_at: now,
        last_error: None,
        created_at: now,
        updated_at: now,
    };
    federation_outbox.insert(outbox_id, entry.clone());
    Ok((entry, false))
}

impl BrokerState {
    /// Atomically persists an outbound federated message mirror (`DeliveryStatus::QueuedForPeer`)
    /// alongside its `federation_outbox` entry, deduplicating retries by
    /// `(from_session, idempotency_key)` and rejecting duplicate `(origin_node, envelope_id)`
    /// keys without requiring `to_session` to exist in local `sessions`.
    pub fn enqueue_federated_send(
        &self,
        input: EnqueueFederatedSendInput,
    ) -> Result<EnqueueFederatedSendOutcome, DomainError> {
        let body = MessageBody::parse(&input.body)?;
        let thread_id = normalize_optional_text(input.thread_id.as_deref());
        let ack_timeout_seconds =
            validate_send_ack_lease(input.require_ack, input.ack_timeout_seconds)?;
        validate_outbox_payload_json(&input.payload_json)?;

        if let Some(ref key) = input.idempotency_key
            && let Some(existing) = self.messages.values().find(|msg| {
                msg.from_session == input.from_session && msg.idempotency_key.as_ref() == Some(key)
            })
        {
            if existing.matches_idempotent_send(
                &input.to_session,
                &body,
                thread_id.as_deref(),
                input.require_ack,
                ack_timeout_seconds,
            ) && existing.origin_node.as_ref() == Some(&input.origin_node)
                && let Some(existing_outbox) = self.federation_outbox.values().find(|entry| {
                    entry.local_message_id == Some(existing.id)
                        && entry.envelope_kind == FederationEnvelopeKind::Message
                        && entry.target_node == input.target_node
                })
            {
                let sessions =
                    touch_session_activity(&self.sessions, &input.from_session, input.now);
                return Ok(EnqueueFederatedSendOutcome {
                    state: Self {
                        sessions,
                        ..self.clone()
                    },
                    message: existing.clone(),
                    outbox: existing_outbox.clone(),
                    deduplicated: true,
                });
            }
            return Err(DomainError::IdempotencyConflict {
                idempotency_key: key.clone(),
                existing_message_id: existing.id,
            });
        }

        let envelope_exists_in_messages = self.messages.values().any(|msg| {
            msg.origin_node.as_ref() == Some(&input.origin_node)
                && msg.envelope_id.as_ref() == Some(&input.envelope_id)
        });
        let envelope_exists_in_outbox = self.federation_outbox.values().any(|entry| {
            entry.origin_node == input.origin_node
                && entry.envelope_id == input.envelope_id
                && entry.envelope_kind == FederationEnvelopeKind::Message
                && entry.target_node == input.target_node
        });
        if envelope_exists_in_messages || envelope_exists_in_outbox {
            return Err(DomainError::DuplicateEnvelope {
                origin_node: input.origin_node,
                envelope_id: input.envelope_id,
            });
        }

        let message_id = MessageId::new(self.next_message_id.max(1))?;
        let outbox_id = OutboxId::new(self.next_outbox_id.max(1))?;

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

        let messages = self
            .messages
            .iter()
            .map(|(k, v)| (*k, v.clone()))
            .chain(std::iter::once((message_id, message.clone())))
            .collect();

        let federation_outbox = self
            .federation_outbox
            .iter()
            .map(|(k, v)| (*k, v.clone()))
            .chain(std::iter::once((outbox_id, outbox.clone())))
            .collect();

        let sessions = touch_session_activity(&self.sessions, &message.from_session, input.now);

        Ok(EnqueueFederatedSendOutcome {
            state: Self {
                sessions,
                session_secrets: self.session_secrets.clone(),
                messages,
                federation_outbox,
                protected_sessions: self.protected_sessions.clone(),
                next_message_id: message_id.as_i64().saturating_add(1),
                next_outbox_id: outbox_id.as_i64().saturating_add(1),
            },
            message,
            outbox,
            deduplicated: false,
        })
    }

    /// Idempotently ingests an inbound federated message keyed by `(origin_node, envelope_id)`.
    ///
    /// Replays matching an existing `(origin_node, envelope_id)` return `{ message, deduplicated: true }`
    /// without mutating existing state. Fresh ingests validate that `to_session` exists locally in
    /// `sessions` before persisting a `DeliveryStatus::Pending` inbox message.
    pub fn ingest_federated_message(
        &self,
        input: IngestFederatedMessageInput,
    ) -> Result<EnqueueOutcome, DomainError> {
        let body = MessageBody::parse(&input.body)?;
        let thread_id = normalize_optional_text(input.thread_id.as_deref());
        let ack_timeout_seconds =
            validate_send_ack_lease(input.require_ack, input.ack_timeout_seconds)?;

        if let Some(existing) = self.messages.values().find(|msg| {
            msg.origin_node.as_ref() == Some(&input.origin_node)
                && msg.envelope_id.as_ref() == Some(&input.envelope_id)
        }) {
            return Ok(EnqueueOutcome {
                state: self.clone(),
                message: existing.clone(),
                deduplicated: true,
            });
        }

        if !self.sessions.contains_key(&input.to_session) {
            return Err(DomainError::UnknownTargetSession {
                target: input.to_session,
            });
        }

        let id = MessageId::new(self.next_message_id.max(1))?;
        let message = MessageRecord {
            id,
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
        };

        let messages = self
            .messages
            .iter()
            .map(|(k, v)| (*k, v.clone()))
            .chain(std::iter::once((id, message.clone())))
            .collect();

        Ok(EnqueueOutcome {
            state: Self {
                messages,
                next_message_id: id.as_i64().saturating_add(1),
                ..self.clone()
            },
            message,
            deduplicated: false,
        })
    }

    /// Deduplicated relay-custody insertion into `federation_outbox` keyed by
    /// `(origin_node, envelope_id, envelope_kind, target_node)` without touching local `messages`.
    pub fn enqueue_relay_envelope(
        &self,
        input: EnqueueRelayEnvelopeInput,
    ) -> Result<EnqueueOutboxOutcome, DomainError> {
        validate_outbox_payload_json(&input.payload_json)?;

        if let Some(existing) = self.federation_outbox.values().find(|entry| {
            entry.origin_node == input.origin_node
                && entry.envelope_id == input.envelope_id
                && entry.envelope_kind == input.envelope_kind
                && entry.target_node == input.target_node
        }) {
            return Ok(EnqueueOutboxOutcome {
                state: self.clone(),
                entry: existing.clone(),
                deduplicated: true,
            });
        }

        let outbox_id = OutboxId::new(self.next_outbox_id.max(1))?;
        let entry = FederationOutboxEntry {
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
        };

        let federation_outbox = self
            .federation_outbox
            .iter()
            .map(|(k, v)| (*k, v.clone()))
            .chain(std::iter::once((outbox_id, entry.clone())))
            .collect();

        Ok(EnqueueOutboxOutcome {
            state: Self {
                federation_outbox,
                next_outbox_id: outbox_id.as_i64().saturating_add(1),
                ..self.clone()
            },
            entry,
            deduplicated: false,
        })
    }

    /// Claims up to `input.limit` due `Pending` outbox entries (`next_attempt_at <= input.now`)
    /// ordered deterministically by `(next_attempt_at ASC, id ASC)`, extending each claimed row's
    /// `next_attempt_at` by `input.claim_lease_ms` and stamping `updated_at = input.now`.
    #[must_use]
    pub fn claim_due_outbox_entries(&self, input: &ClaimOutboxEntriesInput) -> ClaimOutboxOutcome {
        if input.limit == 0 {
            return ClaimOutboxOutcome {
                state: self.clone(),
                claimed: Vec::new(),
            };
        }

        let mut eligible: Vec<(crate::core::TimestampMs, OutboxId)> = self
            .federation_outbox
            .values()
            .filter(|entry| {
                entry.state.is_pending()
                    && entry.next_attempt_at <= input.now
                    && input
                        .next_hop_node
                        .as_ref()
                        .is_none_or(|hop| entry.next_hop_node == *hop)
            })
            .map(|entry| (entry.next_attempt_at, entry.id))
            .collect();
        eligible.sort_unstable();
        eligible.truncate(input.limit);

        if eligible.is_empty() {
            return ClaimOutboxOutcome {
                state: self.clone(),
                claimed: Vec::new(),
            };
        }

        let lease_until = input.now.saturating_add_ms(input.claim_lease_ms);
        let claimed_ids: BTreeSet<OutboxId> = eligible.iter().map(|(_, id)| *id).collect();

        let federation_outbox: BTreeMap<OutboxId, FederationOutboxEntry> = self
            .federation_outbox
            .iter()
            .map(|(id, entry)| {
                let updated = if claimed_ids.contains(id) {
                    FederationOutboxEntry {
                        next_attempt_at: lease_until,
                        updated_at: input.now,
                        ..entry.clone()
                    }
                } else {
                    entry.clone()
                };
                (*id, updated)
            })
            .collect();

        let claimed: Vec<FederationOutboxEntry> = eligible
            .into_iter()
            .filter_map(|(_, id)| federation_outbox.get(&id).cloned())
            .collect();

        ClaimOutboxOutcome {
            state: Self {
                federation_outbox,
                ..self.clone()
            },
            claimed,
        }
    }

    /// Marks an outbox entry `Delivered` (`destination_confirmed = true`) or `Relayed`
    /// (`destination_confirmed = false`).
    ///
    /// When `destination_confirmed` is `true` for a `Message` entry linked via `local_message_id`,
    /// atomically transitions the local mirror message from `QueuedForPeer` to `Pending`.
    pub fn mark_outbox_delivered(
        &self,
        input: MarkOutboxDeliveredInput,
    ) -> Result<MarkOutboxDeliveredOutcome, DomainError> {
        let Some(existing) = self.federation_outbox.get(&input.outbox_id) else {
            return Err(DomainError::UnknownOutboxEntry {
                outbox_id: input.outbox_id,
            });
        };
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
        let updated_entry = FederationOutboxEntry {
            state: target_state,
            next_hop_node: relayed_hop
                .clone()
                .unwrap_or_else(|| existing.next_hop_node.clone()),
            last_error: None,
            updated_at: input.now,
            ..existing.clone()
        };

        let retarget_revoke_msg_id = (relayed_hop.is_some()
            && updated_entry.envelope_kind == FederationEnvelopeKind::Message)
            .then_some(updated_entry.local_message_id)
            .flatten();

        let federation_outbox = self
            .federation_outbox
            .iter()
            .map(|(id, entry)| {
                let next = if *id == input.outbox_id {
                    updated_entry.clone()
                } else if let Some(msg_id) = retarget_revoke_msg_id
                    && let Some(ref hop) = relayed_hop
                    && entry.local_message_id == Some(msg_id)
                    && entry.envelope_kind == FederationEnvelopeKind::Revoke
                    && entry.state.is_pending()
                {
                    FederationOutboxEntry {
                        next_hop_node: hop.clone(),
                        updated_at: input.now,
                        ..entry.clone()
                    }
                } else {
                    entry.clone()
                };
                (*id, next)
            })
            .collect();

        let should_promote_local = input.destination_confirmed
            && updated_entry.envelope_kind == FederationEnvelopeKind::Message;
        let mut local_message = updated_entry
            .local_message_id
            .and_then(|msg_id| self.messages.get(&msg_id).cloned());

        let messages = match (should_promote_local, updated_entry.local_message_id) {
            (true, Some(msg_id))
                if self
                    .messages
                    .get(&msg_id)
                    .is_some_and(|msg| msg.status.is_queued_for_peer()) =>
            {
                let promoted = self
                    .messages
                    .get(&msg_id)
                    .cloned()
                    .and_then(|msg| msg.confirm_peer_ingest().ok());
                if let Some(ref promoted_msg) = promoted {
                    local_message = Some(promoted_msg.clone());
                }
                self.messages
                    .iter()
                    .map(|(id, msg)| {
                        let next = match &promoted {
                            Some(updated) if *id == msg_id => updated.clone(),
                            _ => msg.clone(),
                        };
                        (*id, next)
                    })
                    .collect()
            }
            _ => self.messages.clone(),
        };

        Ok(MarkOutboxDeliveredOutcome {
            state: Self {
                messages,
                federation_outbox,
                ..self.clone()
            },
            entry: updated_entry,
            local_message,
        })
    }

    /// Schedules a retry on a `Pending` outbox entry, incrementing `attempts`, updating
    /// `next_attempt_at` and `last_error`, and optionally switching `next_hop_node`.
    pub fn mark_outbox_retry(
        &self,
        input: MarkOutboxRetryInput,
    ) -> Result<UpdateOutboxOutcome, DomainError> {
        let Some(existing) = self.federation_outbox.get(&input.outbox_id) else {
            return Err(DomainError::UnknownOutboxEntry {
                outbox_id: input.outbox_id,
            });
        };
        existing
            .state
            .validate_transition(input.outbox_id, FederationOutboxState::Pending)?;

        let updated_entry = FederationOutboxEntry {
            next_hop_node: input
                .next_hop_node
                .unwrap_or_else(|| existing.next_hop_node.clone()),
            attempts: existing.attempts.saturating_add(1),
            next_attempt_at: input.next_attempt_at,
            last_error: normalize_optional_text(Some(&input.last_error)),
            updated_at: input.now,
            ..existing.clone()
        };

        let federation_outbox = self
            .federation_outbox
            .iter()
            .map(|(id, entry)| {
                let next = if *id == input.outbox_id {
                    updated_entry.clone()
                } else {
                    entry.clone()
                };
                (*id, next)
            })
            .collect();

        Ok(UpdateOutboxOutcome {
            state: Self {
                federation_outbox,
                ..self.clone()
            },
            entry: updated_entry,
        })
    }

    /// Permanently transitions a `Pending` outbox entry to `DeadLetter`, incrementing `attempts`
    /// and recording `last_error`.
    pub fn mark_outbox_failed(
        &self,
        input: MarkOutboxFailedInput,
    ) -> Result<UpdateOutboxOutcome, DomainError> {
        let Some(existing) = self.federation_outbox.get(&input.outbox_id) else {
            return Err(DomainError::UnknownOutboxEntry {
                outbox_id: input.outbox_id,
            });
        };
        existing
            .state
            .validate_transition(input.outbox_id, FederationOutboxState::DeadLetter)?;

        let updated_entry = FederationOutboxEntry {
            state: FederationOutboxState::DeadLetter,
            attempts: existing.attempts.saturating_add(1),
            last_error: normalize_optional_text(Some(&input.last_error)),
            updated_at: input.now,
            ..existing.clone()
        };

        let federation_outbox = self
            .federation_outbox
            .iter()
            .map(|(id, entry)| {
                let next = if *id == input.outbox_id {
                    updated_entry.clone()
                } else {
                    entry.clone()
                };
                (*id, next)
            })
            .collect();

        Ok(UpdateOutboxOutcome {
            state: Self {
                federation_outbox,
                ..self.clone()
            },
            entry: updated_entry,
        })
    }

    /// Non-destructively lists up to `input.limit` `Pending` relay entries addressed directly to
    /// `input.target_node` (`target_node == next_hop_node == input.target_node`) after optional
    /// `input.after_id`, ordered by `id ASC` regardless of backoff `next_attempt_at`.
    #[must_use]
    pub fn pull_relay_envelopes(
        &self,
        input: &PullRelayEnvelopesInput,
    ) -> Vec<FederationOutboxEntry> {
        if input.limit == 0 {
            return Vec::new();
        }
        self.federation_outbox
            .values()
            .filter(|entry| {
                entry.state.is_pending()
                    && entry.target_node == input.target_node
                    && entry.next_hop_node == input.target_node
                    && input.after_id.is_none_or(|cursor| entry.id > cursor)
            })
            .take(input.limit)
            .cloned()
            .collect()
    }

    /// Idempotently acknowledges pulled `Pending` relay entries owned by `input.target_node`,
    /// marking each matching row `Delivered` and promoting any paired local `QueuedForPeer`
    /// message mirror to `Pending`.
    #[must_use]
    pub fn ack_relay_envelopes(&self, input: &AckRelayEnvelopesInput) -> AckRelayEnvelopesOutcome {
        let targets: BTreeSet<OutboxId> = input.outbox_ids.iter().copied().collect();
        if targets.is_empty() {
            return AckRelayEnvelopesOutcome {
                state: self.clone(),
                acked_count: 0,
            };
        }

        let mut acked_count = 0usize;
        let mut promote_message_ids = BTreeSet::new();

        let federation_outbox: BTreeMap<OutboxId, FederationOutboxEntry> = self
            .federation_outbox
            .iter()
            .map(|(id, entry)| {
                let updated = if targets.contains(id)
                    && entry.state.is_pending()
                    && entry.target_node == input.target_node
                    && entry.next_hop_node == input.target_node
                {
                    acked_count = acked_count.saturating_add(1);
                    if entry.envelope_kind == FederationEnvelopeKind::Message
                        && let Some(msg_id) = entry.local_message_id
                    {
                        promote_message_ids.insert(msg_id);
                    }
                    FederationOutboxEntry {
                        state: FederationOutboxState::Delivered,
                        last_error: None,
                        updated_at: input.now,
                        ..entry.clone()
                    }
                } else {
                    entry.clone()
                };
                (*id, updated)
            })
            .collect();

        if acked_count == 0 {
            return AckRelayEnvelopesOutcome {
                state: self.clone(),
                acked_count: 0,
            };
        }

        let messages = if promote_message_ids.is_empty() {
            self.messages.clone()
        } else {
            self.messages
                .iter()
                .map(|(id, msg)| {
                    let updated =
                        if promote_message_ids.contains(id) && msg.status.is_queued_for_peer() {
                            msg.clone()
                                .confirm_peer_ingest()
                                .unwrap_or_else(|_| msg.clone())
                        } else {
                            msg.clone()
                        };
                    (*id, updated)
                })
                .collect()
        };

        AckRelayEnvelopesOutcome {
            state: Self {
                messages,
                federation_outbox,
                ..self.clone()
            },
            acked_count,
        }
    }

    /// Retrieves a single `federation_outbox` entry by its identifier.
    #[must_use]
    pub fn get_outbox_entry(&self, outbox_id: OutboxId) -> Option<FederationOutboxEntry> {
        self.federation_outbox.get(&outbox_id).cloned()
    }

    /// Lists up to `limit` `federation_outbox` entries (optionally filtered by `state`),
    /// ordered deterministically by `id ASC`.
    #[must_use]
    pub fn list_outbox_entries(
        &self,
        state: Option<FederationOutboxState>,
        limit: usize,
    ) -> Vec<FederationOutboxEntry> {
        if limit == 0 {
            return Vec::new();
        }
        self.federation_outbox
            .values()
            .filter(|entry| state.is_none_or(|expected| entry.state == expected))
            .take(limit)
            .cloned()
            .collect()
    }

    /// Idempotently applies an inbound reverse `delivery_receipt` on the origin node, verifying
    /// that `input.reporting_node` matches the target node of the local outbound message before
    /// transitioning `QueuedForPeer | Pending | Revoked` -> `Delivered { at: input.delivered_at }`,
    /// arming `ack_deadline_at_ms` when `require_ack` is enabled, and settling paired outbox rows.
    pub fn apply_federated_delivery_receipt(
        &self,
        input: ApplyDeliveryReceiptInput,
    ) -> Result<ApplyDeliveryReceiptOutcome, DomainError> {
        let Some(existing) = self.messages.values().find(|msg| {
            msg.origin_node.as_ref() == Some(&input.local_node)
                && msg.envelope_id.as_ref() == Some(&input.original_envelope_id)
        }) else {
            let federation_outbox = mark_optional_revoke_outbox_delivered(
                &self.federation_outbox,
                input.revoke_outbox_id,
                input.now,
            );
            return Ok(ApplyDeliveryReceiptOutcome {
                state: Self {
                    federation_outbox,
                    ..self.clone()
                },
                status: ApplyDeliveryReceiptStatus::NotFound,
            });
        };

        verify_outbound_target_node(existing, &input.reporting_node)?;

        if matches!(existing.status, DeliveryStatus::Delivered { .. }) {
            let federation_outbox = settle_origin_outbox_for_delivery(
                &self.federation_outbox,
                existing.id,
                input.revoke_outbox_id,
                input.now,
            );
            return Ok(ApplyDeliveryReceiptOutcome {
                state: Self {
                    federation_outbox,
                    ..self.clone()
                },
                status: ApplyDeliveryReceiptStatus::AlreadyApplied(existing.clone()),
            });
        }

        let ack_deadline_at_ms = next_ack_deadline_on_ack(
            DeliveryState::Delivered,
            existing.require_ack,
            existing.ack_timeout_seconds,
            existing.ack_state,
            input.delivered_at,
        );
        let updated = MessageRecord {
            status: DeliveryStatus::Delivered {
                at: input.delivered_at,
            },
            delivery_attempts: existing.delivery_attempts.max(1),
            ack_deadline_at_ms,
            ack_expired: false,
            ..existing.clone()
        };

        let messages = replace_message(&self.messages, updated.clone());
        let federation_outbox = settle_origin_outbox_for_delivery(
            &self.federation_outbox,
            updated.id,
            input.revoke_outbox_id,
            input.now,
        );

        Ok(ApplyDeliveryReceiptOutcome {
            state: Self {
                messages,
                federation_outbox,
                ..self.clone()
            },
            status: ApplyDeliveryReceiptStatus::Applied(updated),
        })
    }

    /// Idempotently and monotonically applies an inbound reverse `ack` on the origin node.
    ///
    /// - Verifies `input.reporting_node` matches the exact remote target node of the outbound message.
    /// - Advances `QueuedForPeer | Pending | Revoked` to `Delivered` first if the `ack` outraced
    ///   `delivery_receipt` across a partition.
    /// - Applies [`validate_ack_transition`] monotonically: stale older-state, exact-duplicate,
    ///   and post-terminal acks return [`ApplyFederatedAckStatus::Deduplicated`] without regressing
    ///   terminal `Finished`/`Failed` states.
    pub fn apply_federated_ack(
        &self,
        input: ApplyFederatedAckInput,
    ) -> Result<ApplyFederatedAckOutcome, DomainError> {
        let ack_note = validate_ack_note(input.ack_note.as_deref())?;
        let Some(existing) = self.messages.values().find(|msg| {
            msg.origin_node.as_ref() == Some(&input.local_node)
                && msg.envelope_id.as_ref() == Some(&input.original_envelope_id)
        }) else {
            return Ok(ApplyFederatedAckOutcome {
                state: self.clone(),
                status: ApplyFederatedAckStatus::NotFound,
            });
        };

        verify_outbound_target_node(existing, &input.reporting_node)?;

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
            return Ok(ApplyFederatedAckOutcome {
                state: self.clone(),
                status: ApplyFederatedAckStatus::Deduplicated(existing.clone()),
            });
        };

        if !advanced_delivery && existing.ack_state == next_ack_state {
            let stale_timestamp = existing
                .ack_updated_at_ms
                .is_some_and(|prev| input.updated_at < prev);
            let exact_duplicate = existing.ack_updated_at_ms == Some(input.updated_at)
                && existing.ack_note == ack_note;
            if stale_timestamp || exact_duplicate {
                return Ok(ApplyFederatedAckOutcome {
                    state: self.clone(),
                    status: ApplyFederatedAckStatus::Deduplicated(existing.clone()),
                });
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

        let updated = MessageRecord {
            status: delivered_status,
            delivery_attempts,
            ack_state: next_ack_state,
            ack_updated_at_ms: Some(input.updated_at),
            ack_note,
            ack_deadline_at_ms,
            ack_expired: false,
            ack_expiry_alert_sent_at,
            ..existing.clone()
        };

        let messages = replace_message(&self.messages, updated.clone());
        let federation_outbox =
            settle_origin_outbox_for_delivery(&self.federation_outbox, updated.id, None, input.now);

        Ok(ApplyFederatedAckOutcome {
            state: Self {
                messages,
                federation_outbox,
                ..self.clone()
            },
            status: ApplyFederatedAckStatus::Applied(updated),
        })
    }

    /// Applies an inbound forward `revoke` tombstone on the destination node keyed by
    /// `(input.origin_node, input.original_envelope_id)`.
    ///
    /// - `Pending`: atomically transitions to `Revoked { at: input.now }` and optionally enqueues
    ///   a reverse `Revoke (Confirm)` outbox entry when `enqueue_reverse_confirm` is `true`.
    /// - `Delivered { at }`: leaves the delivered message intact and atomically enqueues a
    ///   reverse `DeliveryReceipt` back to `input.origin_node` when `reverse_reply` is supplied.
    /// - `Revoked` / missing: returns idempotent `AlreadyRevoked` / `NotFound`.
    pub fn apply_remote_revoke_request(
        &self,
        input: ApplyRemoteRevokeRequestInput,
    ) -> Result<ApplyRemoteRevokeOutcome, DomainError> {
        let Some(existing) = self.messages.values().find(|msg| {
            msg.origin_node.as_ref() == Some(&input.origin_node)
                && msg.envelope_id.as_ref() == Some(&input.original_envelope_id)
        }) else {
            return Ok(ApplyRemoteRevokeOutcome {
                state: self.clone(),
                status: ApplyRemoteRevokeStatus::NotFound,
            });
        };

        match existing.status {
            DeliveryStatus::Pending => {
                let revoked = MessageRecord {
                    status: DeliveryStatus::Revoked { at: input.now },
                    ack_deadline_at_ms: None,
                    ack_expired: false,
                    ..existing.clone()
                };
                let messages = replace_message(&self.messages, revoked.clone());
                let mut federation_outbox = self.federation_outbox.clone();
                let mut next_outbox_id = self.next_outbox_id;
                let mut reverse_outbox = None;

                if let Some(cfg) = input.reverse_reply
                    && cfg.enqueue_reverse_confirm
                {
                    let payload = FederationRevokePayload {
                        original_envelope_id: input.original_envelope_id,
                        revoked_at: input.now,
                        action: FederationRevokeAction::Confirm,
                    };
                    let payload_json = serde_json::to_string(&payload).map_err(|err| {
                        DomainError::InvalidOutboxPayload {
                            reason: format!("failed to serialize revoke confirm payload: {err}"),
                        }
                    })?;
                    let entry = reuse_pending_or_insert_reverse_outbox(
                        &mut federation_outbox,
                        &mut next_outbox_id,
                        FederationEnvelopeKind::Revoke,
                        input.origin_node,
                        cfg.next_hop_node,
                        cfg.local_node,
                        existing.origin_message_id,
                        cfg.reverse_envelope_id,
                        existing.id,
                        payload_json,
                        input.now,
                    )?;
                    reverse_outbox = Some(entry);
                }

                Ok(ApplyRemoteRevokeOutcome {
                    state: Self {
                        messages,
                        federation_outbox,
                        next_outbox_id,
                        ..self.clone()
                    },
                    status: ApplyRemoteRevokeStatus::Revoked {
                        message: revoked,
                        reverse_outbox,
                    },
                })
            }
            DeliveryStatus::Delivered { at } => {
                let mut federation_outbox = self.federation_outbox.clone();
                let mut next_outbox_id = self.next_outbox_id;
                let mut reverse_outbox = None;

                if let Some(cfg) = input.reverse_reply {
                    let payload = FederationDeliveryReceiptPayload {
                        original_envelope_id: input.original_envelope_id,
                        delivered_at: at,
                    };
                    let payload_json = serde_json::to_string(&payload).map_err(|err| {
                        DomainError::InvalidOutboxPayload {
                            reason: format!("failed to serialize delivery_receipt payload: {err}"),
                        }
                    })?;
                    let entry = reuse_pending_or_insert_reverse_outbox(
                        &mut federation_outbox,
                        &mut next_outbox_id,
                        FederationEnvelopeKind::DeliveryReceipt,
                        input.origin_node,
                        cfg.next_hop_node,
                        cfg.local_node,
                        existing.origin_message_id,
                        cfg.reverse_envelope_id,
                        existing.id,
                        payload_json,
                        input.now,
                    )?;
                    reverse_outbox = Some(entry);
                }

                Ok(ApplyRemoteRevokeOutcome {
                    state: Self {
                        federation_outbox,
                        next_outbox_id,
                        ..self.clone()
                    },
                    status: ApplyRemoteRevokeStatus::AlreadyDelivered {
                        message: existing.clone(),
                        delivered_at: at,
                        reverse_outbox,
                    },
                })
            }
            DeliveryStatus::Revoked { at } => {
                let mut federation_outbox = self.federation_outbox.clone();
                let mut next_outbox_id = self.next_outbox_id;
                let mut reverse_outbox = None;

                if let Some(cfg) = input.reverse_reply
                    && cfg.enqueue_reverse_confirm
                {
                    let payload = FederationRevokePayload {
                        original_envelope_id: input.original_envelope_id,
                        revoked_at: at,
                        action: FederationRevokeAction::Confirm,
                    };
                    let payload_json = serde_json::to_string(&payload).map_err(|err| {
                        DomainError::InvalidOutboxPayload {
                            reason: format!("failed to serialize revoke confirm payload: {err}"),
                        }
                    })?;
                    let entry = reuse_pending_or_insert_reverse_outbox(
                        &mut federation_outbox,
                        &mut next_outbox_id,
                        FederationEnvelopeKind::Revoke,
                        input.origin_node,
                        cfg.next_hop_node,
                        cfg.local_node,
                        existing.origin_message_id,
                        cfg.reverse_envelope_id,
                        existing.id,
                        payload_json,
                        input.now,
                    )?;
                    reverse_outbox = Some(entry);
                }

                Ok(ApplyRemoteRevokeOutcome {
                    state: Self {
                        federation_outbox,
                        next_outbox_id,
                        ..self.clone()
                    },
                    status: ApplyRemoteRevokeStatus::AlreadyRevoked {
                        message: existing.clone(),
                        reverse_outbox,
                    },
                })
            }
            DeliveryStatus::QueuedForPeer => Ok(ApplyRemoteRevokeOutcome {
                state: self.clone(),
                status: ApplyRemoteRevokeStatus::NotFound,
            }),
        }
    }

    /// Reconciles an origin outbound message after receiving revoke confirmation (either from
    /// an inbound reverse `Revoke (Confirm)` envelope or a direct/relay `200 OK { revoked: true }`
    /// HTTP response).
    ///
    /// Never regresses an already-`Delivered` message to `Revoked`.
    pub fn reconcile_origin_revoke(
        &self,
        input: ReconcileOriginRevokeInput,
    ) -> Result<ReconcileOriginRevokeOutcome, DomainError> {
        let Some(existing) = self.messages.values().find(|msg| {
            msg.origin_node.as_ref() == Some(&input.local_node)
                && msg.envelope_id.as_ref() == Some(&input.original_envelope_id)
        }) else {
            let federation_outbox = mark_optional_revoke_outbox_delivered(
                &self.federation_outbox,
                input.revoke_outbox_id,
                input.now,
            );
            return Ok(ReconcileOriginRevokeOutcome {
                state: Self {
                    federation_outbox,
                    ..self.clone()
                },
                status: ReconcileOriginRevokeStatus::NotFound,
            });
        };

        if let Some(ref reporter) = input.reporting_node {
            verify_outbound_target_node(existing, reporter)?;
        }

        match existing.status {
            DeliveryStatus::QueuedForPeer | DeliveryStatus::Pending => {
                let revoked = MessageRecord {
                    status: DeliveryStatus::Revoked {
                        at: input.revoked_at,
                    },
                    ack_deadline_at_ms: None,
                    ack_expired: false,
                    ..existing.clone()
                };
                let messages = replace_message(&self.messages, revoked.clone());
                let federation_outbox = settle_origin_outbox_for_revoke(
                    &self.federation_outbox,
                    revoked.id,
                    input.revoke_outbox_id,
                    input.now,
                );
                Ok(ReconcileOriginRevokeOutcome {
                    state: Self {
                        messages,
                        federation_outbox,
                        ..self.clone()
                    },
                    status: ReconcileOriginRevokeStatus::Revoked(revoked),
                })
            }
            DeliveryStatus::Revoked { .. } => {
                let federation_outbox = settle_origin_outbox_for_revoke(
                    &self.federation_outbox,
                    existing.id,
                    input.revoke_outbox_id,
                    input.now,
                );
                Ok(ReconcileOriginRevokeOutcome {
                    state: Self {
                        federation_outbox,
                        ..self.clone()
                    },
                    status: ReconcileOriginRevokeStatus::AlreadyRevoked(existing.clone()),
                })
            }
            DeliveryStatus::Delivered { at } => {
                let federation_outbox = mark_optional_revoke_outbox_delivered(
                    &self.federation_outbox,
                    input.revoke_outbox_id,
                    input.now,
                );
                Ok(ReconcileOriginRevokeOutcome {
                    state: Self {
                        federation_outbox,
                        ..self.clone()
                    },
                    status: ReconcileOriginRevokeStatus::AlreadyDelivered {
                        message: existing.clone(),
                        delivered_at: at,
                    },
                })
            }
        }
    }

    /// Handles a forward `revoke` tombstone on a `relay` node (`target_node != local_node`).
    ///
    /// If a matching `Message` entry is still `Pending` on the relay, cancels it atomically so it
    /// never reaches `target_node`. If it was already `Cancelled`, returns idempotently. Otherwise
    /// (already delivered/pulled or sent direct), enqueues (or deduplicates) the `Revoke`
    /// tombstone in `federation_outbox` targeting `target_node`.
    pub fn cancel_relay_message_or_enqueue_revoke(
        &self,
        input: RelayRevokeInput,
    ) -> Result<RelayRevokeOutcome, DomainError> {
        validate_outbox_payload_json(&input.payload_json)?;

        let mut base_state = self.clone();

        if let Some(buffered_msg) = self.federation_outbox.values().find(|entry| {
            entry.origin_node == input.origin_node
                && entry.envelope_id == input.original_envelope_id
                && entry.envelope_kind == FederationEnvelopeKind::Message
                && entry.target_node == input.target_node
        }) {
            match buffered_msg.state {
                FederationOutboxState::Pending => {
                    let cancelled_id = buffered_msg.id;
                    let federation_outbox = self
                        .federation_outbox
                        .iter()
                        .map(|(id, entry)| {
                            let updated = if *id == cancelled_id {
                                FederationOutboxEntry {
                                    state: FederationOutboxState::Cancelled,
                                    updated_at: input.now,
                                    ..entry.clone()
                                }
                            } else {
                                entry.clone()
                            };
                            (*id, updated)
                        })
                        .collect();
                    if !input.buffered_message_in_flight_or_pulled {
                        return Ok(RelayRevokeOutcome {
                            state: Self {
                                federation_outbox,
                                ..self.clone()
                            },
                            status: RelayRevokeStatus::CancelledBuffered {
                                cancelled_outbox_id: cancelled_id,
                                deduplicated: false,
                            },
                        });
                    }
                    base_state = Self {
                        federation_outbox,
                        ..self.clone()
                    };
                }
                FederationOutboxState::Cancelled => {
                    if let Some(existing_revoke) = self.federation_outbox.values().find(|entry| {
                        entry.origin_node == input.origin_node
                            && entry.envelope_id == input.revoke_envelope_id
                            && entry.envelope_kind == FederationEnvelopeKind::Revoke
                            && entry.target_node == input.target_node
                    }) {
                        return Ok(RelayRevokeOutcome {
                            state: self.clone(),
                            status: RelayRevokeStatus::EnqueuedForward {
                                entry: Box::new(existing_revoke.clone()),
                                deduplicated: true,
                            },
                        });
                    }
                    return Ok(RelayRevokeOutcome {
                        state: self.clone(),
                        status: RelayRevokeStatus::CancelledBuffered {
                            cancelled_outbox_id: buffered_msg.id,
                            deduplicated: true,
                        },
                    });
                }
                FederationOutboxState::Relayed
                | FederationOutboxState::Delivered
                | FederationOutboxState::DeadLetter => {}
            }
        }

        let enqueued = base_state.enqueue_relay_envelope(EnqueueRelayEnvelopeInput {
            envelope_kind: FederationEnvelopeKind::Revoke,
            target_node: input.target_node.clone(),
            next_hop_node: input.target_node,
            origin_node: input.origin_node,
            origin_message_id: input.origin_message_id,
            envelope_id: input.revoke_envelope_id,
            payload_json: input.payload_json,
            now: input.now,
        })?;

        Ok(RelayRevokeOutcome {
            state: enqueued.state,
            status: RelayRevokeStatus::EnqueuedForward {
                entry: Box::new(enqueued.entry),
                deduplicated: enqueued.deduplicated,
            },
        })
    }

    /// Atomically settles an aborted origin `Message` send (`Retry` or `DeadLetter`, never handed
    /// off) when a concurrent `revoke_message` queued a `Pending` `Revoke` tombstone while the
    /// send was in flight: transitions the local `QueuedForPeer` message to `Revoked` and cancels
    /// both the `Pending` `Message` outbox row and the `Pending` `Revoke` outbox row.
    pub fn settle_aborted_send_with_queued_revoke(
        &self,
        message_outbox_id: OutboxId,
        now: TimestampMs,
    ) -> Result<SettleAbortedSendOutcome, DomainError> {
        let Some(msg_outbox) = self.federation_outbox.get(&message_outbox_id) else {
            return Ok(SettleAbortedSendOutcome {
                state: self.clone(),
                revoked_message: None,
            });
        };
        if msg_outbox.envelope_kind != FederationEnvelopeKind::Message
            || !msg_outbox.state.is_pending()
        {
            return Ok(SettleAbortedSendOutcome {
                state: self.clone(),
                revoked_message: None,
            });
        }
        let Some(msg_id) = msg_outbox.local_message_id else {
            return Ok(SettleAbortedSendOutcome {
                state: self.clone(),
                revoked_message: None,
            });
        };
        let Some(existing_msg) = self.messages.get(&msg_id) else {
            return Ok(SettleAbortedSendOutcome {
                state: self.clone(),
                revoked_message: None,
            });
        };
        if !existing_msg.status.is_queued_for_peer() {
            return Ok(SettleAbortedSendOutcome {
                state: self.clone(),
                revoked_message: None,
            });
        }
        let has_pending_revoke = self.federation_outbox.values().any(|entry| {
            entry.local_message_id == Some(msg_id)
                && entry.envelope_kind == FederationEnvelopeKind::Revoke
                && entry.state.is_pending()
        });
        if !has_pending_revoke {
            return Ok(SettleAbortedSendOutcome {
                state: self.clone(),
                revoked_message: None,
            });
        }

        let revoked = MessageRecord {
            status: DeliveryStatus::Revoked { at: now },
            ack_deadline_at_ms: None,
            ack_expired: false,
            ..existing_msg.clone()
        };
        let messages = replace_message(&self.messages, revoked.clone());
        let federation_outbox = self
            .federation_outbox
            .iter()
            .map(|(id, entry)| {
                let updated = if *id == message_outbox_id
                    || (entry.local_message_id == Some(msg_id)
                        && entry.envelope_kind == FederationEnvelopeKind::Revoke
                        && entry.state.is_pending())
                {
                    FederationOutboxEntry {
                        state: FederationOutboxState::Cancelled,
                        updated_at: now,
                        ..entry.clone()
                    }
                } else {
                    entry.clone()
                };
                (*id, updated)
            })
            .collect();

        Ok(SettleAbortedSendOutcome {
            state: Self {
                messages,
                federation_outbox,
                ..self.clone()
            },
            revoked_message: Some(revoked),
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn reuse_pending_or_insert_reverse_outbox(
    federation_outbox: &mut BTreeMap<OutboxId, FederationOutboxEntry>,
    next_outbox_id: &mut i64,
    envelope_kind: FederationEnvelopeKind,
    target_node: NodeId,
    next_hop_node: NodeId,
    origin_node: NodeId,
    origin_message_id: Option<MessageId>,
    envelope_id: EnvelopeId,
    local_message_id: MessageId,
    payload_json: String,
    now: TimestampMs,
) -> Result<FederationOutboxEntry, DomainError> {
    if let Some(existing_pending) = federation_outbox.values().find(|entry| {
        entry.local_message_id == Some(local_message_id)
            && entry.envelope_kind == envelope_kind
            && entry.target_node == target_node
            && entry.state.is_pending()
    }) {
        return Ok(existing_pending.clone());
    }
    let (entry, _dedup) = insert_or_dedup_outbox(
        federation_outbox,
        next_outbox_id,
        envelope_kind,
        target_node,
        next_hop_node,
        origin_node,
        origin_message_id,
        envelope_id,
        Some(local_message_id),
        payload_json,
        now,
    )?;
    Ok(entry)
}

fn replace_message(
    messages: &BTreeMap<MessageId, MessageRecord>,
    updated: MessageRecord,
) -> BTreeMap<MessageId, MessageRecord> {
    let target_id = updated.id;
    messages
        .iter()
        .map(|(id, msg)| {
            let next = if *id == target_id {
                updated.clone()
            } else {
                msg.clone()
            };
            (*id, next)
        })
        .collect()
}

fn settle_origin_outbox_for_delivery(
    outbox: &BTreeMap<OutboxId, FederationOutboxEntry>,
    message_id: MessageId,
    revoke_outbox_id: Option<OutboxId>,
    now: TimestampMs,
) -> BTreeMap<OutboxId, FederationOutboxEntry> {
    outbox
        .iter()
        .map(|(id, entry)| {
            let updated = if Some(*id) == revoke_outbox_id
                && matches!(
                    entry.state,
                    FederationOutboxState::Pending | FederationOutboxState::Relayed
                ) {
                FederationOutboxEntry {
                    state: FederationOutboxState::Delivered,
                    last_error: None,
                    updated_at: now,
                    ..entry.clone()
                }
            } else if entry.local_message_id == Some(message_id)
                && matches!(
                    entry.state,
                    FederationOutboxState::Pending | FederationOutboxState::Relayed
                )
            {
                match entry.envelope_kind {
                    FederationEnvelopeKind::Message => FederationOutboxEntry {
                        state: FederationOutboxState::Delivered,
                        last_error: None,
                        updated_at: now,
                        ..entry.clone()
                    },
                    FederationEnvelopeKind::Revoke => FederationOutboxEntry {
                        state: FederationOutboxState::Cancelled,
                        updated_at: now,
                        ..entry.clone()
                    },
                    FederationEnvelopeKind::DeliveryReceipt | FederationEnvelopeKind::Ack => {
                        entry.clone()
                    }
                }
            } else {
                entry.clone()
            };
            (*id, updated)
        })
        .collect()
}

fn settle_origin_outbox_for_revoke(
    outbox: &BTreeMap<OutboxId, FederationOutboxEntry>,
    message_id: MessageId,
    revoke_outbox_id: Option<OutboxId>,
    now: TimestampMs,
) -> BTreeMap<OutboxId, FederationOutboxEntry> {
    outbox
        .iter()
        .map(|(id, entry)| {
            let updated = if Some(*id) == revoke_outbox_id
                && matches!(
                    entry.state,
                    FederationOutboxState::Pending | FederationOutboxState::Relayed
                ) {
                FederationOutboxEntry {
                    state: FederationOutboxState::Delivered,
                    last_error: None,
                    updated_at: now,
                    ..entry.clone()
                }
            } else if entry.local_message_id == Some(message_id)
                && matches!(
                    entry.state,
                    FederationOutboxState::Pending | FederationOutboxState::Relayed
                )
            {
                match entry.envelope_kind {
                    FederationEnvelopeKind::Message => FederationOutboxEntry {
                        state: FederationOutboxState::Cancelled,
                        updated_at: now,
                        ..entry.clone()
                    },
                    FederationEnvelopeKind::Revoke => FederationOutboxEntry {
                        state: FederationOutboxState::Delivered,
                        last_error: None,
                        updated_at: now,
                        ..entry.clone()
                    },
                    FederationEnvelopeKind::DeliveryReceipt | FederationEnvelopeKind::Ack => {
                        entry.clone()
                    }
                }
            } else {
                entry.clone()
            };
            (*id, updated)
        })
        .collect()
}

fn mark_optional_revoke_outbox_delivered(
    outbox: &BTreeMap<OutboxId, FederationOutboxEntry>,
    revoke_outbox_id: Option<OutboxId>,
    now: TimestampMs,
) -> BTreeMap<OutboxId, FederationOutboxEntry> {
    let Some(target_id) = revoke_outbox_id else {
        return outbox.clone();
    };
    outbox
        .iter()
        .map(|(id, entry)| {
            let updated = if *id == target_id
                && matches!(
                    entry.state,
                    FederationOutboxState::Pending | FederationOutboxState::Relayed
                ) {
                FederationOutboxEntry {
                    state: FederationOutboxState::Delivered,
                    last_error: None,
                    updated_at: now,
                    ..entry.clone()
                }
            } else {
                entry.clone()
            };
            (*id, updated)
        })
        .collect()
}
