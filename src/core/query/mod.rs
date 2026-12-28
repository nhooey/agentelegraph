//! Pure-`std` uniform query algebraic data types, validation, evaluation contexts, and session
//! selector predicate shared across CLI, HTTP, MCP, pure `BrokerState`, and SQLite storage.

mod context;
mod envelope;
#[cfg(test)]
mod tests;

pub use self::context::{
    CallerAwarenessOrder, CallerAwarenessRequest, RawCallerAwareness, RawPendingOutbound,
    StorageQueryContext, age_cutoff_ms, max_age_cutoff_ms,
};
pub use self::envelope::{
    CallerAwareness, CommandEnvelope, PendingOutboundSummary, ResolvedOutboundState,
    ResolvedOutboundSummary,
};

use std::collections::BTreeMap;
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::core::filter::glob_match;
use crate::core::model::{
    AckState, ClientVendor, DeliveryState, DomainError, IdempotencyKey, MessageId, MessageRecord,
    PeerSummary, RecipientStatus, RegisterMode, SessionId, TimestampMs, elapsed_ms_since,
};

/// Default maximum number of rows returned when `Query::limit` is omitted.
pub const DEFAULT_QUERY_LIMIT: usize = 100;

/// Hard upper bound on rows returned by a single query.
pub const MAX_QUERY_LIMIT: usize = 1_000;

/// Maximum byte length of a single exact or glob filter pattern in a [`Query`].
pub const MAX_QUERY_PATTERN_BYTES: usize = 1_024;

/// Maximum number of items allowed in a single array facet of a [`Query`].
pub const MAX_QUERY_FACET_ITEMS: usize = 128;

fn validate_query_pattern(field: &'static str, value: &str) -> Result<(), DomainError> {
    if value.contains('\0') {
        return Err(DomainError::InvalidQueryFilter {
            field,
            reason: "must not contain NUL bytes".to_owned(),
        });
    }
    if value.len() > MAX_QUERY_PATTERN_BYTES {
        return Err(DomainError::InvalidQueryFilter {
            field,
            reason: format!(
                "length ({} bytes) exceeds maximum allowed ({MAX_QUERY_PATTERN_BYTES} bytes)",
                value.len()
            ),
        });
    }
    Ok(())
}

fn validate_query_facet_len(field: &'static str, len: usize) -> Result<(), DomainError> {
    if len > MAX_QUERY_FACET_ITEMS {
        return Err(DomainError::InvalidQueryFilter {
            field,
            reason: format!(
                "contains {len} items, exceeding maximum allowed ({MAX_QUERY_FACET_ITEMS})"
            ),
        });
    }
    Ok(())
}

/// Returns `true` when `timestamp` is at most `window_seconds` behind `now` (inclusive).
#[must_use]
pub fn is_within_seconds(timestamp: TimestampMs, now: TimestampMs, window_seconds: u64) -> bool {
    elapsed_ms_since(now, timestamp) <= window_seconds.saturating_mul(1_000)
}

/// Returns `true` when `to_session` on a message row denotes a remote `session@node` target
/// with no local `sessions` record, meaning local liveness (`Listening`/`Idle`/`Stale`) does
/// not apply and `recipient_status` must be omitted (`None`).
#[must_use]
pub fn is_remote_recipient_session(
    to_session: &SessionId,
    delivery_state: DeliveryState,
    has_local_session: bool,
) -> bool {
    !has_local_session
        && (delivery_state == DeliveryState::QueuedForPeer || to_session.as_str().contains('@'))
}

/// Returns `true` when `from_session` on a federated message row denotes a remote
/// `session@node` sender with no local `sessions` record, meaning local liveness does not
/// apply and `sender_status` must be omitted (`None`).
#[must_use]
pub fn is_remote_sender_session(
    from_session: &SessionId,
    has_origin_node: bool,
    has_local_session: bool,
) -> bool {
    !has_local_session && has_origin_node && from_session.as_str().contains('@')
}

/// Target projection view for a uniform [`Query`].
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum QueryView {
    #[default]
    Sessions,
    Messages,
    Threads,
    Summary,
}

impl QueryView {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sessions => "sessions",
            Self::Messages => "messages",
            Self::Threads => "threads",
            Self::Summary => "summary",
        }
    }

    /// Parses a canonical query view label (`"sessions"`, `"messages"`, `"threads"`, or `"summary"`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "sessions" => Some(Self::Sessions),
            "messages" => Some(Self::Messages),
            "threads" => Some(Self::Threads),
            "summary" => Some(Self::Summary),
            _ => None,
        }
    }
}

impl fmt::Display for QueryView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Programmatic, typed faceted selector for querying sessions and targeting `send` recipients.
///
/// All specified facets are AND-ed; array facets (`vendor`, `mode`, `status`) are OR-ed
/// within each facet and match all values when empty (except `status`, where empty matches
/// any non-stale session and `RecipientStatus::Stale` must be requested explicitly).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionSelector {
    /// Exact session ID or case-sensitive glob pattern (`*` matches 0+ chars, `?` matches 1 char).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Exact harness conversation ID or case-sensitive glob pattern (`*` / `?`; never matches `None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// Match sessions whose vendor is in this list (empty matches any vendor).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vendor: Vec<ClientVendor>,
    /// Exact workspace or case-sensitive glob pattern (`*` / `?`, e.g. `"*/agentelegraph"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// Match sessions whose registration mode is in this list (empty matches any mode).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mode: Vec<RegisterMode>,
    /// Match sessions whose live liveness status is in this list (`"listening"`, `"idle"`, `"stale"`; empty matches any non-stale status).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub status: Vec<RecipientStatus>,
    /// Whether to exclude the caller's own session (defaults to `false` on queries and `true` on `send`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude_self: Option<bool>,
    /// Explicit session IDs to exclude from the result.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_sessions: Vec<String>,
    /// Optional override for the session liveness window in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u64>,
    /// Match only sessions seen within the last `N` seconds relative to evaluation time (inclusive).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_within_seconds: Option<u64>,
}

impl SessionSelector {
    /// Rejects NUL bytes, oversized glob patterns, and oversized facet arrays with typed
    /// [`DomainError`] variants (mapped to HTTP `400 Bad Request`).
    pub fn validate(&self) -> Result<(), DomainError> {
        for (field, pattern) in [
            ("sessions.session_id", self.session_id.as_deref()),
            ("sessions.conversation_id", self.conversation_id.as_deref()),
            ("sessions.workspace", self.workspace.as_deref()),
        ] {
            if let Some(value) = pattern {
                validate_query_pattern(field, value)?;
            }
        }
        for (field, len) in [
            ("sessions.vendor", self.vendor.len()),
            ("sessions.mode", self.mode.len()),
            ("sessions.status", self.status.len()),
            ("sessions.exclude_sessions", self.exclude_sessions.len()),
        ] {
            validate_query_facet_len(field, len)?;
        }
        for vendor in &self.vendor {
            validate_query_pattern("sessions.vendor", vendor.as_label())?;
        }
        for excluded in &self.exclude_sessions {
            validate_query_pattern("sessions.exclude_sessions", excluded)?;
        }
        Ok(())
    }

    /// Returns `true` when this selector explicitly asks to include `RecipientStatus::Stale` sessions.
    #[must_use]
    pub fn includes_stale(&self) -> bool {
        self.status.contains(&RecipientStatus::Stale)
    }

    /// Resolves whether the caller's own session should be excluded given the call-site default.
    #[must_use]
    pub fn effective_exclude_self(&self, default_exclude_self: bool) -> bool {
        self.exclude_self.unwrap_or(default_exclude_self)
    }

    #[allow(clippy::too_many_arguments)]
    fn matches_fields(
        &self,
        session_id: &SessionId,
        conversation_id: Option<&str>,
        vendor: &ClientVendor,
        workspace: &str,
        mode: RegisterMode,
        status: RecipientStatus,
        last_seen_at: TimestampMs,
        now: Option<TimestampMs>,
        caller_session: Option<&SessionId>,
        default_exclude_self: bool,
    ) -> bool {
        if self.effective_exclude_self(default_exclude_self)
            && caller_session.is_some_and(|caller| *caller == *session_id)
        {
            return false;
        }

        if self
            .exclude_sessions
            .iter()
            .any(|excluded| excluded.trim() == session_id.as_str())
        {
            return false;
        }

        if let Some(pattern) = self.session_id.as_deref()
            && !glob_match(pattern, session_id.as_str())
        {
            return false;
        }

        if let Some(pattern) = self.conversation_id.as_deref()
            && !conversation_id.is_some_and(|id| glob_match(pattern, id))
        {
            return false;
        }

        if !self.vendor.is_empty()
            && !self
                .vendor
                .iter()
                .any(|candidate| candidate.as_label() == vendor.as_label())
        {
            return false;
        }

        if let Some(pattern) = self.workspace.as_deref()
            && !glob_match(pattern, workspace)
        {
            return false;
        }

        if !self.mode.is_empty() && !self.mode.contains(&mode) {
            return false;
        }

        if self.status.is_empty() {
            if status == RecipientStatus::Stale {
                return false;
            }
        } else if !self.status.contains(&status) {
            return false;
        }

        if let (Some(window_secs), Some(now)) = (self.last_seen_within_seconds, now)
            && !is_within_seconds(last_seen_at, now, window_secs)
        {
            return false;
        }

        true
    }

    /// Evaluates whether `peer` with live `status` matches every non-time facet in this selector.
    ///
    /// Prefer [`Self::matches_at`] when an evaluation timestamp `now` is available so
    /// `last_seen_within_seconds` is also enforced.
    #[must_use]
    pub fn matches(
        &self,
        peer: &PeerSummary,
        status: RecipientStatus,
        caller_session: Option<&SessionId>,
        default_exclude_self: bool,
    ) -> bool {
        self.matches_fields(
            &peer.session_id,
            peer.conversation_id.as_deref(),
            &peer.vendor,
            &peer.workspace,
            peer.mode,
            status,
            peer.last_seen_at,
            None,
            caller_session,
            default_exclude_self,
        )
    }

    /// Evaluates whether `peer` with live `status` at `now` matches every facet in this selector,
    /// including `last_seen_within_seconds`.
    #[must_use]
    pub fn matches_at(
        &self,
        peer: &PeerSummary,
        status: RecipientStatus,
        now: TimestampMs,
        caller_session: Option<&SessionId>,
        default_exclude_self: bool,
    ) -> bool {
        self.matches_fields(
            &peer.session_id,
            peer.conversation_id.as_deref(),
            &peer.vendor,
            &peer.workspace,
            peer.mode,
            status,
            peer.last_seen_at,
            Some(now),
            caller_session,
            default_exclude_self,
        )
    }

    /// Evaluates whether a pre-classified [`SessionQueryRow`] matches every facet in this selector.
    #[must_use]
    pub fn matches_row(
        &self,
        row: &SessionQueryRow,
        now: Option<TimestampMs>,
        caller_session: Option<&SessionId>,
        default_exclude_self: bool,
    ) -> bool {
        self.matches_fields(
            &row.session_id,
            row.conversation_id.as_deref(),
            &row.vendor,
            &row.workspace,
            row.mode,
            row.status,
            row.last_seen_at,
            now,
            caller_session,
            default_exclude_self,
        )
    }
}

/// Programmatic, typed faceted filter for messages, threads, and message summaries.
///
/// All specified facets are AND-ed; array facets (`state`, `sender_status`, `recipient_status`,
/// `ack_state`) are OR-ed within each facet and match all values when empty.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MessageFilter {
    /// Exact sender session ID or case-sensitive `*`/`?` glob pattern.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_session: Option<String>,
    /// Exact recipient session ID or case-sensitive `*`/`?` glob pattern.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_session: Option<String>,
    /// Match messages where either `from_session` or `to_session` matches this session ID or `*`/`?` glob.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<String>,
    /// Exact thread ID or case-sensitive `*`/`?` glob pattern (never matches unthreaded messages).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// Exclusive lower bound on message ID (`id > since_id`) for forward cursor pagination.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_id: Option<MessageId>,
    /// Match messages whose delivery state is in this list (empty matches any state).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub state: Vec<DeliveryState>,
    /// Inclusive lower bound on `created_at` (Unix milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_after_ms: Option<TimestampMs>,
    /// Inclusive upper bound on `created_at` (Unix milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_before_ms: Option<TimestampMs>,
    /// Inclusive lower bound on `delivered_at` (Unix milliseconds; excludes undelivered messages).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_after_ms: Option<TimestampMs>,
    /// Inclusive upper bound on `delivered_at` (Unix milliseconds; excludes undelivered messages).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_before_ms: Option<TimestampMs>,
    /// Inclusive lower bound on message age in whole seconds relative to evaluation time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_age_seconds: Option<u64>,
    /// Inclusive upper bound on message age in whole seconds relative to evaluation time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_age_seconds: Option<u64>,
    /// Match messages whose sender's live liveness status is in this list (empty matches any).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sender_status: Vec<RecipientStatus>,
    /// Match messages whose recipient's live liveness status is in this list (empty matches any).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recipient_status: Vec<RecipientStatus>,
    /// Match messages whose acknowledgment state is in this list (empty matches any).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ack_state: Vec<AckState>,
    /// Match messages by whether their `require_ack` lease has expired at evaluation time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ack_expired: Option<bool>,
}

impl MessageFilter {
    /// Rejects contradictory time-interval or age bounds, NUL bytes, oversized glob patterns,
    /// and oversized facet arrays with typed [`DomainError`] variants.
    pub fn validate(&self) -> Result<(), DomainError> {
        for (field, pattern) in [
            ("messages.from_session", self.from_session.as_deref()),
            ("messages.to_session", self.to_session.as_deref()),
            ("messages.peer", self.peer.as_deref()),
            ("messages.thread_id", self.thread_id.as_deref()),
        ] {
            if let Some(value) = pattern {
                validate_query_pattern(field, value)?;
            }
        }
        for (field, len) in [
            ("messages.state", self.state.len()),
            ("messages.sender_status", self.sender_status.len()),
            ("messages.recipient_status", self.recipient_status.len()),
            ("messages.ack_state", self.ack_state.len()),
        ] {
            validate_query_facet_len(field, len)?;
        }
        if let Some(since_id) = self.since_id {
            MessageId::new(since_id.as_i64())?;
        }
        if let (Some(after_ms), Some(before_ms)) = (self.created_after_ms, self.created_before_ms)
            && after_ms > before_ms
        {
            return Err(DomainError::InvalidQueryTimeBounds {
                field: "created",
                after_ms,
                before_ms,
            });
        }
        if let (Some(after_ms), Some(before_ms)) =
            (self.delivered_after_ms, self.delivered_before_ms)
            && after_ms > before_ms
        {
            return Err(DomainError::InvalidQueryTimeBounds {
                field: "delivered",
                after_ms,
                before_ms,
            });
        }
        if let (Some(min_age_seconds), Some(max_age_seconds)) =
            (self.min_age_seconds, self.max_age_seconds)
            && min_age_seconds > max_age_seconds
        {
            return Err(DomainError::InvalidQueryAgeBounds {
                min_age_seconds,
                max_age_seconds,
            });
        }
        Ok(())
    }
}

/// Grouping dimension for [`QueryView::Summary`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SummaryGroupBy {
    UnreadBySender,
    UnreadByRecipient,
    CountsByState,
    CountsByVendor,
}

impl SummaryGroupBy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnreadBySender => "unread_by_sender",
            Self::UnreadByRecipient => "unread_by_recipient",
            Self::CountsByState => "counts_by_state",
            Self::CountsByVendor => "counts_by_vendor",
        }
    }

    /// Parses a canonical summary grouping label.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "unread_by_sender" => Some(Self::UnreadBySender),
            "unread_by_recipient" => Some(Self::UnreadByRecipient),
            "counts_by_state" => Some(Self::CountsByState),
            "counts_by_vendor" => Some(Self::CountsByVendor),
            _ => None,
        }
    }
}

impl fmt::Display for SummaryGroupBy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Deterministic ordering for query results.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum QuerySort {
    IdAsc,
    CreatedAsc,
    CreatedDesc,
    AgeDesc,
    SessionIdAsc,
    LastSeenDesc,
}

impl QuerySort {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::IdAsc => "id_asc",
            Self::CreatedAsc => "created_asc",
            Self::CreatedDesc => "created_desc",
            Self::AgeDesc => "age_desc",
            Self::SessionIdAsc => "session_id_asc",
            Self::LastSeenDesc => "last_seen_desc",
        }
    }

    /// Parses a canonical query sort order label.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "id_asc" => Some(Self::IdAsc),
            "created_asc" => Some(Self::CreatedAsc),
            "created_desc" => Some(Self::CreatedDesc),
            "age_desc" => Some(Self::AgeDesc),
            "session_id_asc" => Some(Self::SessionIdAsc),
            "last_seen_desc" => Some(Self::LastSeenDesc),
            _ => None,
        }
    }
}

impl fmt::Display for QuerySort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

const fn default_include_body() -> bool {
    true
}

/// Uniform typed read query spanning sessions, messages, threads, and summary aggregations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Query {
    #[serde(default)]
    pub view: QueryView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<SessionSelector>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub messages: Option<MessageFilter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_by: Option<SummaryGroupBy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<QuerySort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// Whether to include message bodies in [`QueryView::Messages`] (defaults to `true`; ignored for other views).
    #[serde(default = "default_include_body")]
    pub include_body: bool,
}

impl Default for Query {
    fn default() -> Self {
        Self {
            view: QueryView::Sessions,
            sessions: None,
            messages: None,
            group_by: None,
            sort: None,
            limit: None,
            include_body: true,
        }
    }
}

impl Query {
    /// Builds a [`QueryView::Sessions`] query with the supplied selector.
    #[must_use]
    pub fn sessions(selector: SessionSelector) -> Self {
        Self {
            view: QueryView::Sessions,
            sessions: Some(selector),
            ..Self::default()
        }
    }

    /// Builds a [`QueryView::Messages`] query with the supplied filter.
    #[must_use]
    pub fn messages(filter: MessageFilter) -> Self {
        Self {
            view: QueryView::Messages,
            messages: Some(filter),
            ..Self::default()
        }
    }

    /// Builds a [`QueryView::Threads`] query with the supplied filter.
    #[must_use]
    pub fn threads(filter: MessageFilter) -> Self {
        Self {
            view: QueryView::Threads,
            messages: Some(filter),
            ..Self::default()
        }
    }

    /// Builds a [`QueryView::Summary`] query grouped by `group_by`.
    #[must_use]
    pub fn summary(group_by: SummaryGroupBy) -> Self {
        Self {
            view: QueryView::Summary,
            group_by: Some(group_by),
            ..Self::default()
        }
    }

    /// Validates query bounds, limit constraints, and view-specific options.
    pub fn validate(&self) -> Result<(), DomainError> {
        if let Some(limit) = self.limit
            && (limit == 0 || limit > MAX_QUERY_LIMIT)
        {
            return Err(DomainError::InvalidQueryLimit {
                limit,
                max_limit: MAX_QUERY_LIMIT,
            });
        }
        if self.group_by.is_some() && self.view != QueryView::Summary {
            return Err(DomainError::InvalidQueryGroupBy {
                view: self.view.as_str(),
            });
        }
        if let Some(selector) = self.sessions.as_ref() {
            selector.validate()?;
        }
        if let Some(filter) = self.messages.as_ref() {
            filter.validate()?;
            if filter.since_id.is_some()
                && self.view == QueryView::Messages
                && let Some(sort) = self.sort
                && sort != QuerySort::IdAsc
            {
                return Err(DomainError::InvalidQuerySort {
                    sort: sort.as_str(),
                    reason: "`since_id` pagination only supports `id_asc` sort order",
                });
            }
        }
        Ok(())
    }

    /// Resolves the effective row limit (`limit` or [`DEFAULT_QUERY_LIMIT`]).
    #[must_use]
    pub fn effective_limit(&self) -> usize {
        self.limit.unwrap_or(DEFAULT_QUERY_LIMIT)
    }

    /// Resolves the effective summary grouping (`group_by` or [`SummaryGroupBy::CountsByState`]).
    #[must_use]
    pub fn effective_group_by(&self) -> SummaryGroupBy {
        self.group_by.unwrap_or(SummaryGroupBy::CountsByState)
    }

    /// Resolves the effective sort order for `self.view`.
    #[must_use]
    pub fn effective_sort(&self) -> QuerySort {
        self.sort.unwrap_or(match self.view {
            QueryView::Sessions => QuerySort::SessionIdAsc,
            QueryView::Messages => {
                if self
                    .messages
                    .as_ref()
                    .is_some_and(|filter| filter.since_id.is_some())
                {
                    QuerySort::IdAsc
                } else {
                    QuerySort::CreatedDesc
                }
            }
            QueryView::Threads => QuerySort::LastSeenDesc,
            QueryView::Summary => QuerySort::CreatedDesc,
        })
    }

    /// Returns `true` only when `view` is [`QueryView::Messages`] and `include_body` is `true`.
    #[must_use]
    pub const fn effective_include_body(&self) -> bool {
        matches!(self.view, QueryView::Messages) && self.include_body
    }
}

/// Session row returned by [`QueryView::Sessions`], enriched with live [`RecipientStatus`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionQueryRow {
    pub session_id: SessionId,
    pub vendor: ClientVendor,
    pub workspace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
    pub supports_claude_channel: bool,
    pub mode: RegisterMode,
    pub status: RecipientStatus,
    pub registered_at: TimestampMs,
    pub last_seen_at: TimestampMs,
    pub unread_count: usize,
}

impl SessionQueryRow {
    /// Projects a [`PeerSummary`] and live [`RecipientStatus`] into a [`SessionQueryRow`].
    #[must_use]
    pub fn from_peer(peer: PeerSummary, status: RecipientStatus) -> Self {
        Self {
            session_id: peer.session_id,
            vendor: peer.vendor,
            workspace: peer.workspace,
            description: peer.description,
            conversation_id: peer.conversation_id,
            metadata: peer.metadata,
            supports_claude_channel: peer.supports_claude_channel,
            mode: peer.mode,
            status,
            registered_at: peer.registered_at,
            last_seen_at: peer.last_seen_at,
            unread_count: peer.unread_count,
        }
    }
}

/// Message row returned by [`QueryView::Messages`], preserving delivery, ack, lease, age, and live
/// peer liveness metadata while honoring `include_body`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MessageQueryRow {
    pub id: MessageId,
    pub from_session: SessionId,
    pub to_session: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<IdempotencyKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
    pub state: DeliveryState,
    pub created_at: TimestampMs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<TimestampMs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<TimestampMs>,
    pub age_seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_status: Option<RecipientStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_status: Option<RecipientStatus>,
    pub ack_state: AckState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ack_updated_at_ms: Option<TimestampMs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ack_note: Option<String>,
    pub require_ack: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ack_timeout_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ack_deadline_at_ms: Option<TimestampMs>,
    pub delivery_attempts: u32,
    pub ack_expired: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread_alert_at: Option<TimestampMs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread_alert_sent_at: Option<TimestampMs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ack_expiry_alert_sent_at: Option<TimestampMs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread_surfaced_at: Option<TimestampMs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread_resolved_notified_at: Option<TimestampMs>,
}

impl MessageQueryRow {
    /// Projects a [`MessageRecord`] at `now` with optional live sender/recipient statuses and
    /// body redaction when `include_body` is `false`.
    #[must_use]
    pub fn from_record(
        msg: &MessageRecord,
        now: TimestampMs,
        sender_status: Option<RecipientStatus>,
        recipient_status: Option<RecipientStatus>,
        include_body: bool,
    ) -> Self {
        let (state, delivered_at, revoked_at) = msg.status.to_parts();
        Self {
            id: msg.id,
            from_session: msg.from_session.clone(),
            to_session: msg.to_session.clone(),
            thread_id: msg.thread_id.clone(),
            idempotency_key: include_body.then(|| msg.idempotency_key.clone()).flatten(),
            body: include_body.then(|| msg.body.clone()),
            metadata: if include_body {
                msg.metadata.clone()
            } else {
                BTreeMap::new()
            },
            state,
            created_at: msg.created_at,
            delivered_at,
            revoked_at,
            age_seconds: elapsed_ms_since(now, msg.created_at) / 1_000,
            sender_status,
            recipient_status,
            ack_state: msg.ack_state,
            ack_updated_at_ms: msg.ack_updated_at_ms,
            ack_note: include_body.then(|| msg.ack_note.clone()).flatten(),
            require_ack: msg.require_ack,
            ack_timeout_seconds: msg.ack_timeout_seconds,
            ack_deadline_at_ms: msg.ack_deadline_at_ms,
            delivery_attempts: msg.delivery_attempts,
            ack_expired: msg.is_ack_expired(now),
            unread_alert_at: msg.unread_alert_at,
            unread_alert_sent_at: msg.unread_alert_sent_at,
            ack_expiry_alert_sent_at: msg.ack_expiry_alert_sent_at,
            unread_surfaced_at: msg.unread_surfaced_at,
            unread_resolved_notified_at: msg.unread_resolved_notified_at,
        }
    }
}

/// Metadata-only per-thread (or unthreaded peer-pair) aggregate returned by [`QueryView::Threads`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadSummaryRow {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    pub participants: Vec<SessionId>,
    pub message_count: usize,
    #[serde(default)]
    pub queued_for_peer_count: usize,
    pub pending_count: usize,
    pub delivered_count: usize,
    pub revoked_count: usize,
    pub ack_expired_count: usize,
    pub latest_message_id: MessageId,
    pub latest_from_session: SessionId,
    pub latest_to_session: SessionId,
    pub latest_state: DeliveryState,
    pub latest_ack_state: AckState,
    pub first_activity_at: TimestampMs,
    pub last_activity_at: TimestampMs,
    pub idle_seconds: u64,
}

/// Aggregated count bucket returned by [`QueryView::Summary`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SummaryBucket {
    pub key: String,
    pub count: usize,
}

/// Typed result payload discriminated by [`QueryView`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "view", content = "items", rename_all = "snake_case")]
pub enum QueryResponse {
    Sessions(Vec<SessionQueryRow>),
    Messages(Vec<MessageQueryRow>),
    Threads(Vec<ThreadSummaryRow>),
    Summary(Vec<SummaryBucket>),
}

impl QueryResponse {
    #[must_use]
    pub const fn view(&self) -> QueryView {
        match self {
            Self::Sessions(_) => QueryView::Sessions,
            Self::Messages(_) => QueryView::Messages,
            Self::Threads(_) => QueryView::Threads,
            Self::Summary(_) => QueryView::Summary,
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::Sessions(rows) => rows.len(),
            Self::Messages(rows) => rows.len(),
            Self::Threads(rows) => rows.len(),
            Self::Summary(buckets) => buckets.len(),
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
