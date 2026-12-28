//! Typed HTTP DTOs shared between the broker server and local HTTP clients.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::core::{
    AckStatus, DeliveryState, DomainError, EnvelopeId, FederationOutboxEntry, MessageId,
    MessageRecord, NodeId, OutboxId, SessionId, TimestampMs,
};
pub use crate::core::{
    CallerAwareness, CommandEnvelope, FederationAckPayload, FederationDeliveryReceiptPayload,
    FederationEnvelopeKind, FederationRevokeAction, FederationRevokePayload,
    MAX_MESSAGE_METADATA_ENTRIES, MAX_MESSAGE_METADATA_KEY_BYTES, MAX_MESSAGE_METADATA_TOTAL_BYTES,
    MAX_MESSAGE_METADATA_VALUE_BYTES, Query, QueryResponse, validate_message_metadata,
};
pub use crate::protocol::mcp::{
    AckMessageParams, AckMessageResponse, RegisterParams, RegisterResponse, RevokeMessageParams,
    RevokeMessageResponse, SendMessageParams, SendMessageResponse, WaitForMessageParams,
    WaitForMessageResponse,
};

/// Request payload for `POST /sessions/register`.
pub type RegisterSessionRequest = RegisterParams;

/// Response payload for `POST /sessions/register`.
pub type RegisterSessionResponse = RegisterResponse;

/// Request payload for `POST /messages/send`.
pub type SendMessageRequest = SendMessageParams;

/// Request payload for `POST /messages/wait`.
pub type WaitForMessageRequest = WaitForMessageParams;

/// Request payload for `POST /messages/revoke`.
pub type RevokeMessageRequest = RevokeMessageParams;

/// HTTP header carrying the calling session ID for authenticated read endpoints
/// (`GET /messages/{id}` and `POST /query`).
pub const HEADER_SESSION_ID: &str = "x-agentelegraph-session-id";

/// HTTP header carrying the calling session secret for authenticated read endpoints
/// (`GET /messages/{id}`, `POST /query`, and `POST /waiters/cancel`).
pub const HEADER_SESSION_SECRET: &str = "x-agentelegraph-session-secret";

/// HTTP header carrying the operator admin token for `POST /waiters/cancel` with `all: true`.
pub const HEADER_ADMIN_TOKEN: &str = "x-agentelegraph-admin-token";

/// Internal HTTP header sent by `agentelegraph mcp-proxy` on transparent reconnect
/// rebinding `query` / `register` JSON-RPC calls so the broker binds the session
/// without consuming `resolved_outbound` or stamping `unread_surfaced_at`.
pub const HEADER_INTERNAL_REBIND: &str = "x-agentelegraph-internal-rebind";

/// HTTP header carrying the calling remote peer's [`NodeId`] on authenticated `/federation/*`
/// requests (`X-Agentelegraph-Node-Id`).
pub const HEADER_FEDERATION_NODE_ID: &str = "x-agentelegraph-node-id";

/// Default batch size returned by `POST /federation/pull` when `limit` is omitted.
pub const DEFAULT_FEDERATION_PULL_LIMIT: usize = 64;

/// Maximum batch size returned by `POST /federation/pull`.
pub const MAX_FEDERATION_PULL_LIMIT: usize = 256;

/// Request payload for `POST /messages/{id}/status`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateMessageStatusRequest {
    pub status: AckStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_secret: Option<String>,
}

impl fmt::Debug for UpdateMessageStatusRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpdateMessageStatusRequest")
            .field("status", &self.status)
            .field("note", &self.note)
            .field("session_id", &self.session_id)
            .field(
                "session_secret",
                &self.session_secret.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// Response payload for `GET /messages/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageStatusResponse {
    pub message: MessageRecord,
}

/// Response payload for `GET /healthz` (both healthy `200 OK` and degraded `503 Service Unavailable`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_sessions: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_messages: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_subscribers: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_tools_listed_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl HealthResponse {
    /// Builds a healthy `/healthz` payload.
    pub fn ok(
        version: impl Into<String>,
        active_sessions: usize,
        pending_messages: usize,
        channel_subscribers: usize,
        mcp_tools_listed_count: u64,
    ) -> Self {
        Self {
            status: "ok".to_owned(),
            version: Some(version.into()),
            active_sessions: Some(active_sessions),
            pending_messages: Some(pending_messages),
            channel_subscribers: Some(channel_subscribers),
            mcp_tools_listed_count: Some(mcp_tools_listed_count),
            error: None,
        }
    }

    /// Builds a degraded `/healthz` payload.
    pub fn degraded(error: impl Into<String>) -> Self {
        Self {
            status: "degraded".to_owned(),
            version: None,
            active_sessions: None,
            pending_messages: None,
            channel_subscribers: None,
            mcp_tools_listed_count: None,
            error: Some(error.into()),
        }
    }

    /// Returns `true` when the broker reports `"status": "ok"`.
    pub fn is_ok(&self) -> bool {
        self.status == "ok"
    }
}

/// Validated target for `POST /waiters/cancel`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelTarget {
    Session(SessionId),
    All,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Request payload for `POST /waiters/cancel`.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelWaitersRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub all: Option<bool>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub clean_exit: bool,
}

impl fmt::Debug for CancelWaitersRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancelWaitersRequest")
            .field("session_id", &self.session_id)
            .field(
                "session_secret",
                &self.session_secret.as_ref().map(|_| "<redacted>"),
            )
            .field("all", &self.all)
            .field("clean_exit", &self.clean_exit)
            .finish()
    }
}

impl From<&CancelTarget> for CancelWaitersRequest {
    fn from(target: &CancelTarget) -> Self {
        match target {
            CancelTarget::Session(id) => Self {
                session_id: Some(id.as_str().to_owned()),
                session_secret: None,
                all: None,
                clean_exit: false,
            },
            CancelTarget::All => Self {
                session_id: None,
                session_secret: None,
                all: Some(true),
                clean_exit: false,
            },
        }
    }
}

impl From<CancelTarget> for CancelWaitersRequest {
    fn from(target: CancelTarget) -> Self {
        Self::from(&target)
    }
}

/// Typed validation errors returned by [`CancelWaitersRequest::into_target`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CancelTargetError {
    #[error("cannot specify both session_id and all: true")]
    ConflictingTarget,
    #[error("specify session_id or all: true")]
    MissingTarget,
    #[error("clean_exit requires an explicit session_id")]
    CleanExitRequiresSession,
    #[error("invalid session_id")]
    InvalidSessionId(#[source] DomainError),
}

impl CancelWaitersRequest {
    /// Builds a scoped `POST /waiters/cancel` request for a clean session exit.
    pub fn for_session_exit(session_id: &SessionId) -> Self {
        Self {
            session_id: Some(session_id.as_str().to_owned()),
            session_secret: None,
            all: None,
            clean_exit: true,
        }
    }

    /// Attaches a `session_secret` to this cancel request when non-empty.
    #[must_use]
    pub fn with_session_secret(mut self, secret: Option<&str>) -> Self {
        self.session_secret = secret
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned);
        self
    }

    /// Validates the wire request into a mutually exclusive [`CancelTarget`].
    pub fn into_target(self) -> Result<CancelTarget, CancelTargetError> {
        if self.session_id.is_some() && self.all == Some(true) {
            return Err(CancelTargetError::ConflictingTarget);
        }
        if self.session_id.is_none() && self.all == Some(false) {
            return Err(CancelTargetError::MissingTarget);
        }
        if self.clean_exit && self.session_id.is_none() {
            return Err(CancelTargetError::CleanExitRequiresSession);
        }
        match self.session_id {
            Some(raw_id) => SessionId::parse(&raw_id)
                .map(CancelTarget::Session)
                .map_err(CancelTargetError::InvalidSessionId),
            None => Ok(CancelTarget::All),
        }
    }
}

/// Response payload for `POST /waiters/cancel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelWaitersResponse {
    pub cancelled: usize,
}

/// Generic JSON error envelope returned by HTTP management endpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiErrorResponse {
    pub error: String,
}

impl ApiErrorResponse {
    pub fn new(error: impl Into<String>) -> Self {
        Self {
            error: error.into(),
        }
    }
}

fn is_zero_usize(value: &usize) -> bool {
    *value == 0
}

/// Canonical wire and `federation_outbox.payload_json` payload for a federated `message` envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FederationMessagePayload {
    pub from_session: String,
    pub to_session: String,
    #[serde(default)]
    pub thread_id: Option<String>,
    pub body: String,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    #[serde(default)]
    pub require_ack: bool,
    #[serde(default)]
    pub ack_timeout_seconds: Option<u64>,
}

/// Decoded federation envelope payload partitioned by [`FederationEnvelopeKind`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FederationEnvelopePayload {
    Message(FederationMessagePayload),
    DeliveryReceipt(FederationDeliveryReceiptPayload),
    Ack(FederationAckPayload),
    Revoke(FederationRevokePayload),
}

/// Version-stable federation envelope exchanged over `POST /federation/ingest`
/// and `POST /federation/pull`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FederationEnvelope {
    pub envelope_id: EnvelopeId,
    pub origin_node: NodeId,
    pub target_node: NodeId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_message_id: Option<MessageId>,
    pub kind: FederationEnvelopeKind,
    pub payload: serde_json::Value,
}

impl FederationEnvelope {
    /// Constructs a `message` federation envelope from a typed [`FederationMessagePayload`].
    ///
    /// # Errors
    ///
    /// Returns a `serde_json::Error` if serializing `payload` fails.
    pub fn for_message(
        envelope_id: EnvelopeId,
        origin_node: NodeId,
        target_node: NodeId,
        origin_message_id: Option<MessageId>,
        payload: &FederationMessagePayload,
    ) -> Result<Self, serde_json::Error> {
        Ok(Self {
            envelope_id,
            origin_node,
            target_node,
            origin_message_id,
            kind: FederationEnvelopeKind::Message,
            payload: serde_json::to_value(payload)?,
        })
    }

    /// Constructs a `delivery_receipt` federation envelope from a typed
    /// [`FederationDeliveryReceiptPayload`].
    ///
    /// # Errors
    ///
    /// Returns a `serde_json::Error` if serializing `payload` fails.
    pub fn for_delivery_receipt(
        envelope_id: EnvelopeId,
        origin_node: NodeId,
        target_node: NodeId,
        origin_message_id: Option<MessageId>,
        payload: &FederationDeliveryReceiptPayload,
    ) -> Result<Self, serde_json::Error> {
        Ok(Self {
            envelope_id,
            origin_node,
            target_node,
            origin_message_id,
            kind: FederationEnvelopeKind::DeliveryReceipt,
            payload: serde_json::to_value(payload)?,
        })
    }

    /// Constructs an `ack` federation envelope from a typed [`FederationAckPayload`].
    ///
    /// # Errors
    ///
    /// Returns a `serde_json::Error` if serializing `payload` fails.
    pub fn for_ack(
        envelope_id: EnvelopeId,
        origin_node: NodeId,
        target_node: NodeId,
        origin_message_id: Option<MessageId>,
        payload: &FederationAckPayload,
    ) -> Result<Self, serde_json::Error> {
        Ok(Self {
            envelope_id,
            origin_node,
            target_node,
            origin_message_id,
            kind: FederationEnvelopeKind::Ack,
            payload: serde_json::to_value(payload)?,
        })
    }

    /// Constructs a `revoke` federation envelope from a typed [`FederationRevokePayload`].
    ///
    /// # Errors
    ///
    /// Returns a `serde_json::Error` if serializing `payload` fails.
    pub fn for_revoke(
        envelope_id: EnvelopeId,
        origin_node: NodeId,
        target_node: NodeId,
        origin_message_id: Option<MessageId>,
        payload: &FederationRevokePayload,
    ) -> Result<Self, serde_json::Error> {
        Ok(Self {
            envelope_id,
            origin_node,
            target_node,
            origin_message_id,
            kind: FederationEnvelopeKind::Revoke,
            payload: serde_json::to_value(payload)?,
        })
    }

    /// Reconstructs a wire [`FederationEnvelope`] from a stored [`FederationOutboxEntry`].
    ///
    /// # Errors
    ///
    /// Returns a `serde_json::Error` if `entry.payload_json` is not valid JSON.
    pub fn from_outbox_entry(entry: &FederationOutboxEntry) -> Result<Self, serde_json::Error> {
        let payload: serde_json::Value = serde_json::from_str(&entry.payload_json)?;
        Ok(Self {
            envelope_id: entry.envelope_id.clone(),
            origin_node: entry.origin_node.clone(),
            target_node: entry.target_node.clone(),
            origin_message_id: entry.origin_message_id,
            kind: entry.envelope_kind,
            payload,
        })
    }

    /// Decodes `self.payload` according to `self.kind`.
    ///
    /// # Errors
    ///
    /// Returns a `serde_json::Error` when `self.payload` does not match the typed schema for
    /// `self.kind`.
    pub fn decode_payload(&self) -> Result<FederationEnvelopePayload, serde_json::Error> {
        match self.kind {
            FederationEnvelopeKind::Message => {
                serde_json::from_value::<FederationMessagePayload>(self.payload.clone())
                    .map(FederationEnvelopePayload::Message)
            }
            FederationEnvelopeKind::DeliveryReceipt => {
                serde_json::from_value::<FederationDeliveryReceiptPayload>(self.payload.clone())
                    .map(FederationEnvelopePayload::DeliveryReceipt)
            }
            FederationEnvelopeKind::Ack => {
                serde_json::from_value::<FederationAckPayload>(self.payload.clone())
                    .map(FederationEnvelopePayload::Ack)
            }
            FederationEnvelopeKind::Revoke => {
                serde_json::from_value::<FederationRevokePayload>(self.payload.clone())
                    .map(FederationEnvelopePayload::Revoke)
            }
        }
    }

    /// Serializes `self.payload` into canonical compact JSON suitable for
    /// `federation_outbox.payload_json`.
    ///
    /// # Errors
    ///
    /// Returns a `serde_json::Error` if serialization fails.
    pub fn payload_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(&self.payload)
    }
}

/// Request payload for `POST /federation/ingest`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IngestRequest {
    pub envelope: FederationEnvelope,
}

impl From<FederationEnvelope> for IngestRequest {
    fn from(envelope: FederationEnvelope) -> Self {
        Self { envelope }
    }
}

/// Response payload for `POST /federation/ingest` (`200 OK` for local destination ingest or
/// relay-cancelled revoke, `202 Accepted` for relay custody).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IngestResponse {
    pub accepted: bool,
    pub relayed: bool,
    pub deduplicated: bool,
    #[serde(default)]
    pub remote_message_id: Option<MessageId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<DeliveryState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<TimestampMs>,
}

impl IngestResponse {
    /// Builds a `200 OK` local destination ingest response for a message.
    #[must_use]
    pub const fn accepted_local(remote_message_id: MessageId, deduplicated: bool) -> Self {
        Self {
            accepted: true,
            relayed: false,
            deduplicated,
            remote_message_id: Some(remote_message_id),
            revoked: None,
            state: None,
            delivered_at: None,
        }
    }

    /// Builds a `200 OK` local ingest response for a control envelope (`delivery_receipt`, `ack`,
    /// or idempotent unknown `revoke`).
    #[must_use]
    pub const fn accepted_control(
        remote_message_id: Option<MessageId>,
        deduplicated: bool,
    ) -> Self {
        Self {
            accepted: true,
            relayed: false,
            deduplicated,
            remote_message_id,
            revoked: None,
            state: None,
            delivered_at: None,
        }
    }

    /// Builds a `200 OK` response confirming that a `revoke` tombstone succeeded (either on the
    /// destination or by cancelling a still-buffered message on a relay).
    #[must_use]
    pub const fn revoked_confirmed(
        remote_message_id: Option<MessageId>,
        deduplicated: bool,
    ) -> Self {
        Self {
            accepted: true,
            relayed: false,
            deduplicated,
            remote_message_id,
            revoked: Some(true),
            state: Some(DeliveryState::Revoked),
            delivered_at: None,
        }
    }

    /// Builds a `200 OK` response reporting that a `revoke` tombstone lost a race against
    /// recipient delivery, returning the honest `delivered` state and timestamp so the origin
    /// reconciles without data loss.
    #[must_use]
    pub const fn revoke_raced_delivered(
        remote_message_id: Option<MessageId>,
        delivered_at: TimestampMs,
    ) -> Self {
        Self {
            accepted: true,
            relayed: false,
            deduplicated: false,
            remote_message_id,
            revoked: Some(false),
            state: Some(DeliveryState::Delivered),
            delivered_at: Some(delivered_at),
        }
    }

    /// Builds a `202 Accepted` relay custody response.
    #[must_use]
    pub const fn relayed(deduplicated: bool) -> Self {
        Self {
            accepted: true,
            relayed: true,
            deduplicated,
            remote_message_id: None,
            revoked: None,
            state: None,
            delivered_at: None,
        }
    }
}

/// Request payload for `POST /federation/pull` on a relay node.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PullRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_id: Option<OutboxId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ack_outbox_ids: Vec<OutboxId>,
}

/// Single queued relay envelope returned by `POST /federation/pull`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PulledEnvelope {
    pub outbox_id: OutboxId,
    pub envelope: FederationEnvelope,
}

/// Response payload for `POST /federation/pull`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PullResponse {
    pub envelopes: Vec<PulledEnvelope>,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub acked_count: usize,
}

/// Request payload for `POST /federation/pull/ack` on a relay node.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PullAckRequest {
    pub outbox_ids: Vec<OutboxId>,
}

/// Response payload for `POST /federation/pull/ack`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PullAckResponse {
    pub acked_count: usize,
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn cancel_waiters_request_validates_target_exclusivity() {
        let all_default = CancelWaitersRequest::default().into_target().unwrap();
        assert_eq!(all_default, CancelTarget::All);

        let explicit_all = CancelWaitersRequest::from(&CancelTarget::All)
            .into_target()
            .unwrap();
        assert_eq!(explicit_all, CancelTarget::All);

        let one = CancelWaitersRequest::from(&CancelTarget::Session(
            SessionId::parse("agy-main").unwrap(),
        ))
        .into_target()
        .unwrap();
        assert_eq!(
            one,
            CancelTarget::Session(SessionId::parse("agy-main").unwrap())
        );

        let conflict = CancelWaitersRequest {
            session_id: Some("agy-main".to_owned()),
            all: Some(true),
            clean_exit: false,
            ..CancelWaitersRequest::default()
        }
        .into_target()
        .unwrap_err();
        assert_eq!(conflict, CancelTargetError::ConflictingTarget);
        assert!(std::error::Error::source(&conflict).is_none());

        let neither = CancelWaitersRequest {
            session_id: None,
            all: Some(false),
            clean_exit: false,
            ..CancelWaitersRequest::default()
        }
        .into_target()
        .unwrap_err();
        assert_eq!(neither, CancelTargetError::MissingTarget);
        assert!(std::error::Error::source(&neither).is_none());

        let clean_exit_all = CancelWaitersRequest {
            session_id: None,
            all: Some(true),
            clean_exit: true,
            ..CancelWaitersRequest::default()
        }
        .into_target()
        .unwrap_err();
        assert_eq!(clean_exit_all, CancelTargetError::CleanExitRequiresSession);

        let clean_exit_session =
            CancelWaitersRequest::for_session_exit(&SessionId::parse("agy-main").unwrap());
        assert!(clean_exit_session.clean_exit);
        assert_eq!(
            clean_exit_session.into_target().unwrap(),
            CancelTarget::Session(SessionId::parse("agy-main").unwrap())
        );

        let invalid_id = CancelWaitersRequest {
            session_id: Some("   ".to_owned()),
            all: None,
            clean_exit: false,
            ..CancelWaitersRequest::default()
        }
        .into_target()
        .unwrap_err();
        assert!(matches!(
            invalid_id,
            CancelTargetError::InvalidSessionId(DomainError::InvalidSessionId { .. })
        ));
        assert!(std::error::Error::source(&invalid_id).is_some());
    }

    #[test]
    fn health_response_round_trips_ok_and_degraded() {
        let ok = HealthResponse::ok("0.1.0", 2, 3, 1, 7);
        let ok_json = serde_json::to_value(&ok).unwrap();
        assert_eq!(ok_json["status"], "ok");
        assert_eq!(ok_json["mcp_tools_listed_count"], 7);
        assert!(ok_json.get("error").is_none());
        assert_eq!(
            serde_json::from_value::<HealthResponse>(ok_json).unwrap(),
            ok
        );

        // Backwards compatibility: payloads without `mcp_tools_listed_count` deserialize cleanly.
        let legacy_json = serde_json::json!({
            "status": "ok",
            "version": "0.1.0",
            "active_sessions": 0,
            "pending_messages": 0,
            "channel_subscribers": 0
        });
        let legacy: HealthResponse = serde_json::from_value(legacy_json).unwrap();
        assert!(legacy.is_ok());
        assert_eq!(legacy.mcp_tools_listed_count, None);

        let degraded = HealthResponse::degraded("sqlite busy");
        let degraded_json = serde_json::to_value(&degraded).unwrap();
        assert_eq!(degraded_json["status"], "degraded");
        assert_eq!(degraded_json["error"], "sqlite busy");
        assert!(degraded_json.get("version").is_none());
        assert!(degraded_json.get("mcp_tools_listed_count").is_none());
        assert_eq!(
            serde_json::from_value::<HealthResponse>(degraded_json).unwrap(),
            degraded
        );
    }

    #[test]
    fn register_session_dtos_round_trip_json() {
        use crate::core::{ClientVendor, PeerSummary, RegisterMode, SessionRecord, TimestampMs};

        let request = RegisterSessionRequest {
            session_id: Some("agy-http".to_owned()),
            vendor: "antigravity".to_owned(),
            workspace: "/repo".to_owned(),
            description: Some("hook pre-registration".to_owned()),
            conversation_id: Some("conv-http-1".to_owned()),
            metadata: std::collections::BTreeMap::from([("pane".to_owned(), "pane-1".to_owned())]),
            supports_claude_channel: Some(false),
            session_secret: None,
            mode: Some(RegisterMode::OnDemand),
            include_recent_messages: Some(10),
        };
        let req_json = serde_json::to_value(&request).unwrap();
        assert_eq!(req_json["session_id"], "agy-http");
        assert_eq!(req_json["conversation_id"], "conv-http-1");
        assert_eq!(
            req_json["metadata"],
            serde_json::json!({ "pane": "pane-1" })
        );
        assert_eq!(req_json["mode"], "on-demand");
        assert_eq!(req_json["include_recent_messages"], 10);
        assert!(req_json.get("session_secret").is_none());
        assert_eq!(
            serde_json::from_value::<RegisterSessionRequest>(req_json).unwrap(),
            request
        );

        let minimal_req = RegisterSessionRequest {
            vendor: "codex".to_owned(),
            workspace: "/repo".to_owned(),
            ..RegisterSessionRequest::default()
        };
        let minimal_json = serde_json::to_value(&minimal_req).unwrap();
        assert!(minimal_json.get("conversation_id").is_none());
        assert!(minimal_json.get("metadata").is_none());
        assert_eq!(
            serde_json::from_value::<RegisterSessionRequest>(minimal_json).unwrap(),
            minimal_req
        );

        let now = TimestampMs::new(1_700_000_000_000).unwrap();
        let session = SessionRecord {
            session_id: SessionId::parse("agy-http").unwrap(),
            vendor: ClientVendor::parse("antigravity").unwrap(),
            workspace: "/repo".to_owned(),
            description: Some("hook pre-registration".to_owned()),
            conversation_id: None,
            metadata: std::collections::BTreeMap::new(),
            supports_claude_channel: false,
            mode: RegisterMode::OnDemand,
            registered_at: now,
            last_seen_at: now,
            exited_at: None,
            session_epoch: 1,
        };
        let peer = PeerSummary {
            session_id: session.session_id.clone(),
            vendor: session.vendor.clone(),
            workspace: session.workspace.clone(),
            description: session.description.clone(),
            conversation_id: session.conversation_id.clone(),
            metadata: session.metadata.clone(),
            supports_claude_channel: false,
            mode: RegisterMode::OnDemand,
            registered_at: now,
            last_seen_at: now,
            unread_count: 2,
        };
        let response = RegisterSessionResponse {
            session,
            session_secret: "sec-123".to_owned(),
            created: true,
            mode: RegisterMode::OnDemand,
            echo_rendered: true,
            rendered: Some("registered".to_owned()),
            echo_inbound_rendered: true,
            unread_count: 2,
            active_peers: vec![peer],
            duration_ms: Some(42),
            recent_messages: None,
        };
        let resp_json = serde_json::to_value(&response).unwrap();
        assert_eq!(resp_json["session_secret"], "sec-123");
        assert_eq!(resp_json["created"], true);
        assert_eq!(resp_json["mode"], "on-demand");
        assert_eq!(resp_json["unread_count"], 2);
        assert_eq!(resp_json["duration_ms"], 42);
        assert!(resp_json.get("recent_messages").is_none());
        assert_eq!(
            serde_json::from_value::<RegisterSessionResponse>(resp_json).unwrap(),
            response
        );
    }

    #[test]
    fn update_message_status_request_round_trips_json() {
        use std::collections::BTreeMap;

        use crate::core::{AckState, DeliveryStatus, MessageId, TimestampMs};

        let update_req = UpdateMessageStatusRequest {
            status: AckStatus::Started,
            note: Some("running checks".to_owned()),
            session_id: Some("agnes".to_owned()),
            session_secret: None,
        };
        let update_json = serde_json::to_value(&update_req).unwrap();
        assert_eq!(update_json["status"], "started");
        assert_eq!(update_json["note"], "running checks");
        assert!(update_json.get("session_secret").is_none());
        assert_eq!(
            serde_json::from_value::<UpdateMessageStatusRequest>(update_json).unwrap(),
            update_req
        );

        let now = TimestampMs::new(1_700_000_000_000).unwrap();
        let status_resp = MessageStatusResponse {
            message: MessageRecord {
                id: MessageId::new(8).unwrap(),
                from_session: SessionId::parse("agnes").unwrap(),
                to_session: SessionId::parse("hank").unwrap(),
                thread_id: Some("Deploy".to_owned()),
                idempotency_key: None,
                body: "status check".to_owned(),
                metadata: BTreeMap::new(),
                status: DeliveryStatus::Delivered { at: now },
                created_at: now,
                ack_state: AckState::Accepted,
                ack_updated_at_ms: Some(now),
                ack_note: Some("picked up".to_owned()),
                require_ack: false,
                ack_timeout_seconds: None,
                ack_deadline_at_ms: None,
                delivery_attempts: 1,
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
        };
        let status_json = serde_json::to_value(&status_resp).unwrap();
        assert_eq!(
            serde_json::from_value::<MessageStatusResponse>(status_json).unwrap(),
            status_resp
        );
    }

    #[test]
    fn query_and_command_envelope_dtos_round_trip_json() {
        use crate::core::{
            DeliveryState, MessageFilter, MessageId, PendingOutboundSummary, QueryView,
            RecipientStatus, SummaryBucket, SummaryGroupBy,
        };

        let request = Query {
            view: QueryView::Summary,
            messages: Some(MessageFilter {
                from_session: Some("hank".to_owned()),
                ..MessageFilter::default()
            }),
            group_by: Some(SummaryGroupBy::CountsByState),
            limit: Some(25),
            ..Query::default()
        };
        let req_json = serde_json::to_value(&request).unwrap();
        assert_eq!(req_json["view"], "summary");
        assert_eq!(req_json["group_by"], "counts_by_state");
        assert_eq!(serde_json::from_value::<Query>(req_json).unwrap(), request);

        let payload = QueryResponse::Summary(vec![SummaryBucket {
            key: "pending".to_owned(),
            count: 2,
        }]);
        let bare_envelope = CommandEnvelope::new(payload.clone());
        let bare_json = serde_json::to_value(&bare_envelope).unwrap();
        assert_eq!(bare_json["view"], "summary");
        assert_eq!(bare_json["items"][0]["key"], "pending");
        assert!(bare_json.get("caller_awareness").is_none());
        assert_eq!(
            serde_json::from_value::<CommandEnvelope<QueryResponse>>(bare_json).unwrap(),
            bare_envelope
        );

        let awareness = CallerAwareness {
            pending_outbound: vec![PendingOutboundSummary {
                message_id: MessageId::new(9).unwrap(),
                to_session: SessionId::parse("agnes").unwrap(),
                thread_id: Some("Deploy".to_owned()),
                delivery_state: DeliveryState::Pending,
                age_seconds: 12,
                recipient_status: Some(RecipientStatus::Idle),
                unread_alert_in_seconds: None,
            }],
            pending_outbound_total: 1,
            pending_outbound_aged_total: None,
            pending_inbound_count: 3,
            resolved_outbound: Vec::new(),
        };
        let aware_envelope = CommandEnvelope::with_awareness(payload, Some(awareness));
        let aware_json = serde_json::to_value(&aware_envelope).unwrap();
        assert_eq!(aware_json["view"], "summary");
        assert_eq!(aware_json["caller_awareness"]["pending_outbound_total"], 1);
        assert_eq!(aware_json["caller_awareness"]["pending_inbound_count"], 3);
        assert_eq!(
            serde_json::from_value::<CommandEnvelope<QueryResponse>>(aware_json).unwrap(),
            aware_envelope
        );
    }

    #[test]
    fn http_secret_bearing_dtos_redact_session_secret_in_debug() {
        let secret = "http-secret-do-not-leak-777";
        let update_dbg = format!(
            "{:?}",
            UpdateMessageStatusRequest {
                status: AckStatus::Accepted,
                note: None,
                session_id: Some("hank".to_owned()),
                session_secret: Some(secret.to_owned()),
            }
        );
        let cancel_dbg = format!(
            "{:?}",
            CancelWaitersRequest {
                session_id: Some("hank".to_owned()),
                session_secret: Some(secret.to_owned()),
                ..CancelWaitersRequest::default()
            }
        );
        for rendered in [update_dbg, cancel_dbg] {
            assert!(!rendered.contains(secret), "leaked secret: {rendered}");
            assert!(
                rendered.contains("<redacted>"),
                "missing redaction: {rendered}"
            );
        }
    }

    #[test]
    fn federation_wire_dtos_round_trip_and_match_canonical_payload_json() {
        use crate::core::TimestampMs;

        let envelope_id =
            EnvelopeId::from_timestamp_and_counter(TimestampMs::new(1_700_000_000_000).unwrap(), 1)
                .unwrap();
        let payload = FederationMessagePayload {
            from_session: "hank".to_owned(),
            to_session: "agnes".to_owned(),
            thread_id: Some("deploy".to_owned()),
            body: "Ship it".to_owned(),
            metadata: BTreeMap::from([("env".to_owned(), "prod".to_owned())]),
            require_ack: true,
            ack_timeout_seconds: Some(120),
        };
        let payload_json = serde_json::to_value(&payload).unwrap();
        assert_eq!(
            payload_json,
            serde_json::json!({
                "from_session": "hank",
                "to_session": "agnes",
                "thread_id": "deploy",
                "body": "Ship it",
                "metadata": { "env": "prod" },
                "require_ack": true,
                "ack_timeout_seconds": 120
            })
        );

        let minimal_payload: FederationMessagePayload = serde_json::from_value(serde_json::json!({
            "from_session": "hank",
            "to_session": "agnes",
            "body": "Hello"
        }))
        .unwrap();
        assert_eq!(minimal_payload.thread_id, None);
        assert!(minimal_payload.metadata.is_empty());
        assert!(!minimal_payload.require_ack);
        assert_eq!(minimal_payload.ack_timeout_seconds, None);
        assert_eq!(
            serde_json::to_value(&minimal_payload).unwrap(),
            serde_json::json!({
                "from_session": "hank",
                "to_session": "agnes",
                "thread_id": null,
                "body": "Hello",
                "metadata": {},
                "require_ack": false,
                "ack_timeout_seconds": null
            })
        );

        let envelope = FederationEnvelope::for_message(
            envelope_id,
            NodeId::parse("laptop-1").unwrap(),
            NodeId::parse("laptop-2").unwrap(),
            Some(MessageId::new(42).unwrap()),
            &payload,
        )
        .unwrap();
        let req = IngestRequest::from(envelope.clone());
        let req_json = serde_json::to_value(&req).unwrap();
        assert_eq!(
            serde_json::from_value::<IngestRequest>(req_json).unwrap(),
            req
        );
        assert_eq!(
            envelope.decode_payload().unwrap(),
            FederationEnvelopePayload::Message(payload)
        );

        let local_resp = IngestResponse::accepted_local(MessageId::new(7).unwrap(), false);
        assert_eq!(
            serde_json::to_value(&local_resp).unwrap(),
            serde_json::json!({
                "accepted": true,
                "relayed": false,
                "deduplicated": false,
                "remote_message_id": 7
            })
        );
        let relay_resp = IngestResponse::relayed(true);
        assert_eq!(
            serde_json::to_value(&relay_resp).unwrap(),
            serde_json::json!({
                "accepted": true,
                "relayed": true,
                "deduplicated": true,
                "remote_message_id": null
            })
        );

        let pull_req: PullRequest = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(pull_req, PullRequest::default());
        let pull_resp = PullResponse {
            envelopes: vec![PulledEnvelope {
                outbox_id: OutboxId::new(3).unwrap(),
                envelope,
            }],
            has_more: true,
            acked_count: 0,
        };
        let pull_resp_json = serde_json::to_value(&pull_resp).unwrap();
        assert!(pull_resp_json.get("acked_count").is_none());
        assert_eq!(
            serde_json::from_value::<PullResponse>(pull_resp_json).unwrap(),
            pull_resp
        );

        let ack_req = PullAckRequest {
            outbox_ids: vec![OutboxId::new(3).unwrap()],
        };
        let ack_json = serde_json::to_value(&ack_req).unwrap();
        assert_eq!(
            serde_json::from_value::<PullAckRequest>(ack_json).unwrap(),
            ack_req
        );
        let ack_resp = PullAckResponse { acked_count: 1 };
        assert_eq!(
            serde_json::to_value(&ack_resp).unwrap(),
            serde_json::json!({ "acked_count": 1 })
        );

        // Unknown fields on strict wire DTOs must be rejected.
        assert!(
            serde_json::from_value::<FederationMessagePayload>(serde_json::json!({
                "from_session": "hank",
                "to_session": "agnes",
                "body": "Hello",
                "extra": true
            }))
            .is_err()
        );
    }

    #[test]
    fn federation_control_envelope_dtos_and_ingest_responses_round_trip() {
        use crate::core::TimestampMs;

        let now = TimestampMs::new(1_700_000_000_000).unwrap();
        let orig_env = EnvelopeId::from_timestamp_and_counter(now, 1).unwrap();
        let receipt_env_id = EnvelopeId::from_timestamp_and_counter(now, 2).unwrap();
        let ack_env_id = EnvelopeId::from_timestamp_and_counter(now, 3).unwrap();
        let revoke_env_id = EnvelopeId::from_timestamp_and_counter(now, 4).unwrap();

        let receipt = FederationDeliveryReceiptPayload {
            original_envelope_id: orig_env.clone(),
            delivered_at: TimestampMs::new(1_700_000_001_000).unwrap(),
        };
        let receipt_env = FederationEnvelope::for_delivery_receipt(
            receipt_env_id,
            NodeId::parse("laptop-2").unwrap(),
            NodeId::parse("laptop-1").unwrap(),
            Some(MessageId::new(10).unwrap()),
            &receipt,
        )
        .unwrap();
        assert_eq!(
            receipt_env.decode_payload().unwrap(),
            FederationEnvelopePayload::DeliveryReceipt(receipt)
        );

        let ack = FederationAckPayload {
            original_envelope_id: orig_env.clone(),
            ack_status: AckStatus::Finished,
            ack_note: Some("verified".to_owned()),
            updated_at: TimestampMs::new(1_700_000_002_000).unwrap(),
            delivered_at: Some(TimestampMs::new(1_700_000_001_000).unwrap()),
        };
        let ack_env = FederationEnvelope::for_ack(
            ack_env_id,
            NodeId::parse("laptop-2").unwrap(),
            NodeId::parse("laptop-1").unwrap(),
            Some(MessageId::new(10).unwrap()),
            &ack,
        )
        .unwrap();
        assert_eq!(
            ack_env.decode_payload().unwrap(),
            FederationEnvelopePayload::Ack(ack)
        );

        let revoke = FederationRevokePayload {
            original_envelope_id: orig_env,
            revoked_at: TimestampMs::new(1_700_000_003_000).unwrap(),
            action: FederationRevokeAction::Confirm,
        };
        let revoke_env = FederationEnvelope::for_revoke(
            revoke_env_id,
            NodeId::parse("laptop-2").unwrap(),
            NodeId::parse("laptop-1").unwrap(),
            Some(MessageId::new(10).unwrap()),
            &revoke,
        )
        .unwrap();
        assert_eq!(
            revoke_env.decode_payload().unwrap(),
            FederationEnvelopePayload::Revoke(revoke)
        );

        let confirmed = IngestResponse::revoked_confirmed(Some(MessageId::new(10).unwrap()), false);
        assert_eq!(
            serde_json::to_value(&confirmed).unwrap(),
            serde_json::json!({
                "accepted": true,
                "relayed": false,
                "deduplicated": false,
                "remote_message_id": 10,
                "revoked": true,
                "state": "revoked"
            })
        );
        assert_eq!(
            serde_json::from_value::<IngestResponse>(serde_json::to_value(&confirmed).unwrap())
                .unwrap(),
            confirmed
        );

        let raced = IngestResponse::revoke_raced_delivered(
            Some(MessageId::new(10).unwrap()),
            TimestampMs::new(1_700_000_001_000).unwrap(),
        );
        assert_eq!(
            serde_json::to_value(&raced).unwrap(),
            serde_json::json!({
                "accepted": true,
                "relayed": false,
                "deduplicated": false,
                "remote_message_id": 10,
                "revoked": false,
                "state": "delivered",
                "delivered_at": 1_700_000_001_000_i64
            })
        );
        assert_eq!(
            serde_json::from_value::<IngestResponse>(serde_json::to_value(&raced).unwrap())
                .unwrap(),
            raced
        );

        // Unknown fields on strict control payloads must be rejected.
        assert!(
            serde_json::from_value::<FederationRevokePayload>(serde_json::json!({
                "original_envelope_id": "0194f000-0000-7000-8000-000000000001",
                "revoked_at": 1_700_000_003_000_i64,
                "action": "request",
                "extra": 1
            }))
            .is_err()
        );
    }
}
