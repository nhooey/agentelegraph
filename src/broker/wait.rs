//! Blocking wait-for-message and unread drain loop.

use std::future::Future;
use std::time::Duration;

use rmcp::service::{Peer, RoleServer};
use tokio_util::sync::CancellationToken;

use crate::core::{
    CommandEnvelope, DisplayFormat, DomainError, MessageRecord, RenderTarget, SessionId,
    TimestampMs, format_inbound_message_with_style,
};
use crate::protocol::mcp::{
    RegisterParams, WaitForMessageParams, WaitForMessageResponse, WaitMessageItem,
};

use super::auth::WaitAuthPlan;
use super::service::{BrokerError, BrokerService};

/// Mutually exclusive outcome of a `wait_for_message` call.
///
/// Makes illegal flag combinations (`timed_out && cancelled`, `timed_out && !messages.is_empty()`)
/// unrepresentable before converting into [`WaitForMessageResponse`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitOutcome {
    Delivered(Vec<MessageRecord>),
    TimedOut,
    Cancelled,
    BrokerRestarting,
}

impl WaitOutcome {
    /// Converts this outcome into the wire [`WaitForMessageResponse`], rendering delivered
    /// messages with `display`.
    ///
    /// When `preserve_body` is `true` (used by HTTP `/messages/wait`), each delivered
    /// [`WaitMessageItem`] keeps its structured `body` even when `echo_rendered` is `true`
    /// so CLI callers can render native terminal cards instead of dumping raw Markdown.
    pub fn into_response_with_body_mode(
        self,
        display: &DisplayFormat,
        echo_rendered: bool,
        preserve_body: bool,
        session_secret: Option<String>,
        now: TimestampMs,
    ) -> WaitForMessageResponse {
        match self {
            Self::Delivered(records) => {
                if echo_rendered {
                    let rendered = records
                        .iter()
                        .map(|msg| {
                            format_inbound_message_with_style(
                                msg,
                                now,
                                display,
                                RenderTarget::Markdown,
                                None,
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n\n");
                    let messages = records
                        .into_iter()
                        .map(|record| {
                            if preserve_body {
                                WaitMessageItem::with_body(record)
                            } else {
                                WaitMessageItem::metadata_only(record)
                            }
                        })
                        .collect();
                    WaitForMessageResponse {
                        messages,
                        timed_out: false,
                        cancelled: false,
                        broker_restarting: false,
                        echo_rendered,
                        rendered: Some(rendered),
                        session_secret,
                    }
                } else {
                    let messages = records
                        .into_iter()
                        .map(WaitMessageItem::with_body)
                        .collect();
                    WaitForMessageResponse {
                        messages,
                        timed_out: false,
                        cancelled: false,
                        broker_restarting: false,
                        echo_rendered,
                        rendered: None,
                        session_secret,
                    }
                }
            }
            Self::TimedOut => WaitForMessageResponse {
                messages: Vec::new(),
                timed_out: true,
                cancelled: false,
                broker_restarting: false,
                echo_rendered,
                rendered: None,
                session_secret,
            },
            Self::Cancelled => WaitForMessageResponse {
                messages: Vec::new(),
                timed_out: false,
                cancelled: true,
                broker_restarting: false,
                echo_rendered,
                rendered: None,
                session_secret,
            },
            Self::BrokerRestarting => WaitForMessageResponse {
                messages: Vec::new(),
                timed_out: false,
                cancelled: true,
                broker_restarting: true,
                echo_rendered,
                rendered: None,
                session_secret,
            },
        }
    }

    /// Converts this outcome into the wire [`WaitForMessageResponse`], rendering delivered
    /// messages with `display` and omitting structured `body` when `echo_rendered` is `true`.
    pub fn into_response(
        self,
        display: &DisplayFormat,
        echo_rendered: bool,
        session_secret: Option<String>,
        now: TimestampMs,
    ) -> WaitForMessageResponse {
        self.into_response_with_body_mode(display, echo_rendered, false, session_secret, now)
    }
}

impl BrokerService {
    /// Waits for unread messages for the authorized session, returning the resolved
    /// [`SessionId`] alongside the wire response so callers can bind unbound connections
    /// without re-parsing parameters.
    ///
    /// When the connection is unbound and `session_secret` is omitted, supplying
    /// `session_id`, `vendor`, and `workspace` auto-registers the session before waiting.
    /// When the connection is unbound and `session_secret` is supplied alongside `vendor`
    /// and `workspace`, a missing session row (for example after a database reset) is
    /// re-registered seamlessly while an existing session with a mismatched secret is still
    /// rejected as unauthorized.
    pub async fn wait_for_message(
        &self,
        params: WaitForMessageParams,
        bound_session: Option<&(SessionId, u64)>,
        peer: Option<Peer<RoleServer>>,
        cancel: CancellationToken,
    ) -> Result<(SessionId, CommandEnvelope<WaitForMessageResponse>), BrokerError> {
        self.wait_for_message_with_on_bind(params, bound_session, peer, cancel, |_, _| {
            std::future::ready(())
        })
        .await
    }

    /// Variant of [`Self::wait_for_message`] that awaits `on_bind` as soon as the acting
    /// `(SessionId, session_epoch)` is registered or authorized — strictly before registering in
    /// `WakeupHub` — so in-memory and durable SQLite MCP session bindings complete before any
    /// listener parks.
    pub async fn wait_for_message_with_on_bind<F, Fut>(
        &self,
        params: WaitForMessageParams,
        bound_session: Option<&(SessionId, u64)>,
        peer: Option<Peer<RoleServer>>,
        cancel: CancellationToken,
        on_bind: F,
    ) -> Result<(SessionId, CommandEnvelope<WaitForMessageResponse>), BrokerError>
    where
        F: FnOnce(SessionId, u64) -> Fut,
        Fut: Future<Output = ()>,
    {
        self.wait_for_message_with_on_bind_and_owner(
            params,
            bound_session,
            peer,
            cancel,
            None,
            on_bind,
        )
        .await
    }

    /// HTTP variant of [`Self::wait_for_message`] that preserves structured `body` fields on
    /// delivered [`WaitMessageItem`]s even for `echo_rendered` vendors (such as `codex`).
    pub async fn wait_for_message_http(
        &self,
        params: WaitForMessageParams,
        cancel: CancellationToken,
    ) -> Result<(SessionId, CommandEnvelope<WaitForMessageResponse>), BrokerError> {
        self.wait_for_message_inner(params, None, None, cancel, None, true, |_, _| {
            std::future::ready(())
        })
        .await
    }

    /// Variant of [`Self::wait_for_message_with_on_bind`] that also tags the registered
    /// `WakeupHub` waiter (and any auto-registered Claude channel driver) with the owning
    /// `Mcp-Session-Id`.
    pub async fn wait_for_message_with_on_bind_and_owner<F, Fut>(
        &self,
        params: WaitForMessageParams,
        bound_session: Option<&(SessionId, u64)>,
        peer: Option<Peer<RoleServer>>,
        cancel: CancellationToken,
        mcp_session_id: Option<&str>,
        on_bind: F,
    ) -> Result<(SessionId, CommandEnvelope<WaitForMessageResponse>), BrokerError>
    where
        F: FnOnce(SessionId, u64) -> Fut,
        Fut: Future<Output = ()>,
    {
        self.wait_for_message_inner(
            params,
            bound_session,
            peer,
            cancel,
            mcp_session_id,
            false,
            on_bind,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn wait_for_message_inner<F, Fut>(
        &self,
        params: WaitForMessageParams,
        bound_session: Option<&(SessionId, u64)>,
        peer: Option<Peer<RoleServer>>,
        cancel: CancellationToken,
        mcp_session_id: Option<&str>,
        preserve_body: bool,
        on_bind: F,
    ) -> Result<(SessionId, CommandEnvelope<WaitForMessageResponse>), BrokerError>
    where
        F: FnOnce(SessionId, u64) -> Fut,
        Fut: Future<Output = ()>,
    {
        let ((session_id, session_epoch), echo_rendered, auto_secret) =
            match WaitAuthPlan::plan(bound_session, &params) {
                WaitAuthPlan::Bound => {
                    let (session_id, session_epoch) = self
                        .resolve_authorized_session_with_epoch(
                            bound_session,
                            params.session_id.as_deref(),
                            params.session_secret.as_deref(),
                        )
                        .await?;
                    let echo_rendered = self.echo_rendered_for(&session_id).await?;
                    ((session_id, session_epoch), echo_rendered, None)
                }
                WaitAuthPlan::AutoRegister => {
                    let vendor = params.vendor.unwrap_or_default();
                    let workspace = params.workspace.unwrap_or_default();
                    let reg = self
                        .register_with_awareness_mode(
                            RegisterParams {
                                session_id: params.session_id,
                                vendor,
                                workspace,
                                description: params.description,
                                supports_claude_channel: None,
                                session_secret: None,
                                mode: params.mode,
                                include_recent_messages: None,
                                ..RegisterParams::default()
                            },
                            None,
                            peer,
                            mcp_session_id,
                            false,
                        )
                        .await?
                        .data;
                    (
                        (reg.session.session_id, reg.session.session_epoch),
                        reg.echo_rendered,
                        Some(reg.session_secret),
                    )
                }
                WaitAuthPlan::AuthenticateOrRecover {
                    can_recover_missing,
                } => match self
                    .resolve_authorized_session_with_epoch(
                        None,
                        params.session_id.as_deref(),
                        params.session_secret.as_deref(),
                    )
                    .await
                {
                    Ok((session_id, session_epoch)) => {
                        let echo_rendered = self.echo_rendered_for(&session_id).await?;
                        ((session_id, session_epoch), echo_rendered, None)
                    }
                    Err(BrokerError::Domain(DomainError::UnauthorizedSession {
                        session_id: missing,
                    })) if can_recover_missing => {
                        let session_exists = {
                            let store = self.store.lock().await;
                            store.get_session(&missing)?.is_some()
                        };
                        if session_exists {
                            return Err(BrokerError::Domain(DomainError::UnauthorizedSession {
                                session_id: missing,
                            }));
                        }
                        let vendor = params.vendor.unwrap_or_default();
                        let workspace = params.workspace.unwrap_or_default();
                        let reg = self
                            .register_with_awareness_mode(
                                RegisterParams {
                                    session_id: Some(missing.as_str().to_owned()),
                                    vendor,
                                    workspace,
                                    description: params.description,
                                    supports_claude_channel: None,
                                    session_secret: params.session_secret,
                                    mode: params.mode,
                                    include_recent_messages: None,
                                    ..RegisterParams::default()
                                },
                                None,
                                peer,
                                mcp_session_id,
                                false,
                            )
                            .await?
                            .data;
                        (
                            (reg.session.session_id, reg.session.session_epoch),
                            reg.echo_rendered,
                            Some(reg.session_secret),
                        )
                    }
                    Err(err) => return Err(err),
                },
            };

        on_bind(session_id.clone(), session_epoch).await;

        let effective_timeout = resolve_timeout(
            params.timeout_seconds,
            self.sessions_config.max_wait_seconds,
        )?;
        let deadline = effective_timeout.map(|dur| tokio::time::Instant::now() + dur);

        if self.shutdown_token.is_cancelled() {
            return Ok((
                session_id,
                CommandEnvelope::new(WaitOutcome::BrokerRestarting.into_response(
                    &self.display,
                    echo_rendered,
                    auto_secret,
                    self.clock.now_ms()?,
                )),
            ));
        }

        if cancel.is_cancelled() {
            return Ok((
                session_id,
                CommandEnvelope::new(WaitOutcome::Cancelled.into_response(
                    &self.display,
                    echo_rendered,
                    auto_secret,
                    self.clock.now_ms()?,
                )),
            ));
        }

        let waiter = self
            .hub
            .register_waiter_with_owner(&session_id, mcp_session_id.map(str::to_owned));
        let notifier = waiter.notifier();
        let superseded = waiter.token();
        let heartbeat_interval = wait_heartbeat_interval(self.sessions_config.ttl_seconds);

        let outcome = loop {
            if self.shutdown_token.is_cancelled() {
                break WaitOutcome::BrokerRestarting;
            }
            if cancel.is_cancelled() || superseded.is_cancelled() {
                break WaitOutcome::Cancelled;
            }

            // Register interest before checking storage so a concurrent `send_message`
            // cannot slip between the empty drain and awaiting `notified`.
            let notified = notifier.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let now = self.clock.now_ms()?;
            let reverse_sync = self.reverse_sync_context(now)?;
            let drained = {
                let mut store = self.store.lock().await;
                if self.shutdown_token.is_cancelled() {
                    break WaitOutcome::BrokerRestarting;
                }
                if cancel.is_cancelled() || superseded.is_cancelled() {
                    break WaitOutcome::Cancelled;
                }
                store.drain_unread_with_reverse_sync(
                    &session_id,
                    now,
                    self.redelivery_policy(),
                    reverse_sync.as_ref(),
                )?
            };

            if !drained.reverse_outbox.is_empty() {
                self.notify_federation_outbox();
            }
            if !drained.delivered.is_empty() {
                self.hub.notify_delivery(&session_id);
                break WaitOutcome::Delivered(drained.delivered);
            }

            match deadline {
                Some(until) => {
                    tokio::select! {
                        biased;
                        () = self.shutdown_token.cancelled() => {
                            break WaitOutcome::BrokerRestarting;
                        }
                        () = cancel.cancelled() => {
                            break WaitOutcome::Cancelled;
                        }
                        () = superseded.cancelled() => {
                            break WaitOutcome::Cancelled;
                        }
                        () = tokio::time::sleep_until(until) => {
                            break WaitOutcome::TimedOut;
                        }
                        () = &mut notified => {}
                        () = tokio::time::sleep(heartbeat_interval) => {}
                    }
                }
                None => {
                    tokio::select! {
                        biased;
                        () = self.shutdown_token.cancelled() => {
                            break WaitOutcome::BrokerRestarting;
                        }
                        () = cancel.cancelled() => {
                            break WaitOutcome::Cancelled;
                        }
                        () = superseded.cancelled() => {
                            break WaitOutcome::Cancelled;
                        }
                        () = &mut notified => {}
                        () = tokio::time::sleep(heartbeat_interval) => {}
                    }
                }
            }
        };

        drop(waiter);
        let finished_now = self.clock.now_ms()?;
        let awareness = match &outcome {
            WaitOutcome::Delivered(_) => {
                self.take_caller_awareness(&session_id, finished_now, true)
                    .await?
            }
            WaitOutcome::TimedOut => {
                self.compute_caller_awareness(&session_id, finished_now)
                    .await?
            }
            WaitOutcome::Cancelled | WaitOutcome::BrokerRestarting => None,
        };
        let mut response = outcome.into_response_with_body_mode(
            &self.display,
            echo_rendered,
            preserve_body,
            auto_secret,
            finished_now,
        );
        response.rendered = self.attach_awareness_footer(response.rendered, awareness.as_ref());
        Ok((
            session_id,
            CommandEnvelope::with_awareness(response, awareness),
        ))
    }
}

fn resolve_timeout(
    requested_seconds: Option<i64>,
    max_wait_seconds: u64,
) -> Result<Option<Duration>, BrokerError> {
    let requested = match requested_seconds {
        None | Some(-1) => None,
        Some(secs) if secs < -1 => return Err(BrokerError::InvalidTimeout { value: secs }),
        Some(secs) => Some(Duration::from_secs(u64::try_from(secs).unwrap_or(0))),
    };

    let cap = if max_wait_seconds == 0 {
        None
    } else {
        Some(Duration::from_secs(max_wait_seconds))
    };

    let effective = match (requested, cap) {
        (Some(req), Some(limit)) => Some(req.min(limit)),
        (Some(req), None) => Some(req),
        (None, Some(limit)) => Some(limit),
        (None, None) => None,
    };
    Ok(effective)
}

/// Computes how often a parked `wait_for_message` call refreshes `last_seen_at`
/// so long-lived background listeners stay visible in `list_sessions` past `sessions.ttl_seconds`.
pub(super) fn wait_heartbeat_interval(ttl_seconds: u64) -> Duration {
    let half_ttl_ms = ttl_seconds.saturating_mul(1000) / 2;
    Duration::from_millis(half_ttl_ms.clamp(250, 300_000))
}
