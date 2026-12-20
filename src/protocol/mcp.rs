//! MCP tool parameter/response schemas and `Tool` definitions.

use std::collections::BTreeMap;

use rmcp::model::{JsonObject, Tool};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::core::{
    AckState, AckStatus, ClientVendor, DeliveryState, DeliveryStatus, DisplayFormat, DomainError,
    IdempotencyKey, MessageFilter, MessageId, MessageRecord, PeerSummary, Query, QuerySort,
    QueryView, RecipientStatus, RegisterMode, SessionFilter, SessionId, SessionRecord,
    SessionSelector, SummaryGroupBy, TimestampMs, normalize_optional_text,
};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RegisterParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub vendor: String,
    pub workspace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_null_as_default",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub metadata: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_claude_channel: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_secret: Option<String>,
    /// listen|on-demand|send-only
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub mode: Option<RegisterMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_recent_messages: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterResponse {
    pub session: SessionRecord,
    pub session_secret: String,
    pub created: bool,
    pub mode: RegisterMode,
    pub echo_rendered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendered: Option<String>,
    pub echo_inbound_rendered: bool,
    pub unread_count: usize,
    pub active_peers: Vec<PeerSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recent_messages: Option<Vec<MessageRecord>>,
}

#[derive(Deserialize, JsonSchema)]
#[allow(dead_code)]
struct CompactSessionSelectorSchema {
    session_id: Option<String>,
    conversation_id: Option<String>,
    #[serde(default)]
    vendor: Vec<String>,
    workspace: Option<String>,
    #[serde(default)]
    mode: Vec<String>,
    #[serde(default)]
    status: Vec<String>,
    exclude_self: Option<bool>,
    #[serde(default)]
    exclude_sessions: Vec<String>,
    ttl_seconds: Option<u64>,
}

/// Flat Draft 2020-12 JSON Schema advertised for the unified `query` MCP tool.
#[derive(Deserialize, JsonSchema)]
#[allow(dead_code)]
struct CompactQuerySchema {
    view: Option<String>,
    session_id: Option<String>,
    conversation_id: Option<String>,
    #[serde(default)]
    vendor: Vec<String>,
    workspace: Option<String>,
    #[serde(default)]
    mode: Vec<String>,
    #[serde(default)]
    status: Vec<String>,
    exclude_self: Option<bool>,
    ttl_seconds: Option<u64>,
    from_session: Option<String>,
    to_session: Option<String>,
    thread_id: Option<String>,
    /// pending|delivered|revoked
    #[serde(default)]
    state: Vec<String>,
    #[serde(default)]
    ack_state: Vec<String>,
    ack_expired: Option<bool>,
    min_age_seconds: Option<u64>,
    max_age_seconds: Option<u64>,
    created_after_ms: Option<i64>,
    created_before_ms: Option<i64>,
    group_by: Option<String>,
    sort: Option<String>,
    limit: Option<usize>,
    include_body: Option<bool>,
    session_secret: Option<String>,
}

fn deserialize_null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// Typed errors returned when converting wire [`QueryParams`] into a validated [`Query`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum QueryParamsError {
    #[error("invalid query view: \"{value}\" (expected sessions, messages, threads, or summary)")]
    InvalidView { value: String },
    #[error("invalid recipient status: \"{value}\" (expected listening, idle, or stale)")]
    InvalidRecipientStatus { value: String },
    #[error(
        "invalid query group_by: \"{value}\" (expected unread_by_sender, unread_by_recipient, counts_by_state, or counts_by_vendor)"
    )]
    InvalidGroupBy { value: String },
    #[error(
        "invalid query sort: \"{value}\" (expected created_asc, created_desc, age_desc, session_id_asc, or last_seen_desc)"
    )]
    InvalidSort { value: String },
    #[error(transparent)]
    Domain(#[from] DomainError),
}

const QUERY_VIEWS: &[(&str, QueryView)] = &[
    ("sessions", QueryView::Sessions),
    ("messages", QueryView::Messages),
    ("threads", QueryView::Threads),
    ("summary", QueryView::Summary),
];

const RECIPIENT_STATUSES: &[(&str, RecipientStatus)] = &[
    ("listening", RecipientStatus::Listening),
    ("idle", RecipientStatus::Idle),
    ("stale", RecipientStatus::Stale),
];

const SUMMARY_GROUP_BYS: &[(&str, SummaryGroupBy)] = &[
    ("unread_by_sender", SummaryGroupBy::UnreadBySender),
    ("unread_by_recipient", SummaryGroupBy::UnreadByRecipient),
    ("counts_by_state", SummaryGroupBy::CountsByState),
    ("counts_by_vendor", SummaryGroupBy::CountsByVendor),
];

const QUERY_SORTS: &[(&str, QuerySort)] = &[
    ("created_asc", QuerySort::CreatedAsc),
    ("created_desc", QuerySort::CreatedDesc),
    ("age_desc", QuerySort::AgeDesc),
    ("session_id_asc", QuerySort::SessionIdAsc),
    ("last_seen_desc", QuerySort::LastSeenDesc),
];

fn lookup_variant<T: Copy>(table: &[(&str, T)], raw: &str) -> Option<T> {
    let trimmed = raw.trim();
    table
        .iter()
        .find_map(|(key, value)| (*key == trimmed).then_some(*value))
}

fn parse_query_view(raw: &str) -> Result<QueryView, QueryParamsError> {
    lookup_variant(QUERY_VIEWS, raw).ok_or_else(|| QueryParamsError::InvalidView {
        value: raw.trim().to_owned(),
    })
}

fn parse_recipient_status(raw: &str) -> Result<RecipientStatus, QueryParamsError> {
    lookup_variant(RECIPIENT_STATUSES, raw).ok_or_else(|| {
        QueryParamsError::InvalidRecipientStatus {
            value: raw.trim().to_owned(),
        }
    })
}

fn parse_summary_group_by(raw: &str) -> Result<SummaryGroupBy, QueryParamsError> {
    lookup_variant(SUMMARY_GROUP_BYS, raw).ok_or_else(|| QueryParamsError::InvalidGroupBy {
        value: raw.trim().to_owned(),
    })
}

fn parse_query_sort(raw: &str) -> Result<QuerySort, QueryParamsError> {
    lookup_variant(QUERY_SORTS, raw).ok_or_else(|| QueryParamsError::InvalidSort {
        value: raw.trim().to_owned(),
    })
}

/// Flat wire parameter payload accepted by the `query` MCP tool.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_null_as_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub vendor: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_null_as_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub mode: Vec<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_null_as_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub status: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude_self: Option<bool>,
    #[serde(
        default,
        deserialize_with = "deserialize_null_as_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub exclude_sessions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_within_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_null_as_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub state: Vec<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_null_as_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub sender_status: Vec<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_null_as_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub recipient_status: Vec<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_null_as_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub ack_state: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ack_expired: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_age_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_age_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_after_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_before_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_after_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_before_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_body: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_secret: Option<String>,
}

impl QueryParams {
    /// Converts these flat wire query parameters into a validated [`Query`].
    pub fn try_into_query(&self) -> Result<Query, QueryParamsError> {
        let view = match self.view.as_deref() {
            Some(raw) => parse_query_view(raw)?,
            None => QueryView::Sessions,
        };
        let group_by = self
            .group_by
            .as_deref()
            .map(parse_summary_group_by)
            .transpose()?;
        let sort = self.sort.as_deref().map(parse_query_sort).transpose()?;

        let session_id = normalize_optional_text(self.session_id.as_deref());
        let conversation_id = normalize_optional_text(self.conversation_id.as_deref());
        let workspace = normalize_optional_text(self.workspace.as_deref());
        let vendor: Vec<ClientVendor> = self
            .vendor
            .iter()
            .map(|raw| ClientVendor::parse(raw))
            .collect::<Result<_, _>>()?;
        let mode: Vec<RegisterMode> = self
            .mode
            .iter()
            .map(|raw| RegisterMode::parse(raw))
            .collect::<Result<_, _>>()?;
        let status: Vec<RecipientStatus> = self
            .status
            .iter()
            .map(|raw| parse_recipient_status(raw))
            .collect::<Result<_, _>>()?;
        let exclude_sessions: Vec<String> = self
            .exclude_sessions
            .iter()
            .filter_map(|raw| normalize_optional_text(Some(raw)))
            .collect();

        let has_session_selector = session_id.is_some()
            || conversation_id.is_some()
            || !vendor.is_empty()
            || workspace.is_some()
            || !mode.is_empty()
            || !status.is_empty()
            || self.exclude_self.is_some()
            || !exclude_sessions.is_empty()
            || self.ttl_seconds.is_some()
            || self.last_seen_within_seconds.is_some();

        let sessions = has_session_selector.then_some(SessionSelector {
            session_id,
            vendor,
            workspace,
            mode,
            status,
            exclude_self: self.exclude_self,
            exclude_sessions,
            ttl_seconds: self.ttl_seconds,
            last_seen_within_seconds: self.last_seen_within_seconds,
            conversation_id,
        });

        let from_session = normalize_optional_text(self.from_session.as_deref());
        let to_session = normalize_optional_text(self.to_session.as_deref());
        let thread_id = normalize_optional_text(self.thread_id.as_deref());
        let state: Vec<DeliveryState> = self
            .state
            .iter()
            .map(|raw| DeliveryState::parse(raw))
            .collect::<Result<_, _>>()?;
        let sender_status: Vec<RecipientStatus> = self
            .sender_status
            .iter()
            .map(|raw| parse_recipient_status(raw))
            .collect::<Result<_, _>>()?;
        let recipient_status: Vec<RecipientStatus> = self
            .recipient_status
            .iter()
            .map(|raw| parse_recipient_status(raw))
            .collect::<Result<_, _>>()?;
        let ack_state: Vec<AckState> = self
            .ack_state
            .iter()
            .map(|raw| AckState::parse(raw))
            .collect::<Result<_, _>>()?;
        let created_after_ms = self.created_after_ms.map(TimestampMs::new).transpose()?;
        let created_before_ms = self.created_before_ms.map(TimestampMs::new).transpose()?;
        let delivered_after_ms = self.delivered_after_ms.map(TimestampMs::new).transpose()?;
        let delivered_before_ms = self.delivered_before_ms.map(TimestampMs::new).transpose()?;

        let has_message_filter = from_session.is_some()
            || to_session.is_some()
            || thread_id.is_some()
            || !state.is_empty()
            || created_after_ms.is_some()
            || created_before_ms.is_some()
            || delivered_after_ms.is_some()
            || delivered_before_ms.is_some()
            || self.min_age_seconds.is_some()
            || self.max_age_seconds.is_some()
            || !sender_status.is_empty()
            || !recipient_status.is_empty()
            || !ack_state.is_empty()
            || self.ack_expired.is_some();

        let messages = has_message_filter.then_some(MessageFilter {
            from_session,
            to_session,
            peer: None,
            thread_id,
            since_id: None,
            state,
            created_after_ms,
            created_before_ms,
            delivered_after_ms,
            delivered_before_ms,
            min_age_seconds: self.min_age_seconds,
            max_age_seconds: self.max_age_seconds,
            sender_status,
            recipient_status,
            ack_state,
            ack_expired: self.ack_expired,
        });

        let query = Query {
            view,
            sessions,
            messages,
            group_by,
            sort,
            limit: self.limit,
            include_body: self.include_body.unwrap_or(true),
        };
        query.validate()?;
        Ok(query)
    }
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct ListSessionsParams {
    pub ttl_seconds: Option<u64>,
    #[serde(default)]
    #[schemars(with = "Option<CompactSessionSelectorSchema>")]
    pub filter: Option<SessionFilter>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ListSessionsResponse {
    pub sessions: Vec<PeerSummary>,
    pub echo_rendered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendered: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SendMessageParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<CompactSessionSelectorSchema>")]
    pub to_filter: Option<SessionFilter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_recipients: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_recipients: Option<usize>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dry_run: bool,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_reply_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_ack: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ack_timeout_seconds: Option<u64>,
    /// Unread alert secs (0=off)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_if_unread_after_seconds: Option<u64>,
}

const fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

/// Lean delivery metadata for an outbound message in [`SendMessageResponse`].
///
/// Omits `body` because the caller just supplied it in the `send` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentMessageSummary {
    pub id: MessageId,
    pub from_session: SessionId,
    pub to_session: SessionId,
    pub thread_id: Option<String>,
    pub idempotency_key: Option<IdempotencyKey>,
    pub metadata: BTreeMap<String, String>,
    pub status: DeliveryStatus,
    pub created_at: TimestampMs,
    pub require_ack: bool,
    pub ack_timeout_seconds: Option<u64>,
    pub unread_alert_at: Option<TimestampMs>,
}

impl From<MessageRecord> for SentMessageSummary {
    fn from(msg: MessageRecord) -> Self {
        Self {
            id: msg.id,
            from_session: msg.from_session,
            to_session: msg.to_session,
            thread_id: msg.thread_id,
            idempotency_key: msg.idempotency_key,
            metadata: msg.metadata,
            status: msg.status,
            created_at: msg.created_at,
            require_ack: msg.require_ack,
            ack_timeout_seconds: msg.ack_timeout_seconds,
            unread_alert_at: msg.unread_alert_at,
        }
    }
}

#[derive(Serialize)]
struct SentMessageSummaryWireRef<'a> {
    id: MessageId,
    from_session: &'a SessionId,
    to_session: &'a SessionId,
    #[serde(skip_serializing_if = "Option::is_none")]
    thread_id: &'a Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    idempotency_key: &'a Option<IdempotencyKey>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    metadata: &'a BTreeMap<String, String>,
    state: DeliveryState,
    created_at: TimestampMs,
    #[serde(skip_serializing_if = "Option::is_none")]
    delivered_at: Option<TimestampMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revoked_at: Option<TimestampMs>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    require_ack: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    ack_timeout_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unread_alert_at: Option<TimestampMs>,
}

impl Serialize for SentMessageSummary {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (state, delivered_at, revoked_at) = self.status.to_parts();
        SentMessageSummaryWireRef {
            id: self.id,
            from_session: &self.from_session,
            to_session: &self.to_session,
            thread_id: &self.thread_id,
            idempotency_key: &self.idempotency_key,
            metadata: &self.metadata,
            state,
            created_at: self.created_at,
            delivered_at,
            revoked_at,
            require_ack: self.require_ack,
            ack_timeout_seconds: self.ack_timeout_seconds,
            unread_alert_at: self.unread_alert_at,
        }
        .serialize(serializer)
    }
}

#[derive(Deserialize)]
struct SentMessageSummaryWire {
    id: MessageId,
    from_session: SessionId,
    to_session: SessionId,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    idempotency_key: Option<IdempotencyKey>,
    #[serde(default)]
    metadata: BTreeMap<String, String>,
    state: DeliveryState,
    created_at: TimestampMs,
    #[serde(default)]
    delivered_at: Option<TimestampMs>,
    #[serde(default)]
    revoked_at: Option<TimestampMs>,
    #[serde(default)]
    require_ack: bool,
    #[serde(default)]
    ack_timeout_seconds: Option<u64>,
    #[serde(default)]
    unread_alert_at: Option<TimestampMs>,
}

impl<'de> Deserialize<'de> for SentMessageSummary {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = SentMessageSummaryWire::deserialize(deserializer)?;
        let status = DeliveryStatus::from_parts(wire.state, wire.delivered_at, wire.revoked_at)
            .map_err(serde::de::Error::custom)?;
        Ok(Self {
            id: wire.id,
            from_session: wire.from_session,
            to_session: wire.to_session,
            thread_id: wire.thread_id,
            idempotency_key: wire.idempotency_key,
            metadata: wire.metadata,
            status,
            created_at: wire.created_at,
            require_ack: wire.require_ack,
            ack_timeout_seconds: wire.ack_timeout_seconds,
            unread_alert_at: wire.unread_alert_at,
        })
    }
}

/// Per-recipient delivery outcome included in multi-recipient `send_message` responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipientDelivery {
    pub message: SentMessageSummary,
    pub pushed_via_claude_channel: bool,
    pub recipient_status: RecipientStatus,
    pub recipient_last_seen_at: TimestampMs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_warning: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendMessageResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<SentMessageSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pushed_via_claude_channel: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_status: Option<RecipientStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_last_seen_at: Option<TimestampMs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_warning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliveries: Option<Vec<RecipientDelivery>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_sessions: Option<Vec<SessionId>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipients_count: Option<usize>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dry_run: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deduplicated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<WaitMessageItem>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reply_timed_out: bool,
    pub echo_rendered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendered: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RevokeMessageParams {
    pub message_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_secret: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokeMessageResponse {
    pub message: MessageRecord,
    pub echo_rendered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendered: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AckMessageParams {
    pub message_id: i64,
    /// accepted|started|finished|failed
    #[schemars(with = "String")]
    pub status: AckStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_secret: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AckMessageResponse {
    pub message: MessageRecord,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WaitForMessageParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub mode: Option<RegisterMode>,
}

/// Wire representation of an inbound message in [`WaitForMessageResponse`].
///
/// Carries compact delivery metadata and includes `body` only when the response
/// does not already carry a rendered Markdown card (`rendered: None`), ensuring
/// each inbound message body is serialized at most once per response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitMessageItem {
    pub id: MessageId,
    pub from_session: SessionId,
    pub to_session: SessionId,
    pub thread_id: Option<String>,
    pub body: Option<String>,
    pub metadata: BTreeMap<String, String>,
    pub status: DeliveryStatus,
    pub created_at: TimestampMs,
    pub require_ack: bool,
    pub ack_deadline_at_ms: Option<TimestampMs>,
    pub delivery_attempts: u32,
}

impl WaitMessageItem {
    /// Builds a wire item with `body` populated (used when `rendered` is omitted).
    pub fn with_body(msg: MessageRecord) -> Self {
        Self {
            id: msg.id,
            from_session: msg.from_session,
            to_session: msg.to_session,
            thread_id: msg.thread_id,
            body: Some(msg.body),
            metadata: msg.metadata,
            status: msg.status,
            created_at: msg.created_at,
            require_ack: msg.require_ack,
            ack_deadline_at_ms: msg.ack_deadline_at_ms,
            delivery_attempts: msg.delivery_attempts,
        }
    }

    /// Builds a metadata-only wire item omitting `body` (used when `rendered` carries the body).
    pub fn metadata_only(msg: MessageRecord) -> Self {
        Self {
            id: msg.id,
            from_session: msg.from_session,
            to_session: msg.to_session,
            thread_id: msg.thread_id,
            body: None,
            metadata: msg.metadata,
            status: msg.status,
            created_at: msg.created_at,
            require_ack: msg.require_ack,
            ack_deadline_at_ms: msg.ack_deadline_at_ms,
            delivery_attempts: msg.delivery_attempts,
        }
    }
}

#[derive(Serialize)]
struct WaitMessageItemWireRef<'a> {
    id: MessageId,
    from_session: &'a SessionId,
    to_session: &'a SessionId,
    #[serde(skip_serializing_if = "Option::is_none")]
    thread_id: &'a Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    body: &'a Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    metadata: &'a BTreeMap<String, String>,
    state: DeliveryState,
    created_at: TimestampMs,
    #[serde(skip_serializing_if = "Option::is_none")]
    delivered_at: Option<TimestampMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revoked_at: Option<TimestampMs>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    require_ack: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    ack_deadline_at_ms: Option<TimestampMs>,
    #[serde(skip_serializing_if = "is_zero_u32")]
    delivery_attempts: u32,
}

impl Serialize for WaitMessageItem {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (state, delivered_at, revoked_at) = self.status.to_parts();
        WaitMessageItemWireRef {
            id: self.id,
            from_session: &self.from_session,
            to_session: &self.to_session,
            thread_id: &self.thread_id,
            body: &self.body,
            metadata: &self.metadata,
            state,
            created_at: self.created_at,
            delivered_at,
            revoked_at,
            require_ack: self.require_ack,
            ack_deadline_at_ms: self.ack_deadline_at_ms,
            delivery_attempts: self.delivery_attempts,
        }
        .serialize(serializer)
    }
}

#[derive(Deserialize)]
struct WaitMessageItemWire {
    id: MessageId,
    from_session: SessionId,
    to_session: SessionId,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    metadata: BTreeMap<String, String>,
    state: DeliveryState,
    created_at: TimestampMs,
    #[serde(default)]
    delivered_at: Option<TimestampMs>,
    #[serde(default)]
    revoked_at: Option<TimestampMs>,
    #[serde(default)]
    require_ack: bool,
    #[serde(default)]
    ack_deadline_at_ms: Option<TimestampMs>,
    #[serde(default)]
    delivery_attempts: u32,
}

impl<'de> Deserialize<'de> for WaitMessageItem {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = WaitMessageItemWire::deserialize(deserializer)?;
        let status = DeliveryStatus::from_parts(wire.state, wire.delivered_at, wire.revoked_at)
            .map_err(serde::de::Error::custom)?;
        Ok(Self {
            id: wire.id,
            from_session: wire.from_session,
            to_session: wire.to_session,
            thread_id: wire.thread_id,
            body: wire.body,
            metadata: wire.metadata,
            status,
            created_at: wire.created_at,
            require_ack: wire.require_ack,
            ack_deadline_at_ms: wire.ack_deadline_at_ms,
            delivery_attempts: wire.delivery_attempts,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitForMessageResponse {
    pub messages: Vec<WaitMessageItem>,
    pub timed_out: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cancelled: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub broker_restarting: bool,
    pub echo_rendered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendered: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_secret: Option<String>,
}

/// Builds the six compact MCP `Tool` definitions (`register`, `query`, `send`, `revoke`,
/// `wait`, `ack`) with flat Draft 2020-12 JSON Schemas and quoted-metadata `toolSummary` hints.
pub fn tool_definitions(display: &DisplayFormat) -> Vec<Tool> {
    [
        (
            "register",
            format!(
                "toolSummary: `{} agentelegraph: Registering \"<session_id>\" (mode=\"<mode>\", vendor=\"<vendor>\")`",
                display.register_prefix
            ),
            schema_object::<RegisterParams>(),
        ),
        (
            "query",
            format!(
                "sessions|messages|threads|summary. toolSummary: `{} agentelegraph: Querying \"<view>\"`",
                display.sessions_prefix
            ),
            schema_object::<CompactQuerySchema>(),
        ),
        (
            "send",
            format!(
                "to_session|to_filter. toolSummary: `{} agentelegraph: Sending to \"<to_session>\" (thread=\"<thread_id>\")`",
                display.outbound_prefix
            ),
            schema_object::<SendMessageParams>(),
        ),
        (
            "revoke",
            "toolSummary: `↩️ ❯ agentelegraph: Revoking message \"<message_id>\"`"
                .to_owned(),
            schema_object::<RevokeMessageParams>(),
        ),
        (
            "wait",
            format!(
                "0=drain,>0=wait,-1=block. toolSummary: `{} agentelegraph: Listening as \"<session_id>\"` / `{} agentelegraph: Checking inbox for \"<session_id>\"`",
                display.register_prefix, display.inbound_prefix
            ),
            schema_object::<WaitForMessageParams>(),
        ),
        (
            "ack",
            "toolSummary: `✅ ❯ agentelegraph: Acknowledging message \"<message_id>\" (\"<status>\")`"
                .to_owned(),
            schema_object::<AckMessageParams>(),
        ),
    ]
    .into_iter()
    .map(|(name, description, schema)| Tool::new(name, description, schema))
    .collect()
}

fn collapse_nullable_any_of(map: JsonObject) -> JsonObject {
    let Some(Value::Array(variants)) = map.get("anyOf") else {
        return map;
    };
    if variants.len() != 2 {
        return map;
    }
    let is_null_variant = |v: &Value| {
        v.as_object().is_some_and(|obj| {
            obj.len() == 1 && obj.get("type").and_then(Value::as_str) == Some("null")
        })
    };
    let primary = if is_null_variant(&variants[0]) {
        variants[1].as_object()
    } else if is_null_variant(&variants[1]) {
        variants[0].as_object()
    } else {
        None
    };
    let Some(primary_obj) = primary else {
        return map;
    };
    let Some(primary_type) = primary_obj.get("type").and_then(Value::as_str) else {
        return map;
    };

    let mut collapsed = primary_obj.clone();
    collapsed.insert("type".to_owned(), Value::String(primary_type.to_owned()));
    for (key, value) in map {
        if key != "anyOf" {
            collapsed.entry(key).or_insert(value);
        }
    }
    collapsed
}

fn collapse_nullable_type(mut map: JsonObject) -> JsonObject {
    if let Some(Value::Array(types)) = map.get("type")
        && types.len() == 2
    {
        let primary = match (types[0].as_str(), types[1].as_str()) {
            (Some("null"), Some(primary)) | (Some(primary), Some("null")) if primary != "null" => {
                Some(primary.to_owned())
            }
            _ => None,
        };
        if let Some(primary) = primary {
            map.insert("type".to_owned(), Value::String(primary));
        }
    }
    map
}

fn compact_property_schema(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let collapsed = collapse_nullable_type(collapse_nullable_any_of(map));
            Value::Object(
                collapsed
                    .into_iter()
                    .filter(|(key, _)| {
                        !matches!(key.as_str(), "default" | "format" | "minimum" | "title")
                    })
                    .map(|(key, val)| match (key.as_str(), val) {
                        ("properties", Value::Object(props)) => (
                            key,
                            Value::Object(
                                props
                                    .into_iter()
                                    .map(|(prop_name, prop_schema)| {
                                        (prop_name, compact_property_schema(prop_schema))
                                    })
                                    .collect(),
                            ),
                        ),
                        ("items", item_schema) => (key, compact_property_schema(item_schema)),
                        (_, other) => (key, other),
                    })
                    .collect(),
            )
        }
        other @ (Value::Null
        | Value::Bool(_)
        | Value::Number(_)
        | Value::String(_)
        | Value::Array(_)) => other,
    }
}

fn compact_schema_map(map: JsonObject) -> JsonObject {
    map.into_iter()
        .filter(|(key, _)| !matches!(key.as_str(), "title" | "description"))
        .map(|(key, value)| match (key.as_str(), value) {
            ("properties", Value::Object(props)) => (
                key,
                Value::Object(
                    props
                        .into_iter()
                        .map(|(prop_name, prop_schema)| {
                            (prop_name, compact_property_schema(prop_schema))
                        })
                        .collect(),
                ),
            ),
            (_, other) => (key, other),
        })
        .collect()
}

fn schema_object<T: JsonSchema>() -> JsonObject {
    let settings = schemars::generate::SchemaSettings::draft2020_12().with(|s| {
        s.inline_subschemas = true;
    });
    let schema = settings.into_generator().into_root_schema_for::<T>();
    match serde_json::to_value(schema) {
        Ok(Value::Object(map)) => compact_schema_map(map),
        _ => JsonObject::new(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use serde_json::json;

    use crate::core::{
        CallerAwareness, CommandEnvelope, PendingOutboundSummary, QueryResponse, SummaryBucket,
    };

    use super::*;

    fn shipped_display_format() -> DisplayFormat {
        crate::config::load_shipped_defaults()
            .unwrap()
            .config
            .display
    }

    #[test]
    fn tool_schemas_are_flat_draft_2020_12_without_defs_or_polymorphic_refs() {
        let tools = tool_definitions(&shipped_display_format());
        let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
        assert_eq!(
            names,
            ["register", "query", "send", "revoke", "wait", "ack"]
        );

        for tool in &tools {
            let schema = tool.schema_as_json_value();
            assert_eq!(
                schema.get("$schema").and_then(Value::as_str),
                Some("https://json-schema.org/draft/2020-12/schema"),
                "tool {} must preserve Draft 2020-12 $schema",
                tool.name
            );
            assert_eq!(
                schema.get("type").and_then(Value::as_str),
                Some("object"),
                "tool {} root schema must be type: object",
                tool.name
            );

            let serialized_schema = serde_json::to_string(&schema).unwrap();
            for forbidden in [
                "$defs",
                "oneOf",
                "anyOf",
                "$ref",
                "\"default\"",
                "\"format\"",
                "\"minimum\"",
                "\"title\"",
                "\"additionalProperties\":false",
            ] {
                assert!(
                    !serialized_schema.contains(forbidden),
                    "tool {} schema unexpectedly contains {forbidden}: {serialized_schema}",
                    tool.name
                );
            }
        }

        let register = tools.iter().find(|t| t.name == "register").unwrap();
        assert_eq!(
            register.input_schema.get("required"),
            Some(&json!(["vendor", "workspace"]))
        );
        assert_eq!(
            register.input_schema["properties"]["conversation_id"],
            json!({ "type": "string" })
        );
        assert_eq!(
            register.input_schema["properties"]["metadata"],
            json!({
                "additionalProperties": { "type": "string" },
                "type": "object",
            })
        );
        assert_eq!(
            register.input_schema["properties"]["mode"],
            json!({
                "description": "listen|on-demand|send-only",
                "type": "string",
            })
        );
        assert_eq!(
            register.input_schema["properties"]["include_recent_messages"],
            json!({ "type": "integer" })
        );

        let query = tools.iter().find(|t| t.name == "query").unwrap();
        assert!(query.input_schema.get("required").is_none());
        for field in [
            "view",
            "session_id",
            "conversation_id",
            "vendor",
            "workspace",
            "mode",
            "status",
            "exclude_self",
            "ttl_seconds",
            "from_session",
            "to_session",
            "thread_id",
            "state",
            "ack_state",
            "ack_expired",
            "min_age_seconds",
            "max_age_seconds",
            "created_after_ms",
            "created_before_ms",
            "group_by",
            "sort",
            "limit",
            "include_body",
            "session_secret",
        ] {
            assert!(
                query.input_schema["properties"].get(field).is_some(),
                "query missing {field}"
            );
        }
        assert_eq!(
            query.input_schema["properties"]["state"],
            json!({
                "description": "pending|delivered|revoked",
                "items": { "type": "string" },
                "type": "array",
            })
        );

        let send = tools.iter().find(|t| t.name == "send").unwrap();
        assert_eq!(send.input_schema.get("required"), Some(&json!(["body"])));
        assert_eq!(
            send.input_schema["properties"]["metadata"],
            json!({
                "additionalProperties": { "type": "string" },
                "type": "object",
            })
        );
        assert_eq!(
            send.input_schema["properties"]["wait_reply_seconds"],
            json!({ "type": "integer" })
        );
        assert_eq!(
            send.input_schema["properties"]["idempotency_key"],
            json!({ "type": "string" })
        );
        assert_eq!(
            send.input_schema["properties"]["require_ack"],
            json!({ "type": "boolean" })
        );
        assert_eq!(
            send.input_schema["properties"]["ack_timeout_seconds"],
            json!({ "type": "integer" })
        );
        assert_eq!(
            send.input_schema["properties"]["notify_if_unread_after_seconds"],
            json!({
                "description": "Unread alert secs (0=off)",
                "type": "integer",
            })
        );
        assert!(
            send.input_schema["properties"]["to_filter"]
                .get("required")
                .is_none(),
            "send.to_filter must not mark optional Vec facets required"
        );
        for field in [
            "session_id",
            "conversation_id",
            "vendor",
            "workspace",
            "mode",
            "status",
            "exclude_self",
            "exclude_sessions",
            "ttl_seconds",
        ] {
            assert!(
                send.input_schema["properties"]["to_filter"]["properties"]
                    .get(field)
                    .is_some(),
                "send.to_filter missing {field}"
            );
        }

        let revoke = tools.iter().find(|t| t.name == "revoke").unwrap();
        assert_eq!(
            revoke.input_schema.get("required"),
            Some(&json!(["message_id"]))
        );

        let wait = tools.iter().find(|t| t.name == "wait").unwrap();
        assert!(wait.input_schema.get("required").is_none());
        assert_eq!(
            wait.input_schema["properties"]["mode"],
            json!({ "type": "string" })
        );

        let ack = tools.iter().find(|t| t.name == "ack").unwrap();
        assert_eq!(
            ack.input_schema.get("required"),
            Some(&json!(["message_id", "status"]))
        );
        assert_eq!(
            ack.input_schema["properties"]["status"],
            json!({
                "description": "accepted|started|finished|failed",
                "type": "string",
            })
        );
        assert_eq!(
            ack.input_schema["properties"]["note"],
            json!({ "type": "string" })
        );
    }

    #[test]
    fn params_deserialize_wire_compatible_with_valid_null_omitted_and_invalid_modes() {
        let reg_omitted: RegisterParams = serde_json::from_value(json!({
            "vendor": "antigravity",
            "workspace": "agentelegraph",
        }))
        .unwrap();
        assert_eq!(reg_omitted.mode, None);
        assert_eq!(reg_omitted.session_id, None);
        assert_eq!(reg_omitted.conversation_id, None);
        assert!(reg_omitted.metadata.is_empty());
        assert_eq!(reg_omitted.supports_claude_channel, None);
        assert_eq!(reg_omitted.session_secret, None);
        assert_eq!(reg_omitted.include_recent_messages, None);

        let reg_with_meta: RegisterParams = serde_json::from_value(json!({
            "vendor": "antigravity",
            "workspace": "agentelegraph",
            "conversation_id": "conv-abc-123",
            "metadata": { "pane": "pane-1", "transcript": "/tmp/t.jsonl" },
        }))
        .unwrap();
        assert_eq!(
            reg_with_meta.conversation_id.as_deref(),
            Some("conv-abc-123")
        );
        assert_eq!(
            reg_with_meta.metadata,
            BTreeMap::from([
                ("pane".to_owned(), "pane-1".to_owned()),
                ("transcript".to_owned(), "/tmp/t.jsonl".to_owned()),
            ])
        );

        let reg_recent: RegisterParams = serde_json::from_value(json!({
            "vendor": "codex",
            "workspace": "agentelegraph",
            "include_recent_messages": 15,
        }))
        .unwrap();
        assert_eq!(reg_recent.include_recent_messages, Some(15));

        let reg_null: RegisterParams = serde_json::from_value(json!({
            "vendor": "antigravity",
            "workspace": "agentelegraph",
            "conversation_id": null,
            "metadata": null,
            "mode": null,
            "supports_claude_channel": null,
            "session_secret": null,
        }))
        .unwrap();
        assert_eq!(reg_null.conversation_id, None);
        assert!(reg_null.metadata.is_empty());
        assert_eq!(reg_null.mode, None);

        for (raw, expected) in [
            ("listen", RegisterMode::Listen),
            ("on-demand", RegisterMode::OnDemand),
            ("send-only", RegisterMode::SendOnly),
        ] {
            let parsed_reg: RegisterParams = serde_json::from_value(json!({
                "vendor": "codex",
                "workspace": "agentelegraph",
                "mode": raw,
            }))
            .unwrap();
            assert_eq!(parsed_reg.mode, Some(expected));

            let parsed_wait: WaitForMessageParams = serde_json::from_value(json!({
                "mode": raw,
            }))
            .unwrap();
            assert_eq!(parsed_wait.mode, Some(expected));
        }

        assert!(
            serde_json::from_value::<RegisterParams>(json!({
                "vendor": "antigravity",
                "workspace": "agentelegraph",
                "mode": "invalid-mode",
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<WaitForMessageParams>(json!({
                "mode": "invalid-mode",
            }))
            .is_err()
        );

        let wait_empty: WaitForMessageParams = serde_json::from_value(json!({})).unwrap();
        assert_eq!(wait_empty.mode, None);
        assert_eq!(wait_empty.timeout_seconds, None);

        let wait_null: WaitForMessageParams = serde_json::from_value(json!({
            "session_id": null,
            "timeout_seconds": null,
            "session_secret": null,
            "vendor": null,
            "workspace": null,
            "description": null,
            "mode": null,
        }))
        .unwrap();
        assert_eq!(wait_null.mode, None);

        let send_min: SendMessageParams = serde_json::from_value(json!({
            "to_session": "peer",
            "body": "hello",
        }))
        .unwrap();
        assert!(send_min.metadata.is_empty());
        assert_eq!(send_min.from_session, None);
        assert_eq!(send_min.wait_reply_seconds, None);
        assert_eq!(send_min.notify_if_unread_after_seconds, None);

        let send_wait_reply: SendMessageParams = serde_json::from_value(json!({
            "to_session": "peer",
            "body": "question?",
            "wait_reply_seconds": 15,
            "idempotency_key": "req-42",
            "require_ack": true,
            "ack_timeout_seconds": 30,
            "notify_if_unread_after_seconds": 120,
        }))
        .unwrap();
        assert_eq!(send_wait_reply.wait_reply_seconds, Some(15));
        assert_eq!(send_wait_reply.idempotency_key.as_deref(), Some("req-42"));
        assert_eq!(send_wait_reply.require_ack, Some(true));
        assert_eq!(send_wait_reply.ack_timeout_seconds, Some(30));
        assert_eq!(send_wait_reply.notify_if_unread_after_seconds, Some(120));

        let send_alert_off: SendMessageParams = serde_json::from_value(json!({
            "to_session": "peer",
            "body": "fire and forget",
            "notify_if_unread_after_seconds": 0,
        }))
        .unwrap();
        assert_eq!(send_alert_off.notify_if_unread_after_seconds, Some(0));

        let send_null_lease: SendMessageParams = serde_json::from_value(json!({
            "to_session": "peer",
            "body": "hello",
            "require_ack": null,
            "ack_timeout_seconds": null,
            "notify_if_unread_after_seconds": null,
        }))
        .unwrap();
        assert_eq!(send_null_lease.require_ack, None);
        assert_eq!(send_null_lease.ack_timeout_seconds, None);
        assert_eq!(send_null_lease.notify_if_unread_after_seconds, None);

        let revoke_min: RevokeMessageParams = serde_json::from_value(json!({
            "message_id": 42,
        }))
        .unwrap();
        assert_eq!(revoke_min.message_id, 42);
        assert_eq!(revoke_min.from_session, None);

        let list_empty: ListSessionsParams = serde_json::from_value(json!({})).unwrap();
        assert_eq!(list_empty.ttl_seconds, None);

        let ack_min: AckMessageParams = serde_json::from_value(json!({
            "message_id": 17,
            "status": "accepted",
        }))
        .unwrap();
        assert_eq!(ack_min.message_id, 17);
        assert_eq!(ack_min.status, AckStatus::Accepted);
        assert_eq!(ack_min.note, None);
        assert_eq!(ack_min.session_id, None);
        assert_eq!(ack_min.session_secret, None);

        let ack_full: AckMessageParams = serde_json::from_value(json!({
            "message_id": 18,
            "status": "failed",
            "note": "compile failed",
            "session_id": "agnes",
            "session_secret": "sec-agnes",
        }))
        .unwrap();
        assert_eq!(ack_full.status, AckStatus::Failed);
        assert_eq!(ack_full.note.as_deref(), Some("compile failed"));
        assert!(
            serde_json::from_value::<AckMessageParams>(json!({
                "message_id": 18,
                "status": "unacked",
            }))
            .is_err()
        );
    }

    #[test]
    fn query_params_wire_deserialization_covers_all_views_filters_and_errors() {
        // Default empty object produces Query::default() (sessions view, include_body=true).
        let empty: QueryParams = serde_json::from_value(json!({})).unwrap();
        assert_eq!(empty.try_into_query().unwrap(), Query::default());

        // Null optional and array fields deserialize cleanly.
        let nulls: QueryParams = serde_json::from_value(json!({
            "view": null,
            "vendor": null,
            "mode": null,
            "status": null,
            "state": null,
            "ack_state": null,
            "limit": null,
            "include_body": null,
        }))
        .unwrap();
        assert_eq!(nulls.try_into_query().unwrap(), Query::default());

        // Sessions view with globs, facets, ttl_seconds, and sort.
        let sessions_params: QueryParams = serde_json::from_value(json!({
            "view": "sessions",
            "session_id": "worker-*",
            "conversation_id": "conv-*",
            "vendor": ["codex", "claude-code"],
            "workspace": "*/agentelegraph",
            "mode": ["listen", "on-demand"],
            "status": ["listening", "stale"],
            "exclude_self": true,
            "exclude_sessions": ["worker-0"],
            "ttl_seconds": 120,
            "last_seen_within_seconds": 60,
            "sort": "last_seen_desc",
            "limit": 25,
        }))
        .unwrap();
        let sessions_query = sessions_params.try_into_query().unwrap();
        assert_eq!(sessions_query.view, QueryView::Sessions);
        assert_eq!(sessions_query.sort, Some(QuerySort::LastSeenDesc));
        assert_eq!(sessions_query.limit, Some(25));
        assert!(sessions_query.messages.is_none());
        let sel = sessions_query.sessions.unwrap();
        assert_eq!(sel.session_id.as_deref(), Some("worker-*"));
        assert_eq!(sel.conversation_id.as_deref(), Some("conv-*"));

        // Conversation ID alone constructs a SessionSelector; whitespace collapses to None.
        let conv_only: QueryParams = serde_json::from_value(json!({
            "conversation_id": "  conv-exact  ",
        }))
        .unwrap();
        assert_eq!(
            conv_only
                .try_into_query()
                .unwrap()
                .sessions
                .unwrap()
                .conversation_id
                .as_deref(),
            Some("conv-exact")
        );
        let conv_blank: QueryParams = serde_json::from_value(json!({
            "conversation_id": "   ",
        }))
        .unwrap();
        assert_eq!(conv_blank.try_into_query().unwrap().sessions, None);
        assert_eq!(sel.vendor.len(), 2);
        assert_eq!(sel.workspace.as_deref(), Some("*/agentelegraph"));
        assert_eq!(sel.mode, vec![RegisterMode::Listen, RegisterMode::OnDemand]);
        assert_eq!(
            sel.status,
            vec![RecipientStatus::Listening, RecipientStatus::Stale]
        );
        assert_eq!(sel.exclude_self, Some(true));
        assert_eq!(sel.exclude_sessions, vec!["worker-0"]);
        assert_eq!(sel.ttl_seconds, Some(120));
        assert_eq!(sel.last_seen_within_seconds, Some(60));

        // Messages view with globs, delivery/ack facets, time/age bounds, and include_body=false.
        let messages_params: QueryParams = serde_json::from_value(json!({
            "view": "messages",
            "from_session": "coord*",
            "to_session": "worker-*",
            "thread_id": "plan-*",
            "state": ["pending", "delivered"],
            "sender_status": ["listening"],
            "recipient_status": ["idle", "stale"],
            "ack_state": ["unacked", "started"],
            "ack_expired": true,
            "min_age_seconds": 10,
            "max_age_seconds": 300,
            "created_after_ms": 1_000,
            "created_before_ms": 5_000,
            "delivered_after_ms": 2_000,
            "delivered_before_ms": 4_000,
            "ttl_seconds": 90,
            "sort": "age_desc",
            "limit": 50,
            "include_body": false,
        }))
        .unwrap();
        let messages_query = messages_params.try_into_query().unwrap();
        assert_eq!(messages_query.view, QueryView::Messages);
        assert!(!messages_query.include_body);
        assert!(!messages_query.effective_include_body());
        assert_eq!(messages_query.sort, Some(QuerySort::AgeDesc));
        assert_eq!(messages_query.limit, Some(50));
        assert_eq!(
            messages_query.sessions.as_ref().and_then(|s| s.ttl_seconds),
            Some(90)
        );
        let msg_filter = messages_query.messages.unwrap();
        assert_eq!(msg_filter.from_session.as_deref(), Some("coord*"));
        assert_eq!(msg_filter.to_session.as_deref(), Some("worker-*"));
        assert_eq!(msg_filter.thread_id.as_deref(), Some("plan-*"));
        assert_eq!(
            msg_filter.state,
            vec![DeliveryState::Pending, DeliveryState::Delivered]
        );
        assert_eq!(msg_filter.sender_status, vec![RecipientStatus::Listening]);
        assert_eq!(
            msg_filter.recipient_status,
            vec![RecipientStatus::Idle, RecipientStatus::Stale]
        );
        assert_eq!(
            msg_filter.ack_state,
            vec![AckState::Unacked, AckState::Started]
        );
        assert_eq!(msg_filter.ack_expired, Some(true));
        assert_eq!(msg_filter.min_age_seconds, Some(10));
        assert_eq!(msg_filter.max_age_seconds, Some(300));
        assert_eq!(
            msg_filter.created_after_ms,
            Some(TimestampMs::new(1_000).unwrap())
        );
        assert_eq!(
            msg_filter.created_before_ms,
            Some(TimestampMs::new(5_000).unwrap())
        );

        // Threads view.
        let threads_params: QueryParams = serde_json::from_value(json!({
            "view": "threads",
            "thread_id": "plan-04",
            "sort": "last_seen_desc",
        }))
        .unwrap();
        let threads_query = threads_params.try_into_query().unwrap();
        assert_eq!(threads_query.view, QueryView::Threads);
        assert_eq!(
            threads_query
                .messages
                .as_ref()
                .and_then(|m| m.thread_id.as_deref()),
            Some("plan-04")
        );

        // Summary view across all group_by variants.
        for (raw, expected) in [
            ("unread_by_sender", SummaryGroupBy::UnreadBySender),
            ("unread_by_recipient", SummaryGroupBy::UnreadByRecipient),
            ("counts_by_state", SummaryGroupBy::CountsByState),
            ("counts_by_vendor", SummaryGroupBy::CountsByVendor),
        ] {
            let summary_params: QueryParams = serde_json::from_value(json!({
                "view": "summary",
                "group_by": raw,
            }))
            .unwrap();
            let summary_query = summary_params.try_into_query().unwrap();
            assert_eq!(summary_query.view, QueryView::Summary);
            assert_eq!(summary_query.group_by, Some(expected));
        }

        // Typed validation errors on invalid enum strings and malformed bounds.
        assert!(matches!(
            serde_json::from_value::<QueryParams>(json!({ "view": "bogus" }))
                .unwrap()
                .try_into_query(),
            Err(QueryParamsError::InvalidView { .. })
        ));
        assert!(matches!(
            serde_json::from_value::<QueryParams>(json!({ "status": ["offline"] }))
                .unwrap()
                .try_into_query(),
            Err(QueryParamsError::InvalidRecipientStatus { .. })
        ));
        assert!(matches!(
            serde_json::from_value::<QueryParams>(json!({
                "view": "summary",
                "group_by": "by_moon_phase"
            }))
            .unwrap()
            .try_into_query(),
            Err(QueryParamsError::InvalidGroupBy { .. })
        ));
        assert!(matches!(
            serde_json::from_value::<QueryParams>(json!({ "sort": "random" }))
                .unwrap()
                .try_into_query(),
            Err(QueryParamsError::InvalidSort { .. })
        ));
        assert!(matches!(
            serde_json::from_value::<QueryParams>(json!({ "state": ["queued"] }))
                .unwrap()
                .try_into_query(),
            Err(QueryParamsError::Domain(
                DomainError::InvalidDeliveryState { .. }
            ))
        ));
        assert!(matches!(
            serde_json::from_value::<QueryParams>(json!({ "ack_state": ["done"] }))
                .unwrap()
                .try_into_query(),
            Err(QueryParamsError::Domain(
                DomainError::InvalidAckState { .. }
            ))
        ));
        assert!(matches!(
            serde_json::from_value::<QueryParams>(json!({ "mode": ["passive"] }))
                .unwrap()
                .try_into_query(),
            Err(QueryParamsError::Domain(
                DomainError::InvalidRegisterMode { .. }
            ))
        ));
        assert!(matches!(
            serde_json::from_value::<QueryParams>(json!({
                "view": "messages",
                "min_age_seconds": 60,
                "max_age_seconds": 30,
            }))
            .unwrap()
            .try_into_query(),
            Err(QueryParamsError::Domain(
                DomainError::InvalidQueryAgeBounds { .. }
            ))
        ));
        assert!(matches!(
            serde_json::from_value::<QueryParams>(json!({
                "view": "messages",
                "created_after_ms": -5,
            }))
            .unwrap()
            .try_into_query(),
            Err(QueryParamsError::Domain(
                DomainError::InvalidTimestamp { .. }
            ))
        ));
        assert!(matches!(
            serde_json::from_value::<QueryParams>(json!({
                "view": "sessions",
                "group_by": "counts_by_state",
            }))
            .unwrap()
            .try_into_query(),
            Err(QueryParamsError::Domain(
                DomainError::InvalidQueryGroupBy { .. }
            ))
        ));
        assert!(matches!(
            serde_json::from_value::<QueryParams>(json!({ "limit": 0 }))
                .unwrap()
                .try_into_query(),
            Err(QueryParamsError::Domain(
                DomainError::InvalidQueryLimit { .. }
            ))
        ));
    }

    #[test]
    fn command_envelope_flattens_query_response_and_omits_empty_awareness() {
        let bare = CommandEnvelope::with_awareness(
            QueryResponse::Summary(vec![SummaryBucket {
                key: "pending".to_owned(),
                count: 2,
            }]),
            Some(CallerAwareness::default()),
        );
        let bare_json = serde_json::to_value(&bare).unwrap();
        assert_eq!(bare_json["view"], "summary");
        assert_eq!(
            bare_json["items"],
            json!([{ "key": "pending", "count": 2 }])
        );
        assert!(bare_json.get("caller_awareness").is_none());

        let with_awareness = CommandEnvelope::with_awareness(
            QueryResponse::Sessions(Vec::new()),
            Some(CallerAwareness {
                pending_outbound: vec![PendingOutboundSummary {
                    message_id: MessageId::new(7).unwrap(),
                    to_session: SessionId::parse("peer-b").unwrap(),
                    thread_id: Some("plan-04".to_owned()),
                    age_seconds: 12,
                    recipient_status: RecipientStatus::Idle,
                    unread_alert_in_seconds: None,
                }],
                pending_outbound_total: 1,
                pending_inbound_count: 3,
            }),
        );
        let aware_json = serde_json::to_value(&with_awareness).unwrap();
        assert_eq!(aware_json["view"], "sessions");
        assert_eq!(aware_json["items"], json!([]));
        assert_eq!(aware_json["caller_awareness"]["pending_outbound_total"], 1);
        assert_eq!(aware_json["caller_awareness"]["pending_inbound_count"], 3);
    }

    #[test]
    fn serialized_tool_catalog_stays_within_compact_byte_caps() {
        let tools = tool_definitions(&shipped_display_format());
        let sizes: BTreeMap<&str, usize> = tools
            .iter()
            .map(|tool| {
                (
                    tool.name.as_ref(),
                    serde_json::to_string(tool).unwrap().len(),
                )
            })
            .collect();
        let total: usize = sizes.values().sum();
        let serialized_catalog = serde_json::to_string(&tools).unwrap().len();

        assert!(
            sizes["register"] <= 715,
            "register={} all={sizes:?} total={total}",
            sizes["register"]
        );
        assert!(
            sizes["query"] <= 1_170,
            "query={} all={sizes:?} total={total}",
            sizes["query"]
        );
        assert!(
            sizes["send"] <= 1_280,
            "send={} all={sizes:?} total={total}",
            sizes["send"]
        );
        assert!(
            sizes["revoke"] <= 360,
            "revoke={} all={sizes:?} total={total}",
            sizes["revoke"]
        );
        assert!(
            sizes["wait"] <= 540,
            "wait={} all={sizes:?} total={total}",
            sizes["wait"]
        );
        assert!(
            sizes["ack"] <= 480,
            "ack={} all={sizes:?} total={total}",
            sizes["ack"]
        );
        assert!(
            total <= 4_500 && serialized_catalog <= 4_500,
            "catalog must stay <= 4500B: serialized_catalog={serialized_catalog} total={total} all={sizes:?}"
        );
    }

    #[test]
    fn tool_catalog_matches_golden_json_snapshot() {
        let tools = tool_definitions(&shipped_display_format());
        insta::with_settings!({ sort_maps => true }, {
            insta::assert_json_snapshot!("mcp_tool_catalog", tools);
        });
    }

    #[test]
    fn tool_descriptions_reflect_custom_display_prefixes_and_quoted_summaries() {
        let display = DisplayFormat {
            register_prefix: "REG >".to_owned(),
            inbound_prefix: "IN <".to_owned(),
            outbound_prefix: "OUT >".to_owned(),
            sessions_prefix: "LIST >".to_owned(),
            ..shipped_display_format()
        };
        let tools = tool_definitions(&display);
        let by_name: BTreeMap<&str, &str> = tools
            .iter()
            .map(|t| (t.name.as_ref(), t.description.as_deref().unwrap()))
            .collect();

        assert!(by_name["register"].contains(
            "REG > agentelegraph: Registering \"<session_id>\" (mode=\"<mode>\", vendor=\"<vendor>\")"
        ));
        assert!(by_name["query"].contains("LIST > agentelegraph: Querying \"<view>\""));
        assert!(
            by_name["send"].contains(
                "OUT > agentelegraph: Sending to \"<to_session>\" (thread=\"<thread_id>\")"
            )
        );
        assert!(by_name["revoke"].contains("agentelegraph: Revoking message \"<message_id>\""));
        assert!(by_name["wait"].contains("REG > agentelegraph: Listening as \"<session_id>\""));
        assert!(
            by_name["wait"].contains("IN < agentelegraph: Checking inbox for \"<session_id>\"")
        );
        assert!(
            by_name["ack"]
                .contains("agentelegraph: Acknowledging message \"<message_id>\" (\"<status>\")")
        );
    }
}
