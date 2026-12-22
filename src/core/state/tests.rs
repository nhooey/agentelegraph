#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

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
            conversation_id: None,
            metadata: BTreeMap::new(),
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
        conversation_id: None,
        metadata: BTreeMap::new(),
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
            conversation_id: None,
            metadata: BTreeMap::new(),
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
            conversation_id: None,
            metadata: BTreeMap::new(),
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
        conversation_id: None,
        metadata: BTreeMap::new(),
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
        conversation_id: None,
        metadata: BTreeMap::new(),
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
            conversation_id: None,
            metadata: BTreeMap::new(),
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
        conversation_id: None,
        metadata: BTreeMap::new(),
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
            conversation_id: None,
            metadata: BTreeMap::new(),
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
            conversation_id: None,
            metadata: BTreeMap::new(),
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
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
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
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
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

    let drained = state.drain_unread(&sid("receiver"), ts(300), RedeliveryPolicy::DISABLED);
    let bodies: Vec<&str> = drained.delivered.iter().map(|m| m.body.as_str()).collect();
    assert_eq!(bodies, vec!["first", "second"]);
    assert!(
        drained
            .delivered
            .iter()
            .all(|m| m.status.state() == DeliveryState::Delivered)
    );

    let drained_again =
        drained
            .state
            .drain_unread(&sid("receiver"), ts(301), RedeliveryPolicy::DISABLED);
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
            conversation_id: None,
            metadata: BTreeMap::new(),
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
            conversation_id: None,
            metadata: BTreeMap::new(),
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
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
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
            conversation_id: None,
            metadata: BTreeMap::new(),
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
            conversation_id: None,
            metadata: BTreeMap::new(),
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
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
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
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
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
    let drained = revoked
        .state
        .drain_unread(&sid("receiver"), ts(300), RedeliveryPolicy::DISABLED);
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
                conversation_id: None,
            metadata: BTreeMap::new(),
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
                conversation_id: None,
            metadata: BTreeMap::new(),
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
                    require_ack: false,
                    ack_timeout_seconds: None,
                    unread_alert_at: None,
                    now: ts(10 + i64::try_from(idx).unwrap()),
                })
                .unwrap()
                .state;
        }

        let drained = state.drain_unread(&sid("b"), ts(1_000), RedeliveryPolicy::DISABLED);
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
                conversation_id: None,
                metadata: BTreeMap::new(),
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
            conversation_id: None,
            metadata: BTreeMap::new(),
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
            conversation_id: None,
            metadata: BTreeMap::new(),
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
            conversation_id: None,
            metadata: BTreeMap::new(),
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
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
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
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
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
        conversation_id: None,
        metadata: BTreeMap::new(),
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
            conversation_id: None,
            metadata: BTreeMap::new(),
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

    let drained =
        reclaimed
            .state
            .drain_unread(&sid("worker"), ts(2_100), RedeliveryPolicy::DISABLED);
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
            conversation_id: None,
            metadata: BTreeMap::new(),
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
            conversation_id: None,
            metadata: BTreeMap::new(),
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
            conversation_id: None,
            metadata: BTreeMap::new(),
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
            conversation_id: None,
            metadata: BTreeMap::new(),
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
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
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
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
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
                require_ack: false,
                ack_timeout_seconds: None,
                unread_alert_at: None,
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
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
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
                conversation_id: None,
                metadata: BTreeMap::new(),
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

    let send =
        |state: BrokerState, from: &str, to: &str, thread: Option<&str>, body: &str, at: i64| {
            state
                .send_message(SendMessageInput {
                    from_session: sid(from),
                    to_session: sid(to),
                    thread_id: thread.map(ToOwned::to_owned),
                    idempotency_key: None,
                    body: body.to_owned(),
                    metadata: BTreeMap::new(),
                    require_ack: false,
                    ack_timeout_seconds: None,
                    unread_alert_at: None,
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
    let drained = m6
        .state
        .drain_unread(&sid("hank"), ts(300), RedeliveryPolicy::DISABLED);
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

#[test]
fn ack_message_and_get_message_enforce_transitions_auth_and_preserve_delivery_state() {
    use crate::core::model::{AckMessageInput, AckState, AckStatus, MAX_ACK_NOTE_BYTES};

    let mut state = BrokerState::new();
    for (name, secret) in [("hank", "sec-h"), ("agnes", "sec-a"), ("eve", "sec-e")] {
        state = state
            .register(RegisterInput {
                session_id: sid(name),
                vendor: ClientVendor::Known(Harness::Codex),
                workspace: "/repo".to_owned(),
                description: None,
                conversation_id: None,
                metadata: BTreeMap::new(),
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec(secret),
                has_active_listener: false,
                session_ttl_seconds: 3_600,
                static_identity: None,
                now: ts(100),
            })
            .unwrap()
            .state;
    }

    let m1 = state
        .send_message(SendMessageInput {
            from_session: sid("hank"),
            to_session: sid("agnes"),
            thread_id: Some("Deploy".to_owned()),
            idempotency_key: None,
            body: "deploy v1".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(200),
        })
        .unwrap();
    let m2 = m1
        .state
        .send_message(SendMessageInput {
            from_session: sid("hank"),
            to_session: sid("agnes"),
            thread_id: Some("Deploy".to_owned()),
            idempotency_key: None,
            body: "run smoke".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(201),
        })
        .unwrap();
    let m3 = m2
        .state
        .send_message(SendMessageInput {
            from_session: sid("hank"),
            to_session: sid("agnes"),
            thread_id: None,
            idempotency_key: None,
            body: "withdraw me".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(202),
        })
        .unwrap();

    // Revoke m3 before draining so m3 stays revoked and m1/m2 get delivered.
    let state = m3
        .state
        .revoke_message(&sid("hank"), m3.message.id, ts(210))
        .unwrap()
        .state;
    let state = state
        .drain_unread(&sid("agnes"), ts(220), RedeliveryPolicy::DISABLED)
        .state;

    // 1. Unknown message returns UnknownMessage for both ack and get.
    let missing_id = MessageId::new(999).unwrap();
    assert_eq!(
        state.get_message(&sid("hank"), missing_id),
        Err(DomainError::UnknownMessage {
            message_id: missing_id
        })
    );
    assert_eq!(
        state.ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: missing_id,
            status: AckStatus::Accepted,
            note: None,
            now: ts(225),
        }),
        Err(DomainError::UnknownMessage {
            message_id: missing_id
        })
    );

    // 2. get_message permits sender and recipient, rejects third-party eve.
    assert_eq!(
        state
            .get_message(&sid("hank"), m1.message.id)
            .unwrap()
            .ack_state,
        AckState::Unacked
    );
    assert_eq!(
        state
            .get_message(&sid("agnes"), m1.message.id)
            .unwrap()
            .ack_state,
        AckState::Unacked
    );
    assert_eq!(
        state.get_message(&sid("eve"), m1.message.id),
        Err(DomainError::UnauthorizedSession {
            session_id: sid("eve")
        })
    );

    // 3. Sender and third party cannot ack; returns UnauthorizedAck.
    for caller in ["hank", "eve"] {
        assert_eq!(
            state.ack_message(AckMessageInput {
                caller_session: sid(caller),
                message_id: m1.message.id,
                status: AckStatus::Accepted,
                note: None,
                now: ts(230),
            }),
            Err(DomainError::UnauthorizedAck {
                message_id: m1.message.id,
                session_id: sid(caller),
            })
        );
    }

    // 4. Oversized ack_note (> 500 UTF-8 bytes) fails with InvalidAckNote.
    assert!(matches!(
        state.ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: m1.message.id,
            status: AckStatus::Accepted,
            note: Some("x".repeat(MAX_ACK_NOTE_BYTES + 1)),
            now: ts(231),
        }),
        Err(DomainError::InvalidAckNote { .. })
    ));

    // 5. Revoked message rejects ack with InvalidAckTransition.
    assert_eq!(
        state.ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: m3.message.id,
            status: AckStatus::Accepted,
            note: None,
            now: ts(232),
        }),
        Err(DomainError::InvalidAckTransition {
            message_id: m3.message.id,
            delivery_state: DeliveryState::Revoked,
            current: AckState::Unacked,
            requested: AckStatus::Accepted,
        })
    );

    // 6. Walk m1 through accepted -> started -> finished while DeliveryStatus stays Delivered.
    let accepted = state
        .ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: m1.message.id,
            status: AckStatus::Accepted,
            note: Some("  queued  ".to_owned()),
            now: ts(240),
        })
        .unwrap();
    assert_eq!(accepted.message.ack_state, AckState::Accepted);
    assert_eq!(accepted.message.ack_updated_at_ms, Some(ts(240)));
    assert_eq!(accepted.message.ack_note.as_deref(), Some("queued"));
    assert_eq!(
        accepted.message.status,
        DeliveryStatus::Delivered { at: ts(220) }
    );

    // Idempotent accepted -> accepted heartbeat updates timestamp and note cleanly.
    let accepted_heartbeat = accepted
        .state
        .ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: m1.message.id,
            status: AckStatus::Accepted,
            note: Some("still queued".to_owned()),
            now: ts(241),
        })
        .unwrap();
    assert_eq!(accepted_heartbeat.message.ack_state, AckState::Accepted);
    assert_eq!(accepted_heartbeat.message.ack_updated_at_ms, Some(ts(241)));
    assert_eq!(
        accepted_heartbeat.message.ack_note.as_deref(),
        Some("still queued")
    );

    let started = accepted_heartbeat
        .state
        .ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: m1.message.id,
            status: AckStatus::Started,
            note: Some("   ".to_owned()),
            now: ts(250),
        })
        .unwrap();
    assert_eq!(started.message.ack_state, AckState::Started);
    assert_eq!(started.message.ack_updated_at_ms, Some(ts(250)));
    assert_eq!(started.message.ack_note, None);

    // Idempotent started -> started heartbeat updates timestamp cleanly.
    let started_heartbeat = started
        .state
        .ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: m1.message.id,
            status: AckStatus::Started,
            note: Some("50% done".to_owned()),
            now: ts(255),
        })
        .unwrap();
    assert_eq!(started_heartbeat.message.ack_state, AckState::Started);
    assert_eq!(started_heartbeat.message.ack_updated_at_ms, Some(ts(255)));
    assert_eq!(
        started_heartbeat.message.ack_note.as_deref(),
        Some("50% done")
    );

    // Backward started -> accepted rejected.
    assert_eq!(
        started.state.ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: m1.message.id,
            status: AckStatus::Accepted,
            note: None,
            now: ts(255),
        }),
        Err(DomainError::InvalidAckTransition {
            message_id: m1.message.id,
            delivery_state: DeliveryState::Delivered,
            current: AckState::Started,
            requested: AckStatus::Accepted,
        })
    );

    let finished = started
        .state
        .ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: m1.message.id,
            status: AckStatus::Finished,
            note: Some("deployed cleanly".to_owned()),
            now: ts(260),
        })
        .unwrap();
    assert_eq!(finished.message.ack_state, AckState::Finished);
    assert_eq!(finished.message.ack_updated_at_ms, Some(ts(260)));
    assert_eq!(
        finished.message.ack_note.as_deref(),
        Some("deployed cleanly")
    );

    // Terminal finished rejects every further transition.
    for next in [
        AckStatus::Accepted,
        AckStatus::Started,
        AckStatus::Finished,
        AckStatus::Failed,
    ] {
        assert_eq!(
            finished.state.ack_message(AckMessageInput {
                caller_session: sid("agnes"),
                message_id: m1.message.id,
                status: next,
                note: None,
                now: ts(265),
            }),
            Err(DomainError::InvalidAckTransition {
                message_id: m1.message.id,
                delivery_state: DeliveryState::Delivered,
                current: AckState::Finished,
                requested: next,
            })
        );
    }

    // 7. Direct unacked -> failed with note is valid and terminal.
    let failed = finished
        .state
        .ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: m2.message.id,
            status: AckStatus::Failed,
            note: Some("smoke test failed".to_owned()),
            now: ts(270),
        })
        .unwrap();
    assert_eq!(failed.message.ack_state, AckState::Failed);
    assert_eq!(
        failed.message.ack_note.as_deref(),
        Some("smoke test failed")
    );
    assert!(matches!(
        failed.state.ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: m2.message.id,
            status: AckStatus::Finished,
            note: None,
            now: ts(275),
        }),
        Err(DomainError::InvalidAckTransition {
            current: AckState::Failed,
            requested: AckStatus::Finished,
            ..
        })
    ));
}

#[test]
fn state_ack_lease_expiry_and_bounded_redelivery_lifecycle() {
    let mut state = BrokerState::new();
    for (id, secret) in [("hank", "sec-h"), ("agnes", "sec-a")] {
        state = state
            .register(RegisterInput {
                session_id: sid(id),
                vendor: ClientVendor::Known(Harness::Codex),
                workspace: "/repo".to_owned(),
                description: None,
                conversation_id: None,
                metadata: BTreeMap::new(),
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec(secret),
                has_active_listener: false,
                session_ttl_seconds: 3_600,
                static_identity: None,
                now: ts(1_000),
            })
            .unwrap()
            .state;
    }

    let sent = state
        .send_message(SendMessageInput {
            from_session: sid("hank"),
            to_session: sid("agnes"),
            thread_id: Some("Lease".to_owned()),
            idempotency_key: None,
            body: "do work".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: true,
            ack_timeout_seconds: Some(10),
            unread_alert_at: None,
            now: ts(2_000),
        })
        .unwrap();
    assert_eq!(sent.message.delivery_attempts, 0);
    assert_eq!(sent.message.ack_deadline_at_ms, None);

    // Attempt 1 sets ack_deadline_at_ms = 3_000 + 10_000 = 13_000.
    let d1 = sent
        .state
        .drain_unread(&sid("agnes"), ts(3_000), RedeliveryPolicy::DISABLED);
    assert_eq!(d1.delivered.len(), 1);
    assert_eq!(d1.delivered[0].delivery_attempts, 1);
    assert_eq!(d1.delivered[0].ack_deadline_at_ms, Some(ts(13_000)));

    // Disabled policy does not redeliver after expiry.
    let d_disabled = d1
        .state
        .drain_unread(&sid("agnes"), ts(15_000), RedeliveryPolicy::DISABLED);
    assert!(d_disabled.delivered.is_empty());

    // Enabled policy (max 2 attempts) redelivers once and then stops cleanly.
    let d2 = d_disabled
        .state
        .drain_unread(&sid("agnes"), ts(15_000), RedeliveryPolicy::enabled(2));
    assert_eq!(d2.delivered.len(), 1);
    assert_eq!(d2.delivered[0].delivery_attempts, 2);
    assert_eq!(d2.delivered[0].ack_deadline_at_ms, Some(ts(25_000)));

    let d3 = d2
        .state
        .drain_unread(&sid("agnes"), ts(30_000), RedeliveryPolicy::enabled(2));
    assert!(d3.delivered.is_empty());
    let final_msg = d3.state.get_message(&sid("hank"), sent.message.id).unwrap();
    assert_eq!(final_msg.delivery_attempts, 2);
    assert!(final_msg.is_ack_expired(ts(30_000)));
}

#[test]
fn state_activity_snapshot_projects_conversations_and_waiting_requests() {
    use crate::core::model::{AckStatus, ActivityQuery, DeliveryState, RecipientStatus};

    let mut state = BrokerState::new();
    for (id, secret, seen) in [
        ("hank", "sec-h", 1_000),
        ("agnes", "sec-a", 1_000),
        ("ops", "sec-o", 1_000),
    ] {
        state = state
            .register(RegisterInput {
                session_id: sid(id),
                vendor: ClientVendor::Known(Harness::Codex),
                workspace: "/repo".to_owned(),
                description: None,
                conversation_id: None,
                metadata: BTreeMap::new(),
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: sec(secret),
                has_active_listener: false,
                session_ttl_seconds: 3_600,
                static_identity: None,
                now: ts(seen),
            })
            .unwrap()
            .state;
    }

    // 1. Replied thread: hank -> agnes ("Deploy") at t=2_000, drained at 2_500, replied by agnes -> hank at 3_000, drained at 3_500, reply acked finished at 3_600.
    let m1 = state
        .send_message(SendMessageInput {
            from_session: sid("hank"),
            to_session: sid("agnes"),
            thread_id: Some("Deploy".to_owned()),
            idempotency_key: None,
            body: "SECRET_BODY_M1".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(2_000),
        })
        .unwrap();
    let d1 = m1
        .state
        .drain_unread(&sid("agnes"), ts(2_500), RedeliveryPolicy::DISABLED);
    let m2 = d1
        .state
        .send_message(SendMessageInput {
            from_session: sid("agnes"),
            to_session: sid("hank"),
            thread_id: Some("Deploy".to_owned()),
            idempotency_key: None,
            body: "SECRET_BODY_M2".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(3_000),
        })
        .unwrap();
    let d2 = m2
        .state
        .drain_unread(&sid("hank"), ts(3_500), RedeliveryPolicy::DISABLED);
    let ack_m2 = d2
        .state
        .ack_message(AckMessageInput {
            caller_session: sid("hank"),
            message_id: m2.message.id,
            status: AckStatus::Finished,
            note: None,
            now: ts(3_600),
        })
        .unwrap();

    // 2. Unreplied threaded request whose only reverse message was revoked (revoked reply does NOT clear waiting!).
    let m3 = ack_m2
        .state
        .send_message(SendMessageInput {
            from_session: sid("agnes"),
            to_session: sid("ops"),
            thread_id: Some("Incident".to_owned()),
            idempotency_key: None,
            body: "SECRET_BODY_M3".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(10_000),
        })
        .unwrap();
    let d3 = m3
        .state
        .drain_unread(&sid("ops"), ts(11_000), RedeliveryPolicy::DISABLED);
    let m4_revoked_reply = d3
        .state
        .send_message(SendMessageInput {
            from_session: sid("ops"),
            to_session: sid("agnes"),
            thread_id: Some("Incident".to_owned()),
            idempotency_key: None,
            body: "SECRET_BODY_M4".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(12_000),
        })
        .unwrap();
    let r4 = m4_revoked_reply
        .state
        .revoke_message(&sid("ops"), m4_revoked_reply.message.id, ts(12_500))
        .unwrap();

    // 3. Delivered require_ack message whose lease expires at 20_000 + 30_000 = 50_000.
    let m5_expired = r4
        .state
        .send_message(SendMessageInput {
            from_session: sid("hank"),
            to_session: sid("agnes"),
            thread_id: Some("CrashCheck".to_owned()),
            idempotency_key: None,
            body: "SECRET_BODY_M5".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: true,
            ack_timeout_seconds: Some(30),
            unread_alert_at: None,
            now: ts(19_000),
        })
        .unwrap();
    let d5 = m5_expired
        .state
        .drain_unread(&sid("agnes"), ts(20_000), RedeliveryPolicy::DISABLED);

    // 4. Pending unthreaded message (waiting) + delivered unthreaded message (not waiting).
    let m6_delivered_unthreaded = d5
        .state
        .send_message(SendMessageInput {
            from_session: sid("ops"),
            to_session: sid("hank"),
            thread_id: None,
            idempotency_key: None,
            body: "SECRET_BODY_M6".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(30_000),
        })
        .unwrap();
    let d6 = m6_delivered_unthreaded.state.drain_unread(
        &sid("hank"),
        ts(31_000),
        RedeliveryPolicy::DISABLED,
    );
    let m7_pending = d6
        .state
        .send_message(SendMessageInput {
            from_session: sid("ops"),
            to_session: sid("hank"),
            thread_id: None,
            idempotency_key: None,
            body: "SECRET_BODY_M7".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(45_000),
        })
        .unwrap();

    // Mark agnes cleanly exited so storage-level recipient status for agnes is Stale.
    let (state, exited) = m7_pending
        .state
        .mark_session_exited(&sid("agnes"), ts(55_000));
    assert!(exited);

    // Snapshot at t = 60_000 with 60s window and 60s TTL.
    let snap = state.activity_snapshot(
        &ActivityQuery {
            window_seconds: 60,
            waiting_only: false,
            limit: 50,
        },
        ts(60_000),
        60,
    );
    assert_eq!(snap.generated_at, ts(60_000));
    assert_eq!(snap.window_seconds, 60);
    assert!(!snap.waiting_only);

    // ops -> hank (None) grouped 2 messages (m6 delivered, m7 pending), latest status pending at 45_000.
    let ops_hank = snap
        .conversations
        .iter()
        .find(|c| {
            c.from_session == sid("ops") && c.to_session == sid("hank") && c.thread_id.is_none()
        })
        .unwrap();
    assert_eq!(ops_hank.message_count, 2);
    assert_eq!(ops_hank.latest_status, DeliveryState::Pending);
    assert_eq!(ops_hank.last_activity_at, ts(45_000));
    assert_eq!(ops_hank.idle_ms, 15_000);

    // Waiting requests ordered longest-waiting first: m3 (50s), m5 (41s, ack_expired=true, Stale), m7 (15s, Idle).
    // Excluded: m1 (replied by m2), m2 (terminal Finished), m4 (Revoked), m6 (delivered unthreaded).
    let waiting_ids: Vec<i64> = snap
        .waiting_requests
        .iter()
        .map(|w| w.message_id.as_i64())
        .collect();
    assert_eq!(
        waiting_ids,
        vec![
            m3.message.id.as_i64(),
            m5_expired.message.id.as_i64(),
            m7_pending.message.id.as_i64()
        ]
    );
    assert_eq!(snap.waiting_requests[0].waiting_ms, 50_000);
    assert!(!snap.waiting_requests[0].ack_expired);
    assert_eq!(
        snap.waiting_requests[0].recipient_status,
        RecipientStatus::Idle
    );

    assert_eq!(snap.waiting_requests[1].waiting_ms, 41_000);
    assert!(snap.waiting_requests[1].ack_expired);
    assert_eq!(snap.waiting_requests[1].delivery_attempts, 1);
    assert_eq!(
        snap.waiting_requests[1].recipient_status,
        RecipientStatus::Stale
    );

    assert_eq!(snap.waiting_requests[2].waiting_ms, 15_000);
    assert_eq!(
        snap.waiting_requests[2].delivery_state,
        DeliveryState::Pending
    );
    assert_eq!(
        snap.waiting_requests[2].recipient_status,
        RecipientStatus::Idle
    );

    // waiting_only: true omits conversations while preserving waiting_requests.
    let waiting_only = state.activity_snapshot(
        &ActivityQuery {
            window_seconds: 60,
            waiting_only: true,
            limit: 50,
        },
        ts(60_000),
        60,
    );
    assert!(waiting_only.waiting_only);
    assert!(waiting_only.conversations.is_empty());
    assert_eq!(waiting_only.waiting_requests, snap.waiting_requests);

    // Narrow window excludes older conversations, while limit: 0 returns empty sections.
    let narrow = state.activity_snapshot(
        &ActivityQuery {
            window_seconds: 20,
            waiting_only: false,
            limit: 50,
        },
        ts(60_000),
        60,
    );
    assert_eq!(narrow.conversations.len(), 1);
    assert_eq!(narrow.conversations[0].from_session, sid("ops"));

    let zero_limit = state.activity_snapshot(
        &ActivityQuery {
            window_seconds: 60,
            waiting_only: false,
            limit: 0,
        },
        ts(60_000),
        60,
    );
    assert!(zero_limit.conversations.is_empty());
    assert!(zero_limit.waiting_requests.is_empty());

    // Zero message-body leakage in serialized snapshot JSON.
    let json = serde_json::to_string(&snap).unwrap();
    assert!(!json.contains("SECRET_BODY_"));
}
