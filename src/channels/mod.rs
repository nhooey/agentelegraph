//! Claude Code MCP Channels subscriber registry and `notifications/claude/channel` dispatch.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use rmcp::model::{CustomNotification, ServerNotification};
use rmcp::service::{Peer, RoleServer};
use serde_json::json;

use crate::core::{DisplayFormat, MessageRecord, SessionId, format_inbound_plain_with_style};

/// MCP notification method emitted to connected Claude Code channel peers.
pub const CLAUDE_CHANNEL_METHOD: &str = "notifications/claude/channel";

/// Tracks live `Peer<RoleServer>` handles for registered Claude Code channel sessions.
#[derive(Clone)]
pub struct ChannelRegistry {
    peers: Arc<Mutex<BTreeMap<SessionId, Peer<RoleServer>>>>,
    display_format: Arc<DisplayFormat>,
}

impl ChannelRegistry {
    pub fn with_display_format(display_format: DisplayFormat) -> Self {
        Self {
            peers: Arc::new(Mutex::new(BTreeMap::new())),
            display_format: Arc::new(display_format),
        }
    }

    pub fn register_peer(&self, session_id: SessionId, peer: Peer<RoleServer>) {
        let mut guard = self
            .peers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(session_id, peer);
    }

    pub fn unregister_peer(&self, session_id: &SessionId) {
        let mut guard = self
            .peers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(session_id);
    }

    /// Returns `true` when `session_id` has a live Claude channel subscriber.
    pub fn has_subscriber(&self, session_id: &SessionId) -> bool {
        self.peers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(session_id)
    }

    pub fn subscriber_count(&self) -> usize {
        self.peers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Emits a `notifications/claude/channel` notification if `message.to_session`
    /// has an active Streamable HTTP channel subscriber.
    ///
    /// Returns `true` if a live subscriber accepted the push, `false` otherwise.
    /// Messages remain durable in SQLite regardless of push outcome.
    pub async fn push_message(&self, message: &MessageRecord) -> bool {
        let peer = {
            let guard = self
                .peers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.get(&message.to_session).cloned()
        };

        let Some(peer) = peer else {
            return false;
        };

        let notification = build_channel_notification_with_style(message, &self.display_format);
        match peer
            .send_notification(ServerNotification::CustomNotification(notification))
            .await
        {
            Ok(()) => true,
            Err(err) => {
                tracing::debug!(
                    session_id = %message.to_session,
                    error = %err,
                    "dropping disconnected Claude channel subscriber"
                );
                self.unregister_peer(&message.to_session);
                false
            }
        }
    }
}

/// Builds the `notifications/claude/channel` payload for a queued message using `fmt`.
pub fn build_channel_notification_with_style(
    message: &MessageRecord,
    fmt: &DisplayFormat,
) -> CustomNotification {
    let mut meta = serde_json::Map::new();
    meta.insert("message_id".to_owned(), json!(message.id.as_i64()));
    meta.insert(
        "from_session".to_owned(),
        json!(message.from_session.as_str()),
    );
    meta.insert("to_session".to_owned(), json!(message.to_session.as_str()));
    meta.insert(
        "created_at_ms".to_owned(),
        json!(message.created_at.as_i64()),
    );
    if let Some(thread_id) = &message.thread_id {
        meta.insert("thread_id".to_owned(), json!(thread_id));
    }
    for (k, v) in &message.metadata {
        meta.insert(k.clone(), json!(v));
    }

    let params = json!({
        "content": format_inbound_plain_with_style(message, fmt),
        "meta": meta,
    });
    CustomNotification::new(CLAUDE_CHANNEL_METHOD, Some(params))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::collections::BTreeMap;

    use crate::core::{DeliveryStatus, MessageId, TimestampMs};

    use super::*;

    #[test]
    fn channel_notification_includes_method_content_and_meta() {
        let message = MessageRecord {
            id: MessageId::new(7).unwrap(),
            from_session: SessionId::parse("agy-1").unwrap(),
            to_session: SessionId::parse("claude-1").unwrap(),
            thread_id: Some("review-1".to_owned()),
            body: "Ready for review".to_owned(),
            metadata: BTreeMap::from([("repo".to_owned(), "agentelegraph".to_owned())]),
            status: DeliveryStatus::Pending,
            created_at: TimestampMs::new(12345).unwrap(),
        };

        let default_fmt = crate::config::load_shipped_defaults()
            .unwrap()
            .config
            .display;
        let notif = build_channel_notification_with_style(&message, &default_fmt);
        assert_eq!(notif.method, CLAUDE_CHANNEL_METHOD);
        let params = notif.params.unwrap();
        assert_eq!(
            params["content"],
            "📩 ❮❮❮ 🤖·agy-1  🧵·\"review-1\"  🔖·7\nReady for review"
        );
        assert_eq!(params["meta"]["from_session"], "agy-1");
        assert_eq!(params["meta"]["thread_id"], "review-1");
        assert_eq!(params["meta"]["repo"], "agentelegraph");

        let custom_fmt = DisplayFormat {
            inbound_prefix: "MSG".to_owned(),
            field_connector: ":".to_owned(),
            group_separator: " | ".to_owned(),
            quote_thread: false,
            ..default_fmt
        };
        let custom_notif = build_channel_notification_with_style(&message, &custom_fmt);
        let custom_params = custom_notif.params.unwrap();
        assert_eq!(
            custom_params["content"],
            "MSG 🤖:agy-1 | 🧵:review-1 | 🔖:7\nReady for review"
        );
    }
}
