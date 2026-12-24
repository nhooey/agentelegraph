//! `QueryView::Threads` SQL builder (`sea-query` CTEs + window functions) and row decoder.

use std::borrow::Cow;
use std::collections::BTreeSet;

use sea_query::{
    Asterisk, BinOper, CaseStatement, CommonTableExpression, Condition, Expr, ExprTrait, Func,
    Iden, JoinType, Order, OverStatement, Query as SeaQuery, SqliteQueryBuilder, WindowStatement,
    WithClause, WithQuery,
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

/// ASCII Unit Separator (`0x1F`) guaranteed absent from every valid `SessionId`.
const PARTICIPANT_SEPARATOR_CODE: i64 = 31;
const PARTICIPANT_SEPARATOR_CHAR: char = '\x1f';

#[derive(Debug, Clone, Copy)]
enum ThreadCte {
    Filtered,
    Grouped,
    Ranked,
}

impl ThreadCte {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Filtered => "filtered",
            Self::Grouped => "grouped",
            Self::Ranked => "ranked",
        }
    }
}

impl Iden for ThreadCte {
    fn quoted(&self) -> Cow<'static, str> {
        Cow::Borrowed(self.as_str())
    }

    fn unquoted(&self) -> &str {
        self.as_str()
    }
}

#[derive(Debug, Clone, Copy)]
enum ThreadCol {
    PeerA,
    PeerB,
    ActivityAtMs,
    IsAckExpired,
    FromSessions,
    ToSessions,
    MessageCount,
    PendingCount,
    DeliveredCount,
    RevokedCount,
    AckExpiredCount,
    FirstActivityAt,
    LastActivityAt,
    LatestMessageId,
    LatestFromSession,
    LatestToSession,
    LatestState,
    LatestAckState,
    RowNum,
}

impl ThreadCol {
    const fn as_str(self) -> &'static str {
        match self {
            Self::PeerA => "peer_a",
            Self::PeerB => "peer_b",
            Self::ActivityAtMs => "activity_at_ms",
            Self::IsAckExpired => "is_ack_expired",
            Self::FromSessions => "from_sessions",
            Self::ToSessions => "to_sessions",
            Self::MessageCount => "message_count",
            Self::PendingCount => "pending_count",
            Self::DeliveredCount => "delivered_count",
            Self::RevokedCount => "revoked_count",
            Self::AckExpiredCount => "ack_expired_count",
            Self::FirstActivityAt => "first_activity_at",
            Self::LastActivityAt => "last_activity_at",
            Self::LatestMessageId => "latest_message_id",
            Self::LatestFromSession => "latest_from_session",
            Self::LatestToSession => "latest_to_session",
            Self::LatestState => "latest_state",
            Self::LatestAckState => "latest_ack_state",
            Self::RowNum => "rn",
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
                Expr::col((ThreadCte::Filtered, Messages::DeliveryState)).eq(state.as_str()),
                1i64,
            )
            .finally(0i64),
    )
    .into()
}

fn group_concat_participants(col: Messages) -> Expr {
    Func::cust("GROUP_CONCAT")
        .args([
            Expr::col((ThreadCte::Filtered, col)),
            Func::cust("CHAR").arg(PARTICIPANT_SEPARATOR_CODE).into(),
        ])
        .into()
}

/// Builds the CTE-based parameterized `WITH ... SELECT` statement for
/// [`crate::core::QueryView::Threads`], grouping named threads by `thread_id` and unthreaded
/// messages by unordered peer-pair `(MIN(from, to), MAX(from, to))`.
#[must_use]
pub(super) fn build_threads_query(query: &Query, ctx: &StorageQueryContext<'_>) -> WithQuery {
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

    let ack_expired_flag: Expr = CaseStatement::new()
        .case(
            ack_expired_condition(TableAlias::Messages, ctx.now.as_i64()),
            1i64,
        )
        .finally(0i64)
        .into();

    let mut filtered_select = SeaQuery::select();
    filtered_select
        .columns([
            (TableAlias::Messages, Messages::Id),
            (TableAlias::Messages, Messages::FromSession),
            (TableAlias::Messages, Messages::ToSession),
            (TableAlias::Messages, Messages::ThreadId),
            (TableAlias::Messages, Messages::DeliveryState),
            (TableAlias::Messages, Messages::AckState),
            (TableAlias::Messages, Messages::CreatedAtMs),
        ])
        .expr_as(peer_a_expr, ThreadCol::PeerA)
        .expr_as(peer_b_expr, ThreadCol::PeerB)
        .expr_as(
            message_activity_at_expr(TableAlias::Messages),
            ThreadCol::ActivityAtMs,
        )
        .expr_as(ack_expired_flag, ThreadCol::IsAckExpired)
        .from_as(Messages::Table, TableAlias::Messages);

    apply_message_session_joins(
        &mut filtered_select,
        !filter.sender_status.is_empty(),
        !filter.recipient_status.is_empty(),
    );
    apply_message_filter(&mut filtered_select, filter, ctx, ttl_seconds);

    let mut grouped_select = SeaQuery::select();
    grouped_select
        .columns([(ThreadCte::Filtered, Messages::ThreadId)])
        .column((ThreadCte::Filtered, ThreadCol::PeerA))
        .column((ThreadCte::Filtered, ThreadCol::PeerB))
        .expr_as(
            group_concat_participants(Messages::FromSession),
            ThreadCol::FromSessions,
        )
        .expr_as(
            group_concat_participants(Messages::ToSession),
            ThreadCol::ToSessions,
        )
        .expr_as(Func::count(Expr::col(Asterisk)), ThreadCol::MessageCount)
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
        .expr_as(
            Func::sum(Expr::col((ThreadCte::Filtered, ThreadCol::IsAckExpired))),
            ThreadCol::AckExpiredCount,
        )
        .expr_as(
            Func::min(Expr::col((ThreadCte::Filtered, Messages::CreatedAtMs))),
            ThreadCol::FirstActivityAt,
        )
        .expr_as(
            Func::max(Expr::col((ThreadCte::Filtered, ThreadCol::ActivityAtMs))),
            ThreadCol::LastActivityAt,
        )
        .from(ThreadCte::Filtered)
        .group_by_col((ThreadCte::Filtered, Messages::ThreadId))
        .group_by_col((ThreadCte::Filtered, ThreadCol::PeerA))
        .group_by_col((ThreadCte::Filtered, ThreadCol::PeerB));

    let rank_window = WindowStatement::partition_by((ThreadCte::Filtered, Messages::ThreadId))
        .partition_by((ThreadCte::Filtered, ThreadCol::PeerA))
        .partition_by((ThreadCte::Filtered, ThreadCol::PeerB))
        .order_by((ThreadCte::Filtered, ThreadCol::ActivityAtMs), Order::Desc)
        .order_by((ThreadCte::Filtered, Messages::Id), Order::Desc)
        .to_owned();

    let mut ranked_select = SeaQuery::select();
    ranked_select
        .column((ThreadCte::Filtered, Messages::ThreadId))
        .column((ThreadCte::Filtered, ThreadCol::PeerA))
        .column((ThreadCte::Filtered, ThreadCol::PeerB))
        .expr_as(
            Expr::col((ThreadCte::Filtered, Messages::Id)),
            ThreadCol::LatestMessageId,
        )
        .expr_as(
            Expr::col((ThreadCte::Filtered, Messages::FromSession)),
            ThreadCol::LatestFromSession,
        )
        .expr_as(
            Expr::col((ThreadCte::Filtered, Messages::ToSession)),
            ThreadCol::LatestToSession,
        )
        .expr_as(
            Expr::col((ThreadCte::Filtered, Messages::DeliveryState)),
            ThreadCol::LatestState,
        )
        .expr_as(
            Expr::col((ThreadCte::Filtered, Messages::AckState)),
            ThreadCol::LatestAckState,
        )
        .expr_window_as(Func::cust("ROW_NUMBER"), rank_window, ThreadCol::RowNum)
        .from(ThreadCte::Filtered);

    let join_cond = Condition::all()
        .add(Expr::col((ThreadCte::Ranked, ThreadCol::RowNum)).eq(1i64))
        .add(Expr::col((ThreadCte::Grouped, Messages::ThreadId)).binary(
            BinOper::Is,
            Expr::col((ThreadCte::Ranked, Messages::ThreadId)),
        ))
        .add(Expr::col((ThreadCte::Grouped, ThreadCol::PeerA)).binary(
            BinOper::Is,
            Expr::col((ThreadCte::Ranked, ThreadCol::PeerA)),
        ))
        .add(Expr::col((ThreadCte::Grouped, ThreadCol::PeerB)).binary(
            BinOper::Is,
            Expr::col((ThreadCte::Ranked, ThreadCol::PeerB)),
        ));

    let mut final_select = SeaQuery::select();
    final_select
        .column((ThreadCte::Grouped, Messages::ThreadId))
        .column((ThreadCte::Grouped, ThreadCol::FromSessions))
        .column((ThreadCte::Grouped, ThreadCol::ToSessions))
        .column((ThreadCte::Grouped, ThreadCol::MessageCount))
        .column((ThreadCte::Grouped, ThreadCol::PendingCount))
        .column((ThreadCte::Grouped, ThreadCol::DeliveredCount))
        .column((ThreadCte::Grouped, ThreadCol::RevokedCount))
        .column((ThreadCte::Grouped, ThreadCol::AckExpiredCount))
        .column((ThreadCte::Ranked, ThreadCol::LatestMessageId))
        .column((ThreadCte::Ranked, ThreadCol::LatestFromSession))
        .column((ThreadCte::Ranked, ThreadCol::LatestToSession))
        .column((ThreadCte::Ranked, ThreadCol::LatestState))
        .column((ThreadCte::Ranked, ThreadCol::LatestAckState))
        .column((ThreadCte::Grouped, ThreadCol::FirstActivityAt))
        .column((ThreadCte::Grouped, ThreadCol::LastActivityAt))
        .from(ThreadCte::Grouped)
        .join(JoinType::InnerJoin, ThreadCte::Ranked, join_cond);

    match query.effective_sort() {
        QuerySort::IdAsc => {
            final_select.order_by((ThreadCte::Ranked, ThreadCol::LatestMessageId), Order::Asc);
        }
        QuerySort::LastSeenDesc => {
            final_select
                .order_by((ThreadCte::Grouped, ThreadCol::LastActivityAt), Order::Desc)
                .order_by((ThreadCte::Ranked, ThreadCol::LatestMessageId), Order::Desc);
        }
        QuerySort::CreatedDesc => {
            final_select
                .order_by(
                    (ThreadCte::Grouped, ThreadCol::FirstActivityAt),
                    Order::Desc,
                )
                .order_by((ThreadCte::Ranked, ThreadCol::LatestMessageId), Order::Desc);
        }
        QuerySort::CreatedAsc | QuerySort::AgeDesc => {
            final_select
                .order_by((ThreadCte::Grouped, ThreadCol::FirstActivityAt), Order::Asc)
                .order_by((ThreadCte::Ranked, ThreadCol::LatestMessageId), Order::Asc);
        }
        QuerySort::SessionIdAsc => {
            final_select
                .order_by_expr(
                    Func::coalesce([
                        Expr::col((ThreadCte::Grouped, Messages::ThreadId)),
                        Expr::col((ThreadCte::Grouped, ThreadCol::PeerA)),
                    ])
                    .into(),
                    Order::Asc,
                )
                .order_by_expr(
                    Func::coalesce([
                        Expr::col((ThreadCte::Grouped, ThreadCol::PeerB)),
                        Expr::val(""),
                    ])
                    .into(),
                    Order::Asc,
                )
                .order_by((ThreadCte::Ranked, ThreadCol::LatestMessageId), Order::Asc);
        }
    }

    final_select.limit(limit_to_u64(query.effective_limit()));

    let with_clause = WithClause::new()
        .cte(
            CommonTableExpression::new()
                .query(filtered_select)
                .table_name(ThreadCte::Filtered)
                .to_owned(),
        )
        .cte(
            CommonTableExpression::new()
                .query(grouped_select)
                .table_name(ThreadCte::Grouped)
                .to_owned(),
        )
        .cte(
            CommonTableExpression::new()
                .query(ranked_select)
                .table_name(ThreadCte::Ranked)
                .to_owned(),
        )
        .to_owned();

    final_select.with(with_clause)
}

struct RawThreadSummaryRow {
    thread_id: Option<String>,
    from_sessions: Option<String>,
    to_sessions: Option<String>,
    message_count: i64,
    pending_count: i64,
    delivered_count: i64,
    revoked_count: i64,
    ack_expired_count: i64,
    latest_message_id: i64,
    latest_from_session: String,
    latest_to_session: String,
    latest_state: String,
    latest_ack_state: String,
    first_activity_at: i64,
    last_activity_at: i64,
}

impl RawThreadSummaryRow {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            thread_id: row.get(0)?,
            from_sessions: row.get(1)?,
            to_sessions: row.get(2)?,
            message_count: row.get(3)?,
            pending_count: row.get(4)?,
            delivered_count: row.get(5)?,
            revoked_count: row.get(6)?,
            ack_expired_count: row.get(7)?,
            latest_message_id: row.get(8)?,
            latest_from_session: row.get(9)?,
            latest_to_session: row.get(10)?,
            latest_state: row.get(11)?,
            latest_ack_state: row.get(12)?,
            first_activity_at: row.get(13)?,
            last_activity_at: row.get(14)?,
        })
    }

    fn into_row(self, now: TimestampMs) -> Result<ThreadSummaryRow, StorageError> {
        let mut unique_participants = BTreeSet::new();
        for packed in [self.from_sessions.as_deref(), self.to_sessions.as_deref()]
            .into_iter()
            .flatten()
        {
            for part in packed.split(PARTICIPANT_SEPARATOR_CHAR) {
                if !part.is_empty() {
                    unique_participants.insert(part);
                }
            }
        }
        let participants = unique_participants
            .into_iter()
            .map(SessionId::parse)
            .collect::<Result<Vec<_>, _>>()?;

        let first_activity_at = TimestampMs::new(self.first_activity_at)?;
        let last_activity_at = TimestampMs::new(self.last_activity_at)?;

        Ok(ThreadSummaryRow {
            thread_id: self.thread_id,
            participants,
            message_count: decode_count(self.message_count),
            pending_count: decode_count(self.pending_count),
            delivered_count: decode_count(self.delivered_count),
            revoked_count: decode_count(self.revoked_count),
            ack_expired_count: decode_count(self.ack_expired_count),
            latest_message_id: MessageId::new(self.latest_message_id)?,
            latest_from_session: SessionId::parse(&self.latest_from_session)?,
            latest_to_session: SessionId::parse(&self.latest_to_session)?,
            latest_state: DeliveryState::parse(&self.latest_state)?,
            latest_ack_state: AckState::parse(&self.latest_ack_state)?,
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
