use tokio_util::sync::CancellationToken;

use crate::broker::{BrokerError, BrokerService};
use crate::config::SessionsConfig;
use crate::core::{
    ClientVendor, DomainError, Harness, RegisterInput, RegisterMode, SessionId, SessionSecret,
    TimestampMs,
};
use crate::protocol::mcp::{RegisterParams, SendMessageParams, WaitForMessageParams};
use crate::storage::{BrokerStore, InMemoryStore, StorageError};

use super::{shipped_display_format, test_broker};

#[tokio::test]
async fn register_reserves_broker_system_session_id_and_allows_agentelegraph_session_id() {
    let parsed_system = SessionId::parse(crate::core::BROKER_SYSTEM_SESSION_ID).unwrap();
    assert_eq!(parsed_system.as_str(), "_broker");

    let broker = test_broker();
    let err = broker
        .register(
            RegisterParams {
                session_id: Some("_broker".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        BrokerError::Domain(DomainError::InvalidSessionId { ref reason })
            if reason.contains("\"_broker\"")
    ));

    let ok = broker
        .register(
            RegisterParams {
                session_id: Some("agentelegraph".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    assert_eq!(ok.session.session_id.as_str(), "agentelegraph");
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
                mode: Some(RegisterMode::Listen),
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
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
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;

    for body in ["first missed note", "second missed note"] {
        broker
            .send_message(
                SendMessageParams {
                    to_session: Some("claude-reconnect".to_owned()),
                    body: body.to_owned(),
                    ..SendMessageParams::default()
                },
                Some(&sender.session.binding()),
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
                mode: Some(RegisterMode::Listen),
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    assert!(!reconnected.created);
    assert_eq!(reconnected.unread_count, 2);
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
            conversation_id: None,
            metadata: std::collections::BTreeMap::new(),
            supports_claude_channel: false,
            mode: RegisterMode::Listen,
            caller_already_bound: false,
            provided_secret: None,
            generated_secret: old_secret.clone(),
            has_active_listener: false,
            session_ttl_seconds: 60,
            static_identity: None,
            now: TimestampMs::new(1_000).unwrap(),
        })
        .unwrap();

    let broker = BrokerService::new(
        Box::new(store),
        SessionsConfig {
            ttl_seconds: 60,
            max_wait_seconds: 0,
            identities: std::collections::BTreeMap::new(),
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
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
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
                include_recent_messages: None,
                ..RegisterParams::default()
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
                include_recent_messages: None,
                ..RegisterParams::default()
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
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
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
            conversation_id: None,
            metadata: std::collections::BTreeMap::new(),
            supports_claude_channel: false,
            mode: RegisterMode::Listen,
            caller_already_bound: false,
            provided_secret: None,
            generated_secret: old_secret.clone(),
            has_active_listener: false,
            session_ttl_seconds: 60,
            static_identity: None,
            now: TimestampMs::new(1_000).unwrap(),
        })
        .unwrap();

    let broker = BrokerService::new(
        Box::new(store),
        SessionsConfig {
            ttl_seconds: 60,
            max_wait_seconds: 0,
            identities: std::collections::BTreeMap::new(),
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
    assert!(resp.data.timed_out);
    let new_secret = resp
        .data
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

#[tokio::test(start_paused = true)]
async fn clean_exit_via_cancel_and_mcp_delete_reclaims_immediately_without_allowing_live_hijack() {
    use crate::protocol::mcp::SendMessageParams;
    use crate::storage::StoredMcpSession;

    let broker = BrokerService::new(
        Box::new(InMemoryStore::new()),
        SessionsConfig {
            ttl_seconds: 3_600,
            max_wait_seconds: 30,
            identities: std::collections::BTreeMap::new(),
        },
        shipped_display_format(),
    );

    let sender = broker
        .register(
            RegisterParams {
                session_id: Some("coord".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: Some(RegisterMode::Listen),
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;

    let worker = broker
        .register(
            RegisterParams {
                session_id: Some("worker-1".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo".to_owned(),
                description: Some("first boot".to_owned()),
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: Some(RegisterMode::Listen),
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    let worker_id = SessionId::parse("worker-1").unwrap();

    // Live session rejects unauthorized hijack.
    let hijack_err = broker
        .register(
            RegisterParams {
                session_id: Some("worker-1".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: Some(RegisterMode::Listen),
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        hijack_err,
        BrokerError::Storage(StorageError::Domain(
            DomainError::UnauthorizedSession { .. }
        ))
    ));

    // Park a waiter, then trigger scoped clean-exit cancellation.
    let broker_for_wait = broker.clone();
    let secret_for_wait = worker.session_secret.clone();
    let wait_task = tokio::spawn(async move {
        broker_for_wait
            .wait_for_message(
                WaitForMessageParams {
                    session_id: Some("worker-1".to_owned()),
                    session_secret: Some(secret_for_wait),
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
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;

    let cancelled = broker
        .cancel_waiter_and_mark_exited(&worker_id)
        .await
        .unwrap();
    assert!(cancelled);
    let (_, wait_resp) = wait_task.await.unwrap();
    assert!(wait_resp.data.cancelled);

    // Cleanly exited worker does not appear in default sessions query.
    let crate::core::QueryResponse::Sessions(listed) = broker
        .query(crate::core::Query::default(), None)
        .await
        .unwrap()
        .data
    else {
        panic!("expected sessions response");
    };
    assert!(listed.iter().all(|p| p.session_id.as_str() != "worker-1"));

    // Enqueue a message before relaunch; it must survive reclaim.
    broker
        .send_message(
            SendMessageParams {
                from_session: Some("coord".to_owned()),
                session_secret: Some(sender.session_secret.clone()),
                to_session: Some("worker-1".to_owned()),
                body: "hello after cancel exit".to_owned(),
                ..SendMessageParams::default()
            },
            None,
        )
        .await
        .unwrap();

    // Immediate relaunch without secret reclaims with a rotated secret.
    let reclaimed = broker
        .register(
            RegisterParams {
                session_id: Some("worker-1".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo".to_owned(),
                description: Some("second boot".to_owned()),
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: Some(RegisterMode::Listen),
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    assert!(reclaimed.created);
    assert_ne!(reclaimed.session_secret, worker.session_secret);
    assert_eq!(reclaimed.unread_count, 1);

    // Now test clean exit via delete_mcp_session.
    broker
        .save_mcp_session(&StoredMcpSession {
            mcp_session_id: "mcp-worker-1".to_owned(),
            initialize_params_json: "{}".to_owned(),
            bound_session_id: Some(worker_id.clone()),
            session_epoch: reclaimed.session.session_epoch,
            updated_at_ms: TimestampMs::new(1_000).unwrap(),
        })
        .await
        .unwrap();
    broker.delete_mcp_session("mcp-worker-1").await.unwrap();

    let reclaimed_again = broker
        .register(
            RegisterParams {
                session_id: Some("worker-1".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo".to_owned(),
                description: Some("third boot".to_owned()),
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: Some(RegisterMode::Listen),
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    assert!(reclaimed_again.created);
    assert_ne!(reclaimed_again.session_secret, reclaimed.session_secret);

    let (_, drained) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("worker-1".to_owned()),
                session_secret: Some(reclaimed_again.session_secret),
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(drained.data.messages.len(), 1);
    assert!(!drained.data.echo_rendered);
    assert_eq!(drained.data.rendered, None);
    assert_eq!(
        drained.data.messages[0].body.as_deref(),
        Some("hello after cancel exit")
    );
}

#[tokio::test]
async fn register_threads_conversation_id_and_metadata_across_refresh_and_reclaim() {
    use std::collections::BTreeMap;

    let broker = test_broker();

    let created = broker
        .register(
            RegisterParams {
                session_id: Some("meta-peer".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo".to_owned(),
                conversation_id: Some("  conv-123  ".to_owned()),
                metadata: BTreeMap::from([("pane".to_owned(), "pane-a".to_owned())]),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    assert_eq!(created.session.conversation_id.as_deref(), Some("conv-123"));
    assert_eq!(
        created.session.metadata,
        BTreeMap::from([("pane".to_owned(), "pane-a".to_owned())])
    );

    // Authorized reconnect preserves omitted conversation_id and merges new metadata keys.
    let refreshed = broker
        .register(
            RegisterParams {
                session_id: Some("meta-peer".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo".to_owned(),
                session_secret: Some(created.session_secret.clone()),
                metadata: BTreeMap::from([("role".to_owned(), "worker".to_owned())]),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    assert!(!refreshed.created);
    assert_eq!(
        refreshed.session.conversation_id.as_deref(),
        Some("conv-123")
    );
    assert_eq!(
        refreshed.session.metadata,
        BTreeMap::from([
            ("pane".to_owned(), "pane-a".to_owned()),
            ("role".to_owned(), "worker".to_owned()),
        ])
    );

    // Invalid conversation_id and invalid metadata fail fast with DomainError.
    let bad_conv = broker
        .register(
            RegisterParams {
                session_id: Some("bad-conv".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                conversation_id: Some("x".repeat(257)),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        bad_conv,
        BrokerError::Domain(DomainError::InvalidConversationId { .. })
    ));

    let bad_meta = broker
        .register(
            RegisterParams {
                session_id: Some("bad-meta".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                metadata: BTreeMap::from([(" padded ".to_owned(), "val".to_owned())]),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        bad_meta,
        BrokerError::Domain(DomainError::InvalidSessionMetadata { .. })
    ));

    // Clean exit + reclaim resets both conversation_id and metadata to the new caller's values.
    broker
        .cancel_waiter_and_mark_exited(&SessionId::parse("meta-peer").unwrap())
        .await
        .unwrap();
    let reclaimed = broker
        .register(
            RegisterParams {
                session_id: Some("meta-peer".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo/new".to_owned(),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    assert!(reclaimed.created);
    assert_eq!(reclaimed.session.conversation_id, None);
    assert!(reclaimed.session.metadata.is_empty());
}

#[tokio::test]
async fn register_bans_at_in_session_id_under_federation_and_preserves_single_host_compat() {
    use std::collections::{BTreeMap, BTreeSet};

    use crate::broker::{BrokerOptions, ResolvedFederationConfig, ResolvedStaticIdentity};
    use crate::config::{FederationMode, SessionsConfig};
    use crate::core::NodeId;

    // 1. Single-host mode (`federation: None`) keeps 100% backward compatibility with `@` in SessionId.
    let single_host = test_broker();
    let legacy = single_host
        .register(
            RegisterParams {
                session_id: Some("legacy@host".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    assert!(legacy.created);
    assert_eq!(legacy.session.session_id.as_str(), "legacy@host");

    // 2. Federated broker (`self.federation.is_some()`) rejects `@` early on register,
    //    even if a static identity key contains `@`, and also via `wait_for_message` auto-register.
    let federation = ResolvedFederationConfig {
        local_node: NodeId::parse("laptop-1").unwrap(),
        mode: FederationMode::Peer,
        peers: BTreeMap::new(),
        default_relay: None,
        max_concurrent_peers: 4,
        request_timeout_ms: 5_000,
        initial_backoff_ms: 500,
        max_backoff_ms: 30_000,
        relay_pull_interval_seconds: 30,
    };
    let static_identities = BTreeMap::from([(
        SessionId::parse("bot@laptop-1").unwrap(),
        ResolvedStaticIdentity {
            secret: SessionSecret::parse("bot-secret").unwrap(),
            secret_env: None,
            allow_takeover: true,
            description: None,
            roles: BTreeSet::new(),
            wake: None,
        },
    )]);
    let federated = BrokerService::with_options(
        Box::new(InMemoryStore::new()),
        BrokerOptions::new(
            SessionsConfig {
                ttl_seconds: 3_600,
                max_wait_seconds: 0,
                identities: BTreeMap::new(),
            },
            shipped_display_format(),
        )
        .with_timing_dir(None)
        .with_static_identities(static_identities)
        .with_federation(federation),
    );

    for bad_id in ["hank@laptop-1", "  hank@laptop-1  ", "bot@laptop-1", "a@b"] {
        let err = federated
            .register(
                RegisterParams {
                    session_id: Some(bad_id.to_owned()),
                    vendor: "codex".to_owned(),
                    workspace: "/repo".to_owned(),
                    session_secret: Some("bot-secret".to_owned()),
                    ..RegisterParams::default()
                },
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                BrokerError::Domain(DomainError::InvalidSessionId { ref reason })
                    if reason.contains("'@'")
            ),
            "expected InvalidSessionId banning '@' for {bad_id:?}, got {err:?}"
        );
    }

    // Auto-registration through `wait_for_message` also enforces the `@`-ban under federation.
    let wait_auto_err = federated
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("hank@laptop-1".to_owned()),
                vendor: Some("codex".to_owned()),
                workspace: Some("/repo".to_owned()),
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        wait_auto_err,
        BrokerError::Domain(DomainError::InvalidSessionId { ref reason })
            if reason.contains("'@'")
    ));

    // Bare local names and auto-generated IDs register cleanly under federation.
    let bare = federated
        .register(
            RegisterParams {
                session_id: Some("hank".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    assert!(bare.created);
    assert_eq!(bare.session.session_id.as_str(), "hank");

    let generated = federated
        .register(
            RegisterParams {
                session_id: None,
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    assert!(generated.created);
    assert!(!generated.session.session_id.as_str().contains('@'));
}
