//! Uniform broker read queries and piggybacked caller awareness computation.

use std::collections::BTreeSet;

use crate::core::{
    CallerAwareness, CommandEnvelope, DomainError, PendingOutboundSummary, Query, QueryResponse,
    RecipientStatus, SessionId, TimestampMs, append_awareness_footer,
    compute_unread_alert_in_seconds, glob_match,
};
use crate::storage::{
    BrokerStore, CallerAwarenessOrder, CallerAwarenessRequest, RawCallerAwareness,
    StorageQueryContext,
};

use super::service::{BrokerError, BrokerService};

/// Pure projection turning storage-level [`RawCallerAwareness`] into [`CallerAwareness`]
/// with live in-process listener upgrades and configured channel filtering.
fn project_caller_awareness(
    raw: RawCallerAwareness,
    pending_outbound_aged_total: Option<usize>,
    now: TimestampMs,
    active_listeners: &BTreeSet<SessionId>,
    include_outbound: bool,
    include_inbound: bool,
) -> Option<CallerAwareness> {
    let (pending_outbound, pending_outbound_total, pending_outbound_aged_total) =
        if include_outbound {
            let items = raw
                .pending_outbound
                .into_iter()
                .map(|item| {
                    let recipient_status = if active_listeners.contains(&item.to_session) {
                        RecipientStatus::Listening
                    } else {
                        item.recipient_status
                    };
                    PendingOutboundSummary {
                        message_id: item.message_id,
                        to_session: item.to_session,
                        thread_id: item.thread_id,
                        age_seconds: item.age_seconds,
                        recipient_status,
                        unread_alert_in_seconds: compute_unread_alert_in_seconds(
                            item.unread_alert_at,
                            item.unread_alert_sent_at,
                            now,
                        ),
                    }
                })
                .collect();
            (
                items,
                raw.pending_outbound_total,
                pending_outbound_aged_total,
            )
        } else {
            (Vec::new(), 0, None)
        };
    let pending_inbound_count = if include_inbound {
        raw.pending_inbound_count
    } else {
        0
    };

    let awareness = CallerAwareness {
        pending_outbound,
        pending_outbound_total,
        pending_outbound_aged_total,
        pending_inbound_count,
    };
    (!awareness.is_empty()).then_some(awareness)
}

/// Rejects message-body queries whose explicit `from_session` / `to_session` filters
/// exclude `caller` from participating on either side.
///
/// Applied uniformly in [`BrokerService::query`] so HTTP and MCP share one canonical check.
pub fn validate_message_body_scope(query: &Query, caller: &SessionId) -> Result<(), DomainError> {
    if !query.effective_include_body() {
        return Ok(());
    }
    let Some(filter) = query.messages.as_ref() else {
        return Ok(());
    };
    let from_allows_caller = filter
        .from_session
        .as_deref()
        .is_none_or(|pattern| glob_match(pattern, caller.as_str()));
    let to_allows_caller = filter
        .to_session
        .as_deref()
        .is_none_or(|pattern| glob_match(pattern, caller.as_str()));
    if !from_allows_caller && !to_allows_caller {
        return Err(DomainError::ForbiddenMessageBodyScope {
            session_id: caller.clone(),
        });
    }
    Ok(())
}

impl BrokerService {
    /// Returns `true` when at least one piggybacked awareness channel/footer is enabled.
    pub(super) const fn awareness_enabled(&self) -> bool {
        self.display.outbound_unread_footer || self.display.inbound_unread_footer
    }

    /// Computes piggybacked [`CallerAwareness`] against an already-locked [`BrokerStore`],
    /// short-circuiting cleanly when awareness is disabled.
    pub(super) fn compute_caller_awareness_locked(
        &self,
        store: &dyn BrokerStore,
        caller: &SessionId,
        now: TimestampMs,
        active_listeners: &BTreeSet<SessionId>,
    ) -> Result<Option<CallerAwareness>, BrokerError> {
        if !self.awareness_enabled() {
            return Ok(None);
        }
        // Keep structured `caller_awareness.pending_outbound` JSON unfiltered by
        // `display.outbound_unread_min_age_seconds` so agents see unconsumed sends
        // immediately; human-facing footers apply `outbound_unread_min_age_seconds`
        // during rendering in `build_caller_awareness_footer`.
        let request = CallerAwarenessRequest {
            session_id: caller,
            now,
            session_ttl_seconds: self.sessions_config.ttl_seconds,
            min_age_seconds: 0,
            max_items: if self.display.outbound_unread_footer {
                self.display.outbound_unread_max_items
            } else {
                0
            },
            order: CallerAwarenessOrder::OldestFirst,
        };
        let raw = store.caller_awareness(&request)?;
        // When `pending_outbound` is truncated and every returned (oldest-first) item already
        // meets `outbound_unread_min_age_seconds`, compute the aged total via one bounded
        // covering-index lookup so younger truncated messages never inflate footer totals or
        // `+N more` overflow counts.
        let pending_outbound_aged_total = if self.display.outbound_unread_footer
            && self.display.outbound_unread_min_age_seconds > 0
            && raw.pending_outbound_total > raw.pending_outbound.len()
            && raw.pending_outbound.last().is_some_and(|item| {
                item.age_seconds >= self.display.outbound_unread_min_age_seconds
            }) {
            let aged_request = CallerAwarenessRequest {
                min_age_seconds: self.display.outbound_unread_min_age_seconds,
                max_items: 1,
                ..request
            };
            let aged = store.caller_awareness(&aged_request)?;
            (aged.pending_outbound_total < raw.pending_outbound_total)
                .then_some(aged.pending_outbound_total)
        } else {
            None
        };
        Ok(project_caller_awareness(
            raw,
            pending_outbound_aged_total,
            now,
            active_listeners,
            self.display.outbound_unread_footer,
            self.display.inbound_unread_footer,
        ))
    }

    /// Computes a strictly read-only, bounded [`CallerAwareness`] snapshot for `caller` at `now`,
    /// enriching recipient liveness with live `WakeupHub` and `PushChannelRegistry` state.
    ///
    /// Returns `Ok(None)` when both awareness channels are disabled, when nothing is pending,
    /// or when the backing store does not implement relational awareness queries.
    pub async fn compute_caller_awareness(
        &self,
        caller: &SessionId,
        now: TimestampMs,
    ) -> Result<Option<CallerAwareness>, BrokerError> {
        if !self.awareness_enabled() {
            return Ok(None);
        }
        let active_listeners = self.active_listeners();
        let store = self.store.lock().await;
        self.compute_caller_awareness_locked(&**store, caller, now, &active_listeners)
    }

    /// Appends the formatted caller awareness footer onto `rendered` when both `rendered`
    /// and `awareness` are present and configured footers produce output.
    pub(super) fn attach_awareness_footer(
        &self,
        rendered: Option<String>,
        awareness: Option<&CallerAwareness>,
    ) -> Option<String> {
        rendered.map(|text| append_awareness_footer(&text, awareness, &self.display))
    }

    /// Executes a strictly read-only, non-destructive uniform [`Query`] across sessions,
    /// messages, threads, or summary buckets, joining live in-process liveness and attaching
    /// optional piggybacked [`CallerAwareness`] when `caller_session` is known.
    ///
    /// Never mutates message delivery state or triggers `WakeupHub` / `PushChannelRegistry`.
    pub async fn query(
        &self,
        query: Query,
        caller_session: Option<&SessionId>,
    ) -> Result<CommandEnvelope<QueryResponse>, BrokerError> {
        query.validate()?;
        if query.effective_include_body() {
            let Some(caller) = caller_session else {
                return Err(BrokerError::Domain(DomainError::SessionNotBound));
            };
            validate_message_body_scope(&query, caller)?;
        }
        let now = self.clock.now_ms()?;
        let active_listeners = self.active_listeners();
        let ctx = StorageQueryContext::new(now, self.sessions_config.ttl_seconds)
            .with_caller(caller_session)
            .with_default_exclude_self(false)
            .with_active_listeners(&active_listeners);

        let (response, awareness) = {
            let store = self.store.lock().await;
            let response = store.query(&query, &ctx)?;
            let awareness = match caller_session {
                Some(caller) => {
                    self.compute_caller_awareness_locked(&**store, caller, now, &active_listeners)?
                }
                None => None,
            };
            (response, awareness)
        };

        Ok(CommandEnvelope::with_awareness(response, awareness))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use crate::core::{MessageFilter, QueryView};
    use crate::storage::InMemoryStore;

    use super::*;

    #[tokio::test]
    async fn broker_query_enforces_forbidden_message_body_scope_uniformly() {
        let config = crate::config::load_shipped_defaults().unwrap().config;
        let broker = BrokerService::new(
            Box::new(InMemoryStore::new()),
            config.sessions,
            config.display,
        );
        let hank = SessionId::parse("hank").unwrap();
        let eve = SessionId::parse("eve").unwrap();

        let foreign_body_query = Query::messages(MessageFilter {
            from_session: Some("hank".to_owned()),
            to_session: Some("agnes".to_owned()),
            ..MessageFilter::default()
        });
        let err = broker
            .query(foreign_body_query.clone(), Some(&eve))
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            BrokerError::Domain(DomainError::ForbiddenMessageBodyScope { ref session_id })
                if session_id == &eve
        ));

        // Participant `hank` is allowed.
        assert!(broker.query(foreign_body_query, Some(&hank)).await.is_ok());

        // Non-participant `eve` is allowed when `include_body` is false.
        let metadata_query = Query {
            view: QueryView::Messages,
            messages: Some(MessageFilter {
                from_session: Some("hank".to_owned()),
                to_session: Some("agnes".to_owned()),
                ..MessageFilter::default()
            }),
            include_body: false,
            ..Query::default()
        };
        assert!(broker.query(metadata_query, Some(&eve)).await.is_ok());
    }
}
