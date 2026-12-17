#[allow(unused_imports)]
use std::collections::BTreeMap;
#[allow(unused_imports)]
use std::path::Path;
#[allow(unused_imports)]
use std::time::Duration;

#[allow(unused_imports)]
use futures_util::StreamExt;
#[allow(unused_imports)]
use reqwest::Client;
#[allow(unused_imports)]
use serde_json::{Value, json};
#[allow(unused_imports)]
use tempfile::tempdir;
#[allow(unused_imports)]
use tokio::net::TcpListener;
#[allow(unused_imports)]
use tokio::sync::oneshot;

#[allow(unused_imports)]
use agentelegraph::broker::BrokerService;
#[allow(unused_imports)]
use agentelegraph::client::mcp::{McpHttpClient as SharedMcpHttpClient, parse_mcp_envelope};
#[allow(unused_imports)]
use agentelegraph::config::{FlagOverrides, load_config};
#[allow(unused_imports)]
use agentelegraph::server::{DEFAULT_SSE_KEEP_ALIVE, serve_with_sse_keep_alive};
#[allow(unused_imports)]
use agentelegraph::storage::sqlite::SqliteStore;

use crate::support::{McpHttpClient, TestServer};

#[tokio::test]
async fn e2e_expired_session_reclaim_rotates_secret_while_live_and_active_listeners_stay_protected()
{
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("reclaim-e2e.sqlite3");
    let server = TestServer::start(&db_path).await;

    let mut owner = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let mut challenger = McpHttpClient::connect(&server.base_url, "codex").await;
    let mut claude = McpHttpClient::connect(&server.base_url, "claude-code").await;

    // 1. Register a live session and verify duplicate registration without secret is rejected.
    let reg = owner
        .call_tool(
            "register",
            json!({
                "session_id": "shared-name",
                "vendor": "antigravity",
                "workspace": "/repo/old",
                "description": "original owner",
                "supports_claude_channel": false
            }),
        )
        .await;
    assert_eq!(reg["created"], true);
    let old_secret = reg["session_secret"].as_str().unwrap().to_owned();

    let live_dup = challenger
        .call_tool_raw(
            "register",
            json!({
                "session_id": "shared-name",
                "vendor": "codex",
                "workspace": "/repo/new",
                "supports_claude_channel": false
            }),
        )
        .await;
    assert_eq!(
        live_dup["isError"], true,
        "live session must reject duplicate registration without secret"
    );

    // Register a Claude channel subscriber and enqueue a pending message for shared-name.
    let claude_reg = claude
        .call_tool(
            "register",
            json!({
                "session_id": "claude-channel-peer",
                "vendor": "claude-code",
                "workspace": "/repo/claude",
                "supports_claude_channel": true
            }),
        )
        .await;
    assert_eq!(claude_reg["created"], true);

    claude
        .call_tool(
            "send_message",
            json!({
                "to_session": "shared-name",
                "body": "queued before expiry"
            }),
        )
        .await;

    // 2. Backdate claude-channel-peer past TTL in SQLite: active ChannelRegistry subscriber must still block reclaim.
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "UPDATE sessions SET last_seen_at_ms = 1000 WHERE session_id = 'claude-channel-peer'",
            [],
        )
        .unwrap();
    }
    let channel_protected = challenger
        .call_tool_raw(
            "register",
            json!({
                "session_id": "claude-channel-peer",
                "vendor": "codex",
                "workspace": "/repo/hijack",
                "supports_claude_channel": false
            }),
        )
        .await;
    assert_eq!(
        channel_protected["isError"], true,
        "session with active Claude channel subscriber must reject duplicate registration even if last_seen_at is old"
    );

    // 3. Backdate shared-name past TTL with no active waiter/subscriber: challenger cleanly reclaims it.
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "UPDATE sessions SET last_seen_at_ms = 1000 WHERE session_id = 'shared-name'",
            [],
        )
        .unwrap();
    }

    let reclaimed = challenger
        .call_tool(
            "register",
            json!({
                "session_id": "shared-name",
                "vendor": "codex",
                "workspace": "/repo/new",
                "description": "reclaimed owner",
                "supports_claude_channel": false,
                "mode": "on-demand"
            }),
        )
        .await;
    assert_eq!(reclaimed["created"], true);
    let new_secret = reclaimed["session_secret"].as_str().unwrap().to_owned();
    assert_ne!(new_secret, old_secret);
    assert_eq!(reclaimed["session"]["vendor"], "codex");
    assert_eq!(reclaimed["session"]["workspace"], "/repo/new");
    assert_eq!(reclaimed["session"]["description"], "reclaimed owner");
    assert_eq!(reclaimed["mode"], "on-demand");
    assert_eq!(reclaimed["unread_count"], 1);

    // 4. Old secret is rejected from a fresh unbound connection after reclaim.
    let mut stale_client = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let old_secret_rejected = stale_client
        .call_tool_raw(
            "register",
            json!({
                "session_id": "shared-name",
                "vendor": "antigravity",
                "workspace": "/repo/old",
                "session_secret": old_secret
            }),
        )
        .await;
    assert_eq!(
        old_secret_rejected["isError"], true,
        "dead session's old secret must be rejected after reclaim"
    );

    // 5. Historical pending message remains drainable by the reclaimed session.
    let inbox = challenger
        .call_tool("wait_for_message", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(inbox["messages"].as_array().unwrap().len(), 1);
    assert!(
        inbox["rendered"]
            .as_str()
            .unwrap()
            .contains("queued before expiry")
    );

    server.stop().await;
}

#[tokio::test]
async fn healthz_tracks_monotonic_mcp_tools_listed_count() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("broker.db");
    let server = TestServer::start(&db_path).await;
    let http = Client::new();

    let health_0: Value = http
        .get(format!("{}/healthz", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health_0["status"], "ok");
    assert_eq!(health_0["mcp_tools_listed_count"], 0);

    // Connecting (initialize + notifications/initialized) alone does not increment tools/list.
    let mut client_a = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let health_after_init: Value = http
        .get(format!("{}/healthz", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health_after_init["mcp_tools_listed_count"], 0);

    // Calling tools/list increments the counter monotonically across clients.
    let tools_a = client_a.list_tools().await;
    assert_eq!(tools_a["tools"].as_array().unwrap().len(), 5);

    let health_1: Value = http
        .get(format!("{}/healthz", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health_1["mcp_tools_listed_count"], 1);

    let mut client_b = McpHttpClient::connect(&server.base_url, "claude-code").await;
    let _ = client_b.list_tools().await;

    let health_2: Value = http
        .get(format!("{}/healthz", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health_2["mcp_tools_listed_count"], 2);

    server.stop().await;
}

#[tokio::test]
async fn e2e_rejects_nix_store_workspace_in_register_and_wait_for_message_auto_register() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("nix-store-workspace.sqlite3");
    let server = TestServer::start(&db_path).await;

    let mut client = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let nix_skill_path =
        "/nix/store/0rbrzkk8lk9cggzbv9vprqz2c5gxip4a-claude-skill-demo-0.1.0/share/claude-skills";

    // 1. `register` rejects `/nix/store` and `/nix/store/...` paths with an actionable error.
    for bad_workspace in ["/nix/store", nix_skill_path] {
        let reg_err = client
            .call_tool_raw(
                "register",
                json!({
                    "session_id": "bad-register",
                    "vendor": "antigravity",
                    "workspace": bad_workspace
                }),
            )
            .await;
        assert_eq!(reg_err["isError"], true);
        let err_text = reg_err["content"][0]["text"].as_str().unwrap();
        assert!(
            err_text.contains("repository checkout root directory")
                && err_text.contains("/nix/store")
                && err_text.contains(bad_workspace),
            "unexpected register error for {bad_workspace:?}: {err_text}"
        );
    }

    // 2. `wait_for_message` auto-register rejects `/nix/store/...` (including surrounding whitespace).
    let wait_err = client
        .call_tool_raw(
            "wait_for_message",
            json!({
                "session_id": "bad-auto-register",
                "vendor": "antigravity",
                "workspace": format!("  {nix_skill_path}  "),
                "timeout_seconds": 0
            }),
        )
        .await;
    assert_eq!(wait_err["isError"], true);
    let wait_err_text = wait_err["content"][0]["text"].as_str().unwrap();
    assert!(
        wait_err_text.contains("repository checkout root directory")
            && wait_err_text.contains("/nix/store")
            && wait_err_text.contains(nix_skill_path),
        "unexpected wait_for_message error: {wait_err_text}"
    );

    // 3. Neither rejected attempt registered a session.
    let listed = client.call_tool("list_sessions", json!({})).await;
    assert!(listed["sessions"].as_array().unwrap().is_empty());

    // 4. Passing a real checkout path containing `nix` elsewhere succeeds via auto-register.
    let ok = client
        .call_tool(
            "wait_for_message",
            json!({
                "session_id": "good-auto-register",
                "vendor": "antigravity",
                "workspace": "/repo/nix-skills",
                "timeout_seconds": 0
            }),
        )
        .await;
    assert_eq!(ok["timed_out"], true);

    let listed_after = client.call_tool("list_sessions", json!({})).await;
    let sessions = listed_after["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["session_id"], "good-auto-register");
    assert_eq!(sessions[0]["workspace"], "/repo/nix-skills");

    server.stop().await;
}

#[tokio::test]
async fn e2e_wait_for_message_auto_register_binds_connection_immediately_while_parked() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("autoregister-bind-while-parked.sqlite3");
    let server = TestServer::start(&db_path).await;

    // 1. Register a recipient peer on a separate MCP connection.
    let mut recipient = McpHttpClient::connect(&server.base_url, "codex").await;
    recipient
        .call_tool(
            "register",
            json!({
                "session_id": "recipient-peer",
                "vendor": "codex",
                "workspace": "/repo/recipient",
                "supports_claude_channel": false
            }),
        )
        .await;

    // 2. Open a fresh UNBOUND MCP connection and park `wait_for_message(timeout_seconds: -1)`
    //    with auto-register fields (`session_id`, `vendor`, `workspace`).
    let mut agy = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let wait_req_id = agy.next_request_id();
    let agy_wait = agy.clone();

    let parked_wait = tokio::spawn(async move {
        let resp = agy_wait
            .post_tool_call_stream(
                wait_req_id,
                "wait_for_message",
                json!({
                    "session_id": "agy-parked-auto",
                    "vendor": "antigravity",
                    "workspace": "/repo/agy-parked",
                    "timeout_seconds": -1
                }),
            )
            .await;
        let body = resp.text().await.unwrap();
        parse_mcp_envelope(&body).unwrap()
    });

    // Wait briefly until `agy-parked-auto` appears in `list_sessions` (proving auto-register
    // completed and the waiter is now parked).
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let listed = recipient.call_tool("list_sessions", json!({})).await;
        let found = listed["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["session_id"] == "agy-parked-auto");
        if found {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for agy-parked-auto to auto-register"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        !parked_wait.is_finished(),
        "wait_for_message(timeout_seconds: -1) must still be parked"
    );

    // 3. While `wait_for_message` is STILL parked, send a message on the SAME MCP connection
    //    without passing `from_session` or `session_secret`. This must succeed immediately
    //    (previously failed with `MCP connection is not bound to a session`).
    let sent = agy
        .call_tool(
            "send_message",
            json!({
                "to_session": "recipient-peer",
                "thread_id": "Bound while parked",
                "body": "Hello from a parked auto-registered connection."
            }),
        )
        .await;
    assert_eq!(sent["message"]["from_session"], "agy-parked-auto");
    assert_eq!(sent["message"]["to_session"], "recipient-peer");

    // 4. Recipient receives the message and replies, waking the parked `wait_for_message`.
    let drained = recipient
        .call_tool("wait_for_message", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(drained["messages"].as_array().unwrap().len(), 1);
    assert_eq!(drained["messages"][0]["from_session"], "agy-parked-auto");

    recipient
        .call_tool(
            "send_message",
            json!({
                "to_session": "agy-parked-auto",
                "body": "Ack!"
            }),
        )
        .await;

    let wait_envelope = tokio::time::timeout(Duration::from_secs(3), parked_wait)
        .await
        .expect("parked wait_for_message must wake on reply")
        .unwrap();
    let wait_text = wait_envelope["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    let wait_payload: Value = serde_json::from_str(wait_text).unwrap();
    assert_eq!(wait_payload["messages"].as_array().unwrap().len(), 1);
    assert_eq!(wait_payload["echo_rendered"], false);
    assert_eq!(wait_payload["messages"][0]["body"], "Ack!");
    assert!(
        wait_payload["session_secret"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "auto-register wait_for_message must still return session_secret"
    );

    server.stop().await;
}

#[tokio::test]
async fn bound_mcp_connection_rebinds_on_secret_verified_wait_for_message_rename() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("rebind.sqlite3");
    let server = TestServer::start(&db_path).await;

    let mut alpha = McpHttpClient::connect(&server.base_url, "antigravity").await;
    alpha
        .call_tool(
            "register",
            json!({
                "session_id": "peer-alpha",
                "vendor": "antigravity",
                "workspace": "/repo/alpha",
                "mode": "listen"
            }),
        )
        .await;

    // Beta initially binds to `work-beta`.
    let mut beta = McpHttpClient::connect(&server.base_url, "antigravity").await;
    beta.call_tool(
        "register",
        json!({
            "session_id": "work-beta",
            "vendor": "antigravity",
            "workspace": "/repo/beta",
            "mode": "listen"
        }),
    )
    .await;

    // Hook pre-registers the renamed session `opt-beta` over loopback HTTP.
    let http = reqwest::Client::new();
    let pre_reg: Value = http
        .post(format!("{}/sessions/register", server.base_url))
        .json(&json!({
            "session_id": "opt-beta",
            "vendor": "antigravity",
            "workspace": "/repo/beta",
            "mode": "listen"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let opt_beta_secret = pre_reg["session_secret"].as_str().unwrap().to_owned();

    // Beta skips `register` and switches via `wait_for_message` with `opt-beta`'s valid secret.
    let switched_wait = beta
        .call_tool(
            "wait_for_message",
            json!({
                "session_id": "opt-beta",
                "session_secret": opt_beta_secret,
                "vendor": "antigravity",
                "workspace": "/repo/beta",
                "mode": "listen",
                "timeout_seconds": 0
            }),
        )
        .await;
    assert_eq!(switched_wait["timed_out"], true);

    // Subsequent `send_message` without `from_session` MUST default to `opt-beta` (not `work-beta`).
    let default_from = beta
        .call_tool(
            "send_message",
            json!({
                "to_session": "peer-alpha",
                "body": "reply after rename"
            }),
        )
        .await;
    assert_eq!(default_from["message"]["from_session"], "opt-beta");

    // Explicit `from_session: "opt-beta"` without `session_secret` also succeeds on the rebound connection.
    let explicit_from = beta
        .call_tool(
            "send_message",
            json!({
                "from_session": "opt-beta",
                "to_session": "peer-alpha",
                "body": "explicit reply after rename"
            }),
        )
        .await;
    assert_eq!(explicit_from["message"]["from_session"], "opt-beta");

    // Calling `send_message` as the old `work-beta` without `work-beta`'s secret is rejected.
    let old_from_raw = beta
        .call_tool_raw(
            "send_message",
            json!({
                "from_session": "work-beta",
                "to_session": "peer-alpha",
                "body": "stale sender"
            }),
        )
        .await;
    assert_eq!(old_from_raw["isError"], true);

    server.stop().await;
}
