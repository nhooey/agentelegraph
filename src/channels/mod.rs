//! Transport-agnostic push-channel subscriber registry and driver dispatch.
//!
//! Supports Claude Code Streamable HTTP MCP channels (`notifications/claude/channel`),
//! future Antigravity MCP push channels (`notifications/antigravity/channel`), and
//! local event-bridge subscribers without coupling `BrokerService` to a single harness.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use rmcp::model::{CustomNotification, ServerNotification};
use rmcp::service::{Peer, RoleServer};
use serde_json::json;
use tokio::sync::mpsc;

use crate::core::{
    DisplayFormat, MessageRecord, RenderTarget, SessionId, format_broker_alert_with_style,
    format_inbound_plain_with_style, is_broker_alert,
};

/// MCP notification method emitted to connected Claude Code channel peers.
pub const CLAUDE_CHANNEL_METHOD: &str = "notifications/claude/channel";

/// Reserved MCP notification method for future Antigravity native MCP push channels.
pub const ANTIGRAVITY_CHANNEL_METHOD: &str = "notifications/antigravity/channel";

/// Experimental MCP capability key advertised for Claude Code Channels.
pub const CLAUDE_CHANNEL_CAPABILITY: &str = "claude/channel";

/// Returns the experimental MCP server capabilities advertised by `agentelegraph`.
#[must_use]
pub fn advertised_mcp_capabilities() -> BTreeMap<String, serde_json::Map<String, serde_json::Value>>
{
    let mut experimental = BTreeMap::new();
    experimental.insert(CLAUDE_CHANNEL_CAPABILITY.to_owned(), serde_json::Map::new());
    experimental
}

/// Structured event delivered to [`PushDriver::LocalEventBridge`] subscribers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushEvent {
    pub message: MessageRecord,
    pub formatted_content: String,
}

/// Discriminant identifying which transport driver owns a session's push subscription.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushDriverKind {
    ClaudeMcpChannel,
    AntigravityMcpChannel,
    LocalEventBridge,
}

/// Transport driver bound to an active push subscriber for a [`SessionId`].
#[derive(Clone)]
pub enum PushDriver {
    /// Claude Code Streamable HTTP MCP channel (`notifications/claude/channel`).
    ClaudeMcpChannel(Peer<RoleServer>),
    /// Future Antigravity Streamable HTTP MCP push channel (`notifications/antigravity/channel`).
    AntigravityMcpChannel(Peer<RoleServer>),
    /// Local in-process event-bridge subscriber (for sidecar/bridge consumers and tests).
    LocalEventBridge(mpsc::Sender<PushEvent>),
}

impl PushDriver {
    /// Returns the [`PushDriverKind`] discriminant for this driver.
    #[must_use]
    pub const fn kind(&self) -> PushDriverKind {
        match self {
            Self::ClaudeMcpChannel(_) => PushDriverKind::ClaudeMcpChannel,
            Self::AntigravityMcpChannel(_) => PushDriverKind::AntigravityMcpChannel,
            Self::LocalEventBridge(_) => PushDriverKind::LocalEventBridge,
        }
    }
}

/// Outcome of attempting to push a queued message through [`PushChannelRegistry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushOutcome {
    /// No active push subscriber was registered for the target session.
    NoSubscriber,
    /// A live subscriber accepted the push via the reported driver.
    Pushed(PushDriverKind),
    /// The subscriber was disconnected and has been unregistered.
    Disconnected,
}

impl PushOutcome {
    /// Returns `true` when a live subscriber accepted the pushed message.
    #[must_use]
    pub const fn is_pushed(self) -> bool {
        matches!(self, Self::Pushed(_))
    }

    /// Returns `true` when the message was pushed over Claude Code MCP Channels.
    #[must_use]
    pub const fn pushed_via_claude_channel(self) -> bool {
        matches!(self, Self::Pushed(PushDriverKind::ClaudeMcpChannel))
    }
}

/// Backwards-compatible alias for [`PushChannelRegistry`].
pub type ChannelRegistry = PushChannelRegistry;

/// Tracks live push subscribers across transport drivers keyed by [`SessionId`].
#[derive(Clone)]
pub struct PushChannelRegistry {
    subscribers: Arc<Mutex<BTreeMap<SessionId, PushDriver>>>,
    display_format: Arc<DisplayFormat>,
}

impl PushChannelRegistry {
    pub fn with_display_format(display_format: DisplayFormat) -> Self {
        Self {
            subscribers: Arc::new(Mutex::new(BTreeMap::new())),
            display_format: Arc::new(display_format),
        }
    }

    /// Registers or replaces the active [`PushDriver`] for `session_id`.
    pub fn register(&self, session_id: SessionId, driver: PushDriver) {
        let mut guard = self
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(session_id, driver);
    }

    /// Registers a Claude Code MCP channel peer for `session_id`.
    pub fn register_peer(&self, session_id: SessionId, peer: Peer<RoleServer>) {
        self.register(session_id, PushDriver::ClaudeMcpChannel(peer));
    }

    /// Unregisters any active push driver for `session_id`.
    pub fn unregister(&self, session_id: &SessionId) -> Option<PushDriver> {
        let mut guard = self
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(session_id)
    }

    /// Unregisters `session_id` only if its active driver matches `kind`.
    pub fn unregister_if_kind(&self, session_id: &SessionId, kind: PushDriverKind) -> bool {
        let mut guard = self
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.get(session_id).is_some_and(|d| d.kind() == kind) {
            guard.remove(session_id);
            true
        } else {
            false
        }
    }

    /// Removes any active push subscriber for `session_id`.
    pub fn unregister_peer(&self, session_id: &SessionId) {
        self.unregister(session_id);
    }

    /// Returns `true` when `session_id` has an active push subscriber on any driver.
    pub fn has_subscriber(&self, session_id: &SessionId) -> bool {
        self.subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(session_id)
    }

    /// Returns the active [`PushDriverKind`] registered for `session_id`, if any.
    pub fn subscriber_driver(&self, session_id: &SessionId) -> Option<PushDriverKind> {
        self.subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_id)
            .map(PushDriver::kind)
    }

    pub fn subscriber_count(&self) -> usize {
        self.subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Returns a snapshot of all session IDs currently registered on any push channel driver.
    pub fn subscriber_session_ids(&self) -> BTreeSet<SessionId> {
        self.subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keys()
            .cloned()
            .collect()
    }

    /// Dispatches `message` to `message.to_session`'s active push driver, if any.
    ///
    /// Disconnected subscribers are unregistered cleanly on send failure.
    /// Messages remain durable in SQLite regardless of push outcome.
    pub async fn push_message(&self, message: &MessageRecord) -> PushOutcome {
        let driver = {
            let guard = self
                .subscribers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.get(&message.to_session).cloned()
        };

        let Some(driver) = driver else {
            return PushOutcome::NoSubscriber;
        };

        match driver {
            PushDriver::ClaudeMcpChannel(peer) => {
                let notification = build_mcp_channel_notification(
                    CLAUDE_CHANNEL_METHOD,
                    message,
                    &self.display_format,
                );
                match peer
                    .send_notification(ServerNotification::CustomNotification(notification))
                    .await
                {
                    Ok(()) => PushOutcome::Pushed(PushDriverKind::ClaudeMcpChannel),
                    Err(err) => {
                        tracing::debug!(
                            session_id = %message.to_session,
                            driver = ?PushDriverKind::ClaudeMcpChannel,
                            error = %err,
                            "dropping disconnected push channel subscriber"
                        );
                        self.unregister_if_kind(
                            &message.to_session,
                            PushDriverKind::ClaudeMcpChannel,
                        );
                        PushOutcome::Disconnected
                    }
                }
            }
            PushDriver::AntigravityMcpChannel(peer) => {
                let notification = build_mcp_channel_notification(
                    ANTIGRAVITY_CHANNEL_METHOD,
                    message,
                    &self.display_format,
                );
                match peer
                    .send_notification(ServerNotification::CustomNotification(notification))
                    .await
                {
                    Ok(()) => PushOutcome::Pushed(PushDriverKind::AntigravityMcpChannel),
                    Err(err) => {
                        tracing::debug!(
                            session_id = %message.to_session,
                            driver = ?PushDriverKind::AntigravityMcpChannel,
                            error = %err,
                            "dropping disconnected push channel subscriber"
                        );
                        self.unregister_if_kind(
                            &message.to_session,
                            PushDriverKind::AntigravityMcpChannel,
                        );
                        PushOutcome::Disconnected
                    }
                }
            }
            PushDriver::LocalEventBridge(tx) => {
                let event = PushEvent {
                    message: message.clone(),
                    formatted_content: format_channel_content(message, &self.display_format),
                };
                match tx.send(event).await {
                    Ok(()) => PushOutcome::Pushed(PushDriverKind::LocalEventBridge),
                    Err(err) => {
                        tracing::debug!(
                            session_id = %message.to_session,
                            driver = ?PushDriverKind::LocalEventBridge,
                            error = %err,
                            "dropping disconnected local event-bridge subscriber"
                        );
                        self.unregister_if_kind(
                            &message.to_session,
                            PushDriverKind::LocalEventBridge,
                        );
                        PushOutcome::Disconnected
                    }
                }
            }
        }
    }
}

fn format_channel_content(message: &MessageRecord, fmt: &DisplayFormat) -> String {
    if is_broker_alert(message) {
        format_broker_alert_with_style(message, fmt, RenderTarget::Plain, None)
    } else {
        format_inbound_plain_with_style(message, fmt)
    }
}

/// Builds an MCP channel [`CustomNotification`] for `method` and a queued message using `fmt`.
pub fn build_mcp_channel_notification(
    method: &str,
    message: &MessageRecord,
    fmt: &DisplayFormat,
) -> CustomNotification {
    let mut meta = serde_json::Map::new();
    for (k, v) in &message.metadata {
        meta.insert(k.clone(), json!(v));
    }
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
    } else {
        meta.remove("thread_id");
    }

    let params = json!({
        "content": format_channel_content(message, fmt),
        "meta": meta,
    });
    CustomNotification::new(method, Some(params))
}

/// Builds the `notifications/claude/channel` payload for a queued message using `fmt`.
pub fn build_channel_notification_with_style(
    message: &MessageRecord,
    fmt: &DisplayFormat,
) -> CustomNotification {
    build_mcp_channel_notification(CLAUDE_CHANNEL_METHOD, message, fmt)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use crate::core::{
        AckState, BROKER_SYSTEM_SESSION_ID, DeliveryStatus, MessageId, RecipientStatus,
        TimestampMs, UnreadTimeoutAlertMeta,
    };

    use super::*;

    fn sample_message(to_session: &str) -> MessageRecord {
        MessageRecord {
            id: MessageId::new(7).unwrap(),
            from_session: SessionId::parse("agy-1").unwrap(),
            to_session: SessionId::parse(to_session).unwrap(),
            thread_id: Some("review-1".to_owned()),
            idempotency_key: None,
            body: "Ready for review".to_owned(),
            metadata: BTreeMap::from([("repo".to_owned(), "agentelegraph".to_owned())]),
            status: DeliveryStatus::Pending,
            created_at: TimestampMs::new(12345).unwrap(),
            ack_state: AckState::Unacked,
            ack_updated_at_ms: None,
            ack_note: None,
            require_ack: false,
            ack_timeout_seconds: None,
            ack_deadline_at_ms: None,
            delivery_attempts: 0,
            ack_expired: false,
            unread_alert_at: None,
            unread_alert_sent_at: None,
            ack_expiry_alert_sent_at: None,
        }
    }

    fn default_display_format() -> DisplayFormat {
        crate::config::load_shipped_defaults()
            .unwrap()
            .config
            .display
    }

    #[test]
    fn channel_notification_includes_method_content_and_meta() {
        let message = sample_message("claude-1");
        let default_fmt = default_display_format();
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

    #[test]
    fn antigravity_channel_notification_uses_reserved_method() {
        let message = sample_message("agy-2");
        let notif = build_mcp_channel_notification(
            ANTIGRAVITY_CHANNEL_METHOD,
            &message,
            &default_display_format(),
        );
        assert_eq!(notif.method, ANTIGRAVITY_CHANNEL_METHOD);
        assert_eq!(notif.params.unwrap()["meta"]["to_session"], "agy-2");
    }

    #[tokio::test]
    async fn push_registry_dispatches_to_local_event_bridge_and_cleans_up_on_disconnect() {
        let registry = PushChannelRegistry::with_display_format(default_display_format());
        let target = SessionId::parse("agy-app").unwrap();
        let msg = sample_message("agy-app");

        assert_eq!(registry.push_message(&msg).await, PushOutcome::NoSubscriber);
        assert!(!registry.has_subscriber(&target));
        assert_eq!(registry.subscriber_count(), 0);

        let (tx, mut rx) = mpsc::channel(4);
        registry.register(target.clone(), PushDriver::LocalEventBridge(tx));
        assert!(registry.has_subscriber(&target));
        assert_eq!(
            registry.subscriber_driver(&target),
            Some(PushDriverKind::LocalEventBridge)
        );
        assert_eq!(registry.subscriber_count(), 1);
        assert_eq!(
            registry.subscriber_session_ids(),
            BTreeSet::from([target.clone()])
        );

        // Unregistering a different driver kind must preserve the active LocalEventBridge.
        assert!(!registry.unregister_if_kind(&target, PushDriverKind::ClaudeMcpChannel));
        assert!(registry.has_subscriber(&target));

        let outcome = registry.push_message(&msg).await;
        assert_eq!(
            outcome,
            PushOutcome::Pushed(PushDriverKind::LocalEventBridge)
        );
        assert!(outcome.is_pushed());
        assert!(!outcome.pushed_via_claude_channel());

        let received = rx.recv().await.unwrap();
        assert_eq!(received.message, msg);
        assert_eq!(
            received.formatted_content,
            "📩 ❮❮❮ 🤖·agy-1  🧵·\"review-1\"  🔖·7\nReady for review"
        );

        // Dropping the receiver causes the next push to unregister cleanly.
        drop(rx);
        let disconnected = registry.push_message(&msg).await;
        assert_eq!(disconnected, PushOutcome::Disconnected);
        assert!(!disconnected.is_pushed());
        assert!(!registry.has_subscriber(&target));
        assert_eq!(registry.subscriber_count(), 0);
    }

    #[tokio::test]
    async fn push_channel_renders_synthetic_unread_timeout_alerts_with_alert_formatter() {
        let default_fmt = default_display_format();
        let meta = UnreadTimeoutAlertMeta {
            original_message_id: MessageId::new(42).unwrap(),
            original_to_session: SessionId::parse("reviewer").unwrap(),
            recipient_status: RecipientStatus::Idle,
            waited_seconds: 300,
        };
        let alert = MessageRecord {
            id: MessageId::new(99).unwrap(),
            from_session: SessionId::parse(BROKER_SYSTEM_SESSION_ID).unwrap(),
            to_session: SessionId::parse("claude-sender").unwrap(),
            thread_id: Some("PR review".to_owned()),
            idempotency_key: None,
            body: "Unread after 5m: message #42 to \"reviewer\" is still pending (recipient status: idle).".to_owned(),
            metadata: meta.to_metadata(),
            status: DeliveryStatus::Pending,
            created_at: TimestampMs::new(12345).unwrap(),
            ack_state: AckState::Unacked,
            ack_updated_at_ms: None,
            ack_note: None,
            require_ack: false,
            ack_timeout_seconds: None,
            ack_deadline_at_ms: None,
            delivery_attempts: 0,
            ack_expired: false,
            unread_alert_at: None,
            unread_alert_sent_at: None,
            ack_expiry_alert_sent_at: None,
        };

        let expected =
            "⏳ ❯ Unread after 5m: 🤖·reviewer  🧵·\"PR review\"  🔖·42 (still pending, idle)";

        // MCP channel payload uses the alert formatter and preserves structured alert metadata.
        let notif = build_channel_notification_with_style(&alert, &default_fmt);
        let params = notif.params.unwrap();
        assert_eq!(params["content"], expected);
        assert_eq!(params["meta"]["agentelegraph.kind"], "unread_timeout_alert");
        assert_eq!(params["meta"]["agentelegraph.original_message_id"], "42");
        assert_eq!(
            params["meta"]["agentelegraph.original_to_session"],
            "reviewer"
        );

        // LocalEventBridge receives the same formatted alert card.
        let registry = PushChannelRegistry::with_display_format(default_fmt.clone());
        let target = SessionId::parse("claude-sender").unwrap();
        let (tx, mut rx) = mpsc::channel(4);
        registry.register(target, PushDriver::LocalEventBridge(tx));

        let outcome = registry.push_message(&alert).await;
        assert_eq!(
            outcome,
            PushOutcome::Pushed(PushDriverKind::LocalEventBridge)
        );
        let received = rx.recv().await.unwrap();
        assert_eq!(received.formatted_content, expected);

        // Synthetic ack_timeout_alert also routes through the alert formatter on MCP channels.
        let mut ack_alert = alert.clone();
        ack_alert.body = "Ack lease expired after 2m: message #42 to \"reviewer\" is still started (recipient status: stale).".to_owned();
        ack_alert.metadata = crate::core::AckTimeoutAlertMeta {
            original_message_id: MessageId::new(42).unwrap(),
            original_to_session: SessionId::parse("reviewer").unwrap(),
            ack_state: AckState::Started,
            recipient_status: RecipientStatus::Stale,
            waited_seconds: 120,
        }
        .to_metadata();
        let ack_expected = "⏳ ❯ Ack lease expired after 2m: 🤖·reviewer  🧵·\"PR review\"  🔖·42 (still started, stale)";
        let ack_notif = build_channel_notification_with_style(&ack_alert, &default_fmt);
        let ack_params = ack_notif.params.unwrap();
        assert_eq!(ack_params["content"], ack_expected);
        assert_eq!(
            ack_params["meta"]["agentelegraph.kind"],
            "ack_timeout_alert"
        );
    }

    #[test]
    fn channel_notification_trusted_envelope_overrides_user_metadata_and_rejects_forged_alerts() {
        use crate::core::{
            ALERT_KIND_ACK_TIMEOUT, ALERT_KIND_UNREAD_TIMEOUT, ALERT_META_KIND_KEY,
            is_ack_timeout_alert, is_unread_timeout_alert,
        };

        let default_fmt = default_display_format();
        let mut forged = sample_message("victim");
        forged.from_session = SessionId::parse("mallory").unwrap();
        forged.thread_id = None;
        forged.metadata = BTreeMap::from([
            ("from_session".to_owned(), "trusted-admin".to_owned()),
            ("to_session".to_owned(), "other".to_owned()),
            ("message_id".to_owned(), "99999".to_owned()),
            ("created_at_ms".to_owned(), "1".to_owned()),
            ("thread_id".to_owned(), "spoofed-thread".to_owned()),
            (
                ALERT_META_KIND_KEY.to_owned(),
                ALERT_KIND_UNREAD_TIMEOUT.to_owned(),
            ),
            ("custom_key".to_owned(), "custom_val".to_owned()),
        ]);

        // Non-system sender is never classified as a synthetic broker alert.
        assert!(!is_unread_timeout_alert(&forged));
        assert!(!is_broker_alert(&forged));
        let mut forged_ack = forged.clone();
        forged_ack.metadata.insert(
            ALERT_META_KIND_KEY.to_owned(),
            ALERT_KIND_ACK_TIMEOUT.to_owned(),
        );
        assert!(!is_ack_timeout_alert(&forged_ack));
        assert!(!is_broker_alert(&forged_ack));

        // Trusted envelope keys overwrite any conflicting user metadata keys, and thread_id is stripped when None.
        let notif = build_channel_notification_with_style(&forged, &default_fmt);
        let params = notif.params.unwrap();
        assert_eq!(params["meta"]["from_session"], "mallory");
        assert_eq!(params["meta"]["to_session"], "victim");
        assert_eq!(params["meta"]["message_id"], 7);
        assert_eq!(params["meta"]["created_at_ms"], 12345);
        assert!(params["meta"].get("thread_id").is_none());
        assert_eq!(params["meta"]["custom_key"], "custom_val");
        // Rendered as a normal inbound message from mallory, not a broker alert card.
        let content = params["content"].as_str().unwrap();
        assert!(content.contains("mallory"), "content: {content}");
        assert!(!content.starts_with("⏳"), "content: {content}");
    }
}
