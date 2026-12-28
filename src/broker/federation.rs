//! Pure anti-spoofing validation and broker orchestration for inbound federation ingest
//! (`POST /federation/ingest`) and relay pull/ack (`POST /federation/pull`, `/federation/pull/ack`).

use std::collections::BTreeMap;

use crate::core::{
    AckRelayEnvelopesInput, ApplyDeliveryReceiptInput, ApplyDeliveryReceiptStatus,
    ApplyFederatedAckInput, ApplyFederatedAckStatus, ApplyRemoteRevokeRequestInput,
    ApplyRemoteRevokeStatus, BROKER_SYSTEM_SESSION_ID, ClientVendor, DomainError,
    EnqueueRelayEnvelopeInput, EnvelopeId, FederationEnvelopeKind, FederationOutboxEntry,
    FederationOutboxState, FederationRevokeAction, IngestFederatedMessageInput, MessageBody,
    NodeId, PullRelayEnvelopesInput, RESERVED_MESSAGE_METADATA_KEYS,
    RESERVED_MESSAGE_METADATA_PREFIX, ReconcileOriginRevokeInput, ReconcileOriginRevokeStatus,
    RegisterInput, RegisterMode, RelayRevokeInput, RelayRevokeStatus, ReverseRevokeReplyConfig,
    SessionId, evaluate_direct_send, normalize_optional_text, resolve_ack_lease, validate_ack_note,
    validate_ack_timeout_seconds, validate_outbox_payload_json, validate_user_message_metadata,
};
use crate::protocol::http::{
    DEFAULT_FEDERATION_PULL_LIMIT, FederationEnvelope, FederationEnvelopePayload,
    FederationMessagePayload, IngestResponse, MAX_FEDERATION_PULL_LIMIT, PullAckRequest,
    PullAckResponse, PullRequest, PullResponse, PulledEnvelope,
};
use crate::storage::{BrokerStore, StorageError};

use super::federation_config::ResolvedFederationConfig;
use super::send::LocalArrivalContext;
use super::service::{BrokerError, BrokerService};

/// Typed errors produced while validating or executing inbound federation operations.
///
/// Mapped directly to HTTP status codes by `/federation/*` handlers without modifying
/// local message error status mappings. Error messages never leak secrets or unauthorized
/// local session identifiers.
#[derive(Debug, thiserror::Error)]
pub enum FederationIngestError {
    #[error("federation is disabled on this node")]
    FederationDisabled,
    #[error("relay pull endpoints require federation.mode: relay")]
    RelayModeRequired,
    #[error("unauthorized federation peer")]
    UnknownPeerNode,
    #[error(
        "peer \"{authenticated_peer}\" is not authorized to assert origin_node \"{origin_node}\""
    )]
    SpoofedOriginNode {
        authenticated_peer: NodeId,
        origin_node: NodeId,
    },
    #[error("forbidden federated sender: {reason}")]
    ForbiddenSenderSession { reason: String },
    #[error("forbidden federated target: {reason}")]
    ForbiddenTargetSession { reason: String },
    #[error("forbidden federated message metadata: {reason}")]
    ForbiddenMetadata { reason: String },
    #[error("policy denied for session \"{from_session}\": {reason}")]
    PolicyDenied {
        from_session: SessionId,
        reason: String,
    },
    #[error("cannot route envelope to target_node \"{target_node}\": {reason}")]
    UnroutableTargetNode {
        target_node: NodeId,
        reason: &'static str,
    },
    #[error("relay refused self-loop envelope targeting submitting peer \"{peer_node}\"")]
    RelaySelfLoop { peer_node: NodeId },
    #[error("invalid federation envelope payload: {reason}")]
    InvalidPayload { reason: String },
    #[error("target session is not registered on destination node")]
    UnknownTargetSession { target: SessionId },
    #[error("federation envelope kind \"{kind}\" is not supported for local destination ingest")]
    UnsupportedEnvelopeKind { kind: FederationEnvelopeKind },
    #[error("failed to read broker clock: {0}")]
    Clock(#[source] DomainError),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

/// Mutually exclusive success outcome of [`BrokerService::ingest_federation_envelope`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FederationIngestOutcome {
    /// Envelope targeted this node and was accepted into local inbox storage (`200 OK`).
    Local(IngestResponse),
    /// Envelope targeted a downstream peer while in `federation.mode: relay` and was durably
    /// queued in `federation_outbox` (`202 Accepted`).
    Relayed(IngestResponse),
}

/// Pure routing classification for an authenticated inbound federation envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IngestRoute {
    LocalDestination,
    RelayCustody,
}

/// Validated, normalized fields extracted from an inbound `message` federation payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ValidatedMessagePayload {
    pub bare_from: SessionId,
    pub qualified_from: SessionId,
    pub to_session: SessionId,
    pub thread_id: Option<String>,
    pub body: String,
    pub metadata: BTreeMap<String, String>,
    pub require_ack: bool,
    pub ack_timeout_seconds: Option<u64>,
}

impl ValidatedMessagePayload {
    /// Projects this validated message back into its canonical wire/outbox DTO.
    #[must_use]
    pub(crate) fn into_canonical_wire_payload(self) -> FederationMessagePayload {
        FederationMessagePayload {
            from_session: self.bare_from.as_str().to_owned(),
            to_session: self.to_session.as_str().to_owned(),
            thread_id: self.thread_id,
            body: self.body,
            metadata: self.metadata,
            require_ack: self.require_ack,
            ack_timeout_seconds: self.ack_timeout_seconds,
        }
    }
}

/// Validates that `authenticated_peer_node` is authorized to submit envelopes claiming
/// `origin_node`.
///
/// Fails closed when:
/// - `authenticated_peer_node` is not a configured peer;
/// - `origin_node` impersonates this daemon's own `local_node`; or
/// - `origin_node != authenticated_peer_node` and `authenticated_peer` is not a `trusted_relay`
///   explicitly allow-listing `origin_node` in `relay_for_nodes`.
pub(crate) fn validate_origin_authority(
    federation: &ResolvedFederationConfig,
    authenticated_peer_node: &NodeId,
    origin_node: &NodeId,
) -> Result<(), FederationIngestError> {
    let Some(authenticated_peer) = federation.peer(authenticated_peer_node) else {
        return Err(FederationIngestError::UnknownPeerNode);
    };
    if origin_node == &federation.local_node {
        return Err(FederationIngestError::SpoofedOriginNode {
            authenticated_peer: authenticated_peer_node.clone(),
            origin_node: origin_node.clone(),
        });
    }
    if origin_node != authenticated_peer_node
        && !authenticated_peer.allows_relay_origin(origin_node)
    {
        return Err(FederationIngestError::SpoofedOriginNode {
            authenticated_peer: authenticated_peer_node.clone(),
            origin_node: origin_node.clone(),
        });
    }
    Ok(())
}

/// Classifies whether an inbound envelope targets this daemon locally or a routable downstream
/// peer in `federation.mode: relay`.
pub(crate) fn validate_routing_target(
    federation: &ResolvedFederationConfig,
    authenticated_peer_node: &NodeId,
    target_node: &NodeId,
) -> Result<IngestRoute, FederationIngestError> {
    if target_node == &federation.local_node {
        return Ok(IngestRoute::LocalDestination);
    }
    if !federation.is_relay() {
        return Err(FederationIngestError::UnroutableTargetNode {
            target_node: target_node.clone(),
            reason: "target_node does not match local node and relay mode is disabled",
        });
    }
    if target_node == authenticated_peer_node {
        return Err(FederationIngestError::RelaySelfLoop {
            peer_node: authenticated_peer_node.clone(),
        });
    }
    if !federation.peers.contains_key(target_node) {
        return Err(FederationIngestError::UnroutableTargetNode {
            target_node: target_node.clone(),
            reason: "target_node is not a configured downstream peer",
        });
    }
    Ok(IngestRoute::RelayCustody)
}

/// Pure anti-spoofing and schema validation for a `message` federation payload.
///
/// When `default_ack_timeout_seconds` is `Some(default)`, resolves `require_ack: true` with
/// omitted `ack_timeout_seconds` against the destination node's default lease; when `None`
/// (relay custody), validates the lease fields without altering an omitted timeout.
pub(crate) fn validate_message_payload(
    origin_node: &NodeId,
    payload: &FederationMessagePayload,
    default_ack_timeout_seconds: Option<u64>,
) -> Result<ValidatedMessagePayload, FederationIngestError> {
    if payload.from_session.contains('@') {
        return Err(FederationIngestError::ForbiddenSenderSession {
            reason: "federated from_session must be a bare session_id without '@'".to_owned(),
        });
    }
    if payload.from_session.trim() == BROKER_SYSTEM_SESSION_ID {
        return Err(FederationIngestError::ForbiddenSenderSession {
            reason: format!(
                "federated from_session must not impersonate reserved session \"{BROKER_SYSTEM_SESSION_ID}\""
            ),
        });
    }
    let bare_from = SessionId::parse(&payload.from_session).map_err(|err| {
        FederationIngestError::InvalidPayload {
            reason: err.to_string(),
        }
    })?;
    let qualified_from =
        SessionId::parse(&format!("{}@{}", bare_from.as_str(), origin_node.as_str())).map_err(
            |err| FederationIngestError::InvalidPayload {
                reason: format!("qualified sender exceeds session_id constraints: {err}"),
            },
        )?;

    if payload.to_session.contains('@') {
        return Err(FederationIngestError::InvalidPayload {
            reason: "federated to_session must be a bare local session_id without '@'".to_owned(),
        });
    }
    if payload.to_session.trim() == BROKER_SYSTEM_SESSION_ID {
        return Err(FederationIngestError::ForbiddenTargetSession {
            reason: format!(
                "federated to_session must not target reserved session \"{BROKER_SYSTEM_SESSION_ID}\""
            ),
        });
    }
    let to_session = SessionId::parse(&payload.to_session).map_err(|err| {
        FederationIngestError::InvalidPayload {
            reason: err.to_string(),
        }
    })?;

    for key in payload.metadata.keys() {
        let trimmed = key.trim();
        if trimmed.starts_with(RESERVED_MESSAGE_METADATA_PREFIX)
            || RESERVED_MESSAGE_METADATA_KEYS.contains(&trimmed)
        {
            return Err(FederationIngestError::ForbiddenMetadata {
                reason: format!("metadata key \"{trimmed}\" is reserved"),
            });
        }
    }
    validate_user_message_metadata(&payload.metadata).map_err(|err| {
        FederationIngestError::InvalidPayload {
            reason: err.to_string(),
        }
    })?;

    let body =
        MessageBody::parse(&payload.body).map_err(|err| FederationIngestError::InvalidPayload {
            reason: err.to_string(),
        })?;
    let thread_id = normalize_optional_text(payload.thread_id.as_deref());

    let (require_ack, ack_timeout_seconds) = match default_ack_timeout_seconds {
        Some(default_secs) => resolve_ack_lease(
            payload.require_ack,
            payload.ack_timeout_seconds,
            default_secs,
        )
        .map_err(|err| FederationIngestError::InvalidPayload {
            reason: err.to_string(),
        })?,
        None => {
            let validated_timeout = validate_ack_timeout_seconds(payload.ack_timeout_seconds)
                .map_err(|err| FederationIngestError::InvalidPayload {
                    reason: err.to_string(),
                })?;
            if !payload.require_ack && validated_timeout.is_some() {
                return Err(FederationIngestError::InvalidPayload {
                    reason: "`ack_timeout_seconds` requires `require_ack: true`".to_owned(),
                });
            }
            (payload.require_ack, validated_timeout)
        }
    };

    Ok(ValidatedMessagePayload {
        bare_from,
        qualified_from,
        to_session,
        thread_id,
        body: body.into_inner(),
        metadata: payload.metadata.clone(),
        require_ack,
        ack_timeout_seconds,
    })
}

/// Resolves the outbound `next_hop_node` for sending a reverse control envelope back to
/// `target_node`, preferring a direct peer route, then configured fallback relay, then the
/// authenticated peer that submitted the triggering envelope.
fn resolve_reverse_next_hop(
    federation: &ResolvedFederationConfig,
    target_node: &NodeId,
    fallback_peer: &NodeId,
) -> NodeId {
    if federation.peer(target_node).is_some() {
        target_node.clone()
    } else if let Some(relay) = federation.fallback_relay_for(target_node) {
        relay.clone()
    } else {
        fallback_peer.clone()
    }
}

/// Serializes a validated control payload to canonical compact JSON within outbox size limits.
fn serialize_validated_control_payload<T: serde::Serialize>(
    payload: &T,
    kind: FederationEnvelopeKind,
) -> Result<String, FederationIngestError> {
    let json =
        serde_json::to_string(payload).map_err(|err| FederationIngestError::InvalidPayload {
            reason: format!("failed to serialize {kind} payload: {err}"),
        })?;
    validate_outbox_payload_json(&json).map_err(|err| FederationIngestError::InvalidPayload {
        reason: err.to_string(),
    })?;
    Ok(json)
}

/// Clamps an optional `POST /federation/pull` batch limit into `1..=MAX_FEDERATION_PULL_LIMIT`.
#[must_use]
pub(crate) fn clamp_pull_limit(requested: Option<usize>) -> usize {
    requested
        .unwrap_or(DEFAULT_FEDERATION_PULL_LIMIT)
        .clamp(1, MAX_FEDERATION_PULL_LIMIT)
}

impl BrokerService {
    /// Validates and ingests an authenticated inbound [`FederationEnvelope`].
    ///
    /// - Enforces peer origin authority and anti-spoofing guards before touching storage.
    /// - For envelopes targeting this node (`target_node == local_node`), evaluates destination
    ///   `policy.grants`, seeds dormant `wake_command` permanent identities on cold start,
    ///   inserts idempotently by `(origin_node, envelope_id)`, and fans out local wakeups via
    ///   `notify_local_arrival` (skipping wakeups on deduplicated replays).
    /// - For envelopes targeting a configured downstream peer in `federation.mode: relay`,
    ///   durably enqueues into `federation_outbox` without touching local `messages` and wakes
    ///   any listening relay outbox forwarder.
    ///
    /// # Errors
    ///
    /// Returns a [`FederationIngestError`] mapped directly to HTTP status codes by
    /// `/federation/ingest`.
    pub async fn ingest_federation_envelope(
        &self,
        authenticated_peer_node: &NodeId,
        envelope: FederationEnvelope,
    ) -> Result<FederationIngestOutcome, FederationIngestError> {
        let Some(federation) = self.federation() else {
            return Err(FederationIngestError::FederationDisabled);
        };
        validate_origin_authority(federation, authenticated_peer_node, &envelope.origin_node)?;
        let route =
            validate_routing_target(federation, authenticated_peer_node, &envelope.target_node)?;

        match route {
            IngestRoute::LocalDestination => {
                self.ingest_local_envelope(authenticated_peer_node, federation, envelope)
                    .await
            }
            IngestRoute::RelayCustody => self.ingest_relay_envelope(envelope).await,
        }
    }

    async fn ingest_local_envelope(
        &self,
        authenticated_peer_node: &NodeId,
        federation: &ResolvedFederationConfig,
        envelope: FederationEnvelope,
    ) -> Result<FederationIngestOutcome, FederationIngestError> {
        let decoded =
            envelope
                .decode_payload()
                .map_err(|err| FederationIngestError::InvalidPayload {
                    reason: format!("invalid {} payload: {err}", envelope.kind),
                })?;

        match decoded {
            FederationEnvelopePayload::Message(message_payload) => {
                self.ingest_local_message_envelope(envelope, message_payload)
                    .await
            }
            FederationEnvelopePayload::DeliveryReceipt(payload) => {
                let now = self.clock.now_ms().map_err(FederationIngestError::Clock)?;
                let status = {
                    let mut store = self.store.lock().await;
                    store.apply_federated_delivery_receipt(ApplyDeliveryReceiptInput {
                        local_node: federation.local_node.clone(),
                        reporting_node: envelope.origin_node.clone(),
                        original_envelope_id: payload.original_envelope_id,
                        revoke_outbox_id: None,
                        delivered_at: payload.delivered_at,
                        now,
                    })
                }
                .map_err(|err| map_origin_sync_storage_err(authenticated_peer_node, err))?;

                let response = match status {
                    ApplyDeliveryReceiptStatus::Applied(msg) => {
                        IngestResponse::accepted_control(Some(msg.id), false)
                    }
                    ApplyDeliveryReceiptStatus::AlreadyApplied(msg) => {
                        IngestResponse::accepted_control(Some(msg.id), true)
                    }
                    ApplyDeliveryReceiptStatus::NotFound => {
                        IngestResponse::accepted_control(None, true)
                    }
                };
                Ok(FederationIngestOutcome::Local(response))
            }
            FederationEnvelopePayload::Ack(payload) => {
                let _ = validate_ack_note(payload.ack_note.as_deref()).map_err(|err| {
                    FederationIngestError::InvalidPayload {
                        reason: err.to_string(),
                    }
                })?;
                let now = self.clock.now_ms().map_err(FederationIngestError::Clock)?;
                let status = {
                    let mut store = self.store.lock().await;
                    store.apply_federated_ack(ApplyFederatedAckInput {
                        local_node: federation.local_node.clone(),
                        reporting_node: envelope.origin_node.clone(),
                        original_envelope_id: payload.original_envelope_id,
                        ack_status: payload.ack_status,
                        ack_note: payload.ack_note,
                        updated_at: payload.updated_at,
                        delivered_at: payload.delivered_at,
                        now,
                    })
                }
                .map_err(|err| map_origin_sync_storage_err(authenticated_peer_node, err))?;

                let response = match status {
                    ApplyFederatedAckStatus::Applied(msg) => {
                        IngestResponse::accepted_control(Some(msg.id), false)
                    }
                    ApplyFederatedAckStatus::Deduplicated(msg) => {
                        IngestResponse::accepted_control(Some(msg.id), true)
                    }
                    ApplyFederatedAckStatus::NotFound => {
                        IngestResponse::accepted_control(None, true)
                    }
                };
                Ok(FederationIngestOutcome::Local(response))
            }
            FederationEnvelopePayload::Revoke(payload) => match payload.action {
                FederationRevokeAction::Request => {
                    let now = self.clock.now_ms().map_err(FederationIngestError::Clock)?;
                    let reverse_envelope_id =
                        EnvelopeId::generate_at(now).map_err(FederationIngestError::Clock)?;
                    let next_hop_node = resolve_reverse_next_hop(
                        federation,
                        &envelope.origin_node,
                        authenticated_peer_node,
                    );
                    let enqueue_reverse_confirm = authenticated_peer_node != &envelope.origin_node;

                    let status = {
                        let mut store = self.store.lock().await;
                        store.apply_remote_revoke_request(ApplyRemoteRevokeRequestInput {
                            origin_node: envelope.origin_node,
                            original_envelope_id: payload.original_envelope_id,
                            now,
                            reverse_reply: Some(ReverseRevokeReplyConfig {
                                local_node: federation.local_node.clone(),
                                next_hop_node,
                                reverse_envelope_id,
                                enqueue_reverse_confirm,
                            }),
                        })?
                    };

                    let (response, enqueued_reverse) = match status {
                        ApplyRemoteRevokeStatus::Revoked {
                            message,
                            reverse_outbox,
                        } => (
                            IngestResponse::revoked_confirmed(Some(message.id), false),
                            reverse_outbox.is_some(),
                        ),
                        ApplyRemoteRevokeStatus::AlreadyRevoked {
                            message,
                            reverse_outbox,
                        } => (
                            IngestResponse::revoked_confirmed(Some(message.id), true),
                            reverse_outbox.is_some(),
                        ),
                        ApplyRemoteRevokeStatus::AlreadyDelivered {
                            message,
                            delivered_at,
                            reverse_outbox,
                        } => (
                            IngestResponse::revoke_raced_delivered(Some(message.id), delivered_at),
                            reverse_outbox.is_some(),
                        ),
                        ApplyRemoteRevokeStatus::NotFound => {
                            (IngestResponse::accepted_control(None, true), false)
                        }
                    };
                    if enqueued_reverse {
                        self.notify_federation_outbox();
                    }
                    Ok(FederationIngestOutcome::Local(response))
                }
                FederationRevokeAction::Confirm => {
                    let now = self.clock.now_ms().map_err(FederationIngestError::Clock)?;
                    let status = {
                        let mut store = self.store.lock().await;
                        store.reconcile_origin_revoke(ReconcileOriginRevokeInput {
                            local_node: federation.local_node.clone(),
                            reporting_node: Some(envelope.origin_node),
                            original_envelope_id: payload.original_envelope_id,
                            revoke_outbox_id: None,
                            revoked_at: payload.revoked_at,
                            now,
                        })
                    }
                    .map_err(|err| map_origin_sync_storage_err(authenticated_peer_node, err))?;

                    let response = match status {
                        ReconcileOriginRevokeStatus::Revoked(msg) => {
                            IngestResponse::revoked_confirmed(Some(msg.id), false)
                        }
                        ReconcileOriginRevokeStatus::AlreadyRevoked(msg) => {
                            IngestResponse::revoked_confirmed(Some(msg.id), true)
                        }
                        ReconcileOriginRevokeStatus::AlreadyDelivered {
                            message,
                            delivered_at,
                        } => IngestResponse::revoke_raced_delivered(Some(message.id), delivered_at),
                        ReconcileOriginRevokeStatus::NotFound => {
                            IngestResponse::accepted_control(None, true)
                        }
                    };
                    Ok(FederationIngestOutcome::Local(response))
                }
            },
        }
    }

    async fn ingest_local_message_envelope(
        &self,
        envelope: FederationEnvelope,
        message_payload: FederationMessagePayload,
    ) -> Result<FederationIngestOutcome, FederationIngestError> {
        let validated = validate_message_payload(
            &envelope.origin_node,
            &message_payload,
            Some(self.messages_config.default_ack_timeout_seconds),
        )?;

        // Enforce destination-side `policy.grants` authoritatively BEFORE touching storage or
        // seeding dormant identities so unauthorized senders never probe local session IDs.
        evaluate_direct_send(
            &self.policy,
            &self.identity_roles,
            &validated.qualified_from,
            &validated.to_session,
        )
        .map_err(|err| {
            if let DomainError::PolicyDenied {
                from_session,
                reason,
            } = err
            {
                FederationIngestError::PolicyDenied {
                    from_session,
                    reason,
                }
            } else {
                FederationIngestError::InvalidPayload {
                    reason: err.to_string(),
                }
            }
        })?;

        let now = self.clock.now_ms().map_err(FederationIngestError::Clock)?;
        let (stored, recipient_last_seen_at, recipient_exited, had_matching_waiter) = {
            let mut store = self.store.lock().await;
            self.seed_dormant_identity_if_needed(&mut **store, &validated.to_session, now)?;

            let stored = store
                .ingest_federated_message(IngestFederatedMessageInput {
                    origin_node: envelope.origin_node,
                    origin_message_id: envelope.origin_message_id,
                    envelope_id: envelope.envelope_id,
                    from_session: validated.qualified_from.clone(),
                    to_session: validated.to_session.clone(),
                    thread_id: validated.thread_id,
                    body: validated.body,
                    metadata: validated.metadata,
                    require_ack: validated.require_ack,
                    ack_timeout_seconds: validated.ack_timeout_seconds,
                    now,
                })
                .map_err(|err| {
                    if let StorageError::Domain(DomainError::UnknownTargetSession { target }) = err
                    {
                        FederationIngestError::UnknownTargetSession { target }
                    } else {
                        FederationIngestError::Storage(err)
                    }
                })?;

            let (recipient_last_seen_at, recipient_exited) = store
                .get_session(&validated.to_session)?
                .map_or((now, false), |record| {
                    (record.last_seen_at, record.exited_at.is_some())
                });
            let had_matching_waiter = !stored.deduplicated
                && self.hub.has_matching_waiter(
                    &validated.to_session,
                    &validated.qualified_from,
                    stored.message.thread_id.as_deref(),
                );
            (
                stored,
                recipient_last_seen_at,
                recipient_exited,
                had_matching_waiter,
            )
        };

        let _arrival = self
            .notify_local_arrival(
                &stored.message,
                LocalArrivalContext {
                    deduplicated: stored.deduplicated,
                    had_matching_waiter,
                    recipient_last_seen_at,
                    recipient_exited_or_stale: recipient_exited,
                    effective_ttl_seconds: self.sessions_config.ttl_seconds,
                    now,
                },
            )
            .await;

        Ok(FederationIngestOutcome::Local(
            IngestResponse::accepted_local(stored.message.id, stored.deduplicated),
        ))
    }

    async fn ingest_relay_envelope(
        &self,
        envelope: FederationEnvelope,
    ) -> Result<FederationIngestOutcome, FederationIngestError> {
        let decoded =
            envelope
                .decode_payload()
                .map_err(|err| FederationIngestError::InvalidPayload {
                    reason: format!("invalid {} payload: {err}", envelope.kind),
                })?;

        let now = self.clock.now_ms().map_err(FederationIngestError::Clock)?;
        let payload_json = match decoded {
            FederationEnvelopePayload::Message(payload) => {
                let validated = validate_message_payload(&envelope.origin_node, &payload, None)?;
                let canonical = validated.into_canonical_wire_payload();
                serialize_validated_control_payload(&canonical, FederationEnvelopeKind::Message)?
            }
            FederationEnvelopePayload::DeliveryReceipt(ref payload) => {
                serialize_validated_control_payload(
                    payload,
                    FederationEnvelopeKind::DeliveryReceipt,
                )?
            }
            FederationEnvelopePayload::Ack(ref payload) => {
                let _ = validate_ack_note(payload.ack_note.as_deref()).map_err(|err| {
                    FederationIngestError::InvalidPayload {
                        reason: err.to_string(),
                    }
                })?;
                serialize_validated_control_payload(payload, FederationEnvelopeKind::Ack)?
            }
            FederationEnvelopePayload::Revoke(payload) => {
                let json =
                    serialize_validated_control_payload(&payload, FederationEnvelopeKind::Revoke)?;
                if payload.action == FederationRevokeAction::Request {
                    let status = {
                        let mut store = self.store.lock().await;
                        let live_buffered_id = self
                            .snapshot_relay_live_outbox_ids()
                            .into_iter()
                            .find(|outbox_id| {
                                store
                                    .get_outbox_entry(*outbox_id)
                                    .ok()
                                    .flatten()
                                    .is_some_and(|entry| {
                                        entry.origin_node == envelope.origin_node
                                            && entry.envelope_id == payload.original_envelope_id
                                            && entry.envelope_kind
                                                == FederationEnvelopeKind::Message
                                            && entry.target_node == envelope.target_node
                                            && entry.state.is_pending()
                                    })
                            });
                        let status =
                            store.cancel_relay_message_or_enqueue_revoke(RelayRevokeInput {
                                origin_node: envelope.origin_node,
                                target_node: envelope.target_node,
                                original_envelope_id: payload.original_envelope_id,
                                revoke_envelope_id: envelope.envelope_id,
                                origin_message_id: envelope.origin_message_id,
                                payload_json: json,
                                buffered_message_in_flight_or_pulled: live_buffered_id.is_some(),
                                now,
                            })?;
                        if let Some(cancelled_id) = live_buffered_id {
                            self.clear_relay_pulled_id(cancelled_id);
                        }
                        status
                    };
                    return match status {
                        RelayRevokeStatus::CancelledBuffered { deduplicated, .. } => {
                            Ok(FederationIngestOutcome::Local(
                                IngestResponse::revoked_confirmed(None, deduplicated),
                            ))
                        }
                        RelayRevokeStatus::EnqueuedForward { deduplicated, .. } => {
                            if !deduplicated {
                                self.notify_federation_outbox();
                            }
                            Ok(FederationIngestOutcome::Relayed(IngestResponse::relayed(
                                deduplicated,
                            )))
                        }
                    };
                }
                json
            }
        };

        let stored = {
            let mut store = self.store.lock().await;
            store.enqueue_relay_envelope(EnqueueRelayEnvelopeInput {
                envelope_kind: envelope.kind,
                target_node: envelope.target_node.clone(),
                next_hop_node: envelope.target_node,
                origin_node: envelope.origin_node,
                origin_message_id: envelope.origin_message_id,
                envelope_id: envelope.envelope_id,
                payload_json,
                now,
            })?
        };

        if !stored.deduplicated {
            self.notify_federation_outbox();
        }

        Ok(FederationIngestOutcome::Relayed(IngestResponse::relayed(
            stored.deduplicated,
        )))
    }

    fn seed_dormant_identity_if_needed(
        &self,
        store: &mut dyn BrokerStore,
        to_session: &SessionId,
        now: crate::core::TimestampMs,
    ) -> Result<(), FederationIngestError> {
        if store.get_session(to_session)?.is_none()
            && let Some(identity) = self.static_identities.get(to_session)
            && let Some(ref wake_cfg) = identity.wake
        {
            let dormant_workspace = wake_cfg
                .working_dir
                .as_deref()
                .map(|path| path.display().to_string())
                .filter(|ws| !ws.trim().is_empty() && !ws.starts_with("/nix/store"))
                .unwrap_or_else(|| "/".to_owned());
            let vendor = ClientVendor::parse("static").map_err(StorageError::Domain)?;
            store.register(RegisterInput {
                session_id: to_session.clone(),
                vendor,
                workspace: dormant_workspace,
                description: identity.description.clone(),
                conversation_id: None,
                metadata: BTreeMap::new(),
                supports_claude_channel: false,
                mode: RegisterMode::OnDemand,
                caller_already_bound: false,
                provided_secret: Some(identity.secret.clone()),
                generated_secret: identity.secret.clone(),
                has_active_listener: false,
                session_ttl_seconds: self.sessions_config.ttl_seconds,
                static_identity: Some(identity.dormant_seed_policy()),
                now,
            })?;
            store.mark_session_exited(to_session, now)?;
        }
        Ok(())
    }

    /// Non-destructively drains up to a bounded batch of queued relay envelopes addressed strictly
    /// to `authenticated_peer_node`, optionally acknowledging previously pulled `ack_outbox_ids`
    /// first.
    ///
    /// # Errors
    ///
    /// Returns [`FederationIngestError::FederationDisabled`] when federation is off,
    /// [`FederationIngestError::RelayModeRequired`] when `federation.mode != relay`, or
    /// [`FederationIngestError::UnknownPeerNode`] if `authenticated_peer_node` is unconfigured.
    pub async fn pull_relay_envelopes(
        &self,
        authenticated_peer_node: &NodeId,
        request: PullRequest,
    ) -> Result<PullResponse, FederationIngestError> {
        let Some(federation) = self.federation() else {
            return Err(FederationIngestError::FederationDisabled);
        };
        if !federation.is_relay() {
            return Err(FederationIngestError::RelayModeRequired);
        }
        if federation.peer(authenticated_peer_node).is_none() {
            return Err(FederationIngestError::UnknownPeerNode);
        }

        let effective_limit = clamp_pull_limit(request.limit);
        let now = self.clock.now_ms().map_err(FederationIngestError::Clock)?;
        let (acked_count, entries, has_more) = {
            let mut store = self.store.lock().await;
            let acked_count = if request.ack_outbox_ids.is_empty() {
                0
            } else {
                let ack_ids = request.ack_outbox_ids;
                let count = store.ack_relay_envelopes(AckRelayEnvelopesInput {
                    target_node: authenticated_peer_node.clone(),
                    outbox_ids: ack_ids.clone(),
                    now,
                })?;
                self.clear_relay_pulled(authenticated_peer_node, &ack_ids);
                count
            };
            let mut entries = store.pull_relay_envelopes(&PullRelayEnvelopesInput {
                target_node: authenticated_peer_node.clone(),
                after_id: request.after_id,
                limit: effective_limit.saturating_add(1),
            })?;
            let has_more = entries.len() > effective_limit;
            entries.truncate(effective_limit);
            self.record_relay_pulled(
                authenticated_peer_node,
                entries.iter().map(|entry| entry.id),
            );
            (acked_count, entries, has_more)
        };

        let envelopes = entries
            .iter()
            .map(|entry| {
                let envelope =
                    FederationEnvelope::from_outbox_entry(entry).map_err(StorageError::from)?;
                Ok(PulledEnvelope {
                    outbox_id: entry.id,
                    envelope,
                })
            })
            .collect::<Result<Vec<_>, FederationIngestError>>()?;

        Ok(PullResponse {
            envelopes,
            has_more,
            acked_count,
        })
    }

    /// Explicitly acknowledges previously pulled relay envelopes strictly scoped to
    /// `authenticated_peer_node`, marking them delivered so they are not redelivered.
    ///
    /// # Errors
    ///
    /// Returns [`FederationIngestError::FederationDisabled`] when federation is off,
    /// [`FederationIngestError::RelayModeRequired`] when `federation.mode != relay`, or
    /// [`FederationIngestError::UnknownPeerNode`] if `authenticated_peer_node` is unconfigured.
    pub async fn ack_relay_envelopes(
        &self,
        authenticated_peer_node: &NodeId,
        request: PullAckRequest,
    ) -> Result<PullAckResponse, FederationIngestError> {
        let Some(federation) = self.federation() else {
            return Err(FederationIngestError::FederationDisabled);
        };
        if !federation.is_relay() {
            return Err(FederationIngestError::RelayModeRequired);
        }
        if federation.peer(authenticated_peer_node).is_none() {
            return Err(FederationIngestError::UnknownPeerNode);
        }

        let now = self.clock.now_ms().map_err(FederationIngestError::Clock)?;
        let acked_count = {
            let mut store = self.store.lock().await;
            let outbox_ids = request.outbox_ids;
            let count = store.ack_relay_envelopes(AckRelayEnvelopesInput {
                target_node: authenticated_peer_node.clone(),
                outbox_ids: outbox_ids.clone(),
                now,
            })?;
            self.clear_relay_pulled(authenticated_peer_node, &outbox_ids);
            count
        };
        Ok(PullAckResponse { acked_count })
    }

    /// Lists up to `limit` persisted `federation_outbox` entries (optionally filtered by `state`)
    /// ordered deterministically by `id ASC`.
    pub async fn list_federation_outbox_entries(
        &self,
        state: Option<FederationOutboxState>,
        limit: usize,
    ) -> Result<Vec<FederationOutboxEntry>, BrokerError> {
        let store = self.store.lock().await;
        Ok(store.list_outbox_entries(state, limit)?)
    }
}

fn map_origin_sync_storage_err(
    authenticated_peer_node: &NodeId,
    err: StorageError,
) -> FederationIngestError {
    match err {
        StorageError::Domain(DomainError::SpoofedFederationOrigin { reporting_node, .. }) => {
            FederationIngestError::SpoofedOriginNode {
                authenticated_peer: authenticated_peer_node.clone(),
                origin_node: reporting_node,
            }
        }
        other @ (StorageError::Domain(_)
        | StorageError::Sqlite(_)
        | StorageError::Serialization(_)
        | StorageError::Io { .. }
        | StorageError::SchemaVersionTooNew { .. }
        | StorageError::Unsupported(_)) => FederationIngestError::Storage(other),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::collections::BTreeSet;

    use url::Url;

    use crate::broker::ResolvedFederationPeer;
    use crate::config::FederationMode;
    use crate::core::{ALERT_KIND_UNREAD_TIMEOUT, ALERT_META_KIND_KEY, SessionSecret};

    use super::*;

    fn node(raw: &str) -> NodeId {
        NodeId::parse(raw).unwrap()
    }

    fn peer(
        id: &str,
        secret: &str,
        trusted_relay: bool,
        relay_for: &[&str],
    ) -> ResolvedFederationPeer {
        ResolvedFederationPeer {
            node_id: node(id),
            url: Url::parse("http://127.0.0.1:7337").unwrap(),
            secret: SessionSecret::parse(secret).unwrap(),
            secret_env: None,
            via: None,
            trusted_relay,
            relay_for_nodes: relay_for.iter().map(|n| node(n)).collect::<BTreeSet<_>>(),
        }
    }

    fn resolved_config(
        local: &str,
        mode: FederationMode,
        peers: Vec<ResolvedFederationPeer>,
    ) -> ResolvedFederationConfig {
        ResolvedFederationConfig {
            local_node: node(local),
            mode,
            peers: peers
                .into_iter()
                .map(|p| (p.node_id.clone(), p))
                .collect::<BTreeMap<_, _>>(),
            default_relay: None,
            max_concurrent_peers: 4,
            request_timeout_ms: 10_000,
            initial_backoff_ms: 500,
            max_backoff_ms: 30_000,
            relay_pull_interval_seconds: 30,
        }
    }

    fn valid_payload() -> FederationMessagePayload {
        FederationMessagePayload {
            from_session: "hank".to_owned(),
            to_session: "agnes".to_owned(),
            thread_id: Some("  deploy  ".to_owned()),
            body: "Ship it".to_owned(),
            metadata: BTreeMap::from([("repo".to_owned(), "agentelegraph".to_owned())]),
            require_ack: false,
            ack_timeout_seconds: None,
        }
    }

    #[test]
    fn validate_origin_authority_enforces_direct_and_trusted_relay_allow_list() {
        let cfg = resolved_config(
            "laptop-2",
            FederationMode::Peer,
            vec![
                peer("laptop-1", "sec-1", false, &[]),
                peer("relay", "sec-relay", true, &["laptop-1"]),
            ],
        );

        // Direct peer matches itself only.
        assert!(validate_origin_authority(&cfg, &node("laptop-1"), &node("laptop-1")).is_ok());
        assert!(matches!(
            validate_origin_authority(&cfg, &node("laptop-1"), &node("laptop-3")),
            Err(FederationIngestError::SpoofedOriginNode { .. })
        ));
        assert!(matches!(
            validate_origin_authority(&cfg, &node("laptop-1"), &node("laptop-2")),
            Err(FederationIngestError::SpoofedOriginNode { .. })
        ));

        // Trusted relay may assert itself or allow-listed origin, never unlisted or local node.
        assert!(validate_origin_authority(&cfg, &node("relay"), &node("relay")).is_ok());
        assert!(validate_origin_authority(&cfg, &node("relay"), &node("laptop-1")).is_ok());
        assert!(matches!(
            validate_origin_authority(&cfg, &node("relay"), &node("laptop-3")),
            Err(FederationIngestError::SpoofedOriginNode { .. })
        ));
        assert!(matches!(
            validate_origin_authority(&cfg, &node("relay"), &node("laptop-2")),
            Err(FederationIngestError::SpoofedOriginNode { .. })
        ));

        // Unknown peer fails closed.
        assert!(matches!(
            validate_origin_authority(&cfg, &node("rogue"), &node("rogue")),
            Err(FederationIngestError::UnknownPeerNode)
        ));
    }

    #[test]
    fn validate_routing_target_enforces_peer_vs_relay_mode_and_loop_prevention() {
        let peer_cfg = resolved_config(
            "laptop-2",
            FederationMode::Peer,
            vec![peer("laptop-1", "sec-1", false, &[])],
        );
        assert_eq!(
            validate_routing_target(&peer_cfg, &node("laptop-1"), &node("laptop-2")).unwrap(),
            IngestRoute::LocalDestination
        );
        assert!(matches!(
            validate_routing_target(&peer_cfg, &node("laptop-1"), &node("laptop-3")),
            Err(FederationIngestError::UnroutableTargetNode { .. })
        ));

        let relay_cfg = resolved_config(
            "relay",
            FederationMode::Relay,
            vec![
                peer("laptop-1", "sec-1", false, &[]),
                peer("laptop-2", "sec-2", false, &[]),
            ],
        );
        assert_eq!(
            validate_routing_target(&relay_cfg, &node("laptop-1"), &node("relay")).unwrap(),
            IngestRoute::LocalDestination
        );
        assert_eq!(
            validate_routing_target(&relay_cfg, &node("laptop-1"), &node("laptop-2")).unwrap(),
            IngestRoute::RelayCustody
        );
        assert!(matches!(
            validate_routing_target(&relay_cfg, &node("laptop-1"), &node("laptop-1")),
            Err(FederationIngestError::RelaySelfLoop { .. })
        ));
        assert!(matches!(
            validate_routing_target(&relay_cfg, &node("laptop-1"), &node("unknown-node")),
            Err(FederationIngestError::UnroutableTargetNode { .. })
        ));
    }

    #[test]
    fn validate_message_payload_blocks_spoofing_and_resolves_ack_lease() {
        let origin = node("laptop-1");
        let validated = validate_message_payload(&origin, &valid_payload(), Some(300)).unwrap();
        assert_eq!(validated.bare_from.as_str(), "hank");
        assert_eq!(validated.qualified_from.as_str(), "hank@laptop-1");
        assert_eq!(validated.to_session.as_str(), "agnes");
        assert_eq!(validated.thread_id.as_deref(), Some("deploy"));

        // Forged _broker sender.
        let mut broker_sender = valid_payload();
        broker_sender.from_session = BROKER_SYSTEM_SESSION_ID.to_owned();
        assert!(matches!(
            validate_message_payload(&origin, &broker_sender, Some(300)),
            Err(FederationIngestError::ForbiddenSenderSession { .. })
        ));

        // `@` inside from_session.
        let mut at_sender = valid_payload();
        at_sender.from_session = "hank@evil".to_owned();
        assert!(matches!(
            validate_message_payload(&origin, &at_sender, Some(300)),
            Err(FederationIngestError::ForbiddenSenderSession { .. })
        ));

        // `@` inside to_session.
        let mut at_target = valid_payload();
        at_target.to_session = "agnes@laptop-2".to_owned();
        assert!(matches!(
            validate_message_payload(&origin, &at_target, Some(300)),
            Err(FederationIngestError::InvalidPayload { .. })
        ));

        // Forged reserved target `_broker`.
        let mut broker_target = valid_payload();
        broker_target.to_session = BROKER_SYSTEM_SESSION_ID.to_owned();
        assert!(matches!(
            validate_message_payload(&origin, &broker_target, Some(300)),
            Err(FederationIngestError::ForbiddenTargetSession { .. })
        ));

        // Forged agentelegraph.* metadata and reserved envelope metadata.
        let mut forged_alert_meta = valid_payload();
        forged_alert_meta.metadata.insert(
            ALERT_META_KIND_KEY.to_owned(),
            ALERT_KIND_UNREAD_TIMEOUT.to_owned(),
        );
        assert!(matches!(
            validate_message_payload(&origin, &forged_alert_meta, Some(300)),
            Err(FederationIngestError::ForbiddenMetadata { .. })
        ));

        let mut forged_env_meta = valid_payload();
        forged_env_meta
            .metadata
            .insert("from_session".to_owned(), "admin".to_owned());
        assert!(matches!(
            validate_message_payload(&origin, &forged_env_meta, Some(300)),
            Err(FederationIngestError::ForbiddenMetadata { .. })
        ));

        // Empty body rejected as InvalidPayload.
        let mut empty_body = valid_payload();
        empty_body.body = "   ".to_owned();
        assert!(matches!(
            validate_message_payload(&origin, &empty_body, Some(300)),
            Err(FederationIngestError::InvalidPayload { .. })
        ));

        // require_ack: true resolves default timeout on local ingest and preserves None on relay.
        let mut default_ack = valid_payload();
        default_ack.require_ack = true;
        default_ack.ack_timeout_seconds = None;
        let local_ack = validate_message_payload(&origin, &default_ack, Some(300)).unwrap();
        assert_eq!(local_ack.ack_timeout_seconds, Some(300));
        let relay_ack = validate_message_payload(&origin, &default_ack, None).unwrap();
        assert_eq!(relay_ack.ack_timeout_seconds, None);

        // ack_timeout_seconds without require_ack rejected on both local and relay.
        let mut stray_timeout = valid_payload();
        stray_timeout.require_ack = false;
        stray_timeout.ack_timeout_seconds = Some(60);
        assert!(matches!(
            validate_message_payload(&origin, &stray_timeout, Some(300)),
            Err(FederationIngestError::InvalidPayload { .. })
        ));
        assert!(matches!(
            validate_message_payload(&origin, &stray_timeout, None),
            Err(FederationIngestError::InvalidPayload { .. })
        ));
    }

    #[test]
    fn clamp_pull_limit_bounds_zero_default_and_oversized_requests() {
        assert_eq!(clamp_pull_limit(None), DEFAULT_FEDERATION_PULL_LIMIT);
        assert_eq!(clamp_pull_limit(Some(0)), 1);
        assert_eq!(clamp_pull_limit(Some(10)), 10);
        assert_eq!(clamp_pull_limit(Some(10_000)), MAX_FEDERATION_PULL_LIMIT);
    }
}
