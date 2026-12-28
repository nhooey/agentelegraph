//! HTTP integration tests for authenticated federation ingest (`/federation/ingest`),
//! anti-spoofing enforcement, destination-side `policy.grants`, local arrival wakeups,
//! and relay custody pull/ack (`/federation/pull`, `/federation/pull/ack`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::StatusCode;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HOST, ORIGIN};
use serde_json::{Value, json};
use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::CancellationToken;
use url::Url;

use agentelegraph::broker::{
    ManualClock, ResolvedFederationConfig, ResolvedFederationPeer, ResolvedStaticIdentity,
    ResolvedWakeConfig, WakeExecutionOutcome, WakeExecutor, WakeRequest,
};
use agentelegraph::channels::PushDriver;
use agentelegraph::client::mcp::McpHttpClient;
use agentelegraph::config::{
    FederationMode, FlagOverrides, PolicyConfig, PolicyGrant, load_config,
};
use agentelegraph::core::{
    ALERT_KIND_UNREAD_TIMEOUT, ALERT_META_KIND_KEY, BROKER_SYSTEM_SESSION_ID, EnvelopeId,
    FederationEnvelopeKind, FederationOutboxState, MessageFilter, MessageId, NodeId, OutboxId,
    Query, QueryResponse, QueryView, RegisterMode, SessionId, SessionSecret, TimestampMs,
};
use agentelegraph::protocol::http::{
    FederationEnvelope, FederationMessagePayload, HEADER_FEDERATION_NODE_ID, IngestRequest,
    IngestResponse, PullAckRequest, PullAckResponse, PullRequest, PullResponse,
    RegisterSessionRequest, WaitForMessageRequest, WaitForMessageResponse,
};
use agentelegraph::server::MAX_HTTP_BODY_BYTES;

use crate::common::{TestServer, localhost_http_client};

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

    // Oversized body (> 512 KiB) fails closed at RequestBodyLimitLayer (413).
    let oversized = vec![b'a'; MAX_HTTP_BODY_BYTES + 1024];
    let too_large = client
        .post(format!("{}/federation/ingest", peer_server.base_url))
        .header(HEADER_FEDERATION_NODE_ID, "laptop-1")
        .header(AUTHORIZATION, "Bearer secret-laptop-1")
        .header(CONTENT_TYPE, "application/json")
        .body(oversized)
        .send()
        .await
        .unwrap();
    assert_eq!(too_large.status(), StatusCode::PAYLOAD_TOO_LARGE);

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
    assert_eq!(
        body1,
        IngestResponse {
            accepted: true,
            relayed: true,
            deduplicated: false,
            remote_message_id: None,
        }
    );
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
        IngestResponse {
            accepted: true,
            relayed: true,
            deduplicated: true,
            remote_message_id: None,
        }
    );

    // Enqueue a second envelope (forward-compatible `revoke` kind) for `laptop-2` and one for `laptop-3`.
    let env_for_l2_second = FederationEnvelope {
        envelope_id: envelope_id(211),
        origin_node: node("laptop-1"),
        target_node: node("laptop-2"),
        origin_message_id: Some(MessageId::new(10).unwrap()),
        kind: FederationEnvelopeKind::Revoke,
        payload: json!({ "target_envelope_id": envelope_id(210).as_str() }),
    };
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
