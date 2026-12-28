//! HTTP integration tests for authenticated federation ingest (`/federation/ingest`),
//! anti-spoofing enforcement, destination-side `policy.grants`, local arrival wakeups,
//! and relay custody pull/ack (`/federation/pull`, `/federation/pull/ack`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::StatusCode;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HOST, ORIGIN};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use url::Url;

use agentelegraph::broker::{
    BrokerOptions, BrokerService, FederationForwarder, ManualClock, ResolvedFederationConfig,
    ResolvedFederationPeer, ResolvedStaticIdentity, ResolvedWakeConfig, WakeEndpoint,
    WakeExecutionOutcome, WakeExecutor, WakeRequest,
};
use agentelegraph::channels::PushDriver;
use agentelegraph::client::BrokerClient;
use agentelegraph::client::mcp::McpHttpClient;
use agentelegraph::config::{
    FederationMode, FlagOverrides, PolicyConfig, PolicyGrant, load_config,
};
use agentelegraph::core::{
    ALERT_KIND_UNREAD_TIMEOUT, ALERT_META_KIND_KEY, AckState, AckStatus, BROKER_SYSTEM_SESSION_ID,
    DeliveryState, DeliveryStatus, EnvelopeId, FederationEnvelopeKind, FederationOutboxState,
    MessageFilter, MessageId, NodeId, OutboxId, Query, QueryResponse, QueryView, RegisterMode,
    SessionId, SessionSecret, TimestampMs,
};
use agentelegraph::protocol::http::{
    FederationAckPayload, FederationDeliveryReceiptPayload, FederationEnvelope,
    FederationMessagePayload, FederationRevokeAction, FederationRevokePayload,
    HEADER_FEDERATION_NODE_ID, IngestRequest, IngestResponse, PullAckRequest, PullAckResponse,
    PullRequest, PullResponse, RegisterSessionRequest, RevokeMessageRequest, RevokeMessageResponse,
    SendMessageRequest, SendMessageResponse, UpdateMessageStatusRequest, WaitForMessageRequest,
    WaitForMessageResponse,
};
use agentelegraph::server::{
    BackgroundTask, DEFAULT_SSE_KEEP_ALIVE, MAX_HTTP_BODY_BYTES, federation_forwarder_task,
    serve_with_background_tasks,
};
use agentelegraph::storage::sqlite::SqliteStore;

use crate::common::{TestServer, localhost_http_client, wait_until};

#[derive(Debug, Clone, Default)]
struct CapturingWakeExecutor {
    calls: Arc<Mutex<Vec<WakeRequest>>>,
}

impl WakeExecutor for CapturingWakeExecutor {
    fn execute(
        &self,
        request: WakeRequest,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = WakeExecutionOutcome> + Send>> {
        let calls = Arc::clone(&self.calls);
        Box::pin(async move {
            calls.lock().await.push(request);
            WakeExecutionOutcome::Exited { code: Some(0) }
        })
    }
}

fn node(raw: &str) -> NodeId {
    NodeId::parse(raw).unwrap()
}

fn make_peer(
    id: &str,
    secret: &str,
    trusted_relay: bool,
    relay_for: &[&str],
) -> ResolvedFederationPeer {
    ResolvedFederationPeer {
        node_id: node(id),
        url: Url::parse("http://127.0.0.1:7337").unwrap(),
        secret: SessionSecret::parse(secret).unwrap(),
        secret_env: None,
        via: None,
        trusted_relay,
        relay_for_nodes: relay_for.iter().map(|n| node(n)).collect::<BTreeSet<_>>(),
    }
}

fn make_federation_config(
    local: &str,
    mode: FederationMode,
    peers: Vec<ResolvedFederationPeer>,
) -> ResolvedFederationConfig {
    ResolvedFederationConfig {
        local_node: node(local),
        mode,
        peers: peers
            .into_iter()
            .map(|peer| (peer.node_id.clone(), peer))
            .collect::<BTreeMap<_, _>>(),
        default_relay: None,
        max_concurrent_peers: 4,
        request_timeout_ms: 10_000,
        initial_backoff_ms: 500,
        max_backoff_ms: 30_000,
        relay_pull_interval_seconds: 30,
    }
}

fn envelope_id(counter: u64) -> EnvelopeId {
    EnvelopeId::from_timestamp_and_counter(TimestampMs::new(1_700_000_000_000).unwrap(), counter)
        .unwrap()
}

fn message_envelope(
    counter: u64,
    origin_node: &str,
    target_node: &str,
    origin_message_id: Option<i64>,
    payload: FederationMessagePayload,
) -> FederationEnvelope {
    FederationEnvelope::for_message(
        envelope_id(counter),
        node(origin_node),
        node(target_node),
        origin_message_id.map(|id| MessageId::new(id).unwrap()),
        &payload,
    )
    .unwrap()
}

fn basic_payload(from: &str, to: &str, body: &str) -> FederationMessagePayload {
    FederationMessagePayload {
        from_session: from.to_owned(),
        to_session: to.to_owned(),
        thread_id: Some("deploy".to_owned()),
        body: body.to_owned(),
        metadata: BTreeMap::new(),
        require_ack: false,
        ack_timeout_seconds: None,
    }
}

async fn post_ingest(
    client: &reqwest::Client,
    base_url: &str,
    peer_node: Option<&str>,
    bearer_secret: Option<&str>,
    request: &IngestRequest,
) -> reqwest::Response {
    let mut builder = client
        .post(format!("{base_url}/federation/ingest"))
        .json(request);
    if let Some(peer) = peer_node {
        builder = builder.header(HEADER_FEDERATION_NODE_ID, peer);
    }
    if let Some(secret) = bearer_secret {
        builder = builder.header(AUTHORIZATION, format!("Bearer {secret}"));
    }
    builder.send().await.unwrap()
}

async fn post_pull(
    client: &reqwest::Client,
    base_url: &str,
    peer_node: &str,
    bearer_secret: &str,
    request: &PullRequest,
) -> reqwest::Response {
    client
        .post(format!("{base_url}/federation/pull"))
        .header(HEADER_FEDERATION_NODE_ID, peer_node)
        .header(AUTHORIZATION, format!("Bearer {bearer_secret}"))
        .json(request)
        .send()
        .await
        .unwrap()
}

async fn post_pull_ack(
    client: &reqwest::Client,
    base_url: &str,
    peer_node: &str,
    bearer_secret: &str,
    request: &PullAckRequest,
) -> reqwest::Response {
    client
        .post(format!("{base_url}/federation/pull/ack"))
        .header(HEADER_FEDERATION_NODE_ID, peer_node)
        .header(AUTHORIZATION, format!("Bearer {bearer_secret}"))
        .json(request)
        .send()
        .await
        .unwrap()
}

async fn register_http_session(
    client: &reqwest::Client,
    base_url: &str,
    session_id: &str,
    secret: Option<&str>,
) -> String {
    let resp = client
        .post(format!("{base_url}/sessions/register"))
        .json(&RegisterSessionRequest {
            session_id: Some(session_id.to_owned()),
            vendor: "codex".to_owned(),
            workspace: "/repo".to_owned(),
            mode: Some(RegisterMode::Listen),
            session_secret: secret.map(str::to_owned),
            ..RegisterSessionRequest::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    body["session_secret"].as_str().unwrap().to_owned()
}

async fn total_message_count(server: &TestServer) -> usize {
    let query = Query {
        view: QueryView::Messages,
        messages: Some(MessageFilter::default()),
        include_body: false,
        ..Query::default()
    };
    match server.broker.query(query, None).await.unwrap().data {
        QueryResponse::Messages(rows) => rows.len(),
        other @ (QueryResponse::Sessions(_)
        | QueryResponse::Threads(_)
        | QueryResponse::Summary(_)) => {
            panic!("unexpected query response: {other:?}")
        }
    }
}

#[tokio::test]
async fn federation_routes_fail_closed_by_mode_and_enforce_security_and_body_limits() {
    let client = localhost_http_client();

    // 1. Disabled mode: all `/federation/*` routes are unmounted (404 Not Found).
    let disabled_server = TestServer::start_in_memory().await;
    let sample_req = IngestRequest::from(message_envelope(
        1,
        "laptop-1",
        "laptop-2",
        Some(1),
        basic_payload("hank", "agnes", "hi"),
    ));
    assert_eq!(
        post_ingest(
            &client,
            &disabled_server.base_url,
            Some("laptop-1"),
            Some("sec-1"),
            &sample_req,
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        post_pull(
            &client,
            &disabled_server.base_url,
            "laptop-1",
            "sec-1",
            &PullRequest::default(),
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        post_pull_ack(
            &client,
            &disabled_server.base_url,
            "laptop-1",
            "sec-1",
            &PullAckRequest::default(),
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    disabled_server.stop().await;

    // 2. Peer mode: `/federation/pull` and `/federation/pull/ack` return 404, while
    //    `/federation/ingest` sits inside Host/Origin allow-list and MAX_HTTP_BODY_BYTES.
    let fed = make_federation_config(
        "laptop-2",
        FederationMode::Peer,
        vec![make_peer("laptop-1", "secret-laptop-1", false, &[])],
    );
    let flags = FlagOverrides {
        host: Some("127.0.0.1".to_owned()),
        port: Some(7337),
        ..FlagOverrides::default()
    };
    let mut config = load_config(None, &BTreeMap::new(), &flags).unwrap().config;
    config.server.allowed_origins = vec!["https://allowed.example".to_owned()];

    let peer_server = TestServer::start_in_memory_with_config(
        config,
        None,
        TestServer::default_broker_options().with_federation(fed),
    )
    .await;

    assert_eq!(
        post_pull(
            &client,
            &peer_server.base_url,
            "laptop-1",
            "secret-laptop-1",
            &PullRequest::default(),
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        post_pull_ack(
            &client,
            &peer_server.base_url,
            "laptop-1",
            "secret-laptop-1",
            &PullAckRequest::default(),
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );

    // Disallowed Host fails closed at http_security_middleware (403).
    let bad_host = client
        .post(format!("{}/federation/ingest", peer_server.base_url))
        .header(HOST, "evil.example:7337")
        .header(HEADER_FEDERATION_NODE_ID, "laptop-1")
        .header(AUTHORIZATION, "Bearer secret-laptop-1")
        .json(&sample_req)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_host.status(), StatusCode::FORBIDDEN);

    // Disallowed Origin fails closed at http_security_middleware (403).
    let bad_origin = client
        .post(format!("{}/federation/ingest", peer_server.base_url))
        .header(ORIGIN, "https://evil.example")
        .header(HEADER_FEDERATION_NODE_ID, "laptop-1")
        .header(AUTHORIZATION, "Bearer secret-laptop-1")
        .json(&sample_req)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_origin.status(), StatusCode::FORBIDDEN);

    // Oversized body (> 512 KiB) fails closed at RequestBodyLimitLayer (413, or early TCP reset
    // if the server closes the connection before the client finishes writing the 513 KiB body).
    let oversized = vec![b'a'; MAX_HTTP_BODY_BYTES + 1024];
    match client
        .post(format!("{}/federation/ingest", peer_server.base_url))
        .header(HEADER_FEDERATION_NODE_ID, "laptop-1")
        .header(AUTHORIZATION, "Bearer secret-laptop-1")
        .header(CONTENT_TYPE, "application/json")
        .body(oversized)
        .send()
        .await
    {
        Ok(too_large) => assert_eq!(too_large.status(), StatusCode::PAYLOAD_TOO_LARGE),
        Err(err) => {
            assert!(
                !err.is_timeout() && !err.is_connect(),
                "expected HTTP 413 or connection reset/broken pipe on oversized body, got: {err}"
            );
        }
    }

    assert_eq!(total_message_count(&peer_server).await, 0);
    peer_server.stop().await;
}

#[tokio::test]
async fn federation_ingest_enforces_per_peer_auth_anti_spoofing_and_destination_policy() {
    let client = localhost_http_client();
    let fed = make_federation_config(
        "laptop-2",
        FederationMode::Peer,
        vec![
            make_peer("laptop-1", "secret-l1-do-not-leak", false, &[]),
            make_peer("laptop-3", "secret-l3-do-not-leak", false, &[]),
            make_peer("relay", "secret-relay-do-not-leak", true, &["laptop-1"]),
        ],
    );

    let agnes_secret = SessionSecret::parse("agnes-local-secret").unwrap();
    let vault_secret = SessionSecret::parse("vault-local-secret").unwrap();
    let dormant_secret = SessionSecret::parse("dormant-bot-secret").unwrap();
    let denied_wake_executor = Arc::new(CapturingWakeExecutor::default());
    let static_identities = BTreeMap::from([
        (
            SessionId::parse("agnes").unwrap(),
            ResolvedStaticIdentity {
                secret: agnes_secret.clone(),
                secret_env: None,
                allow_takeover: true,
                description: Some("worker".to_owned()),
                roles: BTreeSet::from(["worker".to_owned()]),
                wake: None,
            },
        ),
        (
            SessionId::parse("vault-admin-99").unwrap(),
            ResolvedStaticIdentity {
                secret: vault_secret.clone(),
                secret_env: None,
                allow_takeover: true,
                description: Some("vault".to_owned()),
                roles: BTreeSet::from(["secrets".to_owned()]),
                wake: None,
            },
        ),
        (
            SessionId::parse("dormant-secret-bot").unwrap(),
            ResolvedStaticIdentity {
                secret: dormant_secret,
                secret_env: None,
                allow_takeover: true,
                description: Some("protected dormant bot".to_owned()),
                roles: BTreeSet::from(["secrets".to_owned()]),
                wake: Some(ResolvedWakeConfig {
                    command: vec!["echo".to_owned(), "should-not-wake".to_owned()],
                    cooldown_seconds: 30,
                    timeout_seconds: 60,
                    working_dir: None,
                }),
            },
        ),
    ]);
    let policy = PolicyConfig {
        enforce: true,
        grants: vec![
            PolicyGrant {
                from: vec!["hank@laptop-1".to_owned()],
                to: vec!["role:worker".to_owned()],
                broadcast: false,
            },
            PolicyGrant {
                from: vec!["*@laptop-3".to_owned()],
                to: vec!["agnes".to_owned()],
                broadcast: false,
            },
            // Local role grant: remote `agnes@laptop-1` must NOT inherit local `agnes`'s `role:worker`.
            PolicyGrant {
                from: vec!["role:worker".to_owned()],
                to: vec!["vault-admin-99".to_owned()],
                broadcast: false,
            },
            // Explicit grant to an unregistered target to verify non-disclosing 404.
            PolicyGrant {
                from: vec!["hank@laptop-1".to_owned()],
                to: vec!["unregistered-peer".to_owned()],
                broadcast: false,
            },
        ],
    };

    let server = TestServer::start_in_memory_with_broker_options(
        None,
        TestServer::default_broker_options()
            .with_federation(fed)
            .with_static_identities(static_identities)
            .with_policy(policy)
            .with_wake_executor(denied_wake_executor.clone()),
    )
    .await;

    let _ = register_http_session(
        &client,
        &server.base_url,
        "agnes",
        Some("agnes-local-secret"),
    )
    .await;
    let _ = register_http_session(
        &client,
        &server.base_url,
        "vault-admin-99",
        Some("vault-local-secret"),
    )
    .await;

    let valid_req = IngestRequest::from(message_envelope(
        1,
        "laptop-1",
        "laptop-2",
        Some(10),
        basic_payload("hank", "agnes", "hello"),
    ));

    // --- 401 Unauthorized cases ---
    let auth_cases: Vec<(&str, Option<&str>, Option<&str>)> = vec![
        ("missing Authorization", Some("laptop-1"), None),
        (
            "missing X-Agentelegraph-Node-Id",
            None,
            Some("secret-l1-do-not-leak"),
        ),
        ("unknown peer node", Some("rogue-node"), Some("some-secret")),
        ("wrong peer secret", Some("laptop-1"), Some("wrong-secret")),
        (
            "cross-peer secret misuse",
            Some("laptop-1"),
            Some("secret-l3-do-not-leak"),
        ),
    ];
    for (label, peer_hdr, secret_hdr) in auth_cases {
        let resp = post_ingest(&client, &server.base_url, peer_hdr, secret_hdr, &valid_req).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "case: {label}");
        let body = resp.text().await.unwrap();
        assert!(!body.contains("secret-l1-do-not-leak"), "secret leaked");
        assert!(!body.contains("secret-l3-do-not-leak"), "secret leaked");
        assert!(!body.contains("vault-admin-99"), "session leaked");
    }

    // Non-Bearer Authorization scheme -> 401.
    let basic_auth = client
        .post(format!("{}/federation/ingest", server.base_url))
        .header(HEADER_FEDERATION_NODE_ID, "laptop-1")
        .header(AUTHORIZATION, "Basic dXNlcjpwYXNz")
        .json(&valid_req)
        .send()
        .await
        .unwrap();
    assert_eq!(basic_auth.status(), StatusCode::UNAUTHORIZED);

    // --- 403 Forbidden anti-spoofing cases ---
    // 1. Forged origin_node from non-relay peer.
    let forged_origin = IngestRequest::from(message_envelope(
        2,
        "laptop-3",
        "laptop-2",
        Some(11),
        basic_payload("hank", "agnes", "spoofed origin"),
    ));
    let resp = post_ingest(
        &client,
        &server.base_url,
        Some("laptop-1"),
        Some("secret-l1-do-not-leak"),
        &forged_origin,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // 2. Forged origin_node outside relay_for_nodes on trusted_relay peer.
    let forged_relay_origin = IngestRequest::from(message_envelope(
        3,
        "laptop-3",
        "laptop-2",
        Some(12),
        basic_payload("hank", "agnes", "unlisted relay origin"),
    ));
    let resp = post_ingest(
        &client,
        &server.base_url,
        Some("relay"),
        Some("secret-relay-do-not-leak"),
        &forged_relay_origin,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // 3. Forged `_broker` sender.
    let forged_broker = IngestRequest::from(message_envelope(
        4,
        "laptop-1",
        "laptop-2",
        Some(13),
        basic_payload(BROKER_SYSTEM_SESSION_ID, "agnes", "fake alert"),
    ));
    let resp = post_ingest(
        &client,
        &server.base_url,
        Some("laptop-1"),
        Some("secret-l1-do-not-leak"),
        &forged_broker,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // 4. `@` inside `from_session`.
    let at_in_from = IngestRequest::from(message_envelope(
        5,
        "laptop-1",
        "laptop-2",
        Some(14),
        basic_payload("hank@laptop-3", "agnes", "nested at"),
    ));
    let resp = post_ingest(
        &client,
        &server.base_url,
        Some("laptop-1"),
        Some("secret-l1-do-not-leak"),
        &at_in_from,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // 5. Forged `agentelegraph.kind` metadata and reserved envelope metadata.
    let mut alert_meta_payload = basic_payload("hank", "agnes", "forged meta");
    alert_meta_payload.metadata.insert(
        ALERT_META_KIND_KEY.to_owned(),
        ALERT_KIND_UNREAD_TIMEOUT.to_owned(),
    );
    let resp = post_ingest(
        &client,
        &server.base_url,
        Some("laptop-1"),
        Some("secret-l1-do-not-leak"),
        &IngestRequest::from(message_envelope(
            6,
            "laptop-1",
            "laptop-2",
            Some(15),
            alert_meta_payload,
        )),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    let mut env_meta_payload = basic_payload("hank", "agnes", "forged envelope key");
    env_meta_payload
        .metadata
        .insert("from_session".to_owned(), "root".to_owned());
    let resp = post_ingest(
        &client,
        &server.base_url,
        Some("laptop-1"),
        Some("secret-l1-do-not-leak"),
        &IngestRequest::from(message_envelope(
            7,
            "laptop-1",
            "laptop-2",
            Some(16),
            env_meta_payload,
        )),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // 6. Non-local target_node on peer-mode daemon -> 403.
    let wrong_target = IngestRequest::from(message_envelope(
        8,
        "laptop-1",
        "laptop-3",
        Some(17),
        basic_payload("hank", "agnes", "wrong hop"),
    ));
    let resp = post_ingest(
        &client,
        &server.base_url,
        Some("laptop-1"),
        Some("secret-l1-do-not-leak"),
        &wrong_target,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // --- Destination policy.grants enforcement & non-disclosure ---
    // Denied remote sender -> existing secret target `vault-admin-99`.
    let denied_existing = IngestRequest::from(message_envelope(
        9,
        "laptop-1",
        "laptop-2",
        Some(18),
        basic_payload("hank", "vault-admin-99", "probe vault"),
    ));
    let resp_existing = post_ingest(
        &client,
        &server.base_url,
        Some("laptop-1"),
        Some("secret-l1-do-not-leak"),
        &denied_existing,
    )
    .await;
    assert_eq!(resp_existing.status(), StatusCode::FORBIDDEN);
    let body_existing = resp_existing.text().await.unwrap();
    assert!(!body_existing.contains("vault-admin-99"));

    // Denied remote sender -> nonexistent target (must be indistinguishable from existing target).
    let denied_missing = IngestRequest::from(message_envelope(
        10,
        "laptop-1",
        "laptop-2",
        Some(19),
        basic_payload("hank", "no-such-secret-88", "probe missing"),
    ));
    let resp_missing = post_ingest(
        &client,
        &server.base_url,
        Some("laptop-1"),
        Some("secret-l1-do-not-leak"),
        &denied_missing,
    )
    .await;
    assert_eq!(resp_missing.status(), StatusCode::FORBIDDEN);
    let body_missing = resp_missing.text().await.unwrap();
    assert!(!body_missing.contains("no-such-secret-88"));
    assert_eq!(body_existing, body_missing);

    // Remote `agnes@laptop-1` must NOT inherit local `agnes`'s `role:worker` binding!
    let remote_role_spoof = IngestRequest::from(message_envelope(
        11,
        "laptop-1",
        "laptop-2",
        Some(20),
        basic_payload("agnes", "vault-admin-99", "role spoof"),
    ));
    let resp = post_ingest(
        &client,
        &server.base_url,
        Some("laptop-1"),
        Some("secret-l1-do-not-leak"),
        &remote_role_spoof,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert!(!resp.text().await.unwrap().contains("vault-admin-99"));

    // Authorized remote sender targeting an unregistered local session -> 404 without listing peers.
    let missing_target = IngestRequest::from(message_envelope(
        12,
        "laptop-1",
        "laptop-2",
        Some(21),
        basic_payload("hank", "unregistered-peer", "nobody home"),
    ));
    let resp = post_ingest(
        &client,
        &server.base_url,
        Some("laptop-1"),
        Some("secret-l1-do-not-leak"),
        &missing_target,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let not_found_body = resp.text().await.unwrap();
    assert!(!not_found_body.contains("agnes"));
    assert!(!not_found_body.contains("vault-admin-99"));

    // Denied remote sender targeting an unregistered dormant `wake_command` identity must NOT
    // seed a dormant session row or invoke `wake_command`.
    let denied_dormant = IngestRequest::from(message_envelope(
        15,
        "laptop-1",
        "laptop-2",
        Some(24),
        basic_payload("hank", "dormant-secret-bot", "wake denied"),
    ));
    let resp_dormant = post_ingest(
        &client,
        &server.base_url,
        Some("laptop-1"),
        Some("secret-l1-do-not-leak"),
        &denied_dormant,
    )
    .await;
    assert_eq!(resp_dormant.status(), StatusCode::FORBIDDEN);
    assert!(
        !resp_dormant
            .text()
            .await
            .unwrap()
            .contains("dormant-secret-bot")
    );
    server.drain_wake_tasks().await;
    assert!(denied_wake_executor.calls.lock().await.is_empty());
    assert_eq!(
        server
            .broker
            .session_epoch(&SessionId::parse("dormant-secret-bot").unwrap())
            .await
            .unwrap(),
        None,
        "policy-denied ingest must not seed dormant static identity row"
    );

    // Zero rows must have been written across all failed auth/spoof/policy attempts.
    assert_eq!(total_message_count(&server).await, 0);
    assert!(
        server
            .broker
            .list_federation_outbox_entries(None, 100)
            .await
            .unwrap()
            .is_empty()
    );

    // Trusted relay forwarding allow-listed `laptop-1` origin matching `hank@laptop-1 -> role:worker` succeeds!
    let trusted_relay_req = IngestRequest::from(message_envelope(
        13,
        "laptop-1",
        "laptop-2",
        Some(22),
        basic_payload("hank", "agnes", "via trusted relay"),
    ));
    let ok_relay = post_ingest(
        &client,
        &server.base_url,
        Some("relay"),
        Some("secret-relay-do-not-leak"),
        &trusted_relay_req,
    )
    .await;
    assert_eq!(ok_relay.status(), StatusCode::OK);
    let ok_relay_body: IngestResponse = ok_relay.json().await.unwrap();
    assert!(ok_relay_body.accepted);
    assert!(!ok_relay_body.relayed);
    assert!(!ok_relay_body.deduplicated);
    assert!(ok_relay_body.remote_message_id.is_some());

    // Wildcard grant `*@laptop-3 -> agnes` succeeds!
    let wildcard_req = IngestRequest::from(message_envelope(
        14,
        "laptop-3",
        "laptop-2",
        Some(23),
        basic_payload("codex-worker", "agnes", "from laptop-3"),
    ));
    let ok_wild = post_ingest(
        &client,
        &server.base_url,
        Some("laptop-3"),
        Some("secret-l3-do-not-leak"),
        &wildcard_req,
    )
    .await;
    assert_eq!(ok_wild.status(), StatusCode::OK);
    assert_eq!(total_message_count(&server).await, 2);

    server.stop().await;
}

#[tokio::test]
async fn federation_ingest_wakes_wait_claude_channel_reply_waiter_and_wake_command_once() {
    let client = localhost_http_client();
    let clock = Arc::new(ManualClock::from_millis(100_000).unwrap());
    let wake_executor = Arc::new(CapturingWakeExecutor::default());

    let fed = make_federation_config(
        "laptop-2",
        FederationMode::Peer,
        vec![make_peer("laptop-1", "secret-l1", false, &[])],
    );
    let bot_secret = SessionSecret::parse("bot-secret").unwrap();
    let static_identities = BTreeMap::from([(
        SessionId::parse("wake-bot").unwrap(),
        ResolvedStaticIdentity {
            secret: bot_secret,
            secret_env: None,
            allow_takeover: true,
            description: Some("dormant bot".to_owned()),
            roles: BTreeSet::new(),
            wake: Some(ResolvedWakeConfig {
                command: vec!["echo".to_owned(), "wake".to_owned()],
                cooldown_seconds: 30,
                timeout_seconds: 60,
                working_dir: None,
            }),
        },
    )]);

    let server = TestServer::start_in_memory_with_broker_options(
        None,
        TestServer::default_broker_options()
            .with_clock(clock)
            .with_federation(fed)
            .with_static_identities(static_identities)
            .with_wake_executor(wake_executor.clone()),
    )
    .await;

    // 1. Parked `POST /messages/wait` listener wakes immediately on fresh ingest,
    //    stores `from_session = "hank@laptop-1"`, and fires ZERO wakeups on duplicate replay.
    let agnes_secret = register_http_session(&client, &server.base_url, "agnes", None).await;
    let wait_client = localhost_http_client();
    let wait_url = format!("{}/messages/wait", server.base_url);
    let agnes_secret_for_wait = agnes_secret.clone();
    let wait_task = tokio::spawn(async move {
        let resp = wait_client
            .post(wait_url)
            .json(&WaitForMessageRequest {
                session_id: Some("agnes".to_owned()),
                session_secret: Some(agnes_secret_for_wait),
                timeout_seconds: Some(5),
                ..WaitForMessageRequest::default()
            })
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        resp.json::<WaitForMessageResponse>().await.unwrap()
    });

    crate::common::wait_until(Duration::from_secs(2), "agnes waiter registration", || {
        let broker = server.broker.clone();
        async move { broker.has_active_listener(&SessionId::parse("agnes").unwrap()) }
    })
    .await;

    let mut payload1 = basic_payload("hank", "agnes", "Wake parked waiter");
    payload1
        .metadata
        .insert("trace".to_owned(), "t1".to_owned());
    let req1 = IngestRequest::from(message_envelope(
        101,
        "laptop-1",
        "laptop-2",
        Some(77),
        payload1,
    ));
    let ingest1 = post_ingest(
        &client,
        &server.base_url,
        Some("laptop-1"),
        Some("secret-l1"),
        &req1,
    )
    .await;
    assert_eq!(ingest1.status(), StatusCode::OK);
    let ingest1_body: IngestResponse = ingest1.json().await.unwrap();
    assert!(ingest1_body.accepted);
    assert!(!ingest1_body.relayed);
    assert!(!ingest1_body.deduplicated);
    let remote_msg_id = ingest1_body.remote_message_id.unwrap();

    let drained = tokio::time::timeout(Duration::from_secs(3), wait_task)
        .await
        .expect("parked wait listener must wake immediately")
        .unwrap();
    assert!(!drained.timed_out);
    assert_eq!(drained.messages.len(), 1);
    let delivered = &drained.messages[0];
    assert_eq!(delivered.id, remote_msg_id);
    assert_eq!(delivered.from_session.as_str(), "hank@laptop-1");
    assert_eq!(delivered.to_session.as_str(), "agnes");
    assert_eq!(delivered.thread_id.as_deref(), Some("deploy"));
    assert_eq!(delivered.body.as_deref(), Some("Wake parked waiter"));
    assert_eq!(
        delivered.metadata.get("trace").map(String::as_str),
        Some("t1")
    );
    let stored_record = server
        .broker
        .get_message(
            Some("agnes"),
            Some(&agnes_secret),
            remote_msg_id.as_i64(),
            None,
        )
        .await
        .unwrap()
        .message;
    assert_eq!(stored_record.origin_node, Some(node("laptop-1")));
    assert_eq!(
        stored_record.origin_message_id,
        Some(MessageId::new(77).unwrap())
    );
    assert_eq!(stored_record.envelope_id, Some(envelope_id(101)));

    // Duplicate replay returns `deduplicated: true` with the same remote_message_id and fires ZERO wakeups.
    let (bridge_tx, mut bridge_rx) = mpsc::channel(4);
    server.broker.push_channels().register(
        SessionId::parse("agnes").unwrap(),
        PushDriver::LocalEventBridge(bridge_tx),
    );
    let replay1 = post_ingest(
        &client,
        &server.base_url,
        Some("laptop-1"),
        Some("secret-l1"),
        &req1,
    )
    .await;
    assert_eq!(replay1.status(), StatusCode::OK);
    let replay1_body: IngestResponse = replay1.json().await.unwrap();
    assert!(replay1_body.accepted);
    assert!(!replay1_body.relayed);
    assert!(replay1_body.deduplicated);
    assert_eq!(replay1_body.remote_message_id, Some(remote_msg_id));
    assert!(
        tokio::time::timeout(Duration::from_millis(80), bridge_rx.recv())
            .await
            .is_err(),
        "duplicate replay must not trigger push notification"
    );

    // 2. Scoped `wait_reply_seconds` reply waiter wakes with strict precedence over push/general
    //    listeners on fresh ingest and ignores duplicate replay.
    {
        let reply_guard = server.broker.wakeup_hub().register_reply_waiter(
            &SessionId::parse("agnes").unwrap(),
            &SessionId::parse("hank@laptop-1").unwrap(),
            Some("reply-thread"),
        );
        let reply_notified = reply_guard.notifier().notified();
        tokio::pin!(reply_notified);
        reply_notified.as_mut().enable();

        let mut reply_payload = basic_payload("hank", "agnes", "Correlated cross-node reply");
        reply_payload.thread_id = Some("reply-thread".to_owned());
        let req_reply = IngestRequest::from(message_envelope(
            102,
            "laptop-1",
            "laptop-2",
            Some(78),
            reply_payload,
        ));
        let resp_reply = post_ingest(
            &client,
            &server.base_url,
            Some("laptop-1"),
            Some("secret-l1"),
            &req_reply,
        )
        .await;
        assert_eq!(resp_reply.status(), StatusCode::OK);
        tokio::time::timeout(Duration::from_secs(1), &mut reply_notified)
            .await
            .expect("scoped reply waiter must wake immediately on matching federated reply");
        // Because scoped reply waiter claimed precedence, LocalEventBridge must not receive a duplicate push.
        assert!(
            tokio::time::timeout(Duration::from_millis(80), bridge_rx.recv())
                .await
                .is_err(),
            "scoped reply waiter must take precedence over push channel"
        );
        // Replay of the correlated reply must NOT re-trigger the scoped reply waiter.
        let replay_notified = reply_guard.notifier().notified();
        tokio::pin!(replay_notified);
        replay_notified.as_mut().enable();
        let replay_reply = post_ingest(
            &client,
            &server.base_url,
            Some("laptop-1"),
            Some("secret-l1"),
            &req_reply,
        )
        .await;
        assert_eq!(replay_reply.status(), StatusCode::OK);
        assert!(
            replay_reply
                .json::<IngestResponse>()
                .await
                .unwrap()
                .deduplicated
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(80), &mut replay_notified)
                .await
                .is_err(),
            "duplicate replay must not re-wake scoped reply waiter"
        );
    }

    // 3. Real Claude Code MCP Channel (`notifications/claude/channel`) receives fresh federated
    //    ingest over SSE and receives zero duplicate notifications on replay.
    let (mut mcp_client, _init) =
        McpHttpClient::connect(format!("{}/mcp", server.base_url), "claude-code")
            .await
            .unwrap();
    let _claude_reg = mcp_client
        .call_tool(
            "register",
            json!({
                "session_id": "claude-dest",
                "vendor": "claude-code",
                "workspace": "/repo",
                "supports_claude_channel": true
            }),
        )
        .await
        .unwrap();
    let claude_sse = mcp_client.open_sse_stream().await.unwrap();
    let (sse_tx, mut sse_rx) = mpsc::channel::<Value>(8);
    let sse_reader = tokio::spawn(async move {
        let mut stream = claude_sse.bytes_stream();
        let mut buffer = String::new();
        while let Some(chunk) = stream.next().await {
            let bytes = chunk.unwrap();
            buffer.push_str(&String::from_utf8_lossy(&bytes));
            while let Some(newline_idx) = buffer.find('\n') {
                let line = buffer[..newline_idx].trim().to_owned();
                buffer.drain(..=newline_idx);
                if let Some(data) = line.strip_prefix("data:")
                    && let Ok(val) = serde_json::from_str::<Value>(data.trim())
                    && val["method"] == "notifications/claude/channel"
                {
                    let _ = sse_tx.send(val).await;
                }
            }
        }
    });

    crate::common::wait_until(Duration::from_secs(2), "claude channel subscriber", || {
        let broker = server.broker.clone();
        async move {
            broker
                .push_channels()
                .has_subscriber(&SessionId::parse("claude-dest").unwrap())
        }
    })
    .await;

    let req_claude = IngestRequest::from(message_envelope(
        103,
        "laptop-1",
        "laptop-2",
        Some(79),
        basic_payload("hank", "claude-dest", "Push to Claude channel"),
    ));
    let resp_claude = post_ingest(
        &client,
        &server.base_url,
        Some("laptop-1"),
        Some("secret-l1"),
        &req_claude,
    )
    .await;
    assert_eq!(resp_claude.status(), StatusCode::OK);
    let claude_ingest: IngestResponse = resp_claude.json().await.unwrap();
    assert!(!claude_ingest.deduplicated);

    let event = tokio::time::timeout(Duration::from_secs(3), sse_rx.recv())
        .await
        .expect("Claude SSE channel must receive federated message")
        .unwrap();
    assert_eq!(event["params"]["meta"]["from_session"], "hank@laptop-1");
    assert_eq!(event["params"]["meta"]["to_session"], "claude-dest");
    assert!(
        event["params"]["content"]
            .as_str()
            .unwrap()
            .contains("Push to Claude channel")
    );

    // Duplicate replay must not push a second Claude channel notification.
    let replay_claude = post_ingest(
        &client,
        &server.base_url,
        Some("laptop-1"),
        Some("secret-l1"),
        &req_claude,
    )
    .await;
    assert_eq!(replay_claude.status(), StatusCode::OK);
    assert!(
        replay_claude
            .json::<IngestResponse>()
            .await
            .unwrap()
            .deduplicated
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), sse_rx.recv())
            .await
            .is_err(),
        "duplicate replay must not push duplicate Claude channel notification"
    );
    sse_reader.abort();

    // 4. Cold-start dormant `wake_command` identity seeds on first ingest, fires wake_command once,
    //    and fires zero duplicate wakes on replay.
    let req_wake = IngestRequest::from(message_envelope(
        104,
        "laptop-1",
        "laptop-2",
        Some(80),
        basic_payload("hank", "wake-bot", "Wake dormant bot"),
    ));
    let resp_wake = post_ingest(
        &client,
        &server.base_url,
        Some("laptop-1"),
        Some("secret-l1"),
        &req_wake,
    )
    .await;
    assert_eq!(resp_wake.status(), StatusCode::OK);
    let wake_ingest: IngestResponse = resp_wake.json().await.unwrap();
    assert!(!wake_ingest.deduplicated);
    server.drain_wake_tasks().await;

    {
        let calls = wake_executor.calls.lock().await;
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].session_id.as_str(), "wake-bot");
        assert_eq!(calls[0].from_session.as_str(), "hank@laptop-1");
        assert_eq!(calls[0].message_id, wake_ingest.remote_message_id.unwrap());
    }

    let replay_wake = post_ingest(
        &client,
        &server.base_url,
        Some("laptop-1"),
        Some("secret-l1"),
        &req_wake,
    )
    .await;
    assert_eq!(replay_wake.status(), StatusCode::OK);
    let replay_wake_body: IngestResponse = replay_wake.json().await.unwrap();
    assert!(replay_wake_body.deduplicated);
    assert_eq!(
        replay_wake_body.remote_message_id,
        wake_ingest.remote_message_id
    );
    server.drain_wake_tasks().await;
    assert_eq!(
        wake_executor.calls.lock().await.len(),
        1,
        "duplicate replay must not invoke wake_command a second time"
    );

    server.stop().await;
}

#[tokio::test]
async fn relay_mode_custody_deduplicates_isolates_pull_redelivers_unacked_and_honors_ack() {
    let client = localhost_http_client();
    let fed = make_federation_config(
        "relay",
        FederationMode::Relay,
        vec![
            make_peer("laptop-1", "secret-l1", false, &[]),
            make_peer("laptop-2", "secret-l2", false, &[]),
            make_peer("laptop-3", "secret-l3", false, &[]),
        ],
    );
    let server = TestServer::start_in_memory_with_broker_options(
        None,
        TestServer::default_broker_options().with_federation(fed),
    )
    .await;

    // 1. Relay rejects self-loop, unknown downstream peer, forged origin_node, and spoofed message fields.
    let self_loop = IngestRequest::from(message_envelope(
        201,
        "laptop-1",
        "laptop-1",
        Some(1),
        basic_payload("hank", "agnes", "loop"),
    ));
    assert_eq!(
        post_ingest(
            &client,
            &server.base_url,
            Some("laptop-1"),
            Some("secret-l1"),
            &self_loop,
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );

    let unknown_downstream = IngestRequest::from(message_envelope(
        202,
        "laptop-1",
        "laptop-9",
        Some(2),
        basic_payload("hank", "agnes", "unknown peer"),
    ));
    assert_eq!(
        post_ingest(
            &client,
            &server.base_url,
            Some("laptop-1"),
            Some("secret-l1"),
            &unknown_downstream,
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );

    let forged_relay_origin = IngestRequest::from(message_envelope(
        203,
        "laptop-3",
        "laptop-2",
        Some(3),
        basic_payload("hank", "agnes", "spoofed origin on relay"),
    ));
    assert_eq!(
        post_ingest(
            &client,
            &server.base_url,
            Some("laptop-1"),
            Some("secret-l1"),
            &forged_relay_origin,
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );

    let spoofed_broker = IngestRequest::from(message_envelope(
        204,
        "laptop-1",
        "laptop-2",
        Some(4),
        basic_payload(BROKER_SYSTEM_SESSION_ID, "agnes", "spoofed broker on relay"),
    ));
    assert_eq!(
        post_ingest(
            &client,
            &server.base_url,
            Some("laptop-1"),
            Some("secret-l1"),
            &spoofed_broker,
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );

    assert_eq!(total_message_count(&server).await, 0);
    assert!(
        server
            .broker
            .list_federation_outbox_entries(None, 100)
            .await
            .unwrap()
            .is_empty()
    );

    // 2. Valid relay custody ingest returns 202 Accepted, writes to federation_outbox with zero
    //    local `messages` rows, and wakes the relay outbox notifier.
    let notify = server.broker.federation_outbox_notify();
    let notified = notify.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();

    let env_for_l2_first = message_envelope(
        210,
        "laptop-1",
        "laptop-2",
        Some(10),
        basic_payload("hank", "agnes", "First buffered message"),
    );
    let resp1 = post_ingest(
        &client,
        &server.base_url,
        Some("laptop-1"),
        Some("secret-l1"),
        &IngestRequest::from(env_for_l2_first.clone()),
    )
    .await;
    assert_eq!(resp1.status(), StatusCode::ACCEPTED);
    let body1: IngestResponse = resp1.json().await.unwrap();
    assert_eq!(body1, IngestResponse::relayed(false));
    tokio::time::timeout(Duration::from_secs(1), &mut notified)
        .await
        .expect("relay custody ingest must signal federation_outbox_notify");

    // Duplicate replay returns 202 Accepted with deduplicated: true and does not insert a second row.
    let replay1 = post_ingest(
        &client,
        &server.base_url,
        Some("laptop-1"),
        Some("secret-l1"),
        &IngestRequest::from(env_for_l2_first.clone()),
    )
    .await;
    assert_eq!(replay1.status(), StatusCode::ACCEPTED);
    assert_eq!(
        replay1.json::<IngestResponse>().await.unwrap(),
        IngestResponse::relayed(true)
    );

    // Enqueue a second envelope (`revoke` tombstone for an already-delivered message not buffered
    // on this relay, so relay queues it onward) for `laptop-2` and one for `laptop-3`.
    let env_for_l2_second = FederationEnvelope::for_revoke(
        envelope_id(211),
        node("laptop-1"),
        node("laptop-2"),
        Some(MessageId::new(10).unwrap()),
        &agentelegraph::protocol::http::FederationRevokePayload {
            original_envelope_id: envelope_id(999),
            revoked_at: TimestampMs::new(1_700_000_005_000).unwrap(),
            action: agentelegraph::protocol::http::FederationRevokeAction::Request,
        },
    )
    .unwrap();
    let resp2 = post_ingest(
        &client,
        &server.base_url,
        Some("laptop-1"),
        Some("secret-l1"),
        &IngestRequest::from(env_for_l2_second.clone()),
    )
    .await;
    assert_eq!(resp2.status(), StatusCode::ACCEPTED);

    let env_for_l3 = message_envelope(
        212,
        "laptop-1",
        "laptop-3",
        Some(11),
        basic_payload("hank", "codex", "Private for laptop-3"),
    );
    let resp3 = post_ingest(
        &client,
        &server.base_url,
        Some("laptop-1"),
        Some("secret-l1"),
        &IngestRequest::from(env_for_l3.clone()),
    )
    .await;
    assert_eq!(resp3.status(), StatusCode::ACCEPTED);

    // Zero local messages written on relay; exactly 3 pending rows in federation_outbox.
    assert_eq!(total_message_count(&server).await, 0);
    let outbox_rows = server
        .broker
        .list_federation_outbox_entries(Some(FederationOutboxState::Pending), 100)
        .await
        .unwrap();
    assert_eq!(outbox_rows.len(), 3);
    let l3_outbox_id: OutboxId = outbox_rows
        .iter()
        .find(|row| row.target_node == node("laptop-3"))
        .unwrap()
        .id;

    // 3. `laptop-2` pulls with limit=1 -> sees ONLY its own first envelope with `has_more: true`.
    let pull_page1 = post_pull(
        &client,
        &server.base_url,
        "laptop-2",
        "secret-l2",
        &PullRequest {
            limit: Some(1),
            ..PullRequest::default()
        },
    )
    .await;
    assert_eq!(pull_page1.status(), StatusCode::OK);
    let page1: PullResponse = pull_page1.json().await.unwrap();
    assert_eq!(page1.envelopes.len(), 1);
    assert!(page1.has_more);
    assert_eq!(page1.envelopes[0].envelope.target_node, node("laptop-2"));
    assert_eq!(page1.envelopes[0].envelope.envelope_id, envelope_id(210));
    let l2_first_outbox_id = page1.envelopes[0].outbox_id;

    // 4. Simulate crash before ack: pulling again without ack redelivers BOTH `laptop-2` envelopes
    //    and NEVER leaks `laptop-3`'s envelope.
    let pull_retry = post_pull(
        &client,
        &server.base_url,
        "laptop-2",
        "secret-l2",
        &PullRequest::default(),
    )
    .await;
    assert_eq!(pull_retry.status(), StatusCode::OK);
    let retry_body: PullResponse = pull_retry.json().await.unwrap();
    assert_eq!(retry_body.envelopes.len(), 2);
    assert!(!retry_body.has_more);
    assert_eq!(retry_body.envelopes[0].outbox_id, l2_first_outbox_id);
    assert_eq!(retry_body.envelopes[1].envelope, env_for_l2_second);
    let l2_second_outbox_id = retry_body.envelopes[1].outbox_id;

    // 5. Cross-peer ack isolation: `laptop-2` trying to ack `laptop-3`'s outbox_id acks 0 rows.
    let cross_ack = post_pull_ack(
        &client,
        &server.base_url,
        "laptop-2",
        "secret-l2",
        &PullAckRequest {
            outbox_ids: vec![l3_outbox_id],
        },
    )
    .await;
    assert_eq!(cross_ack.status(), StatusCode::OK);
    assert_eq!(
        cross_ack.json::<PullAckResponse>().await.unwrap(),
        PullAckResponse { acked_count: 0 }
    );

    // 6. Explicit ack via `POST /federation/pull/ack` stops redelivery of the first envelope.
    let ack1 = post_pull_ack(
        &client,
        &server.base_url,
        "laptop-2",
        "secret-l2",
        &PullAckRequest {
            outbox_ids: vec![l2_first_outbox_id],
        },
    )
    .await;
    assert_eq!(ack1.status(), StatusCode::OK);
    assert_eq!(
        ack1.json::<PullAckResponse>().await.unwrap(),
        PullAckResponse { acked_count: 1 }
    );
    // Re-acking the same ID is idempotent (acked_count: 0).
    let ack1_repeat = post_pull_ack(
        &client,
        &server.base_url,
        "laptop-2",
        "secret-l2",
        &PullAckRequest {
            outbox_ids: vec![l2_first_outbox_id],
        },
    )
    .await;
    assert_eq!(
        ack1_repeat.json::<PullAckResponse>().await.unwrap(),
        PullAckResponse { acked_count: 0 }
    );

    // Next pull for `laptop-2` returns only the second envelope.
    let pull_remaining = post_pull(
        &client,
        &server.base_url,
        "laptop-2",
        "secret-l2",
        &PullRequest::default(),
    )
    .await;
    let remaining: PullResponse = pull_remaining.json().await.unwrap();
    assert_eq!(remaining.envelopes.len(), 1);
    assert_eq!(remaining.envelopes[0].outbox_id, l2_second_outbox_id);
    assert!(!remaining.has_more);

    // 7. Piggybacked `ack_outbox_ids` on `POST /federation/pull` confirms the second envelope cleanly.
    let pull_with_ack = post_pull(
        &client,
        &server.base_url,
        "laptop-2",
        "secret-l2",
        &PullRequest {
            ack_outbox_ids: vec![l2_second_outbox_id],
            ..PullRequest::default()
        },
    )
    .await;
    assert_eq!(pull_with_ack.status(), StatusCode::OK);
    let done_l2: PullResponse = pull_with_ack.json().await.unwrap();
    assert!(done_l2.envelopes.is_empty());
    assert!(!done_l2.has_more);
    assert_eq!(done_l2.acked_count, 1);

    // 8. `laptop-3`'s buffered envelope survived untouched and drains cleanly for `laptop-3`.
    let pull_l3 = post_pull(
        &client,
        &server.base_url,
        "laptop-3",
        "secret-l3",
        &PullRequest::default(),
    )
    .await;
    assert_eq!(pull_l3.status(), StatusCode::OK);
    let l3_body: PullResponse = pull_l3.json().await.unwrap();
    assert_eq!(l3_body.envelopes.len(), 1);
    assert_eq!(l3_body.envelopes[0].outbox_id, l3_outbox_id);
    assert_eq!(l3_body.envelopes[0].envelope, env_for_l3);

    // 9. Unauthorized pull request fails closed with 401.
    let unauth_pull = post_pull(
        &client,
        &server.base_url,
        "laptop-3",
        "secret-l2",
        &PullRequest::default(),
    )
    .await;
    assert_eq!(unauth_pull.status(), StatusCode::UNAUTHORIZED);

    server.stop().await;
}

struct FederatedSqliteNode {
    addr: SocketAddr,
    base_url: String,
    broker: BrokerService,
    shutdown_tx: Option<oneshot::Sender<()>>,
    handle: tokio::task::JoinHandle<()>,
}

impl FederatedSqliteNode {
    async fn start(
        bind_addr: SocketAddr,
        db_path: &Path,
        federation: ResolvedFederationConfig,
        policy: Option<PolicyConfig>,
        run_forwarder: bool,
        pull_batch_limit: Option<usize>,
    ) -> Self {
        let listener = TcpListener::bind(bind_addr).await.unwrap();
        Self::start_with_listener(
            listener,
            db_path,
            federation,
            policy,
            run_forwarder,
            pull_batch_limit,
        )
        .await
    }

    async fn start_with_listener(
        listener: TcpListener,
        db_path: &Path,
        federation: ResolvedFederationConfig,
        policy: Option<PolicyConfig>,
        run_forwarder: bool,
        pull_batch_limit: Option<usize>,
    ) -> Self {
        let addr = listener.local_addr().unwrap();
        let flags = FlagOverrides {
            host: Some("127.0.0.1".to_owned()),
            port: Some(addr.port()),
            db_path: Some(db_path.display().to_string()),
            ..FlagOverrides::default()
        };
        let config = load_config(None, &BTreeMap::new(), &flags).unwrap().config;
        let store = SqliteStore::open(
            db_path,
            config.storage.busy_timeout_ms,
            config.storage.synchronous,
        )
        .unwrap();

        let mut options = BrokerOptions::new(config.sessions.clone(), config.display.clone())
            .with_messages_config(config.messages.clone())
            .with_timing_dir(None)
            .with_wake_endpoint(WakeEndpoint::from_socket_addr(addr))
            .with_federation(federation);
        if let Some(policy_cfg) = policy {
            options = options.with_policy(policy_cfg);
        }
        let broker = BrokerService::with_options(Box::new(store), options);

        let mut tasks = Vec::new();
        if run_forwarder {
            match pull_batch_limit {
                Some(limit) => {
                    let forwarder = FederationForwarder::new(broker.clone())
                        .unwrap()
                        .expect("federation enabled")
                        .with_pull_batch_limit(limit);
                    tasks.push(BackgroundTask::new("federation-forwarder", move |cancel| {
                        forwarder.spawn(cancel)
                    }));
                }
                None => {
                    tasks.push(federation_forwarder_task(&broker));
                }
            }
        }

        let server_broker = broker.clone();
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            serve_with_background_tasks(
                listener,
                server_broker,
                &config,
                Some(DEFAULT_SSE_KEEP_ALIVE),
                tasks,
                async move {
                    let _ = shutdown_rx.await;
                },
            )
            .await
            .unwrap();
        });

        let health_client = BrokerClient::from_socket_addr(addr, Duration::from_secs(2)).unwrap();
        health_client
            .wait_for_healthz(Duration::from_secs(3))
            .await
            .unwrap();

        Self {
            addr,
            base_url: format!("http://{addr}"),
            broker,
            shutdown_tx: Some(shutdown_tx),
            handle,
        }
    }

    async fn stop(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        tokio::time::timeout(Duration::from_secs(3), self.handle)
            .await
            .expect("federated node must shut down cleanly within 3s")
            .unwrap();
    }
}

fn make_peer_at(
    id: &str,
    addr: SocketAddr,
    secret: &str,
    via: Option<&str>,
    trusted_relay: bool,
    relay_for: &[&str],
) -> ResolvedFederationPeer {
    ResolvedFederationPeer {
        node_id: node(id),
        url: Url::parse(&format!("http://{addr}")).unwrap(),
        secret: SessionSecret::parse(secret).unwrap(),
        secret_env: None,
        via: via.map(node),
        trusted_relay,
        relay_for_nodes: relay_for.iter().map(|n| node(n)).collect::<BTreeSet<_>>(),
    }
}

async fn send_http_message(
    client: &reqwest::Client,
    base_url: &str,
    from_session: &str,
    secret: &str,
    to_session: &str,
    thread_id: Option<&str>,
    body: &str,
) -> SendMessageResponse {
    let resp = client
        .post(format!("{base_url}/messages/send"))
        .json(&SendMessageRequest {
            from_session: Some(from_session.to_owned()),
            session_secret: Some(secret.to_owned()),
            to_session: Some(to_session.to_owned()),
            thread_id: thread_id.map(str::to_owned),
            body: body.to_owned(),
            ..SendMessageRequest::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    resp.json::<SendMessageResponse>().await.unwrap()
}

async fn drain_http_messages(
    client: &reqwest::Client,
    base_url: &str,
    session_id: &str,
    secret: &str,
) -> WaitForMessageResponse {
    let resp = client
        .post(format!("{base_url}/messages/wait"))
        .json(&WaitForMessageRequest {
            session_id: Some(session_id.to_owned()),
            session_secret: Some(secret.to_owned()),
            timeout_seconds: Some(0),
            ..WaitForMessageRequest::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    resp.json::<WaitForMessageResponse>().await.unwrap()
}

#[tokio::test]
async fn direct_partition_buffers_in_sqlite_and_forwards_automatically_when_peer_starts() {
    let client = localhost_http_client();
    let tmp = tempfile::tempdir().unwrap();
    let l1_db = tmp.path().join("laptop-1.sqlite3");
    let l2_db = tmp.path().join("laptop-2.sqlite3");

    // 1. Seed `agnes` on `laptop-2`'s SQLite DB, record its bound port, then shut `laptop-2` down
    //    so `laptop-2` is offline while `laptop-1` sends.
    let l2_seed_cfg = ResolvedFederationConfig {
        local_node: node("laptop-2"),
        mode: FederationMode::Peer,
        peers: BTreeMap::new(),
        default_relay: None,
        max_concurrent_peers: 4,
        request_timeout_ms: 1_500,
        initial_backoff_ms: 40,
        max_backoff_ms: 80,
        relay_pull_interval_seconds: 30,
    };
    let l2_initial = FederatedSqliteNode::start(
        "127.0.0.1:0".parse().unwrap(),
        &l2_db,
        l2_seed_cfg,
        None,
        false,
        None,
    )
    .await;
    let l2_addr = l2_initial.addr;
    let agnes_secret = register_http_session(&client, &l2_initial.base_url, "agnes", None).await;
    l2_initial.stop().await;

    // 2. Start `laptop-1` with supervised `federation_forwarder_task` targeting offline `laptop-2`.
    let l1_fed = ResolvedFederationConfig {
        local_node: node("laptop-1"),
        mode: FederationMode::Peer,
        peers: BTreeMap::from([(
            node("laptop-2"),
            make_peer_at("laptop-2", l2_addr, "shared-l1-l2", None, false, &[]),
        )]),
        default_relay: None,
        max_concurrent_peers: 4,
        request_timeout_ms: 1_500,
        initial_backoff_ms: 40,
        max_backoff_ms: 80,
        relay_pull_interval_seconds: 30,
    };
    let laptop1 = FederatedSqliteNode::start(
        "127.0.0.1:0".parse().unwrap(),
        &l1_db,
        l1_fed,
        None,
        true,
        None,
    )
    .await;
    let l1_addr = laptop1.addr;
    let hank_secret = register_http_session(&client, &laptop1.base_url, "hank", None).await;

    let sent = send_http_message(
        &client,
        &laptop1.base_url,
        "hank",
        &hank_secret,
        "agnes@laptop-2",
        Some("partition-thread"),
        "buffered during partition",
    )
    .await;
    let sent_msg = sent.message.expect("single federated send returns summary");
    assert_eq!(sent_msg.status, DeliveryStatus::QueuedForPeer);

    // Wait for at least one retryable attempt while `laptop-2` is down.
    wait_until(
        Duration::from_secs(3),
        "laptop-1 outbox retry attempt while laptop-2 is offline",
        || {
            let broker = laptop1.broker.clone();
            async move {
                let rows = broker
                    .list_federation_outbox_entries(Some(FederationOutboxState::Pending), 10)
                    .await
                    .unwrap();
                rows.len() == 1 && rows[0].attempts >= 1 && rows[0].last_error.is_some()
            }
        },
    )
    .await;

    // Origin local message must still be `queued_for_peer`.
    let mid_record = laptop1
        .broker
        .get_message(Some("hank"), Some(&hank_secret), sent_msg.id.as_i64(), None)
        .await
        .unwrap()
        .message;
    assert_eq!(mid_record.status, DeliveryStatus::QueuedForPeer);

    // 3. Restart `laptop-2` on the same port and SQLite file with `laptop-1` configured as peer.
    let l2_fed = ResolvedFederationConfig {
        local_node: node("laptop-2"),
        mode: FederationMode::Peer,
        peers: BTreeMap::from([(
            node("laptop-1"),
            make_peer_at("laptop-1", l1_addr, "shared-l1-l2", None, false, &[]),
        )]),
        default_relay: None,
        max_concurrent_peers: 4,
        request_timeout_ms: 1_500,
        initial_backoff_ms: 40,
        max_backoff_ms: 80,
        relay_pull_interval_seconds: 30,
    };
    let laptop2 = FederatedSqliteNode::start(l2_addr, &l2_db, l2_fed, None, true, None).await;

    // 4. `laptop-1`'s forwarder automatically delivers to `laptop-2`, marking outbox `delivered`
    //    and transitioning `laptop-1`'s local mirror `queued_for_peer` -> `pending`.
    wait_until(
        Duration::from_secs(3),
        "laptop-1 outbox delivered after laptop-2 restart",
        || {
            let broker = laptop1.broker.clone();
            async move {
                let rows = broker
                    .list_federation_outbox_entries(Some(FederationOutboxState::Delivered), 10)
                    .await
                    .unwrap();
                rows.len() == 1
            }
        },
    )
    .await;

    let updated_origin = laptop1
        .broker
        .get_message(Some("hank"), Some(&hank_secret), sent_msg.id.as_i64(), None)
        .await
        .unwrap()
        .message;
    assert_eq!(updated_origin.status, DeliveryStatus::Pending);

    // `agnes` on `laptop-2` receives the message exactly once with qualified sender `hank@laptop-1`.
    let drained_l2 = drain_http_messages(&client, &laptop2.base_url, "agnes", &agnes_secret).await;
    assert_eq!(drained_l2.messages.len(), 1);
    assert_eq!(
        drained_l2.messages[0].from_session.as_str(),
        "hank@laptop-1"
    );
    assert_eq!(drained_l2.messages[0].to_session.as_str(), "agnes");
    assert_eq!(
        drained_l2.messages[0].thread_id.as_deref(),
        Some("partition-thread")
    );
    assert_eq!(
        drained_l2.messages[0].body.as_deref(),
        Some("buffered during partition")
    );

    // 5. Bidirectional reply: `agnes` replies directly to `from_session` (`hank@laptop-1`).
    let reply_sent = send_http_message(
        &client,
        &laptop2.base_url,
        "agnes",
        &agnes_secret,
        drained_l2.messages[0].from_session.as_str(),
        Some("partition-thread"),
        "back online and received",
    )
    .await;
    assert_eq!(
        reply_sent.message.unwrap().status,
        DeliveryStatus::QueuedForPeer
    );

    wait_until(
        Duration::from_secs(3),
        "hank on laptop-1 receives reply from laptop-2",
        || {
            let broker = laptop2.broker.clone();
            async move {
                let rows = broker
                    .list_federation_outbox_entries(Some(FederationOutboxState::Delivered), 10)
                    .await
                    .unwrap();
                rows.iter()
                    .any(|row| row.envelope_kind == FederationEnvelopeKind::Message)
                    && rows
                        .iter()
                        .any(|row| row.envelope_kind == FederationEnvelopeKind::DeliveryReceipt)
            }
        },
    )
    .await;

    let drained_l1 = drain_http_messages(&client, &laptop1.base_url, "hank", &hank_secret).await;
    assert_eq!(drained_l1.messages.len(), 1);
    assert_eq!(
        drained_l1.messages[0].from_session.as_str(),
        "agnes@laptop-2"
    );
    assert_eq!(
        drained_l1.messages[0].body.as_deref(),
        Some("back online and received")
    );

    laptop2.stop().await;
    laptop1.stop().await;
}

#[tokio::test]
async fn disjoint_laptop_sleep_windows_deliver_via_relay_and_startup_pull() {
    let client = localhost_http_client();
    let tmp = tempfile::tempdir().unwrap();
    let l1_db = tmp.path().join("laptop-1.sqlite3");
    let l2_db = tmp.path().join("laptop-2.sqlite3");
    let relay_db = tmp.path().join("relay.sqlite3");

    // 1. Seed `agnes` on `laptop-2`'s SQLite DB, capture `l2_addr`, and shut `laptop-2` down.
    let l2_seed_cfg = ResolvedFederationConfig {
        local_node: node("laptop-2"),
        mode: FederationMode::Peer,
        peers: BTreeMap::new(),
        default_relay: None,
        max_concurrent_peers: 4,
        request_timeout_ms: 1_500,
        initial_backoff_ms: 50,
        max_backoff_ms: 100,
        relay_pull_interval_seconds: 60,
    };
    let l2_seed = FederatedSqliteNode::start(
        "127.0.0.1:0".parse().unwrap(),
        &l2_db,
        l2_seed_cfg,
        None,
        false,
        None,
    )
    .await;
    let l2_addr = l2_seed.addr;
    let agnes_secret = register_http_session(&client, &l2_seed.base_url, "agnes", None).await;
    l2_seed.stop().await;

    // 2. Start `relay` in `federation.mode: relay` with a LONG push backoff (30s) so this test
    //    proves `laptop-2`'s immediate startup `POST /federation/pull` drains buffered messages
    //    without waiting for relay push backoff timers.
    let relay_fed = ResolvedFederationConfig {
        local_node: node("relay"),
        mode: FederationMode::Relay,
        peers: BTreeMap::from([
            (
                node("laptop-1"),
                make_peer_at(
                    "laptop-1",
                    "127.0.0.1:1".parse().unwrap(),
                    "secret-l1-relay",
                    None,
                    false,
                    &[],
                ),
            ),
            (
                node("laptop-2"),
                make_peer_at("laptop-2", l2_addr, "secret-l2-relay", None, false, &[]),
            ),
        ]),
        default_relay: None,
        max_concurrent_peers: 4,
        request_timeout_ms: 1_500,
        initial_backoff_ms: 30_000,
        max_backoff_ms: 30_000,
        relay_pull_interval_seconds: 60,
    };
    let relay = FederatedSqliteNode::start(
        "127.0.0.1:0".parse().unwrap(),
        &relay_db,
        relay_fed,
        None,
        true,
        None,
    )
    .await;
    let relay_addr = relay.addr;

    // 3. Start `laptop-1` while `laptop-2` is down; `laptop-1` targets `laptop-2` directly with
    //    fallback `via: relay`.
    let l1_fed = ResolvedFederationConfig {
        local_node: node("laptop-1"),
        mode: FederationMode::Peer,
        peers: BTreeMap::from([
            (
                node("laptop-2"),
                make_peer_at(
                    "laptop-2",
                    l2_addr,
                    "secret-l1-l2",
                    Some("relay"),
                    false,
                    &[],
                ),
            ),
            (
                node("relay"),
                make_peer_at(
                    "relay",
                    relay_addr,
                    "secret-l1-relay",
                    None,
                    true,
                    &["laptop-2"],
                ),
            ),
        ]),
        default_relay: Some(node("relay")),
        max_concurrent_peers: 4,
        request_timeout_ms: 1_500,
        initial_backoff_ms: 50,
        max_backoff_ms: 100,
        relay_pull_interval_seconds: 60,
    };
    let laptop1 = FederatedSqliteNode::start(
        "127.0.0.1:0".parse().unwrap(),
        &l1_db,
        l1_fed,
        None,
        true,
        None,
    )
    .await;
    let hank_secret = register_http_session(&client, &laptop1.base_url, "hank", None).await;

    let sent = send_http_message(
        &client,
        &laptop1.base_url,
        "hank",
        &hank_secret,
        "agnes@laptop-2",
        Some("overnight"),
        "hand off across disjoint sleep windows",
    )
    .await;
    let sent_msg = sent.message.unwrap();
    assert_eq!(sent_msg.status, DeliveryStatus::QueuedForPeer);

    // `laptop-1`'s forwarder tries offline `laptop-2`, immediately falls back to `relay` (`202`),
    // marks its outbox `relayed`, and keeps its local mirror `queued_for_peer`.
    wait_until(
        Duration::from_secs(3),
        "laptop-1 outbox marked relayed via fallback",
        || {
            let broker = laptop1.broker.clone();
            async move {
                let rows = broker
                    .list_federation_outbox_entries(Some(FederationOutboxState::Relayed), 10)
                    .await
                    .unwrap();
                rows.len() == 1
            }
        },
    )
    .await;

    let l1_local = laptop1
        .broker
        .get_message(Some("hank"), Some(&hank_secret), sent_msg.id.as_i64(), None)
        .await
        .unwrap()
        .message;
    assert_eq!(
        l1_local.status,
        DeliveryStatus::QueuedForPeer,
        "relay custody must keep origin local message queued_for_peer until destination confirms"
    );

    // Wait for `relay` to hold the buffered envelope (and try pushing once, entering its 30s backoff).
    wait_until(
        Duration::from_secs(3),
        "relay buffers envelope for offline laptop-2",
        || {
            let broker = relay.broker.clone();
            async move {
                let rows = broker
                    .list_federation_outbox_entries(Some(FederationOutboxState::Pending), 10)
                    .await
                    .unwrap();
                rows.len() == 1 && rows[0].target_node == node("laptop-2") && rows[0].attempts >= 1
            }
        },
    )
    .await;

    // 4. Shut `laptop-1` down COMPLETELY before starting `laptop-2` (ZERO simultaneous uptime!).
    laptop1.stop().await;

    // 5. Start `laptop-2` with `relay` as a trusted relay for `laptop-1` and a long 60s pull
    //    interval: startup pull MUST drain immediately without waiting 30s or 60s.
    let l2_fed = ResolvedFederationConfig {
        local_node: node("laptop-2"),
        mode: FederationMode::Peer,
        peers: BTreeMap::from([(
            node("relay"),
            make_peer_at(
                "relay",
                relay_addr,
                "secret-l2-relay",
                None,
                true,
                &["laptop-1"],
            ),
        )]),
        default_relay: Some(node("relay")),
        max_concurrent_peers: 4,
        request_timeout_ms: 1_500,
        initial_backoff_ms: 50,
        max_backoff_ms: 100,
        relay_pull_interval_seconds: 60,
    };
    let laptop2 = FederatedSqliteNode::start(l2_addr, &l2_db, l2_fed, None, true, None).await;

    wait_until(
        Duration::from_secs(3),
        "relay outbox acknowledged as delivered by laptop-2 startup pull",
        || {
            let broker = relay.broker.clone();
            async move {
                let rows = broker
                    .list_federation_outbox_entries(Some(FederationOutboxState::Delivered), 10)
                    .await
                    .unwrap();
                rows.len() == 1
            }
        },
    )
    .await;

    let drained = drain_http_messages(&client, &laptop2.base_url, "agnes", &agnes_secret).await;
    assert_eq!(drained.messages.len(), 1);
    assert_eq!(drained.messages[0].from_session.as_str(), "hank@laptop-1");
    assert_eq!(drained.messages[0].to_session.as_str(), "agnes");
    assert_eq!(drained.messages[0].thread_id.as_deref(), Some("overnight"));
    assert_eq!(
        drained.messages[0].body.as_deref(),
        Some("hand off across disjoint sleep windows")
    );

    laptop2.stop().await;
    relay.stop().await;
}

#[tokio::test]
async fn relay_mode_pushes_buffered_envelopes_on_backoff_when_peer_comes_online() {
    let client = localhost_http_client();
    let tmp = tempfile::tempdir().unwrap();
    let l2_db = tmp.path().join("laptop-2.sqlite3");
    let relay_db = tmp.path().join("relay.sqlite3");

    // Seed `agnes` on `laptop-2`, capture port, then stop `laptop-2`.
    let l2_seed = FederatedSqliteNode::start(
        "127.0.0.1:0".parse().unwrap(),
        &l2_db,
        ResolvedFederationConfig {
            local_node: node("laptop-2"),
            mode: FederationMode::Peer,
            peers: BTreeMap::new(),
            default_relay: None,
            max_concurrent_peers: 4,
            request_timeout_ms: 1_500,
            initial_backoff_ms: 40,
            max_backoff_ms: 80,
            relay_pull_interval_seconds: 60,
        },
        None,
        false,
        None,
    )
    .await;
    let l2_addr = l2_seed.addr;
    let agnes_secret = register_http_session(&client, &l2_seed.base_url, "agnes", None).await;
    l2_seed.stop().await;

    // Start `relay` with short push backoff (40..80ms).
    let relay = FederatedSqliteNode::start(
        "127.0.0.1:0".parse().unwrap(),
        &relay_db,
        ResolvedFederationConfig {
            local_node: node("relay"),
            mode: FederationMode::Relay,
            peers: BTreeMap::from([
                (
                    node("laptop-1"),
                    make_peer_at(
                        "laptop-1",
                        "127.0.0.1:1".parse().unwrap(),
                        "secret-l1-relay",
                        None,
                        false,
                        &[],
                    ),
                ),
                (
                    node("laptop-2"),
                    make_peer_at("laptop-2", l2_addr, "secret-l2-relay", None, false, &[]),
                ),
            ]),
            default_relay: None,
            max_concurrent_peers: 4,
            request_timeout_ms: 1_500,
            initial_backoff_ms: 40,
            max_backoff_ms: 80,
            relay_pull_interval_seconds: 60,
        },
        None,
        true,
        None,
    )
    .await;
    let relay_addr = relay.addr;

    // Submit envelope to `relay` while `laptop-2` is offline.
    let env = message_envelope(
        501,
        "laptop-1",
        "laptop-2",
        Some(1),
        basic_payload("hank", "agnes", "pushed by relay forwarder"),
    );
    let resp = post_ingest(
        &client,
        &relay.base_url,
        Some("laptop-1"),
        Some("secret-l1-relay"),
        &IngestRequest::from(env),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);

    // Wait for `relay` to attempt push and enter backoff while `laptop-2` is down.
    wait_until(
        Duration::from_secs(3),
        "relay records retry attempt against offline laptop-2",
        || {
            let broker = relay.broker.clone();
            async move {
                let rows = broker
                    .list_federation_outbox_entries(Some(FederationOutboxState::Pending), 10)
                    .await
                    .unwrap();
                rows.len() == 1 && rows[0].attempts >= 1
            }
        },
    )
    .await;

    // Start `laptop-2` WITHOUT a forwarder/pull loop so ONLY `relay` push can deliver!
    let laptop2 = FederatedSqliteNode::start(
        l2_addr,
        &l2_db,
        ResolvedFederationConfig {
            local_node: node("laptop-2"),
            mode: FederationMode::Peer,
            peers: BTreeMap::from([(
                node("relay"),
                make_peer_at(
                    "relay",
                    relay_addr,
                    "secret-l2-relay",
                    None,
                    true,
                    &["laptop-1"],
                ),
            )]),
            default_relay: None,
            max_concurrent_peers: 4,
            request_timeout_ms: 1_500,
            initial_backoff_ms: 40,
            max_backoff_ms: 80,
            relay_pull_interval_seconds: 60,
        },
        None,
        false,
        None,
    )
    .await;

    wait_until(
        Duration::from_secs(3),
        "relay forwarder pushes envelope directly to laptop-2",
        || {
            let broker = relay.broker.clone();
            async move {
                let rows = broker
                    .list_federation_outbox_entries(Some(FederationOutboxState::Delivered), 10)
                    .await
                    .unwrap();
                rows.len() == 1
            }
        },
    )
    .await;

    let drained = drain_http_messages(&client, &laptop2.base_url, "agnes", &agnes_secret).await;
    assert_eq!(drained.messages.len(), 1);
    assert_eq!(
        drained.messages[0].body.as_deref(),
        Some("pushed by relay forwarder")
    );

    laptop2.stop().await;
    relay.stop().await;
}

#[tokio::test]
async fn permanent_403_destination_policy_rejection_dead_letters_without_retrying() {
    let client = localhost_http_client();
    let tmp = tempfile::tempdir().unwrap();
    let l1_db = tmp.path().join("laptop-1.sqlite3");
    let l2_db = tmp.path().join("laptop-2.sqlite3");

    // `laptop-2` enforces default-deny destination policy with zero grants.
    let laptop2 = FederatedSqliteNode::start(
        "127.0.0.1:0".parse().unwrap(),
        &l2_db,
        ResolvedFederationConfig {
            local_node: node("laptop-2"),
            mode: FederationMode::Peer,
            peers: BTreeMap::from([(
                node("laptop-1"),
                make_peer_at(
                    "laptop-1",
                    "127.0.0.1:1".parse().unwrap(),
                    "shared-secret",
                    None,
                    false,
                    &[],
                ),
            )]),
            default_relay: None,
            max_concurrent_peers: 4,
            request_timeout_ms: 1_500,
            initial_backoff_ms: 30,
            max_backoff_ms: 50,
            relay_pull_interval_seconds: 30,
        },
        Some(PolicyConfig {
            enforce: true,
            grants: Vec::new(),
        }),
        false,
        None,
    )
    .await;
    let l2_addr = laptop2.addr;
    let _agnes_secret = register_http_session(&client, &laptop2.base_url, "agnes", None).await;

    // `laptop-1` has permissive local policy and fast backoff (30..50ms).
    let laptop1 = FederatedSqliteNode::start(
        "127.0.0.1:0".parse().unwrap(),
        &l1_db,
        ResolvedFederationConfig {
            local_node: node("laptop-1"),
            mode: FederationMode::Peer,
            peers: BTreeMap::from([(
                node("laptop-2"),
                make_peer_at("laptop-2", l2_addr, "shared-secret", None, false, &[]),
            )]),
            default_relay: None,
            max_concurrent_peers: 4,
            request_timeout_ms: 1_500,
            initial_backoff_ms: 30,
            max_backoff_ms: 50,
            relay_pull_interval_seconds: 30,
        },
        None,
        true,
        None,
    )
    .await;
    let hank_secret = register_http_session(&client, &laptop1.base_url, "hank", None).await;

    let _ = send_http_message(
        &client,
        &laptop1.base_url,
        "hank",
        &hank_secret,
        "agnes@laptop-2",
        None,
        "unauthorized cross-node send",
    )
    .await;

    wait_until(
        Duration::from_secs(3),
        "laptop-1 dead-letters policy-denied envelope",
        || {
            let broker = laptop1.broker.clone();
            async move {
                let rows = broker
                    .list_federation_outbox_entries(Some(FederationOutboxState::DeadLetter), 10)
                    .await
                    .unwrap();
                rows.len() == 1
            }
        },
    )
    .await;

    // Wait across several backoff windows and confirm zero additional retries occurred.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let dead_rows = laptop1
        .broker
        .list_federation_outbox_entries(None, 10)
        .await
        .unwrap();
    assert_eq!(dead_rows.len(), 1);
    assert_eq!(dead_rows[0].state, FederationOutboxState::DeadLetter);
    assert_eq!(
        dead_rows[0].attempts, 1,
        "permanent 403 must stop retrying immediately after first attempt"
    );
    let err_msg = dead_rows[0]
        .last_error
        .as_deref()
        .expect("dead_letter row must record failure reason");
    assert!(err_msg.contains("403"), "last_error: {err_msg}");

    let l2_messages = laptop2
        .broker
        .query(
            Query {
                view: QueryView::Messages,
                messages: Some(MessageFilter::default()),
                include_body: false,
                ..Query::default()
            },
            None,
        )
        .await
        .unwrap()
        .data;
    assert_eq!(l2_messages, QueryResponse::Messages(Vec::new()));

    laptop1.stop().await;
    laptop2.stop().await;
}

#[tokio::test]
async fn paginated_relay_pull_and_graceful_shutdown_cancel_in_flight_http_cleanly() {
    let client = localhost_http_client();
    let tmp = tempfile::tempdir().unwrap();
    let l2_db = tmp.path().join("laptop-2.sqlite3");
    let relay_db = tmp.path().join("relay.sqlite3");
    let l1_db = tmp.path().join("laptop-1.sqlite3");

    // --- Part A: Paginated relay pull (`after_id` cursor across multiple batches of size 2) ---
    let relay = FederatedSqliteNode::start(
        "127.0.0.1:0".parse().unwrap(),
        &relay_db,
        ResolvedFederationConfig {
            local_node: node("relay"),
            mode: FederationMode::Relay,
            peers: BTreeMap::from([
                (
                    node("laptop-1"),
                    make_peer_at(
                        "laptop-1",
                        "127.0.0.1:1".parse().unwrap(),
                        "sec-l1",
                        None,
                        false,
                        &[],
                    ),
                ),
                (
                    node("laptop-2"),
                    make_peer_at(
                        "laptop-2",
                        "127.0.0.1:1".parse().unwrap(),
                        "sec-l2",
                        None,
                        false,
                        &[],
                    ),
                ),
            ]),
            default_relay: None,
            max_concurrent_peers: 4,
            request_timeout_ms: 1_500,
            initial_backoff_ms: 30_000,
            max_backoff_ms: 30_000,
            relay_pull_interval_seconds: 60,
        },
        None,
        false,
        None,
    )
    .await;

    // Seed `agnes` on `laptop-2`'s SQLite DB before starting the pull forwarder.
    let l2_seed = FederatedSqliteNode::start(
        "127.0.0.1:0".parse().unwrap(),
        &l2_db,
        ResolvedFederationConfig {
            local_node: node("laptop-2"),
            mode: FederationMode::Peer,
            peers: BTreeMap::new(),
            default_relay: None,
            max_concurrent_peers: 4,
            request_timeout_ms: 1_500,
            initial_backoff_ms: 50,
            max_backoff_ms: 100,
            relay_pull_interval_seconds: 60,
        },
        None,
        false,
        None,
    )
    .await;
    let agnes_secret = register_http_session(&client, &l2_seed.base_url, "agnes", None).await;
    l2_seed.stop().await;

    // Buffer 5 valid messages for `agnes` + 1 permanently rejected message for `missing-session`
    // (6 envelopes total -> 3 paginated batches at pull_batch_limit = 2).
    for idx in 1..=5_u64 {
        let env = message_envelope(
            700 + idx,
            "laptop-1",
            "laptop-2",
            Some(i64::try_from(idx).unwrap()),
            basic_payload("hank", "agnes", &format!("batch-msg-{idx}")),
        );
        let resp = post_ingest(
            &client,
            &relay.base_url,
            Some("laptop-1"),
            Some("sec-l1"),
            &IngestRequest::from(env),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
    }
    let bad_target_env = message_envelope(
        799,
        "laptop-1",
        "laptop-2",
        Some(99),
        basic_payload("hank", "ghost-session", "unknown target"),
    );
    assert_eq!(
        post_ingest(
            &client,
            &relay.base_url,
            Some("laptop-1"),
            Some("sec-l1"),
            &IngestRequest::from(bad_target_env),
        )
        .await
        .status(),
        StatusCode::ACCEPTED
    );

    // Start `laptop-2` with `pull_batch_limit = Some(2)` to exercise cursor pagination.
    let laptop2 = FederatedSqliteNode::start(
        "127.0.0.1:0".parse().unwrap(),
        &l2_db,
        ResolvedFederationConfig {
            local_node: node("laptop-2"),
            mode: FederationMode::Peer,
            peers: BTreeMap::from([(
                node("relay"),
                make_peer_at("relay", relay.addr, "sec-l2", None, true, &["laptop-1"]),
            )]),
            default_relay: Some(node("relay")),
            max_concurrent_peers: 4,
            request_timeout_ms: 1_500,
            initial_backoff_ms: 50,
            max_backoff_ms: 100,
            relay_pull_interval_seconds: 60,
        },
        None,
        true,
        Some(2),
    )
    .await;

    wait_until(
        Duration::from_secs(3),
        "all 6 paginated relay envelopes processed and acknowledged",
        || {
            let broker = relay.broker.clone();
            async move {
                let pending = broker
                    .list_federation_outbox_entries(Some(FederationOutboxState::Pending), 20)
                    .await
                    .unwrap();
                let delivered = broker
                    .list_federation_outbox_entries(Some(FederationOutboxState::Delivered), 20)
                    .await
                    .unwrap();
                pending.is_empty() && delivered.len() == 6
            }
        },
    )
    .await;

    let drained = drain_http_messages(&client, &laptop2.base_url, "agnes", &agnes_secret).await;
    let bodies: Vec<&str> = drained
        .messages
        .iter()
        .filter_map(|m| m.body.as_deref())
        .collect();
    assert_eq!(
        bodies,
        vec![
            "batch-msg-1",
            "batch-msg-2",
            "batch-msg-3",
            "batch-msg-4",
            "batch-msg-5",
        ]
    );
    laptop2.stop().await;
    relay.stop().await;

    // --- Part B: Graceful shutdown cancels hung in-flight HTTP forwarder cleanly ---
    let blackhole = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let blackhole_addr = blackhole.local_addr().unwrap();
    let (accepted_tx, accepted_rx) = oneshot::channel::<()>();
    let blackhole_task = tokio::spawn(async move {
        if let Ok((_socket, _)) = blackhole.accept().await {
            let _ = accepted_tx.send(());
            // Keep socket open without replying to hold the forwarder's HTTP call in-flight.
            std::future::pending::<()>().await;
        }
    });

    let laptop1 = FederatedSqliteNode::start(
        "127.0.0.1:0".parse().unwrap(),
        &l1_db,
        ResolvedFederationConfig {
            local_node: node("laptop-1"),
            mode: FederationMode::Peer,
            peers: BTreeMap::from([(
                node("blackhole"),
                make_peer_at("blackhole", blackhole_addr, "sec-bh", None, false, &[]),
            )]),
            default_relay: None,
            max_concurrent_peers: 4,
            request_timeout_ms: 30_000,
            initial_backoff_ms: 50,
            max_backoff_ms: 100,
            relay_pull_interval_seconds: 60,
        },
        None,
        true,
        None,
    )
    .await;
    let hank_secret = register_http_session(&client, &laptop1.base_url, "hank", None).await;
    let _ = send_http_message(
        &client,
        &laptop1.base_url,
        "hank",
        &hank_secret,
        "agnes@blackhole",
        None,
        "in-flight during shutdown",
    )
    .await;

    // Confirm the forwarder actually connected and has an active in-flight HTTP request.
    tokio::time::timeout(Duration::from_secs(2), accepted_rx)
        .await
        .expect("forwarder must initiate outbound TCP connection immediately")
        .unwrap();

    // Shutdown MUST cancel the 30s in-flight HTTP call and exit cleanly in well under 1s.
    let started_shutdown = tokio::time::Instant::now();
    laptop1.stop().await;
    assert!(
        started_shutdown.elapsed() < Duration::from_secs(2),
        "graceful shutdown must cancel in-flight forwarder HTTP tasks immediately, took {:?}",
        started_shutdown.elapsed()
    );

    blackhole_task.abort();
}

#[tokio::test]
async fn forwarder_respects_max_concurrent_peers_across_multiple_slow_peers() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use axum::routing::post;
    use axum::{Json, Router};
    use tokio::sync::Notify;

    let client = localhost_http_client();
    let tmp = tempfile::tempdir().unwrap();
    let l1_db = tmp.path().join("laptop-1-conc.sqlite3");

    let active_in_flight = Arc::new(AtomicUsize::new(0));
    let max_observed = Arc::new(AtomicUsize::new(0));
    let arrived_count = Arc::new(AtomicUsize::new(0));
    let total_delivered = Arc::new(AtomicUsize::new(0));
    let two_arrived = Arc::new(Notify::new());
    let release_gate = Arc::new(Notify::new());
    let released = Arc::new(AtomicBool::new(false));

    let mut mock_handles = Vec::new();
    let mut peers = BTreeMap::new();

    for idx in 1..=3_u8 {
        let active = Arc::clone(&active_in_flight);
        let max_seen = Arc::clone(&max_observed);
        let arrived = Arc::clone(&arrived_count);
        let delivered = Arc::clone(&total_delivered);
        let two_arrived_tx = Arc::clone(&two_arrived);
        let gate = Arc::clone(&release_gate);
        let gate_open = Arc::clone(&released);
        let app = Router::new().route(
            "/federation/ingest",
            post(move || {
                let active = Arc::clone(&active);
                let max_seen = Arc::clone(&max_seen);
                let arrived = Arc::clone(&arrived);
                let delivered = Arc::clone(&delivered);
                let two_arrived_tx = Arc::clone(&two_arrived_tx);
                let gate = Arc::clone(&gate);
                let gate_open = Arc::clone(&gate_open);
                async move {
                    let current = active.fetch_add(1, Ordering::AcqRel) + 1;
                    max_seen.fetch_max(current, Ordering::AcqRel);
                    let seen = arrived.fetch_add(1, Ordering::AcqRel) + 1;
                    if seen == 2 {
                        two_arrived_tx.notify_waiters();
                    }

                    // Deterministically hold the first wave behind `release_gate` so the test
                    // verifies concurrency saturates at 2 and blocks peer #3 without sleep races.
                    let notified = gate.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    if !gate_open.load(Ordering::Acquire) {
                        notified.await;
                    }

                    active.fetch_sub(1, Ordering::AcqRel);
                    let id = delivered.fetch_add(1, Ordering::AcqRel) + 1;
                    (
                        StatusCode::OK,
                        Json(IngestResponse::accepted_local(
                            MessageId::new(i64::try_from(id).unwrap()).unwrap(),
                            false,
                        )),
                    )
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        mock_handles.push(tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        }));
        let peer_name = format!("peer-{idx}");
        peers.insert(
            node(&peer_name),
            make_peer_at(&peer_name, addr, "shared-conc", None, false, &[]),
        );
    }

    let l1_fed = ResolvedFederationConfig {
        local_node: node("laptop-1"),
        mode: FederationMode::Peer,
        peers,
        default_relay: None,
        max_concurrent_peers: 2,
        request_timeout_ms: 5_000,
        initial_backoff_ms: 50,
        max_backoff_ms: 100,
        relay_pull_interval_seconds: 60,
    };

    // 1. Enqueue all 3 messages into SQLite while the forwarder is stopped so all 3 peers are
    //    simultaneously due as soon as the forwarder starts.
    let seed_node = FederatedSqliteNode::start(
        "127.0.0.1:0".parse().unwrap(),
        &l1_db,
        l1_fed.clone(),
        None,
        false,
        None,
    )
    .await;
    let hank_secret = register_http_session(&client, &seed_node.base_url, "hank", None).await;
    for idx in 1..=3_u8 {
        let _ = send_http_message(
            &client,
            &seed_node.base_url,
            "hank",
            &hank_secret,
            &format!("agnes@peer-{idx}"),
            None,
            &format!("concurrent msg {idx}"),
        )
        .await;
    }
    seed_node.stop().await;

    // 2. Start `laptop-1` with the supervised forwarder (`max_concurrent_peers = 2`) and wait
    //    deterministically for the first two peer requests to arrive concurrently.
    let two_ready = two_arrived.notified();
    tokio::pin!(two_ready);
    two_ready.as_mut().enable();

    let laptop1 = FederatedSqliteNode::start(
        "127.0.0.1:0".parse().unwrap(),
        &l1_db,
        l1_fed,
        None,
        true,
        None,
    )
    .await;

    if arrived_count.load(Ordering::Acquire) < 2 {
        tokio::time::timeout(Duration::from_secs(3), two_ready)
            .await
            .expect("forwarder must dispatch 2 peers concurrently");
    }
    // Pause briefly while the first wave is latched to verify the 3rd peer is not dispatched yet.
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert_eq!(active_in_flight.load(Ordering::Acquire), 2);
    assert_eq!(arrived_count.load(Ordering::Acquire), 2);
    assert_eq!(max_observed.load(Ordering::Acquire), 2);

    // 3. Release the latch and confirm the 3rd peer dispatches immediately and finishes.
    released.store(true, Ordering::Release);
    release_gate.notify_waiters();

    wait_until(
        Duration::from_secs(3),
        "all 3 peers delivered under max_concurrent_peers=2",
        || {
            let broker = laptop1.broker.clone();
            async move {
                broker
                    .list_federation_outbox_entries(Some(FederationOutboxState::Delivered), 10)
                    .await
                    .unwrap()
                    .len()
                    == 3
            }
        },
    )
    .await;

    assert_eq!(max_observed.load(Ordering::Acquire), 2);
    assert_eq!(total_delivered.load(Ordering::Acquire), 3);

    laptop1.stop().await;
    for handle in mock_handles {
        handle.abort();
    }
}

async fn revoke_http_message(
    client: &reqwest::Client,
    base_url: &str,
    from_session: &str,
    secret: &str,
    message_id: i64,
) -> RevokeMessageResponse {
    let resp = client
        .post(format!("{base_url}/messages/revoke"))
        .json(&RevokeMessageRequest {
            message_id,
            from_session: Some(from_session.to_owned()),
            session_secret: Some(secret.to_owned()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    resp.json::<RevokeMessageResponse>().await.unwrap()
}

async fn ack_http_message(
    client: &reqwest::Client,
    base_url: &str,
    session_id: &str,
    secret: &str,
    message_id: i64,
    status: AckStatus,
    note: Option<&str>,
) {
    let resp = client
        .post(format!("{base_url}/messages/{message_id}/status"))
        .json(&UpdateMessageStatusRequest {
            status,
            note: note.map(str::to_owned),
            session_id: Some(session_id.to_owned()),
            session_secret: Some(secret.to_owned()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn local_revoke_during_partition_cancels_outbox_and_prevents_delivery_on_reconnect() {
    let client = localhost_http_client();
    let tmp = tempfile::tempdir().unwrap();
    let l1_db = tmp.path().join("laptop-1-revoke-local.sqlite3");
    let l2_db = tmp.path().join("laptop-2-revoke-local.sqlite3");

    // Seed `agnes` on `laptop-2`, capture port, then shut `laptop-2` down to simulate partition.
    let l2_seed = FederatedSqliteNode::start(
        "127.0.0.1:0".parse().unwrap(),
        &l2_db,
        ResolvedFederationConfig {
            local_node: node("laptop-2"),
            mode: FederationMode::Peer,
            peers: BTreeMap::new(),
            default_relay: None,
            max_concurrent_peers: 4,
            request_timeout_ms: 1_500,
            initial_backoff_ms: 40,
            max_backoff_ms: 80,
            relay_pull_interval_seconds: 30,
        },
        None,
        false,
        None,
    )
    .await;
    let l2_addr = l2_seed.addr;
    let agnes_secret = register_http_session(&client, &l2_seed.base_url, "agnes", None).await;
    l2_seed.stop().await;

    let laptop1 = FederatedSqliteNode::start(
        "127.0.0.1:0".parse().unwrap(),
        &l1_db,
        ResolvedFederationConfig {
            local_node: node("laptop-1"),
            mode: FederationMode::Peer,
            peers: BTreeMap::from([(
                node("laptop-2"),
                make_peer_at("laptop-2", l2_addr, "shared-local-rev", None, false, &[]),
            )]),
            default_relay: None,
            max_concurrent_peers: 4,
            request_timeout_ms: 1_500,
            initial_backoff_ms: 40,
            max_backoff_ms: 80,
            relay_pull_interval_seconds: 30,
        },
        None,
        true,
        None,
    )
    .await;
    let l1_addr = laptop1.addr;
    let hank_secret = register_http_session(&client, &laptop1.base_url, "hank", None).await;

    // Send while `laptop-2` is offline -> queued_for_peer and server-rendered confirmation includes `(queued_for_peer)`.
    let sent = send_http_message(
        &client,
        &laptop1.base_url,
        "hank",
        &hank_secret,
        "agnes@laptop-2",
        Some("cancel-partition"),
        "do not ship this",
    )
    .await;
    let sent_msg = sent.message.expect("single federated send summary");
    assert_eq!(sent_msg.status, DeliveryStatus::QueuedForPeer);
    let rendered = sent
        .rendered
        .as_deref()
        .expect("codex session echoes rendered confirmation");
    assert!(
        rendered.contains("(queued_for_peer)"),
        "expected `(queued_for_peer)` in rendered confirmation, got: {rendered}"
    );

    wait_until(
        Duration::from_secs(3),
        "laptop-1 attempts delivery against offline laptop-2",
        || {
            let broker = laptop1.broker.clone();
            async move {
                let rows = broker
                    .list_federation_outbox_entries(Some(FederationOutboxState::Pending), 10)
                    .await
                    .unwrap();
                rows.len() == 1 && rows[0].attempts >= 1
            }
        },
    )
    .await;

    // Guaranteed local revoke cancels message and outbox atomically (`remote_revoke_queued: false`).
    let revoked = revoke_http_message(
        &client,
        &laptop1.base_url,
        "hank",
        &hank_secret,
        sent_msg.id.as_i64(),
    )
    .await;
    assert!(!revoked.remote_revoke_queued);
    assert!(matches!(
        revoked.message.status,
        DeliveryStatus::Revoked { .. }
    ));
    assert!(
        revoked
            .rendered
            .as_deref()
            .is_some_and(|r| r.contains("revoked") && !r.contains("best-effort")),
        "unexpected local revoke rendered text: {:?}",
        revoked.rendered
    );
    let outbox_rows = laptop1
        .broker
        .list_federation_outbox_entries(None, 10)
        .await
        .unwrap();
    assert_eq!(outbox_rows.len(), 1);
    assert_eq!(outbox_rows[0].state, FederationOutboxState::Cancelled);

    // Reconnect `laptop-2` on `l2_addr` and confirm the cancelled message NEVER arrives.
    let laptop2 = FederatedSqliteNode::start(
        l2_addr,
        &l2_db,
        ResolvedFederationConfig {
            local_node: node("laptop-2"),
            mode: FederationMode::Peer,
            peers: BTreeMap::from([(
                node("laptop-1"),
                make_peer_at("laptop-1", l1_addr, "shared-local-rev", None, false, &[]),
            )]),
            default_relay: None,
            max_concurrent_peers: 4,
            request_timeout_ms: 1_500,
            initial_backoff_ms: 40,
            max_backoff_ms: 80,
            relay_pull_interval_seconds: 30,
        },
        None,
        true,
        None,
    )
    .await;

    // Give forwarder several backoff intervals to prove nothing leaves `laptop-1`.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let drained_l2 = drain_http_messages(&client, &laptop2.base_url, "agnes", &agnes_secret).await;
    assert!(drained_l2.messages.is_empty());

    laptop2.stop().await;
    laptop1.stop().await;
}

#[tokio::test]
async fn remote_revoke_tombstone_revokes_unread_message_on_destination_and_reconciles_origin() {
    let client = localhost_http_client();
    let tmp = tempfile::tempdir().unwrap();
    let l1_db = tmp.path().join("laptop-1-revoke-remote.sqlite3");
    let l2_db = tmp.path().join("laptop-2-revoke-remote.sqlite3");

    // Bind both listeners upfront and hand them directly to `start_with_listener` (zero port TOCTOU).
    let l2_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let l2_addr = l2_listener.local_addr().unwrap();
    let l1_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let l1_addr = l1_listener.local_addr().unwrap();

    let laptop2 = FederatedSqliteNode::start_with_listener(
        l2_listener,
        &l2_db,
        ResolvedFederationConfig {
            local_node: node("laptop-2"),
            mode: FederationMode::Peer,
            peers: BTreeMap::from([(
                node("laptop-1"),
                make_peer_at("laptop-1", l1_addr, "shared-rem-rev", None, false, &[]),
            )]),
            default_relay: None,
            max_concurrent_peers: 4,
            request_timeout_ms: 1_500,
            initial_backoff_ms: 40,
            max_backoff_ms: 80,
            relay_pull_interval_seconds: 30,
        },
        None,
        true,
        None,
    )
    .await;
    let laptop1 = FederatedSqliteNode::start_with_listener(
        l1_listener,
        &l1_db,
        ResolvedFederationConfig {
            local_node: node("laptop-1"),
            mode: FederationMode::Peer,
            peers: BTreeMap::from([(
                node("laptop-2"),
                make_peer_at("laptop-2", l2_addr, "shared-rem-rev", None, false, &[]),
            )]),
            default_relay: None,
            max_concurrent_peers: 4,
            request_timeout_ms: 1_500,
            initial_backoff_ms: 40,
            max_backoff_ms: 80,
            relay_pull_interval_seconds: 30,
        },
        None,
        true,
        None,
    )
    .await;

    let agnes_secret = register_http_session(&client, &laptop2.base_url, "agnes", None).await;
    let hank_secret = register_http_session(&client, &laptop1.base_url, "hank", None).await;

    let sent = send_http_message(
        &client,
        &laptop1.base_url,
        "hank",
        &hank_secret,
        "agnes@laptop-2",
        Some("revoke-unread"),
        "oops wrong command",
    )
    .await;
    let sent_id = sent.message.unwrap().id;

    // Wait until destination ingests the message (`laptop-1` mirror advances `QueuedForPeer -> Pending`).
    wait_until(
        Duration::from_secs(3),
        "laptop-1 mirror advances to Pending after destination ingest",
        || {
            let broker = laptop1.broker.clone();
            let secret = hank_secret.clone();
            async move {
                broker
                    .get_message(Some("hank"), Some(&secret), sent_id.as_i64(), None)
                    .await
                    .unwrap()
                    .message
                    .status
                    == DeliveryStatus::Pending
            }
        },
    )
    .await;

    // Post-handoff revoke returns `remote_revoke_queued: true` and keeps honest `Pending` state.
    let revoked = revoke_http_message(
        &client,
        &laptop1.base_url,
        "hank",
        &hank_secret,
        sent_id.as_i64(),
    )
    .await;
    assert!(revoked.remote_revoke_queued);
    assert_eq!(revoked.message.status, DeliveryStatus::Pending);
    assert!(
        revoked
            .rendered
            .as_deref()
            .is_some_and(|r| r.contains("remote revoke queued (best-effort)")),
        "unexpected post-handoff revoke rendered text: {:?}",
        revoked.rendered
    );

    // Forwarder ships `Revoke` tombstone to `laptop-2`, destination revokes unread message,
    // and origin reconciles `Pending -> Revoked`.
    wait_until(
        Duration::from_secs(3),
        "laptop-1 reconciles origin message to Revoked",
        || {
            let broker = laptop1.broker.clone();
            let secret = hank_secret.clone();
            async move {
                matches!(
                    broker
                        .get_message(Some("hank"), Some(&secret), sent_id.as_i64(), None)
                        .await
                        .unwrap()
                        .message
                        .status,
                    DeliveryStatus::Revoked { .. }
                )
            }
        },
    )
    .await;

    // `agnes` on `laptop-2` sees zero unread messages, and the stored audit row is `Revoked`.
    let drained_l2 = drain_http_messages(&client, &laptop2.base_url, "agnes", &agnes_secret).await;
    assert!(drained_l2.messages.is_empty());
    let l2_msgs = laptop2
        .broker
        .query(
            Query {
                view: QueryView::Messages,
                messages: Some(MessageFilter::default()),
                include_body: false,
                ..Query::default()
            },
            None,
        )
        .await
        .unwrap()
        .data;
    match l2_msgs {
        QueryResponse::Messages(rows) => {
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].state, DeliveryState::Revoked);
        }
        other @ (QueryResponse::Sessions(_)
        | QueryResponse::Threads(_)
        | QueryResponse::Summary(_)) => {
            panic!("expected Messages query response, got {other:?}")
        }
    }

    laptop1.stop().await;
    laptop2.stop().await;
}

#[tokio::test]
async fn remote_revoke_tombstone_cancels_buffered_relay_message_and_forwards_after_relay_delivery()
{
    let client = localhost_http_client();
    let tmp = tempfile::tempdir().unwrap();
    let relay_db = tmp.path().join("relay-revoke.sqlite3");
    let l1_db = tmp.path().join("laptop-1-relay-revoke.sqlite3");
    let l2_db = tmp.path().join("laptop-2-relay-revoke.sqlite3");

    let l1_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let l1_addr = l1_listener.local_addr().unwrap();
    let l2_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let l2_addr = l2_listener.local_addr().unwrap();

    // Start `relay` (pure custody + pull, no push forwarder so laptops drive pulls deterministically).
    let relay = FederatedSqliteNode::start(
        "127.0.0.1:0".parse().unwrap(),
        &relay_db,
        ResolvedFederationConfig {
            local_node: node("relay"),
            mode: FederationMode::Relay,
            peers: BTreeMap::from([
                (
                    node("laptop-1"),
                    make_peer_at("laptop-1", l1_addr, "sec-l1-relay", None, false, &[]),
                ),
                (
                    node("laptop-2"),
                    make_peer_at("laptop-2", l2_addr, "sec-l2-relay", None, false, &[]),
                ),
            ]),
            default_relay: None,
            max_concurrent_peers: 4,
            request_timeout_ms: 1_500,
            initial_backoff_ms: 30_000,
            max_backoff_ms: 30_000,
            relay_pull_interval_seconds: 60,
        },
        None,
        false,
        None,
    )
    .await;
    let relay_addr = relay.addr;

    // Seed `agnes` on `laptop-2`, then shut `laptop-2` down.
    let l2_cfg = ResolvedFederationConfig {
        local_node: node("laptop-2"),
        mode: FederationMode::Peer,
        peers: BTreeMap::from([(
            node("relay"),
            make_peer_at(
                "relay",
                relay_addr,
                "sec-l2-relay",
                None,
                true,
                &["laptop-1"],
            ),
        )]),
        default_relay: Some(node("relay")),
        max_concurrent_peers: 4,
        request_timeout_ms: 1_500,
        initial_backoff_ms: 40,
        max_backoff_ms: 80,
        relay_pull_interval_seconds: 60,
    };
    let l2_seed = FederatedSqliteNode::start_with_listener(
        l2_listener,
        &l2_db,
        l2_cfg.clone(),
        None,
        false,
        None,
    )
    .await;
    let agnes_secret = register_http_session(&client, &l2_seed.base_url, "agnes", None).await;
    l2_seed.stop().await;

    let l1_cfg = ResolvedFederationConfig {
        local_node: node("laptop-1"),
        mode: FederationMode::Peer,
        peers: BTreeMap::from([
            (
                node("relay"),
                make_peer_at(
                    "relay",
                    relay_addr,
                    "sec-l1-relay",
                    None,
                    true,
                    &["laptop-2"],
                ),
            ),
            (
                node("laptop-2"),
                make_peer_at(
                    "laptop-2",
                    l2_addr,
                    "unused-direct",
                    Some("relay"),
                    false,
                    &[],
                ),
            ),
        ]),
        default_relay: Some(node("relay")),
        max_concurrent_peers: 4,
        request_timeout_ms: 1_500,
        initial_backoff_ms: 40,
        max_backoff_ms: 80,
        relay_pull_interval_seconds: 60,
    };
    let laptop1 = FederatedSqliteNode::start_with_listener(
        l1_listener,
        &l1_db,
        l1_cfg.clone(),
        None,
        true,
        None,
    )
    .await;
    let hank_secret = register_http_session(&client, &laptop1.base_url, "hank", None).await;

    // --- Subcase A: Revoke cancels a buffered `Message` still sitting on `relay` ---
    let msg_buffered = send_http_message(
        &client,
        &laptop1.base_url,
        "hank",
        &hank_secret,
        "agnes@laptop-2",
        Some("relay-cancel"),
        "cancel on relay before pull",
    )
    .await
    .message
    .unwrap();

    wait_until(
        Duration::from_secs(3),
        "msg_buffered reaches relay custody",
        || {
            let l1_broker = laptop1.broker.clone();
            let relay_broker = relay.broker.clone();
            async move {
                let l1_relayed = l1_broker
                    .list_federation_outbox_entries(Some(FederationOutboxState::Relayed), 10)
                    .await
                    .unwrap();
                let r_pending = relay_broker
                    .list_federation_outbox_entries(Some(FederationOutboxState::Pending), 10)
                    .await
                    .unwrap();
                l1_relayed.len() == 1 && r_pending.len() == 1
            }
        },
    )
    .await;

    let rev_buffered = revoke_http_message(
        &client,
        &laptop1.base_url,
        "hank",
        &hank_secret,
        msg_buffered.id.as_i64(),
    )
    .await;
    assert!(rev_buffered.remote_revoke_queued);
    assert_eq!(rev_buffered.message.status, DeliveryStatus::QueuedForPeer);

    // Relay cancels the buffered `Message` atomically (`200 OK`), and `laptop-1` reconciles to `Revoked`.
    wait_until(
        Duration::from_secs(3),
        "relay cancels buffered message and laptop-1 reconciles to Revoked",
        || {
            let l1_broker = laptop1.broker.clone();
            let relay_broker = relay.broker.clone();
            let secret = hank_secret.clone();
            async move {
                let msg = l1_broker
                    .get_message(Some("hank"), Some(&secret), msg_buffered.id.as_i64(), None)
                    .await
                    .unwrap()
                    .message;
                let r_cancelled = relay_broker
                    .list_federation_outbox_entries(Some(FederationOutboxState::Cancelled), 10)
                    .await
                    .unwrap();
                let r_pending = relay_broker
                    .list_federation_outbox_entries(Some(FederationOutboxState::Pending), 10)
                    .await
                    .unwrap();
                matches!(msg.status, DeliveryStatus::Revoked { .. })
                    && r_cancelled.len() == 1
                    && r_pending.is_empty()
            }
        },
    )
    .await;

    // Wake `laptop-2` with pull loop: `agnes` must receive ZERO messages!
    let laptop2 =
        FederatedSqliteNode::start(l2_addr, &l2_db, l2_cfg.clone(), None, true, None).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        drain_http_messages(&client, &laptop2.base_url, "agnes", &agnes_secret)
            .await
            .messages
            .is_empty()
    );

    // --- Subcase B: Message already pulled from `relay` -> tombstone forwarded across disjoint sleep ---
    let msg_pulled = send_http_message(
        &client,
        &laptop1.base_url,
        "hank",
        &hank_secret,
        "agnes@laptop-2",
        Some("relay-forward"),
        "already pulled onto laptop-2",
    )
    .await
    .message
    .unwrap();

    // Wait until `relay` receives `msg_pulled`, then restart `laptop-2` briefly so startup pull drains it.
    wait_until(
        Duration::from_secs(3),
        "msg_pulled buffered on relay",
        || {
            let relay_broker = relay.broker.clone();
            async move {
                relay_broker
                    .list_federation_outbox_entries(Some(FederationOutboxState::Pending), 10)
                    .await
                    .unwrap()
                    .len()
                    == 1
            }
        },
    )
    .await;
    laptop2.stop().await;
    let laptop2_pull =
        FederatedSqliteNode::start(l2_addr, &l2_db, l2_cfg.clone(), None, true, None).await;
    wait_until(
        Duration::from_secs(3),
        "laptop-2 pulls msg_pulled from relay",
        || {
            let relay_broker = relay.broker.clone();
            async move {
                relay_broker
                    .list_federation_outbox_entries(Some(FederationOutboxState::Delivered), 10)
                    .await
                    .unwrap()
                    .len()
                    == 1
            }
        },
    )
    .await;
    // Shut `laptop-2` down BEFORE `agnes` drains (disjoint sleep!).
    laptop2_pull.stop().await;

    // `hank` revokes `msg_pulled` on `laptop-1`: `relay` sees `Message` already `Delivered` and queues `Revoke` (`202`).
    let rev_pulled = revoke_http_message(
        &client,
        &laptop1.base_url,
        "hank",
        &hank_secret,
        msg_pulled.id.as_i64(),
    )
    .await;
    assert!(rev_pulled.remote_revoke_queued);

    wait_until(
        Duration::from_secs(3),
        "relay buffers forward Revoke tombstone for laptop-2",
        || {
            let relay_broker = relay.broker.clone();
            async move {
                let pending = relay_broker
                    .list_federation_outbox_entries(Some(FederationOutboxState::Pending), 10)
                    .await
                    .unwrap();
                pending.len() == 1
                    && pending[0].envelope_kind == FederationEnvelopeKind::Revoke
                    && pending[0].target_node == node("laptop-2")
            }
        },
    )
    .await;

    // Shut `laptop-1` down (full disjoint sleep!).
    laptop1.stop().await;

    // Wake `laptop-2`: pulls `Revoke (Request)`, transitions `Pending -> Revoked`, and ships reverse `Revoke (Confirm)` to `relay`!
    let laptop2_rev =
        FederatedSqliteNode::start(l2_addr, &l2_db, l2_cfg.clone(), None, true, None).await;
    wait_until(
        Duration::from_secs(3),
        "laptop-2 processes Revoke and ships reverse Revoke Confirm to relay",
        || {
            let relay_broker = relay.broker.clone();
            async move {
                let pending = relay_broker
                    .list_federation_outbox_entries(Some(FederationOutboxState::Pending), 10)
                    .await
                    .unwrap();
                pending.len() == 1
                    && pending[0].envelope_kind == FederationEnvelopeKind::Revoke
                    && pending[0].origin_node == node("laptop-2")
                    && pending[0].target_node == node("laptop-1")
            }
        },
    )
    .await;
    assert!(
        drain_http_messages(&client, &laptop2_rev.base_url, "agnes", &agnes_secret)
            .await
            .messages
            .is_empty(),
        "unread message on laptop-2 must be revoked before agnes drains"
    );
    laptop2_rev.stop().await;

    // Wake `laptop-1`: pulls reverse `Revoke (Confirm)` from `relay` and reconciles `msg_pulled` to `Revoked`!
    let laptop1_wake = FederatedSqliteNode::start(l1_addr, &l1_db, l1_cfg, None, true, None).await;
    wait_until(
        Duration::from_secs(3),
        "laptop-1 reconciles msg_pulled to Revoked via reverse Revoke Confirm",
        || {
            let l1_broker = laptop1_wake.broker.clone();
            let secret = hank_secret.clone();
            async move {
                matches!(
                    l1_broker
                        .get_message(Some("hank"), Some(&secret), msg_pulled.id.as_i64(), None)
                        .await
                        .unwrap()
                        .message
                        .status,
                    DeliveryStatus::Revoked { .. }
                )
            }
        },
    )
    .await;

    laptop1_wake.stop().await;
    relay.stop().await;
}

#[tokio::test]
async fn racing_remote_revoke_against_drain_reconciles_origin_honestly_to_delivered() {
    let client = localhost_http_client();
    let tmp = tempfile::tempdir().unwrap();
    let l1_db = tmp.path().join("laptop-1-revoke-race.sqlite3");
    let l2_db = tmp.path().join("laptop-2-revoke-race.sqlite3");

    let l1_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let l1_addr = l1_listener.local_addr().unwrap();
    let l2_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let l2_addr = l2_listener.local_addr().unwrap();

    // Start `laptop-2` with `run_forwarder: false` so reverse `DeliveryReceipt` stays buffered
    // on `laptop-2` after `agnes` drains, creating a deterministic revoke-vs-drain race!
    let laptop2 = FederatedSqliteNode::start_with_listener(
        l2_listener,
        &l2_db,
        ResolvedFederationConfig {
            local_node: node("laptop-2"),
            mode: FederationMode::Peer,
            peers: BTreeMap::from([(
                node("laptop-1"),
                make_peer_at("laptop-1", l1_addr, "shared-race", None, false, &[]),
            )]),
            default_relay: None,
            max_concurrent_peers: 4,
            request_timeout_ms: 1_500,
            initial_backoff_ms: 40,
            max_backoff_ms: 80,
            relay_pull_interval_seconds: 30,
        },
        None,
        false,
        None,
    )
    .await;
    let laptop1 = FederatedSqliteNode::start_with_listener(
        l1_listener,
        &l1_db,
        ResolvedFederationConfig {
            local_node: node("laptop-1"),
            mode: FederationMode::Peer,
            peers: BTreeMap::from([(
                node("laptop-2"),
                make_peer_at("laptop-2", l2_addr, "shared-race", None, false, &[]),
            )]),
            default_relay: None,
            max_concurrent_peers: 4,
            request_timeout_ms: 1_500,
            initial_backoff_ms: 40,
            max_backoff_ms: 80,
            relay_pull_interval_seconds: 30,
        },
        None,
        true,
        None,
    )
    .await;

    let agnes_secret = register_http_session(&client, &laptop2.base_url, "agnes", None).await;
    let hank_secret = register_http_session(&client, &laptop1.base_url, "hank", None).await;

    let sent = send_http_message(
        &client,
        &laptop1.base_url,
        "hank",
        &hank_secret,
        "agnes@laptop-2",
        Some("race-thread"),
        "already read before revoke",
    )
    .await;
    let sent_id = sent.message.unwrap().id;

    wait_until(
        Duration::from_secs(3),
        "laptop-2 ingests message before race",
        || {
            let broker = laptop1.broker.clone();
            let secret = hank_secret.clone();
            async move {
                broker
                    .get_message(Some("hank"), Some(&secret), sent_id.as_i64(), None)
                    .await
                    .unwrap()
                    .message
                    .status
                    == DeliveryStatus::Pending
            }
        },
    )
    .await;

    // `agnes` drains on `laptop-2` BEFORE `hank` calls revoke (reverse receipt stays unsent on `laptop-2`).
    let drained_l2 = drain_http_messages(&client, &laptop2.base_url, "agnes", &agnes_secret).await;
    assert_eq!(drained_l2.messages.len(), 1);
    let l2_msg_id = drained_l2.messages[0].id;
    let l2_record = laptop2
        .broker
        .get_message(Some("agnes"), Some(&agnes_secret), l2_msg_id.as_i64(), None)
        .await
        .unwrap()
        .message;
    let DeliveryStatus::Delivered {
        at: expected_delivered_at,
    } = l2_record.status
    else {
        panic!(
            "expected delivered status on laptop-2, got {:?}",
            l2_record.status
        );
    };

    // `hank` calls revoke while `laptop-1` still sees `Pending` -> sends `Revoke` tombstone ->
    // `laptop-2` responds `200 OK { revoked: false, state: "delivered", delivered_at }` ->
    // `laptop-1` reconciles honestly to `Delivered { at: expected_delivered_at }`!
    let rev_resp = revoke_http_message(
        &client,
        &laptop1.base_url,
        "hank",
        &hank_secret,
        sent_id.as_i64(),
    )
    .await;
    assert!(rev_resp.remote_revoke_queued);

    wait_until(
        Duration::from_secs(3),
        "laptop-1 reconciles racing revoke honestly to Delivered",
        || {
            let broker = laptop1.broker.clone();
            let secret = hank_secret.clone();
            async move {
                broker
                    .get_message(Some("hank"), Some(&secret), sent_id.as_i64(), None)
                    .await
                    .unwrap()
                    .message
                    .status
                    == DeliveryStatus::Delivered {
                        at: expected_delivered_at,
                    }
            }
        },
    )
    .await;

    // Destination message remains intact (`Delivered`) with zero data loss.
    let l2_after = laptop2
        .broker
        .get_message(Some("agnes"), Some(&agnes_secret), l2_msg_id.as_i64(), None)
        .await
        .unwrap()
        .message;
    assert_eq!(
        l2_after.status,
        DeliveryStatus::Delivered {
            at: expected_delivered_at,
        }
    );
    assert_eq!(l2_after.body, "already read before revoke");

    laptop1.stop().await;
    laptop2.stop().await;
}

#[tokio::test]
async fn reverse_delivery_receipt_and_ack_sync_across_partitions_relays_replays_and_anti_spoofing()
{
    let client = localhost_http_client();
    let tmp = tempfile::tempdir().unwrap();
    let relay_db = tmp.path().join("relay-ack-sync.sqlite3");
    let l1_db = tmp.path().join("laptop-1-ack-sync.sqlite3");
    let l2_db = tmp.path().join("laptop-2-ack-sync.sqlite3");

    let l1_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let l1_addr = l1_listener.local_addr().unwrap();
    let l2_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let l2_addr = l2_listener.local_addr().unwrap();

    let relay = FederatedSqliteNode::start(
        "127.0.0.1:0".parse().unwrap(),
        &relay_db,
        ResolvedFederationConfig {
            local_node: node("relay"),
            mode: FederationMode::Relay,
            peers: BTreeMap::from([
                (
                    node("laptop-1"),
                    make_peer_at("laptop-1", l1_addr, "sec-l1-ack", None, false, &[]),
                ),
                (
                    node("laptop-2"),
                    make_peer_at("laptop-2", l2_addr, "sec-l2-ack", None, false, &[]),
                ),
            ]),
            default_relay: None,
            max_concurrent_peers: 4,
            request_timeout_ms: 1_500,
            initial_backoff_ms: 30_000,
            max_backoff_ms: 30_000,
            relay_pull_interval_seconds: 60,
        },
        None,
        false,
        None,
    )
    .await;
    let relay_addr = relay.addr;

    let l2_cfg = ResolvedFederationConfig {
        local_node: node("laptop-2"),
        mode: FederationMode::Peer,
        peers: BTreeMap::from([(
            node("relay"),
            make_peer_at("relay", relay_addr, "sec-l2-ack", None, true, &["laptop-1"]),
        )]),
        default_relay: Some(node("relay")),
        max_concurrent_peers: 4,
        request_timeout_ms: 1_500,
        initial_backoff_ms: 40,
        max_backoff_ms: 80,
        relay_pull_interval_seconds: 60,
    };
    let l2_seed = FederatedSqliteNode::start_with_listener(
        l2_listener,
        &l2_db,
        l2_cfg.clone(),
        None,
        false,
        None,
    )
    .await;
    let agnes_secret = register_http_session(&client, &l2_seed.base_url, "agnes", None).await;
    l2_seed.stop().await;

    let l1_cfg = ResolvedFederationConfig {
        local_node: node("laptop-1"),
        mode: FederationMode::Peer,
        peers: BTreeMap::from([
            (
                node("relay"),
                make_peer_at("relay", relay_addr, "sec-l1-ack", None, true, &["laptop-2"]),
            ),
            (
                node("laptop-2"),
                make_peer_at(
                    "laptop-2",
                    l2_addr,
                    "unused-direct",
                    Some("relay"),
                    false,
                    &[],
                ),
            ),
            (
                node("laptop-3"),
                make_peer_at(
                    "laptop-3",
                    "127.0.0.1:1".parse().unwrap(),
                    "sec-l3-spoof",
                    None,
                    false,
                    &[],
                ),
            ),
        ]),
        default_relay: Some(node("relay")),
        max_concurrent_peers: 4,
        request_timeout_ms: 1_500,
        initial_backoff_ms: 40,
        max_backoff_ms: 80,
        relay_pull_interval_seconds: 60,
    };
    let laptop1 = FederatedSqliteNode::start_with_listener(
        l1_listener,
        &l1_db,
        l1_cfg.clone(),
        None,
        true,
        None,
    )
    .await;
    let hank_secret = register_http_session(&client, &laptop1.base_url, "hank", None).await;

    // 1. Send `m1` (`require_ack: true, ack_timeout_seconds: 30`) and `m2` while `laptop-2` is offline.
    let send_m1_resp = client
        .post(format!("{}/messages/send", laptop1.base_url))
        .json(&SendMessageRequest {
            from_session: Some("hank".to_owned()),
            session_secret: Some(hank_secret.clone()),
            to_session: Some("agnes@laptop-2".to_owned()),
            thread_id: Some("ack-flow".to_owned()),
            body: "deploy release".to_owned(),
            require_ack: Some(true),
            ack_timeout_seconds: Some(30),
            ..SendMessageRequest::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(send_m1_resp.status(), StatusCode::OK);
    let m1_id = send_m1_resp
        .json::<SendMessageResponse>()
        .await
        .unwrap()
        .message
        .unwrap()
        .id;

    let m2_id = send_http_message(
        &client,
        &laptop1.base_url,
        "hank",
        &hank_secret,
        "agnes@laptop-2",
        Some("ack-fail"),
        "run failing check",
    )
    .await
    .message
    .unwrap()
    .id;

    wait_until(
        Duration::from_secs(3),
        "m1 and m2 buffered on relay",
        || {
            let relay_broker = relay.broker.clone();
            async move {
                relay_broker
                    .list_federation_outbox_entries(Some(FederationOutboxState::Pending), 10)
                    .await
                    .unwrap()
                    .len()
                    == 2
            }
        },
    )
    .await;

    // `ack_deadline_at_ms` MUST remain `None` while message is only relayed / undelivered.
    let m1_before_delivery = laptop1
        .broker
        .get_message(Some("hank"), Some(&hank_secret), m1_id.as_i64(), None)
        .await
        .unwrap()
        .message;
    assert_eq!(m1_before_delivery.status, DeliveryStatus::QueuedForPeer);
    assert_eq!(m1_before_delivery.ack_deadline_at_ms, None);

    // Shut `laptop-1` down (disjoint sleep!).
    laptop1.stop().await;

    // 2. Wake `laptop-2`: pulls `m1` and `m2`, `agnes` drains and acks `m1` (`accepted -> started -> finished`)
    //    and `m2` (`failed` with note), forwarding all reverse receipts & acks to `relay`.
    let laptop2 = FederatedSqliteNode::start(l2_addr, &l2_db, l2_cfg, None, true, None).await;
    wait_until(
        Duration::from_secs(3),
        "laptop-2 pulls m1 and m2 from relay",
        || {
            let relay_broker = relay.broker.clone();
            async move {
                relay_broker
                    .list_federation_outbox_entries(Some(FederationOutboxState::Delivered), 10)
                    .await
                    .unwrap()
                    .len()
                    == 2
            }
        },
    )
    .await;

    let drained = drain_http_messages(&client, &laptop2.base_url, "agnes", &agnes_secret).await;
    assert_eq!(drained.messages.len(), 2);
    let l2_m1 = drained.messages[0].id;
    let l2_m2 = drained.messages[1].id;

    let l2_m1_record = laptop2
        .broker
        .get_message(Some("agnes"), Some(&agnes_secret), l2_m1.as_i64(), None)
        .await
        .unwrap()
        .message;
    let DeliveryStatus::Delivered {
        at: m1_delivered_at,
    } = l2_m1_record.status
    else {
        panic!("expected delivered status for m1 on laptop-2");
    };

    ack_http_message(
        &client,
        &laptop2.base_url,
        "agnes",
        &agnes_secret,
        l2_m1.as_i64(),
        AckStatus::Accepted,
        Some("picked up"),
    )
    .await;
    ack_http_message(
        &client,
        &laptop2.base_url,
        "agnes",
        &agnes_secret,
        l2_m1.as_i64(),
        AckStatus::Started,
        Some("running"),
    )
    .await;
    ack_http_message(
        &client,
        &laptop2.base_url,
        "agnes",
        &agnes_secret,
        l2_m1.as_i64(),
        AckStatus::Finished,
        Some("all green"),
    )
    .await;
    ack_http_message(
        &client,
        &laptop2.base_url,
        "agnes",
        &agnes_secret,
        l2_m2.as_i64(),
        AckStatus::Failed,
        Some("disk full"),
    )
    .await;

    // Wait until all 6 reverse envelopes (2 delivery_receipt + 3 acks for m1 + 1 ack for m2) land on `relay`.
    wait_until(
        Duration::from_secs(3),
        "all 6 reverse envelopes reach relay targeting laptop-1",
        || {
            let relay_broker = relay.broker.clone();
            async move {
                let pending = relay_broker
                    .list_federation_outbox_entries(Some(FederationOutboxState::Pending), 20)
                    .await
                    .unwrap();
                pending.len() == 6
                    && pending
                        .iter()
                        .all(|row| row.target_node == node("laptop-1"))
            }
        },
    )
    .await;
    laptop2.stop().await;

    // 3. Wake `laptop-1`: pulls all 6 reverse envelopes from `relay` and applies them cleanly.
    let laptop1_wake = FederatedSqliteNode::start(l1_addr, &l1_db, l1_cfg, None, true, None).await;
    wait_until(
        Duration::from_secs(3),
        "laptop-1 pulls and applies all 6 reverse envelopes",
        || {
            let l1_broker = laptop1_wake.broker.clone();
            let secret = hank_secret.clone();
            async move {
                let m1 = l1_broker
                    .get_message(Some("hank"), Some(&secret), m1_id.as_i64(), None)
                    .await
                    .unwrap()
                    .message;
                let m2 = l1_broker
                    .get_message(Some("hank"), Some(&secret), m2_id.as_i64(), None)
                    .await
                    .unwrap()
                    .message;
                m1.ack_state == AckState::Finished && m2.ack_state == AckState::Failed
            }
        },
    )
    .await;

    let final_m1 = laptop1_wake
        .broker
        .get_message(Some("hank"), Some(&hank_secret), m1_id.as_i64(), None)
        .await
        .unwrap()
        .message;
    assert_eq!(
        final_m1.status,
        DeliveryStatus::Delivered {
            at: m1_delivered_at
        }
    );
    assert_eq!(final_m1.ack_state, AckState::Finished);
    assert_eq!(final_m1.ack_note.as_deref(), Some("all green"));
    assert_eq!(final_m1.ack_deadline_at_ms, None);
    assert_eq!(final_m1.delivery_attempts, 1);

    let final_m2 = laptop1_wake
        .broker
        .get_message(Some("hank"), Some(&hank_secret), m2_id.as_i64(), None)
        .await
        .unwrap()
        .message;
    assert!(matches!(final_m2.status, DeliveryStatus::Delivered { .. }));
    assert_eq!(final_m2.ack_state, AckState::Failed);
    assert_eq!(final_m2.ack_note.as_deref(), Some("disk full"));

    // 4. Out-of-order `Ack (Started)` before `DeliveryReceipt`, ack_deadline_at_ms activation,
    //    idempotent duplicate/stale replays, and anti-spoofing `403 Forbidden` from `laptop-3`!
    let send_m3_resp = client
        .post(format!("{}/messages/send", laptop1_wake.base_url))
        .json(&SendMessageRequest {
            from_session: Some("hank".to_owned()),
            session_secret: Some(hank_secret.clone()),
            to_session: Some("agnes@laptop-2".to_owned()),
            thread_id: Some("ooo-ack".to_owned()),
            body: "out of order ack test".to_owned(),
            require_ack: Some(true),
            ack_timeout_seconds: Some(20),
            ..SendMessageRequest::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(send_m3_resp.status(), StatusCode::OK);
    let m3_id = send_m3_resp
        .json::<SendMessageResponse>()
        .await
        .unwrap()
        .message
        .unwrap()
        .id;
    let m3_record = laptop1_wake
        .broker
        .get_message(Some("hank"), Some(&hank_secret), m3_id.as_i64(), None)
        .await
        .unwrap()
        .message;
    let m3_env_id = m3_record
        .envelope_id
        .expect("federated send has envelope_id");
    assert_eq!(m3_record.ack_deadline_at_ms, None);

    let t_deliv = TimestampMs::new(1_700_000_010_000).unwrap();
    let t_started = TimestampMs::new(1_700_000_015_000).unwrap();
    let t_stale = TimestampMs::new(1_700_000_012_000).unwrap();
    let t_finished = TimestampMs::new(1_700_000_020_000).unwrap();

    // Anti-spoofing: authenticated peer `laptop-3` tries to forge DeliveryReceipt / Ack / Revoke Confirm
    // for `m3` (addressed to `laptop-2`) -> ALL rejected with 403 Forbidden!
    let spoof_receipt = FederationEnvelope::for_delivery_receipt(
        envelope_id(901),
        node("laptop-3"),
        node("laptop-1"),
        Some(m3_id),
        &FederationDeliveryReceiptPayload {
            original_envelope_id: m3_env_id.clone(),
            delivered_at: t_deliv,
        },
    )
    .unwrap();
    assert_eq!(
        post_ingest(
            &client,
            &laptop1_wake.base_url,
            Some("laptop-3"),
            Some("sec-l3-spoof"),
            &IngestRequest::from(spoof_receipt),
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    let spoof_ack = FederationEnvelope::for_ack(
        envelope_id(902),
        node("laptop-3"),
        node("laptop-1"),
        Some(m3_id),
        &FederationAckPayload {
            original_envelope_id: m3_env_id.clone(),
            ack_status: AckStatus::Finished,
            ack_note: Some("forged".to_owned()),
            updated_at: t_finished,
            delivered_at: Some(t_deliv),
        },
    )
    .unwrap();
    assert_eq!(
        post_ingest(
            &client,
            &laptop1_wake.base_url,
            Some("laptop-3"),
            Some("sec-l3-spoof"),
            &IngestRequest::from(spoof_ack),
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    let spoof_revoke = FederationEnvelope::for_revoke(
        envelope_id(903),
        node("laptop-3"),
        node("laptop-1"),
        Some(m3_id),
        &FederationRevokePayload {
            original_envelope_id: m3_env_id.clone(),
            revoked_at: t_finished,
            action: FederationRevokeAction::Confirm,
        },
    )
    .unwrap();
    assert_eq!(
        post_ingest(
            &client,
            &laptop1_wake.base_url,
            Some("laptop-3"),
            Some("sec-l3-spoof"),
            &IngestRequest::from(spoof_revoke),
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );

    // Legitimate out-of-order `Ack (Started)` via trusted `relay` promotes `m3` to `Delivered`
    // and activates `ack_deadline_at_ms = t_started + 20_000`.
    let ooo_started = FederationEnvelope::for_ack(
        envelope_id(910),
        node("laptop-2"),
        node("laptop-1"),
        Some(m3_id),
        &FederationAckPayload {
            original_envelope_id: m3_env_id.clone(),
            ack_status: AckStatus::Started,
            ack_note: Some("in progress".to_owned()),
            updated_at: t_started,
            delivered_at: Some(t_deliv),
        },
    )
    .unwrap();
    let started_resp = post_ingest(
        &client,
        &laptop1_wake.base_url,
        Some("relay"),
        Some("sec-l1-ack"),
        &IngestRequest::from(ooo_started.clone()),
    )
    .await;
    assert_eq!(started_resp.status(), StatusCode::OK);
    assert!(
        !started_resp
            .json::<IngestResponse>()
            .await
            .unwrap()
            .deduplicated
    );

    let m3_started = laptop1_wake
        .broker
        .get_message(Some("hank"), Some(&hank_secret), m3_id.as_i64(), None)
        .await
        .unwrap()
        .message;
    assert_eq!(m3_started.status, DeliveryStatus::Delivered { at: t_deliv });
    assert_eq!(m3_started.ack_state, AckState::Started);
    assert_eq!(
        m3_started.ack_deadline_at_ms,
        Some(TimestampMs::new(t_started.as_i64() + 20_000).unwrap())
    );

    // Duplicate `Ack (Started)`, stale `Ack (Accepted)`, and late `DeliveryReceipt` all deduplicate cleanly!
    let dup_started = post_ingest(
        &client,
        &laptop1_wake.base_url,
        Some("relay"),
        Some("sec-l1-ack"),
        &IngestRequest::from(ooo_started),
    )
    .await;
    assert_eq!(dup_started.status(), StatusCode::OK);
    assert!(
        dup_started
            .json::<IngestResponse>()
            .await
            .unwrap()
            .deduplicated
    );

    let stale_accepted = FederationEnvelope::for_ack(
        envelope_id(911),
        node("laptop-2"),
        node("laptop-1"),
        Some(m3_id),
        &FederationAckPayload {
            original_envelope_id: m3_env_id.clone(),
            ack_status: AckStatus::Accepted,
            ack_note: Some("stale".to_owned()),
            updated_at: t_stale,
            delivered_at: Some(t_deliv),
        },
    )
    .unwrap();
    let stale_resp = post_ingest(
        &client,
        &laptop1_wake.base_url,
        Some("relay"),
        Some("sec-l1-ack"),
        &IngestRequest::from(stale_accepted),
    )
    .await;
    assert_eq!(stale_resp.status(), StatusCode::OK);
    assert!(
        stale_resp
            .json::<IngestResponse>()
            .await
            .unwrap()
            .deduplicated
    );

    let late_receipt = FederationEnvelope::for_delivery_receipt(
        envelope_id(912),
        node("laptop-2"),
        node("laptop-1"),
        Some(m3_id),
        &FederationDeliveryReceiptPayload {
            original_envelope_id: m3_env_id.clone(),
            delivered_at: t_deliv,
        },
    )
    .unwrap();
    let late_receipt_resp = post_ingest(
        &client,
        &laptop1_wake.base_url,
        Some("relay"),
        Some("sec-l1-ack"),
        &IngestRequest::from(late_receipt),
    )
    .await;
    assert_eq!(late_receipt_resp.status(), StatusCode::OK);
    assert!(
        late_receipt_resp
            .json::<IngestResponse>()
            .await
            .unwrap()
            .deduplicated
    );

    // Terminal `Finished` clears `ack_deadline_at_ms`, and late `Failed` is deduplicated without regressing.
    let finish_env = FederationEnvelope::for_ack(
        envelope_id(913),
        node("laptop-2"),
        node("laptop-1"),
        Some(m3_id),
        &FederationAckPayload {
            original_envelope_id: m3_env_id.clone(),
            ack_status: AckStatus::Finished,
            ack_note: Some("done".to_owned()),
            updated_at: t_finished,
            delivered_at: Some(t_deliv),
        },
    )
    .unwrap();
    let finish_resp = post_ingest(
        &client,
        &laptop1_wake.base_url,
        Some("relay"),
        Some("sec-l1-ack"),
        &IngestRequest::from(finish_env),
    )
    .await;
    assert_eq!(finish_resp.status(), StatusCode::OK);
    assert!(
        !finish_resp
            .json::<IngestResponse>()
            .await
            .unwrap()
            .deduplicated
    );

    let late_failed = FederationEnvelope::for_ack(
        envelope_id(914),
        node("laptop-2"),
        node("laptop-1"),
        Some(m3_id),
        &FederationAckPayload {
            original_envelope_id: m3_env_id,
            ack_status: AckStatus::Failed,
            ack_note: Some("late err".to_owned()),
            updated_at: TimestampMs::new(t_finished.as_i64() + 1_000).unwrap(),
            delivered_at: Some(t_deliv),
        },
    )
    .unwrap();
    let late_failed_resp = post_ingest(
        &client,
        &laptop1_wake.base_url,
        Some("relay"),
        Some("sec-l1-ack"),
        &IngestRequest::from(late_failed),
    )
    .await;
    assert_eq!(late_failed_resp.status(), StatusCode::OK);
    assert!(
        late_failed_resp
            .json::<IngestResponse>()
            .await
            .unwrap()
            .deduplicated
    );
    let m3_final = laptop1_wake
        .broker
        .get_message(Some("hank"), Some(&hank_secret), m3_id.as_i64(), None)
        .await
        .unwrap()
        .message;
    assert_eq!(m3_final.ack_state, AckState::Finished);
    assert_eq!(m3_final.ack_note.as_deref(), Some("done"));
    assert_eq!(m3_final.ack_deadline_at_ms, None);

    laptop1_wake.stop().await;
    relay.stop().await;
}

#[tokio::test]
async fn cross_node_send_wait_reply_seconds_returns_remote_reply_immediately_on_ingest() {
    let client = localhost_http_client();
    let tmp = tempfile::tempdir().unwrap();
    let l1_db = tmp.path().join("laptop-1-wait-reply.sqlite3");
    let l2_db = tmp.path().join("laptop-2-wait-reply.sqlite3");

    let l1_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let l1_addr = l1_listener.local_addr().unwrap();
    let l2_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let l2_addr = l2_listener.local_addr().unwrap();

    let laptop2 = FederatedSqliteNode::start_with_listener(
        l2_listener,
        &l2_db,
        ResolvedFederationConfig {
            local_node: node("laptop-2"),
            mode: FederationMode::Peer,
            peers: BTreeMap::from([(
                node("laptop-1"),
                make_peer_at("laptop-1", l1_addr, "shared-wait-reply", None, false, &[]),
            )]),
            default_relay: None,
            max_concurrent_peers: 4,
            request_timeout_ms: 1_500,
            initial_backoff_ms: 40,
            max_backoff_ms: 80,
            relay_pull_interval_seconds: 30,
        },
        None,
        true,
        None,
    )
    .await;
    let laptop1 = FederatedSqliteNode::start_with_listener(
        l1_listener,
        &l1_db,
        ResolvedFederationConfig {
            local_node: node("laptop-1"),
            mode: FederationMode::Peer,
            peers: BTreeMap::from([(
                node("laptop-2"),
                make_peer_at("laptop-2", l2_addr, "shared-wait-reply", None, false, &[]),
            )]),
            default_relay: None,
            max_concurrent_peers: 4,
            request_timeout_ms: 1_500,
            initial_backoff_ms: 40,
            max_backoff_ms: 80,
            relay_pull_interval_seconds: 30,
        },
        None,
        true,
        None,
    )
    .await;

    let agnes_secret = register_http_session(&client, &laptop2.base_url, "agnes", None).await;
    let hank_secret = register_http_session(&client, &laptop1.base_url, "hank", None).await;

    // 1. Spawn `hank@laptop-1` calling `send(..., wait_reply_seconds: 10)` to `agnes@laptop-2`.
    let wait_client = client.clone();
    let l1_url = laptop1.base_url.clone();
    let hank_sec_clone = hank_secret.clone();
    let send_task = tokio::spawn(async move {
        let resp = wait_client
            .post(format!("{l1_url}/messages/send"))
            .json(&SendMessageRequest {
                from_session: Some("hank".to_owned()),
                session_secret: Some(hank_sec_clone),
                to_session: Some("agnes@laptop-2".to_owned()),
                thread_id: Some("sync-rpc".to_owned()),
                body: "ping from laptop-1".to_owned(),
                wait_reply_seconds: Some(10),
                ..SendMessageRequest::default()
            })
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        resp.json::<SendMessageResponse>().await.unwrap()
    });

    // 2. `agnes@laptop-2` blocks in `wait` (5s), receives `"ping from laptop-1"`, and immediately replies.
    let agnes_wait_resp = client
        .post(format!("{}/messages/wait", laptop2.base_url))
        .json(&WaitForMessageRequest {
            session_id: Some("agnes".to_owned()),
            session_secret: Some(agnes_secret.clone()),
            timeout_seconds: Some(5),
            ..WaitForMessageRequest::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(agnes_wait_resp.status(), StatusCode::OK);
    let agnes_inbox: WaitForMessageResponse = agnes_wait_resp.json().await.unwrap();
    assert_eq!(agnes_inbox.messages.len(), 1);
    assert_eq!(
        agnes_inbox.messages[0].from_session.as_str(),
        "hank@laptop-1"
    );
    assert_eq!(
        agnes_inbox.messages[0].body.as_deref(),
        Some("ping from laptop-1")
    );

    let reply_sent = send_http_message(
        &client,
        &laptop2.base_url,
        "agnes",
        &agnes_secret,
        agnes_inbox.messages[0].from_session.as_str(),
        agnes_inbox.messages[0].thread_id.as_deref(),
        "pong from laptop-2",
    )
    .await;
    let reply_sent_id = reply_sent.message.unwrap().id;

    // 3. `hank`'s blocked `send(..., wait_reply_seconds)` returns `agnes`'s reply immediately on ingest!
    let send_resp = tokio::time::timeout(Duration::from_secs(4), send_task)
        .await
        .expect("cross-node wait_reply_seconds must return promptly upon reply ingest")
        .unwrap();
    assert!(!send_resp.reply_timed_out);
    let reply = send_resp
        .reply
        .expect("send(..., wait_reply_seconds) must carry the remote reply");
    assert_eq!(reply.from_session.as_str(), "agnes@laptop-2");
    assert_eq!(reply.thread_id.as_deref(), Some("sync-rpc"));
    assert_eq!(reply.body.as_deref(), Some("pong from laptop-2"));

    // 4. Reverse `DeliveryReceipt` from `hank`'s `drain_matching_reply` propagates back to `laptop-2`,
    //    advancing `agnes`'s reply message to `Delivered`!
    wait_until(
        Duration::from_secs(3),
        "reverse delivery receipt marks agnes's reply Delivered on laptop-2",
        || {
            let broker = laptop2.broker.clone();
            let secret = agnes_secret.clone();
            async move {
                matches!(
                    broker
                        .get_message(Some("agnes"), Some(&secret), reply_sent_id.as_i64(), None)
                        .await
                        .unwrap()
                        .message
                        .status,
                    DeliveryStatus::Delivered { .. }
                )
            }
        },
    )
    .await;

    laptop1.stop().await;
    laptop2.stop().await;
}

#[tokio::test]
async fn origin_revoke_during_in_flight_http_push_handles_both_success_and_failure_without_leak() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use axum::routing::post;
    use axum::{Json, Router};
    use tokio::sync::Notify;

    let client = localhost_http_client();
    let tmp = tempfile::tempdir().unwrap();
    let l1_db = tmp.path().join("laptop-1-inflight-revoke.sqlite3");

    // Gated mock destination peer: holds each `Message` POST open behind `release_gate` so the
    // test deterministically calls `revoke_message` mid-HTTP-flight!
    let msg_arrived = Arc::new(Notify::new());
    let release_gate = Arc::new(Notify::new());
    let fail_next_message = Arc::new(AtomicBool::new(false));
    let seen_kinds: Arc<Mutex<Vec<FederationEnvelopeKind>>> = Arc::new(Mutex::new(Vec::new()));

    let arrived_tx = Arc::clone(&msg_arrived);
    let gate_rx = Arc::clone(&release_gate);
    let fail_flag = Arc::clone(&fail_next_message);
    let kinds_log = Arc::clone(&seen_kinds);
    let mock_app = Router::new().route(
        "/federation/ingest",
        post(move |Json(req): Json<IngestRequest>| {
            let arrived_tx = Arc::clone(&arrived_tx);
            let gate_rx = Arc::clone(&gate_rx);
            let fail_flag = Arc::clone(&fail_flag);
            let kinds_log = Arc::clone(&kinds_log);
            async move {
                let kind = req.envelope.kind;
                kinds_log.lock().await.push(kind);
                match kind {
                    FederationEnvelopeKind::Message => {
                        let released = gate_rx.notified();
                        tokio::pin!(released);
                        released.as_mut().enable();
                        arrived_tx.notify_waiters();
                        released.await;
                        if fail_flag.load(Ordering::Acquire) {
                            (
                                StatusCode::SERVICE_UNAVAILABLE,
                                Json(json!({ "error": "transient failure mid-flight" })),
                            )
                        } else {
                            (
                                StatusCode::OK,
                                Json(
                                    serde_json::to_value(IngestResponse::accepted_local(
                                        MessageId::new(1).unwrap(),
                                        false,
                                    ))
                                    .unwrap(),
                                ),
                            )
                        }
                    }
                    FederationEnvelopeKind::Revoke => (
                        StatusCode::OK,
                        Json(
                            serde_json::to_value(IngestResponse::revoked_confirmed(
                                Some(MessageId::new(1).unwrap()),
                                false,
                            ))
                            .unwrap(),
                        ),
                    ),
                    FederationEnvelopeKind::DeliveryReceipt | FederationEnvelopeKind::Ack => (
                        StatusCode::OK,
                        Json(
                            serde_json::to_value(IngestResponse::accepted_control(None, false))
                                .unwrap(),
                        ),
                    ),
                }
            }
        }),
    );
    let mock_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = mock_listener.local_addr().unwrap();
    let mock_handle = tokio::spawn(async move {
        let _ = axum::serve(mock_listener, mock_app).await;
    });

    let laptop1 = FederatedSqliteNode::start(
        "127.0.0.1:0".parse().unwrap(),
        &l1_db,
        ResolvedFederationConfig {
            local_node: node("laptop-1"),
            mode: FederationMode::Peer,
            peers: BTreeMap::from([(
                node("laptop-2"),
                make_peer_at("laptop-2", mock_addr, "sec-inflight", None, false, &[]),
            )]),
            default_relay: None,
            max_concurrent_peers: 4,
            request_timeout_ms: 5_000,
            initial_backoff_ms: 40,
            max_backoff_ms: 80,
            relay_pull_interval_seconds: 60,
        },
        None,
        true,
        None,
    )
    .await;
    let hank_secret = register_http_session(&client, &laptop1.base_url, "hank", None).await;

    // --- Subcase A: In-flight `Message` POST succeeds -> origin MUST ship `Revoke` tombstone! ---
    let arrived_a = msg_arrived.notified();
    tokio::pin!(arrived_a);
    arrived_a.as_mut().enable();

    let msg_a = send_http_message(
        &client,
        &laptop1.base_url,
        "hank",
        &hank_secret,
        "agnes@laptop-2",
        Some("inflight-ok"),
        "in-flight push succeeds",
    )
    .await
    .message
    .unwrap();
    tokio::time::timeout(Duration::from_secs(3), arrived_a)
        .await
        .expect("forwarder must hold Message POST in flight at mock peer");

    // Revoke while `Message` POST is mid-flight -> honest `remote_revoke_queued: true` & `QueuedForPeer`!
    let rev_a = revoke_http_message(
        &client,
        &laptop1.base_url,
        "hank",
        &hank_secret,
        msg_a.id.as_i64(),
    )
    .await;
    assert!(
        rev_a.remote_revoke_queued,
        "in-flight revoke must queue best-effort remote tombstone instead of falsely cancelling locally"
    );
    assert_eq!(rev_a.message.status, DeliveryStatus::QueuedForPeer);

    // Release mock peer returning 200 OK for `Message` -> forwarder ships `Revoke` next and reconciles!
    release_gate.notify_waiters();
    wait_until(
        Duration::from_secs(3),
        "origin reconciles msg_a to Revoked after shipping Revoke tombstone",
        || {
            let broker = laptop1.broker.clone();
            let secret = hank_secret.clone();
            async move {
                matches!(
                    broker
                        .get_message(Some("hank"), Some(&secret), msg_a.id.as_i64(), None)
                        .await
                        .unwrap()
                        .message
                        .status,
                    DeliveryStatus::Revoked { .. }
                )
            }
        },
    )
    .await;
    assert_eq!(
        *seen_kinds.lock().await,
        vec![
            FederationEnvelopeKind::Message,
            FederationEnvelopeKind::Revoke,
        ],
        "destination must receive compensating Revoke tombstone immediately after in-flight Message succeeds"
    );

    // --- Subcase B: In-flight `Message` POST fails (`503`) -> origin settles locally with ZERO tombstone! ---
    seen_kinds.lock().await.clear();
    fail_next_message.store(true, Ordering::Release);
    let arrived_b = msg_arrived.notified();
    tokio::pin!(arrived_b);
    arrived_b.as_mut().enable();

    let msg_b = send_http_message(
        &client,
        &laptop1.base_url,
        "hank",
        &hank_secret,
        "agnes@laptop-2",
        Some("inflight-fail"),
        "in-flight push fails",
    )
    .await
    .message
    .unwrap();
    tokio::time::timeout(Duration::from_secs(3), arrived_b)
        .await
        .expect("forwarder must hold second Message POST in flight at mock peer");

    let rev_b = revoke_http_message(
        &client,
        &laptop1.base_url,
        "hank",
        &hank_secret,
        msg_b.id.as_i64(),
    )
    .await;
    assert!(rev_b.remote_revoke_queued);
    assert_eq!(rev_b.message.status, DeliveryStatus::QueuedForPeer);

    // Release mock peer returning `503` -> origin atomically settles msg_b to `Revoked` and cancels both outbox rows!
    release_gate.notify_waiters();
    wait_until(
        Duration::from_secs(3),
        "origin settles failed in-flight send locally to Revoked",
        || {
            let broker = laptop1.broker.clone();
            let secret = hank_secret.clone();
            async move {
                let msg = broker
                    .get_message(Some("hank"), Some(&secret), msg_b.id.as_i64(), None)
                    .await
                    .unwrap()
                    .message;
                let pending = broker
                    .list_federation_outbox_entries(Some(FederationOutboxState::Pending), 20)
                    .await
                    .unwrap();
                matches!(msg.status, DeliveryStatus::Revoked { .. }) && pending.is_empty()
            }
        },
    )
    .await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        *seen_kinds.lock().await,
        vec![FederationEnvelopeKind::Message],
        "aborted in-flight send settled locally must not ship a superfluous Revoke tombstone"
    );

    laptop1.stop().await;
    mock_handle.abort();
}

#[tokio::test]
async fn relay_revoke_while_buffered_message_is_pulled_unacked_forwards_tombstone_instead_of_false_ok()
 {
    let client = localhost_http_client();
    let tmp = tempfile::tempdir().unwrap();
    let relay_db = tmp.path().join("relay-pulled-race.sqlite3");
    let l2_db = tmp.path().join("laptop-2-pulled-race.sqlite3");

    let relay = FederatedSqliteNode::start(
        "127.0.0.1:0".parse().unwrap(),
        &relay_db,
        ResolvedFederationConfig {
            local_node: node("relay"),
            mode: FederationMode::Relay,
            peers: BTreeMap::from([
                (
                    node("laptop-1"),
                    make_peer_at(
                        "laptop-1",
                        "127.0.0.1:1".parse().unwrap(),
                        "sec-l1-pullrace",
                        None,
                        false,
                        &[],
                    ),
                ),
                (
                    node("laptop-2"),
                    make_peer_at(
                        "laptop-2",
                        "127.0.0.1:1".parse().unwrap(),
                        "sec-l2-pullrace",
                        None,
                        false,
                        &[],
                    ),
                ),
            ]),
            default_relay: None,
            max_concurrent_peers: 4,
            request_timeout_ms: 1_500,
            initial_backoff_ms: 30_000,
            max_backoff_ms: 30_000,
            relay_pull_interval_seconds: 60,
        },
        None,
        false,
        None,
    )
    .await;

    let laptop2 = FederatedSqliteNode::start(
        "127.0.0.1:0".parse().unwrap(),
        &l2_db,
        ResolvedFederationConfig {
            local_node: node("laptop-2"),
            mode: FederationMode::Peer,
            peers: BTreeMap::from([(
                node("relay"),
                make_peer_at(
                    "relay",
                    relay.addr,
                    "sec-l2-pullrace",
                    None,
                    true,
                    &["laptop-1"],
                ),
            )]),
            default_relay: Some(node("relay")),
            max_concurrent_peers: 4,
            request_timeout_ms: 1_500,
            initial_backoff_ms: 40,
            max_backoff_ms: 80,
            relay_pull_interval_seconds: 60,
        },
        None,
        false,
        None,
    )
    .await;
    let agnes_secret = register_http_session(&client, &laptop2.base_url, "agnes", None).await;

    // 1. Buffer `Message` on `relay` from `laptop-1` for `laptop-2`.
    let msg_env = message_envelope(
        880,
        "laptop-1",
        "laptop-2",
        Some(1),
        basic_payload("hank", "agnes", "pulled before revoke arrives"),
    );
    assert_eq!(
        post_ingest(
            &client,
            &relay.base_url,
            Some("laptop-1"),
            Some("sec-l1-pullrace"),
            &IngestRequest::from(msg_env),
        )
        .await
        .status(),
        StatusCode::ACCEPTED
    );

    // 2. `laptop-2` pulls `Message` from `relay` (does NOT call `pull/ack` yet!) and ingests it locally.
    let pulled = post_pull(
        &client,
        &relay.base_url,
        "laptop-2",
        "sec-l2-pullrace",
        &PullRequest::default(),
    )
    .await;
    assert_eq!(pulled.status(), StatusCode::OK);
    let pulled_body: PullResponse = pulled.json().await.unwrap();
    assert_eq!(pulled_body.envelopes.len(), 1);
    laptop2
        .broker
        .ingest_federation_envelope(&node("relay"), pulled_body.envelopes[0].envelope.clone())
        .await
        .unwrap();

    // 3. While `Message` is still pulled-unacked on `relay`, `laptop-1` sends `Revoke (Request)`!
    //    `relay` MUST return `202 Accepted` (`relayed: true`) and enqueue forward `Revoke`,
    //    NOT falsely confirm `200 OK { revoked: true }`!
    let rev_env = FederationEnvelope::for_revoke(
        envelope_id(880),
        node("laptop-1"),
        node("laptop-2"),
        Some(MessageId::new(1).unwrap()),
        &FederationRevokePayload {
            original_envelope_id: envelope_id(880),
            revoked_at: TimestampMs::new(1_700_000_009_000).unwrap(),
            action: FederationRevokeAction::Request,
        },
    )
    .unwrap();
    let rev_resp = post_ingest(
        &client,
        &relay.base_url,
        Some("laptop-1"),
        Some("sec-l1-pullrace"),
        &IngestRequest::from(rev_env.clone()),
    )
    .await;
    assert_eq!(rev_resp.status(), StatusCode::ACCEPTED);
    assert_eq!(
        rev_resp.json::<IngestResponse>().await.unwrap(),
        IngestResponse::relayed(false)
    );

    // Replaying the same `Revoke (Request)` ALSO returns `202 Accepted` (`deduplicated: true`), never false `200 OK`!
    let rev_replay = post_ingest(
        &client,
        &relay.base_url,
        Some("laptop-1"),
        Some("sec-l1-pullrace"),
        &IngestRequest::from(rev_env),
    )
    .await;
    assert_eq!(rev_replay.status(), StatusCode::ACCEPTED);
    assert_eq!(
        rev_replay.json::<IngestResponse>().await.unwrap(),
        IngestResponse::relayed(true)
    );

    // 4. Next pull by `laptop-2` receives ONLY the `Revoke (Request)` (buffered `Message` was cancelled!)
    //    and ingesting it revokes `laptop-2`'s unread message before `agnes` drains!
    let pull_rev = post_pull(
        &client,
        &relay.base_url,
        "laptop-2",
        "sec-l2-pullrace",
        &PullRequest::default(),
    )
    .await;
    let pull_rev_body: PullResponse = pull_rev.json().await.unwrap();
    assert_eq!(pull_rev_body.envelopes.len(), 1);
    assert_eq!(
        pull_rev_body.envelopes[0].envelope.kind,
        FederationEnvelopeKind::Revoke
    );
    laptop2
        .broker
        .ingest_federation_envelope(&node("relay"), pull_rev_body.envelopes[0].envelope.clone())
        .await
        .unwrap();

    assert!(
        drain_http_messages(&client, &laptop2.base_url, "agnes", &agnes_secret)
            .await
            .messages
            .is_empty(),
        "unread pulled message on laptop-2 must be revoked by forwarded Revoke tombstone"
    );

    laptop2.stop().await;
    relay.stop().await;
}

#[tokio::test]
async fn lost_direct_revoke_response_falls_back_to_relay_and_reconciles_origin_via_already_revoked_confirm()
 {
    use std::sync::atomic::{AtomicBool, Ordering};

    use axum::http::HeaderMap;
    use axum::routing::post;
    use axum::{Json, Router};

    let client = localhost_http_client();
    let tmp = tempfile::tempdir().unwrap();
    let relay_db = tmp.path().join("relay-f2.sqlite3");
    let l1_db = tmp.path().join("laptop-1-f2.sqlite3");
    let l2_db = tmp.path().join("laptop-2-f2.sqlite3");

    let l1_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let l1_addr = l1_listener.local_addr().unwrap();
    let l2_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let l2_addr = l2_listener.local_addr().unwrap();

    let relay = FederatedSqliteNode::start(
        "127.0.0.1:0".parse().unwrap(),
        &relay_db,
        ResolvedFederationConfig {
            local_node: node("relay"),
            mode: FederationMode::Relay,
            peers: BTreeMap::from([
                (
                    node("laptop-1"),
                    make_peer_at("laptop-1", l1_addr, "sec-l1-f2", None, false, &[]),
                ),
                (
                    node("laptop-2"),
                    make_peer_at("laptop-2", l2_addr, "sec-l2-f2", None, false, &[]),
                ),
            ]),
            default_relay: None,
            max_concurrent_peers: 4,
            request_timeout_ms: 1_500,
            initial_backoff_ms: 30_000,
            max_backoff_ms: 30_000,
            relay_pull_interval_seconds: 60,
        },
        None,
        false,
        None,
    )
    .await;
    let relay_addr = relay.addr;

    // One-shot drop proxy fronting `laptop-2`: forwards direct `Revoke` to `laptop-2`, verifies
    // `laptop-2` committed `200 OK` (`Pending -> Revoked`, `enqueue_reverse_confirm = false`),
    // then simulates response loss on the wire (`503`) so `laptop-1` immediately falls back to `relay`!
    let dropped_once = Arc::new(AtomicBool::new(false));
    let drop_flag = Arc::clone(&dropped_once);
    let upstream_url = format!("http://{l2_addr}/federation/ingest");
    let proxy_client = localhost_http_client();
    let proxy_app = Router::new().route(
        "/federation/ingest",
        post(move |headers: HeaderMap, Json(req): Json<IngestRequest>| {
            let drop_flag = Arc::clone(&drop_flag);
            let upstream_url = upstream_url.clone();
            let proxy_client = proxy_client.clone();
            async move {
                let mut forward = proxy_client.post(&upstream_url).json(&req);
                if let Some(auth) = headers.get(AUTHORIZATION) {
                    forward = forward.header(AUTHORIZATION, auth);
                }
                if let Some(node_hdr) = headers.get(HEADER_FEDERATION_NODE_ID) {
                    forward = forward.header(HEADER_FEDERATION_NODE_ID, node_hdr);
                }
                let upstream_resp = forward.send().await.unwrap();
                let status = upstream_resp.status();
                let body: Value = upstream_resp.json().await.unwrap();
                if req.envelope.kind == FederationEnvelopeKind::Revoke
                    && !drop_flag.swap(true, Ordering::AcqRel)
                {
                    assert_eq!(
                        status,
                        StatusCode::OK,
                        "destination must commit direct Pending -> Revoked before response drops"
                    );
                    return (
                        StatusCode::SERVICE_UNAVAILABLE,
                        Json(json!({ "error": "simulated dropped direct 200 OK" })),
                    );
                }
                (status, Json(body))
            }
        }),
    );
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let proxy_handle = tokio::spawn(async move {
        let _ = axum::serve(proxy_listener, proxy_app).await;
    });

    let l2_cfg = ResolvedFederationConfig {
        local_node: node("laptop-2"),
        mode: FederationMode::Peer,
        peers: BTreeMap::from([
            (
                node("laptop-1"),
                make_peer_at("laptop-1", l1_addr, "shared-direct-f2", None, false, &[]),
            ),
            (
                node("relay"),
                make_peer_at("relay", relay_addr, "sec-l2-f2", None, true, &["laptop-1"]),
            ),
        ]),
        default_relay: Some(node("relay")),
        max_concurrent_peers: 4,
        request_timeout_ms: 1_500,
        initial_backoff_ms: 40,
        max_backoff_ms: 80,
        relay_pull_interval_seconds: 60,
    };
    let laptop2 = FederatedSqliteNode::start_with_listener(
        l2_listener,
        &l2_db,
        l2_cfg.clone(),
        None,
        false,
        None,
    )
    .await;
    let agnes_secret = register_http_session(&client, &laptop2.base_url, "agnes", None).await;

    let l1_cfg = ResolvedFederationConfig {
        local_node: node("laptop-1"),
        mode: FederationMode::Peer,
        peers: BTreeMap::from([
            (
                node("laptop-2"),
                make_peer_at("laptop-2", proxy_addr, "shared-direct-f2", None, false, &[]),
            ),
            (
                node("relay"),
                make_peer_at("relay", relay_addr, "sec-l1-f2", None, true, &["laptop-2"]),
            ),
        ]),
        default_relay: Some(node("relay")),
        max_concurrent_peers: 4,
        request_timeout_ms: 1_500,
        initial_backoff_ms: 40,
        max_backoff_ms: 80,
        relay_pull_interval_seconds: 60,
    };
    let laptop1 = FederatedSqliteNode::start_with_listener(
        l1_listener,
        &l1_db,
        l1_cfg.clone(),
        None,
        true,
        None,
    )
    .await;
    let hank_secret = register_http_session(&client, &laptop1.base_url, "hank", None).await;

    // 1. Direct message succeeds via proxy -> `laptop-1` mirror advances to `Pending`.
    let sent = send_http_message(
        &client,
        &laptop1.base_url,
        "hank",
        &hank_secret,
        "agnes@laptop-2",
        Some("f2-drop"),
        "drop direct revoke ok",
    )
    .await
    .message
    .unwrap();
    wait_until(
        Duration::from_secs(3),
        "laptop-1 mirror advances to Pending",
        || {
            let broker = laptop1.broker.clone();
            let secret = hank_secret.clone();
            async move {
                broker
                    .get_message(Some("hank"), Some(&secret), sent.id.as_i64(), None)
                    .await
                    .unwrap()
                    .message
                    .status
                    == DeliveryStatus::Pending
            }
        },
    )
    .await;

    // 2. `hank` revokes: direct `Revoke` commits on `laptop-2` (no reverse confirm), proxy drops
    //    `200 OK`, and `laptop-1` falls back to `relay` (`202 Accepted`, `Relayed`)!
    let rev = revoke_http_message(
        &client,
        &laptop1.base_url,
        "hank",
        &hank_secret,
        sent.id.as_i64(),
    )
    .await;
    assert!(rev.remote_revoke_queued);

    wait_until(
        Duration::from_secs(3),
        "fallback Revoke lands on relay while laptop-1 waits in Pending/Relayed",
        || {
            let relay_broker = relay.broker.clone();
            let l1_broker = laptop1.broker.clone();
            async move {
                let r_pending = relay_broker
                    .list_federation_outbox_entries(Some(FederationOutboxState::Pending), 10)
                    .await
                    .unwrap();
                let l1_relayed = l1_broker
                    .list_federation_outbox_entries(Some(FederationOutboxState::Relayed), 10)
                    .await
                    .unwrap();
                r_pending.len() == 1
                    && r_pending[0].envelope_kind == FederationEnvelopeKind::Revoke
                    && r_pending[0].target_node == node("laptop-2")
                    && l1_relayed.len() == 1
            }
        },
    )
    .await;
    assert!(dropped_once.load(Ordering::Acquire));
    assert!(
        laptop2
            .broker
            .list_federation_outbox_entries(None, 10)
            .await
            .unwrap()
            .is_empty(),
        "direct revoke with enqueue_reverse_confirm=false must not have created a reverse confirm yet"
    );

    // 3. Verify F2 + F5 anti-amplification: ingesting the relayed `Revoke (Request)` twice while
    //    `laptop-2`'s forwarder is off hits `AlreadyRevoked`, enqueues reverse `Revoke (Confirm)`,
    //    and reuses that single `Pending` row without amplification!
    let relayed_revoke_env = FederationEnvelope::from_outbox_entry(
        &relay
            .broker
            .list_federation_outbox_entries(Some(FederationOutboxState::Pending), 10)
            .await
            .unwrap()[0],
    )
    .unwrap();
    laptop2
        .broker
        .ingest_federation_envelope(&node("relay"), relayed_revoke_env.clone())
        .await
        .unwrap();
    laptop2
        .broker
        .ingest_federation_envelope(&node("relay"), relayed_revoke_env)
        .await
        .unwrap();
    let l2_pending_after_replay = laptop2
        .broker
        .list_federation_outbox_entries(Some(FederationOutboxState::Pending), 10)
        .await
        .unwrap();
    assert_eq!(
        l2_pending_after_replay.len(),
        1,
        "replayed relayed Revoke on AlreadyRevoked must reuse single Pending reverse confirm (F5)"
    );
    assert_eq!(
        l2_pending_after_replay[0].envelope_kind,
        FederationEnvelopeKind::Revoke
    );

    // Now start `laptop-2` with forwarder enabled -> delivers reverse `Revoke (Confirm)` to `laptop-1`,
    // which reconciles `Pending -> Revoked`!
    laptop2.stop().await;
    let laptop2_fwd = FederatedSqliteNode::start(l2_addr, &l2_db, l2_cfg, None, true, None).await;
    wait_until(
        Duration::from_secs(3),
        "laptop-1 reconciles Pending -> Revoked via AlreadyRevoked reverse confirm",
        || {
            let l1_broker = laptop1.broker.clone();
            let secret = hank_secret.clone();
            async move {
                matches!(
                    l1_broker
                        .get_message(Some("hank"), Some(&secret), sent.id.as_i64(), None)
                        .await
                        .unwrap()
                        .message
                        .status,
                    DeliveryStatus::Revoked { .. }
                )
            }
        },
    )
    .await;
    assert!(
        drain_http_messages(&client, &laptop2_fwd.base_url, "agnes", &agnes_secret)
            .await
            .messages
            .is_empty()
    );

    laptop2_fwd.stop().await;
    laptop1.stop().await;
    relay.stop().await;
    proxy_handle.abort();
}
