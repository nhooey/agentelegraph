//! Single-pass `QueryView::Threads` SQL builder (`sea-query` `GROUP BY` + SQLite JSON1)
//! and row decoder.

use std::borrow::Cow;
use std::collections::BTreeSet;

use sea_query::{
    Asterisk, CaseStatement, ColumnRef, Expr, ExprTrait, Func, Iden, Order, Query as SeaQuery,
    SelectStatement, SqliteQueryBuilder,
};
use sea_query_rusqlite::RusqliteBinder;

use crate::core::{
    AckState, DeliveryState, MessageFilter, MessageId, Query, QuerySort, SessionId,
    ThreadSummaryRow, TimestampMs, elapsed_ms_since,
};
use crate::storage::{StorageError, StorageQueryContext};

use super::super::SqliteStore;
use super::messages::{
    apply_message_filter, apply_message_session_joins, effective_message_ttl_seconds,
};
use super::schema::{
    Messages, TableAlias, ack_expired_condition, decode_count, limit_to_u64,
    message_activity_at_expr,
};

#[derive(Debug, Clone, Copy)]
enum ThreadCol {
    PeerA,
    PeerB,
    FromSessions,
    ToSessions,
    MessageCount,
    QueuedForPeerCount,
    PendingCount,
    DeliveredCount,
    RevokedCount,
    AckExpiredCount,
    LatestJson,
    LatestMessageId,
    FirstActivityAt,
    LastActivityAt,
}

impl ThreadCol {
    const fn as_str(self) -> &'static str {
        match self {
            Self::PeerA => "peer_a",
            Self::PeerB => "peer_b",
            Self::FromSessions => "from_sessions",
            Self::ToSessions => "to_sessions",
            Self::MessageCount => "message_count",
            Self::QueuedForPeerCount => "queued_for_peer_count",
            Self::PendingCount => "pending_count",
            Self::DeliveredCount => "delivered_count",
            Self::RevokedCount => "revoked_count",
            Self::AckExpiredCount => "ack_expired_count",
            Self::LatestJson => "latest_json",
            Self::LatestMessageId => "latest_message_id",
            Self::FirstActivityAt => "first_activity_at",
            Self::LastActivityAt => "last_activity_at",
        }
    }
}

impl Iden for ThreadCol {
    fn quoted(&self) -> Cow<'static, str> {
        Cow::Borrowed(self.as_str())
    }

    fn unquoted(&self) -> &str {
        self.as_str()
    }
}

fn state_count_sum(state: DeliveryState) -> Expr {
    Func::sum(
        CaseStatement::new()
            .case(
                Expr::col((TableAlias::Messages, Messages::DeliveryState)).eq(state.as_str()),
                1i64,
            )
            .finally(0i64),
    )
    .into()
}

fn json_group_distinct_sessions(col: Messages) -> Expr {
    Expr::cust_with_expr(
        "json_group_array(DISTINCT ?)",
        Expr::col((TableAlias::Messages, col)),
    )
}

fn zero_padded_i64_expr(expr: Expr) -> Expr {
    Func::cust("printf").args([Expr::val("%020d"), expr]).into()
}

/// Builds a single-pass `GROUP BY` `SELECT` statement for [`crate::core::QueryView::Threads`],
/// grouping named threads by `thread_id` and unthreaded messages by unordered peer-pair
/// `(MIN(from, to), MAX(from, to))`, deduplicating participants with `json_group_array(DISTINCT ...)`,
/// and selecting the latest message deterministically by `(activity_at_ms DESC, id DESC)`.
#[must_use]
pub(super) fn build_threads_query(query: &Query, ctx: &StorageQueryContext<'_>) -> SelectStatement {
    let default_filter = MessageFilter::default();
    let filter = query.messages.as_ref().unwrap_or(&default_filter);
    let ttl_seconds = effective_message_ttl_seconds(query, ctx);

    let peer_a_expr: Expr = CaseStatement::new()
        .case(
            Expr::col((TableAlias::Messages, Messages::ThreadId)).is_null(),
            Func::cust("MIN").args([
                Expr::col((TableAlias::Messages, Messages::FromSession)),
                Expr::col((TableAlias::Messages, Messages::ToSession)),
            ]),
        )
        .finally(Expr::val(Option::<String>::None))
        .into();

    let peer_b_expr: Expr = CaseStatement::new()
        .case(
            Expr::col((TableAlias::Messages, Messages::ThreadId)).is_null(),
            Func::cust("MAX").args([
                Expr::col((TableAlias::Messages, Messages::FromSession)),
                Expr::col((TableAlias::Messages, Messages::ToSession)),
            ]),
        )
        .finally(Expr::val(Option::<String>::None))
        .into();

    let activity_expr = message_activity_at_expr(TableAlias::Messages);
    let ack_expired_sum: Expr = Func::sum(
        CaseStatement::new()
            .case(
                ack_expired_condition(TableAlias::Messages, ctx.now.as_i64()),
                1i64,
            )
            .finally(0i64),
    )
    .into();

    let padded_activity = zero_padded_i64_expr(activity_expr.clone());
    let padded_id = zero_padded_i64_expr(Expr::col((TableAlias::Messages, Messages::Id)));

    // Lexicographical `MAX(json_array(printf('%020d', activity_at), printf('%020d', id), ...))`
    // orders strictly by `(activity_at_ms, id)` across all non-negative 64-bit timestamps and IDs
    // without relying on SQLite's bare-column extension (which is unspecified when `MIN()` and
    // `MAX()` both appear in the same aggregate projection).
    let latest_json_expr: Expr = Func::max(Func::cust("json_array").args([
        padded_activity.clone(),
        padded_id.clone(),
        Expr::col((TableAlias::Messages, Messages::Id)),
        Expr::col((TableAlias::Messages, Messages::FromSession)),
        Expr::col((TableAlias::Messages, Messages::ToSession)),
        Expr::col((TableAlias::Messages, Messages::DeliveryState)),
        Expr::col((TableAlias::Messages, Messages::AckState)),
    ]))
    .into();

    let latest_id_expr: Expr = Func::cust("json_extract")
        .args([
            Func::max(Func::cust("json_array").args([
                padded_activity,
                padded_id,
                Expr::col((TableAlias::Messages, Messages::Id)),
            ]))
            .into(),
            Expr::val("$[2]"),
        ])
        .into();

    let mut stmt = SeaQuery::select();
    stmt.column((TableAlias::Messages, Messages::ThreadId))
        .expr_as(peer_a_expr, ThreadCol::PeerA)
        .expr_as(peer_b_expr, ThreadCol::PeerB)
        .expr_as(
            json_group_distinct_sessions(Messages::FromSession),
            ThreadCol::FromSessions,
        )
        .expr_as(
            json_group_distinct_sessions(Messages::ToSession),
            ThreadCol::ToSessions,
        )
        .expr_as(Func::count(Expr::col(Asterisk)), ThreadCol::MessageCount)
        .expr_as(
            state_count_sum(DeliveryState::QueuedForPeer),
            ThreadCol::QueuedForPeerCount,
        )
        .expr_as(
            state_count_sum(DeliveryState::Pending),
            ThreadCol::PendingCount,
        )
        .expr_as(
            state_count_sum(DeliveryState::Delivered),
            ThreadCol::DeliveredCount,
        )
        .expr_as(
            state_count_sum(DeliveryState::Revoked),
            ThreadCol::RevokedCount,
        )
        .expr_as(ack_expired_sum, ThreadCol::AckExpiredCount)
        .expr_as(latest_json_expr, ThreadCol::LatestJson)
        .expr_as(latest_id_expr, ThreadCol::LatestMessageId)
        .expr_as(
            Func::min(Expr::col((TableAlias::Messages, Messages::CreatedAtMs))),
            ThreadCol::FirstActivityAt,
        )
        .expr_as(Func::max(activity_expr), ThreadCol::LastActivityAt)
        .from_as(Messages::Table, TableAlias::Messages);

    apply_message_session_joins(
        &mut stmt,
        !filter.sender_status.is_empty(),
        !filter.recipient_status.is_empty(),
    );
    apply_message_filter(&mut stmt, filter, ctx, ttl_seconds);

    stmt.group_by_columns([
        ColumnRef::from((TableAlias::Messages, Messages::ThreadId)),
        ColumnRef::from(ThreadCol::PeerA),
        ColumnRef::from(ThreadCol::PeerB),
    ]);

    match query.effective_sort() {
        QuerySort::IdAsc => {
            stmt.order_by(ThreadCol::LatestMessageId, Order::Asc);
        }
        QuerySort::LastSeenDesc => {
            stmt.order_by(ThreadCol::LastActivityAt, Order::Desc)
                .order_by(ThreadCol::LatestMessageId, Order::Desc);
        }
        QuerySort::CreatedDesc => {
            stmt.order_by(ThreadCol::FirstActivityAt, Order::Desc)
                .order_by(ThreadCol::LatestMessageId, Order::Desc);
        }
        QuerySort::CreatedAsc | QuerySort::AgeDesc => {
            stmt.order_by(ThreadCol::FirstActivityAt, Order::Asc)
                .order_by(ThreadCol::LatestMessageId, Order::Asc);
        }
        QuerySort::SessionIdAsc => {
            stmt.order_by_expr(
                Func::coalesce([
                    Expr::col((TableAlias::Messages, Messages::ThreadId)),
                    Expr::col(ThreadCol::PeerA),
                ])
                .into(),
                Order::Asc,
            )
            .order_by_expr(
                Func::coalesce([Expr::col(ThreadCol::PeerB), Expr::val("")]).into(),
                Order::Asc,
            )
            .order_by(ThreadCol::LatestMessageId, Order::Asc);
        }
    }

    stmt.limit(limit_to_u64(query.effective_limit()));
    stmt
}

type PackedLatestMessage = (String, String, i64, String, String, String, String);

struct RawThreadSummaryRow {
    thread_id: Option<String>,
    from_sessions_json: String,
    to_sessions_json: String,
    message_count: i64,
    queued_for_peer_count: i64,
    pending_count: i64,
    delivered_count: i64,
    revoked_count: i64,
    ack_expired_count: i64,
    latest_json: String,
    first_activity_at: i64,
    last_activity_at: i64,
}

impl RawThreadSummaryRow {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            thread_id: row.get(0)?,
            // Columns 1 and 2 are `peer_a` and `peer_b` (used for GROUP BY / SessionIdAsc sort).
            from_sessions_json: row.get(3)?,
            to_sessions_json: row.get(4)?,
            message_count: row.get(5)?,
            queued_for_peer_count: row.get(6)?,
            pending_count: row.get(7)?,
            delivered_count: row.get(8)?,
            revoked_count: row.get(9)?,
            ack_expired_count: row.get(10)?,
            latest_json: row.get(11)?,
            // Column 12 is `latest_message_id` (used for ORDER BY).
            first_activity_at: row.get(13)?,
            last_activity_at: row.get(14)?,
        })
    }

    fn into_row(self, now: TimestampMs) -> Result<ThreadSummaryRow, StorageError> {
        let from_sessions: Vec<String> = serde_json::from_str(&self.from_sessions_json)?;
        let to_sessions: Vec<String> = serde_json::from_str(&self.to_sessions_json)?;
        let mut unique_participants = BTreeSet::new();
        for session in from_sessions.into_iter().chain(to_sessions) {
            if !session.is_empty() {
                unique_participants.insert(session);
            }
        }
        let participants = unique_participants
            .into_iter()
            .map(|id| SessionId::parse(&id))
            .collect::<Result<Vec<_>, _>>()?;

        let (
            _,
            _,
            latest_message_id,
            latest_from_session,
            latest_to_session,
            latest_state,
            latest_ack_state,
        ): PackedLatestMessage = serde_json::from_str(&self.latest_json)?;

        let first_activity_at = TimestampMs::new(self.first_activity_at)?;
        let last_activity_at = TimestampMs::new(self.last_activity_at)?;

        Ok(ThreadSummaryRow {
            thread_id: self.thread_id,
            participants,
            message_count: decode_count(self.message_count),
            queued_for_peer_count: decode_count(self.queued_for_peer_count),
            pending_count: decode_count(self.pending_count),
            delivered_count: decode_count(self.delivered_count),
            revoked_count: decode_count(self.revoked_count),
            ack_expired_count: decode_count(self.ack_expired_count),
            latest_message_id: MessageId::new(latest_message_id)?,
            latest_from_session: SessionId::parse(&latest_from_session)?,
            latest_to_session: SessionId::parse(&latest_to_session)?,
            latest_state: DeliveryState::parse(&latest_state)?,
            latest_ack_state: AckState::parse(&latest_ack_state)?,
            first_activity_at,
            last_activity_at,
            idle_seconds: elapsed_ms_since(now, last_activity_at) / 1_000,
        })
    }
}

impl SqliteStore {
    pub(super) fn query_threads_sql(
        &self,
        query: &Query,
        ctx: &StorageQueryContext<'_>,
    ) -> Result<Vec<ThreadSummaryRow>, StorageError> {
        let stmt = build_threads_query(query, ctx);
        let (sql, values) = stmt.build_rusqlite(SqliteQueryBuilder);
        let mut prepared = self.conn.prepare(&sql)?;
        let mapped = prepared.query_map(&*values.as_params(), RawThreadSummaryRow::from_row)?;
        let raw_rows = mapped.collect::<Result<Vec<_>, _>>()?;
        raw_rows
            .into_iter()
            .map(|raw| raw.into_row(ctx.now))
            .collect()
    }
}
