//! Session registration and reclamation flow.

use rmcp::service::{Peer, RoleServer};
use uuid::Uuid;

use crate::channels::{PushDriver, PushDriverKind};
use crate::core::{
    BROKER_SYSTEM_SESSION_ID, ClientVendor, CommandEnvelope, DomainError,
    MAX_REGISTER_RECENT_MESSAGES, MessageHistoryQuery, RegisterInput, RenderTarget, SessionId,
    SessionSecret, Workspace, format_registration_with_style, normalize_optional_text,
    validate_conversation_id, validate_session_metadata,
};
use crate::hooks::timing::consume_register_timing;
use crate::protocol::mcp::{RegisterParams, RegisterResponse};

use super::identities::ResolvedStaticIdentity;
use super::service::{BrokerError, BrokerService};

impl BrokerService {
    pub async fn register(
        &self,
        params: RegisterParams,
        bound_session: Option<&(SessionId, u64)>,
        peer: Option<Peer<RoleServer>>,
    ) -> Result<CommandEnvelope<RegisterResponse>, BrokerError> {
        self.register_with_mcp_session(params, bound_session, peer, None)
            .await
    }

    pub async fn register_with_mcp_session(
        &self,
        params: RegisterParams,
        bound_session: Option<&(SessionId, u64)>,
        peer: Option<Peer<RoleServer>>,
        mcp_session_id: Option<&str>,
    ) -> Result<CommandEnvelope<RegisterResponse>, BrokerError> {
        self.register_with_awareness_mode(params, bound_session, peer, mcp_session_id, true)
            .await
    }

    /// Registers or refreshes a session with explicit awareness consumption control.
    ///
    /// When `consume_awareness` is `false` (used by internal `wait` auto-register/recovery,
    /// hook HTTP pre-registration, and `mcp-proxy` reconnect rebinding), piggybacked awareness
    /// stays strictly read-only so unrendered responses never stamp `unread_surfaced_at` or
    /// claim `resolved_outbound`.
    pub async fn register_with_awareness_mode(
        &self,
        params: RegisterParams,
        bound_session: Option<&(SessionId, u64)>,
        peer: Option<Peer<RoleServer>>,
        mcp_session_id: Option<&str>,
        consume_awareness: bool,
    ) -> Result<CommandEnvelope<RegisterResponse>, BrokerError> {
        let raw_id = params
            .session_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("session-{}", Uuid::new_v4()));
        let session_id = SessionId::parse(&raw_id)?;
        if session_id.as_str() == BROKER_SYSTEM_SESSION_ID {
            return Err(BrokerError::Domain(DomainError::InvalidSessionId {
                reason: format!(
                    "session ID \"{BROKER_SYSTEM_SESSION_ID}\" is reserved for broker system notifications"
                ),
            }));
        }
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

        let resolved_identity = self.static_identities.get(&session_id);
        let static_identity = resolved_identity.map(ResolvedStaticIdentity::policy);
        let description = normalize_optional_text(params.description.as_deref())
            .or_else(|| resolved_identity.and_then(|identity| identity.description.clone()));
        let conversation_id = validate_conversation_id(params.conversation_id.as_deref())?;
        let metadata = validate_session_metadata(&params.metadata)?;

        let include_recent_limit = params
            .include_recent_messages
            .filter(|&count| count > 0)
            .map(|count| count.min(MAX_REGISTER_RECENT_MESSAGES));
        let mode = params.mode.unwrap_or_default();
        let now = self.clock.now_ms()?;
        let (stored, active_peers, recent_messages, awareness) = {
            let mut store = self.store.lock().await;
            let caller_already_bound = match bound_session {
                Some((bound_id, bound_epoch)) if *bound_id == session_id => {
                    let active_epoch = store.get_session(&session_id)?.map(|s| s.session_epoch);
                    if active_epoch == Some(*bound_epoch) {
                        true
                    } else {
                        return Err(BrokerError::Domain(DomainError::UnauthorizedSession {
                            session_id,
                        }));
                    }
                }
                _ => false,
            };
            let has_active_listener = self.has_active_listener(&session_id);
            let stored = store.register(RegisterInput {
                session_id: session_id.clone(),
                vendor,
                workspace: workspace.into_inner(),
                description,
                conversation_id,
                metadata,
                supports_claude_channel,
                mode,
                caller_already_bound,
                provided_secret,
                generated_secret,
                has_active_listener,
                session_ttl_seconds: self.sessions_config.ttl_seconds,
                static_identity,
                now,
            })?;
            if stored.superseded_existing {
                self.hub.cancel_waiter(&session_id);
                self.channels.unregister(&session_id);
            }
            if supports_claude_channel {
                if let Some(peer) = peer {
                    let _ = self.channels.register_with_owner(
                        session_id,
                        mcp_session_id.map(str::to_owned),
                        PushDriver::ClaudeMcpChannel(peer),
                    );
                }
            } else {
                self.channels
                    .unregister_if_kind(&session_id, PushDriverKind::ClaudeMcpChannel);
            }
            let active_peers = store.list_sessions(now, self.sessions_config.ttl_seconds)?;
            let recent_messages = match include_recent_limit {
                Some(limit) => Some(
                    store
                        .list_messages(&MessageHistoryQuery {
                            caller_session: stored.session.session_id.clone(),
                            peer: None,
                            thread_id: None,
                            since_id: None,
                            limit,
                        })?
                        .into_iter()
                        .map(|msg| msg.with_ack_expired(now))
                        .collect(),
                ),
                None => None,
            };
            let active_listeners = self.active_listeners();
            let awareness = if consume_awareness {
                self.take_caller_awareness_locked(
                    &mut **store,
                    &stored.session.session_id,
                    now,
                    &active_listeners,
                    true,
                )?
            } else {
                self.compute_caller_awareness_locked(
                    &**store,
                    &stored.session.session_id,
                    now,
                    &active_listeners,
                )?
            };
            (stored, active_peers, recent_messages, awareness)
        };

        let duration_ms = self.timing_dir.as_deref().and_then(|dir| {
            consume_register_timing(
                dir,
                stored.session.workspace.as_str(),
                stored.session.session_id.as_str(),
                now.as_i64(),
            )
        });
        let echo_rendered = self.should_echo_rendered_for_vendor(&stored.session.vendor);
        let rendered = echo_rendered.then(|| {
            format_registration_with_style(
                stored.session.session_id.as_str(),
                mode,
                &self.display,
                RenderTarget::Markdown,
            )
        });
        let rendered = self.attach_awareness_footer(rendered, awareness.as_ref());
        let unread_count = active_peers
            .iter()
            .find(|peer| peer.session_id == stored.session.session_id)
            .map_or(0, |peer| peer.unread_count);

        Ok(CommandEnvelope::with_awareness(
            RegisterResponse {
                session: stored.session,
                session_secret: stored.session_secret.as_str().to_owned(),
                created: stored.created,
                mode,
                echo_rendered,
                rendered,
                echo_inbound_rendered: echo_rendered,
                unread_count,
                active_peers,
                duration_ms,
                recent_messages,
            },
            awareness,
        ))
    }
}
