//! Integration tests for transport-agnostic `PushChannelRegistry` dispatch and the
//! opt-in Antigravity App `agentelegraph push-bridge` sidecar command.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use agentelegraph::broker::{BrokerOptions, BrokerService, ManualClock};
use agentelegraph::channels::{PushDriver, PushDriverKind};
use agentelegraph::config::{FlagOverrides, load_config};
use agentelegraph::core::{RecipientStatus, SessionFilter, SessionId, TimestampMs};
use agentelegraph::hooks::antigravity::record_registration_credentials;
use agentelegraph::protocol::mcp::{RegisterParams, SendMessageParams, WaitForMessageParams};
use agentelegraph::server::build_router;
use agentelegraph::storage::sqlite::SqliteStore;

fn agentelegraph_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_agentelegraph"))
}

fn mock_agentapi_fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/agy/mock_agentapi.sh")
}

#[tokio::test]
async fn broker_dispatches_single_and_filtered_sends_to_local_event_bridge_and_keeps_durability() {
    let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
        .unwrap()
        .config;
    let broker = BrokerService::new(
        Box::new(SqliteStore::open_in_memory().unwrap()),
        config.sessions.clone(),
        config.display.clone(),
    );

    let sender_reg = broker
        .register(
            RegisterParams {
                session_id: Some("claude-sender".to_owned()),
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
    let agy_reg = broker
        .register(
            RegisterParams {
                session_id: Some("agy-app".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo".to_owned(),
                description: Some("desktop sidecar".to_owned()),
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

    let agy_id = SessionId::parse("agy-app").unwrap();
    let (tx, mut rx) = mpsc::channel(8);
    broker
        .push_channels()
        .register(agy_id.clone(), PushDriver::LocalEventBridge(tx));
    assert_eq!(
        broker.push_channels().subscriber_driver(&agy_id),
        Some(PushDriverKind::LocalEventBridge)
    );

    // 1. Single-recipient send dispatches to LocalEventBridge, marks recipient Listening,
    //    and keeps `pushed_via_claude_channel` false for non-Claude drivers.
    let single_resp = broker
        .send_message(
            SendMessageParams {
                from_session: Some("claude-sender".to_owned()),
                to_session: Some("agy-app".to_owned()),
                body: "First push".to_owned(),
                thread_id: Some("t-1".to_owned()),
                session_secret: Some(sender_reg.session_secret.clone()),
                ..SendMessageParams::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(single_resp.data.pushed_via_claude_channel, Some(false));
    assert_eq!(
        single_resp.data.recipient_status,
        Some(RecipientStatus::Listening)
    );
    let event1 = rx.recv().await.unwrap();
    assert_eq!(event1.message.body, "First push");
    assert!(event1.formatted_content.contains("First push"));

    // 2. Filtered send also dispatches to LocalEventBridge.
    let filtered_resp = broker
        .send_message(
            SendMessageParams {
                from_session: Some("claude-sender".to_owned()),
                to_filter: Some(SessionFilter {
                    session_id: Some("agy-*".to_owned()),
                    ..SessionFilter::default()
                }),
                max_recipients: Some(5),
                body: "Filtered push".to_owned(),
                session_secret: Some(sender_reg.session_secret.clone()),
                ..SendMessageParams::default()
            },
            None,
        )
        .await
        .unwrap();
    let deliveries = filtered_resp.data.deliveries.unwrap();
    assert_eq!(deliveries.len(), 1);
    assert!(!deliveries[0].pushed_via_claude_channel);
    assert_eq!(deliveries[0].recipient_status, RecipientStatus::Listening);
    let event2 = rx.recv().await.unwrap();
    assert_eq!(event2.message.body, "Filtered push");

    // 3. Disconnecting the subscriber unregisters it cleanly while SQLite durability remains intact.
    drop(rx);
    let after_disconnect = broker
        .send_message(
            SendMessageParams {
                from_session: Some("claude-sender".to_owned()),
                to_session: Some("agy-app".to_owned()),
                body: "Durable after disconnect".to_owned(),
                session_secret: Some(sender_reg.session_secret),
                ..SendMessageParams::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        after_disconnect.data.recipient_status,
        Some(RecipientStatus::Idle)
    );
    assert!(!broker.push_channels().has_subscriber(&agy_id));

    let (_, drained) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("agy-app".to_owned()),
                session_secret: Some(agy_reg.session_secret),
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            None,
            None,
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(drained.data.messages.len(), 3);
}

#[tokio::test]
async fn push_bridge_cli_delivers_via_mock_agentapi_and_exits_cleanly_when_missing() {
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
                session_id: Some("agy-app-cli".to_owned()),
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
    let claude_reg = broker
        .register(
            RegisterParams {
                session_id: Some("claude-cli".to_owned()),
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
                from_session: Some("claude-cli".to_owned()),
                to_session: Some("agy-app-cli".to_owned()),
                body: "Sidecar integration message".to_owned(),
                thread_id: Some("sidecar-test".to_owned()),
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
        "conv-sidecar-99",
        "agy-app-cli",
        &agy_reg.session_secret,
        2_000,
    )
    .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = build_router(broker, &config);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // 1. When `agentapi` is absent on PATH, `push-bridge` exits 0 cleanly without retry storms.
    let empty_bin = tempfile::tempdir().unwrap();
    let missing_output = Command::new(agentelegraph_bin())
        .args([
            "push-bridge",
            "--harness",
            "antigravity-app",
            "--host",
            &addr.ip().to_string(),
            "--port",
            &addr.port().to_string(),
            "--state-dir",
            state_dir.path().to_str().unwrap(),
        ])
        .env("PATH", empty_bin.path())
        .env_remove("ANTIGRAVITY_LS_VERSION")
        .env_remove("ANTIGRAVITY_APP_DATA_DIR")
        .env_remove("AGY_WRAPPED")
        .env_remove("AGENTELEGRAPH_LAUNCH_MODE")
        .output()
        .await
        .unwrap();
    assert!(
        missing_output.status.success(),
        "expected exit 0 when agentapi is absent, stderr: {}",
        String::from_utf8_lossy(&missing_output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&missing_output.stderr).contains("agentapi"),
        "expected diagnostic mentioning agentapi"
    );

    // 2. When a mock `agentapi` executable is on PATH, `push-bridge --once` invokes
    //    `agentapi send-message <conversation_id> <payload>` and drains the inbox.
    let mock_bin = tempfile::tempdir().unwrap();
    let agentapi_path = mock_bin.path().join("agentapi");
    std::fs::copy(mock_agentapi_fixture(), &agentapi_path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&agentapi_path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let log_file = mock_bin.path().join("invocations.log");

    let mut path_entries = vec![mock_bin.path().to_path_buf()];
    if let Some(existing_path) = std::env::var_os("PATH") {
        path_entries.extend(std::env::split_paths(&existing_path));
    }
    let joined_path = std::env::join_paths(path_entries).unwrap();

    let delivered_output = Command::new(agentelegraph_bin())
        .args([
            "push-bridge",
            "--harness",
            "antigravity-app",
            "--host",
            &addr.ip().to_string(),
            "--port",
            &addr.port().to_string(),
            "--state-dir",
            state_dir.path().to_str().unwrap(),
            "--once",
        ])
        .env("PATH", &joined_path)
        .env("MOCK_AGENTAPI_LOG", &log_file)
        .env_remove("ANTIGRAVITY_LS_VERSION")
        .env_remove("ANTIGRAVITY_APP_DATA_DIR")
        .env_remove("AGY_WRAPPED")
        .env_remove("AGENTELEGRAPH_LAUNCH_MODE")
        .output()
        .await
        .unwrap();
    assert!(
        delivered_output.status.success(),
        "expected exit 0 on mock delivery, stderr: {}",
        String::from_utf8_lossy(&delivered_output.stderr)
    );

    let logged = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        logged.contains("get-conversation-metadata -- conv-sidecar-99"),
        "expected non-destructive ownership check before drain, got: {logged}"
    );
    assert!(
        logged.contains("send-message -- conv-sidecar-99"),
        "expected `send-message -- conv-sidecar-99`, got: {logged}"
    );
    assert!(
        logged.contains("Sidecar integration message"),
        "expected message body in agentapi invocation, got: {logged}"
    );

    // 2b. When launched inside a CLI host runtime, `push-bridge --harness antigravity-app`
    //     exits cleanly without draining CLI sessions.
    let cli_runtime_output = Command::new(agentelegraph_bin())
        .args([
            "push-bridge",
            "--harness",
            "antigravity-app",
            "--host",
            &addr.ip().to_string(),
            "--port",
            &addr.port().to_string(),
            "--state-dir",
            state_dir.path().to_str().unwrap(),
            "--once",
        ])
        .env("PATH", &joined_path)
        .env("ANTIGRAVITY_LS_VERSION", "cli-1.5.26")
        .output()
        .await
        .unwrap();
    assert!(cli_runtime_output.status.success());
    assert!(
        String::from_utf8_lossy(&cli_runtime_output.stderr).contains("non-App Antigravity runtime"),
        "expected diagnostic mentioning non-App Antigravity runtime, got: {}",
        String::from_utf8_lossy(&cli_runtime_output.stderr)
    );

    // 3. Validate the tracked Antigravity App sidecar manifest is valid JSON and opt-in only.
    let manifest_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("plugins/antigravity/sidecars/agentelegraph-push/sidecar.json");
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    assert_eq!(manifest["command"], "agentelegraph");
    assert_eq!(
        manifest["args"],
        serde_json::json!(["push-bridge", "--harness", "antigravity-app"])
    );
    assert_eq!(manifest["restart_policy"], "on-failure");

    server.abort();
}

#[tokio::test]
async fn wait_reply_seconds_counts_active_waiter_and_hands_off_late_reply_to_push_channel() {
    let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
        .unwrap()
        .config;
    let clock = Arc::new(ManualClock::new(TimestampMs::new(10_000).unwrap()));
    let options = BrokerOptions::new(config.sessions, config.display)
        .with_clock(clock)
        .with_timing_dir(None);
    let broker =
        BrokerService::with_options(Box::new(SqliteStore::open_in_memory().unwrap()), options);

    let sender_reg = broker
        .register(
            RegisterParams {
                session_id: Some("sender-push".to_owned()),
                vendor: "claude-code".to_owned(),
                workspace: "/repo".to_owned(),
                supports_claude_channel: Some(false),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    let non_push_reg = broker
        .register(
            RegisterParams {
                session_id: Some("sender-reply-only".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo".to_owned(),
                supports_claude_channel: Some(false),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    let worker_reg = broker
        .register(
            RegisterParams {
                session_id: Some("worker-peer".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                supports_claude_channel: Some(false),
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;

    // 1. A session parked ONLY in `wait_reply_seconds` (with no general waiter and no push
    //    channel) must report `has_active_listener == true` and appear in `active_listeners()`.
    let reply_only_id = SessionId::parse("sender-reply-only").unwrap();
    assert!(!broker.has_active_listener(&reply_only_id));
    let cancel_reply_only = CancellationToken::new();
    let broker_for_wait = broker.clone();
    let secret_for_wait = non_push_reg.session_secret.clone();
    let cancel_for_task = cancel_reply_only.clone();
    let wait_handle = tokio::spawn(async move {
        broker_for_wait
            .send_message_with_cancel(
                SendMessageParams {
                    from_session: Some("sender-reply-only".to_owned()),
                    to_session: Some("worker-peer".to_owned()),
                    thread_id: Some("t-liveness".to_owned()),
                    body: "waiting for reply".to_owned(),
                    wait_reply_seconds: Some(30),
                    session_secret: Some(secret_for_wait),
                    ..SendMessageParams::default()
                },
                None,
                cancel_for_task,
            )
            .await
            .unwrap()
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while !broker.has_active_listener(&reply_only_id) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "reply waiter must register as active listener"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(broker.active_listeners().contains(&reply_only_id));
    cancel_reply_only.cancel();
    let cancelled_resp = wait_handle.await.unwrap();
    assert!(cancelled_resp.data.reply.is_none());
    assert!(!broker.has_active_listener(&reply_only_id));

    // 2. When `wait_reply_seconds` exits without claiming a matching reply (e.g. cancelled at the
    //    boundary), any unclaimed pending matching reply is handed off to `PushChannelRegistry`.
    let sender_id = SessionId::parse("sender-push").unwrap();
    // Enqueue two replies at the same ManualClock timestamp BEFORE registering the push channel so
    // they start unclaimed in SQLite, simulating replies that skipped push due to `woke_reply`.
    for body in ["Late reply 1", "Late reply 2"] {
        broker
            .send_message(
                SendMessageParams {
                    from_session: Some("worker-peer".to_owned()),
                    to_session: Some("sender-push".to_owned()),
                    thread_id: Some("t-handoff".to_owned()),
                    body: body.to_owned(),
                    session_secret: Some(worker_reg.session_secret.clone()),
                    ..SendMessageParams::default()
                },
                None,
            )
            .await
            .unwrap();
    }

    let (tx, mut rx) = mpsc::channel(4);
    broker
        .push_channels()
        .register(sender_id, PushDriver::LocalEventBridge(tx));

    let pre_cancelled = CancellationToken::new();
    pre_cancelled.cancel();
    let resp = broker
        .send_message_with_cancel(
            SendMessageParams {
                from_session: Some("sender-push".to_owned()),
                to_session: Some("worker-peer".to_owned()),
                thread_id: Some("t-handoff".to_owned()),
                body: "Question before cancel".to_owned(),
                wait_reply_seconds: Some(5),
                session_secret: Some(sender_reg.session_secret),
                ..SendMessageParams::default()
            },
            None,
            pre_cancelled,
        )
        .await
        .unwrap();
    assert!(resp.data.reply.is_none());
    assert!(!resp.data.reply_timed_out);

    let pushed_first = tokio::time::timeout(Duration::from_millis(250), rx.recv())
        .await
        .expect("first late reply must be handed off to PushChannelRegistry on non-Received exit")
        .expect("event bridge channel must stay open");
    let pushed_second = tokio::time::timeout(Duration::from_millis(250), rx.recv())
        .await
        .expect("second late reply must be handed off in chronological order")
        .expect("event bridge channel must stay open");
    assert_eq!(pushed_first.message.body, "Late reply 1");
    assert_eq!(pushed_second.message.body, "Late reply 2");
}
