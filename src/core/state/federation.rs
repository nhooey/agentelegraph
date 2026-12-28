//! Pure deterministic federation outbox and cross-node ingest transitions for [`BrokerState`].
//!
//! All transitions accept caller-injected [`EnvelopeId`] and [`TimestampMs`] values and perform
//! zero wall-clock or CSPRNG calls.

use std::collections::{BTreeMap, BTreeSet};

use crate::core::model::{
    AckRelayEnvelopesInput, AckState, ClaimOutboxEntriesInput, DeliveryStatus, DomainError,
    EnqueueFederatedSendInput, EnqueueRelayEnvelopeInput, FederationEnvelopeKind,
    FederationOutboxEntry, FederationOutboxState, IngestFederatedMessageInput,
    MarkOutboxDeliveredInput, MarkOutboxFailedInput, MarkOutboxRetryInput, MessageBody, MessageId,
    MessageRecord, OutboxId, PullRelayEnvelopesInput, normalize_optional_text,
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

        let updated_entry = FederationOutboxEntry {
            state: target_state,
            last_error: None,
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
}
