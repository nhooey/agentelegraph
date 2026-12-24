#[allow(unused_imports)]
use std::collections::BTreeMap;
#[allow(unused_imports)]
use std::path::Path;
#[allow(unused_imports)]
use std::sync::Arc;
#[allow(unused_imports)]
use std::time::Duration;

#[allow(unused_imports)]
use futures_util::StreamExt;
#[allow(unused_imports)]
use serde_json::{Value, json};
#[allow(unused_imports)]
use tempfile::tempdir;
#[allow(unused_imports)]
use tokio::net::TcpListener;
#[allow(unused_imports)]
use tokio::sync::oneshot;

#[allow(unused_imports)]
use agentelegraph::broker::{
    BrokerOptions, BrokerService, ManualClock, resolve_static_identities_with,
};
#[allow(unused_imports)]
use agentelegraph::client::mcp::{McpHttpClient as SharedMcpHttpClient, parse_mcp_envelope};
#[allow(unused_imports)]
use agentelegraph::config::{FlagOverrides, load_config};
#[allow(unused_imports)]
use agentelegraph::server::{DEFAULT_SSE_KEEP_ALIVE, serve_with_sse_keep_alive};
#[allow(unused_imports)]
use agentelegraph::storage::sqlite::SqliteStore;

use super::support::{McpHttpClient, TestServer, localhost_http_client};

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
            "send",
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
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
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
    let server = TestServer::start_in_memory().await;
    let http = localhost_http_client();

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
    assert_eq!(tools_a["tools"].as_array().unwrap().len(), 6);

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
    let server = TestServer::start_in_memory().await;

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
            "wait",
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
    let listed = client.call_tool("query", json!({})).await;
    assert!(listed["items"].as_array().unwrap().is_empty());

    // 4. Passing a real checkout path containing `nix` elsewhere succeeds via auto-register.
    let ok = client
        .call_tool(
            "wait",
            json!({
                "session_id": "good-auto-register",
                "vendor": "antigravity",
                "workspace": "/repo/nix-skills",
                "timeout_seconds": 0
            }),
        )
        .await;
    assert_eq!(ok["timed_out"], true);

    let listed_after = client.call_tool("query", json!({})).await;
    let sessions = listed_after["items"].as_array().unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["session_id"], "good-auto-register");
    assert_eq!(sessions[0]["workspace"], "/repo/nix-skills");

    server.stop().await;
}

#[tokio::test]
async fn e2e_wait_for_message_auto_register_binds_connection_immediately_while_parked() {
    let server = TestServer::start_in_memory().await;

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
                "wait",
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
        let listed = recipient.call_tool("query", json!({})).await;
        let found = listed["items"]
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
            "send",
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
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(drained["messages"].as_array().unwrap().len(), 1);
    assert_eq!(drained["messages"][0]["from_session"], "agy-parked-auto");

    recipient
        .call_tool(
            "send",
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
    let server = TestServer::start_in_memory().await;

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
    let http = localhost_http_client();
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
            "wait",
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
            "send",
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
            "send",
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
            "send",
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

#[tokio::test]
async fn e2e_permanent_bot_identity_switches_vendors_without_ttl_wait_and_blocks_hijack_past_ttl() {
    let dir = tempdir().unwrap();
    let agnes_secret_path = dir.path().join("agnes.secret");
    agentelegraph::util::fs::write_owner_only_atomic(&agnes_secret_path, b"agnes-test-token\n")
        .unwrap();

    let hank_secret = "hank-test-token";
    let agnes_secret = "agnes-test-token";
    let config_yaml = format!(
        r#"
sessions:
  ttl_seconds: 30
  identities:
    hank:
      secret_env: HANK_BROKER_SECRET
      description: "Permanent Hank"
    agnes:
      secret_file: {:?}
      description: "Permanent Agnes"
"#,
        agnes_secret_path.display().to_string()
    );
    let effective = load_config(
        Some((Path::new("identities.yaml"), &config_yaml)),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();
    let env_map = BTreeMap::from([("HANK_BROKER_SECRET".to_owned(), hank_secret.to_owned())]);
    let resolved_identities = resolve_static_identities_with(
        &effective.config.sessions.identities,
        None,
        |var| env_map.get(var).cloned(),
        |path| std::fs::read_to_string(path),
    )
    .unwrap();

    let clock = ManualClock::from_millis(1_700_000_000_000).unwrap();
    let broker_options = BrokerOptions::new(effective.config.sessions, effective.config.display)
        .with_clock(Arc::new(clock.clone()))
        .with_timing_dir(None)
        .with_static_identities(resolved_identities);
    let server = TestServer::start_in_memory_with_broker_options(
        Some(DEFAULT_SSE_KEEP_ALIVE),
        broker_options,
    )
    .await;

    let http = localhost_http_client();

    // 1. Even before first registration, missing secret -> 409 Conflict and wrong secret -> 403 Forbidden.
    let missing_first = http
        .post(format!("{}/sessions/register", server.base_url))
        .json(&json!({
            "session_id": "hank",
            "vendor": "claude-code",
            "workspace": "/repo/claude"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_first.status(), reqwest::StatusCode::CONFLICT);

    let wrong_first = http
        .post(format!("{}/sessions/register", server.base_url))
        .json(&json!({
            "session_id": "hank",
            "vendor": "claude-code",
            "workspace": "/repo/claude",
            "session_secret": "wrong-initial-secret"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_first.status(), reqwest::StatusCode::FORBIDDEN);

    // 2. Register "hank" on claude-code and "agnes" on antigravity using pre-provisioned secrets.
    let mut hank_claude = McpHttpClient::connect(&server.base_url, "claude-code").await;
    let hank_reg = hank_claude
        .call_tool(
            "register",
            json!({
                "session_id": "hank",
                "vendor": "claude-code",
                "workspace": "/repo/claude",
                "supports_claude_channel": false,
                "session_secret": hank_secret,
                "mode": "listen"
            }),
        )
        .await;
    assert_eq!(hank_reg["created"], true);
    assert_eq!(hank_reg["session_secret"], hank_secret);
    assert_eq!(hank_reg["session"]["vendor"], "claude-code");
    assert_eq!(hank_reg["session"]["description"], "Permanent Hank");

    let mut agnes = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let agnes_reg = agnes
        .call_tool(
            "register",
            json!({
                "session_id": "agnes",
                "vendor": "antigravity",
                "workspace": "/repo/agnes",
                "supports_claude_channel": false,
                "session_secret": agnes_secret,
                "mode": "listen"
            }),
        )
        .await;
    assert_eq!(agnes_reg["created"], true);
    assert_eq!(agnes_reg["session_secret"], agnes_secret);
    assert_eq!(agnes_reg["session"]["description"], "Permanent Agnes");

    // 3. Exchange messages between hank (claude-code) and agnes.
    hank_claude
        .call_tool(
            "send",
            json!({
                "to_session": "agnes",
                "thread_id": "status",
                "body": "Hello Agnes from Claude"
            }),
        )
        .await;
    let agnes_inbox = agnes
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(agnes_inbox["messages"].as_array().unwrap().len(), 1);
    assert_eq!(agnes_inbox["messages"][0]["from_session"], "hank");
    assert_eq!(
        agnes_inbox["messages"][0]["body"],
        "Hello Agnes from Claude"
    );

    // 4. Park a blocking waiter on hank (claude-code), then verify unauthorized attempts fail
    //    without disturbing the parked waiter.
    let wait_req_id = hank_claude.next_request_id();
    let hank_wait_client = hank_claude.clone();
    let parked_claude_wait = tokio::spawn(async move {
        let resp = hank_wait_client
            .post_tool_call_stream(wait_req_id, "wait", json!({ "timeout_seconds": -1 }))
            .await;
        let body = resp.text().await.unwrap();
        parse_mcp_envelope(&body).unwrap()
    });
    agnes
        .wait_for_session_status("hank", "listening", true)
        .await;

    let live_unauth_missing = http
        .post(format!("{}/sessions/register", server.base_url))
        .json(&json!({
            "session_id": "hank",
            "vendor": "codex",
            "workspace": "/repo/hijack"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(live_unauth_missing.status(), reqwest::StatusCode::CONFLICT);

    let live_unauth_wrong = http
        .post(format!("{}/sessions/register", server.base_url))
        .json(&json!({
            "session_id": "hank",
            "vendor": "codex",
            "workspace": "/repo/hijack",
            "session_secret": "wrong-live-secret"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(live_unauth_wrong.status(), reqwest::StatusCode::FORBIDDEN);
    assert!(
        !parked_claude_wait.is_finished(),
        "unauthorized takeover attempts must not cancel Claude's parked waiter"
    );

    // 5. Switch hank to codex with zero TTL wait: supersedes Claude's parked waiter immediately.
    let mut hank_codex = McpHttpClient::connect(&server.base_url, "codex").await;
    let codex_reg = hank_codex
        .call_tool(
            "register",
            json!({
                "session_id": "hank",
                "vendor": "codex",
                "workspace": "/repo/codex",
                "supports_claude_channel": false,
                "session_secret": hank_secret,
                "mode": "on-demand"
            }),
        )
        .await;
    assert_eq!(codex_reg["created"], false);
    assert_eq!(codex_reg["session_secret"], hank_secret);
    assert_eq!(codex_reg["session"]["vendor"], "codex");
    assert_eq!(codex_reg["session"]["workspace"], "/repo/codex");
    assert_eq!(codex_reg["mode"], "on-demand");

    let claude_wait_envelope = tokio::time::timeout(Duration::from_secs(3), parked_claude_wait)
        .await
        .expect("Claude's parked waiter must be cancelled immediately on Codex takeover")
        .unwrap();
    let claude_wait_payload: Value = serde_json::from_str(
        claude_wait_envelope["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(claude_wait_payload["cancelled"], true);

    // 6. Agnes queues a message for hank; hank switches vendors again with zero TTL wait
    //    and inherits the pending message intact.
    agnes
        .call_tool(
            "send",
            json!({
                "to_session": "hank",
                "thread_id": "handoff",
                "body": "Queued across vendor switch"
            }),
        )
        .await;

    let mut hank_opencode = McpHttpClient::connect(&server.base_url, "opencode").await;
    let opencode_reg = hank_opencode
        .call_tool(
            "register",
            json!({
                "session_id": "hank",
                "vendor": "opencode",
                "workspace": "/repo/opencode",
                "supports_claude_channel": false,
                "session_secret": hank_secret,
                "mode": "listen"
            }),
        )
        .await;
    assert_eq!(opencode_reg["created"], false);
    assert_eq!(opencode_reg["session"]["vendor"], "opencode");
    assert_eq!(opencode_reg["unread_count"], 1);

    let inherited = hank_opencode
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(inherited["messages"].as_array().unwrap().len(), 1);
    assert_eq!(inherited["messages"][0]["from_session"], "agnes");
    assert_eq!(inherited["messages"][0]["thread_id"], "handoff");
    assert_eq!(
        inherited["messages"][0]["body"],
        "Queued across vendor switch"
    );

    // 7. Advance ManualClock past TTL expiry AND trigger clean exit: unauthorized takeover
    //    MUST STILL fail (409 Conflict when omitted, 403 Forbidden when wrong), while
    //    authorized re-registration succeeds.
    assert!(hank_opencode.delete_session().await.is_success());
    clock.advance_ms(30_001);

    let past_ttl_missing = http
        .post(format!("{}/sessions/register", server.base_url))
        .json(&json!({
            "session_id": "hank",
            "vendor": "codex",
            "workspace": "/repo/hijack"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(past_ttl_missing.status(), reqwest::StatusCode::CONFLICT);

    let past_ttl_wrong = http
        .post(format!("{}/sessions/register", server.base_url))
        .json(&json!({
            "session_id": "hank",
            "vendor": "codex",
            "workspace": "/repo/hijack",
            "session_secret": "wrong-past-ttl-secret"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(past_ttl_wrong.status(), reqwest::StatusCode::FORBIDDEN);

    let mut hank_returned = McpHttpClient::connect(&server.base_url, "claude-code").await;
    let unauth_mcp = hank_returned
        .call_tool_raw(
            "register",
            json!({
                "session_id": "hank",
                "vendor": "claude-code",
                "workspace": "/repo/hijack"
            }),
        )
        .await;
    assert_eq!(unauth_mcp["isError"], true);

    let returned_reg = hank_returned
        .call_tool(
            "register",
            json!({
                "session_id": "hank",
                "vendor": "claude-code",
                "workspace": "/repo/claude-return",
                "supports_claude_channel": false,
                "session_secret": hank_secret,
                "mode": "listen"
            }),
        )
        .await;
    assert_eq!(returned_reg["created"], false);
    assert_eq!(returned_reg["session_secret"], hank_secret);
    assert_eq!(returned_reg["session"]["vendor"], "claude-code");
    assert_eq!(returned_reg["session"]["workspace"], "/repo/claude-return");

    server.stop().await;
}

#[tokio::test]
async fn e2e_register_query_and_send_filter_by_conversation_id_and_metadata() {
    let server = TestServer::start_in_memory().await;

    let mut worker_a = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let mut worker_b = McpHttpClient::connect(&server.base_url, "codex").await;
    let mut coord = McpHttpClient::connect(&server.base_url, "claude-code").await;

    let reg_a = worker_a
        .call_tool(
            "register",
            json!({
                "session_id": "worker-a",
                "vendor": "antigravity",
                "workspace": "/repo/a",
                "conversation_id": "conv-e2e-alpha",
                "metadata": { "pane": "surface-1" }
            }),
        )
        .await;
    assert_eq!(reg_a["session"]["conversation_id"], "conv-e2e-alpha");
    assert_eq!(reg_a["session"]["metadata"], json!({ "pane": "surface-1" }));

    let reg_b = worker_b
        .call_tool(
            "register",
            json!({
                "session_id": "worker-b",
                "vendor": "codex",
                "workspace": "/repo/b"
            }),
        )
        .await;
    assert!(reg_b["session"].get("conversation_id").is_none());
    assert!(reg_b["session"].get("metadata").is_none());

    coord
        .call_tool(
            "register",
            json!({
                "session_id": "coord",
                "vendor": "claude-code",
                "workspace": "/repo/coord",
                "conversation_id": "conv-e2e-coord"
            }),
        )
        .await;

    // MCP `query` filters by `conversation_id` glob and projects metadata.
    let queried = coord
        .call_tool(
            "query",
            json!({
                "view": "sessions",
                "conversation_id": "conv-e2e-al*"
            }),
        )
        .await;
    let items = queried["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["session_id"], "worker-a");
    assert_eq!(items[0]["conversation_id"], "conv-e2e-alpha");
    assert_eq!(items[0]["metadata"], json!({ "pane": "surface-1" }));

    // MCP `send` with `to_filter.conversation_id` delivers only to worker-a.
    let sent = coord
        .call_tool(
            "send",
            json!({
                "to_filter": { "conversation_id": "conv-e2e-alpha" },
                "max_recipients": 1,
                "body": "ping by conversation"
            }),
        )
        .await;
    assert_eq!(sent["matched_sessions"], json!(["worker-a"]));

    let drained_a = worker_a
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(drained_a["messages"].as_array().unwrap().len(), 1);
    let drained_b = worker_b
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    assert!(drained_b["messages"].as_array().unwrap().is_empty());

    // HTTP `POST /sessions/register` rejects invalid metadata with 400 and preserves omitted fields on reconnect.
    let http = localhost_http_client();
    let bad_http = http
        .post(format!("{}/sessions/register", server.base_url))
        .json(&json!({
            "session_id": "bad-http",
            "vendor": "codex",
            "workspace": "/repo",
            "conversation_id": "bad\tid"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_http.status(), reqwest::StatusCode::BAD_REQUEST);

    server.stop().await;
}

fn resolve_antigravity_transcript_path(
    app_data_dir: &Path,
    conversation_id: &str,
) -> std::path::PathBuf {
    app_data_dir
        .join("brain")
        .join(conversation_id)
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl")
}

fn coordinator_join_key(peer: &Value) -> String {
    if let Some(conv_id) = peer
        .get("conversation_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return conv_id.to_owned();
    }
    let workspace = peer.get("workspace").and_then(Value::as_str).unwrap_or("");
    let session_id = peer.get("session_id").and_then(Value::as_str).unwrap_or("");
    format!("{workspace}:{session_id}")
}

#[tokio::test]
async fn e2e_antigravity_hook_injection_and_coordinator_transcript_correlation() {
    use agentelegraph::core::env::{ENV_CMUX_SURFACE_ID, ENV_CMUX_WORKSPACE_ID, ENV_TMUX_PANE};
    use agentelegraph::hooks::HookDecision;
    use agentelegraph::hooks::antigravity::{
        AntigravityPreRegisterContext, evaluate_pre_register_with_context,
    };
    use agentelegraph::launch::collect_mux_pane_metadata_with;
    use agentelegraph::util::fs::write_atomic;

    // 1. Prepare a hermetic app-data directory with an Antigravity transcript JSONL file
    //    and a Claude transcript file (zero hardcoded user home paths).
    let app_data_root = tempdir().unwrap();
    let agy_conv_id = "conv-agy-worker-9f31";
    let expected_agy_transcript =
        resolve_antigravity_transcript_path(app_data_root.path(), agy_conv_id);
    std::fs::create_dir_all(expected_agy_transcript.parent().unwrap()).unwrap();
    write_atomic(
        &expected_agy_transcript,
        b"{\"role\":\"assistant\",\"summary\":\"worker completed build\"}\n",
    )
    .unwrap();

    let claude_transcript = app_data_root.path().join("claude-worker.jsonl");
    write_atomic(&claude_transcript, b"{\"type\":\"summary\"}\n").unwrap();

    // 2. Collect safe multiplexer pane metadata while verifying secrets and sockets are excluded.
    let worker_env = BTreeMap::from([
        (ENV_CMUX_SURFACE_ID, "surface:42".to_owned()),
        (ENV_CMUX_WORKSPACE_ID, "ws-coord".to_owned()),
        (ENV_TMUX_PANE, "%7".to_owned()),
        ("CMUX_SOCKET_PATH", "/tmp/cmux-private.sock".to_owned()),
        ("ANTIGRAVITY_CSRF_TOKEN", "csrf-must-not-leak".to_owned()),
        (
            "AGENTELEGRAPH_SESSION_SECRET",
            "sec-must-not-leak".to_owned(),
        ),
    ]);
    let mux_metadata = collect_mux_pane_metadata_with(|key| worker_env.get(key).cloned());
    assert_eq!(
        mux_metadata,
        BTreeMap::from([
            ("cmux_pane".to_owned(), "surface:42".to_owned()),
            ("cmux_workspace".to_owned(), "ws-coord".to_owned()),
            ("tmux_pane".to_owned(), "%7".to_owned()),
        ])
    );

    // 3. Run the Antigravity PreToolUse hook with injected ANTIGRAVITY_CONVERSATION_ID and mux
    //    pane metadata on a register tool call that omits conversation_id and metadata.
    let raw_hook_payload = json!({
        "toolCall": {
            "name": "mcp_agentelegraph_broker_register",
            "args": {
                "session_id": "worker-agy",
                "vendor": "antigravity",
                "workspace": "/repo/worker-agy"
            }
        }
    })
    .to_string();
    let hook_ctx = AntigravityPreRegisterContext {
        workspace: Some("/repo/worker-agy"),
        launch_mode: Some("listen"),
        conversation_id: Some(agy_conv_id),
        metadata: mux_metadata,
    };
    let hook_outcome = evaluate_pre_register_with_context(
        &raw_hook_payload,
        None,
        None,
        None,
        &hook_ctx,
        1_700_000_000_000,
    )
    .await
    .unwrap();
    let HookDecision::AllowWithUpdatedInput(patched_register_args) = hook_outcome.decision else {
        panic!(
            "expected AllowWithUpdatedInput, got {:?}",
            hook_outcome.decision
        );
    };
    assert_eq!(patched_register_args["conversation_id"], agy_conv_id);
    assert_eq!(
        patched_register_args["metadata"],
        json!({
            "cmux_pane": "surface:42",
            "cmux_workspace": "ws-coord",
            "tmux_pane": "%7"
        })
    );

    // 4. Start the live broker, register the hook-patched Antigravity worker via POST /sessions/register,
    //    plus a Claude peer (with transcript_path) and a hookless Codex peer (without conversation_id).
    let server = TestServer::start_in_memory().await;
    let http = localhost_http_client();

    let agy_reg_resp = http
        .post(format!("{}/sessions/register", server.base_url))
        .json(&patched_register_args)
        .send()
        .await
        .unwrap();
    assert_eq!(agy_reg_resp.status(), reqwest::StatusCode::OK);
    let agy_reg_body: Value = agy_reg_resp.json().await.unwrap();
    assert_eq!(agy_reg_body["session"]["session_id"], "worker-agy");
    assert_eq!(agy_reg_body["session"]["conversation_id"], agy_conv_id);
    assert_eq!(
        agy_reg_body["session"]["metadata"]["cmux_pane"],
        "surface:42"
    );

    let mut claude_worker = McpHttpClient::connect(&server.base_url, "claude-code").await;
    claude_worker
        .call_tool(
            "register",
            json!({
                "session_id": "worker-claude",
                "vendor": "claude-code",
                "workspace": "/repo/worker-claude",
                "conversation_id": "conv-claude-7b12",
                "metadata": {
                    "transcript_path": claude_transcript.to_string_lossy().as_ref(),
                    "cmux_pane": "surface:43"
                }
            }),
        )
        .await;

    let mut hookless_codex = McpHttpClient::connect(&server.base_url, "codex").await;
    hookless_codex
        .call_tool(
            "register",
            json!({
                "session_id": "worker-codex",
                "vendor": "codex",
                "workspace": "/repo/worker-codex"
            }),
        )
        .await;

    let mut coordinator = McpHttpClient::connect(&server.base_url, "antigravity").await;
    coordinator
        .call_tool(
            "register",
            json!({
                "session_id": "coordinator",
                "vendor": "antigravity",
                "workspace": "/repo/coordinator",
                "conversation_id": "conv-agy-coord-0001"
            }),
        )
        .await;

    // 5. Coordinator discovers peers via HTTP POST /query (exact and glob conversation_id filters)
    //    and verifies conversation_id + metadata projection.
    let http_exact: Value = http
        .post(format!("{}/query", server.base_url))
        .json(&json!({
            "view": "sessions",
            "sessions": { "conversation_id": agy_conv_id }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let exact_items = http_exact["items"].as_array().unwrap();
    assert_eq!(exact_items.len(), 1);
    assert_eq!(exact_items[0]["session_id"], "worker-agy");
    assert_eq!(exact_items[0]["conversation_id"], agy_conv_id);
    assert_eq!(
        exact_items[0]["metadata"],
        json!({
            "cmux_pane": "surface:42",
            "cmux_workspace": "ws-coord",
            "tmux_pane": "%7"
        })
    );

    let http_glob: Value = http
        .post(format!("{}/query", server.base_url))
        .json(&json!({
            "view": "sessions",
            "sessions": { "conversation_id": "conv-agy-worker-*" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let glob_items = http_glob["items"].as_array().unwrap();
    assert_eq!(glob_items.len(), 1);
    assert_eq!(glob_items[0]["session_id"], "worker-agy");

    // 6. Coordinator discovers peers via MCP `query` (exact + glob) and resolves transcripts
    //    and deterministic join keys cleanly without hardcoded user home paths.
    let mcp_exact = coordinator
        .call_tool(
            "query",
            json!({
                "view": "sessions",
                "conversation_id": agy_conv_id
            }),
        )
        .await;
    let mcp_exact_items = mcp_exact["items"].as_array().unwrap();
    assert_eq!(mcp_exact_items.len(), 1);
    let agy_row = &mcp_exact_items[0];
    assert_eq!(agy_row["session_id"], "worker-agy");
    assert_eq!(agy_row["metadata"]["cmux_pane"], "surface:42");
    assert_eq!(coordinator_join_key(agy_row), agy_conv_id);

    let resolved_path = resolve_antigravity_transcript_path(
        app_data_root.path(),
        agy_row["conversation_id"].as_str().unwrap(),
    );
    assert_eq!(resolved_path, expected_agy_transcript);
    let transcript_contents = std::fs::read_to_string(&resolved_path).unwrap();
    assert!(transcript_contents.contains("worker completed build"));
    assert_eq!(
        format!(
            "conversation://{}",
            agy_row["conversation_id"].as_str().unwrap()
        ),
        "conversation://conv-agy-worker-9f31"
    );

    let mcp_glob = coordinator
        .call_tool(
            "query",
            json!({
                "view": "sessions",
                "conversation_id": "conv-agy-*"
            }),
        )
        .await;
    let mut matched_agy_ids: Vec<&str> = mcp_glob["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["session_id"].as_str().unwrap())
        .collect();
    matched_agy_ids.sort_unstable();
    assert_eq!(matched_agy_ids, vec!["coordinator", "worker-agy"]);

    let mcp_all = coordinator
        .call_tool("query", json!({ "view": "sessions" }))
        .await;
    let all_items = mcp_all["items"].as_array().unwrap();
    let claude_row = all_items
        .iter()
        .find(|row| row["session_id"] == "worker-claude")
        .unwrap();
    assert_eq!(
        claude_row["metadata"]["transcript_path"],
        claude_transcript.to_string_lossy().as_ref()
    );
    assert_eq!(coordinator_join_key(claude_row), "conv-claude-7b12");

    let codex_row = all_items
        .iter()
        .find(|row| row["session_id"] == "worker-codex")
        .unwrap();
    assert!(codex_row.get("conversation_id").is_none());
    assert!(codex_row.get("metadata").is_none());
    assert_eq!(
        coordinator_join_key(codex_row),
        "/repo/worker-codex:worker-codex"
    );

    server.stop().await;
}

#[tokio::test]
async fn e2e_superseded_mcp_session_cannot_hijack_reclaimed_or_taken_over_session() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("epoch-hijack-e2e.sqlite3");
    let hank_secret = "hank-epoch-e2e-secret";
    let config_yaml = r#"
sessions:
  ttl_seconds: 60
  identities:
    hank:
      secret_env: HANK_EPOCH_SECRET
      allow_takeover: true
"#;
    let effective = load_config(
        Some((Path::new("identities.yaml"), config_yaml)),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();
    let env_map = BTreeMap::from([("HANK_EPOCH_SECRET".to_owned(), hank_secret.to_owned())]);
    let resolved_identities = resolve_static_identities_with(
        &effective.config.sessions.identities,
        None,
        |var| env_map.get(var).cloned(),
        |path| std::fs::read_to_string(path),
    )
    .unwrap();

    let clock = ManualClock::from_millis(1_700_000_000_000).unwrap();
    let broker_options = BrokerOptions::new(effective.config.sessions, effective.config.display)
        .with_clock(Arc::new(clock.clone()))
        .with_timing_dir(None)
        .with_static_identities(resolved_identities);
    let server = TestServer::start_with_broker_options(
        &db_path,
        Some(DEFAULT_SSE_KEEP_ALIVE),
        broker_options,
    )
    .await;

    let mut bystander = McpHttpClient::connect(&server.base_url, "codex").await;
    bystander
        .call_tool(
            "register",
            json!({
                "session_id": "bystander",
                "vendor": "codex",
                "workspace": "/repo/bystander",
                "supports_claude_channel": false
            }),
        )
        .await;

    // --- Part A: Dynamic session expiration and reclamation ---
    let mut old_owner = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let old_reg = old_owner
        .call_tool(
            "register",
            json!({
                "session_id": "ephemeral-peer",
                "vendor": "antigravity",
                "workspace": "/repo/old",
                "supports_claude_channel": false
            }),
        )
        .await;
    assert_eq!(old_reg["session"]["session_epoch"], 1);
    let old_owner_mcp_id = old_owner.session_id().to_owned();

    // Advance past TTL and reclaim on a brand-new MCP connection.
    clock.advance_ms(120_000);
    let mut new_owner = McpHttpClient::connect(&server.base_url, "codex").await;
    let new_reg = new_owner
        .call_tool(
            "register",
            json!({
                "session_id": "ephemeral-peer",
                "vendor": "codex",
                "workspace": "/repo/new",
                "supports_claude_channel": false
            }),
        )
        .await;
    assert_eq!(new_reg["created"], true);
    assert_eq!(new_reg["session"]["session_epoch"], 2);
    assert_ne!(new_reg["session_secret"], old_reg["session_secret"]);

    // Superseded mcp_sessions row must be deleted in SQLite; new row must have epoch 2.
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let old_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM mcp_sessions WHERE mcp_session_id = ?1",
                rusqlite::params![old_owner_mcp_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            old_count, 0,
            "reclaim must atomically delete superseded mcp_sessions row"
        );
        let new_epoch: i64 = conn
            .query_row(
                "SELECT session_epoch FROM mcp_sessions WHERE mcp_session_id = ?1",
                rusqlite::params![new_owner.session_id()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(new_epoch, 2);
    }

    // Bystander sends a private message to the reclaimed session.
    bystander
        .call_tool(
            "send",
            json!({
                "to_session": "ephemeral-peer",
                "body": "SECRET_FOR_NEW_OWNER"
            }),
        )
        .await;

    // Prior Mcp-Session-Id must be rejected on wait, send, query, and register.
    for (tool, args) in [
        ("wait", json!({ "timeout_seconds": 0 })),
        (
            "send",
            json!({ "to_session": "bystander", "body": "forged by old owner" }),
        ),
        ("query", json!({ "view": "messages", "include_body": true })),
        ("query", json!({ "view": "sessions" })),
        (
            "register",
            json!({
                "session_id": "ephemeral-peer",
                "vendor": "antigravity",
                "workspace": "/repo/old",
                "supports_claude_channel": false
            }),
        ),
    ] {
        let res = old_owner.call_tool_raw(tool, args).await;
        assert_eq!(
            res["isError"], true,
            "superseded dynamic Mcp-Session-Id must fail closed on {tool}: {res:?}"
        );
    }

    // Legitimate new owner still drains its private message intact.
    let drained = new_owner
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(drained["messages"].as_array().unwrap().len(), 1);
    assert!(
        drained["rendered"]
            .as_str()
            .unwrap()
            .contains("SECRET_FOR_NEW_OWNER"),
        "new owner must receive its private message: {drained:?}"
    );

    // --- Part B: Static-identity takeover ---
    let mut old_hank = McpHttpClient::connect(&server.base_url, "claude-code").await;
    let hank_first = old_hank
        .call_tool(
            "register",
            json!({
                "session_id": "hank",
                "vendor": "claude-code",
                "workspace": "/repo/hank-old",
                "session_secret": hank_secret,
                "supports_claude_channel": false
            }),
        )
        .await;
    assert_eq!(hank_first["session"]["session_epoch"], 1);
    let old_hank_mcp_id = old_hank.session_id().to_owned();

    let mut new_hank = McpHttpClient::connect(&server.base_url, "codex").await;
    let hank_takeover = new_hank
        .call_tool(
            "register",
            json!({
                "session_id": "hank",
                "vendor": "codex",
                "workspace": "/repo/hank-new",
                "session_secret": hank_secret,
                "supports_claude_channel": false
            }),
        )
        .await;
    assert_eq!(hank_takeover["session"]["session_epoch"], 2);

    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let old_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM mcp_sessions WHERE mcp_session_id = ?1",
                rusqlite::params![old_hank_mcp_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            old_count, 0,
            "static-identity takeover must atomically delete superseded mcp_sessions row"
        );
        let new_epoch: i64 = conn
            .query_row(
                "SELECT session_epoch FROM mcp_sessions WHERE mcp_session_id = ?1",
                rusqlite::params![new_hank.session_id()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(new_epoch, 2);
    }

    bystander
        .call_tool(
            "send",
            json!({
                "to_session": "hank",
                "body": "SECRET_FOR_NEW_HANK"
            }),
        )
        .await;

    for (tool, args) in [
        ("wait", json!({ "timeout_seconds": 0 })),
        (
            "send",
            json!({ "to_session": "bystander", "body": "forged by old hank" }),
        ),
        ("query", json!({ "view": "messages", "include_body": true })),
        (
            "register",
            json!({
                "session_id": "hank",
                "vendor": "claude-code",
                "workspace": "/repo/hank-old",
                "session_secret": hank_secret,
                "supports_claude_channel": false
            }),
        ),
    ] {
        let res = old_hank.call_tool_raw(tool, args).await;
        assert_eq!(
            res["isError"], true,
            "superseded static Mcp-Session-Id must fail closed on {tool}: {res:?}"
        );
    }

    let hank_drained = new_hank
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(hank_drained["messages"].as_array().unwrap().len(), 1);
    assert!(
        hank_drained["rendered"]
            .as_str()
            .unwrap()
            .contains("SECRET_FOR_NEW_HANK"),
        "new hank must receive its private message: {hank_drained:?}"
    );

    // --- Part C: Static-identity expiration reclamation ---
    let new_hank_mcp_id = new_hank.session_id().to_owned();
    clock.advance_ms(120_000);
    let mut reclaimed_hank = McpHttpClient::connect(&server.base_url, "opencode").await;
    let hank_reclaimed = reclaimed_hank
        .call_tool(
            "register",
            json!({
                "session_id": "hank",
                "vendor": "opencode",
                "workspace": "/repo/hank-reclaimed",
                "session_secret": hank_secret,
                "supports_claude_channel": false
            }),
        )
        .await;
    assert_eq!(hank_reclaimed["session"]["session_epoch"], 3);

    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let superseded_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM mcp_sessions WHERE mcp_session_id = ?1",
                rusqlite::params![new_hank_mcp_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            superseded_count, 0,
            "expired static-identity reclamation must atomically delete superseded mcp_sessions row"
        );
        let reclaimed_epoch: i64 = conn
            .query_row(
                "SELECT session_epoch FROM mcp_sessions WHERE mcp_session_id = ?1",
                rusqlite::params![reclaimed_hank.session_id()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(reclaimed_epoch, 3);
    }

    for (tool, args) in [
        ("wait", json!({ "timeout_seconds": 0 })),
        (
            "send",
            json!({ "to_session": "bystander", "body": "forged after static expiry" }),
        ),
        ("query", json!({ "view": "messages", "include_body": true })),
        (
            "register",
            json!({
                "session_id": "hank",
                "vendor": "codex",
                "workspace": "/repo/hank-new",
                "session_secret": hank_secret,
                "supports_claude_channel": false
            }),
        ),
    ] {
        let res = new_hank.call_tool_raw(tool, args).await;
        assert_eq!(
            res["isError"], true,
            "superseded expired static Mcp-Session-Id must fail closed on {tool}: {res:?}"
        );
    }

    server.stop().await;
}
