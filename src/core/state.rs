use std::collections::{BTreeMap, BTreeSet};

use crate::core::alerts::{
    AlertDecision, AlertSweepKind, AlertSweepOutcome, SuppressedAlert,
    classify_live_session_status, decide_unread_alert,
};

use crate::core::model::{
    AckMessageInput, AckState, ClientVendor, DeliveryStatus, DomainError, ExistingSession,
    FederationAckPayload, FederationDeliveryReceiptPayload, FederationEnvelopeKind,
    FederationOutboxEntry, FederationOutboxState, FederationRevokeAction, FederationRevokePayload,
    MessageBody, MessageHistoryQuery, MessageId, MessageRecord, OutboxId, PeerAddress, PeerSummary,
    RedeliveryPolicy, RegisterInput, ReverseSyncContext, RevokeMessageInput, SendMessageInput,
    SessionId, SessionRecord, SessionSecret, TimestampMs, Workspace, elapsed_ms_since,
    next_ack_deadline_on_ack, normalize_optional_text, resolve_registration,
    resolve_session_attributes, validate_ack_note, validate_ack_transition,
    validate_conversation_id, validate_send_ack_lease, validate_session_metadata,
};
use crate::core::query::{
    ResolvedOutboundState, ResolvedOutboundSummary, is_remote_recipient_session,
};

mod federation;
mod query;
#[cfg(test)]
mod tests;

pub use federation::{
    AckRelayEnvelopesOutcome, ApplyDeliveryReceiptOutcome, ApplyDeliveryReceiptStatus,
    ApplyFederatedAckOutcome, ApplyFederatedAckStatus, ApplyRemoteRevokeOutcome,
    ApplyRemoteRevokeStatus, ClaimOutboxOutcome, EnqueueFederatedSendOutcome, EnqueueOutboxOutcome,
    MarkOutboxDeliveredOutcome, ReconcileOriginRevokeOutcome, ReconcileOriginRevokeStatus,
    RelayRevokeOutcome, RelayRevokeStatus, SettleAbortedSendOutcome, UpdateOutboxOutcome,
};
pub(crate) use federation::{insert_or_dedup_outbox, verify_outbound_target_node};

/// Pure in-memory representation of the broker's sessions and durable message queue.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BrokerState {
    pub sessions: BTreeMap<SessionId, SessionRecord>,
    pub session_secrets: BTreeMap<SessionId, SessionSecret>,
    pub messages: BTreeMap<MessageId, MessageRecord>,
    pub federation_outbox: BTreeMap<OutboxId, FederationOutboxEntry>,
    pub protected_sessions: BTreeSet<SessionId>,
    pub next_message_id: i64,
    pub next_outbox_id: i64,
}

/// Result of registering or refreshing a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisterOutcome {
    pub state: BrokerState,
    pub session: SessionRecord,
    pub session_secret: SessionSecret,
    pub created: bool,
    pub superseded_existing: bool,
}

/// Result of enqueueing (or deduplicating) a peer-to-peer message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnqueueOutcome {
    pub state: BrokerState,
    pub message: MessageRecord,
    pub deduplicated: bool,
}

/// One stored (or deduplicated) message inside a batch enqueue outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnqueuedMessage {
    pub message: MessageRecord,
    pub deduplicated: bool,
}

/// Result of atomically enqueueing a batch of peer-to-peer messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnqueueBatchOutcome {
    pub state: BrokerState,
    pub messages: Vec<EnqueuedMessage>,
}

/// Result of atomically claiming due alerts and enqueueing synthetic notifications.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimAndEnqueueAlertsOutcome {
    pub state: BrokerState,
    pub sweep: AlertSweepOutcome,
}

/// Result of atomically delivering pending messages for a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliverOutcome {
    pub state: BrokerState,
    pub delivered: Vec<MessageRecord>,
    pub reverse_outbox: Vec<FederationOutboxEntry>,
}

/// Result of atomically claiming a single correlated reply for a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimReplyOutcome {
    pub state: BrokerState,
    pub reply: Option<MessageRecord>,
    pub reverse_outbox: Option<FederationOutboxEntry>,
}

/// Result of revoking a pending or `queued_for_peer` outbound message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevokeOutcome {
    pub state: BrokerState,
    pub message: MessageRecord,
    pub remote_revoke_queued: bool,
    pub revoke_outbox: Option<FederationOutboxEntry>,
}

/// Result of transitioning a message's recipient acknowledgment status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AckOutcome {
    pub state: BrokerState,
    pub message: MessageRecord,
    pub reverse_outbox: Option<FederationOutboxEntry>,
}

/// Result of atomically claiming due unread-timeout alert messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimDueAlertsOutcome {
    pub state: BrokerState,
    pub claimed: Vec<MessageRecord>,
}

/// Result of idempotently stamping `unread_surfaced_at` on pending outbound messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkUnreadSurfacedOutcome {
    pub state: BrokerState,
    pub marked_count: usize,
}

/// Result of atomically claiming one-time resolutions for previously surfaced outbound messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimResolvedOutboundOutcome {
    pub state: BrokerState,
    pub resolved: Vec<ResolvedOutboundSummary>,
}

impl BrokerState {
    pub fn new() -> Self {
        Self {
            sessions: BTreeMap::new(),
            session_secrets: BTreeMap::new(),
            messages: BTreeMap::new(),
            federation_outbox: BTreeMap::new(),
            protected_sessions: BTreeSet::new(),
            next_message_id: 1,
            next_outbox_id: 1,
        }
    }

    pub fn verify_session_secret(&self, session_id: &SessionId, secret: &SessionSecret) -> bool {
        self.session_secrets
            .get(session_id)
            .is_some_and(|stored| stored.constant_time_eq(secret))
    }

    /// Registers a session, refreshes an authorized session's metadata and heartbeat,
    /// or reclaims an expired session with no active listener.
    pub fn register(&self, input: RegisterInput) -> Result<RegisterOutcome, DomainError> {
        let vendor = ClientVendor::parse(input.vendor.as_label())?;
        let workspace = Workspace::parse(&input.workspace)?;
        let description = normalize_optional_text(input.description.as_deref());
        let incoming_conversation_id = validate_conversation_id(input.conversation_id.as_deref())?;
        let incoming_metadata = validate_session_metadata(&input.metadata)?;

        let existing_record = self.sessions.get(&input.session_id);
        let existing = match existing_record {
            Some(record) => ExistingSession::Present {
                registered_at: record.registered_at,
                last_seen_at: record.last_seen_at,
                exited_at: record.exited_at,
                secret: self.session_secrets.get(&input.session_id),
                session_epoch: record.session_epoch,
            },
            None => ExistingSession::Absent,
        };
        let resolution = resolve_registration(existing, &input)?;
        let (conversation_id, metadata) = resolve_session_attributes(
            resolution.created,
            existing_record.and_then(|record| record.conversation_id.as_deref()),
            existing_record.map(|record| &record.metadata),
            incoming_conversation_id,
            incoming_metadata,
        )?;

        let record = SessionRecord {
            session_id: input.session_id.clone(),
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
        };

        let sessions = self
            .sessions
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .chain(std::iter::once((record.session_id.clone(), record.clone())))
            .collect();

        let session_secrets = self
            .session_secrets
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .chain(std::iter::once((
                record.session_id.clone(),
                resolution.session_secret.clone(),
            )))
            .collect();

        let protected_sessions = if input.static_identity.is_some() {
            self.protected_sessions
                .iter()
                .cloned()
                .chain(std::iter::once(record.session_id.clone()))
                .collect()
        } else {
            self.protected_sessions.clone()
        };

        Ok(RegisterOutcome {
            state: Self {
                sessions,
                session_secrets,
                messages: self.messages.clone(),
                federation_outbox: self.federation_outbox.clone(),
                protected_sessions,
                next_message_id: self.next_message_id,
                next_outbox_id: self.next_outbox_id,
            },
            session: record,
            session_secret: resolution.session_secret,
            created: resolution.created,
            superseded_existing: resolution.superseded_existing,
        })
    }

    /// Marks an existing session as cleanly exited at `exited_at` so it disappears from
    /// active peer listings and can be reclaimed immediately on relaunch while preserving
    /// any pending messages queued for it.
    pub fn mark_session_exited(
        &self,
        session_id: &SessionId,
        exited_at: TimestampMs,
    ) -> (Self, bool) {
        let mut found = false;
        let sessions = self
            .sessions
            .iter()
            .map(|(id, session)| {
                let updated = if id == session_id {
                    found = true;
                    SessionRecord {
                        exited_at: Some(exited_at),
                        ..session.clone()
                    }
                } else {
                    session.clone()
                };
                (id.clone(), updated)
            })
            .collect();

        (
            Self {
                sessions,
                session_secrets: self.session_secrets.clone(),
                messages: self.messages.clone(),
                federation_outbox: self.federation_outbox.clone(),
                protected_sessions: self.protected_sessions.clone(),
                next_message_id: self.next_message_id,
                next_outbox_id: self.next_outbox_id,
            },
            found,
        )
    }

    /// Lists active sessions within the TTL window, ordered deterministically by `SessionId`.
    pub fn list_sessions(&self, now: TimestampMs, ttl_seconds: u64) -> Vec<PeerSummary> {
        let cutoff = now.saturating_sub_secs(ttl_seconds);
        self.sessions
            .values()
            .filter(|session| session.exited_at.is_none() && session.last_seen_at >= cutoff)
            .map(|session| {
                let unread_count = self
                    .messages
                    .values()
                    .filter(|msg| msg.to_session == session.session_id && msg.status.is_pending())
                    .count();
                PeerSummary {
                    session_id: session.session_id.clone(),
                    vendor: session.vendor.clone(),
                    workspace: session.workspace.clone(),
                    description: session.description.clone(),
                    conversation_id: session.conversation_id.clone(),
                    metadata: session.metadata.clone(),
                    supports_claude_channel: session.supports_claude_channel,
                    mode: session.mode,
                    registered_at: session.registered_at,
                    last_seen_at: session.last_seen_at,
                    unread_count,
                }
            })
            .collect()
    }

    /// Enqueues a durable message to a registered target session, or returns the original
    /// message when `(from_session, idempotency_key)` was already stored with a matching payload.
    pub fn send_message(&self, input: SendMessageInput) -> Result<EnqueueOutcome, DomainError> {
        let body = MessageBody::parse(&input.body)?;
        let thread_id = normalize_optional_text(input.thread_id.as_deref());
        let ack_timeout_seconds =
            validate_send_ack_lease(input.require_ack, input.ack_timeout_seconds)?;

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
            ) {
                let sessions =
                    touch_session_activity(&self.sessions, &input.from_session, input.now);
                return Ok(EnqueueOutcome {
                    state: Self {
                        sessions,
                        session_secrets: self.session_secrets.clone(),
                        messages: self.messages.clone(),
                        federation_outbox: self.federation_outbox.clone(),
                        protected_sessions: self.protected_sessions.clone(),
                        next_message_id: self.next_message_id,
                        next_outbox_id: self.next_outbox_id,
                    },
                    message: existing.clone(),
                    deduplicated: true,
                });
            }
            return Err(DomainError::IdempotencyConflict {
                idempotency_key: key.clone(),
                existing_message_id: existing.id,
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
        };

        let messages = self
            .messages
            .iter()
            .map(|(k, v)| (*k, v.clone()))
            .chain(std::iter::once((id, message.clone())))
            .collect();

        let sessions = touch_session_activity(&self.sessions, &message.from_session, input.now);

        Ok(EnqueueOutcome {
            state: Self {
                sessions,
                session_secrets: self.session_secrets.clone(),
                messages,
                federation_outbox: self.federation_outbox.clone(),
                protected_sessions: self.protected_sessions.clone(),
                next_message_id: id.as_i64().saturating_add(1),
                next_outbox_id: self.next_outbox_id,
            },
            message,
            deduplicated: false,
        })
    }

    /// Atomically enqueues a batch of durable messages.
    ///
    /// If any message in `inputs` fails validation or target lookup, the entire batch fails
    /// without mutating `self`.
    pub fn send_messages_batch(
        &self,
        inputs: Vec<SendMessageInput>,
    ) -> Result<EnqueueBatchOutcome, DomainError> {
        if inputs.is_empty() {
            return Ok(EnqueueBatchOutcome {
                state: self.clone(),
                messages: Vec::new(),
            });
        }
        let mut next_state = self.clone();
        let mut messages = Vec::with_capacity(inputs.len());
        for input in inputs {
            let outcome = next_state.send_message(input)?;
            next_state = outcome.state;
            messages.push(EnqueuedMessage {
                message: outcome.message,
                deduplicated: outcome.deduplicated,
            });
        }
        Ok(EnqueueBatchOutcome {
            state: next_state,
            messages,
        })
    }

    /// Atomically re-queues eligible expired unacked `require_ack` messages (when `redelivery`
    /// is enabled) and drains all pending messages for `session_id` in FIFO order, recording
    /// `delivered_at`, `delivery_attempts`, and `ack_deadline_at_ms`.
    pub fn drain_unread(
        &self,
        session_id: &SessionId,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
    ) -> DeliverOutcome {
        self.drain_unread_with_reverse_sync(session_id, now, redelivery, None)
            .unwrap_or_else(|_| DeliverOutcome {
                state: self.clone(),
                delivered: Vec::new(),
                reverse_outbox: Vec::new(),
            })
    }

    /// Variant of [`Self::drain_unread`] that atomically enqueues reverse `delivery_receipt`
    /// entries in `federation_outbox` for every drained inbound federated message when
    /// `reverse_sync` is supplied.
    pub fn drain_unread_with_reverse_sync(
        &self,
        session_id: &SessionId,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
        reverse_sync: Option<&ReverseSyncContext>,
    ) -> Result<DeliverOutcome, DomainError> {
        let mut delivered = Vec::new();
        let messages = self
            .messages
            .iter()
            .map(|(id, msg)| {
                let candidate =
                    if msg.to_session == *session_id && redelivery.should_requeue(msg, now) {
                        msg.clone()
                            .requeue_expired()
                            .unwrap_or_else(|_| msg.clone())
                    } else {
                        msg.clone()
                    };
                let updated =
                    if candidate.to_session == *session_id && candidate.status.is_pending() {
                        let next = candidate.deliver(now).unwrap_or_else(|_| msg.clone());
                        delivered.push(next.clone());
                        next
                    } else {
                        candidate
                    };
                (*id, updated)
            })
            .collect();

        let mut federation_outbox = self.federation_outbox.clone();
        let mut next_outbox_id = self.next_outbox_id;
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
                    let payload_json = serde_json::to_string(&payload).map_err(|err| {
                        DomainError::InvalidOutboxPayload {
                            reason: format!("failed to serialize delivery_receipt payload: {err}"),
                        }
                    })?;
                    let envelope_id = ctx.envelope_id_at(now, seq)?;
                    seq = seq.saturating_add(1);
                    let (entry, _dedup) = insert_or_dedup_outbox(
                        &mut federation_outbox,
                        &mut next_outbox_id,
                        FederationEnvelopeKind::DeliveryReceipt,
                        orig_node.clone(),
                        next_hop,
                        ctx.local_node.clone(),
                        msg.origin_message_id,
                        envelope_id,
                        Some(msg.id),
                        payload_json,
                        now,
                    )?;
                    reverse_outbox.push(entry);
                }
            }
        }

        let sessions = touch_session_activity(&self.sessions, session_id, now);

        Ok(DeliverOutcome {
            state: Self {
                sessions,
                session_secrets: self.session_secrets.clone(),
                messages,
                federation_outbox,
                protected_sessions: self.protected_sessions.clone(),
                next_message_id: self.next_message_id,
                next_outbox_id,
            },
            delivered,
            reverse_outbox,
        })
    }

    /// Atomically claims the earliest pending (or eligible expired `require_ack` when `redelivery`
    /// is enabled) message addressed to `to_session` from `from_session` created at or after
    /// `since` (and matching `thread_id` when supplied), marking only that message delivered while
    /// leaving all other messages untouched.
    pub fn drain_matching_reply(
        &self,
        to_session: &SessionId,
        from_session: &SessionId,
        thread_id: Option<&str>,
        since: TimestampMs,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
    ) -> ClaimReplyOutcome {
        self.drain_matching_reply_with_reverse_sync(
            to_session,
            from_session,
            thread_id,
            since,
            now,
            redelivery,
            None,
        )
        .unwrap_or_else(|_| ClaimReplyOutcome {
            state: self.clone(),
            reply: None,
            reverse_outbox: None,
        })
    }

    /// Variant of [`Self::drain_matching_reply`] that atomically enqueues a reverse
    /// `delivery_receipt` entry in `federation_outbox` when the claimed reply is an inbound
    /// federated message and `reverse_sync` is supplied.
    #[allow(clippy::too_many_arguments)]
    pub fn drain_matching_reply_with_reverse_sync(
        &self,
        to_session: &SessionId,
        from_session: &SessionId,
        thread_id: Option<&str>,
        since: TimestampMs,
        now: TimestampMs,
        redelivery: RedeliveryPolicy,
        reverse_sync: Option<&ReverseSyncContext>,
    ) -> Result<ClaimReplyOutcome, DomainError> {
        let expected_thread = normalize_optional_text(thread_id);
        let matched = self
            .messages
            .values()
            .find(|msg| {
                msg.to_session == *to_session
                    && msg.from_session == *from_session
                    && msg.created_at >= since
                    && expected_thread
                        .as_deref()
                        .is_none_or(|expected| msg.thread_id.as_deref() == Some(expected))
                    && (msg.status.is_pending() || redelivery.should_requeue(msg, now))
            })
            .and_then(|msg| {
                let pending = if msg.status.is_pending() {
                    msg.clone()
                } else {
                    msg.clone().requeue_expired().ok()?
                };
                pending.deliver(now).ok()
            });

        let matched_id = matched.as_ref().map(|msg| msg.id);
        let messages = self
            .messages
            .iter()
            .map(|(id, msg)| {
                let updated = match (&matched, matched_id) {
                    (Some(claimed), Some(target_id)) if target_id == *id => claimed.clone(),
                    _ => msg.clone(),
                };
                (*id, updated)
            })
            .collect();

        let mut federation_outbox = self.federation_outbox.clone();
        let mut next_outbox_id = self.next_outbox_id;
        let mut reverse_outbox = None;

        if let (Some(ctx), Some(msg)) = (reverse_sync, matched.as_ref())
            && let (Some(orig_node), Some(orig_env_id)) = (&msg.origin_node, &msg.envelope_id)
            && let Some(next_hop) = ctx.next_hop_for(orig_node)
        {
            let delivered_at = msg.status.delivered_at().unwrap_or(now);
            let payload = FederationDeliveryReceiptPayload {
                original_envelope_id: orig_env_id.clone(),
                delivered_at,
            };
            let payload_json = serde_json::to_string(&payload).map_err(|err| {
                DomainError::InvalidOutboxPayload {
                    reason: format!("failed to serialize delivery_receipt payload: {err}"),
                }
            })?;
            let envelope_id = ctx.envelope_id_at(now, 0)?;
            let (entry, _dedup) = insert_or_dedup_outbox(
                &mut federation_outbox,
                &mut next_outbox_id,
                FederationEnvelopeKind::DeliveryReceipt,
                orig_node.clone(),
                next_hop,
                ctx.local_node.clone(),
                msg.origin_message_id,
                envelope_id,
                Some(msg.id),
                payload_json,
                now,
            )?;
            reverse_outbox = Some(entry);
        }

        let sessions = touch_session_activity(&self.sessions, to_session, now);

        Ok(ClaimReplyOutcome {
            state: Self {
                sessions,
                session_secrets: self.session_secrets.clone(),
                messages,
                federation_outbox,
                protected_sessions: self.protected_sessions.clone(),
                next_message_id: self.next_message_id,
                next_outbox_id,
            },
            reply: matched,
            reverse_outbox,
        })
    }

    /// Revokes a pending or `queued_for_peer` outbound message sent by `from_session` using
    /// default routing for any post-handoff remote revoke tombstone.
    pub fn revoke_message(
        &self,
        from_session: &SessionId,
        message_id: MessageId,
        now: TimestampMs,
    ) -> Result<RevokeOutcome, DomainError> {
        self.revoke_message_with_routing(RevokeMessageInput {
            from_session: from_session.clone(),
            message_id,
            now,
            remote_revoke_next_hop: None,
            relayed_revoke_next_hop: None,
            paired_outbox_in_flight: false,
        })
    }

    /// Revokes an outbound message sent by `from_session`:
    /// - Local messages and pre-handoff `queued_for_peer` federated messages (paired `message`
    ///   outbox row still `pending`, `cancelled`, `dead_letter`, or absent) are atomically marked
    ///   `revoked` with any `pending` paired outbox row cancelled (`remote_revoke_queued = false`).
    /// - Post-handoff federated messages (`queued_for_peer` with `relayed`/`delivered` outbox row
    ///   or destination-`pending`) keep their honest current delivery state and atomically enqueue
    ///   (or deduplicate) a durable `revoke` tombstone in `federation_outbox`
    ///   (`remote_revoke_queued = true`).
    pub fn revoke_message_with_routing(
        &self,
        input: RevokeMessageInput,
    ) -> Result<RevokeOutcome, DomainError> {
        let Some(existing) = self.messages.get(&input.message_id) else {
            return Err(DomainError::UnknownMessage {
                message_id: input.message_id,
            });
        };
        if existing.from_session != input.from_session {
            return Err(DomainError::UnauthorizedSession {
                session_id: input.from_session,
            });
        }
        let paired_message_outbox = self.federation_outbox.values().find(|entry| {
            entry.local_message_id == Some(input.message_id)
                && entry.envelope_kind == FederationEnvelopeKind::Message
        });
        let remote_target_node = paired_message_outbox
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
                DeliveryStatus::QueuedForPeer => paired_message_outbox.is_some_and(|entry| {
                    matches!(
                        entry.state,
                        FederationOutboxState::Relayed | FederationOutboxState::Delivered
                    ) || (entry.state.is_pending() && input.paired_outbox_in_flight)
                }),
                DeliveryStatus::Pending => true,
                DeliveryStatus::Delivered { .. } | DeliveryStatus::Revoked { .. } => false,
            };

        if needs_remote_tombstone {
            let Some(origin_node) = existing.origin_node.clone() else {
                return Err(DomainError::MessageNotRevocable {
                    message_id: input.message_id,
                    state: existing.status.state(),
                });
            };
            let Some(envelope_id) = existing.envelope_id.clone() else {
                return Err(DomainError::MessageNotRevocable {
                    message_id: input.message_id,
                    state: existing.status.state(),
                });
            };
            let Some(target_node) = remote_target_node else {
                return Err(DomainError::MessageNotRevocable {
                    message_id: input.message_id,
                    state: existing.status.state(),
                });
            };

            let next_hop_node = if paired_message_outbox
                .is_some_and(|entry| entry.state == FederationOutboxState::Relayed)
            {
                if let Some(paired) = paired_message_outbox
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
                    .or_else(|| paired_message_outbox.map(|entry| entry.next_hop_node.clone()))
                    .unwrap_or_else(|| target_node.clone())
            };

            let sessions = touch_session_activity(&self.sessions, &input.from_session, input.now);
            if let Some(existing_revoke) = self.federation_outbox.values().find(|entry| {
                entry.origin_node == origin_node
                    && entry.envelope_id == envelope_id
                    && entry.envelope_kind == FederationEnvelopeKind::Revoke
                    && entry.target_node == target_node
            }) {
                let (federation_outbox, returned_revoke) = match existing_revoke.state {
                    FederationOutboxState::Pending | FederationOutboxState::Relayed => {
                        (self.federation_outbox.clone(), existing_revoke.clone())
                    }
                    FederationOutboxState::DeadLetter
                    | FederationOutboxState::Cancelled
                    | FederationOutboxState::Delivered => {
                        let rearmed = FederationOutboxEntry {
                            state: FederationOutboxState::Pending,
                            next_hop_node,
                            attempts: 0,
                            next_attempt_at: input.now,
                            last_error: None,
                            updated_at: input.now,
                            ..existing_revoke.clone()
                        };
                        let updated_outbox = self
                            .federation_outbox
                            .iter()
                            .map(|(id, entry)| {
                                let next = if *id == rearmed.id {
                                    rearmed.clone()
                                } else {
                                    entry.clone()
                                };
                                (*id, next)
                            })
                            .collect();
                        (updated_outbox, rearmed)
                    }
                };
                return Ok(RevokeOutcome {
                    state: Self {
                        sessions,
                        federation_outbox,
                        ..self.clone()
                    },
                    message: existing.clone(),
                    remote_revoke_queued: true,
                    revoke_outbox: Some(returned_revoke),
                });
            }

            let payload = FederationRevokePayload {
                original_envelope_id: envelope_id.clone(),
                revoked_at: input.now,
                action: FederationRevokeAction::Request,
            };
            let payload_json = serde_json::to_string(&payload).map_err(|err| {
                DomainError::InvalidOutboxPayload {
                    reason: format!("failed to serialize revoke payload: {err}"),
                }
            })?;
            let outbox_id = OutboxId::new(self.next_outbox_id.max(1))?;
            let entry = FederationOutboxEntry {
                id: outbox_id,
                envelope_kind: FederationEnvelopeKind::Revoke,
                target_node,
                next_hop_node,
                origin_node,
                origin_message_id: Some(existing.id),
                envelope_id,
                local_message_id: Some(existing.id),
                payload_json,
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

            return Ok(RevokeOutcome {
                state: Self {
                    sessions,
                    federation_outbox,
                    next_outbox_id: outbox_id.as_i64().saturating_add(1),
                    ..self.clone()
                },
                message: existing.clone(),
                remote_revoke_queued: true,
                revoke_outbox: Some(entry),
            });
        }

        let was_queued_for_peer = existing.status.is_queued_for_peer();
        let status = existing.status.revoke(input.now).map_err(|state| {
            DomainError::MessageNotRevocable {
                message_id: input.message_id,
                state,
            }
        })?;

        let revoked = MessageRecord {
            status,
            ack_deadline_at_ms: None,
            ack_expired: false,
            ..existing.clone()
        };

        let messages = self
            .messages
            .iter()
            .map(|(id, msg)| {
                let updated = if *id == input.message_id {
                    revoked.clone()
                } else {
                    msg.clone()
                };
                (*id, updated)
            })
            .collect();

        let federation_outbox = if was_queued_for_peer {
            self.federation_outbox
                .iter()
                .map(|(id, entry)| {
                    let updated = if entry.local_message_id == Some(input.message_id)
                        && entry.state.is_pending()
                    {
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
                .collect()
        } else {
            self.federation_outbox.clone()
        };

        let sessions = touch_session_activity(&self.sessions, &input.from_session, input.now);

        Ok(RevokeOutcome {
            state: Self {
                sessions,
                session_secrets: self.session_secrets.clone(),
                messages,
                federation_outbox,
                protected_sessions: self.protected_sessions.clone(),
                next_message_id: self.next_message_id,
                next_outbox_id: self.next_outbox_id,
            },
            message: revoked,
            remote_revoke_queued: false,
            revoke_outbox: None,
        })
    }

    /// Transitions a message's recipient acknowledgment status (`accepted`, `started`, `finished`,
    /// `failed`).
    ///
    /// When the message is still [`DeliveryStatus::Pending`] (for example, pushed via MCP
    /// Channels without a `wait` drain), atomically promotes it to `Delivered { at: input.now }`
    /// and increments `delivery_attempts` so `require_ack` leases, `unread_timeout_alert`
    /// suppression, and `revoke` guards stay consistent. Enforces recipient-only authorization
    /// (`to_session == caller_session`), rejects `revoked` messages and invalid state transitions
    /// with [`DomainError::InvalidAckTransition`], and validates `note` length
    /// (`<= MAX_ACK_NOTE_BYTES` UTF-8 bytes).
    pub fn ack_message(&self, input: AckMessageInput) -> Result<AckOutcome, DomainError> {
        self.ack_message_with_reverse_sync(input, None)
    }

    /// Variant of [`Self::ack_message`] that atomically enqueues a reverse `ack` entry in
    /// `federation_outbox` when acknowledging an inbound federated message and `reverse_sync`
    /// is supplied.
    pub fn ack_message_with_reverse_sync(
        &self,
        input: AckMessageInput,
        reverse_sync: Option<&ReverseSyncContext>,
    ) -> Result<AckOutcome, DomainError> {
        let ack_note = validate_ack_note(input.note.as_deref())?;
        let Some(existing) = self.messages.get(&input.message_id) else {
            return Err(DomainError::UnknownMessage {
                message_id: input.message_id,
            });
        };
        if existing.to_session != input.caller_session {
            return Err(DomainError::UnauthorizedAck {
                message_id: input.message_id,
                session_id: input.caller_session,
            });
        }
        let next_ack_state = validate_ack_transition(
            existing.status.state(),
            existing.ack_state,
            input.status,
            input.message_id,
        )?;
        let (next_status, next_delivery_attempts) = match existing.status {
            DeliveryStatus::Pending => (
                DeliveryStatus::Delivered { at: input.now },
                existing.delivery_attempts.saturating_add(1),
            ),
            other @ (DeliveryStatus::QueuedForPeer
            | DeliveryStatus::Delivered { .. }
            | DeliveryStatus::Revoked { .. }) => (other, existing.delivery_attempts),
        };
        let ack_deadline_at_ms = next_ack_deadline_on_ack(
            next_status.state(),
            existing.require_ack,
            existing.ack_timeout_seconds,
            next_ack_state,
            input.now,
        );
        let ack_expiry_alert_sent_at = if next_ack_state.is_terminal() {
            existing.ack_expiry_alert_sent_at
        } else {
            None
        };

        let updated_message = MessageRecord {
            status: next_status,
            delivery_attempts: next_delivery_attempts,
            ack_state: next_ack_state,
            ack_updated_at_ms: Some(input.now),
            ack_note,
            ack_deadline_at_ms,
            ack_expired: false,
            ack_expiry_alert_sent_at,
            ..existing.clone()
        };

        let messages = self
            .messages
            .iter()
            .map(|(id, msg)| {
                let updated = if *id == input.message_id {
                    updated_message.clone()
                } else {
                    msg.clone()
                };
                (*id, updated)
            })
            .collect();

        let mut federation_outbox = self.federation_outbox.clone();
        let mut next_outbox_id = self.next_outbox_id;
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
            let payload_json = serde_json::to_string(&payload).map_err(|err| {
                DomainError::InvalidOutboxPayload {
                    reason: format!("failed to serialize ack payload: {err}"),
                }
            })?;
            let envelope_id = ctx.envelope_id_at(input.now, 0)?;
            let (entry, _dedup) = insert_or_dedup_outbox(
                &mut federation_outbox,
                &mut next_outbox_id,
                FederationEnvelopeKind::Ack,
                orig_node.clone(),
                next_hop,
                ctx.local_node.clone(),
                updated_message.origin_message_id,
                envelope_id,
                Some(updated_message.id),
                payload_json,
                input.now,
            )?;
            reverse_outbox = Some(entry);
        }

        let sessions = touch_session_activity(&self.sessions, &input.caller_session, input.now);

        Ok(AckOutcome {
            state: Self {
                sessions,
                session_secrets: self.session_secrets.clone(),
                messages,
                federation_outbox,
                protected_sessions: self.protected_sessions.clone(),
                next_message_id: self.next_message_id,
                next_outbox_id,
            },
            message: updated_message,
            reverse_outbox,
        })
    }

    /// Atomically claims up to `limit` pending or `queued_for_peer` messages whose
    /// `unread_alert_at <= now` and `unread_alert_sent_at` is `None`, ordered deterministically
    /// by `(unread_alert_at ASC, id ASC)`, marking each claimed message with
    /// `unread_alert_sent_at = Some(now)` without changing its delivery state.
    #[must_use]
    pub fn claim_due_unread_alerts(&self, now: TimestampMs, limit: usize) -> ClaimDueAlertsOutcome {
        if limit == 0 {
            return ClaimDueAlertsOutcome {
                state: self.clone(),
                claimed: Vec::new(),
            };
        }

        let mut eligible: Vec<(TimestampMs, MessageId)> = self
            .messages
            .values()
            .filter_map(|msg| {
                let alert_at = msg.unread_alert_at?;
                (matches!(
                    msg.status,
                    DeliveryStatus::QueuedForPeer | DeliveryStatus::Pending
                ) && alert_at <= now
                    && msg.unread_alert_sent_at.is_none())
                .then_some((alert_at, msg.id))
            })
            .collect();
        eligible.sort_unstable();
        eligible.truncate(limit);

        if eligible.is_empty() {
            return ClaimDueAlertsOutcome {
                state: self.clone(),
                claimed: Vec::new(),
            };
        }

        let claimed_ids: std::collections::BTreeSet<MessageId> =
            eligible.iter().map(|(_, id)| *id).collect();
        let messages: BTreeMap<MessageId, MessageRecord> = self
            .messages
            .iter()
            .map(|(id, msg)| {
                let updated = if claimed_ids.contains(id) {
                    MessageRecord {
                        unread_alert_sent_at: Some(now),
                        ..msg.clone()
                    }
                } else {
                    msg.clone()
                };
                (*id, updated)
            })
            .collect();

        let claimed: Vec<MessageRecord> = eligible
            .into_iter()
            .filter_map(|(_, id)| messages.get(&id).cloned())
            .collect();

        ClaimDueAlertsOutcome {
            state: Self {
                sessions: self.sessions.clone(),
                session_secrets: self.session_secrets.clone(),
                messages,
                federation_outbox: self.federation_outbox.clone(),
                protected_sessions: self.protected_sessions.clone(),
                next_message_id: self.next_message_id,
                next_outbox_id: self.next_outbox_id,
            },
            claimed,
        }
    }

    /// Atomically claims up to `limit` delivered `require_ack` messages in `AckState::Started`
    /// whose `ack_deadline_at_ms <= now` and `ack_expiry_alert_sent_at` is `None`, ordered
    /// deterministically by `(ack_deadline_at_ms ASC, id ASC)`, marking each claimed message with
    /// `ack_expiry_alert_sent_at = Some(now)` without changing its delivery or ack state.
    #[must_use]
    pub fn claim_due_ack_expiry_alerts(
        &self,
        now: TimestampMs,
        limit: usize,
    ) -> ClaimDueAlertsOutcome {
        if limit == 0 {
            return ClaimDueAlertsOutcome {
                state: self.clone(),
                claimed: Vec::new(),
            };
        }

        let mut eligible: Vec<(TimestampMs, MessageId)> = self
            .messages
            .values()
            .filter_map(|msg| {
                let deadline = msg.ack_deadline_at_ms?;
                (matches!(msg.status, DeliveryStatus::Delivered { .. })
                    && msg.require_ack
                    && msg.ack_state == AckState::Started
                    && deadline <= now
                    && msg.ack_expiry_alert_sent_at.is_none())
                .then_some((deadline, msg.id))
            })
            .collect();
        eligible.sort_unstable();
        eligible.truncate(limit);

        if eligible.is_empty() {
            return ClaimDueAlertsOutcome {
                state: self.clone(),
                claimed: Vec::new(),
            };
        }

        let claimed_ids: std::collections::BTreeSet<MessageId> =
            eligible.iter().map(|(_, id)| *id).collect();
        let messages: BTreeMap<MessageId, MessageRecord> = self
            .messages
            .iter()
            .map(|(id, msg)| {
                let updated = if claimed_ids.contains(id) {
                    MessageRecord {
                        ack_expiry_alert_sent_at: Some(now),
                        ..msg.clone()
                    }
                } else {
                    msg.clone()
                };
                (*id, updated)
            })
            .collect();

        let claimed: Vec<MessageRecord> = eligible
            .into_iter()
            .filter_map(|(_, id)| messages.get(&id).cloned())
            .collect();

        ClaimDueAlertsOutcome {
            state: Self {
                sessions: self.sessions.clone(),
                session_secrets: self.session_secrets.clone(),
                messages,
                federation_outbox: self.federation_outbox.clone(),
                protected_sessions: self.protected_sessions.clone(),
                next_message_id: self.next_message_id,
                next_outbox_id: self.next_outbox_id,
            },
            claimed,
        }
    }

    /// Atomically claims up to `limit` due alerts of `kind`, evaluates suppression rules against
    /// persisted session state and `active_listeners`, and enqueues synthetic broker notifications
    /// for eligible senders.
    ///
    /// If any notification build or enqueue fails, no claim timestamps or synthetic alerts are
    /// committed.
    pub fn claim_and_enqueue_due_alerts(
        &self,
        kind: AlertSweepKind,
        now: TimestampMs,
        limit: usize,
        session_ttl_seconds: u64,
        active_listeners: &BTreeSet<SessionId>,
    ) -> Result<ClaimAndEnqueueAlertsOutcome, DomainError> {
        if limit == 0 {
            return Ok(ClaimAndEnqueueAlertsOutcome {
                state: self.clone(),
                sweep: AlertSweepOutcome::default(),
            });
        }

        let claimed_outcome = match kind {
            AlertSweepKind::UnreadTimeout => self.claim_due_unread_alerts(now, limit),
            AlertSweepKind::AckExpiry => self.claim_due_ack_expiry_alerts(now, limit),
        };
        let mut next_state = claimed_outcome.state;
        let claimed = claimed_outcome.claimed;
        let claimed_count = claimed.len();
        let mut enqueued = Vec::with_capacity(claimed_count);
        let mut suppressed = Vec::new();

        for original in claimed {
            kind.assert_claimed(&original, now);

            let sender = next_state.sessions.get(&original.from_session);
            let sender_has_listener = active_listeners.contains(&original.from_session);
            match decide_unread_alert(
                &original,
                sender,
                sender_has_listener,
                now,
                session_ttl_seconds,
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

            let recipient = next_state.sessions.get(&original.to_session);
            let recipient_status = if is_remote_recipient_session(
                &original.to_session,
                original.status.state(),
                recipient.is_some(),
            ) {
                None
            } else {
                Some(classify_live_session_status(
                    recipient,
                    active_listeners.contains(&original.to_session),
                    now,
                    session_ttl_seconds,
                ))
            };
            let alert_input = kind.build_input(&original, recipient_status, now)?;
            let stored = next_state.send_message(alert_input)?;
            kind.assert_stored(&stored.message);
            debug_assert!(
                !stored.deduplicated,
                "synthetic broker alert must never collide on idempotency_key"
            );
            next_state = stored.state;
            if matches!(kind, AlertSweepKind::UnreadTimeout) {
                next_state = next_state
                    .mark_outbound_unread_surfaced(&original.from_session, &[original.id], now)
                    .state;
            }
            enqueued.push(stored.message);
        }

        Ok(ClaimAndEnqueueAlertsOutcome {
            state: next_state,
            sweep: AlertSweepOutcome {
                claimed_count,
                enqueued,
                suppressed,
            },
        })
    }

    /// Idempotently stamps `unread_surfaced_at = Some(now)` on still-`pending` or
    /// `queued_for_peer` outbound messages owned by `from_session` whose `id` is in
    /// `message_ids` and whose `unread_surfaced_at` is currently `None`.
    #[must_use]
    pub fn mark_outbound_unread_surfaced(
        &self,
        from_session: &SessionId,
        message_ids: &[MessageId],
        now: TimestampMs,
    ) -> MarkUnreadSurfacedOutcome {
        let targets: BTreeSet<MessageId> = message_ids.iter().copied().collect();
        if targets.is_empty() {
            return MarkUnreadSurfacedOutcome {
                state: self.clone(),
                marked_count: 0,
            };
        }

        let mut marked_count = 0usize;
        let messages: BTreeMap<MessageId, MessageRecord> = self
            .messages
            .iter()
            .map(|(id, msg)| {
                let updated = if targets.contains(id)
                    && msg.from_session == *from_session
                    && matches!(
                        msg.status,
                        DeliveryStatus::QueuedForPeer | DeliveryStatus::Pending
                    )
                    && msg.unread_surfaced_at.is_none()
                {
                    marked_count = marked_count.saturating_add(1);
                    MessageRecord {
                        unread_surfaced_at: Some(now),
                        ..msg.clone()
                    }
                } else {
                    msg.clone()
                };
                (*id, updated)
            })
            .collect();

        if marked_count == 0 {
            return MarkUnreadSurfacedOutcome {
                state: self.clone(),
                marked_count: 0,
            };
        }

        MarkUnreadSurfacedOutcome {
            state: Self {
                sessions: self.sessions.clone(),
                session_secrets: self.session_secrets.clone(),
                messages,
                federation_outbox: self.federation_outbox.clone(),
                protected_sessions: self.protected_sessions.clone(),
                next_message_id: self.next_message_id,
                next_outbox_id: self.next_outbox_id,
            },
            marked_count,
        }
    }

    /// Atomically selects all previously surfaced outbound messages sent by `from_session`
    /// (`unread_surfaced_at.is_some()` and `unread_resolved_notified_at.is_none()`) that have
    /// reached `delivered` or `revoked`, ordered by `id ASC`, stamps
    /// `unread_resolved_notified_at = Some(now)` on those messages, and returns their summaries.
    #[must_use]
    pub fn claim_resolved_outbound_unreads(
        &self,
        from_session: &SessionId,
        now: TimestampMs,
    ) -> ClaimResolvedOutboundOutcome {
        let mut resolved = Vec::new();
        let mut claimed_ids = BTreeSet::new();

        for msg in self.messages.values() {
            if msg.from_session != *from_session
                || msg.unread_surfaced_at.is_none()
                || msg.unread_resolved_notified_at.is_some()
            {
                continue;
            }
            let summary = match msg.status {
                DeliveryStatus::QueuedForPeer | DeliveryStatus::Pending => continue,
                DeliveryStatus::Delivered { at } => ResolvedOutboundSummary {
                    message_id: msg.id,
                    to_session: msg.to_session.clone(),
                    thread_id: msg.thread_id.clone(),
                    state: ResolvedOutboundState::Delivered,
                    waited_seconds: Some(elapsed_ms_since(at, msg.created_at) / 1_000),
                },
                DeliveryStatus::Revoked { .. } => ResolvedOutboundSummary {
                    message_id: msg.id,
                    to_session: msg.to_session.clone(),
                    thread_id: msg.thread_id.clone(),
                    state: ResolvedOutboundState::Revoked,
                    waited_seconds: None,
                },
            };
            claimed_ids.insert(msg.id);
            resolved.push(summary);
        }

        if claimed_ids.is_empty() {
            return ClaimResolvedOutboundOutcome {
                state: self.clone(),
                resolved,
            };
        }

        let messages: BTreeMap<MessageId, MessageRecord> = self
            .messages
            .iter()
            .map(|(id, msg)| {
                let updated = if claimed_ids.contains(id) {
                    MessageRecord {
                        unread_resolved_notified_at: Some(now),
                        ..msg.clone()
                    }
                } else {
                    msg.clone()
                };
                (*id, updated)
            })
            .collect();

        ClaimResolvedOutboundOutcome {
            state: Self {
                sessions: self.sessions.clone(),
                session_secrets: self.session_secrets.clone(),
                messages,
                federation_outbox: self.federation_outbox.clone(),
                protected_sessions: self.protected_sessions.clone(),
                next_message_id: self.next_message_id,
                next_outbox_id: self.next_outbox_id,
            },
            resolved,
        }
    }

    /// Retrieves a single message strictly scoped to `from_session` or `to_session`.
    pub fn get_message(
        &self,
        caller_session: &SessionId,
        message_id: MessageId,
    ) -> Result<MessageRecord, DomainError> {
        let Some(existing) = self.messages.get(&message_id) else {
            return Err(DomainError::UnknownMessage { message_id });
        };
        if existing.from_session != *caller_session && existing.to_session != *caller_session {
            return Err(DomainError::UnauthorizedSession {
                session_id: caller_session.clone(),
            });
        }
        Ok(existing.clone())
    }

    /// Non-destructively retrieves conversation history strictly scoped to `query.caller_session`.
    ///
    /// Returns matching messages across all delivery states (`pending`, `delivered`, `revoked`)
    /// ordered deterministically by `id ASC`. When `query.since_id` is `Some(cursor)`, returns
    /// up to `query.effective_limit()` earliest matches with `id > cursor`. When `query.since_id`
    /// is `None`, returns up to `query.effective_limit()` most recent matches (still ordered `id ASC`).
    #[must_use]
    pub fn list_messages(&self, query: &MessageHistoryQuery) -> Vec<MessageRecord> {
        let limit = query.effective_limit();
        if limit == 0 {
            return Vec::new();
        }
        let normalized_thread = query.normalized_thread_id();
        match query.since_id {
            Some(cursor) => self
                .messages
                .range((
                    std::ops::Bound::Excluded(cursor),
                    std::ops::Bound::Unbounded,
                ))
                .map(|(_, msg)| msg)
                .filter(|msg| query.matches_scope_and_filters(msg, normalized_thread.as_deref()))
                .take(limit)
                .cloned()
                .collect(),
            None => {
                let mut recent: Vec<MessageRecord> = self
                    .messages
                    .values()
                    .rev()
                    .filter(|msg| {
                        query.matches_scope_and_filters(msg, normalized_thread.as_deref())
                    })
                    .take(limit)
                    .cloned()
                    .collect();
                recent.reverse();
                recent
            }
        }
    }

    /// Prunes ephemeral sessions whose heartbeat is older than `ttl_seconds`, deleting only
    /// messages addressed to that exact pruned local session set while keeping active sessions,
    /// protected static identities, and messages whose `to_session` is absent from `sessions`
    /// (such as remote `session@node` outbound records) intact.
    pub fn prune_expired(&self, now: TimestampMs, ttl_seconds: u64) -> Self {
        let cutoff = now.saturating_sub_secs(ttl_seconds);
        let expired_session_ids: BTreeSet<SessionId> = self
            .sessions
            .iter()
            .filter(|(id, session)| {
                session.last_seen_at < cutoff
                    && session.vendor.as_label() != "static"
                    && !self.protected_sessions.contains(*id)
            })
            .map(|(id, _)| id.clone())
            .collect();

        if expired_session_ids.is_empty() {
            return self.clone();
        }

        let sessions: BTreeMap<SessionId, SessionRecord> = self
            .sessions
            .iter()
            .filter(|(id, _)| !expired_session_ids.contains(*id))
            .map(|(id, session)| (id.clone(), session.clone()))
            .collect();

        let messages: BTreeMap<MessageId, MessageRecord> = self
            .messages
            .iter()
            .filter(|(_, msg)| !expired_session_ids.contains(&msg.to_session))
            .map(|(id, msg)| (*id, msg.clone()))
            .collect();

        let session_secrets = self
            .session_secrets
            .iter()
            .filter(|(id, _)| !expired_session_ids.contains(*id))
            .map(|(id, sec)| (id.clone(), sec.clone()))
            .collect();

        Self {
            sessions,
            session_secrets,
            messages,
            federation_outbox: self.federation_outbox.clone(),
            protected_sessions: self.protected_sessions.clone(),
            next_message_id: self.next_message_id,
            next_outbox_id: self.next_outbox_id,
        }
    }
}

pub(super) fn touch_session_activity(
    sessions: &BTreeMap<SessionId, SessionRecord>,
    session_id: &SessionId,
    now: TimestampMs,
) -> BTreeMap<SessionId, SessionRecord> {
    sessions
        .iter()
        .map(|(id, session)| {
            let updated = if id == session_id {
                SessionRecord {
                    last_seen_at: now.max(session.last_seen_at),
                    exited_at: None,
                    ..session.clone()
                }
            } else {
                session.clone()
            };
            (id.clone(), updated)
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod prune_tests {
    use super::*;
    use crate::core::harness::Harness;
    use crate::core::model::{RegisterMode, StaticIdentityPolicy};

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
    fn prune_expired_deletes_only_expired_local_sessions_and_preserves_unregistered_targets() {
        let static_secret = sec("sec-static");
        let mut state = BrokerState::new()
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
            .unwrap()
            .state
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
            .unwrap()
            .state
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
            .unwrap()
            .state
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
            .unwrap()
            .state;

        let msg_to_stale_pending = state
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
            .unwrap();
        state = msg_to_stale_pending.state;

        let msg_to_stale_revoked = state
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
            .unwrap();
        state = msg_to_stale_revoked
            .state
            .revoke_message(&sid("active"), msg_to_stale_revoked.message.id, ts(50_250))
            .unwrap()
            .state;

        let msg_from_stale_to_active = state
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
        state = msg_from_stale_to_active.state;

        let msg_to_static = state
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
        state = msg_to_static.state;

        let msg_to_dormant = state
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
        state = msg_to_dormant.state;

        // Simulate a future remote outbound message whose `to_session` is absent from `sessions`.
        let remote_msg_id = MessageId::new(state.next_message_id).unwrap();
        state.next_message_id += 1;
        state.messages.insert(
            remote_msg_id,
            MessageRecord {
                id: remote_msg_id,
                from_session: sid("active"),
                to_session: sid("remote-peer@node-2"),
                thread_id: None,
                idempotency_key: None,
                body: "queued for remote peer".to_owned(),
                metadata: BTreeMap::new(),
                status: DeliveryStatus::Pending,
                created_at: ts(50_500),
                ack_state: AckState::Unacked,
                ack_updated_at_ms: None,
                ack_note: None,
                require_ack: false,
                ack_timeout_seconds: None,
                ack_deadline_at_ms: None,
                delivery_attempts: 0,
                ack_expired: false,
                unread_alert_at: None,
                unread_alert_sent_at: None,
                ack_expiry_alert_sent_at: None,
                unread_surfaced_at: None,
                unread_resolved_notified_at: None,
                origin_node: None,
                origin_message_id: None,
                envelope_id: None,
            },
        );

        // When no local session is expired, everything (including remote target) stays intact.
        let unpruned = state.prune_expired(ts(20_000), 30);
        assert_eq!(unpruned, state);

        // At now = 60_000, ttl = 30s (cutoff = 30_000): only `stale` expires.
        let pruned = state.prune_expired(ts(60_000), 30);
        assert!(!pruned.sessions.contains_key(&sid("stale")));
        assert!(!pruned.session_secrets.contains_key(&sid("stale")));
        assert!(pruned.sessions.contains_key(&sid("static-protected")));
        assert!(pruned.sessions.contains_key(&sid("dormant-static")));
        assert!(pruned.sessions.contains_key(&sid("active")));

        // Messages addressed to expired local session `stale` are removed; all others survive.
        assert!(
            !pruned
                .messages
                .contains_key(&msg_to_stale_pending.message.id)
        );
        assert!(
            !pruned
                .messages
                .contains_key(&msg_to_stale_revoked.message.id)
        );
        assert!(
            pruned
                .messages
                .contains_key(&msg_from_stale_to_active.message.id)
        );
        assert!(pruned.messages.contains_key(&msg_to_static.message.id));
        assert!(pruned.messages.contains_key(&msg_to_dormant.message.id));
        assert!(
            pruned.messages.contains_key(&remote_msg_id),
            "messages whose to_session is absent from local sessions must survive prune_expired"
        );
    }
}
