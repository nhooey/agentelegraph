//! `QueryView::Summary` SQL builder (`sea-query`) across all four [`SummaryGroupBy`] dimensions.

use sea_query::{
    Asterisk, Expr, Func, Order, Query as SeaQuery, SelectStatement, SqliteQueryBuilder,
};
use sea_query_rusqlite::RusqliteBinder;

use crate::core::{
    DeliveryState, MessageFilter, Query, QuerySort, SessionSelector, SummaryBucket, SummaryGroupBy,
};
use crate::storage::{StorageError, StorageQueryContext};

use super::super::SqliteStore;
use super::messages::{
    apply_message_filter, apply_message_session_joins, effective_message_ttl_seconds,
};
use super::schema::{
    Messages, QueryAlias, Sessions, TableAlias, decode_count, eq_or_in_strs, limit_to_u64,
};
use super::sessions::apply_session_selector;

/// Builds the parameterized grouped `SELECT` statement for [`crate::core::QueryView::Summary`].
#[must_use]
pub(super) fn build_summary_select(
    query: &Query,
    ctx: &StorageQueryContext<'_>,
) -> SelectStatement {
    let mut stmt = SeaQuery::select();

    match query.effective_group_by() {
        SummaryGroupBy::UnreadBySender => {
            build_message_summary(&mut stmt, query, ctx, Messages::FromSession, true);
        }
        SummaryGroupBy::UnreadByRecipient => {
            build_message_summary(&mut stmt, query, ctx, Messages::ToSession, true);
        }
        SummaryGroupBy::CountsByState => {
            build_message_summary(&mut stmt, query, ctx, Messages::DeliveryState, false);
        }
        SummaryGroupBy::CountsByVendor => {
            let default_selector = SessionSelector::default();
            let selector = query.sessions.as_ref().unwrap_or(&default_selector);
            stmt.expr_as(
                Expr::col((TableAlias::Sessions, Sessions::Vendor)),
                QueryAlias::Key,
            )
            .expr_as(Func::count(Expr::col(Asterisk)), QueryAlias::Count)
            .from_as(Sessions::Table, TableAlias::Sessions)
            .group_by_col((TableAlias::Sessions, Sessions::Vendor));
            apply_session_selector(&mut stmt, selector, ctx, TableAlias::Sessions);
        }
    }

    match query.effective_sort() {
        QuerySort::CreatedDesc | QuerySort::LastSeenDesc => {
            stmt.order_by(QueryAlias::Count, Order::Desc)
                .order_by(QueryAlias::Key, Order::Asc);
        }
        QuerySort::CreatedAsc | QuerySort::AgeDesc => {
            stmt.order_by(QueryAlias::Count, Order::Asc)
                .order_by(QueryAlias::Key, Order::Asc);
        }
        QuerySort::SessionIdAsc | QuerySort::IdAsc => {
            stmt.order_by(QueryAlias::Key, Order::Asc);
        }
    }

    stmt.limit(limit_to_u64(query.effective_limit()));
    stmt
}

fn build_message_summary(
    stmt: &mut SelectStatement,
    query: &Query,
    ctx: &StorageQueryContext<'_>,
    group_col: Messages,
    unread_only: bool,
) {
    let default_filter = MessageFilter::default();
    let filter = query.messages.as_ref().unwrap_or(&default_filter);
    let ttl_seconds = effective_message_ttl_seconds(query, ctx);

    stmt.expr_as(
        Expr::col((TableAlias::Messages, group_col)),
        QueryAlias::Key,
    )
    .expr_as(Func::count(Expr::col(Asterisk)), QueryAlias::Count)
    .from_as(Messages::Table, TableAlias::Messages)
    .group_by_col((TableAlias::Messages, group_col));

    apply_message_session_joins(
        stmt,
        !filter.sender_status.is_empty(),
        !filter.recipient_status.is_empty(),
    );

    if unread_only {
        stmt.and_where(eq_or_in_strs(
            Expr::col((TableAlias::Messages, Messages::DeliveryState)),
            &[
                DeliveryState::QueuedForPeer.as_str(),
                DeliveryState::Pending.as_str(),
            ],
        ));
    }

    apply_message_filter(stmt, filter, ctx, ttl_seconds);
}

impl SqliteStore {
    pub(super) fn query_summary_sql(
        &self,
        query: &Query,
        ctx: &StorageQueryContext<'_>,
    ) -> Result<Vec<SummaryBucket>, StorageError> {
        let stmt = build_summary_select(query, ctx);
        let (sql, values) = stmt.build_rusqlite(SqliteQueryBuilder);
        let mut prepared = self.conn.prepare(&sql)?;
        let mapped = prepared.query_map(&*values.as_params(), |row| {
            let key: String = row.get(0)?;
            let count: i64 = row.get(1)?;
            Ok((key, count))
        })?;
        let raw_rows = mapped.collect::<Result<Vec<_>, _>>()?;
        Ok(raw_rows
            .into_iter()
            .map(|(key, count)| SummaryBucket {
                key,
                count: decode_count(count),
            })
            .collect())
    }
}
