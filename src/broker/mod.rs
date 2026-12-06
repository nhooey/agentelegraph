//! Broker service coordinating durable storage, in-process waiter wakeups, and Claude channel push.

pub mod hub;

use std::sync::Arc;
use std::time::Duration;

use rmcp::service::{Peer, RoleServer};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::channels::ChannelRegistry;
use crate::config::SessionsConfig;
use crate::core::{
    ClientVendor, DisplayFormat, DomainError, MessageId, MessageRecord, RecipientStatus,
    RegisterInput, RenderTarget, SendMessageInput, SessionId, SessionRow, SessionSecret,
    TimestampMs, format_inbound_batch_plain_with_style, format_message_with_style,
    format_recipient_warning, format_registration_with_style, format_revoke_with_style,
    format_sessions_with_style,
};
use crate::protocol::mcp::{
    ListSessionsParams, ListSessionsResponse, RegisterParams, RegisterResponse,
    RevokeMessageParams, RevokeMessageResponse, SendMessageParams, SendMessageResponse,
    WaitForMessageParams, WaitForMessageResponse,
};
use crate::storage::{BrokerStore, StorageError};
use crate::util::now_unix_ms;

pub use hub::{WaiterGuard, WakeupHub};

/// Typed errors produced by broker operations.
#[derive(Debug, thiserror::Error)]
pub enum BrokerError {
    #[error(transparent)]
    Domain(#[from] DomainError),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error("invalid timeout_seconds ({value}): must be -1 or >= 0")]
    InvalidTimeout { value: i64 },
    #[error("{}", format_unknown_target_with_peers(target, active_sessions))]
    UnknownTargetSession {
        target: SessionId,
        active_sessions: Vec<SessionId>,
    },
}

fn format_unknown_target_with_peers(target: &SessionId, active_sessions: &[SessionId]) -> String {
    if active_sessions.is_empty() {
        format!("target session \"{target}\" is not registered; no active sessions are registered")
    } else {
        let peers = active_sessions
            .iter()
            .map(|id| format!("\"{id}\""))
            .collect::<Vec<_>>()
            .join(", ");
        format!("target session \"{target}\" is not registered; active sessions: {peers}")
    }
}

/// Snapshot of live broker health counters reported by `/healthz`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HealthMetrics {
    pub active_sessions: usize,
    pub pending_messages: usize,
    pub channel_subscribers: usize,
}

/// Mutually exclusive outcome of a `wait_for_message` call.
///
/// Makes illegal flag combinations (`timed_out && cancelled`, `timed_out && !messages.is_empty()`)
/// unrepresentable before converting into [`WaitForMessageResponse`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitOutcome {
    Delivered(Vec<MessageRecord>),
    TimedOut,
    Cancelled,
}

impl WaitOutcome {
    /// Converts this outcome into the wire [`WaitForMessageResponse`], rendering delivered
    /// messages with `display`.
    pub fn into_response(
        self,
        display: &DisplayFormat,
        echo_rendered: bool,
        session_secret: Option<String>,
    ) -> WaitForMessageResponse {
        match self {
            Self::Delivered(messages) => {
                let rendered = messages
                    .iter()
                    .map(|msg| {
                        format_message_with_style(
                            &display.inbound_prefix,
                            msg.from_session.as_str(),
                            msg.thread_id.as_deref(),
                            msg.id.as_i64(),
                            &msg.body,
                            display,
                            RenderTarget::Markdown,
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n");
                let rendered_plain = format_inbound_batch_plain_with_style(&messages, display);
                WaitForMessageResponse {
                    messages,
                    timed_out: false,
                    cancelled: false,
                    echo_rendered,
                    rendered: Some(rendered),
                    rendered_plain,
                    session_secret,
                }
            }
            Self::TimedOut => WaitForMessageResponse {
                messages: Vec::new(),
                timed_out: true,
                cancelled: false,
                echo_rendered,
                rendered: None,
                rendered_plain: None,
                session_secret,
            },
            Self::Cancelled => WaitForMessageResponse {
                messages: Vec::new(),
                timed_out: false,
                cancelled: true,
                echo_rendered,
                rendered: None,
                rendered_plain: None,
                session_secret,
            },
        }
    }
}

/// Shared broker service coordinating storage, in-process wakeups, and Claude channel push.
#[derive(Clone)]
pub struct BrokerService {
    store: Arc<Mutex<Box<dyn BrokerStore>>>,
    hub: WakeupHub,
    channels: ChannelRegistry,
    sessions_config: SessionsConfig,
    display: DisplayFormat,
}

impl BrokerService {
    pub fn new(store: Box<dyn BrokerStore>, sessions_config: SessionsConfig) -> Self {
        Self::with_display_format(store, sessions_config, DisplayFormat::default())
    }

    pub fn with_display_format(
        store: Box<dyn BrokerStore>,
        sessions_config: SessionsConfig,
        display_format: DisplayFormat,
    ) -> Self {
        Self {
            store: Arc::new(Mutex::new(store)),
            hub: WakeupHub::new(),
            channels: ChannelRegistry::with_display_format(display_format.clone()),
            sessions_config,
            display: display_format,
        }
    }

    /// Returns the effective [`DisplayFormat`] configured on this broker.
    pub const fn display_format(&self) -> &DisplayFormat {
        &self.display
    }

    /// Checks storage readiness and returns live session, pending message, and channel counts.
    pub async fn health_metrics(&self) -> Result<HealthMetrics, BrokerError> {
        let now = now_ms()?;
        let ttl = self.sessions_config.ttl_seconds;
        let sessions = {
            let store = self.store.lock().await;
            store.health_check()?;
            store.list_sessions(now, ttl)?
        };
        let active_sessions = sessions.len();
        let pending_messages = sessions.iter().map(|s| s.unread_count).sum();
        Ok(HealthMetrics {
            active_sessions,
            pending_messages,
            channel_subscribers: self.channels.subscriber_count(),
        })
    }

    pub async fn register(
        &self,
        params: RegisterParams,
        bound_session: Option<&SessionId>,
        peer: Option<Peer<RoleServer>>,
    ) -> Result<RegisterResponse, BrokerError> {
        let raw_id = params
            .session_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("session-{}", Uuid::new_v4()));
        let session_id = SessionId::parse(&raw_id)?;
        let vendor = ClientVendor::parse(&params.vendor)?;
        let supports_claude_channel = params
            .supports_claude_channel
            .unwrap_or_else(|| vendor.default_supports_claude_channel());
        let provided_secret = params
            .session_secret
            .as_deref()
            .map(SessionSecret::parse)
            .transpose()?;
        let generated_secret = SessionSecret::parse(&Uuid::new_v4().to_string())?;
        let caller_already_bound = bound_session.is_some_and(|bound| *bound == session_id);

        let mode = params.mode.unwrap_or_default();
        let now = now_ms()?;
        let (stored, active_peers) = {
            let mut store = self.store.lock().await;
            let stored = store.register(RegisterInput {
                session_id: session_id.clone(),
                vendor,
                workspace: params.workspace,
                description: params.description,
                supports_claude_channel,
                caller_already_bound,
                provided_secret,
                generated_secret,
                now,
            })?;
            let active_peers = store.list_sessions(now, self.sessions_config.ttl_seconds)?;
            (stored, active_peers)
        };

        if supports_claude_channel {
            if let Some(peer) = peer {
                self.channels.register_peer(session_id, peer);
            }
        } else {
            self.channels.unregister_peer(&session_id);
        }

        let rendered = format_registration_with_style(
            stored.session.session_id.as_str(),
            mode,
            &self.display,
            RenderTarget::Markdown,
        );
        let echo_inbound_rendered = !stored
            .session
            .vendor
            .inbound_display_capability()
            .is_programmatic();
        let unread_count = active_peers
            .iter()
            .find(|peer| peer.session_id == stored.session.session_id)
            .map_or(0, |peer| peer.unread_count);

        Ok(RegisterResponse {
            session: stored.session,
            session_secret: stored.session_secret.as_str().to_owned(),
            created: stored.created,
            mode,
            rendered,
            echo_inbound_rendered,
            unread_count,
            active_peers,
        })
    }

    /// Resolves and authorizes the acting session for `send_message` or `wait_for_message`.
    pub async fn resolve_authorized_session(
        &self,
        bound_session: Option<&SessionId>,
        requested: Option<&str>,
        provided_secret: Option<&str>,
    ) -> Result<SessionId, BrokerError> {
        match bound_session {
            Some(bound) => match requested.filter(|s| !s.trim().is_empty()) {
                None => Ok(bound.clone()),
                Some(raw) => {
                    let parsed = SessionId::parse(raw)?;
                    if parsed == *bound {
                        Ok(parsed)
                    } else {
                        Err(BrokerError::Domain(DomainError::UnauthorizedSession {
                            session_id: parsed,
                        }))
                    }
                }
            },
            None => {
                let Some(raw_id) = requested.filter(|s| !s.trim().is_empty()) else {
                    return Err(BrokerError::Domain(DomainError::SessionNotBound));
                };
                let parsed = SessionId::parse(raw_id)?;
                let Some(raw_secret) = provided_secret.filter(|s| !s.trim().is_empty()) else {
                    return Err(BrokerError::Domain(DomainError::SessionNotBound));
                };
                let secret = SessionSecret::parse(raw_secret)?;
                let valid = {
                    let store = self.store.lock().await;
                    store.verify_session_secret(&parsed, &secret)?
                };
                if valid {
                    Ok(parsed)
                } else {
                    Err(BrokerError::Domain(DomainError::UnauthorizedSession {
                        session_id: parsed,
                    }))
                }
            }
        }
    }

    pub async fn list_sessions(
        &self,
        params: ListSessionsParams,
    ) -> Result<ListSessionsResponse, BrokerError> {
        let now = now_ms()?;
        let ttl = params
            .ttl_seconds
            .unwrap_or(self.sessions_config.ttl_seconds);
        let sessions = {
            let store = self.store.lock().await;
            store.list_sessions(now, ttl)?
        };
        let rows: Vec<SessionRow<'_>> = sessions.iter().map(SessionRow::from).collect();
        let rendered = format_sessions_with_style(&rows, &self.display, RenderTarget::Markdown);
        Ok(ListSessionsResponse { sessions, rendered })
    }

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
        let to_session = SessionId::parse(&params.to_session)?;
        let now = now_ms()?;

        let (message, recipient_last_seen_at) = {
            let mut store = self.store.lock().await;
            let message = match store.send_message(SendMessageInput {
                from_session,
                to_session: to_session.clone(),
                thread_id: params.thread_id,
                body: params.body,
                metadata: params.metadata,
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
            let recipient_last_seen_at = store
                .get_session(&to_session)?
                .map_or(now, |record| record.last_seen_at);
            (message, recipient_last_seen_at)
        };

        let had_waiter = self.hub.has_active_waiter(&to_session);
        // Immediately wake any parked `wait_for_message` call.
        self.hub.notify(&to_session);
        // Push over Claude Code MCP Channels if the target has an active channel stream.
        let pushed_via_claude_channel = self.channels.push_message(&message).await;
        let has_listener =
            had_waiter || pushed_via_claude_channel || self.channels.has_subscriber(&to_session);
        let recipient_status = RecipientStatus::classify(
            has_listener,
            recipient_last_seen_at,
            now,
            self.sessions_config.ttl_seconds,
        );
        let recipient_warning = format_recipient_warning(
            message.to_session.as_str(),
            recipient_status,
            recipient_last_seen_at,
            now,
            &self.display,
        );

        let base_rendered = format_message_with_style(
            &self.display.outbound_prefix,
            message.to_session.as_str(),
            message.thread_id.as_deref(),
            message.id.as_i64(),
            &message.body,
            &self.display,
            RenderTarget::Markdown,
        );
        let rendered = match &recipient_warning {
            Some(warning) => format!("{base_rendered}\n{warning}"),
            None => base_rendered,
        };

        Ok(SendMessageResponse {
            message,
            pushed_via_claude_channel,
            recipient_status,
            recipient_last_seen_at,
            recipient_warning,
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

    /// Waits for unread messages for the authorized session, returning the resolved
    /// [`SessionId`] alongside the wire response so callers can bind unbound connections
    /// without re-parsing parameters.
    ///
    /// When the connection is unbound and `session_secret` is omitted, supplying
    /// `session_id`, `vendor`, and `workspace` auto-registers the session before waiting.
    pub async fn wait_for_message(
        &self,
        params: WaitForMessageParams,
        bound_session: Option<&SessionId>,
        peer: Option<Peer<RoleServer>>,
        cancel: CancellationToken,
    ) -> Result<(SessionId, WaitForMessageResponse), BrokerError> {
        let should_auto_register = bound_session.is_none()
            && params
                .session_secret
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
            && params
                .session_id
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            && params
                .vendor
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            && params
                .workspace
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());

        let (session_id, echo_rendered, auto_secret) = if should_auto_register {
            let vendor = params.vendor.unwrap_or_default();
            let workspace = params.workspace.unwrap_or_default();
            let reg = self
                .register(
                    RegisterParams {
                        session_id: params.session_id,
                        vendor,
                        workspace,
                        description: params.description,
                        supports_claude_channel: None,
                        session_secret: None,
                        mode: params.mode,
                    },
                    None,
                    peer,
                )
                .await?;
            (
                reg.session.session_id,
                reg.echo_inbound_rendered,
                Some(reg.session_secret),
            )
        } else {
            let session_id = self
                .resolve_authorized_session(
                    bound_session,
                    params.session_id.as_deref(),
                    params.session_secret.as_deref(),
                )
                .await?;
            let echo_rendered = {
                let store = self.store.lock().await;
                store
                    .get_session(&session_id)?
                    .is_none_or(|s| !s.vendor.inbound_display_capability().is_programmatic())
            };
            (session_id, echo_rendered, None)
        };

        let effective_timeout = resolve_timeout(
            params.timeout_seconds,
            self.sessions_config.max_wait_seconds,
        )?;
        let deadline = effective_timeout.map(|dur| tokio::time::Instant::now() + dur);

        if cancel.is_cancelled() {
            return Ok((
                session_id,
                WaitOutcome::Cancelled.into_response(&self.display, echo_rendered, auto_secret),
            ));
        }

        let waiter = self.hub.register_waiter(&session_id);
        let notifier = waiter.notifier();
        let superseded = waiter.token();
        let heartbeat_interval = wait_heartbeat_interval(self.sessions_config.ttl_seconds);

        let outcome = loop {
            if cancel.is_cancelled() || superseded.is_cancelled() {
                break WaitOutcome::Cancelled;
            }

            // Register interest before checking storage so a concurrent `send_message`
            // cannot slip between the empty drain and awaiting `notified`.
            let notified = notifier.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let now = now_ms()?;
            let drained = {
                let mut store = self.store.lock().await;
                if cancel.is_cancelled() || superseded.is_cancelled() {
                    break WaitOutcome::Cancelled;
                }
                store.drain_unread(&session_id, now)?
            };

            if !drained.is_empty() {
                break WaitOutcome::Delivered(drained);
            }

            match deadline {
                Some(until) => {
                    tokio::select! {
                        biased;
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
        Ok((
            session_id,
            outcome.into_response(&self.display, echo_rendered, auto_secret),
        ))
    }

    /// Cancels the active `wait_for_message` listener for `session_id`, if any.
    pub fn cancel_waiter(&self, session_id: &SessionId) -> bool {
        self.hub.cancel_waiter(session_id)
    }

    /// Cancels all active `wait_for_message` listeners across all sessions.
    pub fn cancel_all_waiters(&self) -> usize {
        self.hub.cancel_all_waiters()
    }

    pub const fn session_ttl_seconds(&self) -> u64 {
        self.sessions_config.ttl_seconds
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
fn wait_heartbeat_interval(ttl_seconds: u64) -> Duration {
    let half_ttl_ms = ttl_seconds.saturating_mul(1000) / 2;
    Duration::from_millis(half_ttl_ms.clamp(250, 300_000))
}

fn now_ms() -> Result<TimestampMs, DomainError> {
    TimestampMs::new(now_unix_ms())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::collections::BTreeMap;

    use crate::storage::InMemoryStore;

    use super::*;

    fn test_broker() -> BrokerService {
        BrokerService::new(
            Box::new(InMemoryStore::new()),
            SessionsConfig {
                ttl_seconds: 3600,
                max_wait_seconds: 0,
            },
        )
    }

    #[tokio::test]
    async fn wait_for_message_wakes_immediately_on_send() {
        let broker = test_broker();
        let agy_reg = broker
            .register(
                RegisterParams {
                    session_id: Some("agy".to_owned()),
                    vendor: "antigravity".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: None,
                },
                None,
                None,
            )
            .await
            .unwrap();
        let codex_reg = broker
            .register(
                RegisterParams {
                    session_id: Some("codex".to_owned()),
                    vendor: "codex".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: None,
                },
                None,
                None,
            )
            .await
            .unwrap();

        let waiter_broker = broker.clone();
        let agy_id = agy_reg.session.session_id.clone();
        let waiter = tokio::spawn(async move {
            waiter_broker
                .wait_for_message(
                    WaitForMessageParams {
                        session_id: None,
                        timeout_seconds: Some(-1),
                        ..WaitForMessageParams::default()
                    },
                    Some(&agy_id),
                    None,
                    CancellationToken::new(),
                )
                .await
                .unwrap()
        });

        tokio::time::sleep(Duration::from_millis(20)).await;
        broker
            .send_message(
                SendMessageParams {
                    from_session: None,
                    to_session: "agy".to_owned(),
                    body: "ping from codex".to_owned(),
                    thread_id: None,
                    metadata: BTreeMap::new(),
                    session_secret: None,
                },
                Some(&codex_reg.session.session_id),
            )
            .await
            .unwrap();

        let (resolved_id, resp) = tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(resolved_id, agy_reg.session.session_id);
        assert!(!resp.timed_out);
        assert_eq!(resp.messages.len(), 1);
        assert_eq!(resp.messages[0].body, "ping from codex");
    }

    #[tokio::test]
    async fn wait_for_message_returns_timed_out_when_empty() {
        let broker = test_broker();
        let reg = broker
            .register(
                RegisterParams {
                    session_id: Some("opencode".to_owned()),
                    vendor: "opencode".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: None,
                },
                None,
                None,
            )
            .await
            .unwrap();

        let (_, resp) = broker
            .wait_for_message(
                WaitForMessageParams {
                    session_id: Some("opencode".to_owned()),
                    timeout_seconds: Some(0),
                    ..WaitForMessageParams::default()
                },
                Some(&reg.session.session_id),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(resp.timed_out);
        assert!(!resp.cancelled);
        assert!(resp.messages.is_empty());
    }

    #[tokio::test]
    async fn spoofing_another_session_is_rejected() {
        let broker = test_broker();
        let agy = broker
            .register(
                RegisterParams {
                    session_id: Some("agy".to_owned()),
                    vendor: "antigravity".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: None,
                },
                None,
                None,
            )
            .await
            .unwrap();
        let codex = broker
            .register(
                RegisterParams {
                    session_id: Some("codex".to_owned()),
                    vendor: "codex".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: None,
                },
                None,
                None,
            )
            .await
            .unwrap();

        let err = broker
            .send_message(
                SendMessageParams {
                    from_session: Some("codex".to_owned()),
                    to_session: "codex".to_owned(),
                    body: "forged".to_owned(),
                    thread_id: None,
                    metadata: BTreeMap::new(),
                    session_secret: None,
                },
                Some(&agy.session.session_id),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            BrokerError::Domain(DomainError::UnauthorizedSession { .. })
        ));

        let drain_err = broker
            .wait_for_message(
                WaitForMessageParams {
                    session_id: Some("agy".to_owned()),
                    timeout_seconds: Some(0),
                    ..WaitForMessageParams::default()
                },
                Some(&codex.session.session_id),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            drain_err,
            BrokerError::Domain(DomainError::UnauthorizedSession { .. })
        ));
    }

    #[tokio::test]
    async fn cancelled_wait_for_message_exits_without_draining_subsequent_message() {
        let broker = test_broker();
        let agy = broker
            .register(
                RegisterParams {
                    session_id: Some("agy".to_owned()),
                    vendor: "antigravity".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: None,
                },
                None,
                None,
            )
            .await
            .unwrap();
        let codex = broker
            .register(
                RegisterParams {
                    session_id: Some("codex".to_owned()),
                    vendor: "codex".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: None,
                },
                None,
                None,
            )
            .await
            .unwrap();

        let cancel = CancellationToken::new();
        let waiter_cancel = cancel.clone();
        let waiter_broker = broker.clone();
        let agy_id = agy.session.session_id.clone();
        let cancelled_waiter = tokio::spawn(async move {
            waiter_broker
                .wait_for_message(
                    WaitForMessageParams {
                        session_id: None,
                        timeout_seconds: Some(-1),
                        ..WaitForMessageParams::default()
                    },
                    Some(&agy_id),
                    None,
                    waiter_cancel,
                )
                .await
                .unwrap()
        });

        tokio::time::sleep(Duration::from_millis(20)).await;
        cancel.cancel();

        let (_, cancelled_resp) = tokio::time::timeout(Duration::from_secs(1), cancelled_waiter)
            .await
            .expect("cancelled waiter must exit immediately")
            .unwrap();
        assert!(cancelled_resp.cancelled);
        assert!(!cancelled_resp.timed_out);
        assert!(cancelled_resp.messages.is_empty());

        // Sending a message after cancellation must still be deliverable to the next waiter.
        broker
            .send_message(
                SendMessageParams {
                    from_session: None,
                    to_session: "agy".to_owned(),
                    body: "delivered to live waiter".to_owned(),
                    thread_id: None,
                    metadata: BTreeMap::new(),
                    session_secret: None,
                },
                Some(&codex.session.session_id),
            )
            .await
            .unwrap();

        let (_, next_resp) = broker
            .wait_for_message(
                WaitForMessageParams {
                    session_id: None,
                    timeout_seconds: Some(0),
                    ..WaitForMessageParams::default()
                },
                Some(&agy.session.session_id),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(!next_resp.cancelled);
        assert!(!next_resp.timed_out);
        assert_eq!(next_resp.messages.len(), 1);
        assert_eq!(next_resp.messages[0].body, "delivered to live waiter");
    }

    #[tokio::test]
    async fn newer_wait_for_message_supersedes_previous_waiter_without_stealing_message() {
        let broker = test_broker();
        let agy = broker
            .register(
                RegisterParams {
                    session_id: Some("agy".to_owned()),
                    vendor: "antigravity".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: None,
                },
                None,
                None,
            )
            .await
            .unwrap();
        let codex = broker
            .register(
                RegisterParams {
                    session_id: Some("codex".to_owned()),
                    vendor: "codex".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: None,
                },
                None,
                None,
            )
            .await
            .unwrap();

        // Park an older waiter (simulating a stale connection that never sent cancel).
        let first_broker = broker.clone();
        let first_id = agy.session.session_id.clone();
        let first_waiter = tokio::spawn(async move {
            first_broker
                .wait_for_message(
                    WaitForMessageParams {
                        session_id: None,
                        timeout_seconds: Some(-1),
                        ..WaitForMessageParams::default()
                    },
                    Some(&first_id),
                    None,
                    CancellationToken::new(),
                )
                .await
                .unwrap()
        });

        tokio::time::sleep(Duration::from_millis(20)).await;

        // Start a newer waiter for the same session_id; it must supersede the first.
        let second_broker = broker.clone();
        let second_id = agy.session.session_id.clone();
        let second_waiter = tokio::spawn(async move {
            second_broker
                .wait_for_message(
                    WaitForMessageParams {
                        session_id: None,
                        timeout_seconds: Some(-1),
                        ..WaitForMessageParams::default()
                    },
                    Some(&second_id),
                    None,
                    CancellationToken::new(),
                )
                .await
                .unwrap()
        });

        let (_, first_resp) = tokio::time::timeout(Duration::from_secs(1), first_waiter)
            .await
            .expect("superseded waiter must exit immediately")
            .unwrap();
        assert!(first_resp.cancelled);
        assert!(!first_resp.timed_out);
        assert!(first_resp.messages.is_empty());

        // Now send a message; the live second waiter must receive it.
        broker
            .send_message(
                SendMessageParams {
                    from_session: None,
                    to_session: "agy".to_owned(),
                    body: "only for live waiter".to_owned(),
                    thread_id: None,
                    metadata: BTreeMap::new(),
                    session_secret: None,
                },
                Some(&codex.session.session_id),
            )
            .await
            .unwrap();

        let (_, second_resp) = tokio::time::timeout(Duration::from_secs(1), second_waiter)
            .await
            .expect("live waiter should receive the message")
            .unwrap();
        assert!(!second_resp.cancelled);
        assert!(!second_resp.timed_out);
        assert_eq!(second_resp.messages.len(), 1);
        assert_eq!(second_resp.messages[0].body, "only for live waiter");
    }

    #[tokio::test]
    async fn pre_cancelled_wait_for_message_does_not_drain_or_supersede_active_waiter() {
        let broker = test_broker();
        let agy = broker
            .register(
                RegisterParams {
                    session_id: Some("agy".to_owned()),
                    vendor: "antigravity".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: None,
                },
                None,
                None,
            )
            .await
            .unwrap();
        let codex = broker
            .register(
                RegisterParams {
                    session_id: Some("codex".to_owned()),
                    vendor: "codex".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: None,
                },
                None,
                None,
            )
            .await
            .unwrap();

        let active_broker = broker.clone();
        let active_id = agy.session.session_id.clone();
        let active_waiter = tokio::spawn(async move {
            active_broker
                .wait_for_message(
                    WaitForMessageParams {
                        session_id: None,
                        timeout_seconds: Some(-1),
                        ..WaitForMessageParams::default()
                    },
                    Some(&active_id),
                    None,
                    CancellationToken::new(),
                )
                .await
                .unwrap()
        });

        tokio::time::sleep(Duration::from_millis(20)).await;

        let pre_cancelled = CancellationToken::new();
        pre_cancelled.cancel();
        let (_, cancelled_resp) = broker
            .wait_for_message(
                WaitForMessageParams {
                    session_id: None,
                    timeout_seconds: Some(-1),
                    ..WaitForMessageParams::default()
                },
                Some(&agy.session.session_id),
                None,
                pre_cancelled,
            )
            .await
            .unwrap();
        assert!(cancelled_resp.cancelled);
        assert!(cancelled_resp.messages.is_empty());

        // The active waiter must still be alive and receive the message.
        broker
            .send_message(
                SendMessageParams {
                    from_session: None,
                    to_session: "agy".to_owned(),
                    body: "active waiter unaffected".to_owned(),
                    thread_id: None,
                    metadata: BTreeMap::new(),
                    session_secret: None,
                },
                Some(&codex.session.session_id),
            )
            .await
            .unwrap();

        let (_, active_resp) = tokio::time::timeout(Duration::from_secs(1), active_waiter)
            .await
            .expect("active waiter should remain active and receive message")
            .unwrap();
        assert!(!active_resp.cancelled);
        assert_eq!(active_resp.messages.len(), 1);
        assert_eq!(active_resp.messages[0].body, "active waiter unaffected");
    }

    #[test]
    fn wait_heartbeat_interval_scales_with_ttl_and_caps_at_five_minutes() {
        assert_eq!(wait_heartbeat_interval(3600), Duration::from_secs(300));
        assert_eq!(wait_heartbeat_interval(120), Duration::from_secs(60));
        assert_eq!(wait_heartbeat_interval(2), Duration::from_secs(1));
        assert_eq!(wait_heartbeat_interval(1), Duration::from_millis(500));
    }

    #[tokio::test]
    async fn parked_wait_for_message_refreshes_last_seen_past_session_ttl() {
        let broker = BrokerService::new(
            Box::new(InMemoryStore::new()),
            SessionsConfig {
                ttl_seconds: 1,
                max_wait_seconds: 0,
            },
        );
        let reg = broker
            .register(
                RegisterParams {
                    session_id: Some("agy-parked".to_owned()),
                    vendor: "antigravity".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: None,
                },
                None,
                None,
            )
            .await
            .unwrap();
        let initial_last_seen = reg.session.last_seen_at;

        let cancel = CancellationToken::new();
        let waiter_cancel = cancel.clone();
        let waiter_broker = broker.clone();
        let waiter_id = reg.session.session_id.clone();
        let waiter = tokio::spawn(async move {
            waiter_broker
                .wait_for_message(
                    WaitForMessageParams {
                        session_id: None,
                        timeout_seconds: Some(-1),
                        ..WaitForMessageParams::default()
                    },
                    Some(&waiter_id),
                    None,
                    waiter_cancel,
                )
                .await
                .unwrap()
        });

        tokio::time::sleep(Duration::from_millis(1300)).await;

        let listed = broker
            .list_sessions(ListSessionsParams::default())
            .await
            .unwrap();
        assert_eq!(
            listed.sessions.len(),
            1,
            "parked waiter must remain listed past ttl_seconds"
        );
        assert!(
            listed.sessions[0].last_seen_at > initial_last_seen,
            "parked waiter must advance last_seen_at while idle"
        );

        cancel.cancel();
        let (_, resp) = tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .unwrap()
            .unwrap();
        assert!(resp.cancelled);
        assert_eq!(resp.rendered, None);
    }

    #[tokio::test]
    async fn tool_responses_include_broker_rendered_markdown_with_display_overrides() {
        let custom_display = DisplayFormat {
            inbound_prefix: "IN ❮".to_owned(),
            outbound_prefix: "OUT ❯".to_owned(),
            sessions_prefix: "PEERS ❯".to_owned(),
            underline_headers: false,
            frame_body: false,
            quote_thread: false,
            ..DisplayFormat::default()
        };
        let broker = BrokerService::with_display_format(
            Box::new(InMemoryStore::new()),
            SessionsConfig {
                ttl_seconds: 60,
                max_wait_seconds: 0,
            },
            custom_display,
        );

        let sender = broker
            .register(
                RegisterParams {
                    session_id: Some("sender-1".to_owned()),
                    vendor: "antigravity".to_owned(),
                    workspace: "repo-a".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: None,
                },
                None,
                None,
            )
            .await
            .unwrap();
        let receiver = broker
            .register(
                RegisterParams {
                    session_id: Some("receiver-1".to_owned()),
                    vendor: "codex".to_owned(),
                    workspace: "repo-b".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: None,
                },
                None,
                None,
            )
            .await
            .unwrap();

        let listed = broker
            .list_sessions(ListSessionsParams::default())
            .await
            .unwrap();
        assert!(listed.rendered.starts_with("PEERS ❯ 🤖·`2`\n\n| Session |"));
        assert!(
            listed
                .rendered
                .contains("| `sender-1` | `antigravity` | 0 | `repo-a` |")
        );

        let sent = broker
            .send_message(
                SendMessageParams {
                    from_session: None,
                    to_session: "receiver-1".to_owned(),
                    body: "Please run tests".to_owned(),
                    thread_id: Some("CI check".to_owned()),
                    metadata: BTreeMap::new(),
                    session_secret: None,
                },
                Some(&sender.session.session_id),
            )
            .await
            .unwrap();
        assert_eq!(sent.recipient_status, RecipientStatus::Idle);
        let warning = sent
            .recipient_warning
            .as_deref()
            .expect("idle recipient should include recipient_warning");
        assert!(
            warning.starts_with("ℹ️ 🤖·receiver-1 is not currently listening (last seen "),
            "unexpected warning: {warning}"
        );
        assert_eq!(
            sent.rendered,
            format!(
                "OUT ❯ 🤖·`receiver-1`  🧵·`CI check`  🔖·`{}`\n\nPlease run tests\n{warning}",
                sent.message.id.as_i64()
            )
        );

        let (_, received) = broker
            .wait_for_message(
                WaitForMessageParams {
                    session_id: None,
                    timeout_seconds: Some(0),
                    ..WaitForMessageParams::default()
                },
                Some(&receiver.session.session_id),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(received.echo_rendered);
        assert_eq!(
            received.rendered.as_deref(),
            Some(
                format!(
                    "IN ❮ 🤖·`sender-1`  🧵·`CI check`  🔖·`{}`\n\nPlease run tests",
                    sent.message.id.as_i64()
                )
                .as_str()
            )
        );
        assert_eq!(
            received.rendered_plain.as_deref(),
            Some(
                format!(
                    "IN ❮ 🤖·sender-1  🧵·CI check  🔖·{}\nPlease run tests",
                    sent.message.id.as_i64()
                )
                .as_str()
            )
        );

        let (_, empty) = broker
            .wait_for_message(
                WaitForMessageParams {
                    session_id: None,
                    timeout_seconds: Some(0),
                    ..WaitForMessageParams::default()
                },
                Some(&receiver.session.session_id),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(empty.rendered, None);
        assert_eq!(empty.rendered_plain, None);
    }

    #[tokio::test]
    async fn wait_for_message_auto_registers_unbound_session_and_unknown_target_lists_peers() {
        let broker = test_broker();

        let (resolved_id, drain_resp) = broker
            .wait_for_message(
                WaitForMessageParams {
                    session_id: Some("agy-auto".to_owned()),
                    timeout_seconds: Some(0),
                    vendor: Some("antigravity".to_owned()),
                    workspace: Some("agentelegraph".to_owned()),
                    description: Some("auto listener".to_owned()),
                    mode: Some(crate::core::RegisterMode::Listen),
                    ..WaitForMessageParams::default()
                },
                None,
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(resolved_id.as_str(), "agy-auto");
        assert!(drain_resp.timed_out);
        assert!(drain_resp.echo_rendered);
        assert!(drain_resp.session_secret.is_some());

        let claude = broker
            .register(
                RegisterParams {
                    session_id: Some("claude-peer".to_owned()),
                    vendor: "claude-code".to_owned(),
                    workspace: "agentelegraph".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: Some(crate::core::RegisterMode::OnDemand),
                },
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(claude.mode, crate::core::RegisterMode::OnDemand);
        assert!(!claude.echo_inbound_rendered);
        assert_eq!(
            claude.rendered,
            "📡 ❯ 🤖·`claude-peer` registered, check inbox on demand"
        );
        assert_eq!(claude.active_peers.len(), 2);

        let err = broker
            .send_message(
                SendMessageParams {
                    from_session: None,
                    to_session: "nonexistent-peer".to_owned(),
                    body: "hello".to_owned(),
                    thread_id: None,
                    metadata: BTreeMap::new(),
                    session_secret: None,
                },
                Some(&claude.session.session_id),
            )
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("nonexistent-peer"), "got: {msg}");
        assert!(msg.contains("agy-auto"), "got: {msg}");
        assert!(msg.contains("claude-peer"), "got: {msg}");
    }

    #[tokio::test]
    async fn register_reports_pending_unread_count_on_reconnect() {
        let broker = test_broker();
        let receiver = broker
            .register(
                RegisterParams {
                    session_id: Some("claude-reconnect".to_owned()),
                    vendor: "claude-code".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: Some(crate::core::RegisterMode::Listen),
                },
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(receiver.unread_count, 0);

        let sender = broker
            .register(
                RegisterParams {
                    session_id: Some("agy-sender".to_owned()),
                    vendor: "antigravity".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: None,
                },
                None,
                None,
            )
            .await
            .unwrap();

        for body in ["first missed note", "second missed note"] {
            broker
                .send_message(
                    SendMessageParams {
                        from_session: None,
                        to_session: "claude-reconnect".to_owned(),
                        body: body.to_owned(),
                        thread_id: None,
                        metadata: BTreeMap::new(),
                        session_secret: None,
                    },
                    Some(&sender.session.session_id),
                )
                .await
                .unwrap();
        }

        let reconnected = broker
            .register(
                RegisterParams {
                    session_id: Some("claude-reconnect".to_owned()),
                    vendor: "claude-code".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: Some(receiver.session_secret.clone()),
                    mode: Some(crate::core::RegisterMode::Listen),
                },
                None,
                None,
            )
            .await
            .unwrap();
        assert!(!reconnected.created);
        assert_eq!(reconnected.unread_count, 2);
    }

    #[tokio::test]
    async fn send_message_reports_listening_vs_idle_and_revoke_cancels_pending() {
        let broker = test_broker();
        let sender = broker
            .register(
                RegisterParams {
                    session_id: Some("sender".to_owned()),
                    vendor: "antigravity".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: None,
                },
                None,
                None,
            )
            .await
            .unwrap();
        let receiver = broker
            .register(
                RegisterParams {
                    session_id: Some("receiver".to_owned()),
                    vendor: "codex".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: None,
                },
                None,
                None,
            )
            .await
            .unwrap();

        // 1. Sending to an idle peer emits Idle status + warning in rendered.
        let idle_sent = broker
            .send_message(
                SendMessageParams {
                    from_session: None,
                    to_session: "receiver".to_owned(),
                    body: "cancel me".to_owned(),
                    thread_id: None,
                    metadata: BTreeMap::new(),
                    session_secret: None,
                },
                Some(&sender.session.session_id),
            )
            .await
            .unwrap();
        assert_eq!(idle_sent.recipient_status, RecipientStatus::Idle);
        assert!(idle_sent.recipient_warning.is_some());
        assert!(
            idle_sent
                .rendered
                .contains("ℹ️ 🤖·receiver is not currently listening")
        );

        // 2. Revoking the pending message succeeds and formats confirmation.
        let revoked = broker
            .revoke_message(
                RevokeMessageParams {
                    message_id: idle_sent.message.id.as_i64(),
                    from_session: None,
                    session_secret: None,
                },
                Some(&sender.session.session_id),
            )
            .await
            .unwrap();
        assert_eq!(revoked.message.state, crate::core::DeliveryState::Revoked);
        assert_eq!(
            revoked.rendered,
            format!(
                "↩️ ❯ 🤖·`receiver`  🔖·`{}` revoked",
                idle_sent.message.id.as_i64()
            )
        );

        // 3. Park a waiter for receiver and send again: status should be Listening with no warning.
        let waiter_broker = broker.clone();
        let recv_id = receiver.session.session_id.clone();
        let waiter = tokio::spawn(async move {
            waiter_broker
                .wait_for_message(
                    WaitForMessageParams {
                        session_id: None,
                        timeout_seconds: Some(-1),
                        ..WaitForMessageParams::default()
                    },
                    Some(&recv_id),
                    None,
                    CancellationToken::new(),
                )
                .await
                .unwrap()
        });
        tokio::time::sleep(Duration::from_millis(20)).await;

        let live_sent = broker
            .send_message(
                SendMessageParams {
                    from_session: None,
                    to_session: "receiver".to_owned(),
                    body: "live ping".to_owned(),
                    thread_id: None,
                    metadata: BTreeMap::new(),
                    session_secret: None,
                },
                Some(&sender.session.session_id),
            )
            .await
            .unwrap();
        assert_eq!(live_sent.recipient_status, RecipientStatus::Listening);
        assert_eq!(live_sent.recipient_warning, None);

        let (_, wait_resp) = tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(wait_resp.messages.len(), 1);
        assert_eq!(wait_resp.messages[0].body, "live ping");
    }
}
