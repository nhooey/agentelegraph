//! `QueryView::Sessions` SQL builder (`sea-query` + `sea-query-rusqlite`) and row decoder.

use std::collections::BTreeMap;

use sea_query::{
    Asterisk, Condition, Expr, ExprTrait, Func, Order, Query as SeaQuery, SelectStatement,
    SqliteQueryBuilder,
};
use sea_query_rusqlite::RusqliteBinder;

use crate::core::{
    ClientVendor, DeliveryState, Query, QuerySort, RecipientStatus, RegisterMode, SessionId,
    SessionQueryRow, SessionSelector, TimestampMs,
};
use crate::storage::{StorageError, StorageQueryContext};

use super::super::SqliteStore;
use super::schema::{
    Messages, QueryAlias, Sessions, TableAlias, decode_count, eq_or_in_strs, limit_to_u64,
    listener_ids, parse_recipient_status, session_status_expr, text_match_expr,
};

/// Appends every facet of [`SessionSelector`] as parameterized `WHERE` predicates on `session_alias`.
pub(super) fn apply_session_selector(
    stmt: &mut SelectStatement,
    selector: &SessionSelector,
    ctx: &StorageQueryContext<'_>,
    session_alias: TableAlias,
) {
    let active = listener_ids(ctx.active_listeners);
    let effective_ttl = selector.ttl_seconds.unwrap_or(ctx.default_ttl_seconds);
    let stale_cutoff_ms = ctx.now.saturating_sub_secs(effective_ttl).as_i64();

    if selector.effective_exclude_self(ctx.default_exclude_self)
        && let Some(caller) = ctx.caller_session
    {
        stmt.and_where(Expr::col((session_alias, Sessions::SessionId)).ne(caller.as_str()));
    }

    let excluded: Vec<&str> = selector
        .exclude_sessions
        .iter()
        .map(|raw| raw.trim())
        .filter(|trimmed| !trimmed.is_empty())
        .collect();
    if !excluded.is_empty() {
        stmt.and_where(Expr::col((session_alias, Sessions::SessionId)).is_not_in(excluded));
    }

    if let Some(pattern) = selector.session_id.as_deref() {
        stmt.and_where(text_match_expr(
            Expr::col((session_alias, Sessions::SessionId)),
            pattern,
        ));
    }

    if let Some(pattern) = selector.conversation_id.as_deref() {
        stmt.and_where(Expr::col((session_alias, Sessions::ConversationId)).is_not_null())
            .and_where(text_match_expr(
                Expr::col((session_alias, Sessions::ConversationId)),
                pattern,
            ));
    }

    if !selector.vendor.is_empty() {
        let vendors: Vec<&str> = selector.vendor.iter().map(ClientVendor::as_label).collect();
        stmt.and_where(eq_or_in_strs(
            Expr::col((session_alias, Sessions::Vendor)),
            &vendors,
        ));
    }

    if let Some(pattern) = selector.workspace.as_deref() {
        stmt.and_where(text_match_expr(
            Expr::col((session_alias, Sessions::Workspace)),
            pattern,
        ));
    }

    if !selector.mode.is_empty() {
        let modes: Vec<&str> = selector.mode.iter().map(|m| m.as_str()).collect();
        stmt.and_where(eq_or_in_strs(
            Expr::col((session_alias, Sessions::Mode)),
            &modes,
        ));
    }

    if selector.status.is_empty() {
        // Default: exclude stale sessions unless `RecipientStatus::Stale` is requested explicitly.
        let non_stale_storage = Condition::all()
            .add(Expr::col((session_alias, Sessions::ExitedAtMs)).is_null())
            .add(Expr::col((session_alias, Sessions::LastSeenAtMs)).gte(stale_cutoff_ms));
        if active.is_empty() {
            stmt.cond_where(non_stale_storage);
        } else {
            stmt.cond_where(
                Condition::any()
                    .add(Expr::col((session_alias, Sessions::SessionId)).is_in(active.clone()))
                    .add(non_stale_storage),
            );
        }
    } else {
        let statuses: Vec<&str> = selector.status.iter().map(|s| s.as_str()).collect();
        let status_expr = session_status_expr(
            Expr::col((session_alias, Sessions::SessionId)),
            session_alias,
            stale_cutoff_ms,
            &active,
            false,
        );
        stmt.and_where(eq_or_in_strs(status_expr, &statuses));
    }

    if let Some(window_seconds) = selector.last_seen_within_seconds {
        let recency_cutoff = ctx.now.saturating_sub_secs(window_seconds).as_i64();
        stmt.and_where(Expr::col((session_alias, Sessions::LastSeenAtMs)).gte(recency_cutoff));
    }
}

/// Builds the parameterized `SELECT` statement for [`crate::core::QueryView::Sessions`].
#[must_use]
pub(super) fn build_sessions_select(
    query: &Query,
    ctx: &StorageQueryContext<'_>,
) -> SelectStatement {
    let default_selector = SessionSelector::default();
    let selector = query.sessions.as_ref().unwrap_or(&default_selector);
    let active = listener_ids(ctx.active_listeners);
    let effective_ttl = selector.ttl_seconds.unwrap_or(ctx.default_ttl_seconds);
    let stale_cutoff_ms = ctx.now.saturating_sub_secs(effective_ttl).as_i64();

    let unread_subquery = SeaQuery::select()
        .expr(Func::count(Expr::col(Asterisk)))
        .from_as(Messages::Table, TableAlias::UnreadMessages)
        .and_where(
            Expr::col((TableAlias::UnreadMessages, Messages::DeliveryState))
                .eq(DeliveryState::Pending.as_str()),
        )
        .and_where(
            Expr::col((TableAlias::UnreadMessages, Messages::ToSession))
                .equals((TableAlias::Sessions, Sessions::SessionId)),
        )
        .to_owned();

    let status_expr = session_status_expr(
        Expr::col((TableAlias::Sessions, Sessions::SessionId)),
        TableAlias::Sessions,
        stale_cutoff_ms,
        &active,
        false,
    );

    let mut stmt = SeaQuery::select();
    stmt.columns([
        (TableAlias::Sessions, Sessions::SessionId),
        (TableAlias::Sessions, Sessions::Vendor),
        (TableAlias::Sessions, Sessions::Workspace),
        (TableAlias::Sessions, Sessions::Description),
        (TableAlias::Sessions, Sessions::SupportsClaudeChannel),
        (TableAlias::Sessions, Sessions::Mode),
        (TableAlias::Sessions, Sessions::RegisteredAtMs),
        (TableAlias::Sessions, Sessions::LastSeenAtMs),
        (TableAlias::Sessions, Sessions::ConversationId),
        (TableAlias::Sessions, Sessions::MetadataJson),
    ])
    .expr_as(status_expr, QueryAlias::Status)
    .expr_as(
        Expr::SubQuery(None, Box::new(unread_subquery.into())),
        QueryAlias::UnreadCount,
    )
    .from_as(Sessions::Table, TableAlias::Sessions);

    apply_session_selector(&mut stmt, selector, ctx, TableAlias::Sessions);

    match query.effective_sort() {
        QuerySort::SessionIdAsc | QuerySort::IdAsc => {
            stmt.order_by((TableAlias::Sessions, Sessions::SessionId), Order::Asc);
        }
        QuerySort::LastSeenDesc => {
            stmt.order_by((TableAlias::Sessions, Sessions::LastSeenAtMs), Order::Desc)
                .order_by((TableAlias::Sessions, Sessions::SessionId), Order::Asc);
        }
        QuerySort::CreatedAsc | QuerySort::AgeDesc => {
            stmt.order_by((TableAlias::Sessions, Sessions::RegisteredAtMs), Order::Asc)
                .order_by((TableAlias::Sessions, Sessions::SessionId), Order::Asc);
        }
        QuerySort::CreatedDesc => {
            stmt.order_by(
                (TableAlias::Sessions, Sessions::RegisteredAtMs),
                Order::Desc,
            )
            .order_by((TableAlias::Sessions, Sessions::SessionId), Order::Asc);
        }
    }

    stmt.limit(limit_to_u64(query.effective_limit()));
    stmt
}

struct RawSessionQueryRow {
    session_id: String,
    vendor: String,
    workspace: String,
    description: Option<String>,
    supports_claude_channel: i64,
    mode: String,
    registered_at_ms: i64,
    last_seen_at_ms: i64,
    conversation_id: Option<String>,
    metadata_json: String,
    status: String,
    unread_count: i64,
}

impl RawSessionQueryRow {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            session_id: row.get(0)?,
            vendor: row.get(1)?,
            workspace: row.get(2)?,
            description: row.get(3)?,
            supports_claude_channel: row.get(4)?,
            mode: row.get(5)?,
            registered_at_ms: row.get(6)?,
            last_seen_at_ms: row.get(7)?,
            conversation_id: row.get(8)?,
            metadata_json: row.get(9)?,
            status: row.get(10)?,
            unread_count: row.get(11)?,
        })
    }

    fn into_row(self) -> Result<SessionQueryRow, StorageError> {
        let status: RecipientStatus = parse_recipient_status(&self.status)?;
        let metadata: BTreeMap<String, String> = serde_json::from_str(&self.metadata_json)?;
        Ok(SessionQueryRow {
            session_id: SessionId::parse(&self.session_id)?,
            vendor: ClientVendor::parse(&self.vendor)?,
            workspace: self.workspace,
            description: self.description,
            conversation_id: self.conversation_id,
            metadata,
            supports_claude_channel: self.supports_claude_channel != 0,
            mode: RegisterMode::parse(&self.mode)?,
            status,
            registered_at: TimestampMs::new(self.registered_at_ms)?,
            last_seen_at: TimestampMs::new(self.last_seen_at_ms)?,
            unread_count: decode_count(self.unread_count),
        })
    }
}

impl SqliteStore {
    pub(super) fn query_sessions_sql(
        &self,
        query: &Query,
        ctx: &StorageQueryContext<'_>,
    ) -> Result<Vec<SessionQueryRow>, StorageError> {
        let stmt = build_sessions_select(query, ctx);
        let (sql, values) = stmt.build_rusqlite(SqliteQueryBuilder);
        let mut prepared = self.conn.prepare(&sql)?;
        let mapped = prepared.query_map(&*values.as_params(), RawSessionQueryRow::from_row)?;
        let raw_rows = mapped.collect::<Result<Vec<_>, _>>()?;
        raw_rows
            .into_iter()
            .map(RawSessionQueryRow::into_row)
            .collect()
    }
}
