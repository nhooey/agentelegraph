//! Typed HTTP DTOs shared between the broker server and local HTTP clients.

use serde::{Deserialize, Serialize};

use crate::core::{
    AckStatus, ActivityQuery, ActivitySnapshot, DEFAULT_ACTIVITY_LIMIT,
    DEFAULT_ACTIVITY_WINDOW_SECONDS, DomainError, MAX_ACTIVITY_LIMIT, MessageRecord, PeerSummary,
    RecipientStatus, RegisterMode, SessionId, TimestampMs,
};
pub use crate::core::{CallerAwareness, CommandEnvelope, Query, QueryResponse};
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
/// (`GET /messages`, `GET /messages/{id}`, and `POST /query`).
pub const HEADER_SESSION_ID: &str = "x-agentelegraph-session-id";

/// HTTP header carrying the calling session secret for authenticated read endpoints
/// (`GET /messages`, `GET /messages/{id}`, and `POST /query`).
pub const HEADER_SESSION_SECRET: &str = "x-agentelegraph-session-secret";

/// Query parameters accepted by `GET /messages`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListMessagesQueryParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

/// Response payload for `GET /messages`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageHistoryResponse {
    pub messages: Vec<MessageRecord>,
}

/// Request payload for `POST /messages/{id}/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateMessageStatusRequest {
    pub status: AckStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_secret: Option<String>,
}

/// Response payload for `GET /messages/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageStatusResponse {
    pub message: MessageRecord,
}

/// Query parameters accepted by `GET /activity`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityQueryParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

impl ActivityQueryParams {
    /// Resolves optional HTTP query parameters into a bounded domain [`ActivityQuery`].
    #[must_use]
    pub fn into_query(&self) -> ActivityQuery {
        ActivityQuery {
            window_seconds: self
                .window_seconds
                .unwrap_or(DEFAULT_ACTIVITY_WINDOW_SECONDS),
            waiting_only: self.waiting_only.unwrap_or(false),
            limit: self
                .limit
                .unwrap_or(DEFAULT_ACTIVITY_LIMIT)
                .min(MAX_ACTIVITY_LIMIT),
        }
    }
}

/// Response payload for `GET /activity` (strictly metadata-only, zero message bodies).
pub type ActivityResponse = ActivitySnapshot;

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

/// Wire representation of a single active session returned by `GET /sessions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummaryDto {
    pub session_id: SessionId,
    pub vendor: String,
    pub workspace: String,
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<RegisterMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<RecipientStatus>,
    pub unread_count: usize,
    pub last_seen_at: TimestampMs,
    pub expires_at: TimestampMs,
}

impl SessionSummaryDto {
    /// Converts a domain [`PeerSummary`] into its HTTP wire DTO using `ttl_seconds`.
    pub fn from_peer(peer: PeerSummary, ttl_seconds: u64) -> Self {
        Self::from_peer_with_status(peer, ttl_seconds, None)
    }

    /// Converts a domain [`PeerSummary`] into its HTTP wire DTO with an explicit live [`RecipientStatus`].
    pub fn from_peer_with_status(
        peer: PeerSummary,
        ttl_seconds: u64,
        status: Option<RecipientStatus>,
    ) -> Self {
        let expires_at = peer.last_seen_at.saturating_add_secs(ttl_seconds);
        Self {
            session_id: peer.session_id,
            vendor: peer.vendor.as_label().to_owned(),
            workspace: peer.workspace,
            description: peer.description,
            mode: Some(peer.mode),
            status,
            unread_count: peer.unread_count,
            last_seen_at: peer.last_seen_at,
            expires_at,
        }
    }
}

/// Response payload for `GET /sessions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionsResponse {
    pub sessions: Vec<SessionSummaryDto>,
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
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelWaitersRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub all: Option<bool>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub clean_exit: bool,
}

impl From<&CancelTarget> for CancelWaitersRequest {
    fn from(target: &CancelTarget) -> Self {
        match target {
            CancelTarget::Session(id) => Self {
                session_id: Some(id.as_str().to_owned()),
                all: None,
                clean_exit: false,
            },
            CancelTarget::All => Self {
                session_id: None,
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
            all: None,
            clean_exit: true,
        }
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
        }
        .into_target()
        .unwrap_err();
        assert_eq!(conflict, CancelTargetError::ConflictingTarget);
        assert!(std::error::Error::source(&conflict).is_none());

        let neither = CancelWaitersRequest {
            session_id: None,
            all: Some(false),
            clean_exit: false,
        }
        .into_target()
        .unwrap_err();
        assert_eq!(neither, CancelTargetError::MissingTarget);
        assert!(std::error::Error::source(&neither).is_none());

        let clean_exit_all = CancelWaitersRequest {
            session_id: None,
            all: Some(true),
            clean_exit: true,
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
        use crate::core::{ClientVendor, RegisterMode, SessionRecord};

        let request = RegisterSessionRequest {
            session_id: Some("agy-http".to_owned()),
            vendor: "antigravity".to_owned(),
            workspace: "/repo".to_owned(),
            description: Some("hook pre-registration".to_owned()),
            supports_claude_channel: Some(false),
            session_secret: None,
            mode: Some(RegisterMode::OnDemand),
            include_recent_messages: Some(10),
        };
        let req_json = serde_json::to_value(&request).unwrap();
        assert_eq!(req_json["session_id"], "agy-http");
        assert_eq!(req_json["mode"], "on-demand");
        assert_eq!(req_json["include_recent_messages"], 10);
        assert!(req_json.get("session_secret").is_none());
        assert_eq!(
            serde_json::from_value::<RegisterSessionRequest>(req_json).unwrap(),
            request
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
    fn message_history_dtos_round_trip_json() {
        use std::collections::BTreeMap;

        use crate::core::{AckState, DeliveryStatus, MessageId};

        let query = ListMessagesQueryParams {
            peer: Some("agnes".to_owned()),
            thread_id: Some("Deploy".to_owned()),
            since_id: Some(7),
            limit: Some(25),
        };
        let query_json = serde_json::to_value(&query).unwrap();
        assert_eq!(
            serde_json::from_value::<ListMessagesQueryParams>(query_json).unwrap(),
            query
        );

        let now = TimestampMs::new(1_700_000_000_000).unwrap();
        let response = MessageHistoryResponse {
            messages: vec![MessageRecord {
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
            }],
        };
        let resp_json = serde_json::to_value(&response).unwrap();
        assert_eq!(
            serde_json::from_value::<MessageHistoryResponse>(resp_json).unwrap(),
            response
        );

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

        let status_resp = MessageStatusResponse {
            message: response.messages[0].clone(),
        };
        let status_json = serde_json::to_value(&status_resp).unwrap();
        assert_eq!(
            serde_json::from_value::<MessageStatusResponse>(status_json).unwrap(),
            status_resp
        );
    }

    #[test]
    fn activity_dtos_round_trip_json_without_message_bodies() {
        use crate::core::{
            AckState, ConversationActivityRow, DeliveryState, MessageId, WaitingRequestRow,
        };

        let params = ActivityQueryParams {
            window_seconds: Some(300),
            waiting_only: Some(true),
            limit: Some(500),
        };
        let query = params.into_query();
        assert_eq!(query.window_seconds, 300);
        assert!(query.waiting_only);
        assert_eq!(query.limit, MAX_ACTIVITY_LIMIT);

        let now = TimestampMs::new(1_700_000_012_000).unwrap();
        let snapshot = ActivityResponse {
            generated_at: now,
            window_seconds: 300,
            waiting_only: false,
            conversations: vec![ConversationActivityRow {
                from_session: SessionId::parse("hank").unwrap(),
                to_session: SessionId::parse("agnes").unwrap(),
                thread_id: Some("Deploy".to_owned()),
                message_count: 2,
                latest_status: DeliveryState::Delivered,
                last_activity_at: TimestampMs::new(1_700_000_000_000).unwrap(),
                idle_ms: 12_000,
            }],
            waiting_requests: vec![WaitingRequestRow {
                message_id: MessageId::new(7).unwrap(),
                from_session: SessionId::parse("hank").unwrap(),
                to_session: SessionId::parse("agnes").unwrap(),
                thread_id: Some("Deploy".to_owned()),
                delivery_state: DeliveryState::Delivered,
                ack_state: AckState::Unacked,
                ack_expired: true,
                delivery_attempts: 1,
                waiting_ms: 12_000,
                recipient_status: RecipientStatus::Stale,
            }],
        };
        let json = serde_json::to_value(&snapshot).unwrap();
        assert!(json["conversations"][0].get("body").is_none());
        assert!(json["waiting_requests"][0].get("body").is_none());
        assert_eq!(
            serde_json::from_value::<ActivityResponse>(json).unwrap(),
            snapshot
        );
    }

    #[test]
    fn query_and_command_envelope_dtos_round_trip_json() {
        use crate::core::{
            MessageFilter, MessageId, PendingOutboundSummary, QueryView, SummaryBucket,
            SummaryGroupBy,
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
                age_seconds: 12,
                recipient_status: RecipientStatus::Idle,
                unread_alert_in_seconds: None,
            }],
            pending_outbound_total: 1,
            pending_inbound_count: 3,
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
}
