#[allow(unused_imports)]
use std::collections::BTreeMap;
#[allow(unused_imports)]
use std::path::Path;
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
use agentelegraph::broker::BrokerService;
#[allow(unused_imports)]
use agentelegraph::client::mcp::{McpHttpClient as SharedMcpHttpClient, parse_mcp_envelope};
#[allow(unused_imports)]
use agentelegraph::config::{FlagOverrides, SqliteSynchronous, load_config};
#[allow(unused_imports)]
use agentelegraph::server::{DEFAULT_SSE_KEEP_ALIVE, serve_with_sse_keep_alive};
#[allow(unused_imports)]
use agentelegraph::storage::sqlite::SqliteStore;

use super::support::{McpHttpClient, TestServer, localhost_http_client};

#[tokio::test]
async fn e2e_antigravity_wait_claude_channel_push_and_restart_durability() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("e2e.sqlite3");

    let server = TestServer::start(&db_path).await;

    // 1. Verify /healthz endpoint.
    let health: Value = localhost_http_client()
        .get(format!("{}/healthz", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["status"], "ok");
    assert_eq!(health["active_sessions"], 0);
    assert_eq!(health["pending_messages"], 0);
    assert_eq!(health["channel_subscribers"], 0);

    // 2. Connect Antigravity and Claude Code clients and register both.
    let mut agy = McpHttpClient::connect(&server.base_url, "antigravity-cli").await;
    let mut claude = McpHttpClient::connect(&server.base_url, "claude-code").await;

    let agy_reg = agy
        .call_tool(
            "register",
            json!({
                "session_id": "agy-main",
                "vendor": "antigravity",
                "workspace": "/workspace/agentelegraph",
                "description": "implementing broker"
            }),
        )
        .await;
    assert_eq!(agy_reg["created"], true);
    let agy_secret = agy_reg["session_secret"]
        .as_str()
        .expect("register must return session_secret")
        .to_owned();

    // Open Claude Code's GET SSE stream before registering so push notifications stream live.
    let claude_sse = claude.open_sse_stream().await;
    let claude_reg = claude
        .call_tool(
            "register",
            json!({
                "session_id": "claude-reviewer",
                "vendor": "claude-code",
                "workspace": "/workspace/agentelegraph",
                "description": "reviewing diffs"
            }),
        )
        .await;
    assert_eq!(claude_reg["session"]["supports_claude_channel"], true);
    let claude_secret = claude_reg["session_secret"]
        .as_str()
        .expect("register must return session_secret")
        .to_owned();

    // 2b. Verify anti-spoofing and unbound-session rejection.
    let spoof_send = claude
        .call_tool_raw(
            "send",
            json!({
                "from_session": "agy-main",
                "to_session": "agy-main",
                "body": "spoofed sender"
            }),
        )
        .await;
    assert_eq!(spoof_send["isError"], true);
    assert!(
        spoof_send["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("unauthorized")
    );

    let spoof_wait = agy
        .call_tool_raw(
            "wait",
            json!({
                "session_id": "claude-reviewer",
                "timeout_seconds": 0
            }),
        )
        .await;
    assert_eq!(spoof_wait["isError"], true);

    let mut unbound = McpHttpClient::connect(&server.base_url, "unbound-client").await;
    let unbound_send = unbound
        .call_tool_raw(
            "send",
            json!({
                "to_session": "agy-main",
                "body": "without register"
            }),
        )
        .await;
    assert_eq!(unbound_send["isError"], true);

    // 3. Discover peers via uniform `query` (returns structured `{ view, items }` without echo bloat).
    let listed = agy.call_tool("query", json!({})).await;
    assert_eq!(listed["view"], "sessions");
    assert_eq!(listed["items"].as_array().unwrap().len(), 2);
    assert!(listed.get("rendered").is_none());

    // 4. Park Antigravity on indefinite wait_for_message (-1) from a secondary connection using session_secret.
    let mut agy_waiter = McpHttpClient::connect(&server.base_url, "antigravity-bg").await;
    let agy_secret_for_wait = agy_secret.clone();
    let wait_task = tokio::spawn(async move {
        agy_waiter
            .call_tool(
                "wait",
                json!({
                    "session_id": "agy-main",
                    "session_secret": agy_secret_for_wait,
                    "timeout_seconds": -1
                }),
            )
            .await
    });

    claude
        .wait_for_session_status("agy-main", "listening", true)
        .await;
    let send_to_agy = claude
        .call_tool(
            "send",
            json!({
                "to_session": "agy-main",
                "thread_id": "pr-1",
                "body": "Please run nix flake check"
            }),
        )
        .await;
    assert_eq!(send_to_agy["pushed_via_claude_channel"], false);
    assert_eq!(send_to_agy["message"]["from_session"], "claude-reviewer");
    assert!(
        send_to_agy["message"].get("body").is_none(),
        "send_message must not echo outbound body in message"
    );
    let _send_id = send_to_agy["message"]["id"].as_i64().unwrap();
    assert_eq!(send_to_agy["echo_rendered"], false);
    assert!(send_to_agy.get("rendered").is_none());

    let wait_result = tokio::time::timeout(Duration::from_secs(3), wait_task)
        .await
        .expect("parked wait_for_message should wake immediately")
        .unwrap();
    assert_eq!(wait_result["timed_out"], false);
    assert_eq!(wait_result["echo_rendered"], false);
    assert!(wait_result.get("rendered").is_none());
    assert_eq!(
        wait_result["messages"][0]["body"],
        "Please run nix flake check"
    );
    assert!(
        wait_result.get("rendered_plain").is_none(),
        "wait_for_message must omit rendered_plain by default"
    );

    // 5. Send from Antigravity to Claude Code and verify live notifications/claude/channel SSE push.
    let sse_reader = tokio::spawn(async move {
        let mut stream = claude_sse.bytes_stream();
        let mut buffer = String::new();
        while let Some(chunk) = stream.next().await {
            let bytes = chunk.unwrap();
            buffer.push_str(&String::from_utf8_lossy(&bytes));
            for line in buffer.lines() {
                if let Some(data) = line.strip_prefix("data:") {
                    let trimmed = data.trim();
                    if let Ok(val) = serde_json::from_str::<Value>(trimmed)
                        && val["method"] == "notifications/claude/channel"
                    {
                        return val;
                    }
                }
            }
        }
        panic!("SSE stream closed without notifications/claude/channel event");
    });

    let send_to_claude = agy
        .call_tool(
            "send",
            json!({
                "from_session": "agy-main",
                "to_session": "claude-reviewer",
                "thread_id": "pr-1",
                "body": "All checks are green",
                "metadata": { "status": "passed" }
            }),
        )
        .await;
    assert_eq!(send_to_claude["pushed_via_claude_channel"], true);

    let channel_event = tokio::time::timeout(Duration::from_secs(3), sse_reader)
        .await
        .expect("Claude SSE stream should receive notifications/claude/channel")
        .unwrap();
    let expected_msg_id = send_to_claude["message"]["id"].as_i64().unwrap();
    assert_eq!(
        channel_event["params"]["content"],
        format!("📩 ❮❮❮ 🤖·agy-main  🧵·\"pr-1\"  🔖·{expected_msg_id}\nAll checks are green")
    );
    assert_eq!(channel_event["params"]["meta"]["from_session"], "agy-main");
    assert_eq!(channel_event["params"]["meta"]["status"], "passed");

    // 6. Queue one more message, verify /healthz metrics, restart the broker on the same SQLite DB, and verify durability.
    agy.call_tool(
        "send",
        json!({
            "from_session": "agy-main",
            "to_session": "claude-reviewer",
            "body": "Survives broker restart"
        }),
    )
    .await;

    let health_loaded: Value = localhost_http_client()
        .get(format!("{}/healthz", server.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health_loaded["status"], "ok");
    assert_eq!(health_loaded["active_sessions"], 2);
    assert_eq!(health_loaded["pending_messages"], 2);
    assert_eq!(health_loaded["channel_subscribers"], 1);

    let sessions_resp: Value = localhost_http_client()
        .post(format!("{}/query", server.base_url))
        .json(&json!({ "view": "sessions" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sessions_arr = sessions_resp["items"].as_array().unwrap();
    assert_eq!(sessions_arr.len(), 2);
    for entry in sessions_arr {
        assert!(entry.get("session_id").and_then(Value::as_str).is_some());
        assert!(entry.get("vendor").and_then(Value::as_str).is_some());
        assert!(entry.get("workspace").and_then(Value::as_str).is_some());
        assert!(entry.get("unread_count").and_then(Value::as_u64).is_some());
        assert!(entry.get("last_seen_at").and_then(Value::as_i64).is_some());
        assert!(entry.get("registered_at").and_then(Value::as_i64).is_some());
        assert!(
            entry.get("session_secret").is_none(),
            "POST /query must never expose session_secret"
        );
    }

    server.stop().await;

    let restarted = TestServer::start(&db_path).await;
    let mut codex_after_restart = McpHttpClient::connect(&restarted.base_url, "codex").await;
    let drained = codex_after_restart
        .call_tool(
            "wait",
            json!({
                "session_id": "claude-reviewer",
                "session_secret": claude_secret,
                "timeout_seconds": 1
            }),
        )
        .await;
    assert_eq!(drained["timed_out"], false);
    let bodies: Vec<&str> = drained["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["body"].as_str().unwrap())
        .collect();
    assert!(bodies.contains(&"Survives broker restart"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "SQLite DB file must stay u=rw,go= after restart"
        );
    }

    restarted.stop().await;
}

#[tokio::test]
async fn single_call_wait_auto_registers_and_enriched_responses_work_over_mcp() {
    let server = TestServer::start_in_memory().await;

    let mut agy = McpHttpClient::connect(&server.base_url, "agy-auto").await;
    let mut opencode = McpHttpClient::connect(&server.base_url, "opencode-peer").await;

    // 1. Register opencode peer and verify canonical vendor string + enriched fields.
    let oc_reg = opencode
        .call_tool(
            "register",
            json!({
                "session_id": "oc-peer",
                "vendor": "opencode",
                "workspace": "agentelegraph",
                "mode": "on-demand"
            }),
        )
        .await;
    assert_eq!(oc_reg["session"]["vendor"], "opencode");
    assert_eq!(oc_reg["mode"], "on-demand");
    assert_eq!(oc_reg["echo_rendered"], false);
    assert_eq!(oc_reg["echo_inbound_rendered"], false);
    assert!(oc_reg.get("rendered").is_none());
    assert_eq!(oc_reg["active_peers"].as_array().unwrap().len(), 1);

    // 2. Unbound agy client auto-registers + drains in a single wait_for_message call.
    let auto_wait = agy
        .call_tool(
            "wait",
            json!({
                "session_id": "agy-single-call",
                "vendor": "antigravity",
                "workspace": "agentelegraph",
                "timeout_seconds": 0
            }),
        )
        .await;
    assert_eq!(auto_wait["timed_out"], true);
    assert_eq!(auto_wait["echo_rendered"], false);
    assert!(auto_wait["session_secret"].as_str().is_some());

    // 3. Connection is now bound: agy can send directly without calling register.
    let unknown_err = agy
        .call_tool_raw(
            "send",
            json!({
                "to_session": "missing-peer",
                "body": "ping"
            }),
        )
        .await;
    assert_eq!(unknown_err["isError"], true);
    let err_text = unknown_err["content"][0]["text"].as_str().unwrap();
    assert!(err_text.contains("missing-peer"), "got: {err_text}");
    assert!(err_text.contains("oc-peer"), "got: {err_text}");
    assert!(err_text.contains("agy-single-call"), "got: {err_text}");

    server.stop().await;
}

#[tokio::test]
async fn recipient_liveness_warnings_and_revoke_message_work_over_mcp() {
    use agentelegraph::broker::{BrokerOptions, ManualClock};
    use std::sync::Arc;

    let dir = tempdir().unwrap();
    let db_path = dir.path().join("liveness-revoke.sqlite3");
    let clock = ManualClock::from_millis(1_700_000_000_000).unwrap();

    // Start a broker with a 1-second session TTL and ManualClock so we can deterministically
    // observe both Stale and Idle statuses without wall-clock sleeps.
    let flags = FlagOverrides {
        host: Some("127.0.0.1".to_owned()),
        port: Some(7337),
        db_path: Some(db_path.display().to_string()),
        ttl_seconds: Some(1),
        ..FlagOverrides::default()
    };
    let effective = load_config(None, &BTreeMap::new(), &flags).unwrap();
    let config = effective.config;
    let store = SqliteStore::open(
        &db_path,
        config.storage.busy_timeout_ms,
        config.storage.synchronous,
    )
    .unwrap();
    let options = BrokerOptions::new(config.sessions.clone(), config.display.clone())
        .with_clock(Arc::new(clock.clone()));
    let broker = BrokerService::with_options(Box::new(store), options);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let handle = tokio::spawn(async move {
        serve_with_sse_keep_alive(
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
    let mut sender = McpHttpClient::connect(&base_url, "agy-sender").await;
    let mut receiver = McpHttpClient::connect(&base_url, "codex-receiver").await;

    // 1. Verify `revoke` is exposed in tools/list.
    let listed_tools = sender.list_tools().await;
    let tools = listed_tools["tools"].as_array().unwrap();
    assert!(
        tools.iter().any(|t| t["name"] == "revoke"),
        "revoke must be listed in tools/list"
    );

    sender
        .call_tool(
            "register",
            json!({
                "session_id": "agy-sender",
                "vendor": "codex",
                "workspace": "agentelegraph"
            }),
        )
        .await;
    receiver
        .call_tool(
            "register",
            json!({
                "session_id": "codex-receiver",
                "vendor": "codex",
                "workspace": "agentelegraph"
            }),
        )
        .await;

    // 2. Advance past the 1s TTL so codex-receiver is classified as stale.
    clock.advance_ms(1_500);
    sender
        .wait_for_session_status("codex-receiver", "stale", true)
        .await;

    let stale_sent = sender
        .call_tool(
            "send",
            json!({
                "to_session": "codex-receiver",
                "thread_id": "Stale check",
                "body": "Are you still there?"
            }),
        )
        .await;
    assert_eq!(stale_sent["recipient_status"], "stale");
    assert!(stale_sent["recipient_last_seen_at"].as_i64().is_some());
    let warning = stale_sent["recipient_warning"]
        .as_str()
        .expect("stale send must include recipient_warning");
    assert!(
        warning.contains("⚠️ 🤖·codex-receiver is not active (last seen ")
            && warning.contains("UTC) — message queued; call revoke to cancel."),
        "unexpected stale warning: {warning}"
    );
    let sent_rendered = stale_sent["rendered"].as_str().unwrap();
    assert!(
        sent_rendered.contains(&format!("\n\n{warning}")),
        "rendered must place warning in a separate paragraph below header: {sent_rendered:?}"
    );
    assert_eq!(
        stale_sent["caller_awareness"]["pending_outbound_total"], 1,
        "stale send must piggyback pending outbound awareness: {stale_sent:?}"
    );
    let stale_msg_id = stale_sent["message"]["id"].as_i64().unwrap();

    // 3. Receiver cannot revoke sender's message.
    let unauth_revoke = receiver
        .call_tool_raw("revoke", json!({ "message_id": stale_msg_id }))
        .await;
    assert_eq!(unauth_revoke["isError"], true);

    // 4. Sender revokes the pending message.
    let revoked = sender
        .call_tool("revoke", json!({ "message_id": stale_msg_id }))
        .await;
    assert_eq!(revoked["message"]["state"], "revoked");
    assert!(revoked["message"]["revoked_at"].as_i64().is_some());
    assert_eq!(
        revoked["rendered"],
        format!("↩️ ❯ 🤖·`codex-receiver`  🔖·`{stale_msg_id}` revoked")
    );

    // 5. Receiver drains unread: revoked message is never delivered.
    let empty_drain = receiver
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(empty_drain["timed_out"], true);
    assert!(empty_drain["messages"].as_array().unwrap().is_empty());

    // 6. Send another message (now receiver is Idle because drain refreshed last_seen_at), deliver it,
    //    and verify revoking an already-delivered message fails with a clear error.
    let idle_sent = sender
        .call_tool(
            "send",
            json!({
                "to_session": "codex-receiver",
                "body": "Delivered message"
            }),
        )
        .await;
    assert_eq!(idle_sent["recipient_status"], "idle");
    let idle_warning = idle_sent["recipient_warning"]
        .as_str()
        .expect("idle send must include recipient_warning");
    assert!(
        idle_warning.contains("ℹ️ 🤖·codex-receiver is not currently listening (last seen "),
        "unexpected idle warning: {idle_warning}"
    );
    let delivered_msg_id = idle_sent["message"]["id"].as_i64().unwrap();

    let delivered = receiver
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(delivered["messages"].as_array().unwrap().len(), 1);
    assert_eq!(delivered["messages"][0]["id"], delivered_msg_id);

    let revoke_delivered = sender
        .call_tool_raw("revoke", json!({ "message_id": delivered_msg_id }))
        .await;
    assert_eq!(revoke_delivered["isError"], true);
    let err_text = revoke_delivered["content"][0]["text"].as_str().unwrap();
    assert!(
        err_text.contains("cannot be revoked") && err_text.contains("delivered"),
        "unexpected revoke-delivered error: {err_text}"
    );

    // 7. Verify the revoked row is still preserved in SQLite for auditing.
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let (state_str, revoked_at_ms): (String, Option<i64>) = conn
        .query_row(
            "SELECT delivery_state, revoked_at_ms FROM messages WHERE id = ?1",
            [stale_msg_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(state_str, "revoked");
    assert!(revoked_at_ms.is_some());

    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
}

#[tokio::test]
async fn e2e_faceted_session_search_and_multi_recipient_count_guards() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("e2e-faceted.sqlite3");
    let server = TestServer::start(&db_path).await;

    let mut coord = McpHttpClient::connect(&server.base_url, "coord").await;
    let mut claude = McpHttpClient::connect(&server.base_url, "claude-worker").await;
    let mut codex = McpHttpClient::connect(&server.base_url, "codex-worker").await;
    let mut other = McpHttpClient::connect(&server.base_url, "other-worker").await;

    coord
        .call_tool(
            "register",
            json!({
                "session_id": "coord",
                "vendor": "codex",
                "workspace": "/git/agentelegraph",
                "mode": "send-only"
            }),
        )
        .await;
    claude
        .call_tool(
            "register",
            json!({
                "session_id": "worker-claude",
                "vendor": "claude-code",
                "workspace": "/git/agentelegraph",
                "mode": "listen"
            }),
        )
        .await;
    codex
        .call_tool(
            "register",
            json!({
                "session_id": "worker-codex",
                "vendor": "codex",
                "workspace": "/git/agentelegraph",
                "mode": "on-demand"
            }),
        )
        .await;
    other
        .call_tool(
            "register",
            json!({
                "session_id": "worker-other",
                "vendor": "opencode",
                "workspace": "/git/other-repo",
                "mode": "listen"
            }),
        )
        .await;

    // 1. Faceted query: workspace glob + mode list + exclude_self.
    let listed = coord
        .call_tool(
            "query",
            json!({
                "view": "sessions",
                "session_id": "worker-*",
                "workspace": "*/agentelegraph",
                "mode": ["listen", "on-demand"],
                "exclude_self": true
            }),
        )
        .await;
    let listed_ids: Vec<&str> = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["session_id"].as_str().unwrap())
        .collect();
    assert_eq!(listed_ids, vec!["worker-claude", "worker-codex"]);

    // 2. Mutual exclusion and missing max_recipients return structured tool errors.
    let both_err = coord
        .call_tool_raw(
            "send",
            json!({
                "to_session": "worker-codex",
                "to_filter": { "session_id": "worker-*" },
                "max_recipients": 2,
                "body": "invalid"
            }),
        )
        .await;
    assert_eq!(both_err["isError"], true);
    assert!(
        both_err["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("not both")
    );

    let no_max_err = coord
        .call_tool_raw(
            "send",
            json!({
                "to_filter": { "workspace": "*/agentelegraph" },
                "body": "unbounded"
            }),
        )
        .await;
    assert_eq!(no_max_err["isError"], true);
    assert!(
        no_max_err["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("max_recipients")
    );

    // 3. Exceeding max_recipients fails atomically with ZERO rows inserted in SQLite.
    let guard_err = coord
        .call_tool_raw(
            "send",
            json!({
                "to_filter": { "workspace": "*/agentelegraph" },
                "max_recipients": 1,
                "body": "must not persist"
            }),
        )
        .await;
    assert_eq!(guard_err["isError"], true);
    let guard_text = guard_err["content"][0]["text"].as_str().unwrap();
    assert!(guard_text.contains("matched 2 sessions"));
    assert!(guard_text.contains("worker-claude"));
    assert!(guard_text.contains("worker-codex"));

    // 4. dry_run returns matched sessions without inserting any messages.
    let dry = coord
        .call_tool(
            "send",
            json!({
                "to_filter": {
                    "workspace": "*/agentelegraph",
                    "vendor": ["claude-code", "codex"]
                },
                "max_recipients": 2,
                "dry_run": true,
                "thread_id": "Dry run check",
                "body": "Preview line 1\nPreview line 2"
            }),
        )
        .await;
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["recipients_count"], 2);
    assert_eq!(
        dry["matched_sessions"],
        json!(["worker-claude", "worker-codex"])
    );
    assert!(dry["rendered"].as_str().unwrap().contains("[dry-run]"));

    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let count_before: i64 = conn
        .query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        count_before, 0,
        "guard failure and dry_run must enqueue zero messages"
    );

    // 5. Real multi-recipient send delivers to both workers and preserves newlines.
    let sent = coord
        .call_tool(
            "send",
            json!({
                "to_filter": {
                    "workspace": "*/agentelegraph",
                    "exclude_sessions": ["worker-other"]
                },
                "max_recipients": 2,
                "thread_id": "Broadcast test",
                "body": "First line\nSecond line"
            }),
        )
        .await;
    assert!(sent.get("dry_run").is_none());
    assert_eq!(sent["recipients_count"], 2);
    assert_eq!(sent["deliveries"].as_array().unwrap().len(), 2);
    assert_eq!(
        sent["matched_sessions"],
        json!(["worker-claude", "worker-codex"])
    );
    let rendered = sent["rendered"].as_str().unwrap();
    let multi_lines: Vec<&str> = rendered.lines().collect();
    assert!(
        multi_lines[0].starts_with("📤 ❯❯❯ 🤖·`2 recipients`"),
        "expected concise multi-recipient confirmation header: {rendered:?}"
    );
    assert!(
        multi_lines[1].starts_with("Recipients: `worker-claude`"),
        "expected recipients summary line: {rendered:?}"
    );
    assert!(
        !rendered.contains("First line"),
        "multi-recipient send_message must not echo outbound body: {rendered:?}"
    );

    let claude_inbox = claude
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(claude_inbox["echo_rendered"], false);
    assert!(claude_inbox.get("rendered").is_none());
    assert_eq!(claude_inbox["messages"].as_array().unwrap().len(), 1);
    assert_eq!(
        claude_inbox["messages"][0]["body"],
        "First line\nSecond line"
    );

    let codex_inbox = codex
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(codex_inbox["echo_rendered"], true);
    assert_eq!(codex_inbox["messages"].as_array().unwrap().len(), 1);
    assert!(codex_inbox["messages"][0].get("body").is_none());
    assert!(
        codex_inbox["rendered"]
            .as_str()
            .unwrap()
            .contains("> First line\n> Second line")
    );

    let other_inbox = other
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    assert!(other_inbox["messages"].as_array().unwrap().is_empty());

    server.stop().await;
}

async fn wait_until_store_locked(broker: &BrokerService) {
    crate::common::wait_until(
        Duration::from_secs(3),
        "broker store mutex to block on SQLite write lock",
        || async {
            tokio::time::timeout(Duration::from_millis(5), broker.health_metrics())
                .await
                .is_err()
        },
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_register_and_wait_or_send_on_same_mcp_session_are_race_free() {
    use agentelegraph::storage::BrokerStore;

    let tmp = tempdir().unwrap();
    let db_path = tmp.path().join("broker.db");
    let server = TestServer::start(&db_path).await;

    let mut sender = McpHttpClient::connect(&server.base_url, "codex").await;
    sender
        .call_tool(
            "register",
            json!({
                "session_id": "peer-sender",
                "vendor": "codex",
                "workspace": "/repo/agentelegraph",
                "supports_claude_channel": false
            }),
        )
        .await;

    // 1. Concurrent `register` + bare `wait_for_message` on the same `Mcp-Session-Id`.
    //    Hold a short SQLite write lock so `register` is guaranteed to be inside BindBarrier
    //    when the sibling bare `wait_for_message` arrives.
    let mut agy_bare = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let bare_mcp_id = agy_bare.session_id().to_owned();
    let bare_wait_req_id = agy_bare.next_request_id();
    let mut agy_bare_reg = agy_bare.clone();
    let agy_bare_wait = agy_bare.clone();

    let lock_conn = rusqlite::Connection::open(&db_path).unwrap();
    lock_conn.execute_batch("BEGIN IMMEDIATE;").unwrap();

    let bare_reg_task = tokio::spawn(async move {
        agy_bare_reg
            .call_tool(
                "register",
                json!({
                    "session_id": "agy-bare-parallel",
                    "vendor": "antigravity",
                    "workspace": "/repo/agentelegraph",
                    "mode": "listen"
                }),
            )
            .await
    });
    wait_until_store_locked(&server.broker).await;

    let bare_wait_task = tokio::spawn(async move {
        let resp = agy_bare_wait
            .post_tool_call_stream(bare_wait_req_id, "wait", json!({ "timeout_seconds": -1 }))
            .await;
        let body = resp.text().await.unwrap();
        parse_mcp_envelope(&body).unwrap()
    });
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }

    lock_conn.execute_batch("ROLLBACK;").unwrap();
    drop(lock_conn);

    let bare_reg_resp = tokio::time::timeout(Duration::from_secs(3), bare_reg_task)
        .await
        .expect("parallel register must complete")
        .unwrap();
    assert_eq!(bare_reg_resp["session"]["session_id"], "agy-bare-parallel");

    // Wait until bare `wait_for_message` is parked (`status == "listening"`).
    sender
        .wait_for_session_status("agy-bare-parallel", "listening", true)
        .await;
    assert!(
        !bare_wait_task.is_finished(),
        "bare parallel wait_for_message must park instead of failing with SessionNotBound"
    );

    // SQLite `mcp_sessions.bound_session_id` must already be durable while parked.
    let inspect_store = SqliteStore::open(&db_path, 5000, SqliteSynchronous::Full).unwrap();
    let stored_bare = inspect_store
        .load_mcp_session(&bare_mcp_id)
        .unwrap()
        .expect("stored MCP session must exist");
    assert_eq!(
        stored_bare
            .bound_session_id
            .as_ref()
            .map(agentelegraph::core::SessionId::as_str),
        Some("agy-bare-parallel")
    );
    drop(inspect_store);

    sender
        .call_tool(
            "send",
            json!({
                "to_session": "agy-bare-parallel",
                "body": "waking bare parallel waiter"
            }),
        )
        .await;
    let bare_wait_env = tokio::time::timeout(Duration::from_secs(3), bare_wait_task)
        .await
        .expect("bare parallel waiter must wake on send")
        .unwrap();
    assert_ne!(
        bare_wait_env["result"]["isError"].as_bool(),
        Some(true),
        "bare parallel wait_for_message must succeed, got: {bare_wait_env}"
    );
    let bare_wait_text = bare_wait_env["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    let bare_wait_payload: Value = serde_json::from_str(bare_wait_text).unwrap();
    assert_eq!(bare_wait_payload["messages"].as_array().unwrap().len(), 1);
    assert_eq!(bare_wait_payload["echo_rendered"], false);
    assert_eq!(
        bare_wait_payload["messages"][0]["body"],
        "waking bare parallel waiter"
    );

    // 2. Concurrent `register` + duplicate-metadata `wait_for_message` on the same `Mcp-Session-Id`,
    //    plus conflicting-session rejection on the bound connection.
    let mut agy_dup = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let dup_wait_req_id = agy_dup.next_request_id();
    let mut agy_dup_reg = agy_dup.clone();
    let agy_dup_wait = agy_dup.clone();

    let lock_conn = rusqlite::Connection::open(&db_path).unwrap();
    lock_conn.execute_batch("BEGIN IMMEDIATE;").unwrap();

    let dup_reg_task = tokio::spawn(async move {
        agy_dup_reg
            .call_tool(
                "register",
                json!({
                    "session_id": "agy-dup-parallel",
                    "vendor": "antigravity",
                    "workspace": "/repo/agentelegraph",
                    "mode": "listen"
                }),
            )
            .await
    });
    wait_until_store_locked(&server.broker).await;

    let dup_wait_task = tokio::spawn(async move {
        let resp = agy_dup_wait
            .post_tool_call_stream(
                dup_wait_req_id,
                "wait",
                json!({
                    "session_id": "agy-dup-parallel",
                    "vendor": "antigravity",
                    "workspace": "/repo/agentelegraph",
                    "mode": "listen",
                    "timeout_seconds": -1
                }),
            )
            .await;
        let body = resp.text().await.unwrap();
        parse_mcp_envelope(&body).unwrap()
    });
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }

    lock_conn.execute_batch("ROLLBACK;").unwrap();
    drop(lock_conn);

    let dup_reg_resp = tokio::time::timeout(Duration::from_secs(3), dup_reg_task)
        .await
        .expect("duplicate-metadata register must complete")
        .unwrap();
    assert_eq!(dup_reg_resp["session"]["session_id"], "agy-dup-parallel");

    sender
        .wait_for_session_status("agy-dup-parallel", "listening", true)
        .await;
    assert!(
        !dup_wait_task.is_finished(),
        "duplicate-metadata wait_for_message must park without SessionAlreadyActive"
    );

    // Conflicting session_id on the bound connection must still fail with unauthorized error.
    let conflict_raw = agy_dup
        .call_tool_raw(
            "wait",
            json!({
                "session_id": "conflicting-session",
                "vendor": "antigravity",
                "workspace": "/repo/agentelegraph",
                "timeout_seconds": 0
            }),
        )
        .await;
    assert_eq!(conflict_raw["isError"], true);
    let conflict_text = conflict_raw["content"][0]["text"].as_str().unwrap();
    assert!(
        conflict_text.contains("unauthorized access to session \"conflicting-session\""),
        "expected unauthorized session error, got: {conflict_text}"
    );

    sender
        .call_tool(
            "send",
            json!({
                "to_session": "agy-dup-parallel",
                "body": "waking duplicate-metadata waiter"
            }),
        )
        .await;
    let dup_wait_env = tokio::time::timeout(Duration::from_secs(3), dup_wait_task)
        .await
        .expect("duplicate-metadata waiter must wake on send")
        .unwrap();
    assert_ne!(dup_wait_env["result"]["isError"].as_bool(), Some(true));

    // 3. Concurrent `register` + bare `send_message` on the same `Mcp-Session-Id`.
    let mut agy_send = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let mut agy_send_reg = agy_send.clone();
    let _ = agy_send.next_request_id();

    let lock_conn = rusqlite::Connection::open(&db_path).unwrap();
    lock_conn.execute_batch("BEGIN IMMEDIATE;").unwrap();

    let send_reg_task = tokio::spawn(async move {
        agy_send_reg
            .call_tool(
                "register",
                json!({
                    "session_id": "agy-send-parallel",
                    "vendor": "antigravity",
                    "workspace": "/repo/agentelegraph",
                    "mode": "send-only"
                }),
            )
            .await
    });
    wait_until_store_locked(&server.broker).await;

    let send_msg_task = tokio::spawn(async move {
        agy_send
            .call_tool(
                "send",
                json!({
                    "to_session": "peer-sender",
                    "body": "parallel send after register barrier"
                }),
            )
            .await
    });
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }

    lock_conn.execute_batch("ROLLBACK;").unwrap();
    drop(lock_conn);

    let (send_reg_res, send_msg_res) = tokio::time::timeout(Duration::from_secs(3), async move {
        tokio::join!(send_reg_task, send_msg_task)
    })
    .await
    .expect("parallel register + send_message must complete");
    let send_reg_resp = send_reg_res.unwrap();
    let send_msg_resp = send_msg_res.unwrap();
    assert_eq!(send_reg_resp["session"]["session_id"], "agy-send-parallel");
    assert_eq!(
        send_msg_resp["message"]["from_session"],
        "agy-send-parallel"
    );

    // 4. Unbound auto-registering `wait_for_message` persists SQLite `bound_session_id` before parking.
    let mut agy_auto = McpHttpClient::connect(&server.base_url, "antigravity").await;
    let auto_mcp_id = agy_auto.session_id().to_owned();
    let auto_wait_req_id = agy_auto.next_request_id();
    let agy_auto_wait = agy_auto.clone();

    let auto_wait_task = tokio::spawn(async move {
        let resp = agy_auto_wait
            .post_tool_call_stream(
                auto_wait_req_id,
                "wait",
                json!({
                    "session_id": "agy-auto-durable",
                    "vendor": "antigravity",
                    "workspace": "/repo/agentelegraph",
                    "mode": "listen",
                    "timeout_seconds": -1
                }),
            )
            .await;
        let body = resp.text().await.unwrap();
        parse_mcp_envelope(&body).unwrap()
    });

    sender
        .wait_for_session_status("agy-auto-durable", "listening", true)
        .await;

    let inspect_store = SqliteStore::open(&db_path, 5000, SqliteSynchronous::Full).unwrap();
    let stored_auto = inspect_store
        .load_mcp_session(&auto_mcp_id)
        .unwrap()
        .expect("stored auto-registered MCP session must exist");
    assert_eq!(
        stored_auto
            .bound_session_id
            .as_ref()
            .map(agentelegraph::core::SessionId::as_str),
        Some("agy-auto-durable"),
        "auto-registering wait_for_message must persist bound_session_id before parking"
    );
    drop(inspect_store);

    sender
        .call_tool(
            "send",
            json!({
                "to_session": "agy-auto-durable",
                "body": "waking durable auto waiter"
            }),
        )
        .await;
    let auto_wait_env = tokio::time::timeout(Duration::from_secs(3), auto_wait_task)
        .await
        .expect("auto-registered waiter must wake on send")
        .unwrap();
    assert_ne!(auto_wait_env["result"]["isError"].as_bool(), Some(true));

    server.stop().await;
}

#[tokio::test]
async fn serve_with_unread_alert_sweeper_delivers_due_alert_and_shuts_down_cleanly() {
    use agentelegraph::broker::{BrokerOptions, ManualClock};
    use agentelegraph::config::MessagesConfig;
    use agentelegraph::core::{
        ALERT_KIND_UNREAD_TIMEOUT, ALERT_META_KIND_KEY, ALERT_META_ORIGINAL_MESSAGE_ID_KEY,
        ALERT_META_ORIGINAL_TO_SESSION_KEY, BROKER_SYSTEM_SESSION_ID,
    };
    use agentelegraph::server::serve_with_unread_alert_sweeper;
    use std::sync::Arc;

    let dir = tempdir().unwrap();
    let db_path = dir.path().join("sweeper-e2e.sqlite3");
    let clock = ManualClock::from_millis(1_700_000_000_000).unwrap();

    let flags = FlagOverrides {
        host: Some("127.0.0.1".to_owned()),
        port: Some(7337),
        db_path: Some(db_path.display().to_string()),
        ..FlagOverrides::default()
    };
    let effective = load_config(None, &BTreeMap::new(), &flags).unwrap();
    let config = effective.config;
    let store = SqliteStore::open(
        &db_path,
        config.storage.busy_timeout_ms,
        config.storage.synchronous,
    )
    .unwrap();
    let options = BrokerOptions::new(config.sessions.clone(), config.display.clone())
        .with_messages_config(MessagesConfig {
            default_unread_alert_after_seconds: 300,
            unread_alert_poll_interval_ms: 25,
            ..MessagesConfig::default()
        })
        .with_clock(Arc::new(clock.clone()));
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
    let mut alice = McpHttpClient::connect(&base_url, "alice").await;
    let mut bob = McpHttpClient::connect(&base_url, "bob").await;

    alice
        .call_tool(
            "register",
            json!({
                "session_id": "alice",
                "vendor": "codex",
                "workspace": "/repo/app",
                "mode": "listen"
            }),
        )
        .await;
    bob.call_tool(
        "register",
        json!({
            "session_id": "bob",
            "vendor": "codex",
            "workspace": "/repo/app",
            "mode": "listen"
        }),
    )
    .await;

    let sent = alice
        .call_tool(
            "send",
            json!({
                "to_session": "bob",
                "thread_id": "e2e-alert",
                "body": "Waiting on your review",
                "notify_if_unread_after_seconds": 10
            }),
        )
        .await;
    let original_id = sent["message"]["id"].as_i64().unwrap();

    // Park alice on a blocking `wait` call, then advance ManualClock past the 10s deadline.
    let wait_req_id = alice.next_request_id();
    let alice_wait = alice.clone();
    let wait_task = tokio::spawn(async move {
        let resp = alice_wait
            .post_tool_call_stream(wait_req_id, "wait", json!({ "timeout_seconds": -1 }))
            .await;
        let body = resp.text().await.unwrap();
        let envelope = parse_mcp_envelope(&body).unwrap();
        let text = envelope["result"]["content"][0]["text"]
            .as_str()
            .expect("wait response must include text payload");
        serde_json::from_str::<serde_json::Value>(text).unwrap()
    });

    bob.wait_for_session_status("alice", "listening", true)
        .await;

    clock.advance_secs(10);

    let waited = tokio::time::timeout(Duration::from_secs(3), wait_task)
        .await
        .expect("live sweeper must wake parked sender on unread timeout")
        .unwrap();
    let msgs = waited["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0]["from_session"], BROKER_SYSTEM_SESSION_ID);
    assert_eq!(msgs[0]["thread_id"], "e2e-alert");
    assert_eq!(
        msgs[0]["metadata"][ALERT_META_KIND_KEY],
        ALERT_KIND_UNREAD_TIMEOUT
    );
    assert_eq!(
        msgs[0]["metadata"][ALERT_META_ORIGINAL_MESSAGE_ID_KEY],
        original_id.to_string()
    );
    assert_eq!(
        msgs[0]["metadata"][ALERT_META_ORIGINAL_TO_SESSION_KEY],
        "bob"
    );

    let _ = shutdown_tx.send(());
    tokio::time::timeout(Duration::from_secs(3), server_handle)
        .await
        .expect("serve_with_unread_alert_sweeper must stop cleanly on shutdown")
        .unwrap();
}

#[tokio::test]
async fn e2e_cli_send_wait_reply_dry_run_stdin_exclude_sessions_and_filter_validation() {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;
    use tokio::process::Command as TokioCommand;

    let bin = env!("CARGO_BIN_EXE_agentelegraph");
    let server = TestServer::start_in_memory().await;
    let port = server
        .base_url
        .rsplit(':')
        .next()
        .expect("base_url must include port")
        .to_owned();

    let mut caller = McpHttpClient::connect(&server.base_url, "codex-caller").await;
    let caller_reg = caller
        .call_tool(
            "register",
            json!({
                "session_id": "codex-caller",
                "vendor": "codex",
                "workspace": "/repo/app",
                "mode": "listen"
            }),
        )
        .await;
    let caller_secret = caller_reg["session_secret"].as_str().unwrap().to_owned();

    let mut peer_a = McpHttpClient::connect(&server.base_url, "peer-a").await;
    peer_a
        .call_tool(
            "register",
            json!({
                "session_id": "peer-a",
                "vendor": "codex",
                "workspace": "/repo/app",
                "mode": "listen"
            }),
        )
        .await;

    let mut peer_b = McpHttpClient::connect(&server.base_url, "peer-b").await;
    peer_b
        .call_tool(
            "register",
            json!({
                "session_id": "peer-b",
                "vendor": "codex",
                "workspace": "/repo/app",
                "mode": "listen"
            }),
        )
        .await;

    let mut peer_c = McpHttpClient::connect(&server.base_url, "peer-c").await;
    peer_c
        .call_tool(
            "register",
            json!({
                "session_id": "peer-c",
                "vendor": "antigravity",
                "workspace": "/repo/app",
                "mode": "listen"
            }),
        )
        .await;

    // 1. `agentelegraph send --wait-reply` for a `codex` caller falls back to `resp.rendered`
    //    instead of printing a blank reply when `reply.body` is metadata-only (`None`).
    let port_wait = port.clone();
    let secret_wait = caller_secret.clone();
    let cli_wait_task = tokio::spawn(async move {
        TokioCommand::new(bin)
            .args([
                "send",
                "peer-a",
                "ping from codex",
                "--thread",
                "WaitReply",
                "--wait-reply",
                "5",
                "--from",
                "codex-caller",
                "--secret",
                &secret_wait,
                "--port",
                &port_wait,
            ])
            .output()
            .await
            .unwrap()
    });

    let peer_a_inbound = peer_a
        .call_tool("wait", json!({ "timeout_seconds": 5 }))
        .await;
    assert_eq!(peer_a_inbound["messages"].as_array().unwrap().len(), 1);
    assert!(
        peer_a_inbound["rendered"]
            .as_str()
            .unwrap()
            .contains("ping from codex")
    );

    peer_a
        .call_tool(
            "send",
            json!({
                "to_session": "codex-caller",
                "thread_id": "WaitReply",
                "body": "pong back to codex"
            }),
        )
        .await;

    let wait_output = tokio::time::timeout(Duration::from_secs(5), cli_wait_task)
        .await
        .expect("CLI send --wait-reply must complete")
        .unwrap();
    assert!(
        wait_output.status.success(),
        "send --wait-reply failed: {}",
        String::from_utf8_lossy(&wait_output.stderr)
    );
    let wait_stdout = String::from_utf8_lossy(&wait_output.stdout);
    assert!(
        wait_stdout.contains("pong back to codex"),
        "expected codex --wait-reply stdout to include reply body from resp.rendered, got: {wait_stdout:?}"
    );

    // 2. `agentelegraph send --dry-run --filter-vendor codex --thread DryThread` renders dry-run
    //    card listing matched sessions and preserving `--thread` without enqueueing messages.
    let dry_out = TokioCommand::new(bin)
        .args([
            "send",
            "dry-run preview",
            "--dry-run",
            "--filter-vendor",
            "codex",
            "--thread",
            "DryThread",
            "--max-recipients",
            "5",
            "--from",
            "codex-caller",
            "--secret",
            &caller_secret,
            "--port",
            &port,
        ])
        .output()
        .await
        .unwrap();
    assert!(
        dry_out.status.success(),
        "send --dry-run failed: {}",
        String::from_utf8_lossy(&dry_out.stderr)
    );
    let dry_stdout = String::from_utf8_lossy(&dry_out.stdout);
    assert!(dry_stdout.contains("[dry-run]"), "got: {dry_stdout:?}");
    assert!(dry_stdout.contains("DryThread"), "got: {dry_stdout:?}");
    assert!(dry_stdout.contains("Matched:"), "got: {dry_stdout:?}");
    assert!(dry_stdout.contains("peer-a"), "got: {dry_stdout:?}");
    assert!(dry_stdout.contains("peer-b"), "got: {dry_stdout:?}");
    assert!(!dry_stdout.contains("peer-c"), "got: {dry_stdout:?}");

    let peer_a_empty = peer_a
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    assert!(peer_a_empty["messages"].as_array().unwrap().is_empty());
    let peer_b_empty = peer_b
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    assert!(peer_b_empty["messages"].as_array().unwrap().is_empty());

    // 3. `agentelegraph send --stdin` delivers piped stdin body verbatim.
    let mut stdin_child = TokioCommand::new(bin)
        .args([
            "send",
            "peer-c",
            "--stdin",
            "--from",
            "codex-caller",
            "--secret",
            &caller_secret,
            "--port",
            &port,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = stdin_child.stdin.take().unwrap();
        stdin
            .write_all(b"hello via stdin\nsecond line")
            .await
            .unwrap();
    }
    let stdin_out = stdin_child.wait_with_output().await.unwrap();
    assert!(
        stdin_out.status.success(),
        "send --stdin failed: {}",
        String::from_utf8_lossy(&stdin_out.stderr)
    );
    let peer_c_stdin = peer_c
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(peer_c_stdin["messages"].as_array().unwrap().len(), 1);
    assert_eq!(
        peer_c_stdin["messages"][0]["body"],
        "hello via stdin\nsecond line"
    );

    // 4. `agentelegraph send --exclude-sessions a,b` splits comma-delimited session IDs.
    let excl_out = TokioCommand::new(bin)
        .args([
            "send",
            "only peer-c",
            "--filter-session-id",
            "peer-*",
            "--exclude-sessions",
            "peer-a,peer-b",
            "--max-recipients",
            "3",
            "--from",
            "codex-caller",
            "--secret",
            &caller_secret,
            "--port",
            &port,
        ])
        .output()
        .await
        .unwrap();
    assert!(
        excl_out.status.success(),
        "send --exclude-sessions failed: {}",
        String::from_utf8_lossy(&excl_out.stderr)
    );
    let peer_c_excl = peer_c
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(peer_c_excl["messages"].as_array().unwrap().len(), 1);
    assert_eq!(peer_c_excl["messages"][0]["body"], "only peer-c");
    assert!(
        peer_a
            .call_tool("wait", json!({ "timeout_seconds": 0 }))
            .await["messages"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        peer_b
            .call_tool("wait", json!({ "timeout_seconds": 0 }))
            .await["messages"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // 5. Reject combining positional `<to_session>` with `--filter-*` across all body input modes.
    for extra_args in [
        vec!["peer-a", "pos body", "--filter-vendor", "codex"],
        vec!["peer-a", "--body", "flag body", "--filter-vendor", "codex"],
    ] {
        let mut cmd = TokioCommand::new(bin);
        cmd.arg("send").args(&extra_args).args([
            "--max-recipients",
            "5",
            "--from",
            "codex-caller",
            "--secret",
            &caller_secret,
            "--port",
            &port,
        ]);
        let out = cmd.output().await.unwrap();
        assert!(
            !out.status.success(),
            "expected rejection for {extra_args:?}, stdout={}",
            String::from_utf8_lossy(&out.stdout)
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("cannot combine positional <to_session>"),
            "unexpected stderr for {extra_args:?}: {stderr:?}"
        );
    }

    let mut bad_stdin_child = TokioCommand::new(bin)
        .args([
            "send",
            "peer-a",
            "--stdin",
            "--filter-vendor",
            "codex",
            "--max-recipients",
            "5",
            "--from",
            "codex-caller",
            "--secret",
            &caller_secret,
            "--port",
            &port,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = bad_stdin_child.stdin.take().unwrap();
        stdin.write_all(b"stdin body").await.unwrap();
    }
    let bad_stdin_out = bad_stdin_child.wait_with_output().await.unwrap();
    assert!(!bad_stdin_out.status.success());
    assert!(
        String::from_utf8_lossy(&bad_stdin_out.stderr)
            .contains("cannot combine positional <to_session>")
    );

    // Confirm no messages were leaked by any of the rejected invocations.
    assert!(
        peer_a
            .call_tool("wait", json!({ "timeout_seconds": 0 }))
            .await["messages"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        peer_b
            .call_tool("wait", json!({ "timeout_seconds": 0 }))
            .await["messages"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    server.stop().await;
}

#[tokio::test]
async fn e2e_cli_send_enforces_broker_policy() {
    use agentelegraph::config::{PolicyConfig, PolicyGrant};
    use tokio::process::Command as TokioCommand;

    let bin = env!("CARGO_BIN_EXE_agentelegraph");
    let opts = TestServer::default_broker_options().with_policy(PolicyConfig {
        enforce: true,
        grants: vec![PolicyGrant {
            from: vec!["alice".to_owned()],
            to: vec!["bob".to_owned()],
            broadcast: false,
        }],
    });
    let server =
        TestServer::start_in_memory_with_broker_options(Some(DEFAULT_SSE_KEEP_ALIVE), opts).await;
    let port = server
        .base_url
        .rsplit(':')
        .next()
        .expect("base_url must include port")
        .to_owned();

    let mut alice = McpHttpClient::connect(&server.base_url, "alice").await;
    let alice_reg = alice
        .call_tool(
            "register",
            json!({
                "session_id": "alice",
                "vendor": "antigravity",
                "workspace": "/repo/app",
                "mode": "listen"
            }),
        )
        .await;
    let alice_secret = alice_reg["session_secret"].as_str().unwrap().to_owned();

    let mut bob = McpHttpClient::connect(&server.base_url, "bob").await;
    bob.call_tool(
        "register",
        json!({
            "session_id": "bob",
            "vendor": "antigravity",
            "workspace": "/repo/app",
            "mode": "listen"
        }),
    )
    .await;

    let mut charlie = McpHttpClient::connect(&server.base_url, "charlie").await;
    charlie
        .call_tool(
            "register",
            json!({
                "session_id": "charlie",
                "vendor": "antigravity",
                "workspace": "/repo/app",
                "mode": "listen"
            }),
        )
        .await;

    // 1. Granted recipient succeeds.
    let ok_out = TokioCommand::new(bin)
        .args([
            "send",
            "bob",
            "allowed by policy",
            "--from",
            "alice",
            "--secret",
            &alice_secret,
            "--port",
            &port,
        ])
        .output()
        .await
        .unwrap();
    assert!(
        ok_out.status.success(),
        "allowed policy send failed: {}",
        String::from_utf8_lossy(&ok_out.stderr)
    );
    let bob_inbox = bob.call_tool("wait", json!({ "timeout_seconds": 0 })).await;
    assert_eq!(bob_inbox["messages"].as_array().unwrap().len(), 1);
    assert_eq!(bob_inbox["messages"][0]["body"], "allowed by policy");

    // 2. Denied recipient returns HTTP 403 and exits non-zero.
    let denied_out = TokioCommand::new(bin)
        .args([
            "send",
            "charlie",
            "denied by policy",
            "--from",
            "alice",
            "--secret",
            &alice_secret,
            "--port",
            &port,
        ])
        .output()
        .await
        .unwrap();
    assert!(!denied_out.status.success());
    let denied_stderr = String::from_utf8_lossy(&denied_out.stderr);
    assert!(
        denied_stderr.contains("HTTP 403"),
        "expected HTTP 403 policy error, got: {denied_stderr:?}"
    );
    assert!(
        charlie
            .call_tool("wait", json!({ "timeout_seconds": 0 }))
            .await["messages"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // 3. Broadcast is denied when `allow_broadcast: false`.
    let denied_bcast = TokioCommand::new(bin)
        .args([
            "send",
            "broadcast denied",
            "--filter-session-id",
            "bob",
            "--max-recipients",
            "1",
            "--from",
            "alice",
            "--secret",
            &alice_secret,
            "--port",
            &port,
        ])
        .output()
        .await
        .unwrap();
    assert!(!denied_bcast.status.success());
    assert!(
        String::from_utf8_lossy(&denied_bcast.stderr).contains("HTTP 403"),
        "expected HTTP 403 on denied broadcast, got: {}",
        String::from_utf8_lossy(&denied_bcast.stderr)
    );

    server.stop().await;
}

#[tokio::test]
async fn e2e_unread_and_ack_timeout_alerts_over_claude_channel_and_cli_rendering() {
    use std::sync::Arc;

    use agentelegraph::broker::{Clock, ManualClock};
    use agentelegraph::core::{
        ALERT_KIND_ACK_TIMEOUT, ALERT_KIND_UNREAD_TIMEOUT, ALERT_META_KIND_KEY,
        ALERT_META_ORIGINAL_MESSAGE_ID_KEY, ALERT_META_ORIGINAL_TO_SESSION_KEY,
    };

    let dir = tempdir().unwrap();
    let db_path = dir.path().join("alerts-channel-cli.sqlite3");
    let clock = ManualClock::from_millis(1_700_000_000_000).unwrap();
    let options = TestServer::default_broker_options().with_clock(Arc::new(clock.clone()));
    let server =
        TestServer::start_with_broker_options(&db_path, Some(DEFAULT_SSE_KEEP_ALIVE), options)
            .await;
    let port = server.port().to_string();

    let mut claude = McpHttpClient::connect(&server.base_url, "claude-sender").await;
    let claude_sse = claude.open_sse_stream().await;
    let claude_reg = claude
        .call_tool(
            "register",
            json!({
                "session_id": "claude-sender",
                "vendor": "claude-code",
                "workspace": "/repo/app",
                "mode": "listen"
            }),
        )
        .await;
    assert_eq!(claude_reg["session"]["supports_claude_channel"], true);

    let mut cli_sender = McpHttpClient::connect(&server.base_url, "cli-sender").await;
    let cli_reg = cli_sender
        .call_tool(
            "register",
            json!({
                "session_id": "cli-sender",
                "vendor": "antigravity",
                "workspace": "/repo/app",
                "mode": "listen"
            }),
        )
        .await;
    let cli_secret = cli_reg["session_secret"].as_str().unwrap().to_owned();

    let mut worker = McpHttpClient::connect(&server.base_url, "worker").await;
    worker
        .call_tool(
            "register",
            json!({
                "session_id": "worker",
                "vendor": "codex",
                "workspace": "/repo/app",
                "mode": "listen"
            }),
        )
        .await;

    // Collect Claude Channel SSE notifications on a background channel.
    let (sse_tx, mut sse_rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let sse_reader = tokio::spawn(async move {
        let mut stream = claude_sse.bytes_stream();
        let mut buffer = String::new();
        while let Some(chunk) = stream.next().await {
            let bytes = chunk.unwrap();
            buffer.push_str(&String::from_utf8_lossy(&bytes));
            while let Some(pos) = buffer.find('\n') {
                let line = buffer[..pos].trim_end_matches('\r').to_owned();
                buffer.drain(..=pos);
                if let Some(data) = line.strip_prefix("data:")
                    && let Ok(val) = serde_json::from_str::<Value>(data.trim())
                    && val["method"] == "notifications/claude/channel"
                {
                    let _ = sse_tx.send(val);
                }
            }
        }
    });

    // 1. Unread-timeout alert pushed over Claude Channel.
    let sent_unread = claude
        .call_tool(
            "send",
            json!({
                "to_session": "worker",
                "thread_id": "UnreadPush",
                "body": "Please review PR",
                "notify_if_unread_after_seconds": 15
            }),
        )
        .await;
    let unread_msg_id = sent_unread["message"]["id"].as_i64().unwrap();

    clock.advance_secs(15);
    let enqueued_unread = server
        .broker
        .process_due_unread_alerts(clock.now_ms().unwrap())
        .await
        .unwrap();
    assert_eq!(enqueued_unread, 1);

    let unread_event = tokio::time::timeout(Duration::from_secs(3), sse_rx.recv())
        .await
        .expect("Claude SSE stream must receive unread_timeout_alert")
        .expect("SSE channel closed");
    assert_eq!(
        unread_event["params"]["meta"][ALERT_META_KIND_KEY],
        ALERT_KIND_UNREAD_TIMEOUT
    );
    assert_eq!(
        unread_event["params"]["meta"][ALERT_META_ORIGINAL_MESSAGE_ID_KEY],
        unread_msg_id.to_string()
    );
    assert_eq!(
        unread_event["params"]["meta"][ALERT_META_ORIGINAL_TO_SESSION_KEY],
        "worker"
    );
    let unread_content = unread_event["params"]["content"].as_str().unwrap();
    assert!(
        unread_content.contains("Unread after 15s:") && unread_content.contains("UnreadPush"),
        "unexpected Claude Channel unread alert content: {unread_content:?}"
    );

    // 2. Ack-timeout alert pushed over Claude Channel.
    let sent_ack = claude
        .call_tool(
            "send",
            json!({
                "to_session": "worker",
                "thread_id": "AckPush",
                "body": "Run deploy",
                "require_ack": true,
                "ack_timeout_seconds": 20
            }),
        )
        .await;
    let ack_msg_id = sent_ack["message"]["id"].as_i64().unwrap();
    // Worker drains pending messages and starts the ack-tracked task.
    let _ = worker
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    worker
        .call_tool(
            "ack",
            json!({ "message_id": ack_msg_id, "status": "started" }),
        )
        .await;

    clock.advance_secs(21);
    let enqueued_ack = server
        .broker
        .process_due_ack_expiry_alerts(clock.now_ms().unwrap())
        .await
        .unwrap();
    assert_eq!(enqueued_ack, 1);

    let ack_event = tokio::time::timeout(Duration::from_secs(3), sse_rx.recv())
        .await
        .expect("Claude SSE stream must receive ack_timeout_alert")
        .expect("SSE channel closed");
    assert_eq!(
        ack_event["params"]["meta"][ALERT_META_KIND_KEY],
        ALERT_KIND_ACK_TIMEOUT
    );
    assert_eq!(
        ack_event["params"]["meta"][ALERT_META_ORIGINAL_MESSAGE_ID_KEY],
        ack_msg_id.to_string()
    );
    let ack_content = ack_event["params"]["content"].as_str().unwrap();
    assert!(
        ack_content.contains("Ack lease expired") && ack_content.contains("AckPush"),
        "unexpected Claude Channel ack alert content: {ack_content:?}"
    );

    // 3. CLI `wait` renders both unread-timeout and ack-timeout alerts cleanly.
    let sent_cli_ack = cli_sender
        .call_tool(
            "send",
            json!({
                "to_session": "worker",
                "thread_id": "CliAck",
                "body": "CLI ack task",
                "require_ack": true,
                "ack_timeout_seconds": 12
            }),
        )
        .await;
    let cli_ack_id = sent_cli_ack["message"]["id"].as_i64().unwrap();
    let _ = worker
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    worker
        .call_tool(
            "ack",
            json!({ "message_id": cli_ack_id, "status": "started" }),
        )
        .await;

    cli_sender
        .call_tool(
            "send",
            json!({
                "to_session": "worker",
                "thread_id": "CliUnread",
                "body": "CLI unread task",
                "notify_if_unread_after_seconds": 10
            }),
        )
        .await;

    clock.advance_secs(15);
    assert_eq!(
        server
            .broker
            .process_due_unread_alerts(clock.now_ms().unwrap())
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        server
            .broker
            .process_due_ack_expiry_alerts(clock.now_ms().unwrap())
            .await
            .unwrap(),
        1
    );

    let cli_wait_out = crate::common::agentelegraph_tokio_cmd()
        .args([
            "wait",
            "--session",
            "cli-sender",
            "--secret",
            &cli_secret,
            "--timeout",
            "0",
            "--port",
            &port,
        ])
        .output()
        .await
        .unwrap();
    assert!(
        cli_wait_out.status.success(),
        "CLI wait alert render failed: {}",
        String::from_utf8_lossy(&cli_wait_out.stderr)
    );
    let cli_stdout = String::from_utf8_lossy(&cli_wait_out.stdout);
    assert!(
        cli_stdout.contains("Unread after") && cli_stdout.contains("CliUnread"),
        "expected unread-timeout alert in CLI wait output, got: {cli_stdout:?}"
    );
    assert!(
        cli_stdout.contains("Ack lease expired") && cli_stdout.contains("CliAck"),
        "expected ack-timeout alert in CLI wait output, got: {cli_stdout:?}"
    );

    sse_reader.abort();
    server.stop().await;
}

#[tokio::test]
async fn e2e_alerts_suppress_send_only_revoked_delivered_expired_and_dedup_across_restart() {
    use std::sync::Arc;

    use agentelegraph::broker::{BrokerOptions, Clock, ManualClock};
    use agentelegraph::core::{
        ALERT_KIND_UNREAD_TIMEOUT, ALERT_META_KIND_KEY, ALERT_META_ORIGINAL_MESSAGE_ID_KEY,
    };

    let dir = tempdir().unwrap();
    let db_path = dir.path().join("alerts-suppress-restart.sqlite3");
    let clock = ManualClock::from_millis(1_700_000_000_000).unwrap();

    let make_server = |clock: ManualClock| {
        let db_path = db_path.clone();
        async move {
            let flags = FlagOverrides {
                host: Some("127.0.0.1".to_owned()),
                port: Some(7337),
                db_path: Some(db_path.display().to_string()),
                ttl_seconds: Some(30),
                ..FlagOverrides::default()
            };
            let config = load_config(None, &BTreeMap::new(), &flags).unwrap().config;
            let options = BrokerOptions::new(config.sessions.clone(), config.display.clone())
                .with_messages_config(config.messages.clone())
                .with_clock(Arc::new(clock));
            TestServer::start_with_config(
                &db_path,
                config,
                Some(DEFAULT_SSE_KEEP_ALIVE),
                options,
                false,
            )
            .await
        }
    };

    let server = make_server(clock.clone()).await;

    let mut send_only = McpHttpClient::connect(&server.base_url, "send-only").await;
    let mut normal = McpHttpClient::connect(&server.base_url, "normal").await;
    let mut expiring = McpHttpClient::connect(&server.base_url, "expiring").await;
    let mut recipient = McpHttpClient::connect(&server.base_url, "recipient").await;

    send_only
        .call_tool(
            "register",
            json!({
                "session_id": "send-only",
                "vendor": "codex",
                "workspace": "/repo/app",
                "mode": "send-only"
            }),
        )
        .await;
    let normal_reg = normal
        .call_tool(
            "register",
            json!({
                "session_id": "normal",
                "vendor": "antigravity",
                "workspace": "/repo/app",
                "mode": "listen"
            }),
        )
        .await;
    let normal_secret = normal_reg["session_secret"].as_str().unwrap().to_owned();
    expiring
        .call_tool(
            "register",
            json!({
                "session_id": "expiring",
                "vendor": "antigravity",
                "workspace": "/repo/app",
                "mode": "listen"
            }),
        )
        .await;
    let recipient_reg = recipient
        .call_tool(
            "register",
            json!({
                "session_id": "recipient",
                "vendor": "codex",
                "workspace": "/repo/app",
                "mode": "listen"
            }),
        )
        .await;
    let recipient_secret = recipient_reg["session_secret"].as_str().unwrap().to_owned();

    // 1. `send-only` sender must have unread alerts suppressed.
    send_only
        .call_tool(
            "send",
            json!({
                "to_session": "recipient",
                "body": "from send-only",
                "notify_if_unread_after_seconds": 5
            }),
        )
        .await;

    // 2. Delivered message before deadline must have unread alerts suppressed.
    normal
        .call_tool(
            "send",
            json!({
                "to_session": "recipient",
                "body": "delivered before deadline",
                "notify_if_unread_after_seconds": 5
            }),
        )
        .await;
    let _ = recipient
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;

    // 3. Revoked message before deadline must have unread alerts suppressed.
    let revoked_sent = normal
        .call_tool(
            "send",
            json!({
                "to_session": "recipient",
                "body": "revoked before deadline",
                "notify_if_unread_after_seconds": 5
            }),
        )
        .await;
    let revoked_id = revoked_sent["message"]["id"].as_i64().unwrap();
    normal
        .call_tool("revoke", json!({ "message_id": revoked_id }))
        .await;

    // 4. Active pending message from `normal` (eligible) + pending message from `expiring` (due after TTL).
    let active_sent = normal
        .call_tool(
            "send",
            json!({
                "to_session": "recipient",
                "thread_id": "EligibleAlert",
                "body": "stays pending",
                "notify_if_unread_after_seconds": 5
            }),
        )
        .await;
    let active_id = active_sent["message"]["id"].as_i64().unwrap();
    expiring
        .call_tool(
            "send",
            json!({
                "to_session": "recipient",
                "body": "sender will expire before alert",
                "notify_if_unread_after_seconds": 40
            }),
        )
        .await;

    // Advance 6s: only `active_sent` is eligible.
    clock.advance_secs(6);
    assert_eq!(
        server
            .broker
            .process_due_unread_alerts(clock.now_ms().unwrap())
            .await
            .unwrap(),
        1
    );
    let send_only_drain = send_only
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    assert!(send_only_drain["messages"].as_array().unwrap().is_empty());

    let normal_drain = normal
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    let normal_msgs = normal_drain["messages"].as_array().unwrap();
    assert_eq!(normal_msgs.len(), 1);
    assert_eq!(
        normal_msgs[0]["metadata"][ALERT_META_KIND_KEY],
        ALERT_KIND_UNREAD_TIMEOUT
    );
    assert_eq!(
        normal_msgs[0]["metadata"][ALERT_META_ORIGINAL_MESSAGE_ID_KEY],
        active_id.to_string()
    );

    // Advance 40s (total 46s > 30s TTL): `expiring` is now stale/expired -> alert suppressed.
    clock.advance_secs(40);
    assert_eq!(
        server
            .broker
            .process_due_unread_alerts(clock.now_ms().unwrap())
            .await
            .unwrap(),
        0
    );

    // Restart broker on the same SQLite DB & clock: already-claimed alerts must NOT re-fire.
    server.stop().await;
    let restarted = make_server(clock.clone()).await;
    assert_eq!(
        restarted
            .broker
            .process_due_unread_alerts(clock.now_ms().unwrap())
            .await
            .unwrap(),
        0
    );

    // Verify ack-timeout alert deduplication across restart as well.
    let mut normal2 = McpHttpClient::connect(&restarted.base_url, "normal-2").await;
    normal2
        .call_tool(
            "register",
            json!({
                "session_id": "normal",
                "session_secret": normal_secret,
                "vendor": "antigravity",
                "workspace": "/repo/app",
                "mode": "listen"
            }),
        )
        .await;
    let mut recipient2 = McpHttpClient::connect(&restarted.base_url, "recipient-2").await;
    recipient2
        .call_tool(
            "register",
            json!({
                "session_id": "recipient",
                "session_secret": recipient_secret,
                "vendor": "codex",
                "workspace": "/repo/app",
                "mode": "listen"
            }),
        )
        .await;

    let ack_sent = normal2
        .call_tool(
            "send",
            json!({
                "to_session": "recipient",
                "thread_id": "AckDedup",
                "body": "ack dedup check",
                "require_ack": true,
                "ack_timeout_seconds": 10
            }),
        )
        .await;
    let ack_id = ack_sent["message"]["id"].as_i64().unwrap();
    let _ = recipient2
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    recipient2
        .call_tool("ack", json!({ "message_id": ack_id, "status": "started" }))
        .await;

    clock.advance_secs(11);
    assert_eq!(
        restarted
            .broker
            .process_due_ack_expiry_alerts(clock.now_ms().unwrap())
            .await
            .unwrap(),
        1
    );
    let _ = normal2
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;

    restarted.stop().await;
    let restarted2 = make_server(clock.clone()).await;
    assert_eq!(
        restarted2
            .broker
            .process_due_ack_expiry_alerts(clock.now_ms().unwrap())
            .await
            .unwrap(),
        0,
        "ack_timeout_alert must be deduplicated across broker restart"
    );

    restarted2.stop().await;
}
