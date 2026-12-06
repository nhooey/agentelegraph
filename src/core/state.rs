use std::collections::BTreeMap;

use crate::core::model::{
    DeliveryState, DomainError, MessageId, MessageRecord, PeerSummary, RegisterInput,
    SendMessageInput, SessionId, SessionRecord, SessionSecret, TimestampMs,
};

/// Pure in-memory representation of the broker's sessions and durable message queue.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BrokerState {
    pub sessions: BTreeMap<SessionId, SessionRecord>,
    pub session_secrets: BTreeMap<SessionId, SessionSecret>,
    pub messages: BTreeMap<MessageId, MessageRecord>,
    pub next_message_id: i64,
}

/// Result of registering or refreshing a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisterOutcome {
    pub state: BrokerState,
    pub session: SessionRecord,
    pub session_secret: SessionSecret,
    pub created: bool,
}

/// Result of enqueueing a peer-to-peer message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnqueueOutcome {
    pub state: BrokerState,
    pub message: MessageRecord,
}

/// Result of atomically delivering pending messages for a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliverOutcome {
    pub state: BrokerState,
    pub delivered: Vec<MessageRecord>,
}

impl BrokerState {
    pub fn new() -> Self {
        Self {
            sessions: BTreeMap::new(),
            session_secrets: BTreeMap::new(),
            messages: BTreeMap::new(),
            next_message_id: 1,
        }
    }

    pub fn verify_session_secret(&self, session_id: &SessionId, secret: &SessionSecret) -> bool {
        self.session_secrets
            .get(session_id)
            .is_some_and(|stored| stored.constant_time_eq(secret))
    }

    /// Registers a session or refreshes an already-registered session's metadata and heartbeat.
    pub fn register(&self, input: RegisterInput) -> Result<RegisterOutcome, DomainError> {
        let workspace = input.workspace.trim();
        if workspace.is_empty() {
            return Err(DomainError::EmptyWorkspace);
        }

        let description = input
            .description
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(ToOwned::to_owned);

        let existing = self.sessions.get(&input.session_id);
        let existing_secret = self.session_secrets.get(&input.session_id);
        if let Some(stored_secret) = existing_secret {
            let authorized = input.caller_already_bound
                || input
                    .provided_secret
                    .as_ref()
                    .is_some_and(|provided| stored_secret.constant_time_eq(provided));
            if !authorized {
                return Err(DomainError::UnauthorizedSession {
                    session_id: input.session_id,
                });
            }
        }

        let created = existing.is_none();
        let registered_at = existing.map_or(input.now, |record| record.registered_at);
        let session_secret = existing_secret.cloned().unwrap_or(input.generated_secret);

        let record = SessionRecord {
            session_id: input.session_id.clone(),
            vendor: input.vendor,
            workspace: workspace.to_owned(),
            description,
            supports_claude_channel: input.supports_claude_channel,
            registered_at,
            last_seen_at: input.now,
        };

        let sessions = self
            .sessions
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .chain(std::iter::once((record.session_id.clone(), record.clone())))
            .collect();

        let session_secrets = self
            .session_secrets
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .chain(std::iter::once((
                record.session_id.clone(),
                session_secret.clone(),
            )))
            .collect();

        Ok(RegisterOutcome {
            state: Self {
                sessions,
                session_secrets,
                messages: self.messages.clone(),
                next_message_id: self.next_message_id,
            },
            session: record,
            session_secret,
            created,
        })
    }

    /// Lists active sessions within the TTL window, ordered deterministically by `SessionId`.
    pub fn list_sessions(&self, now: TimestampMs, ttl_seconds: u64) -> Vec<PeerSummary> {
        let cutoff = now.saturating_sub_secs(ttl_seconds);
        self.sessions
            .values()
            .filter(|session| session.last_seen_at >= cutoff)
            .map(|session| {
                let unread_count = self
                    .messages
                    .values()
                    .filter(|msg| {
                        msg.to_session == session.session_id && msg.state == DeliveryState::Pending
                    })
                    .count();
                PeerSummary {
                    session_id: session.session_id.clone(),
                    vendor: session.vendor.clone(),
                    workspace: session.workspace.clone(),
                    description: session.description.clone(),
                    supports_claude_channel: session.supports_claude_channel,
                    registered_at: session.registered_at,
                    last_seen_at: session.last_seen_at,
                    unread_count,
                }
            })
            .collect()
    }

    /// Enqueues a durable message to a registered target session.
    pub fn send_message(&self, input: SendMessageInput) -> Result<EnqueueOutcome, DomainError> {
        if input.body.trim().is_empty() {
            return Err(DomainError::EmptyMessageBody);
        }
        if !self.sessions.contains_key(&input.to_session) {
            return Err(DomainError::UnknownTargetSession {
                target: input.to_session,
            });
        }

        let id = MessageId::new(self.next_message_id.max(1))?;
        let thread_id = input
            .thread_id
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(ToOwned::to_owned);

        let message = MessageRecord {
            id,
            from_session: input.from_session,
            to_session: input.to_session,
            thread_id,
            body: input.body,
            metadata: input.metadata,
            state: DeliveryState::Pending,
            created_at: input.now,
            delivered_at: None,
        };

        let messages = self
            .messages
            .iter()
            .map(|(k, v)| (*k, v.clone()))
            .chain(std::iter::once((id, message.clone())))
            .collect();

        Ok(EnqueueOutcome {
            state: Self {
                sessions: self.sessions.clone(),
                session_secrets: self.session_secrets.clone(),
                messages,
                next_message_id: id.as_i64().saturating_add(1),
            },
            message,
        })
    }

    /// Atomically drains all pending messages for `session_id` in FIFO order and marks them delivered.
    pub fn drain_unread(&self, session_id: &SessionId, now: TimestampMs) -> DeliverOutcome {
        let delivered: Vec<MessageRecord> = self
            .messages
            .values()
            .filter(|msg| msg.to_session == *session_id && msg.state == DeliveryState::Pending)
            .map(|msg| MessageRecord {
                state: DeliveryState::Delivered,
                delivered_at: Some(now),
                ..msg.clone()
            })
            .collect();

        let messages = self
            .messages
            .iter()
            .map(|(id, msg)| {
                let updated =
                    if msg.to_session == *session_id && msg.state == DeliveryState::Pending {
                        MessageRecord {
                            state: DeliveryState::Delivered,
                            delivered_at: Some(now),
                            ..msg.clone()
                        }
                    } else {
                        msg.clone()
                    };
                (*id, updated)
            })
            .collect();

        let sessions = self
            .sessions
            .iter()
            .map(|(id, session)| {
                let updated = if id == session_id {
                    SessionRecord {
                        last_seen_at: now.max(session.last_seen_at),
                        ..session.clone()
                    }
                } else {
                    session.clone()
                };
                (id.clone(), updated)
            })
            .collect();

        DeliverOutcome {
            state: Self {
                sessions,
                session_secrets: self.session_secrets.clone(),
                messages,
                next_message_id: self.next_message_id,
            },
            delivered,
        }
    }

    /// Prunes sessions whose heartbeat is older than `ttl_seconds`, keeping active sessions and their messages intact.
    pub fn prune_expired(&self, now: TimestampMs, ttl_seconds: u64) -> Self {
        let cutoff = now.saturating_sub_secs(ttl_seconds);
        let sessions: BTreeMap<SessionId, SessionRecord> = self
            .sessions
            .iter()
            .filter(|(_, session)| session.last_seen_at >= cutoff)
            .map(|(id, session)| (id.clone(), session.clone()))
            .collect();

        let messages: BTreeMap<MessageId, MessageRecord> = self
            .messages
            .iter()
            .filter(|(_, msg)| sessions.contains_key(&msg.to_session))
            .map(|(id, msg)| (*id, msg.clone()))
            .collect();

        let session_secrets = self
            .session_secrets
            .iter()
            .filter(|(id, _)| sessions.contains_key(*id))
            .map(|(id, sec)| (id.clone(), sec.clone()))
            .collect();

        Self {
            sessions,
            session_secrets,
            messages,
            next_message_id: self.next_message_id,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::core::harness::Harness;
    use crate::core::model::ClientVendor;

    fn sid(s: &str) -> SessionId {
        SessionId::parse(s).unwrap()
    }

    fn ts(ms: i64) -> TimestampMs {
        TimestampMs::new(ms).unwrap()
    }

    fn sec(s: &str) -> SessionSecret {
        SessionSecret::parse(s).unwrap()
    }

    #[test]
    fn register_refresh_preserves_registered_at_and_enforces_secret() {
        let state = BrokerState::new();
        let first = state
            .register(RegisterInput {
                session_id: sid("alpha"),
                vendor: ClientVendor::Known(Harness::Antigravity),
                workspace: "/repo/a".to_owned(),
                description: Some("first".to_owned()),
                supports_claude_channel: false,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec("secret-alpha"),
                now: ts(1_000),
            })
            .unwrap();
        assert!(first.created);
        assert_eq!(first.session_secret, sec("secret-alpha"));

        // Unbound caller without matching secret cannot hijack the session.
        let hijack = first.state.register(RegisterInput {
            session_id: sid("alpha"),
            vendor: ClientVendor::Known(Harness::Codex),
            workspace: "/repo/b".to_owned(),
            description: None,
            supports_claude_channel: false,
            caller_already_bound: false,
            provided_secret: Some(sec("wrong-secret")),
            generated_secret: sec("new-secret"),
            now: ts(2_000),
        });
        assert!(matches!(
            hijack,
            Err(DomainError::UnauthorizedSession { .. })
        ));

        // Caller with matching secret succeeds and keeps original secret + registered_at.
        let second = first
            .state
            .register(RegisterInput {
                session_id: sid("alpha"),
                vendor: ClientVendor::Known(Harness::Antigravity),
                workspace: "/repo/a".to_owned(),
                description: Some("updated".to_owned()),
                supports_claude_channel: false,
                caller_already_bound: false,
                provided_secret: Some(sec("secret-alpha")),
                generated_secret: sec("ignored-secret"),
                now: ts(5_000),
            })
            .unwrap();
        assert!(!second.created);
        assert_eq!(second.session_secret, sec("secret-alpha"));
        assert_eq!(second.session.registered_at, ts(1_000));
        assert_eq!(second.session.last_seen_at, ts(5_000));
        assert_eq!(second.session.description.as_deref(), Some("updated"));
    }

    #[test]
    fn send_and_drain_preserve_fifo_and_mark_delivered() {
        let state = BrokerState::new()
            .register(RegisterInput {
                session_id: sid("sender"),
                vendor: ClientVendor::Known(Harness::ClaudeCode),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: true,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec("s1"),
                now: ts(100),
            })
            .unwrap()
            .state
            .register(RegisterInput {
                session_id: sid("receiver"),
                vendor: ClientVendor::Known(Harness::Antigravity),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: false,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec("s2"),
                now: ts(100),
            })
            .unwrap()
            .state;

        let state = state
            .send_message(SendMessageInput {
                from_session: sid("sender"),
                to_session: sid("receiver"),
                thread_id: Some("t1".to_owned()),
                body: "first".to_owned(),
                metadata: BTreeMap::new(),
                now: ts(200),
            })
            .unwrap()
            .state
            .send_message(SendMessageInput {
                from_session: sid("sender"),
                to_session: sid("receiver"),
                thread_id: Some("t1".to_owned()),
                body: "second".to_owned(),
                metadata: BTreeMap::new(),
                now: ts(201),
            })
            .unwrap()
            .state;

        let peers = state.list_sessions(ts(250), 60);
        let receiver = peers
            .iter()
            .find(|p| p.session_id == sid("receiver"))
            .unwrap();
        assert_eq!(receiver.unread_count, 2);

        let drained = state.drain_unread(&sid("receiver"), ts(300));
        let bodies: Vec<&str> = drained.delivered.iter().map(|m| m.body.as_str()).collect();
        assert_eq!(bodies, vec!["first", "second"]);
        assert!(
            drained
                .delivered
                .iter()
                .all(|m| m.state == DeliveryState::Delivered)
        );

        let drained_again = drained.state.drain_unread(&sid("receiver"), ts(301));
        assert!(drained_again.delivered.is_empty());
    }

    #[test]
    fn prune_expired_keeps_active_sessions_and_their_unread_messages() {
        let state = BrokerState::new()
            .register(RegisterInput {
                session_id: sid("stale"),
                vendor: ClientVendor::Known(Harness::Codex),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: false,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec("s3"),
                now: ts(1_000),
            })
            .unwrap()
            .state
            .register(RegisterInput {
                session_id: sid("active"),
                vendor: ClientVendor::Known(Harness::OpenCode),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: false,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec("s4"),
                now: ts(50_000),
            })
            .unwrap()
            .state
            .send_message(SendMessageInput {
                from_session: sid("stale"),
                to_session: sid("active"),
                thread_id: None,
                body: "still needed".to_owned(),
                metadata: BTreeMap::new(),
                now: ts(50_100),
            })
            .unwrap()
            .state;

        let pruned = state.prune_expired(ts(60_000), 30);
        assert!(!pruned.sessions.contains_key(&sid("stale")));
        assert!(pruned.sessions.contains_key(&sid("active")));
        assert_eq!(pruned.messages.len(), 1);
    }

    proptest! {
        #[test]
        fn fifo_order_holds_for_arbitrary_message_batches(bodies in prop::collection::vec("[a-zA-Z0-9 ]{1,32}", 1..20)) {
            let mut state = BrokerState::new()
                .register(RegisterInput {
                    session_id: sid("a"),
                    vendor: ClientVendor::Known(Harness::Antigravity),
                    workspace: "/w".to_owned(),
                    description: None,
                    supports_claude_channel: false,
                    caller_already_bound: false,
                    provided_secret: None,
                    generated_secret: sec("pa"),
                    now: ts(1),
                })
                .unwrap()
                .state
                .register(RegisterInput {
                    session_id: sid("b"),
                    vendor: ClientVendor::Known(Harness::ClaudeCode),
                    workspace: "/w".to_owned(),
                    description: None,
                    supports_claude_channel: true,
                    caller_already_bound: false,
                    provided_secret: None,
                    generated_secret: sec("pb"),
                    now: ts(1),
                })
                .unwrap()
                .state;

            let non_blank: Vec<String> = bodies
                .into_iter()
                .filter(|b| !b.trim().is_empty())
                .collect();

            for (idx, body) in non_blank.iter().enumerate() {
                state = state
                    .send_message(SendMessageInput {
                        from_session: sid("a"),
                        to_session: sid("b"),
                        thread_id: None,
                        body: body.clone(),
                        metadata: BTreeMap::new(),
                        now: ts(10 + i64::try_from(idx).unwrap()),
                    })
                    .unwrap()
                    .state;
            }

            let drained = state.drain_unread(&sid("b"), ts(1_000));
            let got: Vec<String> = drained.delivered.into_iter().map(|m| m.body).collect();
            prop_assert_eq!(got, non_blank);
        }
    }
}
