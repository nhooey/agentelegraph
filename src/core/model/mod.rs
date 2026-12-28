//! Core domain types, validated newtypes, and message/session models.
//!
//! # Library boundary
//!
//! Constant-time secret comparison (`SessionSecret::constant_time_eq`) is intentionally kept as a
//! tiny `std`-only helper rather than adding a cryptography utility crate.

mod activity;
mod delivery;
mod federation;
mod ids;
mod message;
mod session;
#[cfg(test)]
mod tests;

use std::fmt;

pub use activity::{
    ActivityQuery, ActivitySnapshot, ConversationActivityRow, DEFAULT_ACTIVITY_LIMIT,
    DEFAULT_ACTIVITY_WINDOW_SECONDS, MAX_ACTIVITY_LIMIT, WaitingRequestRow,
    classify_stored_recipient_status, elapsed_ms_since, message_activity_at,
};
pub use delivery::{
    ALERT_KIND_ACK_TIMEOUT, ALERT_KIND_UNREAD_TIMEOUT, ALERT_META_ACK_STATE_KEY,
    ALERT_META_DELIVERY_STATE_KEY, ALERT_META_KIND_KEY, ALERT_META_ORIGINAL_MESSAGE_ID_KEY,
    ALERT_META_ORIGINAL_TO_SESSION_KEY, ALERT_META_RECIPIENT_STATUS_KEY,
    ALERT_META_WAITED_SECONDS_KEY, AckState, AckStatus, AckTimeoutAlertMeta,
    BROKER_SYSTEM_SESSION_ID, DeliveryState, DeliveryStatus, MAX_ACK_NOTE_BYTES,
    MAX_ACK_TIMEOUT_SECONDS, RedeliveryPolicy, UnreadTimeoutAlertMeta, compute_ack_deadline,
    compute_unread_alert_in_seconds, is_ack_lease_expired, is_ack_timeout_alert,
    is_ack_timeout_alert_metadata, is_broker_alert, is_broker_alert_metadata,
    is_unread_timeout_alert, is_unread_timeout_alert_metadata, next_ack_deadline_on_ack,
    resolve_ack_lease, resolve_unread_alert_deadline, validate_ack_note, validate_ack_parts,
    validate_ack_timeout_seconds, validate_ack_transition, validate_delivery_ack_invariants,
    validate_send_ack_lease,
};
pub use federation::{
    AckRelayEnvelopesInput, ApplyDeliveryReceiptInput, ApplyFederatedAckInput,
    ApplyRemoteRevokeRequestInput, ClaimOutboxEntriesInput, EnqueueFederatedSendInput,
    EnqueueRelayEnvelopeInput, FederationAckPayload, FederationDeliveryReceiptPayload,
    FederationEnvelopeKind, FederationOutboxEntry, FederationOutboxState, FederationRevokeAction,
    FederationRevokePayload, IngestFederatedMessageInput, MAX_OUTBOX_PAYLOAD_BYTES,
    MarkOutboxDeliveredInput, MarkOutboxFailedInput, MarkOutboxRetryInput, OutboxId,
    PullRelayEnvelopesInput, ReconcileOriginRevokeInput, RelayRevokeInput,
    ReverseRevokeReplyConfig, ReverseSyncContext, RevokeMessageInput, validate_outbox_payload_json,
};
pub use ids::{
    EnvelopeId, IdempotencyKey, MAX_MESSAGE_METADATA_ENTRIES, MAX_MESSAGE_METADATA_KEY_BYTES,
    MAX_MESSAGE_METADATA_TOTAL_BYTES, MAX_MESSAGE_METADATA_VALUE_BYTES, MessageBody, MessageId,
    NodeId, PeerAddress, RESERVED_MESSAGE_METADATA_KEYS, RESERVED_MESSAGE_METADATA_PREFIX,
    SessionId, SessionSecret, TimestampMs, Workspace, validate_message_metadata,
    validate_user_message_metadata,
};
pub use message::{
    AckMessageInput, DEFAULT_HISTORY_LIMIT, MAX_HISTORY_LIMIT, MAX_REGISTER_RECENT_MESSAGES,
    MessageHistoryQuery, MessageRecord, SendMessageInput,
};
pub use session::{
    ClientVendor, DEFAULT_SESSION_EPOCH, ExistingSession, MAX_CONVERSATION_ID_BYTES,
    MAX_SESSION_METADATA_ENTRIES, MAX_SESSION_METADATA_KEY_BYTES, MAX_SESSION_METADATA_VALUE_BYTES,
    PeerSummary, RecipientStatus, RegisterInput, RegisterMode, RegistrationDecision,
    RegistrationResolution, SessionRecord, StaticIdentityPolicy, authorize_registration,
    decide_registration, is_session_reclaimable, normalize_safe_metadata_value,
    resolve_registration, resolve_session_attributes, validate_conversation_id,
    validate_local_session_id, validate_session_metadata,
};

/// Trims an optional text field, collapsing blank strings to `None`.
pub fn normalize_optional_text(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|text| !text.is_empty())
        .map(ToOwned::to_owned)
}

/// Typed domain errors returned as values by pure core functions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomainError {
    InvalidSessionId {
        reason: String,
    },
    InvalidNodeId {
        reason: String,
    },
    InvalidPeerAddress {
        reason: String,
    },
    InvalidEnvelopeId {
        reason: String,
    },
    InvalidSessionSecret {
        reason: String,
    },
    InvalidIdempotencyKey {
        reason: String,
    },
    IdempotencyKeyUnsupported {
        reason: &'static str,
    },
    IdempotencyConflict {
        idempotency_key: IdempotencyKey,
        existing_message_id: MessageId,
    },
    InvalidMessageId {
        value: i64,
    },
    InvalidOutboxId {
        value: i64,
    },
    InvalidFederationEnvelopeKind {
        value: String,
    },
    InvalidFederationOutboxState {
        value: String,
    },
    InvalidOutboxPayload {
        reason: String,
    },
    UnknownOutboxEntry {
        outbox_id: OutboxId,
    },
    InvalidOutboxTransition {
        outbox_id: OutboxId,
        current: FederationOutboxState,
        target: FederationOutboxState,
    },
    DuplicateEnvelope {
        origin_node: NodeId,
        envelope_id: EnvelopeId,
    },
    SpoofedFederationOrigin {
        reporting_node: NodeId,
        expected_node: NodeId,
    },
    InvalidTimestamp {
        value: i64,
    },
    InvalidVendor {
        reason: String,
    },
    InvalidConversationId {
        reason: String,
    },
    InvalidSessionMetadata {
        reason: String,
    },
    InvalidDeliveryState {
        value: String,
    },
    InvalidAckState {
        value: String,
    },
    InvalidAckStatus {
        value: String,
    },
    InvalidAckNote {
        reason: String,
    },
    InvalidAckTimeout {
        reason: String,
    },
    InvalidAckTransition {
        message_id: MessageId,
        delivery_state: DeliveryState,
        current: AckState,
        requested: AckStatus,
    },
    UnauthorizedAck {
        message_id: MessageId,
        session_id: SessionId,
    },
    InvalidRegisterMode {
        value: String,
    },
    InvalidRecipientStatus {
        value: String,
    },
    EmptyWorkspace,
    NixStoreWorkspace {
        workspace: String,
    },
    EmptyMessageBody,
    MessageBodyTooLarge {
        bytes: usize,
        max_bytes: usize,
    },
    InvalidMessageMetadata {
        reason: String,
    },
    MissingRecipientTarget,
    AmbiguousRecipientTarget,
    MissingMaxRecipients,
    InvalidRecipientBounds {
        min_recipients: usize,
        max_recipients: usize,
    },
    RecipientCountGuardFailed {
        matched_count: usize,
        min_recipients: usize,
        max_recipients: usize,
        matched_sessions: Vec<String>,
    },
    UnknownTargetSession {
        target: SessionId,
    },
    UnknownRemoteNode {
        node: NodeId,
    },
    FederationDisabled {
        node: NodeId,
    },
    CrossNodeFilterUnsupported {
        pattern: String,
    },
    UnknownMessage {
        message_id: MessageId,
    },
    MessageNotRevocable {
        message_id: MessageId,
        state: DeliveryState,
    },
    UnauthorizedSession {
        session_id: SessionId,
    },
    SessionNotBound,
    WaitReplyUnsupported {
        reason: &'static str,
    },
    PolicyDenied {
        from_session: SessionId,
        reason: String,
    },
    ForbiddenMessageBodyScope {
        session_id: SessionId,
    },
    InvalidQueryTimeBounds {
        field: &'static str,
        after_ms: TimestampMs,
        before_ms: TimestampMs,
    },
    InvalidQueryAgeBounds {
        min_age_seconds: u64,
        max_age_seconds: u64,
    },
    InvalidQueryLimit {
        limit: usize,
        max_limit: usize,
    },
    InvalidQueryGroupBy {
        view: &'static str,
    },
    InvalidQuerySort {
        sort: &'static str,
        reason: &'static str,
    },
    InvalidQueryFilter {
        field: &'static str,
        reason: String,
    },
}

impl fmt::Display for DomainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSessionId { reason } => write!(f, "invalid session_id: {reason}"),
            Self::InvalidNodeId { reason } => write!(f, "invalid node_id: {reason}"),
            Self::InvalidPeerAddress { reason } => write!(f, "invalid peer address: {reason}"),
            Self::InvalidEnvelopeId { reason } => write!(f, "invalid envelope_id: {reason}"),
            Self::InvalidSessionSecret { reason } => write!(f, "invalid session_secret: {reason}"),
            Self::InvalidIdempotencyKey { reason } => {
                write!(f, "invalid idempotency_key: {reason}")
            }
            Self::IdempotencyKeyUnsupported { reason } => f.write_str(reason),
            Self::IdempotencyConflict {
                idempotency_key,
                existing_message_id,
            } => write!(
                f,
                "idempotency_key \"{idempotency_key}\" was already used for message {existing_message_id} with a different recipient, thread, or body"
            ),
            Self::InvalidMessageId { value } => write!(f, "invalid message_id: {value}"),
            Self::InvalidOutboxId { value } => write!(f, "invalid outbox_id: {value}"),
            Self::InvalidFederationEnvelopeKind { value } => {
                write!(f, "invalid federation envelope_kind: \"{value}\"")
            }
            Self::InvalidFederationOutboxState { value } => {
                write!(f, "invalid federation outbox state: \"{value}\"")
            }
            Self::InvalidOutboxPayload { reason } => {
                write!(f, "invalid federation outbox payload: {reason}")
            }
            Self::UnknownOutboxEntry { outbox_id } => {
                write!(f, "federation outbox entry {outbox_id} was not found")
            }
            Self::InvalidOutboxTransition {
                outbox_id,
                current,
                target,
            } => write!(
                f,
                "federation outbox entry {outbox_id} cannot transition from \"{current}\" to \"{target}\""
            ),
            Self::DuplicateEnvelope {
                origin_node,
                envelope_id,
            } => write!(
                f,
                "federation envelope ({origin_node}, {envelope_id}) already exists"
            ),
            Self::SpoofedFederationOrigin {
                reporting_node,
                expected_node,
            } => write!(
                f,
                "federation node \"{reporting_node}\" is not authorized to report delivery or ack state for target node \"{expected_node}\""
            ),
            Self::InvalidTimestamp { value } => write!(f, "invalid timestamp_ms: {value}"),
            Self::InvalidVendor { reason } => write!(f, "invalid vendor: {reason}"),
            Self::InvalidConversationId { reason } => {
                write!(f, "invalid conversation_id: {reason}")
            }
            Self::InvalidSessionMetadata { reason } => {
                write!(f, "invalid session metadata: {reason}")
            }
            Self::InvalidDeliveryState { value } => {
                write!(f, "invalid delivery state: \"{value}\"")
            }
            Self::InvalidAckState { value } => {
                write!(f, "invalid ack_state: \"{value}\"")
            }
            Self::InvalidAckStatus { value } => {
                write!(
                    f,
                    "invalid ack status: \"{value}\" (expected accepted, started, finished, or failed)"
                )
            }
            Self::InvalidAckNote { reason } => write!(f, "invalid ack_note: {reason}"),
            Self::InvalidAckTimeout { reason } => write!(f, "invalid ack_timeout_seconds: {reason}"),
            Self::InvalidAckTransition {
                message_id,
                delivery_state,
                current,
                requested,
            } => {
                if matches!(
                    delivery_state,
                    DeliveryState::QueuedForPeer | DeliveryState::Revoked
                ) {
                    write!(
                        f,
                        "message {message_id} cannot be acknowledged as \"{requested}\" because its delivery state is \"{}\"",
                        delivery_state.as_str()
                    )
                } else {
                    write!(
                        f,
                        "message {message_id} cannot transition ack_state from \"{current}\" to \"{requested}\""
                    )
                }
            }
            Self::UnauthorizedAck {
                message_id,
                session_id,
            } => write!(
                f,
                "session \"{session_id}\" is not the recipient of message {message_id} and cannot acknowledge it"
            ),
            Self::InvalidRegisterMode { value } => {
                write!(f, "invalid register mode: \"{value}\"")
            }
            Self::InvalidRecipientStatus { value } => {
                write!(
                    f,
                    "invalid recipient status: \"{value}\" (expected listening, idle, or stale)"
                )
            }
            Self::EmptyWorkspace => f.write_str("workspace must not be empty"),
            Self::NixStoreWorkspace { workspace } => write!(
                f,
                "workspace must be the repository checkout root directory, not a /nix/store path (got \"{workspace}\")"
            ),
            Self::EmptyMessageBody => f.write_str("message body must not be empty"),
            Self::MessageBodyTooLarge { bytes, max_bytes } => write!(
                f,
                "message body is {bytes} bytes, exceeding maximum of {max_bytes} bytes"
            ),
            Self::InvalidMessageMetadata { reason } => {
                write!(f, "invalid message metadata: {reason}")
            }
            Self::MissingRecipientTarget => {
                f.write_str("must supply either `to_session` or `to_filter`")
            }
            Self::AmbiguousRecipientTarget => {
                f.write_str("supply either `to_session` or `to_filter`, not both")
            }
            Self::MissingMaxRecipients => f.write_str(
                "`max_recipients` is required when using `to_filter` to prevent unbounded broadcasts",
            ),
            Self::InvalidRecipientBounds {
                min_recipients,
                max_recipients,
            } => write!(
                f,
                "invalid recipient bounds: `min_recipients` ({min_recipients}) exceeds `max_recipients` ({max_recipients})"
            ),
            Self::RecipientCountGuardFailed {
                matched_count,
                min_recipients,
                max_recipients,
                matched_sessions,
            } => {
                let sessions_list = if matched_sessions.is_empty() {
                    "none".to_owned()
                } else {
                    matched_sessions
                        .iter()
                        .map(|id| format!("\"{id}\""))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                if *matched_count > *max_recipients {
                    write!(
                        f,
                        "recipient count guard failed: matched {matched_count} sessions ({sessions_list}), which exceeds `max_recipients` ({max_recipients}); zero messages enqueued — tighten `to_filter` or raise `max_recipients`"
                    )
                } else {
                    write!(
                        f,
                        "recipient count guard failed: matched {matched_count} sessions ({sessions_list}), which is below `min_recipients` ({min_recipients}); zero messages enqueued — adjust `to_filter` or lower `min_recipients`"
                    )
                }
            }
            Self::UnknownTargetSession { target } => {
                write!(
                    f,
                    "target session \"{target}\" is not registered; call `list_sessions` to see active peers"
                )
            }
            Self::UnknownRemoteNode { node } => {
                write!(
                    f,
                    "remote node \"{node}\" is not configured in `federation.peers` and no fallback relay route is available"
                )
            }
            Self::FederationDisabled { node } => {
                write!(
                    f,
                    "cannot send to remote node \"{node}\" because federation is disabled; configure `node.id` and `federation.mode` with peer routing to enable cross-node sends"
                )
            }
            Self::CrossNodeFilterUnsupported { pattern } => {
                write!(
                    f,
                    "`to_filter.session_id` ({pattern:?}) cannot include '@' node qualifiers because `to_filter` is local-only in MVP; use explicit `to_session: \"session@node\"` direct sends for remote peers"
                )
            }
            Self::UnknownMessage { message_id } => {
                write!(f, "message {message_id} was not found")
            }
            Self::MessageNotRevocable { message_id, state } => {
                write!(
                    f,
                    "message {message_id} cannot be revoked because its state is \"{}\"",
                    state.as_str()
                )
            }
            Self::UnauthorizedSession { session_id } => {
                write!(
                    f,
                    "unauthorized access to session \"{session_id}\": connection is not bound to this session and session_secret did not match"
                )
            }
            Self::SessionNotBound => f.write_str(
                "MCP connection is not bound to a session; call `register` first or supply a valid `session_secret`",
            ),
            Self::WaitReplyUnsupported { reason } => f.write_str(reason),
            Self::PolicyDenied {
                from_session,
                reason,
            } => write!(f, "policy denied for session \"{from_session}\": {reason}"),
            Self::ForbiddenMessageBodyScope { session_id } => write!(
                f,
                "session \"{session_id}\" is not a participant in the requested message filter and cannot read its bodies"
            ),
            Self::InvalidQueryTimeBounds {
                field,
                after_ms,
                before_ms,
            } => write!(
                f,
                "invalid query {field} time bounds: `{field}_after_ms` ({}) exceeds `{field}_before_ms` ({})",
                after_ms.as_i64(),
                before_ms.as_i64(),
            ),
            Self::InvalidQueryAgeBounds {
                min_age_seconds,
                max_age_seconds,
            } => write!(
                f,
                "invalid query age bounds: `min_age_seconds` ({min_age_seconds}) exceeds `max_age_seconds` ({max_age_seconds})",
            ),
            Self::InvalidQueryLimit { limit, max_limit } => {
                if *limit == 0 {
                    f.write_str("invalid query limit: `limit` must be >= 1")
                } else {
                    write!(
                        f,
                        "invalid query limit: `limit` ({limit}) exceeds maximum allowed ({max_limit})",
                    )
                }
            }
            Self::InvalidQueryGroupBy { view } => write!(
                f,
                "`group_by` is only valid when `view` is \"summary\" (got \"{view}\")",
            ),
            Self::InvalidQuerySort { sort, reason } => {
                write!(f, "invalid query sort \"{sort}\": {reason}")
            }
            Self::InvalidQueryFilter { field, reason } => {
                write!(f, "invalid query filter `{field}`: {reason}")
            }
        }
    }
}

impl std::error::Error for DomainError {}
