#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::http::Method;
use axum::middleware::{self, Next};
use tokio::net::TcpListener;

use agentelegraph::broker::BrokerService;
use agentelegraph::config::{AppConfig, FlagOverrides, load_config};
use agentelegraph::core::{AckState, AckTimeoutAlertMeta, MessageId, UnreadTimeoutAlertMeta};
use agentelegraph::hooks::antigravity::record_registration_credentials;
use agentelegraph::protocol::mcp::{RegisterParams, SendMessageParams};
use agentelegraph::server::build_router;
use agentelegraph::storage::sqlite::SqliteStore;

use super::*;

type VerifyCallback = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Clone)]
struct MockAgentApiRunner {
    executable: Option<PathBuf>,
    calls: Arc<Mutex<Vec<(String, String)>>>,
    verify_calls: Arc<Mutex<Vec<String>>>,
    unowned_conversations: Arc<Mutex<std::collections::BTreeSet<String>>>,
    fail_next: Arc<Mutex<bool>>,
    on_verify: Arc<Mutex<Option<VerifyCallback>>>,
}

impl MockAgentApiRunner {
    fn missing() -> Self {
        Self {
            executable: None,
            calls: Arc::new(Mutex::new(Vec::new())),
            verify_calls: Arc::new(Mutex::new(Vec::new())),
            unowned_conversations: Arc::new(Mutex::new(std::collections::BTreeSet::new())),
            fail_next: Arc::new(Mutex::new(false)),
            on_verify: Arc::new(Mutex::new(None)),
        }
    }

    fn available() -> Self {
        Self {
            executable: Some(PathBuf::from("/mock/bin/agentapi")),
            calls: Arc::new(Mutex::new(Vec::new())),
            verify_calls: Arc::new(Mutex::new(Vec::new())),
            unowned_conversations: Arc::new(Mutex::new(std::collections::BTreeSet::new())),
            fail_next: Arc::new(Mutex::new(false)),
            on_verify: Arc::new(Mutex::new(None)),
        }
    }

    fn fail_next(&self) {
        *self.fail_next.lock().unwrap() = true;
    }

    fn set_on_verify<F>(&self, callback: F)
    where
        F: Fn(&str) + Send + Sync + 'static,
    {
        *self.on_verify.lock().unwrap() = Some(Arc::new(callback));
    }

    fn mark_unowned(&self, conversation_id: &str) {
        self.unowned_conversations
            .lock()
            .unwrap()
            .insert(conversation_id.to_owned());
    }

    fn recorded_calls(&self) -> Vec<(String, String)> {
        self.calls.lock().unwrap().clone()
    }

    fn recorded_verify_calls(&self) -> Vec<String> {
        self.verify_calls.lock().unwrap().clone()
    }
}

impl AgentApiRunner for MockAgentApiRunner {
    fn resolve_executable(&self) -> Option<PathBuf> {
        self.executable.clone()
    }

    fn verify_conversation<'a>(
        &'a self,
        _executable: &'a Path,
        conversation_id: &'a str,
        _timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<bool, AgentApiError>> + Send + 'a>> {
        let verify_calls = self.verify_calls.clone();
        let unowned = self.unowned_conversations.clone();
        let on_verify = self.on_verify.clone();
        let conv = conversation_id.to_owned();
        Box::pin(async move {
            verify_calls.lock().unwrap().push(conv.clone());
            let callback = on_verify.lock().unwrap().clone();
            if let Some(cb) = callback {
                cb(&conv);
            }
            Ok(!unowned.lock().unwrap().contains(&conv))
        })
    }

    fn send_message<'a>(
        &'a self,
        executable: &'a Path,
        conversation_id: &'a str,
        message: &'a str,
        _timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentApiError>> + Send + 'a>> {
        let calls = self.calls.clone();
        let fail_next = self.fail_next.clone();
        let exe = executable.display().to_string();
        let conv = conversation_id.to_owned();
        let msg = message.to_owned();
        Box::pin(async move {
            let mut fail = fail_next.lock().unwrap();
            if *fail {
                *fail = false;
                return Err(AgentApiError::NonZeroExit {
                    executable: exe,
                    code: Some(1),
                    stderr: "simulated agentapi failure".to_owned(),
                });
            }
            calls.lock().unwrap().push((conv, msg));
            Ok(())
        })
    }
}

fn default_display_format() -> DisplayFormat {
    agentelegraph::config::load_shipped_defaults()
        .unwrap()
        .config
        .display
}

#[test]
fn backoff_state_doubles_up_to_cap_and_resets_on_success() {
    let mut backoff = BackoffState::new(Duration::from_millis(100), Duration::from_millis(350));
    assert_eq!(backoff.next_delay(false), Duration::from_millis(100));
    assert_eq!(backoff.consecutive_failures(), 0);

    assert_eq!(backoff.next_delay(true), Duration::from_millis(100));
    assert_eq!(backoff.consecutive_failures(), 1);
    assert_eq!(backoff.next_delay(true), Duration::from_millis(200));
    assert_eq!(backoff.consecutive_failures(), 2);
    assert_eq!(backoff.next_delay(true), Duration::from_millis(350));
    assert_eq!(backoff.next_delay(true), Duration::from_millis(350));

    assert_eq!(backoff.next_delay(false), Duration::from_millis(100));
    assert_eq!(backoff.consecutive_failures(), 0);
}

#[test]
fn load_antigravity_session_mappings_picks_latest_complete_entry() {
    let dir = tempfile::tempdir().unwrap();
    // Subdirectory should be ignored cleanly.
    std::fs::create_dir_all(dir.path().join("surfaces")).unwrap();
    // Incomplete entry without session_secret should be ignored.
    agentelegraph::util::fs::write_atomic(
        &dir.path().join("conv-incomplete.json"),
        br#"{"conversation_id":"conv-incomplete","session_id":"agy-main","updated_at_ms":500}"#,
    )
    .unwrap();
    record_registration_credentials(dir.path(), "conv-old", "agy-main", "secret-old", 100).unwrap();
    record_registration_credentials(dir.path(), "conv-new", "agy-main", "secret-new", 200).unwrap();

    let mappings = load_antigravity_session_mappings(dir.path());
    assert_eq!(mappings.len(), 1);
    let entry = &mappings[&SessionId::parse("agy-main").unwrap()];
    assert_eq!(entry.conversation_id, "conv-new");
    assert_eq!(entry.session_secret, "secret-new");
}

#[test]
fn format_bridge_payload_supports_rendered_and_zero_echo_messages() {
    let display = default_display_format();
    let with_rendered = json!({
        "messages": [{"id": 1, "from_session": "claude-1"}],
        "rendered": "📩 ❮❮❮ 🤖·claude-1  🔖·1\nHello from rendered"
    });
    assert_eq!(
        format_bridge_payload(&with_rendered, &display).as_deref(),
        Some("📩 ❮❮❮ 🤖·claude-1  🔖·1\nHello from rendered")
    );

    let zero_echo = json!({
        "messages": [{
            "id": 42,
            "from_session": "claude-1",
            "thread_id": "sync",
            "body": "Hello without rendered"
        }],
        "rendered": null
    });
    assert_eq!(
        format_bridge_payload(&zero_echo, &display).as_deref(),
        Some("📩 ❮❮❮ 🤖·claude-1  🧵·\"sync\"  🔖·42\nHello without rendered")
    );

    let empty = json!({ "messages": [], "rendered": null });
    assert_eq!(format_bridge_payload(&empty, &display), None);
}

#[test]
fn format_bridge_payload_appends_caller_awareness_and_resolved_outbound_for_zero_echo() {
    let display = default_display_format();

    // 1. Zero-echo wait response with both `resolved_outbound` and aged `pending_outbound`
    //    appends the full compact awareness footer below the formatted message card.
    let zero_echo_with_awareness = json!({
        "messages": [{
            "id": 77,
            "from_session": "peer-a",
            "thread_id": "handoff",
            "body": "Got it!"
        }],
        "rendered": null,
        "caller_awareness": {
            "pending_outbound": [{
                "message_id": 80,
                "to_session": "peer-b",
                "thread_id": "deploy",
                "age_seconds": 45,
                "recipient_status": "idle"
            }],
            "pending_outbound_total": 1,
            "pending_inbound_count": 0,
            "resolved_outbound": [{
                "message_id": 75,
                "to_session": "peer-a",
                "thread_id": "handoff",
                "state": "delivered",
                "waited_seconds": 95
            }, {
                "message_id": 76,
                "to_session": "peer-c",
                "state": "revoked"
            }]
        }
    });
    assert_eq!(
        format_bridge_payload(&zero_echo_with_awareness, &display).as_deref(),
        Some(
            "📩 ❮❮❮ 🤖·peer-a  🧵·\"handoff\"  🔖·77\nGot it!\n\n✅ Read: #75 → peer-a: handoff (after 1m 35s) | ↩️ Revoked: #76 → peer-c | ⏳ Unread outbound (1): #80 → peer-b: deploy (idle, 45s ago)"
        )
    );

    // 2. Standalone `resolved_outbound` still renders even when `outbound_unread_footer: false`.
    let footers_off = DisplayFormat {
        outbound_unread_footer: false,
        inbound_unread_footer: false,
        ..display.clone()
    };
    let resolved_only = json!({
        "messages": [{
            "id": 81,
            "from_session": "peer-a",
            "body": "Done"
        }],
        "rendered": null,
        "caller_awareness": {
            "pending_outbound": [],
            "pending_outbound_total": 0,
            "pending_inbound_count": 0,
            "resolved_outbound": [{
                "message_id": 75,
                "to_session": "peer-a",
                "state": "delivered",
                "waited_seconds": 60
            }]
        }
    });
    assert_eq!(
        format_bridge_payload(&resolved_only, &footers_off).as_deref(),
        Some("📩 ❮❮❮ 🤖·peer-a  🔖·81\nDone\n\n✅ Read: #75 → peer-a (after 1m)")
    );
}

#[tokio::test]
async fn missing_agentapi_exits_cleanly_without_retry_storms() {
    let runner = MockAgentApiRunner::missing();
    let cfg = PushBridgeConfig {
        harness: PushBridgeHarness::AntigravityApp,
        base_url: "http://127.0.0.1:1".to_owned(),
        mcp_url: "http://127.0.0.1:1/mcp".to_owned(),
        state_dir: None,
        bridge_host_runtime: Some(AntigravityHostRuntime::App),
        bridge_app_data_dir: None,
        display: default_display_format(),
        poll_interval: Duration::from_millis(50),
        agentapi_timeout: Duration::from_secs(2),
        once: false,
    };

    let code = run_bridge_with_runner(&cfg, &runner, CancellationToken::new()).await;
    assert_eq!(code, ExitCode::SUCCESS);
    assert!(runner.recorded_calls().is_empty());
}

#[tokio::test]
async fn push_bridge_delivers_unread_messages_via_mock_agentapi_runner() {
    let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
        .unwrap()
        .config;
    let broker = BrokerService::new(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        config.sessions.clone(),
        config.display.clone(),
    );

    let agy_reg = broker
        .register(
            RegisterParams {
                session_id: Some("agy-desktop".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo".to_owned(),
                description: Some("desktop app".to_owned()),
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
        .unwrap();
    let claude_reg = broker
        .register(
            RegisterParams {
                session_id: Some("claude-peer".to_owned()),
                vendor: "claude-code".to_owned(),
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
    broker
        .send_message(
            SendMessageParams {
                from_session: Some("claude-peer".to_owned()),
                to_session: Some("agy-desktop".to_owned()),
                body: "Please check build output".to_owned(),
                thread_id: Some("ci-1".to_owned()),
                session_secret: Some(claude_reg.session_secret),
                ..SendMessageParams::default()
            },
            None,
        )
        .await
        .unwrap();

    let state_dir = tempfile::tempdir().unwrap();
    record_registration_credentials(
        state_dir.path(),
        "conv-abc-123",
        "agy-desktop",
        &agy_reg.data.session_secret,
        1_000,
    )
    .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = build_router(broker, &config);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let runner = MockAgentApiRunner::available();
    let cfg = PushBridgeConfig {
        harness: PushBridgeHarness::AntigravityApp,
        base_url: format!("http://{addr}"),
        mcp_url: format!("http://{addr}{}", config.server.mcp_path),
        state_dir: Some(state_dir.path().to_path_buf()),
        bridge_host_runtime: Some(AntigravityHostRuntime::App),
        bridge_app_data_dir: Some("/Users/dev/.gemini/antigravity".to_owned()),
        display: config.display.clone(),
        poll_interval: Duration::from_millis(50),
        agentapi_timeout: Duration::from_secs(2),
        once: true,
    };

    let code = run_bridge_with_runner(&cfg, &runner, CancellationToken::new()).await;
    assert_eq!(code, ExitCode::SUCCESS);

    let calls = runner.recorded_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "conv-abc-123");
    assert!(
        calls[0].1.contains("Please check build output"),
        "expected formatted payload to contain message body, got: {}",
        calls[0].1
    );
    assert!(
        calls[0].1.contains("claude-peer"),
        "expected formatted payload to contain sender, got: {}",
        calls[0].1
    );

    server.abort();
}

#[test]
fn parse_agentapi_conversation_ownership_classifies_app_cli_not_found_and_errors() {
    assert_eq!(
        parse_agentapi_conversation_ownership(
            true,
            r#"{"response":{"conversationMetadata":{"metadata":{"projectId":"desktop-app"}}}}"#,
            "",
        ),
        Ok(true)
    );
    assert_eq!(
        parse_agentapi_conversation_ownership(
            true,
            r#"{"response":{"conversationMetadata":{"metadata":{"projectId":"default-cli-project"}}}}"#,
            "",
        ),
        Ok(false)
    );
    assert_eq!(
        parse_agentapi_conversation_ownership(
            false,
            r#"{"response":{},"error":"rpc error: code = NotFound desc = not_found: trajectory not found: abc"}"#,
            "",
        ),
        Ok(false)
    );
    assert!(
        parse_agentapi_conversation_ownership(
            false,
            r#"{"response":{},"error":"rpc error: code = Unavailable desc = connection refused"}"#,
            "",
        )
        .is_err()
    );
}

#[tokio::test]
async fn push_bridge_exits_cleanly_under_cli_runtime_and_never_drains_cli_or_unowned_sessions() {
    use agentelegraph::hooks::antigravity::record_registration_credentials_with_provenance;
    use agentelegraph::protocol::mcp::WaitForMessageParams;

    // 1. Running push-bridge under a CLI host runtime exits cleanly immediately.
    let cli_runner = MockAgentApiRunner::available();
    let cli_cfg = PushBridgeConfig {
        harness: PushBridgeHarness::AntigravityApp,
        base_url: "http://127.0.0.1:1".to_owned(),
        mcp_url: "http://127.0.0.1:1/mcp".to_owned(),
        state_dir: None,
        bridge_host_runtime: Some(AntigravityHostRuntime::Cli),
        bridge_app_data_dir: Some("/Users/dev/.gemini/antigravity-cli".to_owned()),
        display: default_display_format(),
        poll_interval: Duration::from_millis(50),
        agentapi_timeout: Duration::from_secs(2),
        once: false,
    };
    assert_eq!(
        run_bridge_with_runner(&cli_cfg, &cli_runner, CancellationToken::new()).await,
        ExitCode::SUCCESS
    );
    assert!(cli_runner.recorded_verify_calls().is_empty());

    // 2. Live broker with 3 Antigravity sessions that all have unread messages:
    //    - agy-cli-tagged: tagged host_runtime=Cli -> skipped in memory (zero verify calls!)
    //    - agy-cli-legacy: legacy untagged state -> verify_conversation returns false -> NOT drained!
    //    - agy-on-demand: mode=on-demand -> skipped in memory!
    let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
        .unwrap()
        .config;
    let broker = BrokerService::new(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        config.sessions.clone(),
        config.display.clone(),
    );
    let sender = broker
        .register(
            RegisterParams {
                session_id: Some("peer-sender".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: Some(RegisterMode::SendOnly),
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let cli_tagged = broker
        .register(
            RegisterParams {
                session_id: Some("agy-cli-tagged".to_owned()),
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
        .unwrap();
    let cli_legacy = broker
        .register(
            RegisterParams {
                session_id: Some("agy-cli-legacy".to_owned()),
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
        .unwrap();
    let on_demand = broker
        .register(
            RegisterParams {
                session_id: Some("agy-on-demand".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo".to_owned(),
                description: None,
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
        .unwrap();

    for target in ["agy-cli-tagged", "agy-cli-legacy", "agy-on-demand"] {
        broker
            .send_message(
                SendMessageParams {
                    from_session: Some("peer-sender".to_owned()),
                    to_session: Some(target.to_owned()),
                    body: format!("message for {target}"),
                    session_secret: Some(sender.data.session_secret.clone()),
                    ..SendMessageParams::default()
                },
                None,
            )
            .await
            .unwrap();
    }

    let state_dir = tempfile::tempdir().unwrap();
    record_registration_credentials_with_provenance(
        state_dir.path(),
        "conv-cli-tagged",
        "agy-cli-tagged",
        &cli_tagged.data.session_secret,
        Some(AntigravityHostRuntime::Cli),
        Some("/Users/dev/.gemini/antigravity-cli"),
        1_000,
    )
    .unwrap();
    record_registration_credentials(
        state_dir.path(),
        "conv-cli-legacy",
        "agy-cli-legacy",
        &cli_legacy.data.session_secret,
        1_000,
    )
    .unwrap();
    record_registration_credentials_with_provenance(
        state_dir.path(),
        "conv-on-demand",
        "agy-on-demand",
        &on_demand.data.session_secret,
        Some(AntigravityHostRuntime::App),
        Some("/Users/dev/.gemini/antigravity"),
        1_000,
    )
    .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = build_router(broker.clone(), &config);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let runner = MockAgentApiRunner::available();
    runner.mark_unowned("conv-cli-legacy");
    let cfg = PushBridgeConfig {
        harness: PushBridgeHarness::AntigravityApp,
        base_url: format!("http://{addr}"),
        mcp_url: format!("http://{addr}{}", config.server.mcp_path),
        state_dir: Some(state_dir.path().to_path_buf()),
        bridge_host_runtime: Some(AntigravityHostRuntime::App),
        bridge_app_data_dir: Some("/Users/dev/.gemini/antigravity".to_owned()),
        display: config.display.clone(),
        poll_interval: Duration::from_millis(50),
        agentapi_timeout: Duration::from_secs(2),
        once: true,
    };

    let broker_client = BrokerClient::from_base_url(&cfg.base_url, DEFAULT_CLIENT_TIMEOUT).unwrap();
    let mut mcp_clients = BTreeMap::new();
    let mut ownership_cache = BTreeMap::new();
    let exe = PathBuf::from("/mock/bin/agentapi");

    // Run two cycles to verify ownership_cache prevents repeated verify_conversation spawns.
    let r1 = run_single_cycle(
        &cfg,
        &broker_client,
        &mut mcp_clients,
        &mut ownership_cache,
        &runner,
        &exe,
    )
    .await;
    let r2 = run_single_cycle(
        &cfg,
        &broker_client,
        &mut mcp_clients,
        &mut ownership_cache,
        &runner,
        &exe,
    )
    .await;
    assert_eq!(
        r1,
        CycleReport {
            delivered: 0,
            failed: 0
        }
    );
    assert_eq!(
        r2,
        CycleReport {
            delivered: 0,
            failed: 0
        }
    );
    assert!(runner.recorded_calls().is_empty());
    assert_eq!(
        runner.recorded_verify_calls(),
        vec!["conv-cli-legacy".to_owned()]
    );

    // Every session's unread message MUST still be intact in the broker!
    for (sid, secret) in [
        ("agy-cli-tagged", cli_tagged.data.session_secret),
        ("agy-cli-legacy", cli_legacy.data.session_secret),
        ("agy-on-demand", on_demand.data.session_secret),
    ] {
        let (_bound, drained) = broker
            .wait_for_message(
                WaitForMessageParams {
                    session_id: Some(sid.to_owned()),
                    session_secret: Some(secret),
                    timeout_seconds: Some(0),
                    ..WaitForMessageParams::default()
                },
                None,
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            drained.data.messages.len(),
            1,
            "message for {sid} must not have been drained by push-bridge"
        );
    }

    server.abort();
}

async fn spawn_broker_with_delete_counter(
    broker: BrokerService,
    config: &AppConfig,
) -> (
    std::net::SocketAddr,
    Arc<AtomicUsize>,
    tokio::task::JoinHandle<()>,
) {
    let delete_count = Arc::new(AtomicUsize::new(0));
    let counter_for_layer = delete_count.clone();
    let app = build_router(broker, config).layer(middleware::from_fn(
        move |req: axum::extract::Request, next: Next| {
            let counter = counter_for_layer.clone();
            async move {
                if req.method() == Method::DELETE && req.uri().path() == "/mcp" {
                    counter.fetch_add(1, Ordering::SeqCst);
                }
                next.run(req).await
            }
        },
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, delete_count, server)
}

#[test]
fn format_bridge_payload_renders_unread_and_ack_timeout_alerts_when_rendered_is_none() {
    let display = default_display_format();

    let unread_meta = UnreadTimeoutAlertMeta {
        original_message_id: MessageId::new(17).unwrap(),
        original_to_session: SessionId::parse("agy-desktop").unwrap(),
        delivery_state: agentelegraph::core::DeliveryState::Pending,
        recipient_status: Some(RecipientStatus::Idle),
        waited_seconds: 45,
    }
    .to_metadata();
    let unread_wait = json!({
        "messages": [{
            "id": 91,
            "from_session": "_broker",
            "thread_id": "deploy",
            "body": "Please review PR #42",
            "metadata": unread_meta,
        }],
        "rendered": null
    });
    let expected_unread = render_card(
        &build_broker_alert_card_parts(
            91,
            Some("deploy"),
            "Please review PR #42",
            &unread_meta,
            &display,
        ),
        &CardRenderContext {
            fmt: &display,
            target: RenderTarget::Plain,
            terminal_width: None,
        },
    );
    assert_eq!(
        format_bridge_payload(&unread_wait, &display).as_deref(),
        Some(expected_unread.as_str())
    );

    let ack_meta = AckTimeoutAlertMeta {
        original_message_id: MessageId::new(23).unwrap(),
        original_to_session: SessionId::parse("agy-desktop").unwrap(),
        ack_state: AckState::Unacked,
        recipient_status: Some(RecipientStatus::Listening),
        waited_seconds: 75,
    }
    .to_metadata();
    let ack_wait = json!({
        "messages": [{
            "id": 92,
            "from_session": "_broker",
            "thread_id": "release",
            "body": "Confirm rollout",
            "metadata": ack_meta,
        }],
        "rendered": null
    });
    let expected_ack = render_card(
        &build_broker_alert_card_parts(92, Some("release"), "Confirm rollout", &ack_meta, &display),
        &CardRenderContext {
            fmt: &display,
            target: RenderTarget::Plain,
            terminal_width: None,
        },
    );
    assert_eq!(
        format_bridge_payload(&ack_wait, &display).as_deref(),
        Some(expected_ack.as_str())
    );
}

#[tokio::test]
async fn failed_agentapi_delivery_persists_0600_outbox_and_replays_across_restart() {
    let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
        .unwrap()
        .config;
    let broker = BrokerService::new(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        config.sessions.clone(),
        config.display.clone(),
    );

    let agy_reg = broker
        .register(
            RegisterParams {
                session_id: Some("agy-desktop".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo".to_owned(),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let claude_reg = broker
        .register(
            RegisterParams {
                session_id: Some("claude-peer".to_owned()),
                vendor: "claude-code".to_owned(),
                workspace: "/repo".to_owned(),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    broker
        .send_message(
            SendMessageParams {
                from_session: Some("claude-peer".to_owned()),
                to_session: Some("agy-desktop".to_owned()),
                body: "Must survive agentapi failure and bridge restart".to_owned(),
                thread_id: Some("durability".to_owned()),
                session_secret: Some(claude_reg.session_secret),
                ..SendMessageParams::default()
            },
            None,
        )
        .await
        .unwrap();

    let state_dir = tempfile::tempdir().unwrap();
    record_registration_credentials(
        state_dir.path(),
        "conv-durable-1",
        "agy-desktop",
        &agy_reg.data.session_secret,
        1_000,
    )
    .unwrap();

    let (addr, _delete_count, server) = spawn_broker_with_delete_counter(broker, &config).await;
    let cfg = PushBridgeConfig {
        harness: PushBridgeHarness::AntigravityApp,
        base_url: format!("http://{addr}"),
        mcp_url: format!("http://{addr}{}", config.server.mcp_path),
        state_dir: Some(state_dir.path().to_path_buf()),
        bridge_host_runtime: Some(AntigravityHostRuntime::App),
        bridge_app_data_dir: Some("/Users/dev/.gemini/antigravity".to_owned()),
        display: config.display.clone(),
        poll_interval: Duration::from_millis(50),
        agentapi_timeout: Duration::from_secs(2),
        once: true,
    };

    // First run: agentapi fails via fail_next; payload must stay in 0o600 outbox on disk.
    let runner_before_restart = MockAgentApiRunner::available();
    runner_before_restart.fail_next();
    let code_first =
        run_bridge_with_runner(&cfg, &runner_before_restart, CancellationToken::new()).await;
    assert_eq!(code_first, ExitCode::FAILURE);
    assert!(runner_before_restart.recorded_calls().is_empty());

    let pending = load_pending_outbox_entries(state_dir.path());
    assert_eq!(pending.len(), 1);
    let conv_entries = &pending["conv-durable-1"];
    assert_eq!(conv_entries.len(), 1);
    assert!(
        conv_entries[0]
            .entry
            .payload
            .contains("Must survive agentapi failure and bridge restart")
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file_mode = std::fs::metadata(&conv_entries[0].path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600);
        let dir_mode = std::fs::metadata(conv_entries[0].path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
    }

    // Simulated restart: fresh runner and fresh bridge state replay the outbox entry and remove it.
    let runner_after_restart = MockAgentApiRunner::available();
    let code_second =
        run_bridge_with_runner(&cfg, &runner_after_restart, CancellationToken::new()).await;
    assert_eq!(code_second, ExitCode::SUCCESS);

    let replayed_calls = runner_after_restart.recorded_calls();
    assert_eq!(replayed_calls.len(), 1);
    assert_eq!(replayed_calls[0].0, "conv-durable-1");
    assert!(
        replayed_calls[0]
            .1
            .contains("Must survive agentapi failure and bridge restart")
    );
    assert!(load_pending_outbox_entries(state_dir.path()).is_empty());

    server.abort();
}

#[tokio::test]
async fn stale_session_eviction_clears_caches_and_sends_delete_mcp() {
    let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
        .unwrap()
        .config;
    let broker = BrokerService::new(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        config.sessions.clone(),
        config.display.clone(),
    );

    let agy_reg = broker
        .register(
            RegisterParams {
                session_id: Some("agy-evict".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo".to_owned(),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let sender = broker
        .register(
            RegisterParams {
                session_id: Some("peer-sender".to_owned()),
                vendor: "claude-code".to_owned(),
                workspace: "/repo".to_owned(),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    broker
        .send_message(
            SendMessageParams {
                from_session: Some("peer-sender".to_owned()),
                to_session: Some("agy-evict".to_owned()),
                body: "Initial delivery before eviction".to_owned(),
                session_secret: Some(sender.session_secret),
                ..SendMessageParams::default()
            },
            None,
        )
        .await
        .unwrap();

    let state_dir = tempfile::tempdir().unwrap();
    record_registration_credentials(
        state_dir.path(),
        "conv-evict",
        "agy-evict",
        &agy_reg.data.session_secret,
        1_000,
    )
    .unwrap();

    let (addr, delete_count, server) = spawn_broker_with_delete_counter(broker, &config).await;
    let cfg = PushBridgeConfig {
        harness: PushBridgeHarness::AntigravityApp,
        base_url: format!("http://{addr}"),
        mcp_url: format!("http://{addr}{}", config.server.mcp_path),
        state_dir: Some(state_dir.path().to_path_buf()),
        bridge_host_runtime: Some(AntigravityHostRuntime::App),
        bridge_app_data_dir: Some("/Users/dev/.gemini/antigravity".to_owned()),
        display: config.display.clone(),
        poll_interval: Duration::from_millis(50),
        agentapi_timeout: Duration::from_secs(2),
        once: false,
    };

    let broker_client = BrokerClient::from_base_url(&cfg.base_url, DEFAULT_CLIENT_TIMEOUT).unwrap();
    let runner = MockAgentApiRunner::available();
    let mut mcp_clients = BTreeMap::new();
    let mut ownership_cache = BTreeMap::new();
    let exe = PathBuf::from("/mock/bin/agentapi");

    let r1 = run_single_cycle(
        &cfg,
        &broker_client,
        &mut mcp_clients,
        &mut ownership_cache,
        &runner,
        &exe,
    )
    .await;
    assert_eq!(r1.delivered, 1);
    assert_eq!(mcp_clients.len(), 1);
    assert_eq!(ownership_cache.len(), 1);
    assert_eq!(delete_count.load(Ordering::SeqCst), 0);

    // Remove the local mapping file to simulate a departed/cleaned-up session.
    for entry in std::fs::read_dir(state_dir.path()).unwrap().flatten() {
        if entry.path().extension().and_then(|e| e.to_str()) == Some("json") {
            std::fs::remove_file(entry.path()).unwrap();
        }
    }

    let r2 = run_single_cycle(
        &cfg,
        &broker_client,
        &mut mcp_clients,
        &mut ownership_cache,
        &runner,
        &exe,
    )
    .await;
    assert_eq!(r2.failed, 0);
    assert!(mcp_clients.is_empty());
    assert!(ownership_cache.is_empty());
    assert_eq!(delete_count.load(Ordering::SeqCst), 1);

    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn listener_liveness_recheck_skips_drain_when_parked_waiter_attaches() {
    use agentelegraph::protocol::mcp::WaitForMessageParams;

    let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
        .unwrap()
        .config;
    let broker = BrokerService::new(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        config.sessions.clone(),
        config.display.clone(),
    );

    let agy_reg = broker
        .register(
            RegisterParams {
                session_id: Some("agy-race".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo".to_owned(),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let sender = broker
        .register(
            RegisterParams {
                session_id: Some("peer-sender".to_owned()),
                vendor: "claude-code".to_owned(),
                workspace: "/repo".to_owned(),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    broker
        .send_message(
            SendMessageParams {
                from_session: Some("peer-sender".to_owned()),
                to_session: Some("agy-race".to_owned()),
                body: "Do not steal from live waiter".to_owned(),
                session_secret: Some(sender.session_secret),
                ..SendMessageParams::default()
            },
            None,
        )
        .await
        .unwrap();

    let state_dir = tempfile::tempdir().unwrap();
    record_registration_credentials(
        state_dir.path(),
        "conv-race",
        "agy-race",
        &agy_reg.data.session_secret,
        1_000,
    )
    .unwrap();

    let (addr, _delete_count, server) =
        spawn_broker_with_delete_counter(broker.clone(), &config).await;
    let cfg = PushBridgeConfig {
        harness: PushBridgeHarness::AntigravityApp,
        base_url: format!("http://{addr}"),
        mcp_url: format!("http://{addr}{}", config.server.mcp_path),
        state_dir: Some(state_dir.path().to_path_buf()),
        bridge_host_runtime: Some(AntigravityHostRuntime::App),
        bridge_app_data_dir: Some("/Users/dev/.gemini/antigravity".to_owned()),
        display: config.display.clone(),
        poll_interval: Duration::from_millis(50),
        agentapi_timeout: Duration::from_secs(2),
        once: true,
    };

    // During verify_conversation (between initial POST /query and drain), simulate a live
    // listener draining the message via wait_for_message so the liveness re-check skips drain.
    let runner = MockAgentApiRunner::available();
    let broker_for_cb = broker.clone();
    let secret_for_cb = agy_reg.data.session_secret.clone();
    let handle = tokio::runtime::Handle::current();
    let stolen_check = Arc::new(Mutex::new(None));
    let stolen_for_cb = stolen_check.clone();
    runner.set_on_verify(move |_| {
        let b = broker_for_cb.clone();
        let s = secret_for_cb.clone();
        let out = stolen_for_cb.clone();
        let drained = tokio::task::block_in_place(|| {
            handle.block_on(async move {
                b.wait_for_message(
                    WaitForMessageParams {
                        session_id: Some("agy-race".to_owned()),
                        session_secret: Some(s),
                        timeout_seconds: Some(0),
                        ..WaitForMessageParams::default()
                    },
                    None,
                    None,
                    CancellationToken::new(),
                )
                .await
                .unwrap()
            })
        });
        *out.lock().unwrap() = Some(drained.1.data.messages.len());
    });

    let broker_client = BrokerClient::from_base_url(&cfg.base_url, DEFAULT_CLIENT_TIMEOUT).unwrap();
    let mut mcp_clients = BTreeMap::new();
    let mut ownership_cache = BTreeMap::new();
    let exe = PathBuf::from("/mock/bin/agentapi");

    let report = run_single_cycle(
        &cfg,
        &broker_client,
        &mut mcp_clients,
        &mut ownership_cache,
        &runner,
        &exe,
    )
    .await;
    assert_eq!(
        report,
        CycleReport {
            delivered: 0,
            failed: 0
        }
    );
    assert!(runner.recorded_calls().is_empty());
    assert_eq!(*stolen_check.lock().unwrap(), Some(1));

    server.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn unix_sigterm_triggers_clean_shutdown_and_deletes_mcp_sessions() {
    let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
        .unwrap()
        .config;
    let broker = BrokerService::new(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        config.sessions.clone(),
        config.display.clone(),
    );

    let agy_reg = broker
        .register(
            RegisterParams {
                session_id: Some("agy-sigterm".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo".to_owned(),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let sender = broker
        .register(
            RegisterParams {
                session_id: Some("peer-sender".to_owned()),
                vendor: "claude-code".to_owned(),
                workspace: "/repo".to_owned(),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    broker
        .send_message(
            SendMessageParams {
                from_session: Some("peer-sender".to_owned()),
                to_session: Some("agy-sigterm".to_owned()),
                body: "Establish MCP session before SIGTERM".to_owned(),
                session_secret: Some(sender.session_secret),
                ..SendMessageParams::default()
            },
            None,
        )
        .await
        .unwrap();

    let state_dir = tempfile::tempdir().unwrap();
    record_registration_credentials(
        state_dir.path(),
        "conv-sigterm",
        "agy-sigterm",
        &agy_reg.data.session_secret,
        1_000,
    )
    .unwrap();

    let (addr, delete_count, server) = spawn_broker_with_delete_counter(broker, &config).await;
    let cfg = PushBridgeConfig {
        harness: PushBridgeHarness::AntigravityApp,
        base_url: format!("http://{addr}"),
        mcp_url: format!("http://{addr}{}", config.server.mcp_path),
        state_dir: Some(state_dir.path().to_path_buf()),
        bridge_host_runtime: Some(AntigravityHostRuntime::App),
        bridge_app_data_dir: Some("/Users/dev/.gemini/antigravity".to_owned()),
        display: config.display.clone(),
        poll_interval: Duration::from_millis(25),
        agentapi_timeout: Duration::from_secs(2),
        once: false,
    };

    let runner = MockAgentApiRunner::available();
    let shutdown = CancellationToken::new();
    spawn_shutdown_signal_listener(shutdown.clone());

    let runner_for_task = runner.clone();
    let bridge_task =
        tokio::spawn(async move { run_bridge_with_runner(&cfg, &runner_for_task, shutdown).await });

    // Wait until the first message has been delivered so an active MCP session exists.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while runner.recorded_calls().is_empty() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for initial delivery before SIGTERM"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    rustix::process::kill_process(rustix::process::getpid(), rustix::process::Signal::TERM)
        .unwrap();

    let exit_code = tokio::time::timeout(Duration::from_secs(5), bridge_task)
        .await
        .expect("push-bridge must exit promptly on SIGTERM")
        .unwrap();
    assert_eq!(exit_code, ExitCode::SUCCESS);
    assert!(
        delete_count.load(Ordering::SeqCst) >= 1,
        "expected DELETE /mcp for active bridge session on SIGTERM shutdown"
    );

    server.abort();
}

#[tokio::test]
async fn leading_dash_conversation_id_and_payload_are_guarded_with_double_dash() {
    assert_eq!(
        build_verify_conversation_args("-conv-leading-dash"),
        ["get-conversation-metadata", "--", "-conv-leading-dash"]
    );
    assert_eq!(
        build_send_message_args("-conv-leading-dash", "--flag-like-payload"),
        [
            "send-message",
            "--",
            "-conv-leading-dash",
            "--flag-like-payload"
        ]
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let args_log = dir.path().join("args.log");
        let fake_agentapi = dir.path().join("agentapi");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nif [ \"$1\" = \"get-conversation-metadata\" ]; then\n  printf '%s\\n' '{{\"response\":{{\"conversationMetadata\":{{\"metadata\":{{\"projectId\":\"desktop-app\"}}}}}}}}'\nfi\nexit 0\n",
            args_log.display()
        );
        agentelegraph::util::fs::write_atomic(&fake_agentapi, script.as_bytes()).unwrap();
        std::fs::set_permissions(&fake_agentapi, std::fs::Permissions::from_mode(0o755)).unwrap();

        let runner = SystemAgentApiRunner;
        let owned = runner
            .verify_conversation(&fake_agentapi, "-conv-leading-dash", Duration::from_secs(5))
            .await
            .unwrap();
        assert!(owned);
        let verify_lines: Vec<String> = std::fs::read_to_string(&args_log)
            .unwrap()
            .lines()
            .map(ToOwned::to_owned)
            .collect();
        assert_eq!(
            verify_lines,
            vec!["get-conversation-metadata", "--", "-conv-leading-dash"]
        );

        runner
            .send_message(
                &fake_agentapi,
                "-conv-leading-dash",
                "--flag-like-payload",
                Duration::from_secs(5),
            )
            .await
            .unwrap();
        let send_lines: Vec<String> = std::fs::read_to_string(&args_log)
            .unwrap()
            .lines()
            .map(ToOwned::to_owned)
            .collect();
        assert_eq!(
            send_lines,
            vec![
                "send-message",
                "--",
                "-conv-leading-dash",
                "--flag-like-payload"
            ]
        );
    }
}
