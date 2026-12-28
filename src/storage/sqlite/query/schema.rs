//! Typed `sea-query` schema identifiers and pure SQLite expression helpers.

use std::borrow::Cow;
use std::collections::BTreeSet;

use sea_query::extension::sqlite::SqliteExpr;
use sea_query::{CaseStatement, Condition, Expr, ExprTrait, Func, Iden, SelectStatement};

use crate::core::{AckState, DeliveryState, RecipientStatus, SessionId};
pub(super) use crate::core::{age_cutoff_ms, max_age_cutoff_ms};
use crate::storage::StorageError;

/// SQLite `sessions` table and columns.
#[derive(Debug, Clone, Copy)]
pub(in super::super) enum Sessions {
    Table,
    SessionId,
    Vendor,
    Workspace,
    Description,
    ConversationId,
    MetadataJson,
    SupportsClaudeChannel,
    Mode,
    RegisteredAtMs,
    LastSeenAtMs,
    ExitedAtMs,
}

impl Sessions {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Table => "sessions",
            Self::SessionId => "session_id",
            Self::Vendor => "vendor",
            Self::Workspace => "workspace",
            Self::Description => "description",
            Self::ConversationId => "conversation_id",
            Self::MetadataJson => "metadata_json",
            Self::SupportsClaudeChannel => "supports_claude_channel",
            Self::Mode => "mode",
            Self::RegisteredAtMs => "registered_at_ms",
            Self::LastSeenAtMs => "last_seen_at_ms",
            Self::ExitedAtMs => "exited_at_ms",
        }
    }
}

impl Iden for Sessions {
    fn quoted(&self) -> Cow<'static, str> {
        Cow::Borrowed(self.as_str())
    }

    fn unquoted(&self) -> &str {
        self.as_str()
    }
}

/// SQLite `messages` table and columns.
#[derive(Debug, Clone, Copy)]
pub(in super::super) enum Messages {
    Table,
    Id,
    FromSession,
    ToSession,
    ThreadId,
    IdempotencyKey,
    Body,
    MetadataJson,
    DeliveryState,
    CreatedAtMs,
    DeliveredAtMs,
    RevokedAtMs,
    AckState,
    AckUpdatedAtMs,
    AckNote,
    RequireAck,
    AckTimeoutSeconds,
    AckDeadlineAtMs,
    DeliveryAttempts,
    UnreadAlertAtMs,
    UnreadAlertSentAtMs,
    AckExpiryAlertSentAtMs,
    UnreadSurfacedAtMs,
    UnreadResolvedNotifiedAtMs,
    OriginNode,
    OriginMessageId,
    EnvelopeId,
}

impl Messages {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Table => "messages",
            Self::Id => "id",
            Self::FromSession => "from_session",
            Self::ToSession => "to_session",
            Self::ThreadId => "thread_id",
            Self::IdempotencyKey => "idempotency_key",
            Self::Body => "body",
            Self::MetadataJson => "metadata_json",
            Self::DeliveryState => "delivery_state",
            Self::CreatedAtMs => "created_at_ms",
            Self::DeliveredAtMs => "delivered_at_ms",
            Self::RevokedAtMs => "revoked_at_ms",
            Self::AckState => "ack_state",
            Self::AckUpdatedAtMs => "ack_updated_at_ms",
            Self::AckNote => "ack_note",
            Self::RequireAck => "require_ack",
            Self::AckTimeoutSeconds => "ack_timeout_seconds",
            Self::AckDeadlineAtMs => "ack_deadline_at_ms",
            Self::DeliveryAttempts => "delivery_attempts",
            Self::UnreadAlertAtMs => "unread_alert_at_ms",
            Self::UnreadAlertSentAtMs => "unread_alert_sent_at_ms",
            Self::AckExpiryAlertSentAtMs => "ack_expiry_alert_sent_at_ms",
            Self::UnreadSurfacedAtMs => "unread_surfaced_at_ms",
            Self::UnreadResolvedNotifiedAtMs => "unread_resolved_notified_at_ms",
            Self::OriginNode => "origin_node",
            Self::OriginMessageId => "origin_message_id",
            Self::EnvelopeId => "envelope_id",
        }
    }
}

impl Iden for Messages {
    fn quoted(&self) -> Cow<'static, str> {
        Cow::Borrowed(self.as_str())
    }

    fn unquoted(&self) -> &str {
        self.as_str()
    }
}

/// Short table aliases for joins and correlated subqueries.
#[derive(Debug, Clone, Copy)]
pub(super) enum TableAlias {
    Sessions,
    Messages,
    SenderSessions,
    RecipientSessions,
    UnreadMessages,
}

impl TableAlias {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Sessions => "s",
            Self::Messages => "m",
            Self::SenderSessions => "sf",
            Self::RecipientSessions => "st",
            Self::UnreadMessages => "um",
        }
    }
}

impl Iden for TableAlias {
    fn quoted(&self) -> Cow<'static, str> {
        Cow::Borrowed(self.as_str())
    }

    fn unquoted(&self) -> &str {
        self.as_str()
    }
}

/// Projected column aliases shared across query builders.
#[derive(Debug, Clone, Copy)]
pub(super) enum QueryAlias {
    UnreadCount,
    Status,
    SenderStatus,
    RecipientStatus,
    Key,
    Count,
}

impl QueryAlias {
    const fn as_str(self) -> &'static str {
        match self {
            Self::UnreadCount => "unread_count",
            Self::Status => "status",
            Self::SenderStatus => "sender_status",
            Self::RecipientStatus => "recipient_status",
            Self::Key => "key",
            Self::Count => "count",
        }
    }
}

impl Iden for QueryAlias {
    fn quoted(&self) -> Cow<'static, str> {
        Cow::Borrowed(self.as_str())
    }

    fn unquoted(&self) -> &str {
        self.as_str()
    }
}

/// Returns `true` when `pattern` contains `*` or `?` glob wildcards.
#[must_use]
pub(super) fn pattern_has_wildcards(pattern: &str) -> bool {
    pattern.contains(['*', '?'])
}

/// Escapes `[` as `[[]` so SQLite's `GLOB` treats character-class brackets literally,
/// matching `crate::core::filter::glob_match` (`wildmatch::WildMatch`) semantics.
#[must_use]
pub(super) fn escape_sqlite_glob(pattern: &str) -> String {
    if !pattern.contains('[') {
        return pattern.to_owned();
    }
    let mut escaped = String::with_capacity(pattern.len() + 4);
    for ch in pattern.chars() {
        if ch == '[' {
            escaped.push_str("[[]");
        } else {
            escaped.push(ch);
        }
    }
    escaped
}

/// Matches a text column using exact `=` when `pattern` has no `*`/`?` wildcards (preserving
/// B-tree covering index lookups) and case-sensitive SQLite `GLOB` when wildcards are present.
#[must_use]
pub(super) fn text_match_expr(column: Expr, pattern: &str) -> Expr {
    if pattern_has_wildcards(pattern) {
        column.glob(escape_sqlite_glob(pattern))
    } else {
        column.eq(pattern)
    }
}

/// Appends the canonical 26-column `messages` projection matching [`RawMessageRow::from_row`],
/// redacting `idempotency_key`, `body`, `metadata_json`, and `ack_note` when `!include_body`.
pub(super) fn project_message_columns(
    stmt: &mut SelectStatement,
    alias: TableAlias,
    include_body: bool,
) {
    stmt.columns([
        (alias, Messages::Id),
        (alias, Messages::FromSession),
        (alias, Messages::ToSession),
        (alias, Messages::ThreadId),
    ]);
    if include_body {
        stmt.columns([
            (alias, Messages::IdempotencyKey),
            (alias, Messages::Body),
            (alias, Messages::MetadataJson),
        ]);
    } else {
        stmt.expr(Expr::val(Option::<String>::None))
            .expr(Expr::val(Option::<String>::None))
            .expr(Expr::val("{}"));
    }
    stmt.columns([
        (alias, Messages::DeliveryState),
        (alias, Messages::CreatedAtMs),
        (alias, Messages::DeliveredAtMs),
        (alias, Messages::RevokedAtMs),
        (alias, Messages::AckState),
        (alias, Messages::AckUpdatedAtMs),
    ]);
    if include_body {
        stmt.column((alias, Messages::AckNote));
    } else {
        stmt.expr(Expr::val(Option::<String>::None));
    }
    stmt.columns([
        (alias, Messages::RequireAck),
        (alias, Messages::AckTimeoutSeconds),
        (alias, Messages::AckDeadlineAtMs),
        (alias, Messages::DeliveryAttempts),
        (alias, Messages::UnreadAlertAtMs),
        (alias, Messages::UnreadAlertSentAtMs),
        (alias, Messages::AckExpiryAlertSentAtMs),
        (alias, Messages::UnreadSurfacedAtMs),
        (alias, Messages::UnreadResolvedNotifiedAtMs),
        (alias, Messages::OriginNode),
        (alias, Messages::OriginMessageId),
        (alias, Messages::EnvelopeId),
    ]);
}

/// Collects sorted string slices from an active listener set for parameterized `IN (...)` predicates.
#[must_use]
pub(super) fn listener_ids(active_listeners: &BTreeSet<SessionId>) -> Vec<&str> {
    active_listeners.iter().map(SessionId::as_str).collect()
}

/// Builds a SQLite `CASE` expression classifying a session's live [`RecipientStatus`]
/// (`"listening"`, `"idle"`, or `"stale"`) consistently with `RecipientStatus::classify`
/// and `classify_stored_recipient_status`.
#[must_use]
pub(super) fn session_status_expr(
    session_id_expr: Expr,
    session_alias: TableAlias,
    stale_cutoff_ms: i64,
    active_listeners: &[&str],
    nullable_join: bool,
) -> Expr {
    session_status_expr_with_remote(
        session_id_expr,
        session_alias,
        stale_cutoff_ms,
        active_listeners,
        nullable_join,
        None,
    )
}

fn session_status_expr_with_remote(
    session_id_expr: Expr,
    session_alias: TableAlias,
    stale_cutoff_ms: i64,
    active_listeners: &[&str],
    nullable_join: bool,
    remote_condition: Option<Condition>,
) -> Expr {
    let mut stale_cond = Condition::any()
        .add(Expr::col((session_alias, Sessions::ExitedAtMs)).is_not_null())
        .add(Expr::col((session_alias, Sessions::LastSeenAtMs)).lt(stale_cutoff_ms));
    if nullable_join {
        stale_cond = stale_cond.add(Expr::col((session_alias, Sessions::SessionId)).is_null());
    }

    let mut case_stmt = CaseStatement::new();
    if let Some(remote_cond) = remote_condition {
        case_stmt = case_stmt.case(remote_cond, Expr::val(Option::<String>::None));
    }
    if !active_listeners.is_empty() {
        case_stmt = case_stmt.case(
            session_id_expr.is_in(active_listeners.iter().copied()),
            RecipientStatus::Listening.as_str(),
        );
    }
    case_stmt
        .case(stale_cond, RecipientStatus::Stale.as_str())
        .finally(RecipientStatus::Idle.as_str())
        .into()
}

/// Builds a SQLite `CASE` expression for a message's `sender_status`, returning SQL `NULL`
/// (`None`) for remote `session@node` senders on federated messages (matching
/// [`crate::core::is_remote_sender_session`]) and live local liveness otherwise.
#[must_use]
pub(super) fn message_sender_status_expr(stale_cutoff_ms: i64, active_listeners: &[&str]) -> Expr {
    let remote_cond = Condition::all()
        .add(Expr::col((TableAlias::SenderSessions, Sessions::SessionId)).is_null())
        .add(Expr::col((TableAlias::Messages, Messages::OriginNode)).is_not_null())
        .add(
            Expr::from(Func::cust("instr").args([
                Expr::col((TableAlias::Messages, Messages::FromSession)),
                Expr::val("@"),
            ]))
            .gt(0i64),
        );
    session_status_expr_with_remote(
        Expr::col((TableAlias::Messages, Messages::FromSession)),
        TableAlias::SenderSessions,
        stale_cutoff_ms,
        active_listeners,
        true,
        Some(remote_cond),
    )
}

/// Builds a SQLite `CASE` expression for a message's `recipient_status`, returning SQL `NULL`
/// (`None`) for remote `session@node` / `queued_for_peer` targets absent from local `sessions`
/// (matching [`crate::core::is_remote_recipient_session`]) and live local liveness otherwise.
#[must_use]
pub(super) fn message_recipient_status_expr(
    stale_cutoff_ms: i64,
    active_listeners: &[&str],
) -> Expr {
    let remote_cond = Condition::all()
        .add(Expr::col((TableAlias::RecipientSessions, Sessions::SessionId)).is_null())
        .add(
            Condition::any()
                .add(
                    Expr::col((TableAlias::Messages, Messages::DeliveryState))
                        .eq(DeliveryState::QueuedForPeer.as_str()),
                )
                .add(
                    Expr::from(Func::cust("instr").args([
                        Expr::col((TableAlias::Messages, Messages::ToSession)),
                        Expr::val("@"),
                    ]))
                    .gt(0i64),
                ),
        );
    session_status_expr_with_remote(
        Expr::col((TableAlias::Messages, Messages::ToSession)),
        TableAlias::RecipientSessions,
        stale_cutoff_ms,
        active_listeners,
        true,
        Some(remote_cond),
    )
}

/// Builds a SQLite `=` (single value) or `IN (...)` (multiple values) predicate for a column or expression.
#[must_use]
pub(super) fn eq_or_in_strs(expr: Expr, values: &[&str]) -> Expr {
    match values {
        [single] => expr.eq(*single),
        many => expr.is_in(many.iter().copied()),
    }
}

/// SQLite predicate matching messages whose `require_ack` lease is expired at `now_ms`.
#[must_use]
pub(super) fn ack_expired_condition(msg_alias: TableAlias, now_ms: i64) -> Condition {
    Condition::all()
        .add(Expr::col((msg_alias, Messages::DeliveryState)).eq(DeliveryState::Delivered.as_str()))
        .add(Expr::col((msg_alias, Messages::RequireAck)).eq(1i64))
        .add(
            Expr::col((msg_alias, Messages::AckState))
                .is_not_in([AckState::Finished.as_str(), AckState::Failed.as_str()]),
        )
        .add(Expr::col((msg_alias, Messages::AckDeadlineAtMs)).is_not_null())
        .add(Expr::col((msg_alias, Messages::AckDeadlineAtMs)).lte(now_ms))
}

/// SQLite predicate matching messages whose `require_ack` lease is NOT expired at `now_ms`.
#[must_use]
pub(super) fn ack_not_expired_condition(msg_alias: TableAlias, now_ms: i64) -> Condition {
    Condition::any()
        .add(Expr::col((msg_alias, Messages::DeliveryState)).ne(DeliveryState::Delivered.as_str()))
        .add(Expr::col((msg_alias, Messages::RequireAck)).eq(0i64))
        .add(
            Expr::col((msg_alias, Messages::AckState))
                .is_in([AckState::Finished.as_str(), AckState::Failed.as_str()]),
        )
        .add(Expr::col((msg_alias, Messages::AckDeadlineAtMs)).is_null())
        .add(Expr::col((msg_alias, Messages::AckDeadlineAtMs)).gt(now_ms))
}

/// SQLite scalar `MAX(created_at_ms, COALESCE(delivered_at_ms, 0), ...)` matching `message_activity_at`.
#[must_use]
pub(super) fn message_activity_at_expr(msg_alias: TableAlias) -> Expr {
    Func::cust("MAX")
        .args([
            Expr::col((msg_alias, Messages::CreatedAtMs)),
            Func::coalesce([
                Expr::col((msg_alias, Messages::DeliveredAtMs)),
                Expr::val(0i64),
            ])
            .into(),
            Func::coalesce([
                Expr::col((msg_alias, Messages::RevokedAtMs)),
                Expr::val(0i64),
            ])
            .into(),
            Func::coalesce([
                Expr::col((msg_alias, Messages::AckUpdatedAtMs)),
                Expr::val(0i64),
            ])
            .into(),
        ])
        .into()
}

/// Decodes a SQL-computed `RecipientStatus` label (`"listening"`, `"idle"`, `"stale"`).
pub(super) fn parse_recipient_status(raw: &str) -> Result<RecipientStatus, StorageError> {
    RecipientStatus::parse(raw).map_err(StorageError::Domain)
}

/// Decodes a SQLite `COUNT(*)` / `SUM(...)` integer into `usize`, clamping negative values to `0`.
#[must_use]
pub(super) fn decode_count(raw: i64) -> usize {
    usize::try_from(Ord::max(raw, 0)).unwrap_or(usize::MAX)
}

/// Converts a `usize` query limit to SQLite `u64`.
#[must_use]
pub(super) fn limit_to_u64(limit: usize) -> u64 {
    u64::try_from(limit).unwrap_or(u64::MAX)
}
