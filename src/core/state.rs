use std::collections::BTreeMap;

use crate::core::model::{
    DeliveryStatus, DomainError, ExistingSession, MessageBody, MessageHistoryQuery, MessageId,
    MessageRecord, PeerSummary, RegisterInput, SendMessageInput, SessionId, SessionRecord,
    SessionSecret, TimestampMs, Workspace, normalize_optional_text, resolve_registration,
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
    pub superseded_existing: bool,
}

/// Result of enqueueing (or deduplicating) a peer-to-peer message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnqueueOutcome {
    pub state: BrokerState,
    pub message: MessageRecord,
    pub deduplicated: bool,
}

/// Result of atomically delivering pending messages for a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliverOutcome {
    pub state: BrokerState,
    pub delivered: Vec<MessageRecord>,
}

/// Result of atomically claiming a single correlated reply for a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimReplyOutcome {
    pub state: BrokerState,
    pub reply: Option<MessageRecord>,
}

/// Result of revoking a pending outbound message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevokeOutcome {
    pub state: BrokerState,
    pub message: MessageRecord,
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

    /// Registers a session, refreshes an authorized session's metadata and heartbeat,
    /// or reclaims an expired session with no active listener.
    pub fn register(&self, input: RegisterInput) -> Result<RegisterOutcome, DomainError> {
        let workspace = Workspace::parse(&input.workspace)?;
        let description = normalize_optional_text(input.description.as_deref());

        let existing = match self.sessions.get(&input.session_id) {
            Some(record) => ExistingSession::Present {
                registered_at: record.registered_at,
                last_seen_at: record.last_seen_at,
                exited_at: record.exited_at,
                secret: self.session_secrets.get(&input.session_id),
            },
            None => ExistingSession::Absent,
        };
        let resolution = resolve_registration(existing, &input)?;

        let record = SessionRecord {
            session_id: input.session_id.clone(),
            vendor: input.vendor,
            workspace: workspace.into_inner(),
            description,
            supports_claude_channel: input.supports_claude_channel,
            mode: input.mode,
            registered_at: resolution.registered_at,
            last_seen_at: input.now,
            exited_at: None,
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
                resolution.session_secret.clone(),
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
            session_secret: resolution.session_secret,
            created: resolution.created,
            superseded_existing: resolution.superseded_existing,
        })
    }

    /// Marks an existing session as cleanly exited at `exited_at` so it disappears from
    /// active peer listings and can be reclaimed immediately on relaunch while preserving
    /// any pending messages queued for it.
    pub fn mark_session_exited(
        &self,
        session_id: &SessionId,
        exited_at: TimestampMs,
    ) -> (Self, bool) {
        let mut found = false;
        let sessions = self
            .sessions
            .iter()
            .map(|(id, session)| {
                let updated = if id == session_id {
                    found = true;
                    SessionRecord {
                        exited_at: Some(exited_at),
                        ..session.clone()
                    }
                } else {
                    session.clone()
                };
                (id.clone(), updated)
            })
            .collect();

        (
            Self {
                sessions,
                session_secrets: self.session_secrets.clone(),
                messages: self.messages.clone(),
                next_message_id: self.next_message_id,
            },
            found,
        )
    }

    /// Lists active sessions within the TTL window, ordered deterministically by `SessionId`.
    pub fn list_sessions(&self, now: TimestampMs, ttl_seconds: u64) -> Vec<PeerSummary> {
        let cutoff = now.saturating_sub_secs(ttl_seconds);
        self.sessions
            .values()
            .filter(|session| session.exited_at.is_none() && session.last_seen_at >= cutoff)
            .map(|session| {
                let unread_count = self
                    .messages
                    .values()
                    .filter(|msg| msg.to_session == session.session_id && msg.status.is_pending())
                    .count();
                PeerSummary {
                    session_id: session.session_id.clone(),
                    vendor: session.vendor.clone(),
                    workspace: session.workspace.clone(),
                    description: session.description.clone(),
                    supports_claude_channel: session.supports_claude_channel,
                    mode: session.mode,
                    registered_at: session.registered_at,
                    last_seen_at: session.last_seen_at,
                    unread_count,
                }
            })
            .collect()
    }

    /// Enqueues a durable message to a registered target session, or returns the original
    /// message when `(from_session, idempotency_key)` was already stored with a matching payload.
    pub fn send_message(&self, input: SendMessageInput) -> Result<EnqueueOutcome, DomainError> {
        let body = MessageBody::parse(&input.body)?;
        let thread_id = normalize_optional_text(input.thread_id.as_deref());

        if let Some(ref key) = input.idempotency_key
            && let Some(existing) = self.messages.values().find(|msg| {
                msg.from_session == input.from_session && msg.idempotency_key.as_ref() == Some(key)
            })
        {
            if existing.matches_idempotent_send(&input.to_session, &body, thread_id.as_deref()) {
                return Ok(EnqueueOutcome {
                    state: self.clone(),
                    message: existing.clone(),
                    deduplicated: true,
                });
            }
            return Err(DomainError::IdempotencyConflict {
                idempotency_key: key.clone(),
                existing_message_id: existing.id,
            });
        }

        if !self.sessions.contains_key(&input.to_session) {
            return Err(DomainError::UnknownTargetSession {
                target: input.to_session,
            });
        }

        let id = MessageId::new(self.next_message_id.max(1))?;

        let message = MessageRecord {
            id,
            from_session: input.from_session,
            to_session: input.to_session,
            thread_id,
            idempotency_key: input.idempotency_key,
            body: body.into_inner(),
            metadata: input.metadata,
            status: DeliveryStatus::Pending,
            created_at: input.now,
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
            deduplicated: false,
        })
    }

    /// Atomically drains all pending messages for `session_id` in FIFO order and marks them delivered.
    pub fn drain_unread(&self, session_id: &SessionId, now: TimestampMs) -> DeliverOutcome {
        let delivered: Vec<MessageRecord> = self
            .messages
            .values()
            .filter(|msg| msg.to_session == *session_id && msg.status.is_pending())
            .map(|msg| MessageRecord {
                status: DeliveryStatus::Delivered { at: now },
                ..msg.clone()
            })
            .collect();

        let messages = self
            .messages
            .iter()
            .map(|(id, msg)| {
                let updated = if msg.to_session == *session_id && msg.status.is_pending() {
                    MessageRecord {
                        status: DeliveryStatus::Delivered { at: now },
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
                        exited_at: None,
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

    /// Atomically claims the earliest pending message addressed to `to_session` from `from_session`
    /// created at or after `since` (and matching `thread_id` when supplied), marking only that
    /// message delivered while leaving all other pending messages untouched.
    pub fn drain_matching_reply(
        &self,
        to_session: &SessionId,
        from_session: &SessionId,
        thread_id: Option<&str>,
        since: TimestampMs,
        now: TimestampMs,
    ) -> ClaimReplyOutcome {
        let expected_thread = normalize_optional_text(thread_id);
        let matched = self
            .messages
            .values()
            .find(|msg| {
                msg.to_session == *to_session
                    && msg.status.is_pending()
                    && msg.from_session == *from_session
                    && msg.created_at >= since
                    && expected_thread
                        .as_deref()
                        .is_none_or(|expected| msg.thread_id.as_deref() == Some(expected))
            })
            .map(|msg| MessageRecord {
                status: DeliveryStatus::Delivered { at: now },
                ..msg.clone()
            });

        let matched_id = matched.as_ref().map(|msg| msg.id);
        let messages = self
            .messages
            .iter()
            .map(|(id, msg)| {
                let updated = if matched_id == Some(*id) {
                    MessageRecord {
                        status: DeliveryStatus::Delivered { at: now },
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
                let updated = if id == to_session {
                    SessionRecord {
                        last_seen_at: now.max(session.last_seen_at),
                        exited_at: None,
                        ..session.clone()
                    }
                } else {
                    session.clone()
                };
                (id.clone(), updated)
            })
            .collect();

        ClaimReplyOutcome {
            state: Self {
                sessions,
                session_secrets: self.session_secrets.clone(),
                messages,
                next_message_id: self.next_message_id,
            },
            reply: matched,
        }
    }

    /// Revokes a pending message sent by `from_session`, preserving the record with `DeliveryState::Revoked`.
    pub fn revoke_message(
        &self,
        from_session: &SessionId,
        message_id: MessageId,
        now: TimestampMs,
    ) -> Result<RevokeOutcome, DomainError> {
        let Some(existing) = self.messages.get(&message_id) else {
            return Err(DomainError::UnknownMessage { message_id });
        };
        if existing.from_session != *from_session {
            return Err(DomainError::UnauthorizedSession {
                session_id: from_session.clone(),
            });
        }
        let status = existing
            .status
            .revoke(now)
            .map_err(|state| DomainError::MessageNotRevocable { message_id, state })?;

        let revoked = MessageRecord {
            status,
            ..existing.clone()
        };

        let messages = self
            .messages
            .iter()
            .map(|(id, msg)| {
                let updated = if *id == message_id {
                    revoked.clone()
                } else {
                    msg.clone()
                };
                (*id, updated)
            })
            .collect();

        Ok(RevokeOutcome {
            state: Self {
                sessions: self.sessions.clone(),
                session_secrets: self.session_secrets.clone(),
                messages,
                next_message_id: self.next_message_id,
            },
            message: revoked,
        })
    }

    /// Non-destructively retrieves conversation history strictly scoped to `query.caller_session`.
    ///
    /// Returns matching messages across all delivery states (`pending`, `delivered`, `revoked`)
    /// ordered deterministically by `id ASC`. When `query.since_id` is `Some(cursor)`, returns
    /// up to `query.effective_limit()` earliest matches with `id > cursor`. When `query.since_id`
    /// is `None`, returns up to `query.effective_limit()` most recent matches (still ordered `id ASC`).
    #[must_use]
    pub fn list_messages(&self, query: &MessageHistoryQuery) -> Vec<MessageRecord> {
        let limit = query.effective_limit();
        if limit == 0 {
            return Vec::new();
        }
        let normalized_thread = query.normalized_thread_id();
        match query.since_id {
            Some(cursor) => self
                .messages
                .range((
                    std::ops::Bound::Excluded(cursor),
                    std::ops::Bound::Unbounded,
                ))
                .map(|(_, msg)| msg)
                .filter(|msg| query.matches_scope_and_filters(msg, normalized_thread.as_deref()))
                .take(limit)
                .cloned()
                .collect(),
            None => {
                let mut recent: Vec<MessageRecord> = self
                    .messages
                    .values()
                    .rev()
                    .filter(|msg| {
                        query.matches_scope_and_filters(msg, normalized_thread.as_deref())
                    })
                    .take(limit)
                    .cloned()
                    .collect();
                recent.reverse();
                recent
            }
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
    use crate::core::model::{ClientVendor, DeliveryState, RegisterMode};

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
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec("secret-alpha"),
                has_active_listener: false,
                session_ttl_seconds: 60,
                static_identity: None,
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
            mode: RegisterMode::Listen,
            caller_already_bound: false,
            provided_secret: Some(sec("wrong-secret")),
            generated_secret: sec("new-secret"),
            has_active_listener: false,
            session_ttl_seconds: 60,
            static_identity: None,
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
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: Some(sec("secret-alpha")),
                generated_secret: sec("ignored-secret"),
                has_active_listener: false,
                session_ttl_seconds: 60,
                static_identity: None,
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
    fn expired_session_without_listener_can_be_reclaimed_and_rotates_secret() {
        let first = BrokerState::new()
            .register(RegisterInput {
                session_id: sid("alpha"),
                vendor: ClientVendor::Known(Harness::Antigravity),
                workspace: "/repo/old".to_owned(),
                description: Some("old session".to_owned()),
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec("secret-old"),
                has_active_listener: false,
                session_ttl_seconds: 60,
                static_identity: None,
                now: ts(1_000),
            })
            .unwrap();

        // At exact TTL boundary (last_seen_at + 60_000 = 61_000), session is still live -> rejected.
        let at_boundary = first.state.register(RegisterInput {
            session_id: sid("alpha"),
            vendor: ClientVendor::Known(Harness::Codex),
            workspace: "/repo/new".to_owned(),
            description: None,
            supports_claude_channel: false,
            mode: RegisterMode::OnDemand,
            caller_already_bound: false,
            provided_secret: None,
            generated_secret: sec("secret-new"),
            has_active_listener: false,
            session_ttl_seconds: 60,
            static_identity: None,
            now: ts(61_000),
        });
        assert!(matches!(
            at_boundary,
            Err(DomainError::UnauthorizedSession { .. })
        ));

        // Past TTL but with an active listener -> still rejected!
        let with_listener = first.state.register(RegisterInput {
            session_id: sid("alpha"),
            vendor: ClientVendor::Known(Harness::Codex),
            workspace: "/repo/new".to_owned(),
            description: None,
            supports_claude_channel: false,
            mode: RegisterMode::OnDemand,
            caller_already_bound: false,
            provided_secret: None,
            generated_secret: sec("secret-new"),
            has_active_listener: true,
            session_ttl_seconds: 60,
            static_identity: None,
            now: ts(100_000),
        });
        assert!(matches!(
            with_listener,
            Err(DomainError::UnauthorizedSession { .. })
        ));

        // Past TTL with no active listener -> reclaimed with fresh secret and updated metadata.
        let reclaimed = first
            .state
            .register(RegisterInput {
                session_id: sid("alpha"),
                vendor: ClientVendor::Known(Harness::Codex),
                workspace: "/repo/new".to_owned(),
                description: Some("reclaimed".to_owned()),
                supports_claude_channel: true,
                mode: RegisterMode::OnDemand,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec("secret-new"),
                has_active_listener: false,
                session_ttl_seconds: 60,
                static_identity: None,
                now: ts(61_001),
            })
            .unwrap();
        assert!(reclaimed.created);
        assert_eq!(reclaimed.session_secret, sec("secret-new"));
        assert_eq!(reclaimed.session.registered_at, ts(61_001));
        assert_eq!(reclaimed.session.last_seen_at, ts(61_001));
        assert_eq!(
            reclaimed.session.vendor,
            ClientVendor::Known(Harness::Codex)
        );
        assert_eq!(reclaimed.session.workspace, "/repo/new");
        assert_eq!(reclaimed.session.description.as_deref(), Some("reclaimed"));
        assert!(reclaimed.session.supports_claude_channel);
        assert_eq!(reclaimed.session.mode, RegisterMode::OnDemand);

        // Old secret is now rejected.
        assert!(
            !reclaimed
                .state
                .verify_session_secret(&sid("alpha"), &sec("secret-old"))
        );
        assert!(
            reclaimed
                .state
                .verify_session_secret(&sid("alpha"), &sec("secret-new"))
        );
        let stale_reconnect = reclaimed.state.register(RegisterInput {
            session_id: sid("alpha"),
            vendor: ClientVendor::Known(Harness::Antigravity),
            workspace: "/repo/old".to_owned(),
            description: None,
            supports_claude_channel: false,
            mode: RegisterMode::Listen,
            caller_already_bound: false,
            provided_secret: Some(sec("secret-old")),
            generated_secret: sec("secret-ignored"),
            has_active_listener: false,
            session_ttl_seconds: 60,
            static_identity: None,
            now: ts(62_000),
        });
        assert!(matches!(
            stale_reconnect,
            Err(DomainError::UnauthorizedSession { .. })
        ));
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
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec("s1"),
                has_active_listener: false,
                session_ttl_seconds: 3600,
                static_identity: None,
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
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec("s2"),
                has_active_listener: false,
                session_ttl_seconds: 3600,
                static_identity: None,
                now: ts(100),
            })
            .unwrap()
            .state;

        let state = state
            .send_message(SendMessageInput {
                from_session: sid("sender"),
                to_session: sid("receiver"),
                thread_id: Some("t1".to_owned()),
                idempotency_key: None,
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
                idempotency_key: None,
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
                .all(|m| m.status.state() == DeliveryState::Delivered)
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
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec("s3"),
                has_active_listener: false,
                session_ttl_seconds: 3600,
                static_identity: None,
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
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec("s4"),
                has_active_listener: false,
                session_ttl_seconds: 3600,
                static_identity: None,
                now: ts(50_000),
            })
            .unwrap()
            .state
            .send_message(SendMessageInput {
                from_session: sid("stale"),
                to_session: sid("active"),
                thread_id: None,
                idempotency_key: None,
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

    #[test]
    fn revoke_message_enforces_sender_auth_state_and_preserves_audit_row() {
        use crate::core::model::RecipientStatus;

        assert_eq!(
            RecipientStatus::classify(true, ts(1_000), ts(10_000_000), 60),
            RecipientStatus::Listening
        );
        assert_eq!(
            RecipientStatus::classify(false, ts(1_000), ts(61_000), 60),
            RecipientStatus::Idle
        );
        assert_eq!(
            RecipientStatus::classify(false, ts(1_000), ts(61_001), 60),
            RecipientStatus::Stale
        );

        let state = BrokerState::new()
            .register(RegisterInput {
                session_id: sid("sender"),
                vendor: ClientVendor::Known(Harness::Antigravity),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec("s1"),
                has_active_listener: false,
                session_ttl_seconds: 3600,
                static_identity: None,
                now: ts(100),
            })
            .unwrap()
            .state
            .register(RegisterInput {
                session_id: sid("receiver"),
                vendor: ClientVendor::Known(Harness::Codex),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec("s2"),
                has_active_listener: false,
                session_ttl_seconds: 3600,
                static_identity: None,
                now: ts(100),
            })
            .unwrap()
            .state;

        let first = state
            .send_message(SendMessageInput {
                from_session: sid("sender"),
                to_session: sid("receiver"),
                thread_id: None,
                idempotency_key: None,
                body: "to be revoked".to_owned(),
                metadata: BTreeMap::new(),
                now: ts(200),
            })
            .unwrap();
        let second = first
            .state
            .send_message(SendMessageInput {
                from_session: sid("sender"),
                to_session: sid("receiver"),
                thread_id: None,
                idempotency_key: None,
                body: "to be delivered".to_owned(),
                metadata: BTreeMap::new(),
                now: ts(201),
            })
            .unwrap();

        // Unknown message fails.
        assert_eq!(
            second
                .state
                .revoke_message(&sid("sender"), MessageId::new(999).unwrap(), ts(250)),
            Err(DomainError::UnknownMessage {
                message_id: MessageId::new(999).unwrap()
            })
        );

        // Non-sender cannot revoke.
        assert_eq!(
            second
                .state
                .revoke_message(&sid("receiver"), first.message.id, ts(250)),
            Err(DomainError::UnauthorizedSession {
                session_id: sid("receiver")
            })
        );

        // Sender revokes first message.
        let revoked = second
            .state
            .revoke_message(&sid("sender"), first.message.id, ts(260))
            .unwrap();
        assert_eq!(
            revoked.message.status,
            DeliveryStatus::Revoked { at: ts(260) }
        );
        assert_eq!(revoked.state.messages.len(), 2);

        // Double revoke is rejected as not revocable.
        assert_eq!(
            revoked
                .state
                .revoke_message(&sid("sender"), first.message.id, ts(261)),
            Err(DomainError::MessageNotRevocable {
                message_id: first.message.id,
                state: DeliveryState::Revoked
            })
        );

        // Unread count only counts pending messages.
        let peers = revoked.state.list_sessions(ts(270), 3600);
        let receiver = peers
            .iter()
            .find(|p| p.session_id == sid("receiver"))
            .unwrap();
        assert_eq!(receiver.unread_count, 1);

        // Drain delivers only the second message.
        let drained = revoked.state.drain_unread(&sid("receiver"), ts(300));
        assert_eq!(drained.delivered.len(), 1);
        assert_eq!(drained.delivered[0].id, second.message.id);

        // Already-delivered message cannot be revoked.
        assert_eq!(
            drained
                .state
                .revoke_message(&sid("sender"), second.message.id, ts(310)),
            Err(DomainError::MessageNotRevocable {
                message_id: second.message.id,
                state: DeliveryState::Delivered
            })
        );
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
                    mode: RegisterMode::Listen,
                    caller_already_bound: false,
                    provided_secret: None,
                    generated_secret: sec("pa"),
                    has_active_listener: false,
                    session_ttl_seconds: 3600,
                    static_identity: None,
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
                    mode: RegisterMode::Listen,
                    caller_already_bound: false,
                    provided_secret: None,
                    generated_secret: sec("pb"),
                    has_active_listener: false,
                    session_ttl_seconds: 3600,
                    static_identity: None,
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
                        idempotency_key: None,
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

    #[test]
    fn register_rejects_nix_store_workspace_paths() {
        let state = BrokerState::new();
        for raw in [
            "/nix/store",
            "/nix/store/abc123-claude-skill-demo-0.1.0/share/claude-skills",
            "  /nix/store/abc123-claude-skill-demo-0.1.0/share/claude-skills  ",
        ] {
            let err = state
                .register(RegisterInput {
                    session_id: sid("nix-peer"),
                    vendor: ClientVendor::Known(Harness::Antigravity),
                    workspace: raw.to_owned(),
                    description: None,
                    supports_claude_channel: false,
                    mode: RegisterMode::Listen,
                    caller_already_bound: false,
                    provided_secret: None,
                    generated_secret: sec("secret-nix"),
                    has_active_listener: false,
                    session_ttl_seconds: 60,
                    static_identity: None,
                    now: ts(1_000),
                })
                .unwrap_err();
            assert_eq!(
                err,
                DomainError::NixStoreWorkspace {
                    workspace: raw.trim().to_owned(),
                }
            );
        }

        let ok = state
            .register(RegisterInput {
                session_id: sid("ok-peer"),
                vendor: ClientVendor::Known(Harness::Antigravity),
                workspace: "/repo/nix-skills".to_owned(),
                description: None,
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec("secret-ok"),
                has_active_listener: false,
                session_ttl_seconds: 60,
                static_identity: None,
                now: ts(1_000),
            })
            .unwrap();
        assert_eq!(ok.session.workspace, "/repo/nix-skills");
    }

    #[test]
    fn cleanly_exited_session_is_hidden_and_reclaimable_while_preserving_unread_messages() {
        let initial = BrokerState::new()
            .register(RegisterInput {
                session_id: sid("sender"),
                vendor: ClientVendor::Known(Harness::Codex),
                workspace: "/repo/a".to_owned(),
                description: None,
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec("secret-sender"),
                has_active_listener: false,
                session_ttl_seconds: 3_600,
                static_identity: None,
                now: ts(1_000),
            })
            .unwrap()
            .state
            .register(RegisterInput {
                session_id: sid("worker"),
                vendor: ClientVendor::Known(Harness::Antigravity),
                workspace: "/repo/a".to_owned(),
                description: Some("before exit".to_owned()),
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec("secret-old"),
                has_active_listener: false,
                session_ttl_seconds: 3_600,
                static_identity: None,
                now: ts(1_000),
            })
            .unwrap()
            .state
            .send_message(SendMessageInput {
                from_session: sid("sender"),
                to_session: sid("worker"),
                thread_id: Some("t1".to_owned()),
                idempotency_key: None,
                body: "queued before exit".to_owned(),
                metadata: BTreeMap::new(),
                now: ts(1_200),
            })
            .unwrap()
            .state;

        // Mark worker cleanly exited; unknown session returns false.
        let (exited_state, missing_updated) =
            initial.mark_session_exited(&sid("does-not-exist"), ts(1_500));
        assert!(!missing_updated);
        let (exited_state, updated) = exited_state.mark_session_exited(&sid("worker"), ts(1_500));
        assert!(updated);
        assert_eq!(
            exited_state.sessions.get(&sid("worker")).unwrap().exited_at,
            Some(ts(1_500))
        );

        // Cleanly exited session is excluded from active list_sessions.
        let active_peers = exited_state.list_sessions(ts(1_600), 3_600);
        assert_eq!(active_peers.len(), 1);
        assert_eq!(active_peers[0].session_id, sid("sender"));

        // Messages sent during the restart window stay queued.
        let exited_with_new_msg = exited_state
            .send_message(SendMessageInput {
                from_session: sid("sender"),
                to_session: sid("worker"),
                thread_id: Some("t1".to_owned()),
                idempotency_key: None,
                body: "queued during relaunch".to_owned(),
                metadata: BTreeMap::new(),
                now: ts(1_700),
            })
            .unwrap()
            .state;

        // Even if marked exited, an active listener still blocks unauthorized hijack.
        let blocked = exited_with_new_msg.register(RegisterInput {
            session_id: sid("worker"),
            vendor: ClientVendor::Known(Harness::Codex),
            workspace: "/repo/hijack".to_owned(),
            description: None,
            supports_claude_channel: false,
            mode: RegisterMode::OnDemand,
            caller_already_bound: false,
            provided_secret: None,
            generated_secret: sec("secret-hijack"),
            has_active_listener: true,
            session_ttl_seconds: 3_600,
            static_identity: None,
            now: ts(1_800),
        });
        assert!(matches!(
            blocked,
            Err(DomainError::UnauthorizedSession { .. })
        ));

        // Immediate relaunch without the prior secret succeeds, rotates secret, clears exited_at.
        let reclaimed = exited_with_new_msg
            .register(RegisterInput {
                session_id: sid("worker"),
                vendor: ClientVendor::Known(Harness::Antigravity),
                workspace: "/repo/reclaimed".to_owned(),
                description: Some("after relaunch".to_owned()),
                supports_claude_channel: false,
                mode: RegisterMode::OnDemand,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec("secret-new"),
                has_active_listener: false,
                session_ttl_seconds: 3_600,
                static_identity: None,
                now: ts(1_900),
            })
            .unwrap();
        assert!(reclaimed.created);
        assert_eq!(reclaimed.session_secret, sec("secret-new"));
        assert_eq!(reclaimed.session.registered_at, ts(1_900));
        assert_eq!(reclaimed.session.last_seen_at, ts(1_900));
        assert_eq!(reclaimed.session.exited_at, None);
        assert_eq!(reclaimed.session.workspace, "/repo/reclaimed");
        assert_eq!(reclaimed.session.mode, RegisterMode::OnDemand);
        assert!(
            !reclaimed
                .state
                .verify_session_secret(&sid("worker"), &sec("secret-old"))
        );
        assert!(
            reclaimed
                .state
                .verify_session_secret(&sid("worker"), &sec("secret-new"))
        );

        // Reclaimed session is visible again with both queued messages intact in FIFO order.
        let peers_after = reclaimed.state.list_sessions(ts(2_000), 3_600);
        let worker_peer = peers_after
            .iter()
            .find(|p| p.session_id == sid("worker"))
            .unwrap();
        assert_eq!(worker_peer.unread_count, 2);

        let drained = reclaimed.state.drain_unread(&sid("worker"), ts(2_100));
        let bodies: Vec<&str> = drained.delivered.iter().map(|m| m.body.as_str()).collect();
        assert_eq!(bodies, vec!["queued before exit", "queued during relaunch"]);
    }

    #[test]
    fn send_message_deduplicates_matching_idempotency_key_and_rejects_conflicts() {
        use crate::core::model::IdempotencyKey;

        let key = IdempotencyKey::parse("req-001").unwrap();
        let state = BrokerState::new()
            .register(RegisterInput {
                session_id: sid("sender-a"),
                vendor: ClientVendor::Known(Harness::ClaudeCode),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec("sa"),
                has_active_listener: false,
                session_ttl_seconds: 3_600,
                static_identity: None,
                now: ts(100),
            })
            .unwrap()
            .state
            .register(RegisterInput {
                session_id: sid("sender-b"),
                vendor: ClientVendor::Known(Harness::Codex),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec("sb"),
                has_active_listener: false,
                session_ttl_seconds: 3_600,
                static_identity: None,
                now: ts(100),
            })
            .unwrap()
            .state
            .register(RegisterInput {
                session_id: sid("peer-1"),
                vendor: ClientVendor::Known(Harness::Antigravity),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec("p1"),
                has_active_listener: false,
                session_ttl_seconds: 3_600,
                static_identity: None,
                now: ts(100),
            })
            .unwrap()
            .state
            .register(RegisterInput {
                session_id: sid("peer-2"),
                vendor: ClientVendor::Known(Harness::OpenCode),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec("p2"),
                has_active_listener: false,
                session_ttl_seconds: 3_600,
                static_identity: None,
                now: ts(100),
            })
            .unwrap()
            .state;

        // First insert succeeds with deduplicated = false.
        let first = state
            .send_message(SendMessageInput {
                from_session: sid("sender-a"),
                to_session: sid("peer-1"),
                thread_id: Some("  thread-1  ".to_owned()),
                idempotency_key: Some(key.clone()),
                body: "hello once".to_owned(),
                metadata: BTreeMap::from([("k".to_owned(), "v".to_owned())]),
                now: ts(200),
            })
            .unwrap();
        assert!(!first.deduplicated);
        assert_eq!(first.message.idempotency_key.as_ref(), Some(&key));
        assert_eq!(first.state.messages.len(), 1);
        let next_id_after_first = first.state.next_message_id;

        // Exact retry (with untrimmed equivalent thread_id) returns original record with deduplicated = true.
        let retry = first
            .state
            .send_message(SendMessageInput {
                from_session: sid("sender-a"),
                to_session: sid("peer-1"),
                thread_id: Some("thread-1".to_owned()),
                idempotency_key: Some(key.clone()),
                body: "hello once".to_owned(),
                metadata: BTreeMap::new(),
                now: ts(300),
            })
            .unwrap();
        assert!(retry.deduplicated);
        assert_eq!(retry.message, first.message);
        assert_eq!(retry.state.messages.len(), 1);
        assert_eq!(retry.state.next_message_id, next_id_after_first);

        // Differing body, recipient, or thread returns IdempotencyConflict.
        for (to, thread, body) in [
            ("peer-2", Some("thread-1"), "hello once"),
            ("peer-1", Some("thread-2"), "hello once"),
            ("peer-1", None, "hello once"),
            ("peer-1", Some("thread-1"), "different body"),
        ] {
            let err = retry
                .state
                .send_message(SendMessageInput {
                    from_session: sid("sender-a"),
                    to_session: sid(to),
                    thread_id: thread.map(ToOwned::to_owned),
                    idempotency_key: Some(key.clone()),
                    body: body.to_owned(),
                    metadata: BTreeMap::new(),
                    now: ts(400),
                })
                .unwrap_err();
            assert_eq!(
                err,
                DomainError::IdempotencyConflict {
                    idempotency_key: key.clone(),
                    existing_message_id: first.message.id,
                }
            );
        }

        // Different sender is isolated and can reuse the same key for a different payload.
        let other_sender = retry
            .state
            .send_message(SendMessageInput {
                from_session: sid("sender-b"),
                to_session: sid("peer-2"),
                thread_id: None,
                idempotency_key: Some(key.clone()),
                body: "other sender payload".to_owned(),
                metadata: BTreeMap::new(),
                now: ts(500),
            })
            .unwrap();
        assert!(!other_sender.deduplicated);
        assert_ne!(other_sender.message.id, first.message.id);
        assert_eq!(other_sender.state.messages.len(), 2);
    }

    #[test]
    fn list_messages_enforces_caller_scope_filters_pagination_and_non_destructive_reads() {
        let mut state = BrokerState::new();
        for name in ["hank", "agnes", "bystander"] {
            state = state
                .register(RegisterInput {
                    session_id: sid(name),
                    vendor: ClientVendor::Known(Harness::ClaudeCode),
                    workspace: "/repo".to_owned(),
                    description: None,
                    supports_claude_channel: false,
                    mode: RegisterMode::Listen,
                    caller_already_bound: false,
                    provided_secret: None,
                    generated_secret: sec(&format!("sec-{name}")),
                    has_active_listener: false,
                    session_ttl_seconds: 3_600,
                    static_identity: None,
                    now: ts(100),
                })
                .unwrap()
                .state;
        }

        let send = |state: BrokerState,
                    from: &str,
                    to: &str,
                    thread: Option<&str>,
                    body: &str,
                    at: i64| {
            state
                .send_message(SendMessageInput {
                    from_session: sid(from),
                    to_session: sid(to),
                    thread_id: thread.map(ToOwned::to_owned),
                    idempotency_key: None,
                    body: body.to_owned(),
                    metadata: BTreeMap::new(),
                    now: ts(at),
                })
                .unwrap()
        };

        let m1 = send(state, "hank", "agnes", Some("Deploy"), "h->a 1", 200);
        let m2 = send(m1.state, "agnes", "hank", Some("Deploy"), "a->h 2", 201);
        let m3 = send(
            m2.state,
            "agnes",
            "bystander",
            Some("Deploy"),
            "a->b 3",
            202,
        );
        let m4 = send(m3.state, "hank", "bystander", Some("Other"), "h->b 4", 203);
        let m5 = send(m4.state, "hank", "hank", None, "self 5", 204);
        let m6 = send(m5.state, "agnes", "hank", Some("Deploy"), "a->h 6", 205);

        // Deliver m2 and m6 to hank, revoke m4 from hank, leave m1 pending.
        let drained = m6.state.drain_unread(&sid("hank"), ts(300));
        let revoked = drained
            .state
            .revoke_message(&sid("hank"), m4.message.id, ts(301))
            .unwrap();
        let state = revoked.state;

        // 1. Unfiltered hank query includes all messages involving hank in id ASC, excludes a->b.
        let all_hank = state.list_messages(&MessageHistoryQuery::new(sid("hank")));
        let all_bodies: Vec<&str> = all_hank.iter().map(|m| m.body.as_str()).collect();
        assert_eq!(
            all_bodies,
            vec!["h->a 1", "a->h 2", "h->b 4", "self 5", "a->h 6"]
        );
        assert_eq!(all_hank[0].status, DeliveryStatus::Pending);
        assert_eq!(
            all_hank[1].status,
            DeliveryStatus::Delivered { at: ts(300) }
        );
        assert_eq!(all_hank[2].status, DeliveryStatus::Revoked { at: ts(301) });

        // 2. Peer filter matches both directions between hank and agnes only.
        let hank_agnes = state.list_messages(&MessageHistoryQuery {
            peer: Some(sid("agnes")),
            ..MessageHistoryQuery::new(sid("hank"))
        });
        assert_eq!(
            hank_agnes
                .iter()
                .map(|m| m.body.as_str())
                .collect::<Vec<_>>(),
            vec!["h->a 1", "a->h 2", "a->h 6"]
        );

        // 3. Peer == caller matches self-messages only.
        let self_only = state.list_messages(&MessageHistoryQuery {
            peer: Some(sid("hank")),
            ..MessageHistoryQuery::new(sid("hank"))
        });
        assert_eq!(
            self_only
                .iter()
                .map(|m| m.body.as_str())
                .collect::<Vec<_>>(),
            vec!["self 5"]
        );

        // 4. Thread filter trims whitespace and collapses blank strings to unfiltered (including NULL threads).
        let deploy_only = state.list_messages(&MessageHistoryQuery {
            thread_id: Some("  Deploy  ".to_owned()),
            ..MessageHistoryQuery::new(sid("hank"))
        });
        assert_eq!(
            deploy_only
                .iter()
                .map(|m| m.body.as_str())
                .collect::<Vec<_>>(),
            vec!["h->a 1", "a->h 2", "a->h 6"]
        );
        let blank_thread = state.list_messages(&MessageHistoryQuery {
            thread_id: Some("   ".to_owned()),
            ..MessageHistoryQuery::new(sid("hank"))
        });
        assert_eq!(
            blank_thread
                .iter()
                .map(|m| m.body.as_str())
                .collect::<Vec<_>>(),
            vec!["h->a 1", "a->h 2", "h->b 4", "self 5", "a->h 6"]
        );

        // 5. since_id=None with small limit returns the latest N messages ordered id ASC.
        let latest_two = state.list_messages(&MessageHistoryQuery {
            limit: 2,
            ..MessageHistoryQuery::new(sid("hank"))
        });
        assert_eq!(
            latest_two
                .iter()
                .map(|m| m.body.as_str())
                .collect::<Vec<_>>(),
            vec!["self 5", "a->h 6"]
        );

        // 6. since_id=Some(cursor) paginates forward deterministically by id ASC.
        let page1 = state.list_messages(&MessageHistoryQuery {
            since_id: Some(m1.message.id),
            limit: 2,
            ..MessageHistoryQuery::new(sid("hank"))
        });
        assert_eq!(
            page1.iter().map(|m| m.body.as_str()).collect::<Vec<_>>(),
            vec!["a->h 2", "h->b 4"]
        );
        let page2 = state.list_messages(&MessageHistoryQuery {
            since_id: Some(page1.last().unwrap().id),
            limit: 2,
            ..MessageHistoryQuery::new(sid("hank"))
        });
        assert_eq!(
            page2.iter().map(|m| m.body.as_str()).collect::<Vec<_>>(),
            vec!["self 5", "a->h 6"]
        );

        // 7. Third-party caller cannot see hank <-> agnes messages.
        let bystander_agnes = state.list_messages(&MessageHistoryQuery {
            peer: Some(sid("agnes")),
            ..MessageHistoryQuery::new(sid("bystander"))
        });
        assert_eq!(
            bystander_agnes
                .iter()
                .map(|m| m.body.as_str())
                .collect::<Vec<_>>(),
            vec!["a->b 3"]
        );

        // 8. limit == 0 returns empty.
        assert!(
            state
                .list_messages(&MessageHistoryQuery {
                    limit: 0,
                    ..MessageHistoryQuery::new(sid("hank"))
                })
                .is_empty()
        );
    }
}
