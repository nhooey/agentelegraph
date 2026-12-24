//! Shared `MessageFilter` SQL predicate builder and `QueryView::Messages` execution.

use std::collections::BTreeMap;

use sea_query::{
    Condition, Expr, ExprTrait, JoinType, Order, Query as SeaQuery, SelectStatement,
    SqliteQueryBuilder,
};
use sea_query_rusqlite::RusqliteBinder;

use crate::core::{
    AckState, DeliveryState, DeliveryStatus, DomainError, IdempotencyKey, MessageFilter, MessageId,
    MessageQueryRow, Query, QuerySort, SessionId, TimestampMs, elapsed_ms_since,
    is_ack_lease_expired, validate_ack_parts,
};
use crate::storage::{StorageError, StorageQueryContext};

use super::super::SqliteStore;
use super::super::messages::{decode_ack_timeout_seconds, decode_delivery_attempts};
use super::schema::{
    Messages, QueryAlias, Sessions, TableAlias, ack_expired_condition, ack_not_expired_condition,
    age_cutoff_ms, eq_or_in_strs, limit_to_u64, listener_ids, message_activity_at_expr,
    parse_recipient_status, session_status_expr, text_match_expr,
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

    if let Some(pattern) = filter.peer.as_deref() {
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
                .gte(age_cutoff_ms(ctx.now, max_age)),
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
    stmt.columns([
        (TableAlias::Messages, Messages::Id),
        (TableAlias::Messages, Messages::FromSession),
        (TableAlias::Messages, Messages::ToSession),
        (TableAlias::Messages, Messages::ThreadId),
    ]);
    if include_body {
        stmt.columns([
            (TableAlias::Messages, Messages::IdempotencyKey),
            (TableAlias::Messages, Messages::Body),
            (TableAlias::Messages, Messages::MetadataJson),
        ]);
    } else {
        stmt.expr(Expr::val(Option::<String>::None))
            .expr(Expr::val(Option::<String>::None))
            .expr(Expr::val("{}"));
    }
    stmt.columns([
        (TableAlias::Messages, Messages::DeliveryState),
        (TableAlias::Messages, Messages::CreatedAtMs),
        (TableAlias::Messages, Messages::DeliveredAtMs),
        (TableAlias::Messages, Messages::RevokedAtMs),
        (TableAlias::Messages, Messages::AckState),
        (TableAlias::Messages, Messages::AckUpdatedAtMs),
    ]);
    if include_body {
        stmt.column((TableAlias::Messages, Messages::AckNote));
    } else {
        stmt.expr(Expr::val(Option::<String>::None));
    }
    stmt.columns([
        (TableAlias::Messages, Messages::RequireAck),
        (TableAlias::Messages, Messages::AckTimeoutSeconds),
        (TableAlias::Messages, Messages::AckDeadlineAtMs),
        (TableAlias::Messages, Messages::DeliveryAttempts),
        (TableAlias::Messages, Messages::UnreadAlertAtMs),
        (TableAlias::Messages, Messages::UnreadAlertSentAtMs),
        (TableAlias::Messages, Messages::AckExpiryAlertSentAtMs),
    ])
    .expr_as(sender_status_expr, QueryAlias::SenderStatus)
    .expr_as(recipient_status_expr, QueryAlias::RecipientStatus)
    .from_as(Messages::Table, TableAlias::Messages);

    apply_message_session_joins(&mut stmt, true, true);
    apply_message_filter(&mut stmt, filter, ctx, ttl_seconds);

    if include_body && let Some(caller) = ctx.caller_session {
        stmt.cond_where(
            Condition::any()
                .add(Expr::col((TableAlias::Messages, Messages::FromSession)).eq(caller.as_str()))
                .add(Expr::col((TableAlias::Messages, Messages::ToSession)).eq(caller.as_str())),
        );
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

struct RawMessageQueryRow {
    id: i64,
    from_session: String,
    to_session: String,
    thread_id: Option<String>,
    idempotency_key: Option<String>,
    body: Option<String>,
    metadata_json: String,
    delivery_state: String,
    created_at_ms: i64,
    delivered_at_ms: Option<i64>,
    revoked_at_ms: Option<i64>,
    ack_state: String,
    ack_updated_at_ms: Option<i64>,
    ack_note: Option<String>,
    require_ack: i64,
    ack_timeout_seconds: Option<i64>,
    ack_deadline_at_ms: Option<i64>,
    delivery_attempts: i64,
    unread_alert_at_ms: Option<i64>,
    unread_alert_sent_at_ms: Option<i64>,
    ack_expiry_alert_sent_at_ms: Option<i64>,
    sender_status: String,
    recipient_status: String,
}

impl RawMessageQueryRow {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            from_session: row.get(1)?,
            to_session: row.get(2)?,
            thread_id: row.get(3)?,
            idempotency_key: row.get(4)?,
            body: row.get(5)?,
            metadata_json: row.get(6)?,
            delivery_state: row.get(7)?,
            created_at_ms: row.get(8)?,
            delivered_at_ms: row.get(9)?,
            revoked_at_ms: row.get(10)?,
            ack_state: row.get(11)?,
            ack_updated_at_ms: row.get(12)?,
            ack_note: row.get(13)?,
            require_ack: row.get(14)?,
            ack_timeout_seconds: row.get(15)?,
            ack_deadline_at_ms: row.get(16)?,
            delivery_attempts: row.get(17)?,
            unread_alert_at_ms: row.get(18)?,
            unread_alert_sent_at_ms: row.get(19)?,
            ack_expiry_alert_sent_at_ms: row.get(20)?,
            sender_status: row.get(21)?,
            recipient_status: row.get(22)?,
        })
    }

    fn into_row(self, now: TimestampMs) -> Result<MessageQueryRow, StorageError> {
        let created_at = TimestampMs::new(self.created_at_ms)?;
        let status = DeliveryStatus::from_parts(
            DeliveryState::parse(&self.delivery_state)?,
            self.delivered_at_ms.map(TimestampMs::new).transpose()?,
            self.revoked_at_ms.map(TimestampMs::new).transpose()?,
        )?;
        let (state, delivered_at, revoked_at) = status.to_parts();
        let metadata: BTreeMap<String, String> = serde_json::from_str(&self.metadata_json)?;
        let ack_state = AckState::parse(&self.ack_state)?;
        let ack_updated_at_ms = self.ack_updated_at_ms.map(TimestampMs::new).transpose()?;
        let ack_note = validate_ack_parts(ack_state, ack_updated_at_ms, self.ack_note.as_deref())?;
        let require_ack = self.require_ack != 0;
        let ack_timeout_seconds = decode_ack_timeout_seconds(self.ack_timeout_seconds)?;
        let ack_deadline_at_ms = self.ack_deadline_at_ms.map(TimestampMs::new).transpose()?;
        let delivery_attempts = decode_delivery_attempts(self.delivery_attempts)?;
        let unread_alert_at = self.unread_alert_at_ms.map(TimestampMs::new).transpose()?;
        let unread_alert_sent_at = self
            .unread_alert_sent_at_ms
            .map(TimestampMs::new)
            .transpose()?;
        let ack_expiry_alert_sent_at = self
            .ack_expiry_alert_sent_at_ms
            .map(TimestampMs::new)
            .transpose()?;
        let sender_status = Some(parse_recipient_status(&self.sender_status)?);
        let recipient_status = Some(parse_recipient_status(&self.recipient_status)?);

        Ok(MessageQueryRow {
            id: MessageId::new(self.id)?,
            from_session: SessionId::parse(&self.from_session)?,
            to_session: SessionId::parse(&self.to_session)?,
            thread_id: self.thread_id,
            idempotency_key: self
                .idempotency_key
                .as_deref()
                .map(IdempotencyKey::parse)
                .transpose()?,
            body: self.body,
            metadata,
            state,
            created_at,
            delivered_at,
            revoked_at,
            age_seconds: elapsed_ms_since(now, created_at) / 1_000,
            sender_status,
            recipient_status,
            ack_state,
            ack_updated_at_ms,
            ack_note,
            require_ack,
            ack_timeout_seconds,
            ack_deadline_at_ms,
            delivery_attempts,
            ack_expired: is_ack_lease_expired(
                state,
                require_ack,
                ack_state,
                ack_deadline_at_ms,
                now,
            ),
            unread_alert_at,
            unread_alert_sent_at,
            ack_expiry_alert_sent_at,
        })
    }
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
        let mapped = prepared.query_map(&*values.as_params(), RawMessageQueryRow::from_row)?;
        let raw_rows = mapped.collect::<Result<Vec<_>, _>>()?;
        raw_rows
            .into_iter()
            .map(|raw| raw.into_row(ctx.now))
            .collect()
    }
}
