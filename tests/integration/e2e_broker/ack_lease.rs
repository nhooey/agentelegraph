use std::sync::Arc;

use serde_json::json;
use tempfile::tempdir;
use tokio::process::Command as TokioCommand;

use agentelegraph::broker::ManualClock;
use agentelegraph::client::{BrokerClient, DEFAULT_CLIENT_TIMEOUT};
use agentelegraph::config::MessagesConfig;
use agentelegraph::core::{
    AckState, DeliveryState, MessageFilter, Query, QueryResponse, QuerySort, TimestampMs,
};
use agentelegraph::protocol::http::{SendMessageParams, WaitForMessageParams};
use agentelegraph::server::DEFAULT_SSE_KEEP_ALIVE;

use super::support::{McpHttpClient, TestServer};

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_agentelegraph")
}

#[tokio::test]
async fn e2e_ack_lease_crash_visibility_default_no_redelivery_and_cli_surfaces() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("ack_lease_default.sqlite3");

    let t0 = 1_700_000_000_000_i64;
    let clock = Arc::new(ManualClock::new(TimestampMs::new(t0).unwrap()));
    let messages_config = MessagesConfig {
        default_ack_timeout_seconds: 30,
        redeliver_on_ack_timeout: false,
        max_delivery_attempts: 3,
        ..MessagesConfig::default()
    };
    let options = TestServer::default_broker_options()
        .with_clock(clock.clone())
        .with_messages_config(messages_config.clone());
    let server =
        TestServer::start_with_broker_options(&db_path, Some(DEFAULT_SSE_KEEP_ALIVE), options)
            .await;
    let http = BrokerClient::from_base_url(&server.base_url, DEFAULT_CLIENT_TIMEOUT).unwrap();
    let port = server
        .base_url
        .rsplit(':')
        .next()
        .expect("base_url must include port")
        .to_owned();

    // 1. Register hank (sender) and agnes (recipient) over MCP.
    let mut hank = McpHttpClient::connect(&server.base_url, "hank").await;
    let hank_reg = hank
        .call_tool(
            "register",
            json!({
                "session_id": "hank",
                "vendor": "claude-code",
                "workspace": "/repo/hank",
                "mode": "listen"
            }),
        )
        .await;
    let hank_secret = hank_reg["session_secret"].as_str().unwrap().to_owned();

    let mut agnes = McpHttpClient::connect(&server.base_url, "agnes").await;
    let agnes_reg = agnes
        .call_tool(
            "register",
            json!({
                "session_id": "agnes",
                "vendor": "codex",
                "workspace": "/repo/agnes",
                "mode": "listen"
            }),
        )
        .await;
    let agnes_secret = agnes_reg["session_secret"].as_str().unwrap().to_owned();

    // 2. Reject invalid ack_timeout_seconds combinations with HTTP 400 Bad Request.
    let zero_resp = http
        .send_message(&SendMessageParams {
            from_session: Some("hank".to_owned()),
            session_secret: Some(hank_secret.clone()),
            to_session: Some("agnes".to_owned()),
            body: "invalid zero timeout".to_owned(),
            require_ack: Some(true),
            ack_timeout_seconds: Some(0),
            ..SendMessageParams::default()
        })
        .await
        .unwrap();
    assert_eq!(zero_resp.status_code, 400);

    let mismatched_resp = http
        .send_message(&SendMessageParams {
            from_session: Some("hank".to_owned()),
            session_secret: Some(hank_secret.clone()),
            to_session: Some("agnes".to_owned()),
            body: "invalid timeout without require_ack".to_owned(),
            require_ack: Some(false),
            ack_timeout_seconds: Some(15),
            ..SendMessageParams::default()
        })
        .await
        .unwrap();
    assert_eq!(mismatched_resp.status_code, 400);

    // 3. Hank sends two require_ack messages:
    //    - m_default over MCP with require_ack: true (resolves to default 30s)
    //    - m_cli via `agentelegraph send --require-ack --ack-timeout-seconds 15`
    let m_default_resp = hank
        .call_tool(
            "send",
            json!({
                "to_session": "agnes",
                "thread_id": "DefaultLease",
                "body": "run default lease check",
                "require_ack": true
            }),
        )
        .await;
    let m_default_id = m_default_resp["message"]["id"].as_i64().unwrap();
    assert_eq!(m_default_resp["message"]["require_ack"], true);
    assert_eq!(m_default_resp["message"]["ack_timeout_seconds"], 30);

    let cli_send = TokioCommand::new(bin_path())
        .args([
            "send",
            "agnes",
            "verify staging",
            "--thread",
            "Staging",
            "--require-ack",
            "--ack-timeout-seconds",
            "15",
            "--from",
            "hank",
            "--secret",
            &hank_secret,
            "--host",
            "127.0.0.1",
            "--port",
            &port,
            "--json",
        ])
        .output()
        .await
        .unwrap();
    assert!(
        cli_send.status.success(),
        "agentelegraph send failed: {}",
        String::from_utf8_lossy(&cli_send.stderr)
    );
    let cli_send_json: serde_json::Value = serde_json::from_slice(&cli_send.stdout).unwrap();
    let m_cli_id = cli_send_json["message"]["id"].as_i64().unwrap();
    assert_eq!(cli_send_json["message"]["require_ack"], true);
    assert_eq!(cli_send_json["message"]["ack_timeout_seconds"], 15);

    // 4. Agnes drains both messages at t0 and then crashes/drops without acknowledging.
    let drained = agnes
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    let items = drained["messages"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["id"], m_default_id);
    assert_eq!(items[0]["require_ack"], true);
    assert_eq!(items[0]["delivery_attempts"], 1);
    assert_eq!(items[0]["ack_deadline_at_ms"], t0 + 30_000);
    assert_eq!(items[1]["id"], m_cli_id);
    assert_eq!(items[1]["require_ack"], true);
    assert_eq!(items[1]["delivery_attempts"], 1);
    assert_eq!(items[1]["ack_deadline_at_ms"], t0 + 15_000);
    drop(agnes);

    // 5. At t0 + 14_999 (1ms before m_cli expiry), neither message is ack_expired.
    clock.set_millis(t0 + 14_999).unwrap();
    for id in [m_default_id, m_cli_id] {
        let inspected = http
            .get_message(Some("hank"), Some(&hank_secret), id)
            .await
            .unwrap()
            .body
            .unwrap()
            .message;
        assert!(!inspected.ack_expired);
        assert_eq!(inspected.delivery_attempts, 1);
    }

    // 6. Advance clock to t0 + 15_000 -> m_cli flips purely to ack_expired: true while m_default stays false.
    clock.set_millis(t0 + 15_000).unwrap();
    let m_cli_expired = http
        .get_message(Some("hank"), Some(&hank_secret), m_cli_id)
        .await
        .unwrap()
        .body
        .unwrap()
        .message;
    assert!(m_cli_expired.ack_expired);
    assert_eq!(m_cli_expired.ack_state, AckState::Unacked);
    assert_eq!(m_cli_expired.delivery_attempts, 1);
    assert_eq!(
        m_cli_expired.ack_deadline_at_ms,
        Some(TimestampMs::new(t0 + 15_000).unwrap())
    );

    let m_default_live = http
        .get_message(Some("hank"), Some(&hank_secret), m_default_id)
        .await
        .unwrap()
        .body
        .unwrap()
        .message;
    assert!(!m_default_live.ack_expired);

    // POST /query projects ack_expired accurately for both records.
    let mut history_query = Query::messages(MessageFilter::default());
    history_query.sort = Some(QuerySort::CreatedAsc);
    let QueryResponse::Messages(history) = http
        .query_with_auth(&history_query, Some("hank"), Some(&hank_secret))
        .await
        .unwrap()
        .body
        .unwrap()
        .data
    else {
        panic!("expected messages view");
    };
    assert_eq!(history.len(), 2);
    assert!(!history[0].ack_expired);
    assert!(history[1].ack_expired);

    // register.include_recent_messages projects ack_expired against ManualClock too.
    let hank_refresh = hank
        .call_tool(
            "register",
            json!({
                "session_id": "hank",
                "session_secret": hank_secret,
                "vendor": "claude-code",
                "workspace": "/repo/hank",
                "include_recent_messages": 10
            }),
        )
        .await;
    let recent = hank_refresh["recent_messages"].as_array().unwrap();
    assert_eq!(recent.len(), 2);
    assert_eq!(recent[0]["ack_expired"], false);
    assert_eq!(recent[1]["ack_expired"], true);

    // CLI `agentelegraph status --message` surfaces ack_expired, delivery_attempts, and deadline in human + JSON.
    let status_human = TokioCommand::new(bin_path())
        .args([
            "status",
            "--message",
            &m_cli_id.to_string(),
            "--from",
            "hank",
            "--secret",
            &hank_secret,
            "--host",
            "127.0.0.1",
            "--port",
            &port,
        ])
        .output()
        .await
        .unwrap();
    assert!(status_human.status.success());
    let status_text = String::from_utf8(status_human.stdout).unwrap();
    assert!(status_text.contains("require_ack: true"), "{status_text}");
    assert!(
        status_text.contains("delivery_attempts: 1"),
        "{status_text}"
    );
    assert!(status_text.contains("ack_expired: true"), "{status_text}");
    assert!(
        status_text.contains(&format!("ack_deadline_at_ms: {}", t0 + 15_000)),
        "{status_text}"
    );

    let messages_human = TokioCommand::new(bin_path())
        .args([
            "messages",
            "--from",
            "hank",
            "--secret",
            &hank_secret,
            "--host",
            "127.0.0.1",
            "--port",
            &port,
        ])
        .output()
        .await
        .unwrap();
    assert!(messages_human.status.success());
    let messages_text = String::from_utf8(messages_human.stdout).unwrap();
    assert!(
        messages_text.contains("ack_expired: true"),
        "{messages_text}"
    );
    assert!(
        messages_text.contains("delivery_attempts: 1"),
        "{messages_text}"
    );

    // 7. Advance past 30s -> both expire; reconnecting agnes gets zero redeliveries because redeliver_on_ack_timeout=false.
    clock.set_millis(t0 + 35_000).unwrap();
    let redrain = http
        .wait_for_message(&WaitForMessageParams {
            session_id: Some("agnes".to_owned()),
            session_secret: Some(agnes_secret.clone()),
            timeout_seconds: Some(0),
            ..WaitForMessageParams::default()
        })
        .await
        .unwrap()
        .body
        .unwrap()
        .data;
    assert!(redrain.messages.is_empty());

    for id in [m_default_id, m_cli_id] {
        let inspected = http
            .get_message(Some("hank"), Some(&hank_secret), id)
            .await
            .unwrap()
            .body
            .unwrap()
            .message;
        assert!(inspected.ack_expired);
        assert_eq!(inspected.delivery_attempts, 1);
    }

    // 8. Restart server on the same SQLite database and verify durable lease crash visibility survives.
    server.stop().await;
    let restarted = TestServer::start_with_broker_options(
        &db_path,
        Some(DEFAULT_SSE_KEEP_ALIVE),
        TestServer::default_broker_options()
            .with_clock(clock.clone())
            .with_messages_config(messages_config),
    )
    .await;
    let http2 = BrokerClient::from_base_url(&restarted.base_url, DEFAULT_CLIENT_TIMEOUT).unwrap();
    let reloaded = http2
        .get_message(Some("hank"), Some(&hank_secret), m_cli_id)
        .await
        .unwrap()
        .body
        .unwrap()
        .message;
    assert!(reloaded.require_ack);
    assert!(reloaded.ack_expired);
    assert_eq!(reloaded.delivery_attempts, 1);
    assert_eq!(
        reloaded.ack_deadline_at_ms,
        Some(TimestampMs::new(t0 + 15_000).unwrap())
    );
    restarted.stop().await;
}

#[tokio::test]
async fn e2e_ack_lease_opt_in_bounded_redelivery_and_early_ack_prevents_expiry() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("ack_lease_redeliver.sqlite3");

    let t0 = 1_700_001_000_000_i64;
    let clock = Arc::new(ManualClock::new(TimestampMs::new(t0).unwrap()));
    let messages_config = MessagesConfig {
        default_ack_timeout_seconds: 20,
        redeliver_on_ack_timeout: true,
        max_delivery_attempts: 3,
        ..MessagesConfig::default()
    };
    let options = TestServer::default_broker_options()
        .with_clock(clock.clone())
        .with_messages_config(messages_config.clone());
    let server =
        TestServer::start_with_broker_options(&db_path, Some(DEFAULT_SSE_KEEP_ALIVE), options)
            .await;
    let http = BrokerClient::from_base_url(&server.base_url, DEFAULT_CLIENT_TIMEOUT).unwrap();

    let mut hank = McpHttpClient::connect(&server.base_url, "hank").await;
    let hank_reg = hank
        .call_tool(
            "register",
            json!({
                "session_id": "hank",
                "vendor": "claude-code",
                "workspace": "/repo/hank",
                "mode": "listen"
            }),
        )
        .await;
    let hank_secret = hank_reg["session_secret"].as_str().unwrap().to_owned();

    let mut agnes = McpHttpClient::connect(&server.base_url, "agnes").await;
    let agnes_reg = agnes
        .call_tool(
            "register",
            json!({
                "session_id": "agnes",
                "vendor": "codex",
                "workspace": "/repo/agnes",
                "mode": "listen"
            }),
        )
        .await;
    let agnes_secret = agnes_reg["session_secret"].as_str().unwrap().to_owned();

    // Send two 10-second require_ack requests from hank to agnes:
    // - m_crash: agnes will crash repeatedly without acknowledging
    // - m_acked: agnes will acknowledge `accepted` before the lease expires
    let m_crash_id = hank
        .call_tool(
            "send",
            json!({
                "to_session": "agnes",
                "thread_id": "CrashLoop",
                "body": "unstable job",
                "require_ack": true,
                "ack_timeout_seconds": 10
            }),
        )
        .await["message"]["id"]
        .as_i64()
        .unwrap();
    let m_acked_id = hank
        .call_tool(
            "send",
            json!({
                "to_session": "agnes",
                "thread_id": "HealthyJob",
                "body": "healthy job",
                "require_ack": true,
                "ack_timeout_seconds": 10
            }),
        )
        .await["message"]["id"]
        .as_i64()
        .unwrap();

    // Attempt 1: agnes drains both at t0.
    let d1 = agnes
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    let items1 = d1["messages"].as_array().unwrap();
    assert_eq!(items1.len(), 2);
    assert_eq!(items1[0]["id"], m_crash_id);
    assert_eq!(items1[0]["delivery_attempts"], 1);
    assert_eq!(items1[1]["id"], m_acked_id);
    assert_eq!(items1[1]["delivery_attempts"], 1);

    // Agnes acknowledges m_acked as `finished` at t0 + 2_000, then crashes without acknowledging m_crash.
    clock.set_millis(t0 + 2_000).unwrap();
    let finished_resp = agnes
        .call_tool(
            "ack",
            json!({
                "message_id": m_acked_id,
                "status": "finished",
                "note": "completed safely"
            }),
        )
        .await;
    assert!(finished_resp["message"]["ack_deadline_at_ms"].is_null());
    drop(agnes);

    // Advance past 10s lease expiry (t0 + 10_000).
    clock.set_millis(t0 + 10_000).unwrap();
    let crash_expired_1 = http
        .get_message(Some("hank"), Some(&hank_secret), m_crash_id)
        .await
        .unwrap()
        .body
        .unwrap()
        .message;
    assert!(crash_expired_1.ack_expired);
    assert_eq!(crash_expired_1.delivery_attempts, 1);

    let acked_safe = http
        .get_message(Some("hank"), Some(&hank_secret), m_acked_id)
        .await
        .unwrap()
        .body
        .unwrap()
        .message;
    assert!(!acked_safe.ack_expired);
    assert_eq!(acked_safe.ack_state, AckState::Finished);
    assert_eq!(acked_safe.ack_deadline_at_ms, None);

    // Attempt 2: agnes reconnects and drains -> ONLY m_crash is redelivered with delivery_attempts = 2.
    let d2 = http
        .wait_for_message(&WaitForMessageParams {
            session_id: Some("agnes".to_owned()),
            session_secret: Some(agnes_secret.clone()),
            timeout_seconds: Some(0),
            ..WaitForMessageParams::default()
        })
        .await
        .unwrap()
        .body
        .unwrap()
        .data;
    assert_eq!(d2.messages.len(), 1);
    assert_eq!(d2.messages[0].id.as_i64(), m_crash_id);
    assert_eq!(d2.messages[0].delivery_attempts, 2);
    assert_eq!(
        d2.messages[0].ack_deadline_at_ms,
        Some(TimestampMs::new(t0 + 20_000).unwrap())
    );

    // Mid-lease on attempt 2 (t0 + 15_000): ack_expired is false again!
    clock.set_millis(t0 + 15_000).unwrap();
    let mid_attempt_2 = http
        .get_message(Some("hank"), Some(&hank_secret), m_crash_id)
        .await
        .unwrap()
        .body
        .unwrap()
        .message;
    assert!(!mid_attempt_2.ack_expired);
    assert_eq!(mid_attempt_2.delivery_attempts, 2);

    // Attempt 3 (t0 + 20_000): agnes crashes again -> redelivered a final time (attempt 3 == max_delivery_attempts).
    clock.set_millis(t0 + 20_000).unwrap();
    let d3 = http
        .wait_for_message(&WaitForMessageParams {
            session_id: Some("agnes".to_owned()),
            session_secret: Some(agnes_secret.clone()),
            timeout_seconds: Some(0),
            ..WaitForMessageParams::default()
        })
        .await
        .unwrap()
        .body
        .unwrap()
        .data;
    assert_eq!(d3.messages.len(), 1);
    assert_eq!(d3.messages[0].id.as_i64(), m_crash_id);
    assert_eq!(d3.messages[0].delivery_attempts, 3);
    assert_eq!(
        d3.messages[0].ack_deadline_at_ms,
        Some(TimestampMs::new(t0 + 30_000).unwrap())
    );

    // Exhausted (t0 + 35_000): attempt 3 expired, max_delivery_attempts (3) reached -> NO 4th delivery, ack_expired stays true!
    clock.set_millis(t0 + 35_000).unwrap();
    let d4 = http
        .wait_for_message(&WaitForMessageParams {
            session_id: Some("agnes".to_owned()),
            session_secret: Some(agnes_secret.clone()),
            timeout_seconds: Some(0),
            ..WaitForMessageParams::default()
        })
        .await
        .unwrap()
        .body
        .unwrap()
        .data;
    assert!(d4.messages.is_empty());

    let exhausted = http
        .get_message(Some("hank"), Some(&hank_secret), m_crash_id)
        .await
        .unwrap()
        .body
        .unwrap()
        .message;
    assert_eq!(exhausted.status.state(), DeliveryState::Delivered);
    assert_eq!(exhausted.delivery_attempts, 3);
    assert!(exhausted.ack_expired);

    // Restart server on WAL SQLite DB and verify exhausted state persists cleanly.
    server.stop().await;
    let restarted = TestServer::start_with_broker_options(
        &db_path,
        Some(DEFAULT_SSE_KEEP_ALIVE),
        TestServer::default_broker_options()
            .with_clock(clock.clone())
            .with_messages_config(messages_config),
    )
    .await;
    let http2 = BrokerClient::from_base_url(&restarted.base_url, DEFAULT_CLIENT_TIMEOUT).unwrap();
    let d5 = http2
        .wait_for_message(&WaitForMessageParams {
            session_id: Some("agnes".to_owned()),
            session_secret: Some(agnes_secret),
            timeout_seconds: Some(0),
            ..WaitForMessageParams::default()
        })
        .await
        .unwrap()
        .body
        .unwrap()
        .data;
    assert!(d5.messages.is_empty());

    let reloaded = http2
        .get_message(Some("hank"), Some(&hank_secret), m_crash_id)
        .await
        .unwrap()
        .body
        .unwrap()
        .message;
    assert_eq!(reloaded.delivery_attempts, 3);
    assert!(reloaded.ack_expired);
    restarted.stop().await;
}

#[tokio::test]
async fn e2e_ack_lease_renewal_pre_start_requeue_and_started_lapse_sender_alert() {
    use std::collections::BTreeMap;

    use tokio::net::TcpListener;
    use tokio::sync::oneshot;

    use agentelegraph::broker::{BrokerOptions, BrokerService};
    use agentelegraph::config::{FlagOverrides, load_config};
    use agentelegraph::core::{AckTimeoutAlertMeta, BROKER_SYSTEM_SESSION_ID, RecipientStatus};
    use agentelegraph::server::serve_with_unread_alert_sweeper;
    use agentelegraph::storage::sqlite::SqliteStore;

    let dir = tempdir().unwrap();
    let db_path = dir.path().join("ack_lease_started_alert.sqlite3");

    let t0 = 1_700_002_000_000_i64;
    let clock = Arc::new(ManualClock::new(TimestampMs::new(t0).unwrap()));
    let flags = FlagOverrides {
        host: Some("127.0.0.1".to_owned()),
        port: Some(7337),
        db_path: Some(db_path.display().to_string()),
        ..FlagOverrides::default()
    };
    let config = load_config(None, &BTreeMap::new(), &flags).unwrap().config;
    let store = SqliteStore::open(
        &db_path,
        config.storage.busy_timeout_ms,
        config.storage.synchronous,
    )
    .unwrap();
    let messages_config = MessagesConfig {
        default_ack_timeout_seconds: 10,
        redeliver_on_ack_timeout: true,
        max_delivery_attempts: 3,
        unread_alert_poll_interval_ms: 25,
        default_unread_alert_after_seconds: 0,
    };
    let options = BrokerOptions::new(config.sessions.clone(), config.display.clone())
        .with_clock(clock.clone())
        .with_messages_config(messages_config);
    let broker = BrokerService::with_options(Box::new(store), options);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let server_handle = tokio::spawn(async move {
        serve_with_unread_alert_sweeper(
            listener,
            broker,
            &config,
            Some(DEFAULT_SSE_KEEP_ALIVE),
            async {
                let _ = shutdown_rx.await;
            },
        )
        .await
        .unwrap();
    });

    let base_url = format!("http://{addr}");
    let http = BrokerClient::from_base_url(&base_url, DEFAULT_CLIENT_TIMEOUT).unwrap();

    let mut hank = McpHttpClient::connect(&base_url, "hank").await;
    let hank_reg = hank
        .call_tool(
            "register",
            json!({
                "session_id": "hank",
                "vendor": "claude-code",
                "workspace": "/repo/hank",
                "mode": "listen"
            }),
        )
        .await;
    let hank_secret = hank_reg["session_secret"].as_str().unwrap().to_owned();

    let mut agnes = McpHttpClient::connect(&base_url, "agnes").await;
    let agnes_reg = agnes
        .call_tool(
            "register",
            json!({
                "session_id": "agnes",
                "vendor": "codex",
                "workspace": "/repo/agnes",
                "mode": "listen"
            }),
        )
        .await;
    let agnes_secret = agnes_reg["session_secret"].as_str().unwrap().to_owned();

    // Send two 10s require_ack messages:
    // - m_accepted_crash: agnes accepts, then crashes before starting -> requeues cleanly with ack_state = unacked.
    // - m_started_crash: agnes starts, heartbeats started, then crashes -> NEVER requeues, emits ack_timeout_alert.
    let m_accepted_id = hank
        .call_tool(
            "send",
            json!({
                "to_session": "agnes",
                "thread_id": "AcceptedCrash",
                "body": "pre-start work",
                "require_ack": true,
                "ack_timeout_seconds": 10
            }),
        )
        .await["message"]["id"]
        .as_i64()
        .unwrap();
    let m_started_id = hank
        .call_tool(
            "send",
            json!({
                "to_session": "agnes",
                "thread_id": "StartedCrash",
                "body": "side-effecting deploy",
                "require_ack": true,
                "ack_timeout_seconds": 10
            }),
        )
        .await["message"]["id"]
        .as_i64()
        .unwrap();

    // Agnes drains both at t0 (deadlines t0 + 10_000).
    let d1 = agnes
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(d1["messages"].as_array().unwrap().len(), 2);

    // At t0 + 4_000: accept m_accepted (deadline -> t0 + 14_000) and start m_started (deadline -> t0 + 14_000).
    clock.set_millis(t0 + 4_000).unwrap();
    let acc_resp = agnes
        .call_tool(
            "ack",
            json!({
                "message_id": m_accepted_id,
                "status": "accepted",
                "note": "queued locally"
            }),
        )
        .await;
    assert_eq!(acc_resp["message"]["ack_deadline_at_ms"], t0 + 14_000);

    let start_1 = agnes
        .call_tool(
            "ack",
            json!({
                "message_id": m_started_id,
                "status": "started",
                "note": "step 1"
            }),
        )
        .await;
    assert_eq!(start_1["message"]["ack_deadline_at_ms"], t0 + 14_000);

    // At t0 + 10_000: heartbeat `started` on m_started -> renews deadline to t0 + 20_000.
    clock.set_millis(t0 + 10_000).unwrap();
    let start_2 = agnes
        .call_tool(
            "ack",
            json!({
                "message_id": m_started_id,
                "status": "started",
                "note": "step 2"
            }),
        )
        .await;
    assert_eq!(start_2["message"]["ack_deadline_at_ms"], t0 + 20_000);
    drop(agnes);

    // At t0 + 15_000: m_accepted_id expired (14_000) and requeues cleanly on wait; m_started_id is still live (20_000).
    clock.set_millis(t0 + 15_000).unwrap();
    let d2 = http
        .wait_for_message(&WaitForMessageParams {
            session_id: Some("agnes".to_owned()),
            session_secret: Some(agnes_secret.clone()),
            timeout_seconds: Some(0),
            ..WaitForMessageParams::default()
        })
        .await
        .unwrap()
        .body
        .unwrap()
        .data;
    assert_eq!(d2.messages.len(), 1);
    assert_eq!(d2.messages[0].id.as_i64(), m_accepted_id);
    assert_eq!(d2.messages[0].delivery_attempts, 2);
    let redelivered_accepted = http
        .get_message(Some("hank"), Some(&hank_secret), m_accepted_id)
        .await
        .unwrap()
        .body
        .unwrap()
        .message;
    assert_eq!(redelivered_accepted.ack_state, AckState::Unacked);
    assert_eq!(redelivered_accepted.ack_updated_at_ms, None);
    assert_eq!(redelivered_accepted.ack_note, None);

    // At t0 + 25_000: m_started_id lapses (deadline was t0 + 20_000).
    // Even with redeliver_on_ack_timeout = true, m_started_id is NOT redelivered.
    clock.set_millis(t0 + 25_000).unwrap();
    let d3 = http
        .wait_for_message(&WaitForMessageParams {
            session_id: Some("agnes".to_owned()),
            session_secret: Some(agnes_secret),
            timeout_seconds: Some(0),
            ..WaitForMessageParams::default()
        })
        .await
        .unwrap()
        .body
        .unwrap()
        .data;
    assert!(
        d3.messages.iter().all(|m| m.id.as_i64() != m_started_id),
        "started message must never be auto-requeued"
    );

    let inspected_started = http
        .get_message(Some("hank"), Some(&hank_secret), m_started_id)
        .await
        .unwrap()
        .body
        .unwrap()
        .message;
    assert!(inspected_started.ack_expired);
    assert_eq!(inspected_started.ack_state, AckState::Started);
    assert_eq!(inspected_started.delivery_attempts, 1);

    // Sweeper emits a single synthetic ack_timeout_alert to hank.
    let hank_inbox = http
        .wait_for_message(&WaitForMessageParams {
            session_id: Some("hank".to_owned()),
            session_secret: Some(hank_secret.clone()),
            timeout_seconds: Some(3),
            ..WaitForMessageParams::default()
        })
        .await
        .unwrap()
        .body
        .unwrap()
        .data;
    assert_eq!(hank_inbox.messages.len(), 1);
    let alert = &hank_inbox.messages[0];
    assert_eq!(alert.from_session.as_str(), BROKER_SYSTEM_SESSION_ID);
    assert!(!alert.require_ack);
    let alert_record = http
        .get_message(Some("hank"), Some(&hank_secret), alert.id.as_i64())
        .await
        .unwrap()
        .body
        .unwrap()
        .message;
    assert_eq!(alert_record.unread_alert_at, None);
    let parsed_meta = AckTimeoutAlertMeta::from_metadata(&alert.metadata)
        .expect("alert must carry valid AckTimeoutAlertMeta");
    assert_eq!(parsed_meta.original_message_id.as_i64(), m_started_id);
    assert_eq!(parsed_meta.original_to_session.as_str(), "agnes");
    assert_eq!(parsed_meta.ack_state, AckState::Started);
    assert_eq!(parsed_meta.recipient_status, Some(RecipientStatus::Idle));
    assert_eq!(parsed_meta.waited_seconds, 15);

    let _ = shutdown_tx.send(());
    server_handle.await.unwrap();
}
