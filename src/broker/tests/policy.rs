//! Broker-level unit tests for additive messaging grants, identity roles,
//! zero-config open mode, explicit deny-all lock-down, and atomic broadcast enforcement.

use std::collections::{BTreeMap, BTreeSet};

use tokio_util::sync::CancellationToken;

use crate::broker::{BrokerError, BrokerOptions, BrokerService, ResolvedStaticIdentity};
use crate::config::{PolicyConfig, PolicyGrant, SessionsConfig};
use crate::core::{DomainError, RegisterMode, SessionFilter, SessionId, SessionSecret};
use crate::protocol::mcp::{RegisterParams, SendMessageParams, WaitForMessageParams};
use crate::storage::InMemoryStore;

use super::shipped_display_format;

fn broker_with_policy_and_identities(
    policy: PolicyConfig,
    static_identities: BTreeMap<SessionId, ResolvedStaticIdentity>,
) -> BrokerService {
    let options = BrokerOptions::new(
        SessionsConfig {
            ttl_seconds: 3600,
            max_wait_seconds: 0,
            identities: BTreeMap::new(),
        },
        shipped_display_format(),
    )
    .with_timing_dir(None)
    .with_static_identities(static_identities)
    .with_policy(policy);
    BrokerService::with_options(Box::new(InMemoryStore::new()), options)
}

fn static_identity(secret: &str, roles: &[&str]) -> ResolvedStaticIdentity {
    ResolvedStaticIdentity {
        secret: SessionSecret::parse(secret).unwrap(),
        secret_env: None,
        allow_takeover: true,
        description: None,
        roles: roles
            .iter()
            .map(|r| (*r).to_owned())
            .collect::<BTreeSet<_>>(),
        wake: None,
    }
}

async fn register_peer(
    broker: &BrokerService,
    session_id: &str,
    session_secret: Option<&str>,
) -> (SessionId, String) {
    let resp = broker
        .register(
            RegisterParams {
                session_id: Some(session_id.to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: session_secret.map(ToOwned::to_owned),
                mode: Some(RegisterMode::Listen),
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    (resp.data.session.session_id, resp.data.session_secret)
}

async fn drain_inbox_count(broker: &BrokerService, sid: &SessionId, secret: &str) -> usize {
    let (_id, resp) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some(sid.as_str().to_owned()),
                session_secret: Some(secret.to_owned()),
                timeout_seconds: Some(0),
                vendor: None,
                workspace: None,
                description: None,
                mode: None,
            },
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    resp.data.messages.len()
}

#[tokio::test]
async fn zero_config_open_vs_enforce_true_lockdown() {
    // 1. Default (`enforce: false`, `grants: []`) allows direct and broadcast sends.
    let open_broker = broker_with_policy_and_identities(PolicyConfig::default(), BTreeMap::new());
    let (a, _) = register_peer(&open_broker, "alice", None).await;
    let (b, b_secret) = register_peer(&open_broker, "bob", None).await;

    open_broker
        .send_message(
            SendMessageParams {
                from_session: None,
                session_secret: None,
                to_session: Some("bob".to_owned()),
                to_filter: None,
                min_recipients: None,
                max_recipients: None,
                dry_run: false,
                thread_id: None,
                body: "open direct".to_owned(),
                metadata: BTreeMap::new(),
                wait_reply_seconds: None,
                idempotency_key: None,
                ..SendMessageParams::default()
            },
            Some(&super::bound(&a)),
        )
        .await
        .unwrap();
    assert_eq!(drain_inbox_count(&open_broker, &b, &b_secret).await, 1);

    // 2. Explicit lock-down (`enforce: true`, `grants: []`) denies direct and broadcast sends.
    let locked_broker = broker_with_policy_and_identities(
        PolicyConfig {
            enforce: true,
            grants: Vec::new(),
        },
        BTreeMap::new(),
    );
    let (la, _) = register_peer(&locked_broker, "alice", None).await;
    let (lb, lb_secret) = register_peer(&locked_broker, "bob", None).await;

    let direct_err = locked_broker
        .send_message(
            SendMessageParams {
                from_session: None,
                session_secret: None,
                to_session: Some("bob".to_owned()),
                to_filter: None,
                min_recipients: None,
                max_recipients: None,
                dry_run: false,
                thread_id: None,
                body: "locked direct".to_owned(),
                metadata: BTreeMap::new(),
                wait_reply_seconds: None,
                idempotency_key: None,
                ..SendMessageParams::default()
            },
            Some(&super::bound(&la)),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        direct_err,
        BrokerError::Domain(DomainError::PolicyDenied { ref from_session, .. })
            if from_session == &la
    ));
    assert!(!direct_err.to_string().contains("bob"));

    let bcast_err = locked_broker
        .send_message(
            SendMessageParams {
                from_session: None,
                session_secret: None,
                to_session: None,
                to_filter: Some(SessionFilter::default()),
                min_recipients: Some(0),
                max_recipients: Some(5),
                dry_run: true,
                thread_id: None,
                body: "locked broadcast".to_owned(),
                metadata: BTreeMap::new(),
                wait_reply_seconds: None,
                idempotency_key: None,
                ..SendMessageParams::default()
            },
            Some(&super::bound(&la)),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        bcast_err,
        BrokerError::Domain(DomainError::PolicyDenied { .. })
    ));
    assert_eq!(drain_inbox_count(&locked_broker, &lb, &lb_secret).await, 0);
}

#[tokio::test]
async fn additive_role_and_glob_grants_enforce_direct_and_broadcast_atomically() {
    let static_identities = BTreeMap::from([
        (
            SessionId::parse("hank").unwrap(),
            static_identity("hank-secret", &["coordinator"]),
        ),
        (
            SessionId::parse("team-agnes").unwrap(),
            static_identity("agnes-secret", &["worker"]),
        ),
        (
            SessionId::parse("team-codex").unwrap(),
            static_identity("codex-secret", &["worker"]),
        ),
        (
            SessionId::parse("team-vault").unwrap(),
            static_identity("vault-secret", &["secrets"]),
        ),
    ]);

    let policy = PolicyConfig {
        enforce: false,
        grants: vec![
            PolicyGrant {
                from: vec!["role:coordinator".to_owned()],
                to: vec!["role:worker".to_owned()],
                broadcast: true,
            },
            PolicyGrant {
                from: vec!["role:coordinator".to_owned()],
                to: vec!["ephemeral-?".to_owned()],
                broadcast: false,
            },
            PolicyGrant {
                from: vec!["role:worker".to_owned()],
                to: vec!["role:coordinator".to_owned()],
                broadcast: false,
            },
        ],
    };
    let broker = broker_with_policy_and_identities(policy, static_identities);

    let (hank, _) = register_peer(&broker, "hank", Some("hank-secret")).await;
    let (agnes, agnes_secret) = register_peer(&broker, "team-agnes", Some("agnes-secret")).await;
    let (codex, codex_secret) = register_peer(&broker, "team-codex", Some("codex-secret")).await;
    let (vault, vault_secret) = register_peer(&broker, "team-vault", Some("vault-secret")).await;
    let (ephemeral_1, ephemeral_1_secret) = register_peer(&broker, "ephemeral-1", None).await;

    // 1. Role -> role and role -> glob direct sends succeed.
    broker
        .send_message(
            SendMessageParams {
                from_session: None,
                session_secret: None,
                to_session: Some("team-agnes".to_owned()),
                to_filter: None,
                min_recipients: None,
                max_recipients: None,
                dry_run: false,
                thread_id: Some("sync".to_owned()),
                body: "hello worker".to_owned(),
                metadata: BTreeMap::new(),
                wait_reply_seconds: None,
                idempotency_key: None,
                ..SendMessageParams::default()
            },
            Some(&super::bound(&hank)),
        )
        .await
        .unwrap();
    broker
        .send_message(
            SendMessageParams {
                from_session: None,
                session_secret: None,
                to_session: Some("ephemeral-1".to_owned()),
                to_filter: None,
                min_recipients: None,
                max_recipients: None,
                dry_run: false,
                thread_id: None,
                body: "hello ephemeral".to_owned(),
                metadata: BTreeMap::new(),
                wait_reply_seconds: None,
                idempotency_key: None,
                ..SendMessageParams::default()
            },
            Some(&super::bound(&hank)),
        )
        .await
        .unwrap();
    assert_eq!(drain_inbox_count(&broker, &agnes, &agnes_secret).await, 1);
    assert_eq!(
        drain_inbox_count(&broker, &ephemeral_1, &ephemeral_1_secret).await,
        1
    );

    // 2. Ungranted direct sends (including nonexistent ghost target) fail with PolicyDenied
    //    without touching storage or disclosing active peer names.
    for target in ["team-vault", "ghost-admin"] {
        let err = broker
            .send_message(
                SendMessageParams {
                    from_session: None,
                    session_secret: None,
                    to_session: Some(target.to_owned()),
                    to_filter: None,
                    min_recipients: None,
                    max_recipients: None,
                    dry_run: false,
                    thread_id: None,
                    body: "forbidden".to_owned(),
                    metadata: BTreeMap::new(),
                    wait_reply_seconds: None,
                    idempotency_key: None,
                    ..SendMessageParams::default()
                },
                Some(&super::bound(&hank)),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            BrokerError::Domain(DomainError::PolicyDenied { ref from_session, .. })
                if from_session == &hank
        ));
        let msg = err.to_string();
        assert!(!msg.contains("team-vault"));
        assert!(!msg.contains("team-agnes"));
    }
    assert_eq!(drain_inbox_count(&broker, &vault, &vault_secret).await, 0);

    // 3. Sender without `broadcast: true` grant (`team-agnes`) fails broadcast even for
    //    `dry_run: true`, `max_recipients: 0`, or 0 matched targets (no count-guard oracle).
    for (dry_run, max_recipients, pattern) in [
        (false, 10, "hank"),
        (true, 10, "hank"),
        (true, 0, "team-*"),
        (true, 5, "nonexistent-*"),
    ] {
        let err = broker
            .send_message(
                SendMessageParams {
                    from_session: None,
                    session_secret: None,
                    to_session: None,
                    to_filter: Some(SessionFilter {
                        session_id: Some(pattern.to_owned()),
                        ..SessionFilter::default()
                    }),
                    min_recipients: Some(0),
                    max_recipients: Some(max_recipients),
                    dry_run,
                    thread_id: None,
                    body: "worker broadcast attempt".to_owned(),
                    metadata: BTreeMap::new(),
                    wait_reply_seconds: None,
                    idempotency_key: None,
                    ..SendMessageParams::default()
                },
                Some(&super::bound(&agnes)),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            BrokerError::Domain(DomainError::PolicyDenied { ref from_session, .. })
                if from_session == &agnes
        ));
        let msg = err.to_string();
        assert!(!msg.contains("hank"));
        assert!(!msg.contains("team-vault"));
    }

    // 4. Coordinator (`hank`) broadcasting to `team-*` (matches workers + `team-vault`)
    //    fails atomically before count guard, `dry_run`, or writes, disclosing zero peer IDs.
    for (dry_run, max_recipients) in [(false, 10), (true, 10), (false, 1)] {
        let err = broker
            .send_message(
                SendMessageParams {
                    from_session: None,
                    session_secret: None,
                    to_session: None,
                    to_filter: Some(SessionFilter {
                        session_id: Some("team-*".to_owned()),
                        ..SessionFilter::default()
                    }),
                    min_recipients: Some(1),
                    max_recipients: Some(max_recipients),
                    dry_run,
                    thread_id: None,
                    body: "mixed broadcast".to_owned(),
                    metadata: BTreeMap::new(),
                    wait_reply_seconds: None,
                    idempotency_key: None,
                    ..SendMessageParams::default()
                },
                Some(&super::bound(&hank)),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            BrokerError::Domain(DomainError::PolicyDenied { ref from_session, .. })
                if from_session == &hank
        ));
        let msg = err.to_string();
        assert!(!msg.contains("team-vault"));
        assert!(!msg.contains("team-agnes"));
        assert!(!msg.contains("team-codex"));
    }
    assert_eq!(drain_inbox_count(&broker, &agnes, &agnes_secret).await, 0);
    assert_eq!(drain_inbox_count(&broker, &codex, &codex_secret).await, 0);
    assert_eq!(drain_inbox_count(&broker, &vault, &vault_secret).await, 0);

    // 5. Coordinator broadcasting to `ephemeral-1` (direct-only grant, `broadcast: false`) fails too.
    let direct_only_err = broker
        .send_message(
            SendMessageParams {
                from_session: None,
                session_secret: None,
                to_session: None,
                to_filter: Some(SessionFilter {
                    session_id: Some("ephemeral-*".to_owned()),
                    ..SessionFilter::default()
                }),
                min_recipients: Some(1),
                max_recipients: Some(5),
                dry_run: false,
                thread_id: None,
                body: "broadcast to direct-only peer".to_owned(),
                metadata: BTreeMap::new(),
                wait_reply_seconds: None,
                idempotency_key: None,
                ..SendMessageParams::default()
            },
            Some(&super::bound(&hank)),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        direct_only_err,
        BrokerError::Domain(DomainError::PolicyDenied { .. })
    ));
    assert_eq!(
        drain_inbox_count(&broker, &ephemeral_1, &ephemeral_1_secret).await,
        0
    );

    // 6. Narrowing the filter to `role:worker` peers (`team-agnes`, `team-codex`) succeeds.
    let live_ok = broker
        .send_message(
            SendMessageParams {
                from_session: None,
                session_secret: None,
                to_session: None,
                to_filter: Some(SessionFilter {
                    session_id: Some("team-*".to_owned()),
                    exclude_sessions: vec!["team-vault".to_owned()],
                    ..SessionFilter::default()
                }),
                min_recipients: Some(1),
                max_recipients: Some(5),
                dry_run: false,
                thread_id: Some("rollout".to_owned()),
                body: "workers broadcast".to_owned(),
                metadata: BTreeMap::new(),
                wait_reply_seconds: None,
                idempotency_key: None,
                ..SendMessageParams::default()
            },
            Some(&super::bound(&hank)),
        )
        .await
        .unwrap();
    assert_eq!(live_ok.data.recipients_count, Some(2));
    assert_eq!(drain_inbox_count(&broker, &agnes, &agnes_secret).await, 1);
    assert_eq!(drain_inbox_count(&broker, &codex, &codex_secret).await, 1);
    assert_eq!(drain_inbox_count(&broker, &vault, &vault_secret).await, 0);
}

#[tokio::test]
async fn federated_sender_and_destination_policy_enforcement_and_non_disclosure() {
    use url::Url;

    use crate::broker::{ResolvedFederationConfig, ResolvedFederationPeer};
    use crate::config::FederationMode;
    use crate::core::{DeliveryState, NodeId, RoleBindings, evaluate_federated_direct_send};

    let laptop1 = NodeId::parse("laptop-1").unwrap();
    let laptop2 = NodeId::parse("laptop-2").unwrap();
    let rogue = NodeId::parse("rogue-9").unwrap();

    let federation = ResolvedFederationConfig {
        local_node: laptop1.clone(),
        mode: FederationMode::Peer,
        peers: BTreeMap::from([(
            laptop2.clone(),
            ResolvedFederationPeer {
                node_id: laptop2.clone(),
                url: Url::parse("http://10.99.0.12:7337").unwrap(),
                secret: SessionSecret::parse("peer-secret").unwrap(),
                secret_env: None,
                via: None,
                trusted_relay: false,
                relay_for_nodes: BTreeSet::new(),
            },
        )]),
        default_relay: None,
        max_concurrent_peers: 4,
        request_timeout_ms: 5_000,
        initial_backoff_ms: 500,
        max_backoff_ms: 30_000,
        relay_pull_interval_seconds: 30,
    };

    let static_identities = BTreeMap::from([
        (
            SessionId::parse("hank").unwrap(),
            static_identity("hank-secret", &["coordinator"]),
        ),
        (
            SessionId::parse("agnes").unwrap(),
            static_identity("agnes-secret", &["worker"]),
        ),
        (
            SessionId::parse("vault").unwrap(),
            static_identity("vault-secret", &["secrets"]),
        ),
    ]);
    let policy = PolicyConfig {
        enforce: false,
        grants: vec![
            PolicyGrant {
                from: vec!["role:coordinator".to_owned()],
                to: vec!["role:worker".to_owned()],
                broadcast: false,
            },
            PolicyGrant {
                from: vec!["role:coordinator".to_owned()],
                to: vec!["agnes@laptop-2".to_owned(), "ops-*@laptop-2".to_owned()],
                broadcast: false,
            },
            PolicyGrant {
                from: vec!["hank@laptop-1".to_owned()],
                to: vec!["role:worker".to_owned()],
                broadcast: false,
            },
            PolicyGrant {
                from: vec!["*@laptop-2".to_owned()],
                to: vec!["role:worker".to_owned()],
                broadcast: false,
            },
        ],
    };

    let broker = BrokerService::with_options(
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
        .with_static_identities(static_identities.clone())
        .with_policy(policy.clone())
        .with_federation(federation),
    );

    let (hank, _) = register_peer(&broker, "hank", Some("hank-secret")).await;
    let (agnes, agnes_secret) = register_peer(&broker, "agnes", Some("agnes-secret")).await;
    let (_vault, _) = register_peer(&broker, "vault", Some("vault-secret")).await;

    // 1. Self-node `agnes@laptop-1` normalizes locally and matches `role:coordinator -> role:worker`.
    let self_node = broker
        .send_message(
            SendMessageParams {
                to_session: Some("agnes@laptop-1".to_owned()),
                body: "local self-node".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&hank)),
        )
        .await
        .unwrap()
        .data;
    let self_msg = self_node.message.expect("self-node send returns message");
    assert_eq!(self_msg.to_session.as_str(), "agnes");
    assert_eq!(self_msg.status.state(), DeliveryState::Pending);
    assert_eq!(drain_inbox_count(&broker, &agnes, &agnes_secret).await, 1);

    // 2. Granted remote sends (`agnes@laptop-2` and `ops-7@laptop-2`) enqueue into outbox.
    for remote_target in ["agnes@laptop-2", "ops-7@laptop-2"] {
        let sent = broker
            .send_message(
                SendMessageParams {
                    to_session: Some(remote_target.to_owned()),
                    body: "hello remote".to_owned(),
                    ..SendMessageParams::default()
                },
                Some(&super::bound(&hank)),
            )
            .await
            .unwrap()
            .data;
        let msg = sent.message.expect("remote send returns message");
        assert_eq!(msg.to_session.as_str(), remote_target);
        assert_eq!(msg.status.state(), DeliveryState::QueuedForPeer);
    }

    // 3. Denied remote sends (both configured peer target and unconfigured node) fail with
    //    PolicyDenied BEFORE route lookup without disclosing targets or configured peers.
    for denied_target in ["secret-bot@laptop-2", "ghost@unknown-node"] {
        let err = broker
            .send_message(
                SendMessageParams {
                    to_session: Some(denied_target.to_owned()),
                    body: "forbidden remote".to_owned(),
                    ..SendMessageParams::default()
                },
                Some(&super::bound(&hank)),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            BrokerError::Domain(DomainError::PolicyDenied { ref from_session, .. })
                if from_session == &hank
        ));
        let msg = err.to_string();
        assert!(!msg.contains("secret-bot"));
        assert!(!msg.contains("ghost"));
        assert!(!msg.contains("unknown-node"));
        assert!(!msg.contains("laptop-2"));
    }

    // Worker (`agnes`) has no outbound grant to `laptop-2` and is denied.
    let worker_err = broker
        .send_message(
            SendMessageParams {
                to_session: Some("agnes@laptop-2".to_owned()),
                body: "unauthorized worker send".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&super::bound(&agnes)),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        worker_err,
        BrokerError::Domain(DomainError::PolicyDenied { ref from_session, .. })
            if from_session == &agnes
    ));

    // Only the 2 granted remote sends created outbox rows.
    let outbox_rows = {
        let store = broker.store.lock().await;
        store.list_outbox_entries(None, 20).unwrap()
    };
    assert_eq!(outbox_rows.len(), 2);

    // 4. Authoritative destination-side policy evaluation against the same role bindings.
    let roles: RoleBindings = static_identities
        .iter()
        .map(|(id, identity)| (id.clone(), identity.roles.clone()))
        .collect();
    let vault_id = SessionId::parse("vault").unwrap();
    let worker_remote = SessionId::parse("remote-worker").unwrap();

    // `hank@laptop-1` and `*@laptop-2` -> local `role:worker` (`agnes`) succeed.
    assert!(evaluate_federated_direct_send(&policy, &roles, &hank, &laptop1, &agnes).is_ok());
    assert!(
        evaluate_federated_direct_send(&policy, &roles, &worker_remote, &laptop2, &agnes).is_ok()
    );

    // Remote `hank@rogue-9` does NOT inherit local `hank`'s `role:coordinator` binding.
    let rogue_err =
        evaluate_federated_direct_send(&policy, &roles, &hank, &rogue, &agnes).unwrap_err();
    assert!(rogue_err.to_string().contains("hank@rogue-9"));
    assert!(!rogue_err.to_string().contains("agnes"));

    // Ungranted local target `vault` is denied without disclosing `vault`.
    let vault_err =
        evaluate_federated_direct_send(&policy, &roles, &hank, &laptop1, &vault_id).unwrap_err();
    assert!(vault_err.to_string().contains("hank@laptop-1"));
    assert!(!vault_err.to_string().contains("vault"));

    // Order-independence holds across reversed grants.
    let mut reversed_grants = policy.grants.clone();
    reversed_grants.reverse();
    let reversed = PolicyConfig {
        enforce: policy.enforce,
        grants: reversed_grants,
    };
    assert_eq!(
        evaluate_federated_direct_send(&policy, &roles, &hank, &laptop1, &agnes).is_ok(),
        evaluate_federated_direct_send(&reversed, &roles, &hank, &laptop1, &agnes).is_ok()
    );
    assert_eq!(
        evaluate_federated_direct_send(&policy, &roles, &hank, &rogue, &agnes).is_ok(),
        evaluate_federated_direct_send(&reversed, &roles, &hank, &rogue, &agnes).is_ok()
    );
}
