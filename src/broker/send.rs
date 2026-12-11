//! Direct and filtered message dispatch, revocation, and wakeup signaling.

use crate::core::{
    DomainError, MessageBody, MessageId, MultiRecipientItem, RecipientStatus, RenderTarget,
    SendMessageInput, SendTarget, SessionFilter, SessionId, TimestampMs,
    check_recipient_count_guard, format_multi_message_with_style,
    format_outbound_confirmation_with_style, format_recipient_warning, format_revoke_with_style,
    resolve_send_target,
};
use crate::protocol::mcp::{
    RecipientDelivery, RevokeMessageParams, RevokeMessageResponse, SendMessageParams,
    SendMessageResponse, SentMessageSummary,
};
use crate::storage::StorageError;

use super::service::{BrokerError, BrokerService, now_ms};

/// Typed parameters for sending a message matched by a [`SessionFilter`].
#[derive(Debug, Clone)]
struct SendFilteredRequest {
    from_session: SessionId,
    filter: SessionFilter,
    min_recipients: usize,
    max_recipients: usize,
    dry_run: bool,
    thread_id: Option<String>,
    body: String,
    metadata: std::collections::BTreeMap<String, String>,
    now: TimestampMs,
}

impl BrokerService {
    pub async fn send_message(
        &self,
        params: SendMessageParams,
        bound_session: Option<&SessionId>,
    ) -> Result<SendMessageResponse, BrokerError> {
        let from_session = self
            .resolve_authorized_session(
                bound_session,
                params.from_session.as_deref(),
                params.session_secret.as_deref(),
            )
            .await?;
        let target = resolve_send_target(
            params.to_session.as_deref(),
            params.to_filter,
            params.min_recipients,
            params.max_recipients,
            params.dry_run,
        )?;
        let now = now_ms()?;

        match target {
            SendTarget::Single(to_session) => {
                self.send_single_message(
                    from_session,
                    to_session,
                    params.thread_id,
                    params.body,
                    params.metadata,
                    now,
                )
                .await
            }
            SendTarget::Filtered {
                filter,
                min_recipients,
                max_recipients,
                dry_run,
            } => {
                self.send_filtered_message(SendFilteredRequest {
                    from_session,
                    filter,
                    min_recipients,
                    max_recipients,
                    dry_run,
                    thread_id: params.thread_id,
                    body: params.body,
                    metadata: params.metadata,
                    now,
                })
                .await
            }
        }
    }

    async fn send_single_message(
        &self,
        from_session: SessionId,
        to_session: SessionId,
        thread_id: Option<String>,
        body: String,
        metadata: std::collections::BTreeMap<String, String>,
        now: TimestampMs,
    ) -> Result<SendMessageResponse, BrokerError> {
        let (message, recipient_last_seen_at, recipient_exited) = {
            let mut store = self.store.lock().await;
            let message = match store.send_message(SendMessageInput {
                from_session,
                to_session: to_session.clone(),
                thread_id,
                body,
                metadata,
                now,
            }) {
                Ok(msg) => msg,
                Err(StorageError::Domain(DomainError::UnknownTargetSession { target })) => {
                    let active_sessions = store
                        .list_sessions(now, self.sessions_config.ttl_seconds)
                        .map(|peers| peers.into_iter().map(|p| p.session_id).collect())
                        .unwrap_or_default();
                    return Err(BrokerError::UnknownTargetSession {
                        target,
                        active_sessions,
                    });
                }
                Err(err) => return Err(BrokerError::Storage(err)),
            };
            let (recipient_last_seen_at, recipient_exited) = store
                .get_session(&to_session)?
                .map_or((now, false), |record| {
                    (record.last_seen_at, record.exited_at.is_some())
                });
            (message, recipient_last_seen_at, recipient_exited)
        };

        let had_waiter = self.hub.has_active_waiter(&to_session);
        // Immediately wake any parked `wait_for_message` call.
        self.hub.notify(&to_session);
        // Push over Claude Code MCP Channels if the target has an active channel stream.
        let pushed_via_claude_channel = self.channels.push_message(&message).await;
        let has_listener =
            had_waiter || pushed_via_claude_channel || self.channels.has_subscriber(&to_session);
        let recipient_status = if !has_listener && recipient_exited {
            RecipientStatus::Stale
        } else {
            RecipientStatus::classify(
                has_listener,
                recipient_last_seen_at,
                now,
                self.sessions_config.ttl_seconds,
            )
        };
        let recipient_warning = format_recipient_warning(
            message.to_session.as_str(),
            recipient_status,
            recipient_last_seen_at,
            now,
            &self.display,
        );

        let base_rendered = format_outbound_confirmation_with_style(
            &self.display.outbound_prefix,
            message.to_session.as_str(),
            message.thread_id.as_deref(),
            message.id.as_i64(),
            &self.display,
            RenderTarget::Markdown,
        );
        let rendered = match &recipient_warning {
            Some(warning) => format!("{base_rendered}\n\n{warning}"),
            None => base_rendered,
        };

        Ok(SendMessageResponse {
            message: Some(SentMessageSummary::from(message)),
            pushed_via_claude_channel: Some(pushed_via_claude_channel),
            recipient_status: Some(recipient_status),
            recipient_last_seen_at: Some(recipient_last_seen_at),
            recipient_warning,
            deliveries: None,
            matched_sessions: None,
            recipients_count: None,
            dry_run: false,
            rendered,
        })
    }

    async fn send_filtered_message(
        &self,
        request: SendFilteredRequest,
    ) -> Result<SendMessageResponse, BrokerError> {
        let SendFilteredRequest {
            from_session,
            filter,
            min_recipients,
            max_recipients,
            dry_run,
            thread_id,
            body,
            metadata,
            now,
        } = request;
        let validated_body = MessageBody::parse(&body)?;
        let effective_ttl = filter
            .ttl_seconds
            .unwrap_or(self.sessions_config.ttl_seconds);
        let fetch_ttl = if filter.includes_stale() {
            u64::MAX
        } else {
            effective_ttl
        };

        let (matched_ids, enqueued) = {
            let mut store = self.store.lock().await;
            let candidates = store.list_sessions(now, fetch_ttl)?;
            let matched: Vec<(SessionId, TimestampMs)> = candidates
                .into_iter()
                .filter(|peer| {
                    let status = RecipientStatus::classify(
                        self.has_active_listener(&peer.session_id),
                        peer.last_seen_at,
                        now,
                        effective_ttl,
                    );
                    filter.matches(peer, status, Some(&from_session), true)
                })
                .map(|peer| (peer.session_id, peer.last_seen_at))
                .collect();

            let matched_ids: Vec<SessionId> = matched.iter().map(|(id, _)| id.clone()).collect();
            // Atomic guard check BEFORE enqueueing any messages.
            check_recipient_count_guard(&matched_ids, min_recipients, max_recipients)?;

            if dry_run {
                (matched_ids, Vec::new())
            } else {
                let mut enqueued = Vec::with_capacity(matched.len());
                for (to_session, last_seen_at) in matched {
                    let msg = store.send_message(SendMessageInput {
                        from_session: from_session.clone(),
                        to_session,
                        thread_id: thread_id.clone(),
                        body: validated_body.as_str().to_owned(),
                        metadata: metadata.clone(),
                        now,
                    })?;
                    enqueued.push((msg, last_seen_at));
                }
                (matched_ids, enqueued)
            }
        };

        if dry_run {
            let items: Vec<MultiRecipientItem<'_>> = matched_ids
                .iter()
                .map(|id| MultiRecipientItem {
                    session_id: id.as_str(),
                    message_id: None,
                })
                .collect();
            let rendered = format_multi_message_with_style(
                &self.display.outbound_prefix,
                &items,
                thread_id.as_deref(),
                "",
                true,
                &self.display,
                RenderTarget::Markdown,
            );
            let count = matched_ids.len();
            return Ok(SendMessageResponse {
                message: None,
                pushed_via_claude_channel: None,
                recipient_status: None,
                recipient_last_seen_at: None,
                recipient_warning: None,
                deliveries: Some(Vec::new()),
                matched_sessions: Some(matched_ids),
                recipients_count: Some(count),
                dry_run: true,
                rendered,
            });
        }

        let mut deliveries = Vec::with_capacity(enqueued.len());
        let mut warnings = Vec::new();
        for (message, recipient_last_seen_at) in enqueued {
            let had_waiter = self.hub.has_active_waiter(&message.to_session);
            self.hub.notify(&message.to_session);
            let pushed_via_claude_channel = self.channels.push_message(&message).await;
            let has_listener = had_waiter
                || pushed_via_claude_channel
                || self.channels.has_subscriber(&message.to_session);
            let recipient_status =
                RecipientStatus::classify(has_listener, recipient_last_seen_at, now, effective_ttl);
            let recipient_warning = format_recipient_warning(
                message.to_session.as_str(),
                recipient_status,
                recipient_last_seen_at,
                now,
                &self.display,
            );
            if let Some(ref warning) = recipient_warning {
                warnings.push(warning.clone());
            }
            deliveries.push(RecipientDelivery {
                message: SentMessageSummary::from(message),
                pushed_via_claude_channel,
                recipient_status,
                recipient_last_seen_at,
                recipient_warning,
            });
        }

        let items: Vec<MultiRecipientItem<'_>> = deliveries
            .iter()
            .map(|d| MultiRecipientItem {
                session_id: d.message.to_session.as_str(),
                message_id: Some(d.message.id.as_i64()),
            })
            .collect();
        let base_rendered = format_multi_message_with_style(
            &self.display.outbound_prefix,
            &items,
            thread_id.as_deref(),
            "",
            false,
            &self.display,
            RenderTarget::Markdown,
        );
        let rendered = if warnings.is_empty() {
            base_rendered
        } else {
            format!("{base_rendered}\n\n{}", warnings.join("\n"))
        };
        let count = matched_ids.len();

        Ok(SendMessageResponse {
            message: None,
            pushed_via_claude_channel: None,
            recipient_status: None,
            recipient_last_seen_at: None,
            recipient_warning: None,
            deliveries: Some(deliveries),
            matched_sessions: Some(matched_ids),
            recipients_count: Some(count),
            dry_run: false,
            rendered,
        })
    }

    /// Revokes a pending message previously sent by the authorized caller.
    pub async fn revoke_message(
        &self,
        params: RevokeMessageParams,
        bound_session: Option<&SessionId>,
    ) -> Result<RevokeMessageResponse, BrokerError> {
        let from_session = self
            .resolve_authorized_session(
                bound_session,
                params.from_session.as_deref(),
                params.session_secret.as_deref(),
            )
            .await?;
        let message_id = MessageId::new(params.message_id)?;
        let now = now_ms()?;

        let message = {
            let mut store = self.store.lock().await;
            store.revoke_message(&from_session, message_id, now)?
        };
        let rendered = format_revoke_with_style(
            message.to_session.as_str(),
            message.id.as_i64(),
            &self.display,
            RenderTarget::Markdown,
        );
        Ok(RevokeMessageResponse { message, rendered })
    }
}
