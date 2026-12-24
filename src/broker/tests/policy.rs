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
