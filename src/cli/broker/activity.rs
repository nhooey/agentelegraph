//! Operator `agentelegraph activity` CLI subcommand projecting live conversations and waiting
//! requests over `POST /query`.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::ExitCode;

use agentelegraph::client::BrokerResponse;
use agentelegraph::config::FlagOverrides;
use agentelegraph::core::{
    AckState, ActivityQuery, ActivitySnapshot, ConversationActivityRow, DEFAULT_ACTIVITY_LIMIT,
    DEFAULT_ACTIVITY_WINDOW_SECONDS, DeliveryState, MAX_ACTIVITY_LIMIT, MAX_QUERY_LIMIT,
    MessageFilter, MessageId, MessageQueryRow, Query, QueryResponse, QuerySort, QueryView,
    RecipientStatus, SessionId, TimestampMs, WaitingRequestRow, elapsed_ms_since,
    format_activity_snapshot,
};
use agentelegraph::util::{StdoutTerminalEnv, now_unix_ms};

use super::{
    BrokerCliContext, EmitOptions, emit_broker_response, open_broker_client, report_client_error,
};

/// Parsed arguments for `agentelegraph activity`.
#[derive(Debug, Clone, Default)]
pub struct ActivityCliArgs {
    pub window_seconds: Option<u64>,
    pub waiting_only: bool,
    pub limit: Option<usize>,
    pub json: bool,
}

/// Validates [`ActivityCliArgs`] and builds the bounded [`ActivityQuery`].
///
/// Rejects `--limit 0` cleanly rather than returning empty sections silently.
pub fn resolve_activity_query(args: &ActivityCliArgs) -> Result<ActivityQuery, String> {
    if args.limit == Some(0) {
        return Err("invalid --limit: must be at least 1".to_owned());
    }
    Ok(ActivityQuery {
        window_seconds: args
            .window_seconds
            .unwrap_or(DEFAULT_ACTIVITY_WINDOW_SECONDS),
        waiting_only: args.waiting_only,
        limit: args
            .limit
            .unwrap_or(DEFAULT_ACTIVITY_LIMIT)
            .min(MAX_ACTIVITY_LIMIT),
    })
}

/// Builds the metadata-only `POST /query` request backing active conversation projection.
///
/// Sorts by [`QuerySort::LastSeenDesc`] so the 1,000 most recently active messages are always
/// returned even on long-lived brokers with more than `MAX_QUERY_LIMIT` historical rows.
#[must_use]
pub fn build_activity_broker_query() -> Query {
    Query {
        view: QueryView::Messages,
        sessions: None,
        messages: None,
        group_by: None,
        sort: Some(QuerySort::LastSeenDesc),
        limit: Some(MAX_QUERY_LIMIT),
        include_body: false,
    }
}

/// Builds the dedicated metadata-only `POST /query` request backing waiting-request projection.
///
/// Filters to non-revoked, non-terminal-ack messages sorted oldest-first (`QuerySort::AgeDesc`)
/// so the oldest stuck pending/unacked requests are never evicted by newer traffic above 1,000
/// messages.
#[must_use]
pub fn build_activity_waiting_query() -> Query {
    Query {
        view: QueryView::Messages,
        sessions: None,
        messages: Some(MessageFilter {
            state: vec![DeliveryState::Pending, DeliveryState::Delivered],
            ack_state: vec![AckState::Unacked, AckState::Accepted, AckState::Started],
            ..MessageFilter::default()
        }),
        group_by: None,
        sort: Some(QuerySort::AgeDesc),
        limit: Some(MAX_QUERY_LIMIT),
        include_body: false,
    }
}

/// Merges and deduplicates rows from the recent-activity and oldest-waiting queries by
/// [`MessageId`] so both active conversations and oldest stuck requests are preserved.
#[must_use]
pub fn merge_activity_rows(
    recent_rows: Vec<MessageQueryRow>,
    waiting_rows: Vec<MessageQueryRow>,
) -> Vec<MessageQueryRow> {
    let mut by_id: BTreeMap<MessageId, MessageQueryRow> = BTreeMap::new();
    for row in recent_rows.into_iter().chain(waiting_rows) {
        by_id.entry(row.id).or_insert(row);
    }
    by_id.into_values().collect()
}

fn row_activity_at(row: &MessageQueryRow) -> TimestampMs {
    let mut latest = row.created_at;
    if let Some(at) = row.delivered_at {
        latest = latest.max(at);
    }
    if let Some(at) = row.revoked_at {
        latest = latest.max(at);
    }
    if let Some(at) = row.ack_updated_at_ms {
        latest = latest.max(at);
    }
    latest
}

fn infer_snapshot_now(rows: &[MessageQueryRow], fallback_now: TimestampMs) -> TimestampMs {
    rows.iter()
        .map(|row| {
            let age_ms = i64::try_from(row.age_seconds.saturating_mul(1_000)).unwrap_or(i64::MAX);
            let candidate = TimestampMs::new(row.created_at.as_i64().saturating_add(age_ms))
                .ok()
                .unwrap_or(row.created_at);
            candidate.max(row_activity_at(row))
        })
        .max()
        .unwrap_or(fallback_now)
}

fn is_row_waiting(row: &MessageQueryRow, all_rows: &[MessageQueryRow]) -> bool {
    match row.state {
        DeliveryState::QueuedForPeer | DeliveryState::Pending => true,
        DeliveryState::Revoked => false,
        DeliveryState::Delivered => {
            if row.ack_state.is_terminal() {
                return false;
            }
            if row.require_ack {
                return true;
            }
            let Some(ref thread_id) = row.thread_id else {
                return false;
            };
            !all_rows.iter().any(|candidate| {
                candidate.id > row.id
                    && candidate.from_session == row.to_session
                    && candidate.to_session == row.from_session
                    && candidate.thread_id.as_deref() == Some(thread_id.as_str())
                    && candidate.state != DeliveryState::Revoked
                    && candidate.created_at >= row.created_at
            })
        }
    }
}

/// Projects metadata-only [`MessageQueryRow`] records returned by `POST /query` into a strictly
/// metadata-only [`ActivitySnapshot`] matching the broker's activity semantics.
#[must_use]
pub fn project_activity_snapshot(
    rows: &[MessageQueryRow],
    query: &ActivityQuery,
    fallback_now: TimestampMs,
) -> ActivitySnapshot {
    let now = infer_snapshot_now(rows, fallback_now);
    let limit = query.effective_limit();
    if limit == 0 {
        return ActivitySnapshot {
            generated_at: now,
            window_seconds: query.window_seconds,
            waiting_only: query.waiting_only,
            conversations: Vec::new(),
            waiting_requests: Vec::new(),
        };
    }

    let conversations = if query.waiting_only {
        Vec::new()
    } else {
        project_active_conversations(rows, query.cutoff(now), now, limit)
    };
    let waiting_requests = project_waiting_requests(rows, now, limit);

    ActivitySnapshot {
        generated_at: now,
        window_seconds: query.window_seconds,
        waiting_only: query.waiting_only,
        conversations,
        waiting_requests,
    }
}

fn project_active_conversations(
    rows: &[MessageQueryRow],
    cutoff: TimestampMs,
    now: TimestampMs,
    limit: usize,
) -> Vec<ConversationActivityRow> {
    struct GroupAcc {
        message_count: usize,
        latest_activity_at: TimestampMs,
        latest_id: MessageId,
        latest_status: DeliveryState,
    }

    let mut groups: BTreeMap<(SessionId, SessionId, Option<String>), GroupAcc> = BTreeMap::new();
    for row in rows {
        let activity_at = row_activity_at(row);
        if activity_at < cutoff {
            continue;
        }
        let key = (
            row.from_session.clone(),
            row.to_session.clone(),
            row.thread_id.clone(),
        );
        groups
            .entry(key)
            .and_modify(|acc| {
                acc.message_count = acc.message_count.saturating_add(1);
                if (activity_at, row.id) > (acc.latest_activity_at, acc.latest_id) {
                    acc.latest_activity_at = activity_at;
                    acc.latest_id = row.id;
                    acc.latest_status = row.state;
                }
            })
            .or_insert(GroupAcc {
                message_count: 1,
                latest_activity_at: activity_at,
                latest_id: row.id,
                latest_status: row.state,
            });
    }

    let mut projected: Vec<ConversationActivityRow> = groups
        .into_iter()
        .map(
            |((from_session, to_session, thread_id), acc)| ConversationActivityRow {
                from_session,
                to_session,
                thread_id,
                message_count: acc.message_count,
                latest_status: acc.latest_status,
                last_activity_at: acc.latest_activity_at,
                idle_ms: elapsed_ms_since(now, acc.latest_activity_at),
            },
        )
        .collect();

    projected.sort_by(|a, b| {
        b.last_activity_at
            .cmp(&a.last_activity_at)
            .then_with(|| a.from_session.cmp(&b.from_session))
            .then_with(|| a.to_session.cmp(&b.to_session))
            .then_with(|| a.thread_id.cmp(&b.thread_id))
    });
    projected.truncate(limit);
    projected
}

fn project_waiting_requests(
    rows: &[MessageQueryRow],
    now: TimestampMs,
    limit: usize,
) -> Vec<WaitingRequestRow> {
    let mut waiting: Vec<WaitingRequestRow> = rows
        .iter()
        .filter(|row| is_row_waiting(row, rows))
        .map(|row| WaitingRequestRow {
            message_id: row.id,
            from_session: row.from_session.clone(),
            to_session: row.to_session.clone(),
            thread_id: row.thread_id.clone(),
            delivery_state: row.state,
            ack_state: row.ack_state,
            ack_expired: row.ack_expired,
            delivery_attempts: row.delivery_attempts,
            waiting_ms: elapsed_ms_since(now, row.created_at),
            recipient_status: row.recipient_status.unwrap_or(RecipientStatus::Stale),
        })
        .collect();

    waiting.sort_by(|a, b| {
        b.waiting_ms
            .cmp(&a.waiting_ms)
            .then_with(|| a.message_id.cmp(&b.message_id))
    });
    waiting.truncate(limit);
    waiting
}

pub async fn run(
    config_path: Option<&Path>,
    flags: &FlagOverrides,
    args: &ActivityCliArgs,
) -> ExitCode {
    let activity_query = match resolve_activity_query(args) {
        Ok(query) => query,
        Err(err) => {
            eprintln!("activity error: {err}");
            return ExitCode::FAILURE;
        }
    };

    let BrokerCliContext { client, .. } = match open_broker_client(config_path, flags) {
        Ok(ctx) => ctx,
        Err(code) => return code,
    };

    let recent_query = build_activity_broker_query();
    let waiting_query = build_activity_waiting_query();

    let (recent_res, waiting_res) =
        tokio::join!(client.query(&recent_query), client.query(&waiting_query));
    let recent_resp = match recent_res {
        Ok(resp) => resp,
        Err(err) => return report_client_error(&err),
    };
    let waiting_resp = match waiting_res {
        Ok(resp) => resp,
        Err(err) => return report_client_error(&err),
    };

    let fallback_now = match TimestampMs::new(now_unix_ms().max(0)) {
        Ok(ts) => ts,
        Err(err) => {
            eprintln!("activity error: invalid system clock: {err}");
            return ExitCode::FAILURE;
        }
    };

    let projected_resp: BrokerResponse<ActivitySnapshot> =
        match (recent_resp.body, waiting_resp.body) {
            (Ok(recent_env), Ok(waiting_env)) => {
                let QueryResponse::Messages(recent_rows) = recent_env.data else {
                    eprintln!(
                        "activity error: unexpected query response view `{}`",
                        recent_env.data.view()
                    );
                    return ExitCode::FAILURE;
                };
                let QueryResponse::Messages(waiting_rows) = waiting_env.data else {
                    eprintln!(
                        "activity error: unexpected query response view `{}`",
                        waiting_env.data.view()
                    );
                    return ExitCode::FAILURE;
                };
                let merged = merge_activity_rows(recent_rows, waiting_rows);
                let snapshot = project_activity_snapshot(&merged, &activity_query, fallback_now);
                BrokerResponse {
                    url: recent_resp.url,
                    status_code: recent_resp.status_code,
                    body: Ok(snapshot),
                }
            }
            (Err(api_err), _) => BrokerResponse {
                url: recent_resp.url,
                status_code: recent_resp.status_code,
                body: Err(api_err),
            },
            (_, Err(api_err)) => BrokerResponse {
                url: waiting_resp.url,
                status_code: waiting_resp.status_code,
                body: Err(api_err),
            },
        };

    emit_broker_response(
        &projected_resp,
        &EmitOptions {
            command: "activity",
            json: args.json,
            display: None,
            awareness: None,
            error_hint: None,
        },
        |snapshot| {
            let target = StdoutTerminalEnv::detect().terminal_table_target();
            format_activity_snapshot(snapshot, target)
        },
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use agentelegraph::core::AckState;

    use super::*;

    fn sid(raw: &str) -> SessionId {
        SessionId::parse(raw).unwrap()
    }

    fn mid(id: i64) -> MessageId {
        MessageId::new(id).unwrap()
    }

    fn ts(ms: i64) -> TimestampMs {
        TimestampMs::new(ms).unwrap()
    }

    #[allow(clippy::too_many_arguments)]
    fn msg_row(
        id: i64,
        from: &str,
        to: &str,
        thread: Option<&str>,
        state: DeliveryState,
        created_at: i64,
        delivered_at: Option<i64>,
        age_seconds: u64,
        ack_state: AckState,
        require_ack: bool,
        ack_expired: bool,
        recipient_status: RecipientStatus,
    ) -> MessageQueryRow {
        MessageQueryRow {
            id: mid(id),
            from_session: sid(from),
            to_session: sid(to),
            thread_id: thread.map(ToOwned::to_owned),
            idempotency_key: None,
            body: None,
            metadata: BTreeMap::new(),
            state,
            created_at: ts(created_at),
            delivered_at: delivered_at.map(ts),
            revoked_at: None,
            age_seconds,
            sender_status: Some(RecipientStatus::Listening),
            recipient_status: Some(recipient_status),
            ack_state,
            ack_updated_at_ms: None,
            ack_note: None,
            require_ack,
            ack_timeout_seconds: require_ack.then_some(60),
            ack_deadline_at_ms: None,
            delivery_attempts: u32::from(delivered_at.is_some()),
            ack_expired,
            unread_alert_at: None,
            unread_alert_sent_at: None,
            ack_expiry_alert_sent_at: None,
            unread_surfaced_at: None,
            unread_resolved_notified_at: None,
        }
    }

    #[test]
    fn project_activity_snapshot_handles_empty_window_replies_and_waiting_order() {
        let now = 1_700_004_000_000_i64;
        let empty = project_activity_snapshot(&[], &ActivityQuery::default(), ts(now));
        assert_eq!(empty.generated_at, ts(now));
        assert!(empty.conversations.is_empty());
        assert!(empty.waiting_requests.is_empty());

        let rows = vec![
            // Outside 3600s window, ack expired -> excluded from conversations, first in waiting.
            msg_row(
                1,
                "hank",
                "agnes",
                Some("CrashTask"),
                DeliveryState::Delivered,
                now - 3_900_000,
                Some(now - 3_899_000),
                3_900,
                AckState::Unacked,
                true,
                true,
                RecipientStatus::Stale,
            ),
            // Threaded request + reply -> excluded from waiting.
            msg_row(
                2,
                "hank",
                "agnes",
                Some("Deploy"),
                DeliveryState::Delivered,
                now - 600_000,
                Some(now - 595_000),
                600,
                AckState::Unacked,
                false,
                false,
                RecipientStatus::Stale,
            ),
            msg_row(
                3,
                "agnes",
                "hank",
                Some("Deploy"),
                DeliveryState::Delivered,
                now - 590_000,
                Some(now - 585_000),
                590,
                AckState::Finished,
                false,
                false,
                RecipientStatus::Idle,
            ),
            // Unthreaded pending -> waiting.
            msg_row(
                4,
                "ops",
                "hank",
                None,
                DeliveryState::Pending,
                now - 12_000,
                None,
                12,
                AckState::Unacked,
                false,
                false,
                RecipientStatus::Idle,
            ),
            // Revoked -> excluded from waiting, included in conversation count.
            msg_row(
                5,
                "ops",
                "hank",
                None,
                DeliveryState::Revoked,
                now - 12_000,
                None,
                12,
                AckState::Unacked,
                false,
                false,
                RecipientStatus::Idle,
            ),
        ];

        let snap = project_activity_snapshot(&rows, &ActivityQuery::default(), ts(0));
        assert_eq!(snap.generated_at, ts(now));
        assert!(
            snap.conversations
                .iter()
                .all(|c| c.thread_id.as_deref() != Some("CrashTask"))
        );
        let ops_hank = snap
            .conversations
            .iter()
            .find(|c| c.from_session.as_str() == "ops" && c.to_session.as_str() == "hank")
            .unwrap();
        assert_eq!(ops_hank.message_count, 2);
        assert_eq!(ops_hank.latest_status, DeliveryState::Revoked);
        assert_eq!(ops_hank.idle_ms, 12_000);

        let waiting_ids: Vec<i64> = snap
            .waiting_requests
            .iter()
            .map(|w| w.message_id.as_i64())
            .collect();
        assert_eq!(waiting_ids, vec![1, 4]);
        assert!(snap.waiting_requests[0].ack_expired);
        assert_eq!(snap.waiting_requests[0].waiting_ms, 3_900_000);
        assert_eq!(snap.waiting_requests[1].waiting_ms, 12_000);

        let waiting_only = project_activity_snapshot(
            &rows,
            &ActivityQuery {
                waiting_only: true,
                limit: 1,
                ..ActivityQuery::default()
            },
            ts(0),
        );
        assert!(waiting_only.conversations.is_empty());
        assert_eq!(waiting_only.waiting_requests.len(), 1);
        assert_eq!(waiting_only.waiting_requests[0].message_id, mid(1));

        // Verify the broker query requests newest-activity rows first and projection is
        // invariant to LastSeenDesc row ordering.
        let broker_query = build_activity_broker_query();
        assert_eq!(broker_query.view, QueryView::Messages);
        assert_eq!(broker_query.sort, Some(QuerySort::LastSeenDesc));
        assert_eq!(broker_query.limit, Some(MAX_QUERY_LIMIT));
        assert!(!broker_query.include_body);

        let mut desc_rows = rows;
        desc_rows.reverse();
        let desc_snap = project_activity_snapshot(&desc_rows, &ActivityQuery::default(), ts(0));
        assert_eq!(desc_snap, snap);
    }

    #[test]
    fn activity_waiting_query_uses_age_desc_merges_without_eviction_and_rejects_zero_limit() {
        let waiting_q = build_activity_waiting_query();
        assert_eq!(waiting_q.view, QueryView::Messages);
        assert_eq!(waiting_q.sort, Some(QuerySort::AgeDesc));
        assert_eq!(waiting_q.limit, Some(MAX_QUERY_LIMIT));
        assert!(!waiting_q.include_body);
        let filter = waiting_q.messages.unwrap();
        assert_eq!(
            filter.state,
            vec![DeliveryState::Pending, DeliveryState::Delivered]
        );
        assert_eq!(
            filter.ack_state,
            vec![AckState::Unacked, AckState::Accepted, AckState::Started]
        );

        // Zero limit is rejected cleanly.
        assert!(
            resolve_activity_query(&ActivityCliArgs {
                limit: Some(0),
                ..ActivityCliArgs::default()
            })
            .is_err()
        );
        assert_eq!(
            resolve_activity_query(&ActivityCliArgs {
                limit: Some(10),
                ..ActivityCliArgs::default()
            })
            .unwrap()
            .limit,
            10
        );

        // Merging recent + oldest-waiting rows deduplicates by MessageId and preserves oldest stuck row.
        let now = 1_700_004_000_000_i64;
        let oldest_stuck = msg_row(
            1,
            "hank",
            "agnes",
            Some("OldStuck"),
            DeliveryState::Pending,
            now - 7_200_000,
            None,
            7_200,
            AckState::Unacked,
            false,
            false,
            RecipientStatus::Stale,
        );
        let recent_msg = msg_row(
            1_500,
            "ops",
            "hank",
            Some("Recent"),
            DeliveryState::Delivered,
            now - 5_000,
            Some(now - 4_000),
            5,
            AckState::Finished,
            false,
            false,
            RecipientStatus::Listening,
        );
        let merged = merge_activity_rows(
            vec![recent_msg.clone()],
            vec![oldest_stuck.clone(), recent_msg],
        );
        assert_eq!(merged.len(), 2);
        let snap = project_activity_snapshot(&merged, &ActivityQuery::default(), ts(now));
        assert_eq!(snap.waiting_requests.len(), 1);
        assert_eq!(snap.waiting_requests[0].message_id, mid(1));
        assert_eq!(snap.conversations.len(), 1);
        assert_eq!(snap.conversations[0].thread_id.as_deref(), Some("Recent"));
    }
}
