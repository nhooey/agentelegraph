//! Indexed relational query and caller-awareness execution for [`SqliteStore`]
//! built with `sea-query` (`SqliteQueryBuilder`) and `sea-query-rusqlite` (`RusqliteBinder`).

mod awareness;
mod messages;
pub(super) mod schema;
mod sessions;
mod summary;
mod threads;

use crate::core::{Query, QueryResponse, QueryView};
#[cfg(test)]
use crate::storage::CallerAwarenessRequest;
use crate::storage::{StorageError, StorageQueryContext};

use super::SqliteStore;

impl SqliteStore {
    pub(super) fn query_sql(
        &self,
        query: &Query,
        ctx: &StorageQueryContext<'_>,
    ) -> Result<QueryResponse, StorageError> {
        query.validate()?;
        match query.view {
            QueryView::Sessions => Ok(QueryResponse::Sessions(
                self.query_sessions_sql(query, ctx)?,
            )),
            QueryView::Messages => Ok(QueryResponse::Messages(
                self.query_messages_sql(query, ctx)?,
            )),
            QueryView::Threads => Ok(QueryResponse::Threads(self.query_threads_sql(query, ctx)?)),
            QueryView::Summary => Ok(QueryResponse::Summary(self.query_summary_sql(query, ctx)?)),
        }
    }
}

#[cfg(test)]
pub(super) struct AwarenessQueryPlans {
    pub(super) outbound_count: Vec<String>,
    pub(super) outbound_rows: Vec<String>,
    pub(super) inbound_count: Vec<String>,
}

#[cfg(test)]
pub(super) struct ResolutionQueryPlans {
    pub(super) has_pending: Vec<String>,
    pub(super) select_pending: Vec<String>,
}

#[cfg(test)]
impl SqliteStore {
    fn explain_built_sql(
        &self,
        sql: &str,
        values: &sea_query_rusqlite::RusqliteValues,
    ) -> Result<Vec<String>, StorageError> {
        let explain_sql = format!("EXPLAIN QUERY PLAN {sql}");
        let mut stmt = self.conn.prepare(&explain_sql)?;
        let rows = stmt.query_map(&*values.as_params(), |row| row.get::<_, String>(3))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub(super) fn explain_query(
        &self,
        query: &Query,
        ctx: &StorageQueryContext<'_>,
    ) -> Result<Vec<String>, StorageError> {
        use sea_query::SqliteQueryBuilder;
        use sea_query_rusqlite::RusqliteBinder;

        query.validate()?;
        let (sql, values) = match query.view {
            QueryView::Sessions => {
                sessions::build_sessions_select(query, ctx).build_rusqlite(SqliteQueryBuilder)
            }
            QueryView::Messages => {
                messages::build_messages_select(query, ctx)?.build_rusqlite(SqliteQueryBuilder)
            }
            QueryView::Threads => {
                threads::build_threads_query(query, ctx).build_rusqlite(SqliteQueryBuilder)
            }
            QueryView::Summary => {
                summary::build_summary_select(query, ctx).build_rusqlite(SqliteQueryBuilder)
            }
        };
        self.explain_built_sql(&sql, &values)
    }

    pub(super) fn explain_caller_awareness(
        &self,
        request: &CallerAwarenessRequest<'_>,
    ) -> Result<AwarenessQueryPlans, StorageError> {
        use sea_query::SqliteQueryBuilder;
        use sea_query_rusqlite::RusqliteBinder;

        let (out_count_sql, out_count_vals) =
            awareness::build_pending_outbound_count_select(request)
                .build_rusqlite(SqliteQueryBuilder);
        let (out_rows_sql, out_rows_vals) = awareness::build_pending_outbound_rows_select(request)
            .build_rusqlite(SqliteQueryBuilder);
        let (in_count_sql, in_count_vals) = awareness::build_pending_inbound_count_select(request)
            .build_rusqlite(SqliteQueryBuilder);

        Ok(AwarenessQueryPlans {
            outbound_count: self.explain_built_sql(&out_count_sql, &out_count_vals)?,
            outbound_rows: self.explain_built_sql(&out_rows_sql, &out_rows_vals)?,
            inbound_count: self.explain_built_sql(&in_count_sql, &in_count_vals)?,
        })
    }

    pub(super) fn explain_pending_unread_resolutions(
        &self,
        from_session: &crate::core::SessionId,
    ) -> Result<ResolutionQueryPlans, StorageError> {
        use rusqlite::params;

        let explain_raw = |sql: &str| -> Result<Vec<String>, StorageError> {
            let explain_sql = format!("EXPLAIN QUERY PLAN {sql}");
            let mut stmt = self.conn.prepare(&explain_sql)?;
            let rows = stmt.query_map(params![from_session.as_str()], |row| {
                row.get::<_, String>(3)
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        };

        Ok(ResolutionQueryPlans {
            has_pending: explain_raw(super::messages::SQL_HAS_PENDING_UNREAD_RESOLUTIONS)?,
            select_pending: explain_raw(super::messages::SQL_SELECT_PENDING_UNREAD_RESOLUTIONS)?,
        })
    }
}
