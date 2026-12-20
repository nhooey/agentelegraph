#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::{Arc, Mutex};

use tokio::net::TcpListener;

use agentelegraph::broker::BrokerService;
use agentelegraph::config::{FlagOverrides, load_config};
use agentelegraph::hooks::antigravity::record_registration_credentials;
use agentelegraph::protocol::mcp::{RegisterParams, SendMessageParams};
use agentelegraph::server::build_router;
use agentelegraph::storage::sqlite::SqliteStore;

use super::*;

#[derive(Clone)]
struct MockAgentApiRunner {
    executable: Option<PathBuf>,
    calls: Arc<Mutex<Vec<(String, String)>>>,
    verify_calls: Arc<Mutex<Vec<String>>>,
    unowned_conversations: Arc<Mutex<std::collections::BTreeSet<String>>>,
    fail_next: Arc<Mutex<bool>>,
}

impl MockAgentApiRunner {
    fn missing() -> Self {
        Self {
            executable: None,
            calls: Arc::new(Mutex::new(Vec::new())),
            verify_calls: Arc::new(Mutex::new(Vec::new())),
            unowned_conversations: Arc::new(Mutex::new(std::collections::BTreeSet::new())),
            fail_next: Arc::new(Mutex::new(false)),
        }
    }

    fn available() -> Self {
        Self {
            executable: Some(PathBuf::from("/mock/bin/agentapi")),
            calls: Arc::new(Mutex::new(Vec::new())),
            verify_calls: Arc::new(Mutex::new(Vec::new())),
            unowned_conversations: Arc::new(Mutex::new(std::collections::BTreeSet::new())),
            fail_next: Arc::new(Mutex::new(false)),
        }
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
        let conv = conversation_id.to_owned();
        Box::pin(async move {
            verify_calls.lock().unwrap().push(conv.clone());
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
