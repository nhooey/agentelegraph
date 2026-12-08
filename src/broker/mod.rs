//! Broker service coordinating durable storage, in-process waiter wakeups, and Claude channel push.

pub mod hub;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rmcp::service::{Peer, RoleServer};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::channels::ChannelRegistry;
use crate::config::SessionsConfig;
use crate::core::{
    ClientVendor, DisplayFormat, DomainError, MessageBody, MessageId, MessageRecord,
    MultiRecipientItem, RecipientStatus, RegisterInput, RenderTarget, SendMessageInput, SendTarget,
    SessionFilter, SessionId, SessionRow, SessionSecret, TimestampMs, Workspace,
    check_recipient_count_guard, format_inbound_batch_plain_with_style,
    format_inbound_message_with_style, format_message_with_style, format_multi_message_with_style,
    format_recipient_warning, format_registration_with_style_and_duration,
    format_revoke_with_style, format_sessions_with_style, resolve_send_target,
};
use crate::hooks::timing::{consume_register_timing, default_register_timing_dir};
use crate::protocol::mcp::{
    ListSessionsParams, ListSessionsResponse, RecipientDelivery, RegisterParams, RegisterResponse,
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
    pub mcp_tools_listed_count: u64,
}

/// Explicit authentication and auto-registration plan for `wait_for_message`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitAuthPlan {
    /// Connection is already bound to a session; authorize against that binding without
    /// auto-registering or recovering missing sessions.
    Bound,
    /// Connection is unbound, no `session_secret` was supplied, and full registration
    /// metadata (`session_id`, `vendor`, `workspace`) is present: auto-register before waiting.
    AutoRegister,
    /// Connection is unbound and either a `session_secret` was supplied or registration
    /// metadata is incomplete: verify secret first, and when `can_recover_missing` is true,
    /// re-register seamlessly if the session row is absent (for example after a DB reset).
    AuthenticateOrRecover { can_recover_missing: bool },
}

impl WaitAuthPlan {
    /// Classifies how `wait_for_message` should authenticate or auto-register the caller.
    pub fn plan(bound_session: Option<&SessionId>, params: &WaitForMessageParams) -> Self {
        if bound_session.is_some() {
            return Self::Bound;
        }
        let has_registration_metadata = params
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
        let has_secret = params
            .session_secret
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        if !has_secret && has_registration_metadata {
            Self::AutoRegister
        } else {
            Self::AuthenticateOrRecover {
                can_recover_missing: has_registration_metadata,
            }
        }
    }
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
    now: TimestampMs,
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
    BrokerRestarting,
}

impl WaitOutcome {
    /// Converts this outcome into the wire [`WaitForMessageResponse`], rendering delivered
    /// messages with `display`.
    pub fn into_response(
        self,
        display: &DisplayFormat,
        echo_rendered: bool,
        session_secret: Option<String>,
        now: TimestampMs,
    ) -> WaitForMessageResponse {
        match self {
            Self::Delivered(messages) => {
                let rendered = messages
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
                let rendered_plain = format_inbound_batch_plain_with_style(&messages, display);
                WaitForMessageResponse {
                    messages,
                    timed_out: false,
                    cancelled: false,
                    broker_restarting: false,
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
                broker_restarting: false,
                echo_rendered,
                rendered: None,
                rendered_plain: None,
                session_secret,
            },
            Self::Cancelled => WaitForMessageResponse {
                messages: Vec::new(),
                timed_out: false,
                cancelled: true,
                broker_restarting: false,
                echo_rendered,
                rendered: None,
                rendered_plain: None,
                session_secret,
            },
            Self::BrokerRestarting => WaitForMessageResponse {
                messages: Vec::new(),
                timed_out: false,
                cancelled: true,
                broker_restarting: true,
                echo_rendered,
                rendered: None,
                rendered_plain: None,
                session_secret,
            },
        }
    }
}

/// Shared broker service coordinating storage, in-process wakeups, and Claude channel push.
///
/// # Storage locking invariants (Design It Twice)
///
/// `store` wraps `Box<dyn BrokerStore>` in a `tokio::sync::Mutex` and executes synchronous
/// `rusqlite` calls inside strictly scoped non-awaiting blocks:
///
/// - **Never `.await` while holding `self.store.lock()`:** every critical section computes its
///   storage read/write and drops the guard before any channel push, timer, or wakeup `.await`.
/// - **Why documented loopback acceptance over `spawn_blocking` or a dedicated SQLite actor:**
///   `agentelegraph` is a single-host loopback daemon serving a small number of local interactive
///   AI coding agent sessions over WAL-mode SQLite (`journal_mode = WAL`, `synchronous = NORMAL`)
///   with indexed sub-millisecond queries. Wrapping each call in `tokio::task::spawn_blocking`
///   would require `'static` cloning of inputs and `WakeupHub`/`ChannelRegistry`/`CancellationToken`
///   state or splitting atomic check-and-act sequences (`register` + `list_sessions`,
///   `send_filtered_message` guard + enqueue, `wait_for_message` cancellation + `drain_unread`).
///   A dedicated SQLite actor thread would add a command enum, oneshot allocations, and thread
///   shutdown lifecycle to every `BrokerService::new` and `InMemoryStore` test without improving
///   tail latency at local-loopback concurrency. `tokio::sync::Mutex` yields contending tasks to
///   the runtime without lock poisoning while preserving atomic composite store operations.
/// - **Revisit trigger:** if the broker is ever deployed for high-concurrency multi-host traffic
///   or multi-millisecond analytical queries, move `Box<dyn BrokerStore>` behind a dedicated
///   SQLite actor thread with a bounded command channel.
#[derive(Clone)]
pub struct BrokerService {
    store: Arc<Mutex<Box<dyn BrokerStore>>>,
    hub: WakeupHub,
    channels: ChannelRegistry,
    sessions_config: SessionsConfig,
    display: DisplayFormat,
    timing_dir: Option<PathBuf>,
    mcp_tools_listed_count: Arc<AtomicU64>,
    shutdown_token: CancellationToken,
}

impl BrokerService {
    pub fn new(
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
            timing_dir: default_register_timing_dir(),
            mcp_tools_listed_count: Arc::new(AtomicU64::new(0)),
            shutdown_token: CancellationToken::new(),
        }
    }

    pub fn with_display_format(
        store: Box<dyn BrokerStore>,
        sessions_config: SessionsConfig,
        display_format: DisplayFormat,
    ) -> Self {
        Self::new(store, sessions_config, display_format)
    }

    /// Increments and returns the monotonic count of completed MCP `tools/list` requests.
    pub fn record_mcp_tools_listed(&self) -> u64 {
        self.mcp_tools_listed_count
            .fetch_add(1, Ordering::AcqRel)
            .saturating_add(1)
    }

    /// Returns the monotonic count of completed MCP `tools/list` requests.
    #[must_use]
    pub fn mcp_tools_listed_count(&self) -> u64 {
        self.mcp_tools_listed_count.load(Ordering::Acquire)
    }

    /// Overrides the directory used to look up and consume prompt-submit registration timestamps.
    #[must_use]
    pub fn with_timing_dir(mut self, timing_dir: Option<PathBuf>) -> Self {
        self.timing_dir = timing_dir;
        self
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
            mcp_tools_listed_count: self.mcp_tools_listed_count(),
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
        let workspace = Workspace::parse(&params.workspace)?;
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
            let has_active_listener = self.has_active_listener(&session_id);
            let stored = store.register(RegisterInput {
                session_id: session_id.clone(),
                vendor,
                workspace: workspace.into_inner(),
                description: params.description,
                supports_claude_channel,
                mode,
                caller_already_bound,
                provided_secret,
                generated_secret,
                has_active_listener,
                session_ttl_seconds: self.sessions_config.ttl_seconds,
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

        let duration_ms = self.timing_dir.as_deref().and_then(|dir| {
            consume_register_timing(
                dir,
                stored.session.workspace.as_str(),
                stored.session.session_id.as_str(),
                now.as_i64(),
            )
        });
        let rendered = format_registration_with_style_and_duration(
            stored.session.session_id.as_str(),
            mode,
            duration_ms,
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
            duration_ms,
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

    fn has_active_listener(&self, session_id: &SessionId) -> bool {
        self.hub.has_active_waiter(session_id) || self.channels.has_subscriber(session_id)
    }

    async fn echo_inbound_rendered_for(&self, session_id: &SessionId) -> Result<bool, BrokerError> {
        let store = self.store.lock().await;
        Ok(store
            .get_session(session_id)?
            .is_none_or(|s| !s.vendor.inbound_display_capability().is_programmatic()))
    }

    pub async fn list_sessions(
        &self,
        params: ListSessionsParams,
        bound_session: Option<&SessionId>,
    ) -> Result<ListSessionsResponse, BrokerError> {
        let now = now_ms()?;
        let effective_ttl = params
            .ttl_seconds
            .or_else(|| params.filter.as_ref().and_then(|f| f.ttl_seconds))
            .unwrap_or(self.sessions_config.ttl_seconds);
        let fetch_ttl = if params
            .filter
            .as_ref()
            .is_some_and(SessionFilter::includes_stale)
        {
            u64::MAX
        } else {
            effective_ttl
        };
        let mut sessions = {
            let store = self.store.lock().await;
            store.list_sessions(now, fetch_ttl)?
        };
        if let Some(filter) = params.filter.as_ref() {
            sessions.retain(|peer| {
                let status = RecipientStatus::classify(
                    self.has_active_listener(&peer.session_id),
                    peer.last_seen_at,
                    now,
                    effective_ttl,
                );
                filter.matches(peer, status, bound_session, false)
            });
        }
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
        let (message, recipient_last_seen_at) = {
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
            Some(warning) => format!("{base_rendered}\n\n{warning}"),
            None => base_rendered,
        };

        Ok(SendMessageResponse {
            message: Some(message),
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
                validated_body.as_str(),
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
                message,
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
            validated_body.as_str(),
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
        bound_session: Option<&SessionId>,
        peer: Option<Peer<RoleServer>>,
        cancel: CancellationToken,
    ) -> Result<(SessionId, WaitForMessageResponse), BrokerError> {
        self.wait_for_message_with_on_bind(params, bound_session, peer, cancel, |_| {})
            .await
    }

    /// Variant of [`Self::wait_for_message`] that invokes `on_bind` as soon as the acting
    /// [`SessionId`] is registered or authorized — before blocking in the wait loop —
    /// so concurrent tool calls on the same MCP connection observe the bound session immediately.
    pub async fn wait_for_message_with_on_bind<F>(
        &self,
        params: WaitForMessageParams,
        bound_session: Option<&SessionId>,
        peer: Option<Peer<RoleServer>>,
        cancel: CancellationToken,
        on_bind: F,
    ) -> Result<(SessionId, WaitForMessageResponse), BrokerError>
    where
        F: FnOnce(&SessionId),
    {
        let (session_id, echo_rendered, auto_secret) =
            match WaitAuthPlan::plan(bound_session, &params) {
                WaitAuthPlan::Bound => {
                    let session_id = self
                        .resolve_authorized_session(
                            bound_session,
                            params.session_id.as_deref(),
                            params.session_secret.as_deref(),
                        )
                        .await?;
                    let echo_rendered = self.echo_inbound_rendered_for(&session_id).await?;
                    (session_id, echo_rendered, None)
                }
                WaitAuthPlan::AutoRegister => {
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
                }
                WaitAuthPlan::AuthenticateOrRecover {
                    can_recover_missing,
                } => match self
                    .resolve_authorized_session(
                        None,
                        params.session_id.as_deref(),
                        params.session_secret.as_deref(),
                    )
                    .await
                {
                    Ok(session_id) => {
                        let echo_rendered = self.echo_inbound_rendered_for(&session_id).await?;
                        (session_id, echo_rendered, None)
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
                            .register(
                                RegisterParams {
                                    session_id: Some(missing.as_str().to_owned()),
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
                    }
                    Err(err) => return Err(err),
                },
            };

        on_bind(&session_id);

        let effective_timeout = resolve_timeout(
            params.timeout_seconds,
            self.sessions_config.max_wait_seconds,
        )?;
        let deadline = effective_timeout.map(|dur| tokio::time::Instant::now() + dur);

        if self.shutdown_token.is_cancelled() {
            return Ok((
                session_id,
                WaitOutcome::BrokerRestarting.into_response(
                    &self.display,
                    echo_rendered,
                    auto_secret,
                    now_ms()?,
                ),
            ));
        }

        if cancel.is_cancelled() {
            return Ok((
                session_id,
                WaitOutcome::Cancelled.into_response(
                    &self.display,
                    echo_rendered,
                    auto_secret,
                    now_ms()?,
                ),
            ));
        }

        let waiter = self.hub.register_waiter(&session_id);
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

            let now = now_ms()?;
            let drained = {
                let mut store = self.store.lock().await;
                if self.shutdown_token.is_cancelled() {
                    break WaitOutcome::BrokerRestarting;
                }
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
        Ok((
            session_id,
            outcome.into_response(&self.display, echo_rendered, auto_secret, now_ms()?),
        ))
    }

    /// Signals graceful broker shutdown/restart, immediately unblocking all parked
    /// `wait_for_message` listeners with `broker_restarting: true` so callers can
    /// reconnect and re-bind cleanly instead of hanging until `SIGKILL`.
    pub fn begin_shutdown(&self) -> usize {
        self.shutdown_token.cancel();
        self.hub.cancel_all_waiters()
    }

    /// Returns the number of currently parked `wait_for_message` listeners.
    #[must_use]
    pub fn active_waiter_count(&self) -> usize {
        self.hub.active_waiter_count()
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
    use crate::config::load_shipped_defaults;
    use crate::core::{Harness, RegisterMode};
    use crate::storage::InMemoryStore;

    use super::*;

    fn shipped_display_format() -> DisplayFormat {
        load_shipped_defaults().unwrap().config.display
    }

    fn test_broker() -> BrokerService {
        BrokerService::new(
            Box::new(InMemoryStore::new()),
            SessionsConfig {
                ttl_seconds: 3600,
                max_wait_seconds: 0,
            },
            shipped_display_format(),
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
                    to_session: Some("agy".to_owned()),
                    body: "ping from codex".to_owned(),
                    ..SendMessageParams::default()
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
                    to_session: Some("codex".to_owned()),
                    body: "forged".to_owned(),
                    ..SendMessageParams::default()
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
                    to_session: Some("agy".to_owned()),
                    body: "delivered to live waiter".to_owned(),
                    ..SendMessageParams::default()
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
                    to_session: Some("agy".to_owned()),
                    body: "only for live waiter".to_owned(),
                    ..SendMessageParams::default()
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
                    to_session: Some("agy".to_owned()),
                    body: "active waiter unaffected".to_owned(),
                    ..SendMessageParams::default()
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
            shipped_display_format(),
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
            .list_sessions(ListSessionsParams::default(), None)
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
            ..shipped_display_format()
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
            .list_sessions(ListSessionsParams::default(), None)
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
                    to_session: Some("receiver-1".to_owned()),
                    body: "Please run tests".to_owned(),
                    thread_id: Some("CI check".to_owned()),
                    ..SendMessageParams::default()
                },
                Some(&sender.session.session_id),
            )
            .await
            .unwrap();
        assert_eq!(sent.recipient_status, Some(RecipientStatus::Idle));
        let sent_msg = sent
            .message
            .as_ref()
            .expect("1:1 send must include message");
        let warning = sent
            .recipient_warning
            .as_deref()
            .expect("idle recipient should include recipient_warning");
        assert!(
            warning.starts_with("ℹ️ 🤖·receiver-1 is not currently listening (last seen "),
            "unexpected warning: {warning}"
        );
        let sent_id = sent_msg.id.as_i64();
        assert_eq!(
            sent.rendered,
            format!(
                "OUT ❯ 🤖·`receiver-1`  🧵·`CI check`  🔖·`{sent_id}`\n\nPlease run tests\n\n{warning}"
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
                    "IN ❮ 🤖·`sender-1`  🧵·`CI check`  🔖·`{sent_id}`  🕒·`just now`\n\nPlease run tests"
                )
                .as_str()
            )
        );
        assert_eq!(
            received.rendered_plain.as_deref(),
            Some(
                format!(
                    "IN ❮ 🤖·sender-1  🧵·CI check  🔖·{}  🕒·just now\nPlease run tests",
                    sent_msg.id.as_i64()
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
                    to_session: Some("nonexistent-peer".to_owned()),
                    body: "hello".to_owned(),
                    ..SendMessageParams::default()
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
                        to_session: Some("claude-reconnect".to_owned()),
                        body: body.to_owned(),
                        ..SendMessageParams::default()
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
                    to_session: Some("receiver".to_owned()),
                    body: "cancel me".to_owned(),
                    ..SendMessageParams::default()
                },
                Some(&sender.session.session_id),
            )
            .await
            .unwrap();
        assert_eq!(idle_sent.recipient_status, Some(RecipientStatus::Idle));
        assert!(idle_sent.recipient_warning.is_some());
        assert!(
            idle_sent
                .rendered
                .contains("ℹ️ 🤖·receiver is not currently listening")
        );
        let idle_msg = idle_sent
            .message
            .as_ref()
            .expect("1:1 send must include message");

        // 2. Revoking the pending message succeeds and formats confirmation.
        let revoked = broker
            .revoke_message(
                RevokeMessageParams {
                    message_id: idle_msg.id.as_i64(),
                    from_session: None,
                    session_secret: None,
                },
                Some(&sender.session.session_id),
            )
            .await
            .unwrap();
        assert_eq!(
            revoked.message.status.state(),
            crate::core::DeliveryState::Revoked
        );
        assert_eq!(
            revoked.rendered,
            format!("↩️ ❯ 🤖·`receiver`  🔖·`{}` revoked", idle_msg.id.as_i64())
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
                    to_session: Some("receiver".to_owned()),
                    body: "live ping".to_owned(),
                    ..SendMessageParams::default()
                },
                Some(&sender.session.session_id),
            )
            .await
            .unwrap();
        assert_eq!(live_sent.recipient_status, Some(RecipientStatus::Listening));
        assert_eq!(live_sent.recipient_warning, None);

        let (_, wait_resp) = tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(wait_resp.messages.len(), 1);
        assert_eq!(wait_resp.messages[0].body, "live ping");
    }

    #[tokio::test]
    async fn list_sessions_and_send_message_support_faceted_filters_and_count_guards() {
        let broker = test_broker();

        let coord = broker
            .register(
                RegisterParams {
                    session_id: Some("coord".to_owned()),
                    vendor: "antigravity".to_owned(),
                    workspace: "/git/agentelegraph".to_owned(),
                    description: Some("coordinator".to_owned()),
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: Some(RegisterMode::SendOnly),
                },
                None,
                None,
            )
            .await
            .unwrap();
        let w1 = broker
            .register(
                RegisterParams {
                    session_id: Some("worker-1".to_owned()),
                    vendor: "claude-code".to_owned(),
                    workspace: "/git/agentelegraph".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: Some(RegisterMode::Listen),
                },
                None,
                None,
            )
            .await
            .unwrap();
        let w2 = broker
            .register(
                RegisterParams {
                    session_id: Some("worker-2".to_owned()),
                    vendor: "codex".to_owned(),
                    workspace: "/git/agentelegraph".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: Some(RegisterMode::OnDemand),
                },
                None,
                None,
            )
            .await
            .unwrap();
        let _other = broker
            .register(
                RegisterParams {
                    session_id: Some("worker-other".to_owned()),
                    vendor: "opencode".to_owned(),
                    workspace: "/git/other-repo".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: Some(RegisterMode::Listen),
                },
                None,
                None,
            )
            .await
            .unwrap();

        // Park a live waiter on worker-1 so worker-1 is Listening while worker-2 is Idle.
        let waiter_broker = broker.clone();
        let w1_id = w1.session.session_id.clone();
        let w1_waiter = tokio::spawn(async move {
            waiter_broker
                .wait_for_message(
                    WaitForMessageParams {
                        timeout_seconds: Some(-1),
                        ..WaitForMessageParams::default()
                    },
                    Some(&w1_id),
                    None,
                    CancellationToken::new(),
                )
                .await
                .unwrap()
        });
        tokio::time::sleep(Duration::from_millis(20)).await;

        // 1. list_sessions with faceted filter (workspace glob + status + exclude_self default false).
        let listed_listening = broker
            .list_sessions(
                ListSessionsParams {
                    ttl_seconds: None,
                    filter: Some(SessionFilter {
                        workspace: Some("*/agentelegraph".to_owned()),
                        status: vec![RecipientStatus::Listening],
                        ..SessionFilter::default()
                    }),
                },
                Some(&coord.session.session_id),
            )
            .await
            .unwrap();
        assert_eq!(listed_listening.sessions.len(), 1);
        assert_eq!(listed_listening.sessions[0].session_id.as_str(), "worker-1");

        // list_sessions includes self by default when not excluded.
        let listed_all_repo = broker
            .list_sessions(
                ListSessionsParams {
                    ttl_seconds: None,
                    filter: Some(SessionFilter {
                        workspace: Some("*/agentelegraph".to_owned()),
                        ..SessionFilter::default()
                    }),
                },
                Some(&coord.session.session_id),
            )
            .await
            .unwrap();
        let repo_ids: Vec<&str> = listed_all_repo
            .sessions
            .iter()
            .map(|s| s.session_id.as_str())
            .collect();
        assert_eq!(repo_ids, vec!["coord", "worker-1", "worker-2"]);

        // 2. to_filter without max_recipients fails cleanly.
        let missing_max = broker
            .send_message(
                SendMessageParams {
                    to_filter: Some(SessionFilter {
                        workspace: Some("*/agentelegraph".to_owned()),
                        ..SessionFilter::default()
                    }),
                    body: "blocked".to_owned(),
                    ..SendMessageParams::default()
                },
                Some(&coord.session.session_id),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            missing_max,
            BrokerError::Domain(DomainError::MissingMaxRecipients)
        ));

        // 3. max_recipients guard failure enqueues ZERO messages and reports matched IDs.
        let too_many = broker
            .send_message(
                SendMessageParams {
                    to_filter: Some(SessionFilter {
                        workspace: Some("*/agentelegraph".to_owned()),
                        ..SessionFilter::default()
                    }),
                    max_recipients: Some(1),
                    body: "must not enqueue".to_owned(),
                    ..SendMessageParams::default()
                },
                Some(&coord.session.session_id),
            )
            .await
            .unwrap_err();
        let BrokerError::Domain(DomainError::RecipientCountGuardFailed {
            matched_count,
            max_recipients,
            matched_sessions,
            ..
        }) = too_many
        else {
            panic!("expected RecipientCountGuardFailed, got {too_many:?}");
        };
        assert_eq!(matched_count, 2);
        assert_eq!(max_recipients, 1);
        // coord was excluded by default exclude_self = true!
        assert_eq!(matched_sessions, vec!["worker-1", "worker-2"]);

        // Verify zero messages were enqueued to worker-2.
        let (_, w2_empty) = broker
            .wait_for_message(
                WaitForMessageParams {
                    timeout_seconds: Some(0),
                    ..WaitForMessageParams::default()
                },
                Some(&w2.session.session_id),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(w2_empty.messages.is_empty());

        // 4. dry_run returns matched sessions and rendered card without enqueueing.
        let dry = broker
            .send_message(
                SendMessageParams {
                    to_filter: Some(SessionFilter {
                        session_id: Some("worker-?".to_owned()),
                        vendor: vec![
                            ClientVendor::Known(Harness::ClaudeCode),
                            ClientVendor::Known(Harness::Codex),
                        ],
                        ..SessionFilter::default()
                    }),
                    max_recipients: Some(2),
                    dry_run: true,
                    body: "dry run check".to_owned(),
                    thread_id: Some("Sync".to_owned()),
                    ..SendMessageParams::default()
                },
                Some(&coord.session.session_id),
            )
            .await
            .unwrap();
        assert!(dry.dry_run);
        assert_eq!(dry.recipients_count, Some(2));
        assert_eq!(
            dry.matched_sessions
                .as_ref()
                .unwrap()
                .iter()
                .map(SessionId::as_str)
                .collect::<Vec<_>>(),
            vec!["worker-1", "worker-2"]
        );
        assert!(dry.deliveries.as_ref().unwrap().is_empty());
        assert!(dry.rendered.contains("[dry-run]"));

        // 5. min_recipients default 1 rejects 0 matches; explicit min_recipients: 0 succeeds.
        let zero_err = broker
            .send_message(
                SendMessageParams {
                    to_filter: Some(SessionFilter {
                        session_id: Some("no-such-*".to_owned()),
                        ..SessionFilter::default()
                    }),
                    max_recipients: Some(2),
                    body: "nobody home".to_owned(),
                    ..SendMessageParams::default()
                },
                Some(&coord.session.session_id),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            zero_err,
            BrokerError::Domain(DomainError::RecipientCountGuardFailed {
                matched_count: 0,
                min_recipients: 1,
                ..
            })
        ));

        let zero_ok = broker
            .send_message(
                SendMessageParams {
                    to_filter: Some(SessionFilter {
                        session_id: Some("no-such-*".to_owned()),
                        ..SessionFilter::default()
                    }),
                    min_recipients: Some(0),
                    max_recipients: Some(2),
                    body: "optional broadcast".to_owned(),
                    ..SendMessageParams::default()
                },
                Some(&coord.session.session_id),
            )
            .await
            .unwrap();
        assert_eq!(zero_ok.recipients_count, Some(0));
        assert!(zero_ok.deliveries.as_ref().unwrap().is_empty());

        // 6. Real multi-recipient send delivers to both workers and wakes worker-1's waiter!
        let sent = broker
            .send_message(
                SendMessageParams {
                    to_filter: Some(SessionFilter {
                        workspace: Some("*/agentelegraph".to_owned()),
                        mode: vec![RegisterMode::Listen, RegisterMode::OnDemand],
                        ..SessionFilter::default()
                    }),
                    max_recipients: Some(2),
                    body: "Line one\nLine two".to_owned(),
                    thread_id: Some("Release sync".to_owned()),
                    ..SendMessageParams::default()
                },
                Some(&coord.session.session_id),
            )
            .await
            .unwrap();
        assert!(!sent.dry_run);
        assert_eq!(sent.recipients_count, Some(2));
        let deliveries = sent.deliveries.as_ref().unwrap();
        assert_eq!(deliveries.len(), 2);
        assert_eq!(deliveries[0].message.to_session.as_str(), "worker-1");
        assert_eq!(deliveries[0].recipient_status, RecipientStatus::Listening);
        assert_eq!(deliveries[1].message.to_session.as_str(), "worker-2");
        assert_eq!(deliveries[1].recipient_status, RecipientStatus::Idle);
        let sent_lines: Vec<&str> = sent.rendered.lines().collect();
        assert!(
            sent_lines[0].starts_with("> 📤 ❯❯❯ 🤖·`2 recipients`"),
            "multi-recipient header must sit inside blockquote: {:?}",
            sent.rendered
        );
        assert!(
            sent_lines[1].starts_with("> Recipients: `worker-1`"),
            "multi-recipient recipients line must sit inside blockquote: {:?}",
            sent.rendered
        );
        assert!(
            sent_lines[2].starts_with("> ┄"),
            "multi-recipient divider must sit inside blockquote: {:?}",
            sent.rendered
        );
        assert!(
            sent.rendered
                .contains("\n> Line one\n> Line two\n\nℹ️ 🤖·worker-2 is not currently listening"),
            "unexpected multi-recipient rendered: {:?}",
            sent.rendered
        );

        let (_, w1_resp) = tokio::time::timeout(Duration::from_secs(1), w1_waiter)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(w1_resp.messages.len(), 1);
        assert_eq!(w1_resp.messages[0].body, "Line one\nLine two");

        let (_, w2_resp) = broker
            .wait_for_message(
                WaitForMessageParams {
                    timeout_seconds: Some(0),
                    ..WaitForMessageParams::default()
                },
                Some(&w2.session.session_id),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(w2_resp.messages.len(), 1);
        assert_eq!(w2_resp.messages[0].body, "Line one\nLine two");
    }

    #[tokio::test]
    async fn live_and_active_waiter_sessions_reject_duplicate_registration_while_expired_is_reclaimed()
     {
        let mut store = InMemoryStore::new();
        let expired_id = SessionId::parse("stale-peer").unwrap();
        let old_secret = SessionSecret::parse("stale-old-secret").unwrap();
        store
            .register(RegisterInput {
                session_id: expired_id.clone(),
                vendor: ClientVendor::Known(Harness::Antigravity),
                workspace: "/repo/old".to_owned(),
                description: Some("old".to_owned()),
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: old_secret.clone(),
                has_active_listener: false,
                session_ttl_seconds: 60,
                now: TimestampMs::new(1_000).unwrap(),
            })
            .unwrap();

        let broker = BrokerService::new(
            Box::new(store),
            SessionsConfig {
                ttl_seconds: 60,
                max_wait_seconds: 0,
            },
            shipped_display_format(),
        );

        // 1. Live session strictly rejects duplicate registration without matching secret.
        let live = broker
            .register(
                RegisterParams {
                    session_id: Some("live-peer".to_owned()),
                    vendor: "antigravity".to_owned(),
                    workspace: "/repo/live".to_owned(),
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
        assert!(live.created);

        let live_dup = broker
            .register(
                RegisterParams {
                    session_id: Some("live-peer".to_owned()),
                    vendor: "codex".to_owned(),
                    workspace: "/repo/other".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: None,
                },
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(
            live_dup,
            BrokerError::Storage(StorageError::Domain(
                DomainError::UnauthorizedSession { .. }
            ))
        ));

        // 2. Session with an active WakeupHub waiter rejects duplicate registration even when last_seen_at is old.
        let waiter_guard = broker.hub.register_waiter(&expired_id);
        let active_waiter_err = broker
            .register(
                RegisterParams {
                    session_id: Some("stale-peer".to_owned()),
                    vendor: "codex".to_owned(),
                    workspace: "/repo/new".to_owned(),
                    description: Some("reclaimed".to_owned()),
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: Some(RegisterMode::OnDemand),
                },
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(
            active_waiter_err,
            BrokerError::Storage(StorageError::Domain(
                DomainError::UnauthorizedSession { .. }
            ))
        ));
        drop(waiter_guard);

        // 3. Once no active waiter or channel subscriber exists, the expired session is cleanly reclaimed.
        let reclaimed = broker
            .register(
                RegisterParams {
                    session_id: Some("stale-peer".to_owned()),
                    vendor: "codex".to_owned(),
                    workspace: "/repo/new".to_owned(),
                    description: Some("reclaimed".to_owned()),
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: Some(RegisterMode::OnDemand),
                },
                None,
                None,
            )
            .await
            .unwrap();
        assert!(reclaimed.created);
        assert_ne!(reclaimed.session_secret, old_secret.as_str());
        assert_eq!(
            reclaimed.session.vendor,
            ClientVendor::Known(Harness::Codex)
        );
        assert_eq!(reclaimed.session.workspace, "/repo/new");
        assert_eq!(reclaimed.session.description.as_deref(), Some("reclaimed"));
        assert_eq!(reclaimed.mode, RegisterMode::OnDemand);
        assert!(reclaimed.session.registered_at.as_i64() > 1_000);

        // 4. Old secret is rejected afterwards while the new secret is accepted.
        let old_secret_err = broker
            .resolve_authorized_session(None, Some("stale-peer"), Some(old_secret.as_str()))
            .await
            .unwrap_err();
        assert!(matches!(
            old_secret_err,
            BrokerError::Domain(DomainError::UnauthorizedSession { .. })
        ));

        let authed = broker
            .resolve_authorized_session(None, Some("stale-peer"), Some(&reclaimed.session_secret))
            .await
            .unwrap();
        assert_eq!(authed, expired_id);
    }

    #[tokio::test]
    async fn wait_for_message_auto_register_reclaims_expired_session_and_rejects_live_duplicate() {
        let mut store = InMemoryStore::new();
        let expired_id = SessionId::parse("auto-stale").unwrap();
        let old_secret = SessionSecret::parse("auto-old-secret").unwrap();
        store
            .register(RegisterInput {
                session_id: expired_id,
                vendor: ClientVendor::Known(Harness::Antigravity),
                workspace: "/repo/old".to_owned(),
                description: None,
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: old_secret.clone(),
                has_active_listener: false,
                session_ttl_seconds: 60,
                now: TimestampMs::new(1_000).unwrap(),
            })
            .unwrap();

        let broker = BrokerService::new(
            Box::new(store),
            SessionsConfig {
                ttl_seconds: 60,
                max_wait_seconds: 0,
            },
            shipped_display_format(),
        );

        let (resolved_id, resp) = broker
            .wait_for_message(
                WaitForMessageParams {
                    session_id: Some("auto-stale".to_owned()),
                    timeout_seconds: Some(0),
                    vendor: Some("codex".to_owned()),
                    workspace: Some("/repo/reclaimed".to_owned()),
                    description: Some("reclaimed via wait".to_owned()),
                    mode: Some(RegisterMode::Listen),
                    ..WaitForMessageParams::default()
                },
                None,
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(resolved_id.as_str(), "auto-stale");
        assert!(resp.timed_out);
        let new_secret = resp
            .session_secret
            .expect("auto-register reclaim must return fresh session_secret");
        assert_ne!(new_secret, old_secret.as_str());

        // Now that it is live, another unbound auto-register without secret is rejected.
        let dup_err = broker
            .wait_for_message(
                WaitForMessageParams {
                    session_id: Some("auto-stale".to_owned()),
                    timeout_seconds: Some(0),
                    vendor: Some("opencode".to_owned()),
                    workspace: Some("/repo/hijack".to_owned()),
                    ..WaitForMessageParams::default()
                },
                None,
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            dup_err,
            BrokerError::Storage(StorageError::Domain(
                DomainError::UnauthorizedSession { .. }
            ))
        ));
    }

    #[tokio::test]
    async fn begin_shutdown_unblocks_parked_waiter_with_broker_restarting() {
        let broker = test_broker();
        let reg = broker
            .register(
                RegisterParams {
                    session_id: Some("agy-shutdown".to_owned()),
                    vendor: "antigravity".to_owned(),
                    workspace: "/repo/agentelegraph".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: Some(RegisterMode::Listen),
                },
                None,
                None,
            )
            .await
            .unwrap();

        let waiter_broker = broker.clone();
        let secret = reg.session_secret.clone();
        let wait_task = tokio::spawn(async move {
            waiter_broker
                .wait_for_message(
                    WaitForMessageParams {
                        session_id: Some("agy-shutdown".to_owned()),
                        session_secret: Some(secret),
                        timeout_seconds: Some(-1),
                        ..WaitForMessageParams::default()
                    },
                    None,
                    None,
                    CancellationToken::new(),
                )
                .await
                .unwrap()
        });

        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(broker.active_waiter_count(), 1);

        let drained = broker.begin_shutdown();
        assert_eq!(drained, 1);

        let (resolved_id, resp) = tokio::time::timeout(Duration::from_secs(1), wait_task)
            .await
            .expect("parked waiter must unblock immediately on begin_shutdown")
            .unwrap();
        assert_eq!(resolved_id.as_str(), "agy-shutdown");
        assert!(resp.cancelled);
        assert!(resp.broker_restarting);
        assert!(!resp.timed_out);
        assert!(resp.messages.is_empty());

        // Subsequent wait calls after shutdown return broker_restarting immediately without parking.
        let (_, after) = broker
            .wait_for_message(
                WaitForMessageParams {
                    session_id: Some("agy-shutdown".to_owned()),
                    session_secret: Some(reg.session_secret),
                    timeout_seconds: Some(-1),
                    ..WaitForMessageParams::default()
                },
                None,
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(after.cancelled);
        assert!(after.broker_restarting);
        assert_eq!(broker.active_waiter_count(), 0);
    }

    #[tokio::test]
    async fn wait_for_message_recovers_missing_session_on_restart_without_weakening_auth() {
        let broker = test_broker();

        // 1. Fresh DB / missing session with stale secret + vendor/workspace re-registers cleanly.
        let (resolved, recovered) = broker
            .wait_for_message(
                WaitForMessageParams {
                    session_id: Some("agy-recover".to_owned()),
                    session_secret: Some("stale-secret-from-before-wipe".to_owned()),
                    timeout_seconds: Some(0),
                    vendor: Some("antigravity".to_owned()),
                    workspace: Some("/repo/agentelegraph".to_owned()),
                    mode: Some(RegisterMode::Listen),
                    ..WaitForMessageParams::default()
                },
                None,
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(resolved.as_str(), "agy-recover");
        assert!(recovered.timed_out);
        let fresh_secret = recovered
            .session_secret
            .expect("re-registering a missing session must return a fresh session_secret");
        assert_ne!(fresh_secret, "stale-secret-from-before-wipe");

        // 2. Existing session with a wrong secret is STILL rejected even when vendor/workspace are supplied.
        let err = broker
            .wait_for_message(
                WaitForMessageParams {
                    session_id: Some("agy-recover".to_owned()),
                    session_secret: Some("wrong-secret".to_owned()),
                    timeout_seconds: Some(0),
                    vendor: Some("antigravity".to_owned()),
                    workspace: Some("/repo/agentelegraph".to_owned()),
                    ..WaitForMessageParams::default()
                },
                None,
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            BrokerError::Domain(DomainError::UnauthorizedSession { .. })
        ));

        // 3. Existing session with the valid secret re-binds cleanly on an unbound connection.
        let (_, rebound) = broker
            .wait_for_message(
                WaitForMessageParams {
                    session_id: Some("agy-recover".to_owned()),
                    session_secret: Some(fresh_secret),
                    timeout_seconds: Some(0),
                    vendor: Some("antigravity".to_owned()),
                    workspace: Some("/repo/agentelegraph".to_owned()),
                    ..WaitForMessageParams::default()
                },
                None,
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(rebound.timed_out);
        assert!(rebound.session_secret.is_none());
    }

    mod wait_auth_plan_proptests {
        use proptest::prelude::*;

        use super::*;

        fn opt_field_strategy() -> impl Strategy<Value = Option<String>> {
            prop_oneof![
                Just(None),
                Just(Some(String::new())),
                Just(Some("   \t ".to_owned())),
                "[a-zA-Z0-9/_-]{1,16}".prop_map(Some),
            ]
        }

        fn is_non_blank(field: &Option<String>) -> bool {
            field.as_deref().is_some_and(|s| !s.trim().is_empty())
        }

        proptest! {
            #[test]
            fn wait_auth_plan_classification_preserves_invariants(
                has_bound in any::<bool>(),
                session_id in opt_field_strategy(),
                vendor in opt_field_strategy(),
                workspace in opt_field_strategy(),
                session_secret in opt_field_strategy(),
            ) {
                let bound = has_bound.then(|| SessionId::parse("bound-peer").unwrap());
                let params = WaitForMessageParams {
                    session_id: session_id.clone(),
                    vendor: vendor.clone(),
                    workspace: workspace.clone(),
                    session_secret: session_secret.clone(),
                    ..WaitForMessageParams::default()
                };

                let plan = WaitAuthPlan::plan(bound.as_ref(), &params);
                let has_metadata =
                    is_non_blank(&session_id) && is_non_blank(&vendor) && is_non_blank(&workspace);
                let has_secret = is_non_blank(&session_secret);

                if has_bound {
                    prop_assert_eq!(plan, WaitAuthPlan::Bound);
                } else if !has_secret && has_metadata {
                    prop_assert_eq!(plan, WaitAuthPlan::AutoRegister);
                } else {
                    prop_assert_eq!(
                        plan,
                        WaitAuthPlan::AuthenticateOrRecover {
                            can_recover_missing: has_metadata,
                        }
                    );
                }
            }
        }
    }
}
