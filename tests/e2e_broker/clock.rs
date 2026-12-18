use std::sync::Arc;

use serde_json::json;
use tempfile::tempdir;

use agentelegraph::broker::ManualClock;
use agentelegraph::config::SessionsConfig;
use agentelegraph::server::DEFAULT_SSE_KEEP_ALIVE;

use crate::support::{McpHttpClient, TestServer};

#[tokio::test]
async fn e2e_broker_start_with_clock_stamps_deterministic_timestamps() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("manual-clock.sqlite3");
    let t0 = 1_700_000_000_000_i64;
    let clock = ManualClock::from_millis(t0).unwrap();

    let server = TestServer::start_with_clock(&db_path, Arc::new(clock.clone())).await;

    let mut sender = McpHttpClient::connect(&server.base_url, "clock-sender").await;
    let sender_reg = sender
        .call_tool(
            "register",
            json!({
                "session_id": "clock-sender",
                "vendor": "codex",
                "workspace": "/repo/clock"
            }),
        )
        .await;
    assert_eq!(sender_reg["session"]["registered_at"], t0);
    assert_eq!(sender_reg["session"]["last_seen_at"], t0);

    let mut receiver = McpHttpClient::connect(&server.base_url, "clock-receiver").await;
    let receiver_reg = receiver
        .call_tool(
            "register",
            json!({
                "session_id": "clock-receiver",
                "vendor": "codex",
                "workspace": "/repo/clock"
            }),
        )
        .await;
    assert_eq!(receiver_reg["session"]["registered_at"], t0);

    clock.advance_ms(2_500);
    let sent = sender
        .call_tool(
            "send_message",
            json!({
                "to_session": "clock-receiver",
                "thread_id": "deterministic",
                "body": "hello on manual clock"
            }),
        )
        .await;
    assert_eq!(sent["message"]["created_at"], t0 + 2_500);

    clock.advance_ms(1_000);
    let drained = receiver
        .call_tool("wait_for_message", json!({ "timeout_seconds": 0 }))
        .await;
    let messages = drained["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["created_at"], t0 + 2_500);
    assert_eq!(messages[0]["state"], "delivered");
    assert_eq!(messages[0]["delivered_at"], t0 + 3_500);

    server.stop().await;
}

#[tokio::test]
async fn e2e_broker_start_with_broker_options_drives_ttl_expiry_and_reclaim_without_sleep() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("broker-options-ttl.sqlite3");
    let t0 = 1_700_000_000_000_i64;
    let clock = ManualClock::from_millis(t0).unwrap();

    let options = TestServer::default_broker_options()
        .with_sessions_config(SessionsConfig {
            ttl_seconds: 30,
            max_wait_seconds: 0,
            identities: std::collections::BTreeMap::new(),
        })
        .with_clock(Arc::new(clock.clone()));
    let server =
        TestServer::start_with_broker_options(&db_path, Some(DEFAULT_SSE_KEEP_ALIVE), options)
            .await;

    let mut original = McpHttpClient::connect(&server.base_url, "ttl-owner").await;
    let first_reg = original
        .call_tool(
            "register",
            json!({
                "session_id": "ephemeral-peer",
                "vendor": "codex",
                "workspace": "/repo/old"
            }),
        )
        .await;
    let old_secret = first_reg["session_secret"].as_str().unwrap().to_owned();

    let mut observer = McpHttpClient::connect(&server.base_url, "ttl-observer").await;

    // At exact TTL boundary (t0 + 30s), the session is still listed.
    clock.advance_secs(30);
    let at_boundary = observer.call_tool("list_sessions", json!({})).await;
    assert_eq!(at_boundary["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(at_boundary["sessions"][0]["session_id"], "ephemeral-peer");

    // Advancing 1ms past TTL expires the session immediately with zero wall-clock sleep.
    clock.advance_ms(1);
    let past_ttl = observer.call_tool("list_sessions", json!({})).await;
    assert!(past_ttl["sessions"].as_array().unwrap().is_empty());

    // A fresh unbound client can now reclaim the expired session and rotate its secret.
    let reclaimed = observer
        .call_tool(
            "register",
            json!({
                "session_id": "ephemeral-peer",
                "vendor": "antigravity",
                "workspace": "/repo/new"
            }),
        )
        .await;
    assert_eq!(reclaimed["created"], true);
    assert_ne!(reclaimed["session_secret"].as_str().unwrap(), old_secret);
    assert_eq!(reclaimed["session"]["registered_at"], t0 + 30_001);
    assert_eq!(reclaimed["session"]["workspace"], "/repo/new");

    server.stop().await;
}
