//! Indexed per-command `caller_awareness` SQL builders (`sea-query`) and execution.

use rusqlite::{Transaction, TransactionBehavior};
use sea_query::{
    Asterisk, Expr, ExprTrait, Func, JoinType, Order, Query as SeaQuery, SelectStatement,
    SqliteQueryBuilder,
};
use sea_query_rusqlite::RusqliteBinder;

use crate::core::{
    DeliveryState, MessageId, SessionId, TimestampMs, classify_stored_recipient_status,
    elapsed_ms_since, is_remote_recipient_session,
};
use crate::storage::{
    CallerAwarenessOrder, CallerAwarenessRequest, RawCallerAwareness, RawPendingOutbound,
    StorageError,
};

use super::super::SqliteStore;
#[cfg(test)]
use super::schema::eq_or_in_strs;
use super::schema::{Messages, Sessions, TableAlias, age_cutoff_ms, decode_count, limit_to_u64};

#[cfg(test)]
const OUTBOUND_UNREAD_STATES: [&str; 2] = [
    DeliveryState::QueuedForPeer.as_str(),
    DeliveryState::Pending.as_str(),
];

/// Builds the covering-index `COUNT(*)` query for a caller's pending and `queued_for_peer`
/// outbound messages matching `min_age_seconds` (`idx_messages_state_from_created`).
#[cfg(test)]
#[must_use]
pub(super) fn build_pending_outbound_count_select(
    request: &CallerAwarenessRequest<'_>,
) -> SelectStatement {
    let mut stmt = SeaQuery::select();
    stmt.expr(Func::count(Expr::col(Asterisk)))
        .from_as(Messages::Table, TableAlias::Messages)
        .and_where(eq_or_in_strs(
            Expr::col((TableAlias::Messages, Messages::DeliveryState)),
            &OUTBOUND_UNREAD_STATES,
        ))
        .and_where(
            Expr::col((TableAlias::Messages, Messages::FromSession))
                .eq(request.session_id.as_str()),
        );
    if request.min_age_seconds > 0 {
        stmt.and_where(
            Expr::col((TableAlias::Messages, Messages::CreatedAtMs))
                .lte(age_cutoff_ms(request.now, request.min_age_seconds)),
        );
    }
    stmt
}

fn build_outbound_count_select_for_state(
    request: &CallerAwarenessRequest<'_>,
    state: DeliveryState,
) -> SelectStatement {
    let mut stmt = SeaQuery::select();
    stmt.expr(Func::count(Expr::col(Asterisk)))
        .from_as(Messages::Table, TableAlias::Messages)
        .and_where(Expr::col((TableAlias::Messages, Messages::DeliveryState)).eq(state.as_str()))
        .and_where(
            Expr::col((TableAlias::Messages, Messages::FromSession))
                .eq(request.session_id.as_str()),
        );
    if request.min_age_seconds > 0 {
        stmt.and_where(
            Expr::col((TableAlias::Messages, Messages::CreatedAtMs))
                .lte(age_cutoff_ms(request.now, request.min_age_seconds)),
        );
    }
    stmt
}

/// Builds the bounded indexed `SELECT` for a caller's outbound rows of one delivery state ordered
/// oldest-first or newest-first (`idx_messages_state_from_created` + PK join on `sessions`).
#[must_use]
fn build_outbound_rows_select_for_state(
    request: &CallerAwarenessRequest<'_>,
    state: DeliveryState,
) -> SelectStatement {
    let sort_order = match request.order {
        CallerAwarenessOrder::OldestFirst => Order::Asc,
        CallerAwarenessOrder::NewestFirst => Order::Desc,
    };

    let mut stmt = SeaQuery::select();
    stmt.columns([
        (TableAlias::Messages, Messages::Id),
        (TableAlias::Messages, Messages::ToSession),
        (TableAlias::Messages, Messages::ThreadId),
        (TableAlias::Messages, Messages::DeliveryState),
        (TableAlias::Messages, Messages::CreatedAtMs),
        (TableAlias::Messages, Messages::UnreadAlertAtMs),
        (TableAlias::Messages, Messages::UnreadAlertSentAtMs),
        (TableAlias::Messages, Messages::UnreadSurfacedAtMs),
    ])
    .columns([
        (TableAlias::RecipientSessions, Sessions::LastSeenAtMs),
        (TableAlias::RecipientSessions, Sessions::ExitedAtMs),
    ])
    .from_as(Messages::Table, TableAlias::Messages)
    .join_as(
        JoinType::LeftJoin,
        Sessions::Table,
        TableAlias::RecipientSessions,
        Expr::col((TableAlias::RecipientSessions, Sessions::SessionId))
            .equals((TableAlias::Messages, Messages::ToSession)),
    )
    .and_where(Expr::col((TableAlias::Messages, Messages::DeliveryState)).eq(state.as_str()))
    .and_where(
        Expr::col((TableAlias::Messages, Messages::FromSession)).eq(request.session_id.as_str()),
    );

    if request.min_age_seconds > 0 {
        stmt.and_where(
            Expr::col((TableAlias::Messages, Messages::CreatedAtMs))
                .lte(age_cutoff_ms(request.now, request.min_age_seconds)),
        );
    }

    stmt.order_by(
        (TableAlias::Messages, Messages::CreatedAtMs),
        sort_order.clone(),
    )
    .order_by((TableAlias::Messages, Messages::Id), sort_order)
    .limit(limit_to_u64(request.max_items));
    stmt
}

/// Builds the bounded indexed `SELECT` for a caller's pending outbound rows ordered
/// oldest-first or newest-first (`idx_messages_state_from_created` + PK join on `sessions`).
#[cfg(test)]
#[must_use]
pub(super) fn build_pending_outbound_rows_select(
    request: &CallerAwarenessRequest<'_>,
) -> SelectStatement {
    build_outbound_rows_select_for_state(request, DeliveryState::Pending)
}

/// Builds the covering-index `COUNT(*)` query for a caller's waiting inbound messages
/// (`idx_messages_state_to_created`).
#[must_use]
pub(super) fn build_pending_inbound_count_select(
    request: &CallerAwarenessRequest<'_>,
) -> SelectStatement {
    let mut stmt = SeaQuery::select();
    stmt.expr(Func::count(Expr::col(Asterisk)))
        .from_as(Messages::Table, TableAlias::Messages)
        .and_where(
            Expr::col((TableAlias::Messages, Messages::DeliveryState))
                .eq(DeliveryState::Pending.as_str()),
        )
        .and_where(
            Expr::col((TableAlias::Messages, Messages::ToSession)).eq(request.session_id.as_str()),
        );
    stmt
}

struct RawAwarenessRow {
    id: i64,
    to_session: String,
    thread_id: Option<String>,
    delivery_state: String,
    created_at_ms: i64,
    unread_alert_at_ms: Option<i64>,
    unread_alert_sent_at_ms: Option<i64>,
    unread_surfaced_at_ms: Option<i64>,
    recipient_last_seen_at_ms: Option<i64>,
    recipient_exited_at_ms: Option<i64>,
}

impl RawAwarenessRow {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            to_session: row.get(1)?,
            thread_id: row.get(2)?,
            delivery_state: row.get(3)?,
            created_at_ms: row.get(4)?,
            unread_alert_at_ms: row.get(5)?,
            unread_alert_sent_at_ms: row.get(6)?,
            unread_surfaced_at_ms: row.get(7)?,
            recipient_last_seen_at_ms: row.get(8)?,
            recipient_exited_at_ms: row.get(9)?,
        })
    }

    fn into_item(
        self,
        now: TimestampMs,
        session_ttl_seconds: u64,
    ) -> Result<RawPendingOutbound, StorageError> {
        let to_session = SessionId::parse(&self.to_session)?;
        let delivery_state = DeliveryState::parse(&self.delivery_state)?;
        let created_at = TimestampMs::new(self.created_at_ms)?;
        let unread_alert_at = self.unread_alert_at_ms.map(TimestampMs::new).transpose()?;
        let unread_alert_sent_at = self
            .unread_alert_sent_at_ms
            .map(TimestampMs::new)
            .transpose()?;
        let unread_surfaced_at = self
            .unread_surfaced_at_ms
            .map(TimestampMs::new)
            .transpose()?;
        let has_local_session = self.recipient_last_seen_at_ms.is_some();
        let last_seen = self
            .recipient_last_seen_at_ms
            .map(TimestampMs::new)
            .transpose()?;
        let exited = self
            .recipient_exited_at_ms
            .map(TimestampMs::new)
            .transpose()?;
        let recipient_status =
            if is_remote_recipient_session(&to_session, delivery_state, has_local_session) {
                None
            } else {
                Some(classify_stored_recipient_status(
                    last_seen,
                    exited,
                    now,
                    session_ttl_seconds,
                ))
            };

        Ok(RawPendingOutbound {
            message_id: MessageId::new(self.id)?,
            to_session,
            thread_id: self.thread_id,
            delivery_state,
            created_at,
            age_seconds: elapsed_ms_since(now, created_at) / 1_000,
            recipient_status,
            unread_alert_at,
            unread_alert_sent_at,
            unread_surfaced_at,
        })
    }
}

fn fetch_outbound_rows_for_state(
    tx: &Transaction<'_>,
    request: &CallerAwarenessRequest<'_>,
    state: DeliveryState,
) -> Result<Vec<RawPendingOutbound>, StorageError> {
    let (rows_sql, rows_values) =
        build_outbound_rows_select_for_state(request, state).build_rusqlite(SqliteQueryBuilder);
    let mut stmt = tx.prepare(&rows_sql)?;
    let mapped = stmt.query_map(&*rows_values.as_params(), RawAwarenessRow::from_row)?;
    let raw_rows = mapped.collect::<Result<Vec<_>, _>>()?;
    raw_rows
        .into_iter()
        .map(|raw| raw.into_item(request.now, request.session_ttl_seconds))
        .collect()
}

fn count_outbound_for_state(
    tx: &Transaction<'_>,
    request: &CallerAwarenessRequest<'_>,
    state: DeliveryState,
) -> Result<usize, StorageError> {
    let (count_sql, count_values) =
        build_outbound_count_select_for_state(request, state).build_rusqlite(SqliteQueryBuilder);
    let total: i64 = tx.query_row(&count_sql, &*count_values.as_params(), |row| row.get(0))?;
    Ok(decode_count(total))
}

impl SqliteStore {
    pub(in super::super) fn caller_awareness_sql(
        &self,
        request: &CallerAwarenessRequest<'_>,
    ) -> Result<RawCallerAwareness, StorageError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Deferred)?;

        let (pending_outbound, pending_outbound_total) = if request.max_items == 0 {
            (Vec::new(), 0)
        } else {
            let pending_total = count_outbound_for_state(&tx, request, DeliveryState::Pending)?;
            let queued_total =
                count_outbound_for_state(&tx, request, DeliveryState::QueuedForPeer)?;
            let total = pending_total.saturating_add(queued_total);

            let mut items = Vec::new();
            if pending_total > 0 {
                items.extend(fetch_outbound_rows_for_state(
                    &tx,
                    request,
                    DeliveryState::Pending,
                )?);
            }
            if queued_total > 0 {
                items.extend(fetch_outbound_rows_for_state(
                    &tx,
                    request,
                    DeliveryState::QueuedForPeer,
                )?);
            }
            if pending_total > 0 && queued_total > 0 {
                match request.order {
                    CallerAwarenessOrder::OldestFirst => {
                        items.sort_by(|a, b| {
                            a.created_at
                                .cmp(&b.created_at)
                                .then_with(|| a.message_id.cmp(&b.message_id))
                        });
                    }
                    CallerAwarenessOrder::NewestFirst => {
                        items.sort_by(|a, b| {
                            b.created_at
                                .cmp(&a.created_at)
                                .then_with(|| b.message_id.cmp(&a.message_id))
                        });
                    }
                }
                items.truncate(request.max_items);
            }
            (items, total)
        };

        let (inbound_count_sql, inbound_count_values) =
            build_pending_inbound_count_select(request).build_rusqlite(SqliteQueryBuilder);
        let pending_inbound_count: i64 = tx.query_row(
            &inbound_count_sql,
            &*inbound_count_values.as_params(),
            |row| row.get(0),
        )?;

        tx.commit()?;

        Ok(RawCallerAwareness {
            pending_outbound,
            pending_outbound_total,
            pending_inbound_count: decode_count(pending_inbound_count),
        })
    }
}
