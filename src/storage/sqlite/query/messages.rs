//! Shared `MessageFilter` SQL predicate builder and `QueryView::Messages` execution.

use sea_query::{
    Condition, Expr, ExprTrait, JoinType, Order, Query as SeaQuery, SelectStatement,
    SqliteQueryBuilder,
};
use sea_query_rusqlite::RusqliteBinder;

use crate::core::{DomainError, MessageFilter, MessageQueryRow, Query, QuerySort};
use crate::storage::{StorageError, StorageQueryContext};

use super::super::SqliteStore;
use super::super::messages::{MESSAGE_COLUMN_COUNT, RawMessageRow};
use super::schema::{
    Messages, QueryAlias, Sessions, TableAlias, ack_expired_condition, ack_not_expired_condition,
    age_cutoff_ms, eq_or_in_strs, limit_to_u64, listener_ids, max_age_cutoff_ms,
    message_activity_at_expr, project_message_columns, session_status_expr, text_match_expr,
};

/// Resolves the effective session liveness TTL for message status classification.
#[must_use]
pub(super) fn effective_message_ttl_seconds(query: &Query, ctx: &StorageQueryContext<'_>) -> u64 {
    query
        .sessions
        .as_ref()
        .and_then(|s| s.ttl_seconds)
        .unwrap_or(ctx.default_ttl_seconds)
}

/// Joins `sessions` aliases onto `messages m` as needed for live sender/recipient liveness.
pub(super) fn apply_message_session_joins(
    stmt: &mut SelectStatement,
    join_sender: bool,
    join_recipient: bool,
) {
    if join_sender {
        stmt.join_as(
            JoinType::LeftJoin,
            Sessions::Table,
            TableAlias::SenderSessions,
            Expr::col((TableAlias::SenderSessions, Sessions::SessionId))
                .equals((TableAlias::Messages, Messages::FromSession)),
        );
    }
    if join_recipient {
        stmt.join_as(
            JoinType::LeftJoin,
            Sessions::Table,
            TableAlias::RecipientSessions,
            Expr::col((TableAlias::RecipientSessions, Sessions::SessionId))
                .equals((TableAlias::Messages, Messages::ToSession)),
        );
    }
}

/// Appends every facet of [`MessageFilter`] as parameterized `WHERE` predicates on `messages m`.
pub(super) fn apply_message_filter(
    stmt: &mut SelectStatement,
    filter: &MessageFilter,
    ctx: &StorageQueryContext<'_>,
    ttl_seconds: u64,
) {
    apply_message_filter_with_peer(stmt, filter, ctx, ttl_seconds, true);
}

fn apply_message_filter_with_peer(
    stmt: &mut SelectStatement,
    filter: &MessageFilter,
    ctx: &StorageQueryContext<'_>,
    ttl_seconds: u64,
    include_peer: bool,
) {
    let active = listener_ids(ctx.active_listeners);
    let stale_cutoff_ms = ctx.now.saturating_sub_secs(ttl_seconds).as_i64();

    if !filter.state.is_empty() {
        let states: Vec<&str> = filter.state.iter().map(|s| s.as_str()).collect();
        stmt.and_where(eq_or_in_strs(
            Expr::col((TableAlias::Messages, Messages::DeliveryState)),
            &states,
        ));
    }

    if let Some(pattern) = filter.from_session.as_deref() {
        stmt.and_where(text_match_expr(
            Expr::col((TableAlias::Messages, Messages::FromSession)),
            pattern,
        ));
    }

    if let Some(pattern) = filter.to_session.as_deref() {
        stmt.and_where(text_match_expr(
            Expr::col((TableAlias::Messages, Messages::ToSession)),
            pattern,
        ));
    }

    if include_peer && let Some(pattern) = filter.peer.as_deref() {
        stmt.cond_where(
            Condition::any()
                .add(text_match_expr(
                    Expr::col((TableAlias::Messages, Messages::FromSession)),
                    pattern,
                ))
                .add(text_match_expr(
                    Expr::col((TableAlias::Messages, Messages::ToSession)),
                    pattern,
                )),
        );
    }

    if let Some(pattern) = filter.thread_id.as_deref() {
        stmt.and_where(text_match_expr(
            Expr::col((TableAlias::Messages, Messages::ThreadId)),
            pattern,
        ));
    }

    if let Some(since_id) = filter.since_id {
        stmt.and_where(Expr::col((TableAlias::Messages, Messages::Id)).gt(since_id.as_i64()));
    }

    if let Some(after_ms) = filter.created_after_ms {
        stmt.and_where(
            Expr::col((TableAlias::Messages, Messages::CreatedAtMs)).gte(after_ms.as_i64()),
        );
    }

    if let Some(before_ms) = filter.created_before_ms {
        stmt.and_where(
            Expr::col((TableAlias::Messages, Messages::CreatedAtMs)).lte(before_ms.as_i64()),
        );
    }

    if let Some(after_ms) = filter.delivered_after_ms {
        stmt.and_where(
            Expr::col((TableAlias::Messages, Messages::DeliveredAtMs)).gte(after_ms.as_i64()),
        );
    }

    if let Some(before_ms) = filter.delivered_before_ms {
        stmt.and_where(
            Expr::col((TableAlias::Messages, Messages::DeliveredAtMs)).lte(before_ms.as_i64()),
        );
    }

    if let Some(min_age) = filter.min_age_seconds
        && min_age > 0
    {
        stmt.and_where(
            Expr::col((TableAlias::Messages, Messages::CreatedAtMs))
                .lte(age_cutoff_ms(ctx.now, min_age)),
        );
    }

    if let Some(max_age) = filter.max_age_seconds {
        stmt.and_where(
            Expr::col((TableAlias::Messages, Messages::CreatedAtMs))
                .gte(max_age_cutoff_ms(ctx.now, max_age)),
        );
    }

    if !filter.sender_status.is_empty() {
        let statuses: Vec<&str> = filter.sender_status.iter().map(|s| s.as_str()).collect();
        let sender_expr = session_status_expr(
            Expr::col((TableAlias::Messages, Messages::FromSession)),
            TableAlias::SenderSessions,
            stale_cutoff_ms,
            &active,
            true,
        );
        stmt.and_where(eq_or_in_strs(sender_expr, &statuses));
    }

    if !filter.recipient_status.is_empty() {
        let statuses: Vec<&str> = filter.recipient_status.iter().map(|s| s.as_str()).collect();
        let recipient_expr = session_status_expr(
            Expr::col((TableAlias::Messages, Messages::ToSession)),
            TableAlias::RecipientSessions,
            stale_cutoff_ms,
            &active,
            true,
        );
        stmt.and_where(eq_or_in_strs(recipient_expr, &statuses));
    }

    if !filter.ack_state.is_empty() {
        let ack_states: Vec<&str> = filter.ack_state.iter().map(|s| s.as_str()).collect();
        stmt.and_where(eq_or_in_strs(
            Expr::col((TableAlias::Messages, Messages::AckState)),
            &ack_states,
        ));
    }

    if let Some(expired) = filter.ack_expired {
        let now_ms = ctx.now.as_i64();
        if expired {
            stmt.cond_where(ack_expired_condition(TableAlias::Messages, now_ms));
        } else {
            stmt.cond_where(ack_not_expired_condition(TableAlias::Messages, now_ms));
        }
    }
}

/// Builds the parameterized `SELECT` statement for [`crate::core::QueryView::Messages`].
///
/// Fails closed with [`DomainError::SessionNotBound`] when `include_body` is requested without
/// an authenticated `caller_session`, and redacts `body`, `idempotency_key`, `metadata`, and
/// `ack_note` whenever `!include_body`.
pub(super) fn build_messages_select(
    query: &Query,
    ctx: &StorageQueryContext<'_>,
) -> Result<SelectStatement, StorageError> {
    let default_filter = MessageFilter::default();
    let filter = query.messages.as_ref().unwrap_or(&default_filter);
    let ttl_seconds = effective_message_ttl_seconds(query, ctx);
    let stale_cutoff_ms = ctx.now.saturating_sub_secs(ttl_seconds).as_i64();
    let active = listener_ids(ctx.active_listeners);
    let include_body = query.effective_include_body();
    if include_body && ctx.caller_session.is_none() {
        return Err(StorageError::Domain(DomainError::SessionNotBound));
    }

    let sender_status_expr = session_status_expr(
        Expr::col((TableAlias::Messages, Messages::FromSession)),
        TableAlias::SenderSessions,
        stale_cutoff_ms,
        &active,
        true,
    );
    let recipient_status_expr = session_status_expr(
        Expr::col((TableAlias::Messages, Messages::ToSession)),
        TableAlias::RecipientSessions,
        stale_cutoff_ms,
        &active,
        true,
    );

    let mut stmt = SeaQuery::select();
    project_message_columns(&mut stmt, TableAlias::Messages, include_body);
    stmt.expr_as(sender_status_expr, QueryAlias::SenderStatus)
        .expr_as(recipient_status_expr, QueryAlias::RecipientStatus)
        .from_as(Messages::Table, TableAlias::Messages);

    apply_message_session_joins(&mut stmt, true, true);
    let caller_scoped_peer = include_body && ctx.caller_session.is_some();
    apply_message_filter_with_peer(&mut stmt, filter, ctx, ttl_seconds, !caller_scoped_peer);

    if include_body && let Some(caller) = ctx.caller_session {
        if let Some(pattern) = filter.peer.as_deref() {
            // Pair `caller` with `peer` on opposite ends so `peer == caller` matches only
            // self-addressed messages (aligned with `MessageHistoryQuery`), and globs matching
            // `caller` do not leak unrelated conversations.
            stmt.cond_where(
                Condition::any()
                    .add(
                        Condition::all()
                            .add(
                                Expr::col((TableAlias::Messages, Messages::FromSession))
                                    .eq(caller.as_str()),
                            )
                            .add(text_match_expr(
                                Expr::col((TableAlias::Messages, Messages::ToSession)),
                                pattern,
                            )),
                    )
                    .add(
                        Condition::all()
                            .add(
                                Expr::col((TableAlias::Messages, Messages::ToSession))
                                    .eq(caller.as_str()),
                            )
                            .add(text_match_expr(
                                Expr::col((TableAlias::Messages, Messages::FromSession)),
                                pattern,
                            )),
                    ),
            );
        } else {
            stmt.cond_where(
                Condition::any()
                    .add(
                        Expr::col((TableAlias::Messages, Messages::FromSession))
                            .eq(caller.as_str()),
                    )
                    .add(
                        Expr::col((TableAlias::Messages, Messages::ToSession)).eq(caller.as_str()),
                    ),
            );
        }
    }

    match query.effective_sort() {
        QuerySort::IdAsc => {
            stmt.order_by((TableAlias::Messages, Messages::Id), Order::Asc);
        }
        QuerySort::CreatedDesc => {
            stmt.order_by((TableAlias::Messages, Messages::CreatedAtMs), Order::Desc)
                .order_by((TableAlias::Messages, Messages::Id), Order::Desc);
        }
        QuerySort::CreatedAsc | QuerySort::AgeDesc => {
            stmt.order_by((TableAlias::Messages, Messages::CreatedAtMs), Order::Asc)
                .order_by((TableAlias::Messages, Messages::Id), Order::Asc);
        }
        QuerySort::SessionIdAsc => {
            stmt.order_by((TableAlias::Messages, Messages::FromSession), Order::Asc)
                .order_by((TableAlias::Messages, Messages::ToSession), Order::Asc)
                .order_by((TableAlias::Messages, Messages::CreatedAtMs), Order::Desc)
                .order_by((TableAlias::Messages, Messages::Id), Order::Desc);
        }
        QuerySort::LastSeenDesc => {
            stmt.order_by_expr(message_activity_at_expr(TableAlias::Messages), Order::Desc)
                .order_by((TableAlias::Messages, Messages::Id), Order::Desc);
        }
    }

    stmt.limit(limit_to_u64(query.effective_limit()));
    Ok(stmt)
}

impl SqliteStore {
    pub(super) fn query_messages_sql(
        &self,
        query: &Query,
        ctx: &StorageQueryContext<'_>,
    ) -> Result<Vec<MessageQueryRow>, StorageError> {
        let stmt = build_messages_select(query, ctx)?;
        let (sql, values) = stmt.build_rusqlite(SqliteQueryBuilder);
        let mut prepared = self.conn.prepare(&sql)?;
        let mapped = prepared.query_map(&*values.as_params(), |row| {
            let base = RawMessageRow::from_row(row)?;
            let sender_status: String = row.get(MESSAGE_COLUMN_COUNT)?;
            let recipient_status: String = row.get(MESSAGE_COLUMN_COUNT + 1)?;
            Ok((base, sender_status, recipient_status))
        })?;
        let raw_rows = mapped.collect::<Result<Vec<_>, _>>()?;
        raw_rows
            .into_iter()
            .map(|(raw, sender_status, recipient_status)| {
                raw.into_query_row(ctx.now, sender_status, recipient_status)
            })
            .collect()
    }
}
