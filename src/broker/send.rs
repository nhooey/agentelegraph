//! Direct and filtered message dispatch, revocation, and wakeup signaling.

use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::channels::PushOutcome;
use crate::core::{
    ClientVendor, CommandEnvelope, DeliveryStatus, DomainError, IdempotencyKey, MAX_HISTORY_LIMIT,
    MAX_QUERY_LIMIT, MessageBody, MessageHistoryQuery, MessageId, MessageRecord,
    MultiRecipientItem, Query, QueryResponse, QueryView, RecipientStatus, RegisterInput,
    RegisterMode, RenderTarget, SendMessageInput, SendTarget, SessionFilter, SessionId,
    TimestampMs, check_recipient_count_guard, evaluate_broadcast_send, evaluate_direct_send,
    format_inbound_message_with_style, format_multi_message_with_style,
    format_outbound_confirmation_with_style, format_recipient_warning, format_revoke_with_style,
    normalize_optional_text, resolve_ack_lease, resolve_send_target, resolve_unread_alert_deadline,
    validate_idempotency_key, validate_user_message_metadata, validate_wait_reply_seconds,
};
use crate::protocol::mcp::{
    RecipientDelivery, RevokeMessageParams, RevokeMessageResponse, SendMessageParams,
    SendMessageResponse, SentMessageSummary, WaitMessageItem,
};
use crate::storage::{StorageError, StorageQueryContext};

use super::service::{BrokerError, BrokerService};
use super::wait::wait_heartbeat_interval;

/// Maximum wall-clock duration a foreground `send_message(..., wait_reply_seconds)` call may block.
pub const MAX_SYNC_REPLY_WAIT_SECONDS: u64 = 300;

/// Typed parameters for sending a single 1:1 message (with optional bounded reply wait).
#[derive(Debug, Clone)]
struct SendSingleRequest {
    from_session: SessionId,
    to_session: SessionId,
    thread_id: Option<String>,
    idempotency_key: Option<IdempotencyKey>,
    body: String,
    metadata: std::collections::BTreeMap<String, String>,
    require_ack: bool,
    ack_timeout_seconds: Option<u64>,
    unread_alert_at: Option<TimestampMs>,
    wait_reply_duration: Option<Duration>,
    now: TimestampMs,
}

/// Mutually exclusive outcome of the optional synchronous reply wait on `send_single_message`.
enum ReplyWaitOutcome {
    NotRequested,
    Received(Box<MessageRecord>),
    TimedOut,
    Cancelled,
}

fn resolve_reply_wait_duration(requested_seconds: u64, max_wait_seconds: u64) -> Duration {
    let ceiling = if max_wait_seconds == 0 {
        MAX_SYNC_REPLY_WAIT_SECONDS
    } else {
        max_wait_seconds.min(MAX_SYNC_REPLY_WAIT_SECONDS)
    };
    Duration::from_secs(requested_seconds.min(ceiling))
}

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
    require_ack: bool,
    ack_timeout_seconds: Option<u64>,
    unread_alert_at: Option<TimestampMs>,
    now: TimestampMs,
}

impl BrokerService {
    pub async fn send_message(
        &self,
        params: SendMessageParams,
        bound_session: Option<&(SessionId, u64)>,
    ) -> Result<CommandEnvelope<SendMessageResponse>, BrokerError> {
        self.send_message_with_cancel(params, bound_session, CancellationToken::new())
            .await
    }

    /// Sends a message with an explicit [`CancellationToken`] that can interrupt an in-flight
    /// synchronous `wait_reply_seconds` wait without rolling back the persisted outbound message.
    pub async fn send_message_with_cancel(
        &self,
        params: SendMessageParams,
        bound_session: Option<&(SessionId, u64)>,
        cancel: CancellationToken,
    ) -> Result<CommandEnvelope<SendMessageResponse>, BrokerError> {
        self.send_message_with_cancel_and_owner(params, bound_session, cancel, None)
            .await
    }

    /// Sends a message with an explicit [`CancellationToken`] and optional owning `Mcp-Session-Id`
    /// for any scoped `wait_reply_seconds` waiter.
    pub async fn send_message_with_cancel_and_owner(
        &self,
        params: SendMessageParams,
        bound_session: Option<&(SessionId, u64)>,
        cancel: CancellationToken,
        mcp_session_id: Option<&str>,
    ) -> Result<CommandEnvelope<SendMessageResponse>, BrokerError> {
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
        let idempotency_key = validate_idempotency_key(params.idempotency_key.as_deref(), &target)?;
        let wait_reply_seconds =
            validate_wait_reply_seconds(params.wait_reply_seconds, &target, params.dry_run)?;
        validate_user_message_metadata(&params.metadata)?;
        let _ = MessageBody::parse(&params.body)?;
        let (require_ack, ack_timeout_seconds) = resolve_ack_lease(
            params.require_ack.unwrap_or(false),
            params.ack_timeout_seconds,
            self.messages_config.default_ack_timeout_seconds,
        )?;
        let now = self.clock.now_ms()?;
        let unread_alert_at = resolve_unread_alert_deadline(
            params.notify_if_unread_after_seconds,
            self.messages_config.default_unread_alert_after_seconds,
            now,
        );

        match target {
            SendTarget::Single(to_session) => {
                let wait_reply_duration = wait_reply_seconds.map(|secs| {
                    resolve_reply_wait_duration(secs, self.sessions_config.max_wait_seconds)
                });
                self.send_single_message(
                    SendSingleRequest {
                        from_session,
                        to_session,
                        thread_id: params.thread_id,
                        idempotency_key,
                        body: params.body,
                        metadata: params.metadata,
                        require_ack,
                        ack_timeout_seconds,
                        unread_alert_at,
                        wait_reply_duration,
                        now,
                    },
                    cancel,
                    mcp_session_id,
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
                    filter: *filter,
                    min_recipients,
                    max_recipients,
                    dry_run,
                    thread_id: params.thread_id,
                    body: params.body,
                    metadata: params.metadata,
                    require_ack,
                    ack_timeout_seconds,
                    unread_alert_at,
                    now,
                })
                .await
            }
        }
    }

    async fn send_single_message(
        &self,
        request: SendSingleRequest,
        cancel: CancellationToken,
        mcp_session_id: Option<&str>,
    ) -> Result<CommandEnvelope<SendMessageResponse>, BrokerError> {
        let SendSingleRequest {
            from_session,
            to_session,
            thread_id,
            idempotency_key,
            body,
            metadata,
            require_ack,
            ack_timeout_seconds,
            unread_alert_at,
            wait_reply_duration,
            now,
        } = request;

        // Enforce peer ACL and validate body before touching storage so denied or malformed
        // sends neither seed dormant rows nor disclose target existence / active peers.
        evaluate_direct_send(
            &self.policy,
            &self.identity_roles,
            &from_session,
            &to_session,
        )?;
        let _ = MessageBody::parse(&body)?;

        let (stored, recipient_last_seen_at, recipient_exited) = {
            let mut store = self.store.lock().await;
            // Cold-start seeding for configured permanent identities with `wake_command`:
            // if the identity has never registered yet on this database, insert a dormant
            // exited `on-demand` row (so status reports `Stale` until it registers without
            // recording epoch-0 timestamps) so direct sends enqueue durably and wake it.
            if store.get_session(&to_session)?.is_none()
                && let Some(identity) = self.static_identities.get(&to_session)
                && let Some(ref wake_cfg) = identity.wake
            {
                let dormant_workspace = wake_cfg
                    .working_dir
                    .as_deref()
                    .map(|path| path.display().to_string())
                    .filter(|ws| !ws.trim().is_empty() && !ws.starts_with("/nix/store"))
                    .unwrap_or_else(|| "/".to_owned());
                store.register(RegisterInput {
                    session_id: to_session.clone(),
                    vendor: ClientVendor::parse("static")?,
                    workspace: dormant_workspace,
                    description: identity.description.clone(),
                    conversation_id: None,
                    metadata: std::collections::BTreeMap::new(),
                    supports_claude_channel: false,
                    mode: RegisterMode::OnDemand,
                    caller_already_bound: false,
                    provided_secret: Some(identity.secret.clone()),
                    generated_secret: identity.secret.clone(),
                    has_active_listener: false,
                    session_ttl_seconds: self.sessions_config.ttl_seconds,
                    static_identity: Some(identity.dormant_seed_policy()),
                    now,
                })?;
                store.mark_session_exited(&to_session, now)?;
            }
            let stored = match store.send_message(SendMessageInput {
                from_session: from_session.clone(),
                to_session: to_session.clone(),
                thread_id,
                idempotency_key,
                body,
                metadata,
                require_ack,
                ack_timeout_seconds,
                unread_alert_at,
                now,
            }) {
                Ok(stored) => stored,
                Err(StorageError::Domain(DomainError::UnknownTargetSession { target })) => {
                    let active_sessions = store
                        .list_sessions(now, self.sessions_config.ttl_seconds)
                        .map(|peers| {
                            peers
                                .into_iter()
                                .map(|p| p.session_id)
                                .filter(|peer_id| {
                                    !self.policy.is_enforced()
                                        || evaluate_direct_send(
                                            &self.policy,
                                            &self.identity_roles,
                                            &from_session,
                                            peer_id,
                                        )
                                        .is_ok()
                                })
                                .collect()
                        })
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
            (stored, recipient_last_seen_at, recipient_exited)
        };
        let message = stored.message;
        let deduplicated = stored.deduplicated;

        // Register our scoped reply waiter BEFORE waking the recipient so an immediate reply
        // routes directly to this synchronous call instead of racing a parked background listener.
        let reply_waiter = wait_reply_duration.map(|_| {
            self.hub.register_reply_waiter_with_owner(
                &message.from_session,
                &message.to_session,
                message.thread_id.as_deref(),
                mcp_session_id.map(str::to_owned),
            )
        });

        let had_waiter = self.hub.has_active_waiter(&to_session);
        let (woke_reply, push_outcome) = if deduplicated {
            (false, PushOutcome::NoSubscriber)
        } else {
            // Prefer waking a matching scoped reply waiter on the target before its general listener.
            let woke_reply = self.hub.notify_reply_waiters(
                &to_session,
                &message.from_session,
                message.thread_id.as_deref(),
            );
            if !woke_reply {
                self.hub.notify(&to_session);
            }
            // Dispatch through the target's active push driver (if any) when no scoped
            // reply waiter is already claiming this reply synchronously.
            let push_outcome = if woke_reply {
                PushOutcome::NoSubscriber
            } else {
                self.channels.push_message(&message).await
            };
            (woke_reply, push_outcome)
        };
        let pushed_via_claude_channel = push_outcome.pushed_via_claude_channel();
        let has_listener = had_waiter
            || woke_reply
            || push_outcome.is_pushed()
            || self.channels.has_subscriber(&to_session);
        if !deduplicated {
            let _ = self.maybe_wake_recipient(&message, has_listener, now).await;
        }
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

        let echo_rendered = self.echo_rendered_for(&message.from_session).await?;
        let outbound_rendered = echo_rendered.then(|| {
            let base_rendered = format_outbound_confirmation_with_style(
                &self.display.outbound_prefix,
                message.to_session.as_str(),
                message.thread_id.as_deref(),
                message.id.as_i64(),
                &self.display,
                RenderTarget::Markdown,
            );
            match &recipient_warning {
                Some(warning) => format!("{base_rendered}\n\n{warning}"),
                None => base_rendered,
            }
        });

        let reply_outcome = match (wait_reply_duration, reply_waiter) {
            (Some(wait_dur), Some(reply_waiter)) => {
                let deadline = tokio::time::Instant::now() + wait_dur;
                let notifier = reply_waiter.notifier();
                let waiter_cancel = reply_waiter.token();
                let heartbeat_interval = wait_heartbeat_interval(self.sessions_config.ttl_seconds);

                let outcome = loop {
                    if self.shutdown_token.is_cancelled()
                        || cancel.is_cancelled()
                        || waiter_cancel.is_cancelled()
                    {
                        break ReplyWaitOutcome::Cancelled;
                    }

                    let notified = notifier.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();

                    let drain_now = self.clock.now_ms()?;
                    let claimed = {
                        let mut store = self.store.lock().await;
                        if self.shutdown_token.is_cancelled()
                            || cancel.is_cancelled()
                            || waiter_cancel.is_cancelled()
                        {
                            break ReplyWaitOutcome::Cancelled;
                        }
                        store.drain_matching_reply(
                            &message.from_session,
                            &message.to_session,
                            message.thread_id.as_deref(),
                            message.created_at,
                            drain_now,
                            self.redelivery_policy(),
                        )?
                    };

                    if let Some(reply_record) = claimed {
                        break ReplyWaitOutcome::Received(Box::new(reply_record));
                    }

                    tokio::select! {
                        biased;
                        () = self.shutdown_token.cancelled() => {
                            break ReplyWaitOutcome::Cancelled;
                        }
                        () = cancel.cancelled() => {
                            break ReplyWaitOutcome::Cancelled;
                        }
                        () = waiter_cancel.cancelled() => {
                            break ReplyWaitOutcome::Cancelled;
                        }
                        () = tokio::time::sleep_until(deadline) => {
                            break ReplyWaitOutcome::TimedOut;
                        }
                        () = &mut notified => {}
                        () = tokio::time::sleep(heartbeat_interval) => {}
                    }
                };

                drop(reply_waiter);
                if !matches!(outcome, ReplyWaitOutcome::Received(_)) {
                    // Poke any parked general listener in case a reply arrived right at the
                    // timeout/cancellation boundary and skipped waking the general waiter.
                    let another_reply_waiter = self.hub.notify_reply_waiters(
                        &message.from_session,
                        &message.to_session,
                        message.thread_id.as_deref(),
                    );
                    if !another_reply_waiter {
                        self.hub.notify(&message.from_session);
                        if self.channels.has_subscriber(&message.from_session) {
                            let expected_thread =
                                normalize_optional_text(message.thread_id.as_deref());
                            let mut unclaimed_replies: Vec<MessageRecord> = {
                                let store = self.store.lock().await;
                                store
                                    .list_messages(&MessageHistoryQuery {
                                        caller_session: message.from_session.clone(),
                                        peer: Some(message.to_session.clone()),
                                        thread_id: expected_thread.clone(),
                                        since_id: None,
                                        limit: MAX_HISTORY_LIMIT,
                                    })?
                                    .into_iter()
                                    .filter(|candidate| {
                                        candidate.to_session == message.from_session
                                            && candidate.from_session == message.to_session
                                            && matches!(candidate.status, DeliveryStatus::Pending)
                                            && candidate.created_at >= message.created_at
                                            && expected_thread.as_deref().is_none_or(|t| {
                                                normalize_optional_text(
                                                    candidate.thread_id.as_deref(),
                                                )
                                                .as_deref()
                                                    == Some(t)
                                            })
                                    })
                                    .collect()
                            };
                            unclaimed_replies.sort_by_key(|reply| reply.id);
                            for reply in &unclaimed_replies {
                                let _ = self.channels.push_message(reply).await;
                            }
                        }
                    }
                }
                outcome
            }
            _ => ReplyWaitOutcome::NotRequested,
        };

        let (reply, reply_timed_out, rendered) = match reply_outcome {
            ReplyWaitOutcome::NotRequested => (None, false, outbound_rendered),
            ReplyWaitOutcome::TimedOut => (None, true, outbound_rendered),
            ReplyWaitOutcome::Cancelled => (None, false, outbound_rendered),
            ReplyWaitOutcome::Received(reply_record) => {
                let reply_record = *reply_record;
                if echo_rendered {
                    let reply_now = self.clock.now_ms()?;
                    let reply_card = format_inbound_message_with_style(
                        &reply_record,
                        reply_now,
                        &self.display,
                        RenderTarget::Markdown,
                        None,
                    );
                    let combined = match outbound_rendered {
                        Some(out) => format!("{out}\n\n{reply_card}"),
                        None => reply_card,
                    };
                    (
                        Some(WaitMessageItem::metadata_only(reply_record)),
                        false,
                        Some(combined),
                    )
                } else {
                    (Some(WaitMessageItem::with_body(reply_record)), false, None)
                }
            }
        };

        let awareness_now = self.clock.now_ms()?;
        let awareness = self
            .compute_caller_awareness(&message.from_session, awareness_now)
            .await?;
        let rendered = self.attach_awareness_footer(rendered, awareness.as_ref());

        Ok(CommandEnvelope::with_awareness(
            SendMessageResponse {
                message: Some(SentMessageSummary::from(message)),
                pushed_via_claude_channel: Some(pushed_via_claude_channel),
                recipient_status: Some(recipient_status),
                recipient_last_seen_at: Some(recipient_last_seen_at),
                recipient_warning,
                deliveries: None,
                matched_sessions: None,
                recipients_count: None,
                dry_run: false,
                deduplicated,
                reply,
                reply_timed_out,
                echo_rendered,
                rendered,
            },
            awareness,
        ))
    }

    async fn send_filtered_message(
        &self,
        request: SendFilteredRequest,
    ) -> Result<CommandEnvelope<SendMessageResponse>, BrokerError> {
        let SendFilteredRequest {
            from_session,
            filter,
            min_recipients,
            max_recipients,
            dry_run,
            thread_id,
            body,
            metadata,
            require_ack,
            ack_timeout_seconds,
            unread_alert_at,
            now,
        } = request;
        let validated_body = MessageBody::parse(&body)?;
        let effective_ttl = filter
            .ttl_seconds
            .unwrap_or(self.sessions_config.ttl_seconds);
        let active_listeners = self.active_listeners();
        let selector_query = Query {
            view: QueryView::Sessions,
            sessions: Some(filter.clone()),
            limit: Some(MAX_QUERY_LIMIT),
            ..Query::default()
        };
        let query_ctx = StorageQueryContext::new(now, self.sessions_config.ttl_seconds)
            .with_caller(Some(&from_session))
            .with_default_exclude_self(true)
            .with_active_listeners(&active_listeners);

        let (matched_ids, enqueued, dry_run_awareness) = {
            let mut store = self.store.lock().await;
            let matched: Vec<(SessionId, TimestampMs, RecipientStatus)> =
                match store.query(&selector_query, &query_ctx) {
                    Ok(QueryResponse::Sessions(rows)) => rows
                        .into_iter()
                        .map(|row| (row.session_id, row.last_seen_at, row.status))
                        .collect(),
                    Ok(
                        QueryResponse::Messages(_)
                        | QueryResponse::Threads(_)
                        | QueryResponse::Summary(_),
                    ) => Vec::new(),
                    Err(StorageError::Unsupported(_)) => {
                        let fetch_ttl = if filter.includes_stale() {
                            u64::MAX
                        } else {
                            effective_ttl
                        };
                        store
                            .list_sessions(now, fetch_ttl)?
                            .into_iter()
                            .filter_map(|peer| {
                                let status = RecipientStatus::classify(
                                    active_listeners.contains(&peer.session_id),
                                    peer.last_seen_at,
                                    now,
                                    effective_ttl,
                                );
                                filter
                                    .matches_at(&peer, status, now, Some(&from_session), true)
                                    .then_some((peer.session_id, peer.last_seen_at, status))
                            })
                            .collect()
                    }
                    Err(err) => return Err(BrokerError::Storage(err)),
                };

            let matched_ids: Vec<SessionId> = matched.iter().map(|(id, _, _)| id.clone()).collect();
            // Atomic broadcast & per-recipient ACL check BEFORE count guard, `dry_run`,
            // or any SQLite writes so unauthorized peers are never written or disclosed.
            evaluate_broadcast_send(
                &self.policy,
                &self.identity_roles,
                &from_session,
                &matched_ids,
            )?;
            // Atomic guard check BEFORE enqueueing any messages.
            check_recipient_count_guard(&matched_ids, min_recipients, max_recipients)?;

            if dry_run {
                let awareness = self.compute_caller_awareness_locked(
                    &**store,
                    &from_session,
                    now,
                    &active_listeners,
                )?;
                (matched_ids, Vec::new(), awareness)
            } else {
                let batch_inputs: Vec<SendMessageInput> = matched
                    .iter()
                    .map(|(to_session, _, _)| SendMessageInput {
                        from_session: from_session.clone(),
                        to_session: to_session.clone(),
                        thread_id: thread_id.clone(),
                        idempotency_key: None,
                        body: validated_body.as_str().to_owned(),
                        metadata: metadata.clone(),
                        require_ack,
                        ack_timeout_seconds,
                        unread_alert_at,
                        now,
                    })
                    .collect();
                let stored_batch = store.send_messages_batch(batch_inputs)?;
                let enqueued = stored_batch
                    .into_iter()
                    .zip(matched)
                    .map(|(stored, (_, last_seen_at, initial_status))| {
                        (stored.message, last_seen_at, initial_status)
                    })
                    .collect();
                (matched_ids, enqueued, None)
            }
        };

        let echo_rendered = self.echo_rendered_for(&from_session).await?;

        if dry_run {
            let awareness = dry_run_awareness;
            let rendered = echo_rendered.then(|| {
                let items: Vec<MultiRecipientItem<'_>> = matched_ids
                    .iter()
                    .map(|id| MultiRecipientItem {
                        session_id: id.as_str(),
                        message_id: None,
                    })
                    .collect();
                format_multi_message_with_style(
                    &self.display.outbound_prefix,
                    &items,
                    thread_id.as_deref(),
                    "",
                    true,
                    &self.display,
                    RenderTarget::Markdown,
                )
            });
            let rendered = self.attach_awareness_footer(rendered, awareness.as_ref());
            let count = matched_ids.len();
            return Ok(CommandEnvelope::with_awareness(
                SendMessageResponse {
                    message: None,
                    pushed_via_claude_channel: None,
                    recipient_status: None,
                    recipient_last_seen_at: None,
                    recipient_warning: None,
                    deliveries: None,
                    matched_sessions: Some(matched_ids),
                    recipients_count: Some(count),
                    dry_run: true,
                    deduplicated: false,
                    reply: None,
                    reply_timed_out: false,
                    echo_rendered,
                    rendered,
                },
                awareness,
            ));
        }

        let mut deliveries = Vec::with_capacity(enqueued.len());
        let mut warnings = Vec::new();
        for (message, recipient_last_seen_at, initial_status) in enqueued {
            let had_waiter = self.hub.has_active_waiter(&message.to_session);
            let woke_reply = self.hub.notify_reply_waiters(
                &message.to_session,
                &message.from_session,
                message.thread_id.as_deref(),
            );
            if !woke_reply {
                self.hub.notify(&message.to_session);
            }
            let push_outcome = if woke_reply {
                PushOutcome::NoSubscriber
            } else {
                self.channels.push_message(&message).await
            };
            let pushed_via_claude_channel = push_outcome.pushed_via_claude_channel();
            let has_listener = had_waiter
                || woke_reply
                || push_outcome.is_pushed()
                || self.channels.has_subscriber(&message.to_session);
            let _ = self.maybe_wake_recipient(&message, has_listener, now).await;
            let recipient_status = if !has_listener && initial_status == RecipientStatus::Stale {
                RecipientStatus::Stale
            } else {
                RecipientStatus::classify(has_listener, recipient_last_seen_at, now, effective_ttl)
            };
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

        let awareness_now = self.clock.now_ms()?;
        let awareness = self
            .compute_caller_awareness(&from_session, awareness_now)
            .await?;
        let rendered = echo_rendered.then(|| {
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
            if warnings.is_empty() {
                base_rendered
            } else {
                format!("{base_rendered}\n\n{}", warnings.join("\n"))
            }
        });
        let rendered = self.attach_awareness_footer(rendered, awareness.as_ref());
        let count = matched_ids.len();

        Ok(CommandEnvelope::with_awareness(
            SendMessageResponse {
                message: None,
                pushed_via_claude_channel: None,
                recipient_status: None,
                recipient_last_seen_at: None,
                recipient_warning: None,
                deliveries: Some(deliveries),
                matched_sessions: Some(matched_ids),
                recipients_count: Some(count),
                dry_run: false,
                deduplicated: false,
                reply: None,
                reply_timed_out: false,
                echo_rendered,
                rendered,
            },
            awareness,
        ))
    }

    /// Revokes a pending message previously sent by the authorized caller.
    pub async fn revoke_message(
        &self,
        params: RevokeMessageParams,
        bound_session: Option<&(SessionId, u64)>,
    ) -> Result<CommandEnvelope<RevokeMessageResponse>, BrokerError> {
        let from_session = self
            .resolve_authorized_session(
                bound_session,
                params.from_session.as_deref(),
                params.session_secret.as_deref(),
            )
            .await?;
        let message_id = MessageId::new(params.message_id)?;
        let now = self.clock.now_ms()?;

        let (message, awareness, echo_rendered) = {
            let mut store = self.store.lock().await;
            let message = store.revoke_message(&from_session, message_id, now)?;
            let active_listeners = self.active_listeners();
            let awareness = self.compute_caller_awareness_locked(
                &**store,
                &from_session,
                now,
                &active_listeners,
            )?;
            let echo_rendered = store
                .get_session(&from_session)?
                .is_none_or(|session| self.should_echo_rendered_for_vendor(&session.vendor));
            (message, awareness, echo_rendered)
        };
        let rendered = echo_rendered.then(|| {
            format_revoke_with_style(
                message.to_session.as_str(),
                message.id.as_i64(),
                &self.display,
                RenderTarget::Markdown,
            )
        });
        let rendered = self.attach_awareness_footer(rendered, awareness.as_ref());
        Ok(CommandEnvelope::with_awareness(
            RevokeMessageResponse {
                message,
                echo_rendered,
                rendered,
            },
            awareness,
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{MAX_SYNC_REPLY_WAIT_SECONDS, resolve_reply_wait_duration};

    #[test]
    fn resolve_reply_wait_duration_clamps_to_max_wait_and_sync_ceiling() {
        assert_eq!(resolve_reply_wait_duration(15, 0), Duration::from_secs(15));
        assert_eq!(
            resolve_reply_wait_duration(600, 0),
            Duration::from_secs(MAX_SYNC_REPLY_WAIT_SECONDS)
        );
        assert_eq!(
            resolve_reply_wait_duration(120, 60),
            Duration::from_secs(60)
        );
        assert_eq!(resolve_reply_wait_duration(10, 60), Duration::from_secs(10));
        assert_eq!(
            resolve_reply_wait_duration(400, 600),
            Duration::from_secs(MAX_SYNC_REPLY_WAIT_SECONDS)
        );
    }
}
