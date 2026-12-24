//! End-to-end integration tests for additive messaging grants, permanent identity roles,
//! zero-config open mode, explicit deny-all lock-down, and atomic `to_filter` broadcast
//! enforcement over real HTTP `POST /messages/send`, Streamable HTTP MCP `send_message`,
//! and WAL SQLite.

use std::collections::BTreeMap;
use std::path::Path;

use reqwest::StatusCode;
use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::tempdir;

use agentelegraph::broker::{BrokerOptions, resolve_static_identities_with};
use agentelegraph::config::{FlagOverrides, PolicyConfig, load_config};
use agentelegraph::server::DEFAULT_SSE_KEEP_ALIVE;

use super::support::{McpHttpClient, TestServer, localhost_http_client};

fn sqlite_message_count(db_path: &Path) -> i64 {
    let conn = Connection::open(db_path).unwrap();
    conn.query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))
        .unwrap()
}

fn mcp_error_text(raw: &Value) -> String {
    assert_eq!(
        raw["isError"], true,
        "expected MCP tool error result, got: {raw}"
    );
    raw["content"][0]["text"]
        .as_str()
        .expect("MCP error content must be text")
        .to_owned()
}

#[tokio::test]
async fn zero_config_open_mode_and_explicit_enforce_lockdown_over_http_mcp_and_sqlite() {
    let dir = tempdir().unwrap();

    // 1. Default zero-config (`enforce: false`, `grants: []`) stays open for direct + broadcast.
    let open_db = dir.path().join("open.sqlite3");
    let open_server = TestServer::start(&open_db).await;

    let mut open_a = McpHttpClient::connect(&open_server.base_url, "codex").await;
    open_a
        .call_tool(
            "register",
            json!({
                "session_id": "open-alice",
                "vendor": "codex",
                "workspace": "/repo",
                "supports_claude_channel": false,
                "mode": "listen"
            }),
        )
        .await;
    let mut open_b = McpHttpClient::connect(&open_server.base_url, "codex").await;
    open_b
        .call_tool(
            "register",
            json!({
                "session_id": "open-bob",
                "vendor": "codex",
                "workspace": "/repo",
                "supports_claude_channel": false,
                "mode": "listen"
            }),
        )
        .await;

    open_a
        .call_tool(
            "send",
            json!({
                "to_session": "open-bob",
                "body": "open direct works"
            }),
        )
        .await;
    open_a
        .call_tool(
            "send",
            json!({
                "to_filter": { "session_id": "open-*" },
                "min_recipients": 1,
                "max_recipients": 5,
                "body": "open broadcast works"
            }),
        )
        .await;
    assert_eq!(sqlite_message_count(&open_db), 2);
    open_server.stop().await;

    // 2. Explicit deny-all lock-down (`enforce: true`, `grants: []`) rejects all sends with 403.
    let locked_db = dir.path().join("locked.sqlite3");
    let locked_opts = TestServer::default_broker_options().with_policy(PolicyConfig {
        enforce: true,
        grants: Vec::new(),
    });
    let locked_server = TestServer::start_with_broker_options(
        &locked_db,
        Some(DEFAULT_SSE_KEEP_ALIVE),
        locked_opts,
    )
    .await;

    let mut locked_a = McpHttpClient::connect(&locked_server.base_url, "codex").await;
    let locked_a_reg = locked_a
        .call_tool(
            "register",
            json!({
                "session_id": "locked-alice",
                "vendor": "codex",
                "workspace": "/repo",
                "supports_claude_channel": false,
                "mode": "listen"
            }),
        )
        .await;
    let locked_a_secret = locked_a_reg["session_secret"].as_str().unwrap().to_owned();

    let mut locked_b = McpHttpClient::connect(&locked_server.base_url, "codex").await;
    locked_b
        .call_tool(
            "register",
            json!({
                "session_id": "locked-bob",
                "vendor": "codex",
                "workspace": "/repo",
                "supports_claude_channel": false,
                "mode": "listen"
            }),
        )
        .await;

    let http = localhost_http_client();
    let http_denied = http
        .post(format!("{}/messages/send", locked_server.base_url))
        .json(&json!({
            "from_session": "locked-alice",
            "session_secret": locked_a_secret,
            "to_session": "locked-bob",
            "body": "blocked by enforce: true"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(http_denied.status(), StatusCode::FORBIDDEN);
    let http_body: Value = http_denied.json().await.unwrap();
    let http_err = http_body["error"].as_str().unwrap();
    assert!(http_err.contains("locked-alice"));
    assert!(!http_err.contains("locked-bob"));

    let mcp_denied = locked_a
        .call_tool_raw(
            "send",
            json!({
                "to_filter": { "session_id": "locked-*" },
                "min_recipients": 1,
                "max_recipients": 5,
                "dry_run": true,
                "body": "blocked broadcast"
            }),
        )
        .await;
    let mcp_err = mcp_error_text(&mcp_denied);
    assert!(mcp_err.contains("locked-alice"));
    assert!(!mcp_err.contains("locked-bob"));
    assert_eq!(sqlite_message_count(&locked_db), 0);

    locked_server.stop().await;
}

#[tokio::test]
async fn multi_bot_additive_grants_and_roles_enforced_over_http_mcp_and_sqlite() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("policy-grants-e2e.sqlite3");

    let config_yaml = r#"
sessions:
  identities:
    hank:
      secret_env: HANK_SECRET
      roles: [coordinator]
    team-agnes:
      secret_env: AGNES_SECRET
      roles: [worker]
    team-codex:
      secret_env: CODEX_SECRET
      roles: [worker]
    team-vault:
      secret_env: VAULT_SECRET
      roles: [secrets]
policy:
  grants:
    - from: ["role:coordinator"]
      to: ["role:worker"]
      broadcast: true
    - from: ["role:coordinator"]
      to: ["ephemeral-?"]
    - from: ["role:worker"]
      to: ["role:coordinator"]
    - from: ["audit-bot"]
      to: ["role:worker"]
"#;
    let effective = load_config(
        Some((Path::new("policy.yaml"), config_yaml)),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap();

    let env_map = BTreeMap::from([
        ("HANK_SECRET".to_owned(), "hank-secret-value".to_owned()),
        ("AGNES_SECRET".to_owned(), "agnes-secret-value".to_owned()),
        ("CODEX_SECRET".to_owned(), "codex-secret-value".to_owned()),
        ("VAULT_SECRET".to_owned(), "vault-secret-value".to_owned()),
    ]);
    let resolved_identities = resolve_static_identities_with(
        &effective.config.sessions.identities,
        None,
        |var| env_map.get(var).cloned(),
        |path| std::fs::read_to_string(path),
    )
    .unwrap();

    let broker_options = BrokerOptions::new(effective.config.sessions, effective.config.display)
        .with_timing_dir(None)
        .with_static_identities(resolved_identities)
        .with_policy(effective.config.policy);
    let server = TestServer::start_with_broker_options(
        &db_path,
        Some(DEFAULT_SSE_KEEP_ALIVE),
        broker_options,
    )
    .await;

    // Register permanent role-bearing identities + dynamic peers.
    let mut hank = McpHttpClient::connect(&server.base_url, "claude-code").await;
    hank.call_tool(
        "register",
        json!({
            "session_id": "hank",
            "vendor": "claude-code",
            "workspace": "/repo/team",
            "supports_claude_channel": false,
            "session_secret": "hank-secret-value",
            "mode": "listen"
        }),
    )
    .await;

    let mut agnes = McpHttpClient::connect(&server.base_url, "antigravity").await;
    agnes
        .call_tool(
            "register",
            json!({
                "session_id": "team-agnes",
                "vendor": "antigravity",
                "workspace": "/repo/team",
                "supports_claude_channel": false,
                "session_secret": "agnes-secret-value",
                "mode": "listen"
            }),
        )
        .await;

    let mut codex = McpHttpClient::connect(&server.base_url, "codex").await;
    codex
        .call_tool(
            "register",
            json!({
                "session_id": "team-codex",
                "vendor": "codex",
                "workspace": "/repo/team",
                "supports_claude_channel": false,
                "session_secret": "codex-secret-value",
                "mode": "listen"
            }),
        )
        .await;

    let mut vault = McpHttpClient::connect(&server.base_url, "codex").await;
    vault
        .call_tool(
            "register",
            json!({
                "session_id": "team-vault",
                "vendor": "codex",
                "workspace": "/repo/team",
                "supports_claude_channel": false,
                "session_secret": "vault-secret-value",
                "mode": "listen"
            }),
        )
        .await;

    let mut ephemeral = McpHttpClient::connect(&server.base_url, "codex").await;
    ephemeral
        .call_tool(
            "register",
            json!({
                "session_id": "ephemeral-1",
                "vendor": "codex",
                "workspace": "/repo/temp",
                "supports_claude_channel": false,
                "mode": "listen"
            }),
        )
        .await;

    let mut audit = McpHttpClient::connect(&server.base_url, "codex").await;
    let audit_reg = audit
        .call_tool(
            "register",
            json!({
                "session_id": "audit-bot",
                "vendor": "codex",
                "workspace": "/repo/audit",
                "supports_claude_channel": false,
                "mode": "send-only"
            }),
        )
        .await;
    let audit_secret = audit_reg["session_secret"].as_str().unwrap().to_owned();

    let http = localhost_http_client();
    assert_eq!(sqlite_message_count(&db_path), 0);

    // 1. Unauthorized direct sends (`hank` -> `team-vault`, `team-agnes` -> `team-codex`,
    //    `audit-bot` -> `hank`) return HTTP 403 Forbidden and MCP error with zero SQLite rows
    //    and zero disclosure of unauthorized peer session IDs.
    let http_deny = http
        .post(format!("{}/messages/send", server.base_url))
        .json(&json!({
            "from_session": "hank",
            "session_secret": "hank-secret-value",
            "to_session": "team-vault",
            "body": "no grant to secrets role"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(http_deny.status(), StatusCode::FORBIDDEN);
    let http_deny_body: Value = http_deny.json().await.unwrap();
    let http_deny_err = http_deny_body["error"].as_str().unwrap();
    assert!(http_deny_err.contains("hank"), "error: {http_deny_err}");
    assert!(
        !http_deny_err.contains("team-vault"),
        "must not disclose unauthorized peer ID: {http_deny_err}"
    );

    let mcp_worker_to_worker = agnes
        .call_tool_raw(
            "send",
            json!({
                "to_session": "team-codex",
                "body": "workers cannot message each other directly"
            }),
        )
        .await;
    let worker_err = mcp_error_text(&mcp_worker_to_worker);
    assert!(worker_err.contains("team-agnes"));
    assert!(!worker_err.contains("team-codex"));
    assert_eq!(sqlite_message_count(&db_path), 0);

    // 2. Unauthorized `to_filter` broadcast (`team-agnes` and `audit-bot` have `broadcast: false`
    //    grants only) fails over HTTP (403) and MCP for BOTH `dry_run: false` and `dry_run: true`.
    for dry_run in [false, true] {
        let audit_http = http
            .post(format!("{}/messages/send", server.base_url))
            .json(&json!({
                "from_session": "audit-bot",
                "session_secret": audit_secret,
                "to_filter": { "session_id": "team-*" },
                "min_recipients": 1,
                "max_recipients": 5,
                "dry_run": dry_run,
                "body": "audit broadcast denied"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(audit_http.status(), StatusCode::FORBIDDEN);
        let audit_body: Value = audit_http.json().await.unwrap();
        let audit_err = audit_body["error"].as_str().unwrap();
        assert!(audit_err.contains("audit-bot"));
        assert!(!audit_err.contains("team-agnes"));
        assert!(!audit_err.contains("team-vault"));

        let agnes_mcp = agnes
            .call_tool_raw(
                "send",
                json!({
                    "to_filter": { "session_id": "hank" },
                    "min_recipients": 1,
                    "max_recipients": 5,
                    "dry_run": dry_run,
                    "body": "worker broadcast denied"
                }),
            )
            .await;
        let agnes_err = mcp_error_text(&agnes_mcp);
        assert!(agnes_err.contains("team-agnes"));
        assert!(!agnes_err.contains("hank"));
    }
    assert_eq!(sqlite_message_count(&db_path), 0);

    // 3. Authorized broadcaster (`hank`, `role:coordinator` -> `role:worker` with `broadcast: true`)
    //    matching a mix (`team-agnes`, `team-codex`, AND ungranted `team-vault`) fails atomically
    //    for BOTH `dry_run: false` and `dry_run: true`, writing ZERO rows and never leaking `team-vault`.
    for dry_run in [false, true] {
        let mixed_http = http
            .post(format!("{}/messages/send", server.base_url))
            .json(&json!({
                "from_session": "hank",
                "session_secret": "hank-secret-value",
                "to_filter": { "session_id": "team-*" },
                "min_recipients": 1,
                "max_recipients": 5,
                "dry_run": dry_run,
                "body": "mixed broadcast fails atomically"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(mixed_http.status(), StatusCode::FORBIDDEN);
        let mixed_body: Value = mixed_http.json().await.unwrap();
        let mixed_err = mixed_body["error"].as_str().unwrap();
        assert!(mixed_err.contains("hank"), "error: {mixed_err}");
        assert!(
            !mixed_err.contains("team-vault"),
            "must not disclose denied peer ID: {mixed_err}"
        );
        assert!(!mixed_err.contains("team-agnes"));
        assert!(!mixed_err.contains("team-codex"));

        let mixed_mcp = hank
            .call_tool_raw(
                "send",
                json!({
                    "to_filter": { "session_id": "team-*" },
                    "min_recipients": 1,
                    "max_recipients": 5,
                    "dry_run": dry_run,
                    "body": "mixed mcp broadcast fails atomically"
                }),
            )
            .await;
        let mixed_mcp_err = mcp_error_text(&mixed_mcp);
        assert!(mixed_mcp_err.contains("hank"));
        assert!(!mixed_mcp_err.contains("team-vault"));
    }
    assert_eq!(sqlite_message_count(&db_path), 0);

    // 4. Allowed direct sends across role-to-role, role-to-glob, and session-to-role succeed
    //    over HTTP (`200 OK`) and MCP.
    let role_to_role_http = http
        .post(format!("{}/messages/send", server.base_url))
        .json(&json!({
            "from_session": "hank",
            "session_secret": "hank-secret-value",
            "to_session": "team-agnes",
            "thread_id": "grant-check",
            "body": "role:coordinator -> role:worker"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(role_to_role_http.status(), StatusCode::OK);

    let role_to_glob_mcp = hank
        .call_tool(
            "send",
            json!({
                "to_session": "ephemeral-1",
                "body": "role:coordinator -> ephemeral-?"
            }),
        )
        .await;
    assert_eq!(role_to_glob_mcp["message"]["to_session"], "ephemeral-1");

    let session_to_role_http = http
        .post(format!("{}/messages/send", server.base_url))
        .json(&json!({
            "from_session": "audit-bot",
            "session_secret": audit_secret,
            "to_session": "team-codex",
            "body": "audit-bot -> role:worker"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(session_to_role_http.status(), StatusCode::OK);

    let worker_reply = agnes
        .call_tool(
            "send",
            json!({
                "to_session": "hank",
                "thread_id": "grant-check",
                "body": "role:worker -> role:coordinator"
            }),
        )
        .await;
    assert_eq!(worker_reply["message"]["to_session"], "hank");
    assert_eq!(sqlite_message_count(&db_path), 4);

    // 5. Filtered broadcast covering only `role:worker` peers (`team-agnes`, `team-codex`)
    //    succeeds for `dry_run: true` (0 rows added) and `dry_run: false` (2 rows added).
    let dry_ok = hank
        .call_tool(
            "send",
            json!({
                "to_filter": {
                    "session_id": "team-*",
                    "exclude_sessions": ["team-vault"]
                },
                "min_recipients": 1,
                "max_recipients": 5,
                "dry_run": true,
                "body": "workers preview"
            }),
        )
        .await;
    assert_eq!(dry_ok["dry_run"], true);
    assert_eq!(dry_ok["recipients_count"], 2);
    assert_eq!(sqlite_message_count(&db_path), 4);

    let live_ok = hank
        .call_tool(
            "send",
            json!({
                "to_filter": {
                    "session_id": "team-*",
                    "exclude_sessions": ["team-vault"]
                },
                "min_recipients": 1,
                "max_recipients": 5,
                "dry_run": false,
                "thread_id": "team-sync",
                "body": "workers live broadcast"
            }),
        )
        .await;
    assert_eq!(live_ok["recipients_count"], 2);
    assert_eq!(sqlite_message_count(&db_path), 6);

    // Verify vault received 0 messages, while workers & ephemeral received their granted messages.
    let vault_drain = vault
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(vault_drain["messages"].as_array().unwrap().len(), 0);

    let agnes_drain = agnes
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(agnes_drain["messages"].as_array().unwrap().len(), 2);

    let codex_drain = codex
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(codex_drain["messages"].as_array().unwrap().len(), 2);

    let ephemeral_drain = ephemeral
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(ephemeral_drain["messages"].as_array().unwrap().len(), 1);

    // 5. UnknownTargetSession under enforced policy never discloses unauthorized active peers.
    let missing_resp = http
        .post(format!("{}/messages/send", server.base_url))
        .json(&json!({
            "from_session": "hank",
            "session_secret": "hank-secret-value",
            "to_session": "ephemeral-9",
            "body": "granted glob but unregistered target"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_resp.status(), StatusCode::NOT_FOUND);
    let missing_body: Value = missing_resp.json().await.unwrap();
    let missing_err = missing_body["error"].as_str().unwrap();
    assert!(
        !missing_err.contains("team-vault"),
        "UnknownTargetSession must not disclose unauthorized peer team-vault: {missing_err}"
    );
    assert!(
        !missing_err.contains("audit-bot"),
        "UnknownTargetSession must not disclose unauthorized peer audit-bot: {missing_err}"
    );

    server.stop().await;
}
