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
async fn e2e_sparse_yaml_config_applies_custom_display_format() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("e2e-yaml-config.sqlite3");
    let config_path = dir.path().join("config.yaml");
    let user_yaml = r#"
display:
  outbound_prefix: "OUT >>"
  inbound_prefix: "IN <<"
"#;
    agentelegraph::util::fs::write_atomic(&config_path, user_yaml.as_bytes()).unwrap();

    let flags = FlagOverrides {
        host: Some("127.0.0.1".to_owned()),
        port: Some(7337),
        db_path: Some(db_path.display().to_string()),
        ..FlagOverrides::default()
    };
    let effective = load_config(Some((&config_path, user_yaml)), &BTreeMap::new(), &flags).unwrap();
    let config = effective.config;
    let store = SqliteStore::open(
        &db_path,
        config.storage.busy_timeout_ms,
        config.storage.synchronous,
    )
    .unwrap();
    let broker = BrokerService::with_display_format(
        Box::new(store),
        config.sessions.clone(),
        config.display.clone(),
    );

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
    let mut sender = McpHttpClient::connect(&base_url, "codex-sender").await;
    let mut receiver = McpHttpClient::connect(&base_url, "agy-receiver").await;

    let listed_tools = sender.list_tools().await;
    let tools = listed_tools["tools"].as_array().unwrap();
    let send_tool = tools
        .iter()
        .find(|t| t["name"] == "send_message")
        .expect("send_message tool must be listed");
    assert!(
        send_tool["description"]
            .as_str()
            .unwrap()
            .contains("OUT >> agentelegraph: Sending message"),
        "expected dynamic display.outbound_prefix in tool description, got: {}",
        send_tool["description"]
    );

    sender
        .call_tool(
            "register",
            json!({
                "session_id": "codex-yaml",
                "vendor": "codex",
                "workspace": "/workspace/agentelegraph"
            }),
        )
        .await;
    receiver
        .call_tool(
            "register",
            json!({
                "session_id": "agy-yaml",
                "vendor": "codex",
                "workspace": "/workspace/agentelegraph"
            }),
        )
        .await;

    let sent = sender
        .call_tool(
            "send_message",
            json!({
                "to_session": "agy-yaml",
                "body": "yaml display override"
            }),
        )
        .await;
    let sent_rendered = sent["rendered"].as_str().unwrap();
    let sent_lines: Vec<&str> = sent_rendered.lines().collect();
    assert!(
        sent_lines[0].starts_with("OUT >> "),
        "expected custom YAML outbound_prefix in concise confirmation, got: {sent_rendered:?}"
    );
    assert!(
        !sent_rendered.contains("yaml display override"),
        "send_message must not echo outbound body, got: {sent_rendered:?}"
    );

    let received = receiver
        .call_tool("wait_for_message", json!({ "timeout_seconds": 0 }))
        .await;
    let recv_rendered = received["rendered"].as_str().unwrap();
    let recv_lines: Vec<&str> = recv_rendered.lines().collect();
    assert!(
        recv_lines[0].starts_with("> IN << "),
        "expected custom YAML inbound_prefix inside blockquote, got: {recv_rendered:?}"
    );
    assert!(
        recv_lines[1].starts_with("> ┄"),
        "expected inner divider inside blockquote, got: {recv_rendered:?}"
    );

    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
}

#[tokio::test]
async fn e2e_long_multiline_message_preserves_newlines_and_draws_80_col_rules() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("e2e-no-wrap.sqlite3");
    let server = TestServer::start(&db_path).await;

    let mut sender = McpHttpClient::connect(&server.base_url, "agy-sender").await;
    let mut receiver = McpHttpClient::connect(&server.base_url, "codex-receiver").await;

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

    let long_sentence = "This single sentence intentionally exceeds one hundred and twenty characters so that we prove the broker never hard-wraps or breaks sender lines anywhere.";
    assert!(long_sentence.len() > 120);
    let body = format!("{long_sentence}\n\n- Second paragraph bullet preserved verbatim\n");

    let sent = sender
        .call_tool(
            "send_message",
            json!({
                "to_session": "codex-receiver",
                "thread_id": "Wrapping check",
                "body": body
            }),
        )
        .await;
    let sent_rendered = sent["rendered"].as_str().unwrap();
    let sent_lines: Vec<&str> = sent_rendered.lines().collect();
    assert!(
        sent_lines[0].starts_with("📤 ❯❯❯ 🤖·`codex-receiver`"),
        "expected concise outbound confirmation header on line 1, got: {:?}",
        sent_lines
    );
    assert!(
        !sent_rendered.contains(long_sentence),
        "send_message rendered must not echo outbound body: {:?}",
        sent_lines
    );
    assert_eq!(sent_lines[1], "");
    assert!(
        sent_lines[2].starts_with("ℹ️ 🤖·codex-receiver is not currently listening"),
        "expected idle warning on a separate paragraph, got: {:?}",
        sent_lines
    );

    let received = receiver
        .call_tool("wait_for_message", json!({ "timeout_seconds": 0 }))
        .await;
    let recv_rendered = received["rendered"].as_str().unwrap();
    let recv_lines: Vec<&str> = recv_rendered.lines().collect();
    assert_eq!(
        recv_lines.len(),
        5,
        "must not invent stray trailing lines: {recv_lines:?}"
    );
    assert!(
        recv_lines[0].starts_with("> 📩 ❮❮❮ 🤖·`agy-sender`"),
        "expected inbound header inside blockquote on line 1, got: {recv_lines:?}"
    );
    assert!(
        recv_lines[1].starts_with("> ┄"),
        "expected inner divider inside blockquote on line 2, got: {recv_lines:?}"
    );
    assert_eq!(recv_lines[2], format!("> {long_sentence}"));
    assert_eq!(recv_lines[3], ">");
    assert_eq!(
        recv_lines[4],
        "> - Second paragraph bullet preserved verbatim"
    );

    server.stop().await;
}

#[tokio::test]
async fn e2e_register_reports_humantime_duration_from_prompt_submit_hook() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("broker.db");
    let timing_dir = dir.path().join("register-timing");
    let server = TestServer::start_with_timing_dir(&db_path, &timing_dir).await;

    let mut client = McpHttpClient::connect(&server.base_url, "agy").await;

    // 1. Simulate Antigravity PreInvocation hook firing 4.2s before `register`.
    let started_at_ms = agentelegraph::util::now_unix_ms() - 4_200;
    let hook_payload = json!({
        "conversationId": "conv-e2e-1",
        "cwd": "/work/agentelegraph",
        "lastUserInput": "/agentelegraph register as \"agentelegraph\"",
        "hookEventName": "PreInvocation",
        "invocationNum": 1
    })
    .to_string();
    assert!(
        agentelegraph::hooks::antigravity::handle_prompt_submit_with_dir(
            &hook_payload,
            Some(&timing_dir),
            started_at_ms,
        )
    );

    let reg = client
        .call_tool(
            "register",
            json!({
                "session_id": "agentelegraph",
                "vendor": "codex",
                "workspace": "/work/agentelegraph"
            }),
        )
        .await;

    let duration_ms = reg["duration_ms"]
        .as_u64()
        .expect("register must return duration_ms when prompt-submit timestamp was recorded");
    assert!(
        (4_200..=15_000).contains(&duration_ms),
        "unexpected duration_ms: {duration_ms}"
    );
    assert_eq!(
        reg["rendered"].as_str(),
        Some("📡 ❯ 🤖·`agentelegraph` listening for inbound messages")
    );

    // 2. Subsequent register without a new prompt-submit timestamp omits duration_ms (consume-once).
    let reg_again = client
        .call_tool(
            "register",
            json!({
                "session_id": "agentelegraph",
                "vendor": "codex",
                "workspace": "/work/agentelegraph"
            }),
        )
        .await;
    assert!(
        reg_again.get("duration_ms").is_none(),
        "duration_ms must be omitted when no timing record is present"
    );
    assert_eq!(
        reg_again["rendered"].as_str(),
        Some("📡 ❯ 🤖·`agentelegraph` listening for inbound messages")
    );

    // 3. Single-call `wait_for_message` auto-register also consumes the timing record.
    let mut auto_client = McpHttpClient::connect(&server.base_url, "claude").await;
    let claude_hook = json!({
        "session_id": "claude-e2e-2",
        "cwd": "/work/agentelegraph",
        "hook_event_name": "UserPromptSubmit",
        "prompt": "/agentelegraph register as \"claude-auto\""
    })
    .to_string();
    assert!(agentelegraph::hooks::claude::handle_prompt_submit_with_dir(
        &claude_hook,
        Some(&timing_dir),
        agentelegraph::util::now_unix_ms() - 1_500,
    ));
    let auto_wait = auto_client
        .call_tool(
            "wait_for_message",
            json!({
                "session_id": "claude-auto",
                "vendor": "claude-code",
                "workspace": "/work/agentelegraph",
                "timeout_seconds": 0
            }),
        )
        .await;
    assert_eq!(auto_wait["timed_out"], true);
    let remaining_json = std::fs::read_dir(&timing_dir)
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("json"))
        .count();
    assert_eq!(
        remaining_json, 0,
        "wait_for_message auto-register must consume the pending timing file"
    );

    server.stop().await;
}

#[tokio::test]
async fn e2e_zero_echo_programmatic_display_contract_across_harnesses_and_policies() {
    // 1. Default `auto` policy: Antigravity, Claude Code, and OpenCode omit `rendered`
    //    with `echo_rendered: false`, while Codex keeps `echo_rendered: true` + `rendered`.
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("zero-echo-auto.sqlite3");
    let server = TestServer::start(&db_path).await;

    let mut agy = McpHttpClient::connect(&server.base_url, "agy-ze").await;
    let mut claude = McpHttpClient::connect(&server.base_url, "claude-ze").await;
    let mut opencode = McpHttpClient::connect(&server.base_url, "opencode-ze").await;
    let mut codex = McpHttpClient::connect(&server.base_url, "codex-ze").await;

    for (client, sid, vendor, expected_echo) in [
        (&mut agy, "agy-ze", "antigravity", false),
        (&mut claude, "claude-ze", "claude-code", false),
        (&mut opencode, "opencode-ze", "opencode", false),
        (&mut codex, "codex-ze", "codex", true),
    ] {
        let reg = client
            .call_tool(
                "register",
                json!({
                    "session_id": sid,
                    "vendor": vendor,
                    "workspace": "/repo/ze",
                    "mode": "on-demand"
                }),
            )
            .await;
        assert_eq!(reg["echo_rendered"], expected_echo, "vendor={vendor}");
        assert_eq!(
            reg.get("rendered").is_some(),
            expected_echo,
            "vendor={vendor} reg={reg}"
        );

        let listed = client.call_tool("list_sessions", json!({})).await;
        assert_eq!(listed["echo_rendered"], expected_echo, "vendor={vendor}");
        assert_eq!(
            listed.get("rendered").is_some(),
            expected_echo,
            "vendor={vendor} listed={listed}"
        );
    }

    // Antigravity send + revoke omit `rendered`.
    let agy_send = agy
        .call_tool(
            "send_message",
            json!({ "to_session": "codex-ze", "body": "from agy" }),
        )
        .await;
    assert_eq!(agy_send["echo_rendered"], false);
    assert!(agy_send.get("rendered").is_none());
    let agy_msg_id = agy_send["message"]["id"].as_i64().unwrap();
    let agy_revoke = agy
        .call_tool("revoke_message", json!({ "message_id": agy_msg_id }))
        .await;
    assert_eq!(agy_revoke["echo_rendered"], false);
    assert!(agy_revoke.get("rendered").is_none());

    // Codex send + revoke include `rendered` (`SkillEcho` fallback).
    let codex_send = codex
        .call_tool(
            "send_message",
            json!({ "to_session": "agy-ze", "body": "from codex" }),
        )
        .await;
    assert_eq!(codex_send["echo_rendered"], true);
    assert!(codex_send["rendered"].as_str().is_some());
    let codex_msg_id = codex_send["message"]["id"].as_i64().unwrap();
    let codex_revoke = codex
        .call_tool("revoke_message", json!({ "message_id": codex_msg_id }))
        .await;
    assert_eq!(codex_revoke["echo_rendered"], true);
    assert!(codex_revoke["rendered"].as_str().is_some());

    server.stop().await;

    // 2. Explicit `display.programmatic_render: never` restores `echo_rendered: true` for Antigravity.
    let never_cfg_path = dir.path().join("never.yaml");
    agentelegraph::util::fs::write_atomic(
        &never_cfg_path,
        b"display:\n  programmatic_render: never\n",
    )
    .unwrap();
    let never_config = load_config(
        Some((
            never_cfg_path.as_path(),
            "display:\n  programmatic_render: never\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides {
            db_path: Some(dir.path().join("never.sqlite3").display().to_string()),
            ..FlagOverrides::default()
        },
    )
    .unwrap()
    .config;
    let never_db_path = dir.path().join("never.sqlite3");
    let never_store = SqliteStore::open(
        &never_db_path,
        never_config.storage.busy_timeout_ms,
        never_config.storage.synchronous,
    )
    .unwrap();
    let never_broker = BrokerService::with_display_format(
        Box::new(never_store),
        never_config.sessions.clone(),
        never_config.display.clone(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let app = agentelegraph::server::build_router(never_broker, &never_config);
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await;
    });

    let mut agy_never = McpHttpClient::connect(&format!("http://{addr}"), "agy-never").await;
    let reg_never = agy_never
        .call_tool(
            "register",
            json!({
                "session_id": "agy-never",
                "vendor": "antigravity",
                "workspace": "/repo/ze"
            }),
        )
        .await;
    assert_eq!(reg_never["echo_rendered"], true);
    assert!(reg_never["rendered"].as_str().is_some());

    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
}

#[tokio::test]
async fn legacy_antigravity_broker_returns_echo_rendered_true_under_auto_policy() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("legacy-agy.sqlite3");
    let config = load_config(
        None,
        &BTreeMap::new(),
        &FlagOverrides {
            db_path: Some(db_path.display().to_string()),
            ..FlagOverrides::default()
        },
    )
    .unwrap()
    .config;
    let store = SqliteStore::open(
        &db_path,
        config.storage.busy_timeout_ms,
        config.storage.synchronous,
    )
    .unwrap();
    let broker = BrokerService::with_display_format(
        Box::new(store),
        config.sessions.clone(),
        config.display.clone(),
    )
    .with_antigravity_user_markdown_safe(false);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let app = agentelegraph::server::build_router(broker, &config);
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await;
    });

    let base_url = format!("http://{addr}");
    let mut alpha = McpHttpClient::connect(&base_url, "antigravity").await;
    let reg_alpha = alpha
        .call_tool(
            "register",
            json!({
                "session_id": "legacy-alpha",
                "vendor": "antigravity",
                "workspace": "/repo/legacy"
            }),
        )
        .await;
    assert_eq!(reg_alpha["echo_rendered"], true);
    assert_eq!(reg_alpha["echo_inbound_rendered"], true);
    assert!(reg_alpha["rendered"].as_str().is_some());

    let mut beta = McpHttpClient::connect(&base_url, "antigravity").await;
    beta.call_tool(
        "register",
        json!({
            "session_id": "legacy-beta",
            "vendor": "antigravity",
            "workspace": "/repo/legacy"
        }),
    )
    .await;

    let sent = alpha
        .call_tool(
            "send_message",
            json!({
                "to_session": "legacy-beta",
                "thread_id": "Check",
                "body": "hello legacy agy"
            }),
        )
        .await;
    assert_eq!(sent["echo_rendered"], true);
    assert!(sent["rendered"].as_str().unwrap().contains("legacy-beta"));

    let waited = beta
        .call_tool("wait_for_message", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(waited["echo_rendered"], true);
    assert!(
        waited["rendered"]
            .as_str()
            .unwrap()
            .contains("hello legacy agy")
    );

    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
}
