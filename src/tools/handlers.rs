use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rmcp::service::{Peer, RoleServer};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::channels::ChannelRegistry;
use crate::config::SessionsConfig;
use crate::core::{
    ClientVendor, DomainError, RegisterInput, SendMessageInput, SessionId, TimestampMs,
};
use crate::server::hub::WakeupHub;
use crate::storage::{BrokerStore, StorageError};
use crate::tools::schema::{
    ListSessionsParams, ListSessionsResponse, RegisterParams, RegisterResponse, SendMessageParams,
    SendMessageResponse, WaitForMessageParams, WaitForMessageResponse,
};

/// Typed errors produced by MCP tool handlers.
#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    #[error(transparent)]
    Domain(#[from] DomainError),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error("invalid timeout_seconds ({value}): must be -1 or >= 0")]
    InvalidTimeout { value: i64 },
}

/// Shared broker service coordinating storage, in-process wakeups, and Claude channel push.
#[derive(Clone)]
pub struct BrokerService {
    store: Arc<Mutex<Box<dyn BrokerStore>>>,
    hub: WakeupHub,
    channels: ChannelRegistry,
    sessions_config: SessionsConfig,
}

impl BrokerService {
    pub fn new(store: Box<dyn BrokerStore>, sessions_config: SessionsConfig) -> Self {
        Self {
            store: Arc::new(Mutex::new(store)),
            hub: WakeupHub::new(),
            channels: ChannelRegistry::new(),
            sessions_config,
        }
    }

    pub async fn health_check(&self) -> Result<(), StorageError> {
        let store = self.store.lock().await;
        store.health_check()
    }

    pub async fn register(
        &self,
        params: RegisterParams,
        peer: Option<Peer<RoleServer>>,
    ) -> Result<RegisterResponse, ToolError> {
        let raw_id = params
            .session_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("session-{}", Uuid::new_v4()));
        let session_id = SessionId::parse(&raw_id)?;
        let vendor = ClientVendor::parse(&params.vendor)?;
        let supports_claude_channel = params
            .supports_claude_channel
            .unwrap_or_else(|| vendor == ClientVendor::ClaudeCode);

        let now = now_ms()?;
        let stored = {
            let mut store = self.store.lock().await;
            store.register(RegisterInput {
                session_id: session_id.clone(),
                vendor,
                workspace: params.workspace,
                description: params.description,
                supports_claude_channel,
                now,
            })?
        };

        if supports_claude_channel {
            if let Some(peer) = peer {
                self.channels.register_peer(session_id, peer);
            }
        } else {
            self.channels.unregister_peer(&session_id);
        }

        Ok(RegisterResponse {
            session: stored.session,
            created: stored.created,
        })
    }

    pub async fn list_sessions(
        &self,
        params: ListSessionsParams,
    ) -> Result<ListSessionsResponse, ToolError> {
        let now = now_ms()?;
        let ttl = params
            .ttl_seconds
            .unwrap_or(self.sessions_config.ttl_seconds);
        let sessions = {
            let store = self.store.lock().await;
            store.list_sessions(now, ttl)?
        };
        Ok(ListSessionsResponse { sessions })
    }

    pub async fn send_message(
        &self,
        params: SendMessageParams,
    ) -> Result<SendMessageResponse, ToolError> {
        let from_session = SessionId::parse(&params.from_session)?;
        let to_session = SessionId::parse(&params.to_session)?;
        let now = now_ms()?;

        let message = {
            let mut store = self.store.lock().await;
            store.send_message(SendMessageInput {
                from_session,
                to_session: to_session.clone(),
                thread_id: params.thread_id,
                body: params.body,
                metadata: params.metadata,
                now,
            })?
        };

        // Immediately wake any parked `wait_for_message` call.
        self.hub.notify(&to_session);
        // Push over Claude Code MCP Channels if the target has an active channel stream.
        let pushed_via_claude_channel = self.channels.push_message(&message).await;

        Ok(SendMessageResponse {
            message,
            pushed_via_claude_channel,
        })
    }

    pub async fn wait_for_message(
        &self,
        params: WaitForMessageParams,
    ) -> Result<WaitForMessageResponse, ToolError> {
        let session_id = SessionId::parse(&params.session_id)?;
        let effective_timeout = resolve_timeout(
            params.timeout_seconds,
            self.sessions_config.max_wait_seconds,
        )?;
        let deadline = effective_timeout.map(|dur| tokio::time::Instant::now() + dur);
        let notifier = self.hub.notifier(&session_id);

        let response = loop {
            // Register interest before checking storage so a concurrent `send_message`
            // cannot slip between the empty drain and awaiting `notified`.
            let notified = notifier.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let now = now_ms()?;
            let drained = {
                let mut store = self.store.lock().await;
                store.drain_unread(&session_id, now)?
            };

            if !drained.is_empty() {
                break WaitForMessageResponse {
                    messages: drained,
                    timed_out: false,
                };
            }

            match deadline {
                Some(until) => {
                    if tokio::time::timeout_at(until, notified).await.is_err() {
                        break WaitForMessageResponse {
                            messages: Vec::new(),
                            timed_out: true,
                        };
                    }
                }
                None => {
                    notified.await;
                }
            }
        };

        drop(notifier);
        self.hub.gc_if_unused(&session_id);
        Ok(response)
    }

    pub fn channel_subscriber_count(&self) -> usize {
        self.channels.subscriber_count()
    }
}

fn resolve_timeout(
    requested_seconds: Option<i64>,
    max_wait_seconds: u64,
) -> Result<Option<Duration>, ToolError> {
    let requested = match requested_seconds {
        None | Some(-1) => None,
        Some(secs) if secs < -1 => return Err(ToolError::InvalidTimeout { value: secs }),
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

fn now_ms() -> Result<TimestampMs, DomainError> {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    TimestampMs::new(ms)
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
        broker
            .register(
                RegisterParams {
                    session_id: Some("agy".to_owned()),
                    vendor: "antigravity".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                },
                None,
            )
            .await
            .unwrap();
        broker
            .register(
                RegisterParams {
                    session_id: Some("codex".to_owned()),
                    vendor: "codex".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                },
                None,
            )
            .await
            .unwrap();

        let waiter_broker = broker.clone();
        let waiter = tokio::spawn(async move {
            waiter_broker
                .wait_for_message(WaitForMessageParams {
                    session_id: "agy".to_owned(),
                    timeout_seconds: Some(-1),
                })
                .await
                .unwrap()
        });

        tokio::time::sleep(Duration::from_millis(20)).await;
        broker
            .send_message(SendMessageParams {
                from_session: "codex".to_owned(),
                to_session: "agy".to_owned(),
                body: "ping from codex".to_owned(),
                thread_id: None,
                metadata: BTreeMap::new(),
            })
            .await
            .unwrap();

        let resp = tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .unwrap()
            .unwrap();
        assert!(!resp.timed_out);
        assert_eq!(resp.messages.len(), 1);
        assert_eq!(resp.messages[0].body, "ping from codex");
    }

    #[tokio::test]
    async fn wait_for_message_returns_timed_out_when_empty() {
        let broker = test_broker();
        broker
            .register(
                RegisterParams {
                    session_id: Some("opencode".to_owned()),
                    vendor: "opencode".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                },
                None,
            )
            .await
            .unwrap();

        let resp = broker
            .wait_for_message(WaitForMessageParams {
                session_id: "opencode".to_owned(),
                timeout_seconds: Some(0),
            })
            .await
            .unwrap();
        assert!(resp.timed_out);
        assert!(resp.messages.is_empty());
    }
}
