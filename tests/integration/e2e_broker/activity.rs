use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::process::Command as TokioCommand;

use agentelegraph::broker::ManualClock;
use agentelegraph::client::{BrokerClient, DEFAULT_CLIENT_TIMEOUT};
use agentelegraph::core::{
    AckState, AckStatus, ActivitySnapshot, DeliveryState, RecipientStatus, TimestampMs,
};
use agentelegraph::protocol::http::{
    AckMessageParams, RevokeMessageParams, SendMessageParams, WaitForMessageParams,
};
use agentelegraph::server::DEFAULT_SSE_KEEP_ALIVE;

use super::support::{McpHttpClient, TestServer, localhost_http_client};

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_agentelegraph")
}

#[tokio::test]
async fn e2e_activity_http_and_cli_multi_pair_waits_expiry_and_zero_body_leak() {
    // Final snapshot timestamp `t_final`:
    //   m_expired created at t_final - 3_900_000 (1h 5m)
    //   m_started created at t_final - 258_000   (4m 18s)
    //   m_incident and m_pending created at t_final - 12_000 (12s)
    let t_final = 1_700_004_000_000_i64;
    let t0 = t_final - 3_910_000;
    let clock = Arc::new(ManualClock::new(TimestampMs::new(t0).unwrap()));
    let mut options = TestServer::default_broker_options().with_clock(clock.clone());
    options.sessions_config.ttl_seconds = 3_600;
    let server =
        TestServer::start_in_memory_with_broker_options(Some(DEFAULT_SSE_KEEP_ALIVE), options)
            .await;
    let http = BrokerClient::from_base_url(&server.base_url, DEFAULT_CLIENT_TIMEOUT).unwrap();
    let port = server
        .base_url
        .rsplit(':')
        .next()
        .expect("base_url must include port")
        .to_owned();

    // 1. Register hank, agnes, and ops over MCP.
    let mut hank = McpHttpClient::connect(&server.base_url, "hank").await;
    let hank_reg = hank
        .call_tool(
            "register",
            json!({
                "session_id": "hank",
                "vendor": "claude-code",
                "workspace": "/repo/hank",
                "supports_claude_channel": false,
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

    let mut ops = McpHttpClient::connect(&server.base_url, "ops").await;
    let ops_reg = ops
        .call_tool(
            "register",
            json!({
                "session_id": "ops",
                "vendor": "antigravity",
                "workspace": "/repo/ops",
                "mode": "listen"
            }),
        )
        .await;
    let ops_secret = ops_reg["session_secret"].as_str().unwrap().to_owned();

    // 2. At t_final - 3_900_000 (1h 5m before t_final): hank sends CrashTask with require_ack=true, 30s lease.
    clock.set(TimestampMs::new(t_final - 3_900_000).unwrap());
    let m_expired = http
        .send_message(&SendMessageParams {
            from_session: Some("hank".to_owned()),
            session_secret: Some(hank_secret.clone()),
            to_session: Some("agnes".to_owned()),
            thread_id: Some("CrashTask".to_owned()),
            body: "TOP_SECRET_BODY_EXPIRED".to_owned(),
            require_ack: Some(true),
            ack_timeout_seconds: Some(30),
            ..SendMessageParams::default()
        })
        .await
        .unwrap()
        .body
        .unwrap()
        .data
        .message
        .unwrap();

    // Agnes drains CrashTask at t_final - 3_899_000 (deadline = t_final - 3_869_000) and never acks.
    clock.set(TimestampMs::new(t_final - 3_899_000).unwrap());
    http.wait_for_message(&WaitForMessageParams {
        session_id: Some("agnes".to_owned()),
        session_secret: Some(agnes_secret.clone()),
        timeout_seconds: Some(0),
        ..WaitForMessageParams::default()
    })
    .await
    .unwrap();

    // 3. Replied thread ("Deploy") inside the 1h window: hank -> agnes, agnes replies -> hank, hank finishes reply.
    clock.set(TimestampMs::new(t_final - 600_000).unwrap());
    let m_deploy_req = http
        .send_message(&SendMessageParams {
            from_session: Some("hank".to_owned()),
            session_secret: Some(hank_secret.clone()),
            to_session: Some("agnes".to_owned()),
            thread_id: Some("Deploy".to_owned()),
            body: "TOP_SECRET_BODY_DEPLOY_REQ".to_owned(),
            ..SendMessageParams::default()
        })
        .await
        .unwrap()
        .body
        .unwrap()
        .data
        .message
        .unwrap();
    clock.set(TimestampMs::new(t_final - 595_000).unwrap());
    http.wait_for_message(&WaitForMessageParams {
        session_id: Some("agnes".to_owned()),
        session_secret: Some(agnes_secret.clone()),
        timeout_seconds: Some(0),
        ..WaitForMessageParams::default()
    })
    .await
    .unwrap();
    clock.set(TimestampMs::new(t_final - 590_000).unwrap());
    let m_deploy_reply = http
        .send_message(&SendMessageParams {
            from_session: Some("agnes".to_owned()),
            session_secret: Some(agnes_secret.clone()),
            to_session: Some("hank".to_owned()),
            thread_id: Some("Deploy".to_owned()),
            body: "TOP_SECRET_BODY_DEPLOY_REPLY".to_owned(),
            ..SendMessageParams::default()
        })
        .await
        .unwrap()
        .body
        .unwrap()
        .data
        .message
        .unwrap();
    clock.set(TimestampMs::new(t_final - 585_000).unwrap());
    http.wait_for_message(&WaitForMessageParams {
        session_id: Some("hank".to_owned()),
        session_secret: Some(hank_secret.clone()),
        timeout_seconds: Some(0),
        ..WaitForMessageParams::default()
    })
    .await
    .unwrap();
    http.ack_message(&AckMessageParams {
        message_id: m_deploy_reply.id.as_i64(),
        status: AckStatus::Finished,
        note: None,
        session_id: Some("hank".to_owned()),
        session_secret: Some(hank_secret.clone()),
    })
    .await
    .unwrap();

    // 4. At t_final - 258_000 (4m 18s): hank sends in-flight require_ack ("Build") + completed require_ack ("Done").
    clock.set(TimestampMs::new(t_final - 258_000).unwrap());
    let m_started = http
        .send_message(&SendMessageParams {
            from_session: Some("hank".to_owned()),
            session_secret: Some(hank_secret.clone()),
            to_session: Some("agnes".to_owned()),
            thread_id: Some("Build".to_owned()),
            body: "TOP_SECRET_BODY_BUILD".to_owned(),
            require_ack: Some(true),
            ack_timeout_seconds: Some(600),
            ..SendMessageParams::default()
        })
        .await
        .unwrap()
        .body
        .unwrap()
        .data
        .message
        .unwrap();
    let m_finished = http
        .send_message(&SendMessageParams {
            from_session: Some("hank".to_owned()),
            session_secret: Some(hank_secret.clone()),
            to_session: Some("agnes".to_owned()),
            thread_id: Some("Done".to_owned()),
            body: "TOP_SECRET_BODY_DONE".to_owned(),
            require_ack: Some(true),
            ack_timeout_seconds: Some(600),
            ..SendMessageParams::default()
        })
        .await
        .unwrap()
        .body
        .unwrap()
        .data
        .message
        .unwrap();

    clock.set(TimestampMs::new(t_final - 250_000).unwrap());
    http.wait_for_message(&WaitForMessageParams {
        session_id: Some("agnes".to_owned()),
        session_secret: Some(agnes_secret.clone()),
        timeout_seconds: Some(0),
        ..WaitForMessageParams::default()
    })
    .await
    .unwrap();
    http.ack_message(&AckMessageParams {
        message_id: m_started.id.as_i64(),
        status: AckStatus::Started,
        note: Some("TOP_SECRET_ACK_NOTE_BUILDING".to_owned()),
        session_id: Some("agnes".to_owned()),
        session_secret: Some(agnes_secret.clone()),
    })
    .await
    .unwrap();
    http.ack_message(&AckMessageParams {
        message_id: m_finished.id.as_i64(),
        status: AckStatus::Finished,
        note: Some("TOP_SECRET_ACK_NOTE_DONE".to_owned()),
        session_id: Some("agnes".to_owned()),
        session_secret: Some(agnes_secret.clone()),
    })
    .await
    .unwrap();

    // 5. At t_final - 12_000 (12s):
    //    - agnes -> ops ("Incident", delivered and unreplied)
    //    - ops -> hank (unthreaded pending)
    //    - ops -> hank (revoked — excluded from waiting list)
    clock.set(TimestampMs::new(t_final - 12_000).unwrap());
    let m_incident = http
        .send_message(&SendMessageParams {
            from_session: Some("agnes".to_owned()),
            session_secret: Some(agnes_secret.clone()),
            to_session: Some("ops".to_owned()),
            thread_id: Some("Incident".to_owned()),
            body: "TOP_SECRET_BODY_INCIDENT".to_owned(),
            ..SendMessageParams::default()
        })
        .await
        .unwrap()
        .body
        .unwrap()
        .data
        .message
        .unwrap();

    // Cleanly exit agnes after her final send so her live RecipientStatus is Stale.
    assert_eq!(agnes.delete_session().await, reqwest::StatusCode::ACCEPTED);

    let m_pending = http
        .send_message(&SendMessageParams {
            from_session: Some("ops".to_owned()),
            session_secret: Some(ops_secret.clone()),
            to_session: Some("hank".to_owned()),
            body: "TOP_SECRET_BODY_PENDING".to_owned(),
            ..SendMessageParams::default()
        })
        .await
        .unwrap()
        .body
        .unwrap()
        .data
        .message
        .unwrap();
    let m_revoked = http
        .send_message(&SendMessageParams {
            from_session: Some("ops".to_owned()),
            session_secret: Some(ops_secret.clone()),
            to_session: Some("hank".to_owned()),
            body: "TOP_SECRET_BODY_REVOKED".to_owned(),
            ..SendMessageParams::default()
        })
        .await
        .unwrap()
        .body
        .unwrap()
        .data
        .message
        .unwrap();
    http.revoke_message(&RevokeMessageParams {
        from_session: Some("ops".to_owned()),
        session_secret: Some(ops_secret.clone()),
        message_id: m_revoked.id.as_i64(),
    })
    .await
    .unwrap();

    // Ops drains Incident and parks a live blocking waiter so ops is Listening.
    clock.set(TimestampMs::new(t_final - 10_000).unwrap());
    http.wait_for_message(&WaitForMessageParams {
        session_id: Some("ops".to_owned()),
        session_secret: Some(ops_secret.clone()),
        timeout_seconds: Some(0),
        ..WaitForMessageParams::default()
    })
    .await
    .unwrap();

    let ops_wait_http = http.clone();
    let ops_wait_secret = ops_secret.clone();
    let ops_waiter = tokio::spawn(async move {
        let _ = ops_wait_http
            .wait_for_message(&WaitForMessageParams {
                session_id: Some("ops".to_owned()),
                session_secret: Some(ops_wait_secret),
                timeout_seconds: Some(30),
                ..WaitForMessageParams::default()
            })
            .await;
    });
    hank.wait_for_session_status("ops", "listening", true).await;

    // Freeze clock at t_final for deterministic assertions across HTTP and CLI calls.
    clock.set(TimestampMs::new(t_final).unwrap());

    // 6. Verify compiled `agentelegraph activity --json` (backed by POST /query) matches exact snapshot.
    let cli_json_out = TokioCommand::new(bin_path())
        .args(["activity", "--host", "127.0.0.1", "--port", &port, "--json"])
        .output()
        .await
        .unwrap();
    assert!(
        cli_json_out.status.success(),
        "activity --json failed: {}",
        String::from_utf8_lossy(&cli_json_out.stderr)
    );
    let cli_json_stdout = String::from_utf8(cli_json_out.stdout).unwrap();
    assert!(!cli_json_stdout.contains("TOP_SECRET_BODY_"));
    assert!(!cli_json_stdout.contains("TOP_SECRET_ACK_NOTE_"));
    let snap: ActivitySnapshot = serde_json::from_str(&cli_json_stdout).unwrap();
    assert_eq!(snap.generated_at, TimestampMs::new(t_final).unwrap());
    assert_eq!(snap.window_seconds, 3_600);
    assert!(!snap.waiting_only);

    // Waiting requests ordered longest-waiting first:
    //   1. m_expired  (1h 5m = 3_900_000ms, delivered, unacked, ack_expired=true, Stale)
    //   2. m_started  (4m 18s = 258_000ms, delivered, started, ack_expired=false, Stale)
    //   3. m_incident (12s = 12_000ms, delivered, unacked, ack_expired=false, Listening)
    //   4. m_pending  (12s = 12_000ms, pending, unacked, ack_expired=false, Idle)
    // Excluded: m_deploy_req (replied), m_deploy_reply (finished), m_finished (finished), m_revoked (revoked).
    let waiting_ids: Vec<i64> = snap
        .waiting_requests
        .iter()
        .map(|w| w.message_id.as_i64())
        .collect();
    assert_eq!(
        waiting_ids,
        vec![
            m_expired.id.as_i64(),
            m_started.id.as_i64(),
            m_incident.id.as_i64(),
            m_pending.id.as_i64(),
        ]
    );
    assert!(!waiting_ids.contains(&m_deploy_req.id.as_i64()));
    assert!(!waiting_ids.contains(&m_deploy_reply.id.as_i64()));
    assert!(!waiting_ids.contains(&m_finished.id.as_i64()));
    assert!(!waiting_ids.contains(&m_revoked.id.as_i64()));

    assert_eq!(snap.waiting_requests[0].waiting_ms, 3_900_000);
    assert!(snap.waiting_requests[0].ack_expired);
    assert_eq!(snap.waiting_requests[0].delivery_attempts, 1);
    assert_eq!(
        snap.waiting_requests[0].recipient_status,
        RecipientStatus::Stale
    );

    assert_eq!(snap.waiting_requests[1].waiting_ms, 258_000);
    assert_eq!(snap.waiting_requests[1].ack_state, AckState::Started);
    assert!(!snap.waiting_requests[1].ack_expired);
    assert_eq!(
        snap.waiting_requests[1].recipient_status,
        RecipientStatus::Stale
    );

    assert_eq!(snap.waiting_requests[2].waiting_ms, 12_000);
    assert_eq!(
        snap.waiting_requests[2].delivery_state,
        DeliveryState::Delivered
    );
    assert_eq!(
        snap.waiting_requests[2].recipient_status,
        RecipientStatus::Listening
    );

    assert_eq!(snap.waiting_requests[3].waiting_ms, 12_000);
    assert_eq!(
        snap.waiting_requests[3].delivery_state,
        DeliveryState::Pending
    );
    assert_eq!(
        snap.waiting_requests[3].recipient_status,
        RecipientStatus::Idle
    );

    // Active conversations within 3600s exclude CrashTask (last_activity_at = t_final - 3_899_000 < t_final - 3_600_000)
    // and group ops -> hank (unthreaded) with 2 messages (pending + revoked).
    assert!(
        snap.conversations
            .iter()
            .all(|c| c.thread_id.as_deref() != Some("CrashTask")),
        "CrashTask outside 3600s window must be excluded from conversations"
    );
    let ops_hank = snap
        .conversations
        .iter()
        .find(|c| {
            c.from_session.as_str() == "ops"
                && c.to_session.as_str() == "hank"
                && c.thread_id.is_none()
        })
        .expect("ops -> hank unthreaded conversation must be present");
    assert_eq!(ops_hank.message_count, 2);
    assert_eq!(ops_hank.latest_status, DeliveryState::Revoked);
    assert_eq!(ops_hank.idle_ms, 12_000);

    // 7. Verify metadata-only POST /query JSON has zero message-body leakage, retired GET /activity returns 404,
    //    and malformed POST /query returns 400.
    let raw_client = localhost_http_client();
    let raw_text = raw_client
        .post(format!("{}/query", server.base_url))
        .json(&serde_json::json!({ "view": "messages", "include_body": false }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!raw_text.contains("TOP_SECRET_BODY_"));

    let retired_activity = raw_client
        .get(format!("{}/activity", server.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(retired_activity.status(), reqwest::StatusCode::NOT_FOUND);

    let bad_query = raw_client
        .post(format!("{}/query", server.base_url))
        .json(&serde_json::json!({ "view": "messages", "include_body": false, "limit": 0 }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_query.status(), reqwest::StatusCode::BAD_REQUEST);

    // 9. Verify compiled `agentelegraph activity` aligned human output renders exact durations and highlights.
    let cli_human_out = TokioCommand::new(bin_path())
        .args(["activity", "--host", "127.0.0.1", "--port", &port])
        .output()
        .await
        .unwrap();
    assert!(
        cli_human_out.status.success(),
        "activity human failed: {}",
        String::from_utf8_lossy(&cli_human_out.stderr)
    );
    let human_stdout = String::from_utf8(cli_human_out.stdout).unwrap();
    assert!(
        !human_stdout.contains('\x1b'),
        "non-tty output must omit ANSI"
    );
    assert!(!human_stdout.contains("TOP_SECRET_BODY_"));
    assert!(!human_stdout.contains("TOP_SECRET_ACK_NOTE_"));
    assert!(human_stdout.contains("Active conversations ("));
    assert!(human_stdout.contains("Waiting requests (4, 1 ack expired)"));
    assert!(human_stdout.contains('┌'));
    assert!(human_stdout.contains("CrashTask"));
    assert!(human_stdout.contains("unacked (EXPIRED)"));
    assert!(human_stdout.contains("1h 5m"));
    assert!(human_stdout.contains("4m 18s"));
    assert!(human_stdout.contains("12s"));
    assert!(human_stdout.contains("listening"));
    assert!(human_stdout.contains("idle"));
    assert!(human_stdout.contains("stale"));

    // 10. Verify `--waiting-only`, `--window-seconds`, and `--limit` via CLI.
    let cli_waiting_out = TokioCommand::new(bin_path())
        .args([
            "activity",
            "--host",
            "127.0.0.1",
            "--port",
            &port,
            "--waiting-only",
        ])
        .output()
        .await
        .unwrap();
    assert!(cli_waiting_out.status.success());
    let waiting_stdout = String::from_utf8(cli_waiting_out.stdout).unwrap();
    assert!(!waiting_stdout.contains("Active conversations"));
    assert!(waiting_stdout.contains("Waiting requests (4, 1 ack expired)"));

    let cli_limited_out = TokioCommand::new(bin_path())
        .args([
            "activity",
            "--host",
            "127.0.0.1",
            "--port",
            &port,
            "--window-seconds",
            "60",
            "--limit",
            "2",
            "--json",
        ])
        .output()
        .await
        .unwrap();
    assert!(cli_limited_out.status.success());
    let limited_snap: ActivitySnapshot = serde_json::from_slice(&cli_limited_out.stdout).unwrap();
    assert_eq!(limited_snap.window_seconds, 60);
    assert_eq!(limited_snap.conversations.len(), 2);
    assert_eq!(limited_snap.waiting_requests.len(), 2);
    assert_eq!(limited_snap.waiting_requests[0].message_id, m_expired.id);
    assert_eq!(limited_snap.waiting_requests[1].message_id, m_started.id);

    // Tear down cleanly.
    let _ = http
        .cancel_waiters(&agentelegraph::protocol::http::CancelTarget::All)
        .await;
    let _ = tokio::time::timeout(Duration::from_secs(2), ops_waiter).await;
    server.stop().await;
}
