//! Flat wire parameters and domain translation for the unified `query` MCP tool.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::core::{
    AckState, ClientVendor, DeliveryState, DomainError, MessageFilter, MessageId, Query, QuerySort,
    QueryView, RecipientStatus, RegisterMode, SessionSelector, SummaryGroupBy, TimestampMs,
    normalize_optional_text,
};

use super::deserialize_null_as_default;

/// Typed errors returned when converting wire [`QueryParams`] into a validated [`Query`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum QueryParamsError {
    #[error("invalid query view: \"{value}\" (expected sessions, messages, threads, or summary)")]
    InvalidView { value: String },
    #[error(
        "invalid query group_by: \"{value}\" (expected unread_by_sender, unread_by_recipient, counts_by_state, or counts_by_vendor)"
    )]
    InvalidGroupBy { value: String },
    #[error(
        "invalid query sort: \"{value}\" (expected id_asc, created_asc, created_desc, age_desc, session_id_asc, or last_seen_desc)"
    )]
    InvalidSort { value: String },
    #[error(transparent)]
    Domain(#[from] DomainError),
}

/// Flat wire parameter payload accepted by the `query` MCP tool.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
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
    pub peer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_id: Option<i64>,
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

impl fmt::Debug for QueryParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QueryParams")
            .field("view", &self.view)
            .field("session_id", &self.session_id)
            .field("conversation_id", &self.conversation_id)
            .field("vendor", &self.vendor)
            .field("workspace", &self.workspace)
            .field("mode", &self.mode)
            .field("status", &self.status)
            .field("exclude_self", &self.exclude_self)
            .field("exclude_sessions", &self.exclude_sessions)
            .field("ttl_seconds", &self.ttl_seconds)
            .field("last_seen_within_seconds", &self.last_seen_within_seconds)
            .field("from_session", &self.from_session)
            .field("to_session", &self.to_session)
            .field("peer", &self.peer)
            .field("thread_id", &self.thread_id)
            .field("since_id", &self.since_id)
            .field("state", &self.state)
            .field("sender_status", &self.sender_status)
            .field("recipient_status", &self.recipient_status)
            .field("ack_state", &self.ack_state)
            .field("ack_expired", &self.ack_expired)
            .field("min_age_seconds", &self.min_age_seconds)
            .field("max_age_seconds", &self.max_age_seconds)
            .field("created_after_ms", &self.created_after_ms)
            .field("created_before_ms", &self.created_before_ms)
            .field("delivered_after_ms", &self.delivered_after_ms)
            .field("delivered_before_ms", &self.delivered_before_ms)
            .field("group_by", &self.group_by)
            .field("sort", &self.sort)
            .field("limit", &self.limit)
            .field("include_body", &self.include_body)
            .field("caller_session", &self.caller_session)
            .field(
                "session_secret",
                &self.session_secret.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl QueryParams {
    /// Converts these flat wire query parameters into a validated [`Query`].
    pub fn try_into_query(&self) -> Result<Query, QueryParamsError> {
        let view = match self.view.as_deref() {
            Some(raw) => QueryView::parse(raw).ok_or_else(|| QueryParamsError::InvalidView {
                value: raw.trim().to_owned(),
            })?,
            None => QueryView::Sessions,
        };
        let group_by = self
            .group_by
            .as_deref()
            .map(|raw| {
                SummaryGroupBy::parse(raw).ok_or_else(|| QueryParamsError::InvalidGroupBy {
                    value: raw.trim().to_owned(),
                })
            })
            .transpose()?;
        let sort = self
            .sort
            .as_deref()
            .map(|raw| {
                QuerySort::parse(raw).ok_or_else(|| QueryParamsError::InvalidSort {
                    value: raw.trim().to_owned(),
                })
            })
            .transpose()?;

        let status_targets_sessions = match view {
            QueryView::Sessions => true,
            QueryView::Messages | QueryView::Threads => false,
            QueryView::Summary => matches!(
                group_by.unwrap_or(SummaryGroupBy::CountsByState),
                SummaryGroupBy::CountsByVendor
            ),
        };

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
        let parsed_status: Vec<RecipientStatus> = self
            .status
            .iter()
            .map(|raw| RecipientStatus::parse(raw))
            .collect::<Result<_, _>>()?;
        let session_status = if status_targets_sessions {
            parsed_status.clone()
        } else {
            Vec::new()
        };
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
            || !session_status.is_empty()
            || self.exclude_self.is_some()
            || !exclude_sessions.is_empty()
            || self.ttl_seconds.is_some()
            || self.last_seen_within_seconds.is_some();

        let sessions = has_session_selector.then_some(SessionSelector {
            session_id,
            vendor,
            workspace,
            mode,
            status: session_status,
            exclude_self: self.exclude_self,
            exclude_sessions,
            ttl_seconds: self.ttl_seconds,
            last_seen_within_seconds: self.last_seen_within_seconds,
            conversation_id,
        });

        let from_session = normalize_optional_text(self.from_session.as_deref());
        let to_session = normalize_optional_text(self.to_session.as_deref());
        let peer = normalize_optional_text(self.peer.as_deref());
        let thread_id = normalize_optional_text(self.thread_id.as_deref());
        let since_id = self.since_id.map(MessageId::new).transpose()?;
        let state: Vec<DeliveryState> = self
            .state
            .iter()
            .map(|raw| DeliveryState::parse(raw))
            .collect::<Result<_, _>>()?;
        let sender_status: Vec<RecipientStatus> = self
            .sender_status
            .iter()
            .map(|raw| RecipientStatus::parse(raw))
            .collect::<Result<_, _>>()?;
        let mut recipient_status: Vec<RecipientStatus> = self
            .recipient_status
            .iter()
            .map(|raw| RecipientStatus::parse(raw))
            .collect::<Result<_, _>>()?;
        if !status_targets_sessions {
            for s in parsed_status {
                if !recipient_status.contains(&s) {
                    recipient_status.push(s);
                }
            }
        }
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
            || peer.is_some()
            || thread_id.is_some()
            || since_id.is_some()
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
            peer,
            thread_id,
            since_id,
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
