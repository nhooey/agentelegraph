//! Session registration and reclamation flow.

use rmcp::service::{Peer, RoleServer};
use uuid::Uuid;

use crate::channels::{PushDriver, PushDriverKind};
use crate::core::{
    ClientVendor, RegisterInput, RenderTarget, SessionId, SessionSecret, Workspace,
    format_registration_with_style_and_duration,
};
use crate::hooks::timing::consume_register_timing;
use crate::protocol::mcp::{RegisterParams, RegisterResponse};

use super::service::{BrokerError, BrokerService, now_ms};

impl BrokerService {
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
                self.channels
                    .register(session_id, PushDriver::ClaudeMcpChannel(peer));
            }
        } else {
            self.channels
                .unregister_if_kind(&session_id, PushDriverKind::ClaudeMcpChannel);
        }

        let duration_ms = self.timing_dir.as_deref().and_then(|dir| {
            consume_register_timing(
                dir,
                stored.session.workspace.as_str(),
                stored.session.session_id.as_str(),
                now.as_i64(),
            )
        });
        let echo_rendered = stored
            .session
            .vendor
            .display_capability()
            .should_echo_rendered(self.display.programmatic_render);
        let rendered = echo_rendered.then(|| {
            format_registration_with_style_and_duration(
                stored.session.session_id.as_str(),
                mode,
                duration_ms,
                &self.display,
                RenderTarget::Markdown,
            )
        });
        let unread_count = active_peers
            .iter()
            .find(|peer| peer.session_id == stored.session.session_id)
            .map_or(0, |peer| peer.unread_count);

        Ok(RegisterResponse {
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
        })
    }
}
