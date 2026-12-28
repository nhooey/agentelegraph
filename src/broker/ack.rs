//! Explicit recipient acknowledgment and single-message status inspection operations.

use crate::core::{AckMessageInput, CommandEnvelope, MessageId, SessionId};
use crate::protocol::http::MessageStatusResponse;
use crate::protocol::mcp::{AckMessageParams, AckMessageResponse};

use super::service::{BrokerError, BrokerService};

impl BrokerService {
    /// Transitions a message's recipient acknowledgment status (`accepted`, `started`, `finished`,
    /// `failed`), atomically promoting a still-`pending` message (such as one pushed via MCP
    /// Channels) to `delivered` without draining other queued messages.
    ///
    /// Enforces `session_secret` / bound-session authentication and recipient-only (`to_session`)
    /// authorization.
    pub async fn ack_message(
        &self,
        params: AckMessageParams,
        bound_session: Option<&(SessionId, u64)>,
    ) -> Result<CommandEnvelope<AckMessageResponse>, BrokerError> {
        let caller_session = self
            .resolve_authorized_session(
                bound_session,
                params.session_id.as_deref(),
                params.session_secret.as_deref(),
            )
            .await?;
        let message_id = MessageId::new(params.message_id)?;
        let now = self.clock.now_ms()?;
        let reverse_sync = self.reverse_sync_context(now)?;

        let (stored_ack, awareness) = {
            let mut store = self.store.lock().await;
            let stored_ack = store.ack_message_with_reverse_sync(
                AckMessageInput {
                    caller_session: caller_session.clone(),
                    message_id,
                    status: params.status,
                    note: params.note,
                    now,
                },
                reverse_sync.as_ref(),
            )?;
            let active_listeners = self.active_listeners();
            let awareness = self.take_caller_awareness_locked(
                &mut **store,
                &caller_session,
                now,
                &active_listeners,
                true,
            )?;
            (stored_ack, awareness)
        };
        self.hub.notify_delivery(&caller_session);
        if stored_ack.reverse_outbox.is_some() {
            self.notify_federation_outbox();
        }

        Ok(CommandEnvelope::with_awareness(
            AckMessageResponse {
                message: stored_ack.message,
            },
            awareness,
        ))
    }

    /// Non-destructively retrieves a single message's delivery and acknowledgment status strictly
    /// scoped to `from_session` or `to_session`.
    pub async fn get_message(
        &self,
        caller_session: Option<&str>,
        session_secret: Option<&str>,
        message_id: i64,
        bound_session: Option<&(SessionId, u64)>,
    ) -> Result<MessageStatusResponse, BrokerError> {
        let caller_session = self
            .resolve_authorized_session(bound_session, caller_session, session_secret)
            .await?;
        let message_id = MessageId::new(message_id)?;
        let now = self.clock.now_ms()?;
        let message = {
            let store = self.store.lock().await;
            store.get_message(&caller_session, message_id)?
        }
        .with_ack_expired(now);
        Ok(MessageStatusResponse { message })
    }
}
