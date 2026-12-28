//! Direct and filtered message dispatch, revocation, and wakeup signaling.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::task::Poll;
use std::time::Duration;

use serde::Serialize;
use tokio::sync::futures::OwnedNotified;
use tokio_util::sync::CancellationToken;

use crate::channels::PushOutcome;
use crate::core::{
    ClientVendor, CommandEnvelope, DeliveryStatus, DomainError, EnqueueFederatedSendInput,
    EnvelopeId, IdempotencyKey, MAX_HISTORY_LIMIT, MAX_QUERY_LIMIT, MessageBody,
    MessageHistoryQuery, MessageId, MessageRecord, MultiRecipientItem, NodeId, PeerAddress, Query,
    QueryResponse, QueryView, RecipientStatus, RegisterInput, RegisterMode, RenderTarget,
    RevokeMessageInput, SendMessageInput, SendTarget, SessionFilter, SessionId, TimestampMs,
    check_recipient_count_guard, evaluate_broadcast_send, evaluate_direct_send,
    evaluate_outbound_federated_send, format_inbound_message_with_style,
    format_multi_message_with_style, format_outbound_confirmation_with_state,
    format_outbound_confirmation_with_style, format_recipient_warning,
    format_revoke_with_remote_style, normalize_optional_text, resolve_ack_lease,
    resolve_send_target_for_node, resolve_unread_alert_deadline, validate_idempotency_key,
    validate_local_session_id, validate_user_message_metadata, validate_wait_reply_seconds,
};
use crate::protocol::mcp::{
    RecipientDelivery, RevokeMessageParams, RevokeMessageResponse, SendMessageParams,
    SendMessageResponse, SentMessageSummary, WaitMessageItem,
};
use crate::storage::{StorageError, StorageQueryContext};

use super::federation_config::ResolvedFederationConfig;
use super::hub::{DeliveryGuard, ReplyWaiterGuard};
use super::service::{BrokerError, BrokerService};
use super::wait::wait_heartbeat_interval;
use super::wake::WakeDispatchStatus;

/// Recipient state and dispatch flags for [`BrokerService::notify_local_arrival`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LocalArrivalContext {
    /// Whether this message was deduplicated (skipping waiter wakeups, pushes, and `wake_command`).
    pub deduplicated: bool,
    /// Whether a matching waiter was observed before releasing the storage lock (for handoff tracking).
    pub had_matching_waiter: bool,
    /// Recipient's last recorded activity timestamp for [`RecipientStatus`] classification.
    pub recipient_last_seen_at: TimestampMs,
    /// Whether the recipient was already exited or pre-classified stale when no listener is active.
    pub recipient_exited_or_stale: bool,
    /// Session liveness TTL in seconds used to classify [`RecipientStatus`].
    pub effective_ttl_seconds: u64,
    /// Current broker timestamp in Unix milliseconds.
    pub now: TimestampMs,
}

/// Result of fanning out a newly persisted local message to waiters, push channels, and wake hooks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LocalArrivalOutcome {
    /// Whether at least one matching scoped `wait_reply_seconds` reply waiter was woken.
    pub woke_reply_waiter: bool,
    /// Whether a general `wait_for_message` waiter was woken (mutually exclusive with `woke_reply_waiter`).
    pub woke_general_waiter: bool,
    /// Outcome of dispatching through [`crate::channels::PushChannelRegistry`].
    pub push_outcome: PushOutcome,
    /// Whether the recipient had any active waiter or push channel subscriber during fan-out.
    pub has_listener: bool,
    /// Outcome of evaluating per-identity `wake_command` (`None` when `deduplicated` is `true`).
    pub wake_status: Option<WakeDispatchStatus>,
    /// Live recipient delivery readiness classification computed after fan-out.
    pub recipient_status: RecipientStatus,
}

impl LocalArrivalOutcome {
    /// Returns `true` when either a scoped reply waiter or a general waiter was woken.
    #[must_use]
    pub(crate) const fn woke_waiter(self) -> bool {
        self.woke_reply_waiter || self.woke_general_waiter
    }

    /// Returns `true` when the message was pushed over Claude Code MCP Channels.
    #[must_use]
    pub(crate) const fn pushed_via_claude_channel(self) -> bool {
        self.push_outcome.pushed_via_claude_channel()
    }
}

/// Maximum wall-clock duration a foreground `send_message(..., wait_reply_seconds)` call may block.
pub const MAX_SYNC_REPLY_WAIT_SECONDS: u64 = 300;

/// Maximum wall-clock duration `send` awaits an active in-process `wait` or scoped reply
/// waiter to drain a newly enqueued message before returning `state: "pending"`.
pub const SEND_HANDOFF_TIMEOUT: Duration = Duration::from_millis(50);

/// Enabled delivery handoff subscription for a single newly enqueued message.
///
/// Constructed while holding the storage lock (strictly before waking the recipient's waiter)
/// so fast in-process drains cannot lose the handoff signal.
struct PendingDeliveryHandoff {
    delivery_index: usize,
    message_id: MessageId,
    notified: Pin<Box<OwnedNotified>>,
    guard: DeliveryGuard,
}

impl PendingDeliveryHandoff {
    fn new(delivery_index: usize, message_id: MessageId, guard: DeliveryGuard) -> Self {
        let mut notified = Box::pin(guard.notifier_owned().notified_owned());
        notified.as_mut().enable();
        Self {
            delivery_index,
            message_id,
            notified,
            guard,
        }
    }

    fn re_enable(&mut self) {
        self.notified = Box::pin(self.guard.notifier_owned().notified_owned());
        self.notified.as_mut().enable();
    }
}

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

/// Typed parameters for sending a single 1:1 federated message to a remote node.
#[derive(Debug, Clone)]
struct SendRemoteRequest {
    from_session: SessionId,
    remote_session: SessionId,
    target_node: NodeId,
    thread_id: Option<String>,
    idempotency_key: Option<IdempotencyKey>,
    body: String,
    metadata: BTreeMap<String, String>,
    require_ack: bool,
    ack_timeout_seconds: Option<u64>,
    unread_alert_at: Option<TimestampMs>,
    wait_reply_duration: Option<Duration>,
    now: TimestampMs,
}

/// Canonical JSON payload serialized into `federation_outbox.payload_json` for
/// [`crate::core::FederationEnvelopeKind::Message`] envelopes.
#[derive(Debug, Serialize)]
struct OutboundFederationMessagePayload<'a> {
    from_session: &'a str,
    to_session: &'a str,
    thread_id: Option<&'a str>,
    body: &'a str,
    metadata: &'a BTreeMap<String, String>,
    require_ack: bool,
    ack_timeout_seconds: Option<u64>,
}

/// Resolves the initial `next_hop_node` for an outbound federated send to `target_node`:
/// direct peer when configured in `federation.peers`, otherwise its fallback relay
/// (`via`/`default_relay`), or [`DomainError::UnknownRemoteNode`] when no route exists.
fn resolve_remote_next_hop(
    federation: &ResolvedFederationConfig,
    target_node: &NodeId,
) -> Result<NodeId, DomainError> {
    if federation.peer(target_node).is_some() {
        Ok(target_node.clone())
    } else if let Some(relay) = federation.fallback_relay_for(target_node) {
        Ok(relay.clone())
    } else {
        Err(DomainError::UnknownRemoteNode {
            node: target_node.clone(),
        })
    }
}

/// Mutually exclusive outcome of the optional synchronous reply wait on `send_single_message`
/// and `send_remote_message`.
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

    /// HTTP variant of [`Self::send_message_with_cancel`] that preserves structured `body`
    /// on synchronous `wait_reply_seconds` replies even for `echo_rendered` vendors (such as `codex`).
    pub async fn send_message_http(
        &self,
        params: SendMessageParams,
        cancel: CancellationToken,
    ) -> Result<CommandEnvelope<SendMessageResponse>, BrokerError> {
        self.send_message_inner(params, None, cancel, None, true)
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
        self.send_message_inner(params, bound_session, cancel, mcp_session_id, false)
            .await
    }

    async fn send_message_inner(
        &self,
        params: SendMessageParams,
        bound_session: Option<&(SessionId, u64)>,
        cancel: CancellationToken,
        mcp_session_id: Option<&str>,
        preserve_reply_body: bool,
    ) -> Result<CommandEnvelope<SendMessageResponse>, BrokerError> {
        let from_session = self
            .resolve_authorized_session(
                bound_session,
                params.from_session.as_deref(),
                params.session_secret.as_deref(),
            )
            .await?;
        let target = resolve_send_target_for_node(
            params.to_session.as_deref(),
            params.to_filter,
            params.min_recipients,
            params.max_recipients,
            params.dry_run,
            self.local_node(),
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
                    preserve_reply_body,
                )
                .await
            }
            SendTarget::Remote {
                session: remote_session,
                node: target_node,
            } => {
                let wait_reply_duration = wait_reply_seconds.map(|secs| {
                    resolve_reply_wait_duration(secs, self.sessions_config.max_wait_seconds)
                });
                self.send_remote_message(
                    SendRemoteRequest {
                        from_session,
                        remote_session,
                        target_node,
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
                    preserve_reply_body,
                )
                .await
            }
            SendTarget::Filtered {
                filter,
                min_recipients,
                max_recipients,
                dry_run,
            } => {
                self.send_filtered_message(
                    SendFilteredRequest {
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
                    },
                    cancel,
                )
                .await
            }
        }
    }

    /// Fans out a newly persisted local message to active in-process waiters, push channel
    /// subscribers, and per-identity `wake_command` hooks, returning the structured arrival
    /// outcome and live [`RecipientStatus`] classification.
    ///
    /// Scoped `wait_reply_seconds` reply waiters take strict precedence over both general
    /// `wait_for_message` listeners and [`crate::channels::PushChannelRegistry`] subscribers so
    /// synchronous replies are not raced or double-delivered. When `ctx.deduplicated` is `true`,
    /// no waiter wakeups, push notifications, or wake commands fire, while live listener presence
    /// and [`RecipientStatus`] are still classified accurately.
    pub(crate) async fn notify_local_arrival(
        &self,
        message: &MessageRecord,
        ctx: LocalArrivalContext,
    ) -> LocalArrivalOutcome {
        let to_session = &message.to_session;
        let had_waiter = self.hub.has_active_waiter(to_session);
        let (woke_reply_waiter, woke_general_waiter, push_outcome) = if ctx.deduplicated {
            (false, false, PushOutcome::NoSubscriber)
        } else {
            // Prefer waking a matching scoped reply waiter on the target before its general listener.
            let woke_reply = self.hub.notify_reply_waiters(
                to_session,
                &message.from_session,
                message.thread_id.as_deref(),
            );
            let woke_general = if woke_reply {
                false
            } else {
                self.hub.notify(to_session)
            };
            // Dispatch through the target's active push driver (if any) when no scoped
            // reply waiter is already claiming this reply synchronously.
            let push_outcome = if woke_reply {
                PushOutcome::NoSubscriber
            } else {
                self.channels.push_message(message).await
            };
            (woke_reply, woke_general, push_outcome)
        };

        let has_listener = ctx.had_matching_waiter
            || had_waiter
            || woke_reply_waiter
            || woke_general_waiter
            || push_outcome.is_pushed()
            || self.channels.has_subscriber(to_session);

        let wake_status = if ctx.deduplicated {
            None
        } else {
            Some(
                self.maybe_wake_recipient(message, has_listener, ctx.now)
                    .await,
            )
        };

        let recipient_status = if !has_listener && ctx.recipient_exited_or_stale {
            RecipientStatus::Stale
        } else {
            RecipientStatus::classify(
                has_listener,
                ctx.recipient_last_seen_at,
                ctx.now,
                ctx.effective_ttl_seconds,
            )
        };

        LocalArrivalOutcome {
            woke_reply_waiter,
            woke_general_waiter,
            push_outcome,
            has_listener,
            wake_status,
            recipient_status,
        }
    }

    /// Awaits delivery of one or more newly enqueued messages whose in-process waiters were
    /// woken, sharing a single bounded [`SEND_HANDOFF_TIMEOUT`] across the entire `send` call.
    async fn await_delivery_handoff(
        &self,
        from_session: &SessionId,
        mut pending: Vec<PendingDeliveryHandoff>,
        refreshed: &mut BTreeMap<usize, MessageRecord>,
        cancel: &CancellationToken,
    ) -> Result<(), BrokerError> {
        if pending.is_empty() {
            return Ok(());
        }
        let outcome = tokio::time::timeout(SEND_HANDOFF_TIMEOUT, async {
            while !pending.is_empty() {
                let next_ready = futures_util::future::poll_fn(|cx| {
                    for (idx, item) in pending.iter_mut().enumerate() {
                        if item.notified.as_mut().poll(cx).is_ready() {
                            return Poll::Ready(idx);
                        }
                    }
                    Poll::Pending
                });
                let ready_idx = tokio::select! {
                    biased;
                    () = self.shutdown_token.cancelled() => break,
                    () = cancel.cancelled() => break,
                    idx = next_ready => idx,
                };

                // Re-enable this session's handoff notifier BEFORE checking storage so a
                // concurrent drain cannot slip between the storage read and the next await.
                pending[ready_idx].re_enable();

                let store = self.store.lock().await;
                let mut idx = 0;
                while idx < pending.len() {
                    let message_id = pending[idx].message_id;
                    let record = store.get_message(from_session, message_id)?;
                    if !record.status.is_pending() {
                        let settled = pending.swap_remove(idx);
                        refreshed.insert(settled.delivery_index, record);
                    } else {
                        idx += 1;
                    }
                }
            }
            Ok::<(), BrokerError>(())
        })
        .await;
        match outcome {
            Ok(result) => result,
            Err(_elapsed) => Ok(()),
        }
    }

    async fn send_single_message(
        &self,
        request: SendSingleRequest,
        cancel: CancellationToken,
        mcp_session_id: Option<&str>,
        preserve_reply_body: bool,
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

        let (stored, recipient_last_seen_at, recipient_exited, delivery_handoff) = {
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
                    if self.federation.is_none()
                        && let Ok(PeerAddress::Remote { node, .. }) =
                            PeerAddress::parse(target.as_str())
                    {
                        return Err(BrokerError::Domain(DomainError::FederationDisabled {
                            node,
                        }));
                    }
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
            let delivery_handoff = (!stored.deduplicated
                && wait_reply_duration.is_none()
                && self.hub.has_matching_waiter(
                    &to_session,
                    &from_session,
                    stored.message.thread_id.as_deref(),
                ))
            .then(|| {
                PendingDeliveryHandoff::new(
                    0,
                    stored.message.id,
                    self.hub.subscribe_delivery(&to_session),
                )
            });
            (
                stored,
                recipient_last_seen_at,
                recipient_exited,
                delivery_handoff,
            )
        };
        let mut message = stored.message;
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

        let arrival = self
            .notify_local_arrival(
                &message,
                LocalArrivalContext {
                    deduplicated,
                    had_matching_waiter: delivery_handoff.is_some(),
                    recipient_last_seen_at,
                    recipient_exited_or_stale: recipient_exited,
                    effective_ttl_seconds: self.sessions_config.ttl_seconds,
                    now,
                },
            )
            .await;
        if let Some(handoff) = delivery_handoff
            && arrival.woke_waiter()
        {
            let mut refreshed = BTreeMap::new();
            self.await_delivery_handoff(
                &message.from_session,
                vec![handoff],
                &mut refreshed,
                &cancel,
            )
            .await?;
            if let Some(updated) = refreshed.remove(&0) {
                message = updated;
            }
        }
        let pushed_via_claude_channel = arrival.pushed_via_claude_channel();
        let recipient_status = arrival.recipient_status;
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

        let reply_outcome = self
            .await_scoped_reply(&message, wait_reply_duration, reply_waiter, &cancel)
            .await?;

        let cancelled = matches!(reply_outcome, ReplyWaitOutcome::Cancelled)
            || cancel.is_cancelled()
            || self.shutdown_token.is_cancelled();
        let (reply, reply_timed_out, rendered) = self
            .format_reply_outcome(
                reply_outcome,
                echo_rendered,
                outbound_rendered,
                preserve_reply_body,
            )
            .await?;

        let awareness_now = self.clock.now_ms()?;
        let (message, awareness) = if cancelled {
            (message, None)
        } else {
            let active_listeners = self.active_listeners();
            let mut store = self.store.lock().await;
            let refreshed = if !deduplicated && message.status.is_pending() {
                store.get_message(&message.from_session, message.id)?
            } else {
                message
            };
            let awareness = self.take_caller_awareness_locked(
                &mut **store,
                &refreshed.from_session,
                awareness_now,
                &active_listeners,
                true,
            )?;
            (refreshed, awareness)
        };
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

    async fn send_remote_message(
        &self,
        request: SendRemoteRequest,
        cancel: CancellationToken,
        mcp_session_id: Option<&str>,
        preserve_reply_body: bool,
    ) -> Result<CommandEnvelope<SendMessageResponse>, BrokerError> {
        let SendRemoteRequest {
            from_session,
            remote_session,
            target_node,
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

        let Some(federation) = self.federation.as_deref() else {
            return Err(BrokerError::Domain(DomainError::FederationDisabled {
                node: target_node,
            }));
        };

        validate_local_session_id(&from_session, true)?;
        let qualified_to_session =
            PeerAddress::qualified_session_id(&remote_session, &target_node)?;

        // Enforce sender-side messaging policy BEFORE route resolution or storage writes so
        // unauthorized senders cannot probe configured peers or enqueue outbox rows.
        evaluate_outbound_federated_send(
            &self.policy,
            &self.identity_roles,
            &from_session,
            &remote_session,
            &target_node,
        )?;
        let next_hop_node = resolve_remote_next_hop(federation, &target_node)?;
        let validated_body = MessageBody::parse(&body)?;
        let normalized_thread_id = normalize_optional_text(thread_id.as_deref());
        let payload_json = serde_json::to_string(&OutboundFederationMessagePayload {
            from_session: from_session.as_str(),
            to_session: remote_session.as_str(),
            thread_id: normalized_thread_id.as_deref(),
            body: validated_body.as_str(),
            metadata: &metadata,
            require_ack,
            ack_timeout_seconds,
        })
        .map_err(StorageError::Serialization)?;
        let envelope_id = EnvelopeId::generate_at(now)?;

        let stored = {
            let mut store = self.store.lock().await;
            store.enqueue_federated_send(EnqueueFederatedSendInput {
                from_session: from_session.clone(),
                to_session: qualified_to_session,
                thread_id: normalized_thread_id,
                idempotency_key,
                body: validated_body.into_inner(),
                metadata,
                require_ack,
                ack_timeout_seconds,
                unread_alert_at,
                origin_node: federation.local_node.clone(),
                target_node,
                next_hop_node,
                envelope_id,
                payload_json,
                now,
            })?
        };
        let message = stored.message;
        let deduplicated = stored.deduplicated;

        // Register our scoped reply waiter against canonical `"<remote_session>@<target_node>"`
        // so an inbound federated reply routes directly to this synchronous wait call before
        // waking the background outbox forwarder.
        let reply_waiter = wait_reply_duration.map(|_| {
            self.hub.register_reply_waiter_with_owner(
                &message.from_session,
                &message.to_session,
                message.thread_id.as_deref(),
                mcp_session_id.map(str::to_owned),
            )
        });
        if !deduplicated {
            self.notify_federation_outbox();
        }

        let echo_rendered = self.echo_rendered_for(&message.from_session).await?;
        let outbound_rendered = echo_rendered.then(|| {
            format_outbound_confirmation_with_state(
                &self.display.outbound_prefix,
                message.to_session.as_str(),
                message.thread_id.as_deref(),
                message.id.as_i64(),
                message.status.state(),
                &self.display,
                RenderTarget::Markdown,
            )
        });

        let reply_outcome = self
            .await_scoped_reply(&message, wait_reply_duration, reply_waiter, &cancel)
            .await?;

        let cancelled = matches!(reply_outcome, ReplyWaitOutcome::Cancelled)
            || cancel.is_cancelled()
            || self.shutdown_token.is_cancelled();
        let (reply, reply_timed_out, rendered) = self
            .format_reply_outcome(
                reply_outcome,
                echo_rendered,
                outbound_rendered,
                preserve_reply_body,
            )
            .await?;

        let awareness_now = self.clock.now_ms()?;
        let (message, awareness) = if cancelled {
            (message, None)
        } else {
            let active_listeners = self.active_listeners();
            let mut store = self.store.lock().await;
            let refreshed = if !deduplicated
                && (message.status.is_queued_for_peer() || message.status.is_pending())
            {
                store.get_message(&message.from_session, message.id)?
            } else {
                message
            };
            let awareness = self.take_caller_awareness_locked(
                &mut **store,
                &refreshed.from_session,
                awareness_now,
                &active_listeners,
                true,
            )?;
            (refreshed, awareness)
        };
        let rendered = self.attach_awareness_footer(rendered, awareness.as_ref());

        Ok(CommandEnvelope::with_awareness(
            SendMessageResponse {
                message: Some(SentMessageSummary::from(message)),
                pushed_via_claude_channel: None,
                recipient_status: None,
                recipient_last_seen_at: None,
                recipient_warning: None,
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

    async fn await_scoped_reply(
        &self,
        message: &MessageRecord,
        wait_reply_duration: Option<Duration>,
        reply_waiter: Option<ReplyWaiterGuard>,
        cancel: &CancellationToken,
    ) -> Result<ReplyWaitOutcome, BrokerError> {
        let (Some(wait_dur), Some(reply_waiter)) = (wait_reply_duration, reply_waiter) else {
            return Ok(ReplyWaitOutcome::NotRequested);
        };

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
            let reverse_sync = self.reverse_sync_context(drain_now)?;
            let claimed = {
                let mut store = self.store.lock().await;
                if self.shutdown_token.is_cancelled()
                    || cancel.is_cancelled()
                    || waiter_cancel.is_cancelled()
                {
                    break ReplyWaitOutcome::Cancelled;
                }
                store.drain_matching_reply_with_reverse_sync(
                    &message.from_session,
                    &message.to_session,
                    message.thread_id.as_deref(),
                    message.created_at,
                    drain_now,
                    self.redelivery_policy(),
                    reverse_sync.as_ref(),
                )?
            };

            if claimed.reverse_outbox.is_some() {
                self.notify_federation_outbox();
            }
            if let Some(reply_record) = claimed.reply {
                self.hub.notify_delivery(&reply_record.to_session);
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
                    let expected_thread = normalize_optional_text(message.thread_id.as_deref());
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
                                        normalize_optional_text(candidate.thread_id.as_deref())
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
        Ok(outcome)
    }

    async fn format_reply_outcome(
        &self,
        reply_outcome: ReplyWaitOutcome,
        echo_rendered: bool,
        outbound_rendered: Option<String>,
        preserve_reply_body: bool,
    ) -> Result<(Option<WaitMessageItem>, bool, Option<String>), BrokerError> {
        match reply_outcome {
            ReplyWaitOutcome::NotRequested => Ok((None, false, outbound_rendered)),
            ReplyWaitOutcome::TimedOut => Ok((None, true, outbound_rendered)),
            ReplyWaitOutcome::Cancelled => Ok((None, false, outbound_rendered)),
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
                    let item = if preserve_reply_body {
                        WaitMessageItem::with_body(reply_record)
                    } else {
                        WaitMessageItem::metadata_only(reply_record)
                    };
                    Ok((Some(item), false, Some(combined)))
                } else {
                    Ok((Some(WaitMessageItem::with_body(reply_record)), false, None))
                }
            }
        }
    }

    async fn send_filtered_message(
        &self,
        request: SendFilteredRequest,
        cancel: CancellationToken,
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
                match store.query(&selector_query, &query_ctx)? {
                    QueryResponse::Sessions(rows) => rows
                        .into_iter()
                        .map(|row| (row.session_id, row.last_seen_at, row.status))
                        .collect(),
                    QueryResponse::Messages(_)
                    | QueryResponse::Threads(_)
                    | QueryResponse::Summary(_) => Vec::new(),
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
                let awareness = self.take_caller_awareness_locked(
                    &mut **store,
                    &from_session,
                    now,
                    &active_listeners,
                    true,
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
                let enqueued: Vec<(
                    MessageRecord,
                    TimestampMs,
                    RecipientStatus,
                    Option<PendingDeliveryHandoff>,
                )> = stored_batch
                    .into_iter()
                    .zip(matched)
                    .enumerate()
                    .map(|(idx, (stored, (_, last_seen_at, initial_status)))| {
                        let handoff = self
                            .hub
                            .has_matching_waiter(
                                &stored.message.to_session,
                                &stored.message.from_session,
                                stored.message.thread_id.as_deref(),
                            )
                            .then(|| {
                                PendingDeliveryHandoff::new(
                                    idx,
                                    stored.message.id,
                                    self.hub.subscribe_delivery(&stored.message.to_session),
                                )
                            });
                        (stored.message, last_seen_at, initial_status, handoff)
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
        let mut pending_handoffs = Vec::new();
        let mut warnings = Vec::new();
        for (message, recipient_last_seen_at, initial_status, handoff) in enqueued {
            let arrival = self
                .notify_local_arrival(
                    &message,
                    LocalArrivalContext {
                        deduplicated: false,
                        had_matching_waiter: handoff.is_some(),
                        recipient_last_seen_at,
                        recipient_exited_or_stale: initial_status == RecipientStatus::Stale,
                        effective_ttl_seconds: effective_ttl,
                        now,
                    },
                )
                .await;
            if let Some(pending_handoff) = handoff
                && arrival.woke_waiter()
            {
                pending_handoffs.push(pending_handoff);
            }
            let recipient_status = arrival.recipient_status;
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
                pushed_via_claude_channel: arrival.pushed_via_claude_channel(),
                recipient_status,
                recipient_last_seen_at,
                recipient_warning,
            });
        }

        if !pending_handoffs.is_empty() {
            let mut refreshed = BTreeMap::new();
            self.await_delivery_handoff(&from_session, pending_handoffs, &mut refreshed, &cancel)
                .await?;
            for (idx, record) in refreshed {
                if let Some(delivery) = deliveries.get_mut(idx) {
                    delivery.message = SentMessageSummary::from(record);
                }
            }
        }

        let cancelled = cancel.is_cancelled() || self.shutdown_token.is_cancelled();
        let awareness_now = self.clock.now_ms()?;
        let awareness = if cancelled {
            None
        } else {
            let active_listeners = self.active_listeners();
            let mut store = self.store.lock().await;
            for delivery in &mut deliveries {
                if delivery.message.status.is_pending() {
                    let refreshed = store.get_message(&from_session, delivery.message.id)?;
                    delivery.message = SentMessageSummary::from(refreshed);
                }
            }
            self.take_caller_awareness_locked(
                &mut **store,
                &from_session,
                awareness_now,
                &active_listeners,
                true,
            )?
        };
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

    /// Revokes a pending or `queued_for_peer` message previously sent by the authorized caller.
    ///
    /// Local messages and pre-handoff `queued_for_peer` federated messages are revoked atomically
    /// with `remote_revoke_queued: false`; post-handoff federated messages (`relayed` or
    /// destination-`pending`) enqueue a durable best-effort `revoke` tombstone in
    /// `federation_outbox`, wake the forwarder, and return `remote_revoke_queued: true`.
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

        let (stored_revoke, awareness, echo_rendered) = {
            let mut store = self.store.lock().await;
            let (remote_revoke_next_hop, relayed_revoke_next_hop) = if let Some(federation) =
                self.federation()
                && let Ok(existing) = store.get_message(&from_session, message_id)
                && let Ok(PeerAddress::Remote {
                    node: target_node, ..
                }) = PeerAddress::parse(existing.to_session.as_str())
            {
                (
                    resolve_remote_next_hop(federation, &target_node).ok(),
                    federation.fallback_relay_for(&target_node).cloned(),
                )
            } else {
                (None, None)
            };
            let paired_outbox_in_flight =
                self.snapshot_push_in_flight().into_iter().any(|outbox_id| {
                    store
                        .get_outbox_entry(outbox_id)
                        .ok()
                        .flatten()
                        .is_some_and(|entry| {
                            entry.local_message_id == Some(message_id)
                                && entry.envelope_kind
                                    == crate::core::FederationEnvelopeKind::Message
                                && entry.state.is_pending()
                        })
                });
            let stored_revoke = store.revoke_message_with_routing(RevokeMessageInput {
                from_session: from_session.clone(),
                message_id,
                now,
                remote_revoke_next_hop,
                relayed_revoke_next_hop,
                paired_outbox_in_flight,
            })?;
            let active_listeners = self.active_listeners();
            let awareness = self.take_caller_awareness_locked(
                &mut **store,
                &from_session,
                now,
                &active_listeners,
                true,
            )?;
            let echo_rendered = store
                .get_session(&from_session)?
                .is_none_or(|session| self.should_echo_rendered_for_vendor(&session.vendor));
            (stored_revoke, awareness, echo_rendered)
        };
        if stored_revoke.remote_revoke_queued {
            self.notify_federation_outbox();
        }
        let rendered = echo_rendered.then(|| {
            format_revoke_with_remote_style(
                stored_revoke.message.to_session.as_str(),
                stored_revoke.message.id.as_i64(),
                stored_revoke.remote_revoke_queued,
                &self.display,
                RenderTarget::Markdown,
            )
        });
        let rendered = self.attach_awareness_footer(rendered, awareness.as_ref());
        Ok(CommandEnvelope::with_awareness(
            RevokeMessageResponse {
                message: stored_revoke.message,
                remote_revoke_queued: stored_revoke.remote_revoke_queued,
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
