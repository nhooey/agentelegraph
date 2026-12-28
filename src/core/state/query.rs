//! Pure in-memory uniform query engine and caller-awareness evaluator for [`BrokerState`],
//! matching `SqliteStore` semantics across all four [`QueryView`] projections.

use std::collections::{BTreeMap, BTreeSet};

use crate::core::alerts::classify_live_session_status;
use crate::core::filter::glob_match;
use crate::core::model::{
    AckState, DeliveryState, DeliveryStatus, DomainError, MessageId, MessageRecord,
    RecipientStatus, SessionId, SessionRecord, TimestampMs, classify_stored_recipient_status,
    elapsed_ms_since, message_activity_at,
};
use crate::core::query::{
    CallerAwarenessOrder, CallerAwarenessRequest, MessageFilter, MessageQueryRow, Query,
    QueryResponse, QuerySort, QueryView, RawCallerAwareness, RawPendingOutbound, SessionQueryRow,
    SessionSelector, StorageQueryContext, SummaryBucket, SummaryGroupBy, ThreadSummaryRow,
    age_cutoff_ms, is_remote_recipient_session, is_remote_sender_session, max_age_cutoff_ms,
};

use super::BrokerState;

impl BrokerState {
    /// Executes a strictly read-only, non-destructive uniform [`Query`] against the in-memory
    /// broker state with exact behavioral equivalence to `SqliteStore`.
    pub fn query(
        &self,
        query: &Query,
        ctx: &StorageQueryContext<'_>,
    ) -> Result<QueryResponse, DomainError> {
        query.validate()?;
        match query.view {
            QueryView::Sessions => Ok(QueryResponse::Sessions(self.query_sessions(query, ctx))),
            QueryView::Messages => Ok(QueryResponse::Messages(self.query_messages(query, ctx)?)),
            QueryView::Threads => Ok(QueryResponse::Threads(self.query_threads(query, ctx))),
            QueryView::Summary => Ok(QueryResponse::Summary(self.query_summary(query, ctx))),
        }
    }

    /// Returns a strictly read-only, bounded snapshot of the caller's still-pending outbound
    /// messages alongside total pending outbound and inbound counts.
    #[must_use]
    pub fn caller_awareness(&self, request: &CallerAwarenessRequest<'_>) -> RawCallerAwareness {
        let pending_inbound_count = self
            .messages
            .values()
            .filter(|msg| msg.status.is_pending() && msg.to_session == *request.session_id)
            .count();

        if request.max_items == 0 {
            return RawCallerAwareness {
                pending_outbound: Vec::new(),
                pending_outbound_total: 0,
                pending_inbound_count,
            };
        }

        let min_age_cutoff = (request.min_age_seconds > 0)
            .then(|| age_cutoff_ms(request.now, request.min_age_seconds));

        let mut matching: Vec<&MessageRecord> = self
            .messages
            .values()
            .filter(|msg| {
                matches!(
                    msg.status,
                    DeliveryStatus::QueuedForPeer | DeliveryStatus::Pending
                ) && msg.from_session == *request.session_id
                    && min_age_cutoff.is_none_or(|cutoff| msg.created_at.as_i64() <= cutoff)
            })
            .collect();

        let pending_outbound_total = matching.len();
        match request.order {
            CallerAwarenessOrder::OldestFirst => {
                matching.sort_by(|a, b| {
                    a.created_at
                        .cmp(&b.created_at)
                        .then_with(|| a.id.cmp(&b.id))
                });
            }
            CallerAwarenessOrder::NewestFirst => {
                matching.sort_by(|a, b| {
                    b.created_at
                        .cmp(&a.created_at)
                        .then_with(|| b.id.cmp(&a.id))
                });
            }
        }
        matching.truncate(request.max_items);

        let pending_outbound = matching
            .into_iter()
            .map(|msg| {
                let recipient = self.sessions.get(&msg.to_session);
                let delivery_state = msg.status.state();
                let recipient_status = if is_remote_recipient_session(
                    &msg.to_session,
                    delivery_state,
                    recipient.is_some(),
                ) {
                    None
                } else {
                    Some(classify_stored_recipient_status(
                        recipient.map(|s| s.last_seen_at),
                        recipient.and_then(|s| s.exited_at),
                        request.now,
                        request.session_ttl_seconds,
                    ))
                };
                RawPendingOutbound {
                    message_id: msg.id,
                    to_session: msg.to_session.clone(),
                    thread_id: msg.thread_id.clone(),
                    delivery_state,
                    created_at: msg.created_at,
                    age_seconds: elapsed_ms_since(request.now, msg.created_at) / 1_000,
                    recipient_status,
                    unread_alert_at: msg.unread_alert_at,
                    unread_alert_sent_at: msg.unread_alert_sent_at,
                    unread_surfaced_at: msg.unread_surfaced_at,
                }
            })
            .collect();

        RawCallerAwareness {
            pending_outbound,
            pending_outbound_total,
            pending_inbound_count,
        }
    }

    fn query_sessions(&self, query: &Query, ctx: &StorageQueryContext<'_>) -> Vec<SessionQueryRow> {
        let default_selector = SessionSelector::default();
        let selector = query.sessions.as_ref().unwrap_or(&default_selector);
        let effective_ttl = selector.ttl_seconds.unwrap_or(ctx.default_ttl_seconds);

        let mut unread_counts: BTreeMap<&SessionId, usize> = BTreeMap::new();
        for msg in self.messages.values() {
            if msg.status.is_pending() {
                *unread_counts.entry(&msg.to_session).or_insert(0) += 1;
            }
        }

        let mut rows: Vec<SessionQueryRow> = self
            .sessions
            .values()
            .filter_map(|session| {
                let status = classify_live_session_status(
                    Some(session),
                    ctx.active_listeners.contains(&session.session_id),
                    ctx.now,
                    effective_ttl,
                );
                matches_session_selector(session, status, selector, ctx).then(|| SessionQueryRow {
                    session_id: session.session_id.clone(),
                    vendor: session.vendor.clone(),
                    workspace: session.workspace.clone(),
                    description: session.description.clone(),
                    conversation_id: session.conversation_id.clone(),
                    metadata: session.metadata.clone(),
                    supports_claude_channel: session.supports_claude_channel,
                    mode: session.mode,
                    status,
                    registered_at: session.registered_at,
                    last_seen_at: session.last_seen_at,
                    unread_count: unread_counts.get(&session.session_id).copied().unwrap_or(0),
                })
            })
            .collect();

        match query.effective_sort() {
            QuerySort::SessionIdAsc | QuerySort::IdAsc => {
                rows.sort_by(|a, b| a.session_id.cmp(&b.session_id));
            }
            QuerySort::LastSeenDesc => {
                rows.sort_by(|a, b| {
                    b.last_seen_at
                        .cmp(&a.last_seen_at)
                        .then_with(|| a.session_id.cmp(&b.session_id))
                });
            }
            QuerySort::CreatedAsc | QuerySort::AgeDesc => {
                rows.sort_by(|a, b| {
                    a.registered_at
                        .cmp(&b.registered_at)
                        .then_with(|| a.session_id.cmp(&b.session_id))
                });
            }
            QuerySort::CreatedDesc => {
                rows.sort_by(|a, b| {
                    b.registered_at
                        .cmp(&a.registered_at)
                        .then_with(|| a.session_id.cmp(&b.session_id))
                });
            }
        }

        rows.truncate(query.effective_limit());
        rows
    }

    fn query_messages(
        &self,
        query: &Query,
        ctx: &StorageQueryContext<'_>,
    ) -> Result<Vec<MessageQueryRow>, DomainError> {
        let include_body = query.effective_include_body();
        if include_body && ctx.caller_session.is_none() {
            return Err(DomainError::SessionNotBound);
        }

        let default_filter = MessageFilter::default();
        let filter = query.messages.as_ref().unwrap_or(&default_filter);
        let ttl_seconds = effective_message_ttl_seconds(query, ctx);

        let mut rows: Vec<(TimestampMs, MessageQueryRow)> = self
            .messages
            .values()
            .filter_map(|msg| {
                let (sender_status, recipient_status) =
                    self.classify_message_party_statuses(msg, ctx, ttl_seconds);
                if !matches_message_filter(
                    msg,
                    sender_status,
                    recipient_status,
                    filter,
                    ctx,
                    include_body,
                ) {
                    return None;
                }
                let activity_at =
                    message_activity_at(msg.created_at, msg.status, msg.ack_updated_at_ms);
                let row = MessageQueryRow::from_record(
                    msg,
                    ctx.now,
                    sender_status,
                    recipient_status,
                    include_body,
                );
                Some((activity_at, row))
            })
            .collect();

        match query.effective_sort() {
            QuerySort::IdAsc => {
                rows.sort_by_key(|(_, a)| a.id);
            }
            QuerySort::CreatedDesc => {
                rows.sort_by(|(_, a), (_, b)| {
                    b.created_at
                        .cmp(&a.created_at)
                        .then_with(|| b.id.cmp(&a.id))
                });
            }
            QuerySort::CreatedAsc | QuerySort::AgeDesc => {
                rows.sort_by(|(_, a), (_, b)| {
                    a.created_at
                        .cmp(&b.created_at)
                        .then_with(|| a.id.cmp(&b.id))
                });
            }
            QuerySort::SessionIdAsc => {
                rows.sort_by(|(_, a), (_, b)| {
                    a.from_session
                        .cmp(&b.from_session)
                        .then_with(|| a.to_session.cmp(&b.to_session))
                        .then_with(|| b.created_at.cmp(&a.created_at))
                        .then_with(|| b.id.cmp(&a.id))
                });
            }
            QuerySort::LastSeenDesc => {
                rows.sort_by(|(act_a, a), (act_b, b)| {
                    act_b.cmp(act_a).then_with(|| b.id.cmp(&a.id))
                });
            }
        }

        rows.truncate(query.effective_limit());
        Ok(rows.into_iter().map(|(_, row)| row).collect())
    }

    fn query_threads(&self, query: &Query, ctx: &StorageQueryContext<'_>) -> Vec<ThreadSummaryRow> {
        let default_filter = MessageFilter::default();
        let filter = query.messages.as_ref().unwrap_or(&default_filter);
        let ttl_seconds = effective_message_ttl_seconds(query, ctx);

        type GroupKey = (Option<String>, Option<String>, Option<String>);
        struct GroupAcc {
            participants: BTreeSet<SessionId>,
            message_count: usize,
            queued_for_peer_count: usize,
            pending_count: usize,
            delivered_count: usize,
            revoked_count: usize,
            ack_expired_count: usize,
            first_activity_at: TimestampMs,
            last_activity_at: TimestampMs,
            latest_activity_at: TimestampMs,
            latest_message_id: MessageId,
            latest_from_session: SessionId,
            latest_to_session: SessionId,
            latest_state: DeliveryState,
            latest_ack_state: AckState,
        }

        let mut groups: BTreeMap<GroupKey, GroupAcc> = BTreeMap::new();

        for msg in self.messages.values() {
            let (sender_status, recipient_status) =
                self.classify_message_party_statuses(msg, ctx, ttl_seconds);
            if !matches_message_filter(msg, sender_status, recipient_status, filter, ctx, false) {
                continue;
            }

            let key = match msg.thread_id.as_ref() {
                Some(thread_id) => (Some(thread_id.clone()), None, None),
                None => {
                    let (peer_a, peer_b) = if msg.from_session <= msg.to_session {
                        (
                            msg.from_session.as_str().to_owned(),
                            msg.to_session.as_str().to_owned(),
                        )
                    } else {
                        (
                            msg.to_session.as_str().to_owned(),
                            msg.from_session.as_str().to_owned(),
                        )
                    };
                    (None, Some(peer_a), Some(peer_b))
                }
            };

            let activity_at =
                message_activity_at(msg.created_at, msg.status, msg.ack_updated_at_ms);
            let state = msg.status.state();
            let ack_expired = usize::from(msg.is_ack_expired(ctx.now));
            let queued_for_peer = usize::from(state == DeliveryState::QueuedForPeer);
            let pending = usize::from(state == DeliveryState::Pending);
            let delivered = usize::from(state == DeliveryState::Delivered);
            let revoked = usize::from(state == DeliveryState::Revoked);

            groups
                .entry(key)
                .and_modify(|acc| {
                    acc.participants.insert(msg.from_session.clone());
                    acc.participants.insert(msg.to_session.clone());
                    acc.message_count = acc.message_count.saturating_add(1);
                    acc.queued_for_peer_count =
                        acc.queued_for_peer_count.saturating_add(queued_for_peer);
                    acc.pending_count = acc.pending_count.saturating_add(pending);
                    acc.delivered_count = acc.delivered_count.saturating_add(delivered);
                    acc.revoked_count = acc.revoked_count.saturating_add(revoked);
                    acc.ack_expired_count = acc.ack_expired_count.saturating_add(ack_expired);
                    acc.first_activity_at = acc.first_activity_at.min(msg.created_at);
                    acc.last_activity_at = acc.last_activity_at.max(activity_at);
                    if (activity_at, msg.id) > (acc.latest_activity_at, acc.latest_message_id) {
                        acc.latest_activity_at = activity_at;
                        acc.latest_message_id = msg.id;
                        acc.latest_from_session = msg.from_session.clone();
                        acc.latest_to_session = msg.to_session.clone();
                        acc.latest_state = state;
                        acc.latest_ack_state = msg.ack_state;
                    }
                })
                .or_insert_with(|| {
                    let mut participants = BTreeSet::new();
                    participants.insert(msg.from_session.clone());
                    participants.insert(msg.to_session.clone());
                    GroupAcc {
                        participants,
                        message_count: 1,
                        queued_for_peer_count: queued_for_peer,
                        pending_count: pending,
                        delivered_count: delivered,
                        revoked_count: revoked,
                        ack_expired_count: ack_expired,
                        first_activity_at: msg.created_at,
                        last_activity_at: activity_at,
                        latest_activity_at: activity_at,
                        latest_message_id: msg.id,
                        latest_from_session: msg.from_session.clone(),
                        latest_to_session: msg.to_session.clone(),
                        latest_state: state,
                        latest_ack_state: msg.ack_state,
                    }
                });
        }

        struct SortableThreadRow {
            peer_a: Option<String>,
            peer_b: Option<String>,
            row: ThreadSummaryRow,
        }

        let mut rows: Vec<SortableThreadRow> = groups
            .into_iter()
            .map(|((thread_id, peer_a, peer_b), acc)| SortableThreadRow {
                peer_a,
                peer_b,
                row: ThreadSummaryRow {
                    thread_id,
                    participants: acc.participants.into_iter().collect(),
                    message_count: acc.message_count,
                    queued_for_peer_count: acc.queued_for_peer_count,
                    pending_count: acc.pending_count,
                    delivered_count: acc.delivered_count,
                    revoked_count: acc.revoked_count,
                    ack_expired_count: acc.ack_expired_count,
                    latest_message_id: acc.latest_message_id,
                    latest_from_session: acc.latest_from_session,
                    latest_to_session: acc.latest_to_session,
                    latest_state: acc.latest_state,
                    latest_ack_state: acc.latest_ack_state,
                    first_activity_at: acc.first_activity_at,
                    last_activity_at: acc.last_activity_at,
                    idle_seconds: elapsed_ms_since(ctx.now, acc.last_activity_at) / 1_000,
                },
            })
            .collect();

        match query.effective_sort() {
            QuerySort::IdAsc => {
                rows.sort_by_key(|a| a.row.latest_message_id);
            }
            QuerySort::LastSeenDesc => {
                rows.sort_by(|a, b| {
                    b.row
                        .last_activity_at
                        .cmp(&a.row.last_activity_at)
                        .then_with(|| b.row.latest_message_id.cmp(&a.row.latest_message_id))
                });
            }
            QuerySort::CreatedDesc => {
                rows.sort_by(|a, b| {
                    b.row
                        .first_activity_at
                        .cmp(&a.row.first_activity_at)
                        .then_with(|| b.row.latest_message_id.cmp(&a.row.latest_message_id))
                });
            }
            QuerySort::CreatedAsc | QuerySort::AgeDesc => {
                rows.sort_by(|a, b| {
                    a.row
                        .first_activity_at
                        .cmp(&b.row.first_activity_at)
                        .then_with(|| a.row.latest_message_id.cmp(&b.row.latest_message_id))
                });
            }
            QuerySort::SessionIdAsc => {
                rows.sort_by(|a, b| {
                    let primary_a = a
                        .row
                        .thread_id
                        .as_deref()
                        .or(a.peer_a.as_deref())
                        .unwrap_or("");
                    let primary_b = b
                        .row
                        .thread_id
                        .as_deref()
                        .or(b.peer_a.as_deref())
                        .unwrap_or("");
                    let secondary_a = a.peer_b.as_deref().unwrap_or("");
                    let secondary_b = b.peer_b.as_deref().unwrap_or("");
                    primary_a
                        .cmp(primary_b)
                        .then_with(|| secondary_a.cmp(secondary_b))
                        .then_with(|| a.row.latest_message_id.cmp(&b.row.latest_message_id))
                });
            }
        }

        rows.truncate(query.effective_limit());
        rows.into_iter().map(|entry| entry.row).collect()
    }

    fn query_summary(&self, query: &Query, ctx: &StorageQueryContext<'_>) -> Vec<SummaryBucket> {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();

        match query.effective_group_by() {
            SummaryGroupBy::CountsByVendor => {
                let default_selector = SessionSelector::default();
                let selector = query.sessions.as_ref().unwrap_or(&default_selector);
                let effective_ttl = selector.ttl_seconds.unwrap_or(ctx.default_ttl_seconds);
                for session in self.sessions.values() {
                    let status = classify_live_session_status(
                        Some(session),
                        ctx.active_listeners.contains(&session.session_id),
                        ctx.now,
                        effective_ttl,
                    );
                    if matches_session_selector(session, status, selector, ctx) {
                        *counts
                            .entry(session.vendor.as_label().to_owned())
                            .or_insert(0) += 1;
                    }
                }
            }
            group_by @ (SummaryGroupBy::UnreadBySender
            | SummaryGroupBy::UnreadByRecipient
            | SummaryGroupBy::CountsByState) => {
                let default_filter = MessageFilter::default();
                let filter = query.messages.as_ref().unwrap_or(&default_filter);
                let ttl_seconds = effective_message_ttl_seconds(query, ctx);
                let unread_only = matches!(
                    group_by,
                    SummaryGroupBy::UnreadBySender | SummaryGroupBy::UnreadByRecipient
                );
                for msg in self.messages.values() {
                    if unread_only
                        && !matches!(
                            msg.status,
                            DeliveryStatus::QueuedForPeer | DeliveryStatus::Pending
                        )
                    {
                        continue;
                    }
                    let (sender_status, recipient_status) =
                        self.classify_message_party_statuses(msg, ctx, ttl_seconds);
                    if !matches_message_filter(
                        msg,
                        sender_status,
                        recipient_status,
                        filter,
                        ctx,
                        false,
                    ) {
                        continue;
                    }
                    let key = match group_by {
                        SummaryGroupBy::UnreadBySender => msg.from_session.as_str(),
                        SummaryGroupBy::UnreadByRecipient => msg.to_session.as_str(),
                        SummaryGroupBy::CountsByState => msg.status.state().as_str(),
                        SummaryGroupBy::CountsByVendor => continue,
                    };
                    *counts.entry(key.to_owned()).or_insert(0) += 1;
                }
            }
        }

        let mut buckets: Vec<SummaryBucket> = counts
            .into_iter()
            .map(|(key, count)| SummaryBucket { key, count })
            .collect();

        match query.effective_sort() {
            QuerySort::CreatedDesc | QuerySort::LastSeenDesc => {
                buckets.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.key.cmp(&b.key)));
            }
            QuerySort::CreatedAsc | QuerySort::AgeDesc => {
                buckets.sort_by(|a, b| a.count.cmp(&b.count).then_with(|| a.key.cmp(&b.key)));
            }
            QuerySort::SessionIdAsc | QuerySort::IdAsc => {
                buckets.sort_by(|a, b| a.key.cmp(&b.key));
            }
        }

        buckets.truncate(query.effective_limit());
        buckets
    }

    fn classify_message_party_statuses(
        &self,
        msg: &MessageRecord,
        ctx: &StorageQueryContext<'_>,
        ttl_seconds: u64,
    ) -> (Option<RecipientStatus>, Option<RecipientStatus>) {
        let sender_session = self.sessions.get(&msg.from_session);
        let sender_status = if is_remote_sender_session(
            &msg.from_session,
            msg.origin_node.is_some(),
            sender_session.is_some(),
        ) {
            None
        } else {
            Some(classify_live_session_status(
                sender_session,
                ctx.active_listeners.contains(&msg.from_session),
                ctx.now,
                ttl_seconds,
            ))
        };

        let recipient_session = self.sessions.get(&msg.to_session);
        let recipient_status = if is_remote_recipient_session(
            &msg.to_session,
            msg.status.state(),
            recipient_session.is_some(),
        ) {
            None
        } else {
            Some(classify_live_session_status(
                recipient_session,
                ctx.active_listeners.contains(&msg.to_session),
                ctx.now,
                ttl_seconds,
            ))
        };

        (sender_status, recipient_status)
    }
}

fn effective_message_ttl_seconds(query: &Query, ctx: &StorageQueryContext<'_>) -> u64 {
    query
        .sessions
        .as_ref()
        .and_then(|s| s.ttl_seconds)
        .unwrap_or(ctx.default_ttl_seconds)
}

fn matches_session_selector(
    session: &SessionRecord,
    status: RecipientStatus,
    selector: &SessionSelector,
    ctx: &StorageQueryContext<'_>,
) -> bool {
    if selector.effective_exclude_self(ctx.default_exclude_self)
        && ctx
            .caller_session
            .is_some_and(|caller| *caller == session.session_id)
    {
        return false;
    }

    if selector
        .exclude_sessions
        .iter()
        .any(|excluded| excluded.trim() == session.session_id.as_str())
    {
        return false;
    }

    if let Some(pattern) = selector.session_id.as_deref()
        && !glob_match(pattern, session.session_id.as_str())
    {
        return false;
    }

    if let Some(pattern) = selector.conversation_id.as_deref()
        && !session
            .conversation_id
            .as_deref()
            .is_some_and(|id| glob_match(pattern, id))
    {
        return false;
    }

    if !selector.vendor.is_empty()
        && !selector
            .vendor
            .iter()
            .any(|v| v.as_label() == session.vendor.as_label())
    {
        return false;
    }

    if let Some(pattern) = selector.workspace.as_deref()
        && !glob_match(pattern, &session.workspace)
    {
        return false;
    }

    if !selector.mode.is_empty() && !selector.mode.contains(&session.mode) {
        return false;
    }

    if selector.status.is_empty() {
        if status == RecipientStatus::Stale {
            return false;
        }
    } else if !selector.status.contains(&status) {
        return false;
    }

    if let Some(window_seconds) = selector.last_seen_within_seconds {
        let recency_cutoff = ctx.now.saturating_sub_secs(window_seconds);
        if session.last_seen_at < recency_cutoff {
            return false;
        }
    }

    true
}

fn matches_message_filter(
    msg: &MessageRecord,
    sender_status: Option<RecipientStatus>,
    recipient_status: Option<RecipientStatus>,
    filter: &MessageFilter,
    ctx: &StorageQueryContext<'_>,
    caller_scoped_body: bool,
) -> bool {
    if !filter.state.is_empty() && !filter.state.contains(&msg.status.state()) {
        return false;
    }

    if let Some(pattern) = filter.from_session.as_deref()
        && !glob_match(pattern, msg.from_session.as_str())
    {
        return false;
    }

    if let Some(pattern) = filter.to_session.as_deref()
        && !glob_match(pattern, msg.to_session.as_str())
    {
        return false;
    }

    if caller_scoped_body && let Some(caller) = ctx.caller_session {
        if let Some(pattern) = filter.peer.as_deref() {
            let matches_as_sender =
                msg.from_session == *caller && glob_match(pattern, msg.to_session.as_str());
            let matches_as_recipient =
                msg.to_session == *caller && glob_match(pattern, msg.from_session.as_str());
            if !matches_as_sender && !matches_as_recipient {
                return false;
            }
        } else if msg.from_session != *caller && msg.to_session != *caller {
            return false;
        }
    } else if let Some(pattern) = filter.peer.as_deref()
        && !glob_match(pattern, msg.from_session.as_str())
        && !glob_match(pattern, msg.to_session.as_str())
    {
        return false;
    }

    if let Some(pattern) = filter.thread_id.as_deref()
        && !msg
            .thread_id
            .as_deref()
            .is_some_and(|thread| glob_match(pattern, thread))
    {
        return false;
    }

    if let Some(since_id) = filter.since_id
        && msg.id <= since_id
    {
        return false;
    }

    if let Some(after_ms) = filter.created_after_ms
        && msg.created_at < after_ms
    {
        return false;
    }

    if let Some(before_ms) = filter.created_before_ms
        && msg.created_at > before_ms
    {
        return false;
    }

    if let Some(after_ms) = filter.delivered_after_ms
        && !msg
            .status
            .delivered_at()
            .is_some_and(|delivered_at| delivered_at >= after_ms)
    {
        return false;
    }

    if let Some(before_ms) = filter.delivered_before_ms
        && !msg
            .status
            .delivered_at()
            .is_some_and(|delivered_at| delivered_at <= before_ms)
    {
        return false;
    }

    if let Some(min_age) = filter.min_age_seconds
        && min_age > 0
        && msg.created_at.as_i64() > age_cutoff_ms(ctx.now, min_age)
    {
        return false;
    }

    if let Some(max_age) = filter.max_age_seconds
        && msg.created_at.as_i64() < max_age_cutoff_ms(ctx.now, max_age)
    {
        return false;
    }

    if !filter.sender_status.is_empty()
        && !sender_status.is_some_and(|status| filter.sender_status.contains(&status))
    {
        return false;
    }

    if !filter.recipient_status.is_empty()
        && !recipient_status.is_some_and(|status| filter.recipient_status.contains(&status))
    {
        return false;
    }

    if !filter.ack_state.is_empty() && !filter.ack_state.contains(&msg.ack_state) {
        return false;
    }

    if let Some(expired) = filter.ack_expired
        && msg.is_ack_expired(ctx.now) != expired
    {
        return false;
    }

    true
}
