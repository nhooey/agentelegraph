use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use serde_json::json;
use tempfile::tempdir;
use tokio::process::Command as TokioCommand;

use agentelegraph::broker::ResolvedStaticIdentity;
use agentelegraph::client::{BrokerClient, DEFAULT_CLIENT_TIMEOUT};
use agentelegraph::core::{
    DeliveryState, MessageFilter, Query, QueryResponse, QuerySort, SessionId, SessionSecret,
};
use agentelegraph::protocol::http::{HEADER_SESSION_ID, HEADER_SESSION_SECRET, SendMessageParams};

use super::support::{McpHttpClient, TestServer};

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_agentelegraph")
}

#[tokio::test]
async fn e2e_vendor_switch_conversation_history_across_register_http_cli_and_sqlite_restart() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("history_e2e.sqlite3");

    let hank_id = SessionId::parse("hank").unwrap();
    let hank_secret = SessionSecret::parse("hank-permanent-secret-01").unwrap();
    let make_options = || {
        let static_identities = BTreeMap::from([(
            hank_id.clone(),
            ResolvedStaticIdentity {
                secret: hank_secret.clone(),
                secret_env: None,
                allow_takeover: true,
                description: Some("Permanent Hank".to_owned()),
                roles: BTreeSet::new(),
                wake: None,
            },
        )]);
        TestServer::default_broker_options().with_static_identities(static_identities)
    };

    let server = TestServer::start_with_broker_options(
        &db_path,
        Some(Duration::from_secs(15)),
        make_options(),
    )
    .await;
    let http = BrokerClient::from_base_url(&server.base_url, DEFAULT_CLIENT_TIMEOUT).unwrap();
    let raw_http = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. Register hank on claude-code, plus peers agnes and eve (third party).
    let mut hank_claude = McpHttpClient::connect(&server.base_url, "hank-claude").await;
    let hank_reg = hank_claude
        .call_tool(
            "register",
            json!({
                "session_id": "hank",
                "vendor": "claude-code",
                "workspace": "/repo/claude",
                "session_secret": hank_secret.as_str(),
                "mode": "listen"
            }),
        )
        .await;
    assert_eq!(hank_reg["created"], true);
    assert!(hank_reg.get("recent_messages").is_none());

    let mut agnes = McpHttpClient::connect(&server.base_url, "agnes").await;
    let agnes_reg = agnes
        .call_tool(
            "register",
            json!({
                "session_id": "agnes",
                "vendor": "antigravity",
                "workspace": "/repo/agnes",
                "mode": "listen"
            }),
        )
        .await;
    let agnes_secret = agnes_reg["session_secret"].as_str().unwrap().to_owned();

    let mut eve = McpHttpClient::connect(&server.base_url, "eve").await;
    let eve_reg = eve
        .call_tool(
            "register",
            json!({
                "session_id": "eve",
                "vendor": "codex",
                "workspace": "/repo/eve",
                "mode": "listen"
            }),
        )
        .await;
    let eve_secret = eve_reg["session_secret"].as_str().unwrap().to_owned();

    // 2. Exchange messages between hank and agnes across two threads, plus third-party eve traffic.
    let send_msg = |from: &str, secret: &str, to: &str, thread: &str, body: &str| {
        let http = http.clone();
        let from = from.to_owned();
        let secret = secret.to_owned();
        let to = to.to_owned();
        let thread = thread.to_owned();
        let body = body.to_owned();
        async move {
            http.send_message(&SendMessageParams {
                from_session: Some(from),
                session_secret: Some(secret),
                to_session: Some(to),
                thread_id: Some(thread),
                body,
                ..SendMessageParams::default()
            })
            .await
            .unwrap()
            .body
            .unwrap()
            .data
            .message
            .unwrap()
        }
    };

    let m1 = send_msg(
        "hank",
        hank_secret.as_str(),
        "agnes",
        "Deploy",
        "ready to deploy v2?",
    )
    .await;
    let m2 = send_msg(
        "agnes",
        &agnes_secret,
        "hank",
        "Deploy",
        "yes, staging passed",
    )
    .await;
    let m3 = send_msg("agnes", &agnes_secret, "eve", "Deploy", "private eve note").await;
    let m4 = send_msg(
        "hank",
        hank_secret.as_str(),
        "agnes",
        "Notes",
        "remember changelog",
    )
    .await;
    let m5 = send_msg("agnes", &agnes_secret, "hank", "Deploy", "rolling out now").await;

    // Hank drains inbound messages on Claude Code so m2 and m5 are now `delivered`.
    let claude_drain = hank_claude
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    assert_eq!(claude_drain["messages"].as_array().unwrap().len(), 2);

    // One more message arrives for hank right before vendor switch (stays `pending`).
    let m6 = send_msg(
        "agnes",
        &agnes_secret,
        "hank",
        "Deploy",
        "rollout complete — verify metrics",
    )
    .await;

    // 3. Hank switches from claude-code to codex under the same permanent identity
    //    and recovers prior delivered + pending history via `register.include_recent_messages`.
    let mut hank_codex = McpHttpClient::connect(&server.base_url, "hank-codex").await;
    let takeover_reg = hank_codex
        .call_tool(
            "register",
            json!({
                "session_id": "hank",
                "vendor": "codex",
                "workspace": "/repo/codex",
                "session_secret": hank_secret.as_str(),
                "mode": "listen",
                "include_recent_messages": 10
            }),
        )
        .await;
    assert_eq!(takeover_reg["created"], false);
    assert_eq!(takeover_reg["session"]["vendor"], "codex");
    assert_eq!(takeover_reg["unread_count"], 1);
    let recent = takeover_reg["recent_messages"]
        .as_array()
        .expect("register must return recent_messages when include_recent_messages is set");
    let recent_ids: Vec<i64> = recent.iter().map(|m| m["id"].as_i64().unwrap()).collect();
    assert_eq!(
        recent_ids,
        vec![
            m1.id.as_i64(),
            m2.id.as_i64(),
            m4.id.as_i64(),
            m5.id.as_i64(),
            m6.id.as_i64(),
        ]
    );
    assert_eq!(recent[1]["state"], "delivered");
    assert_eq!(recent[4]["state"], "pending");
    assert!(
        recent
            .iter()
            .all(|m| m["id"].as_i64() != Some(m3.id.as_i64())),
        "third-party agnes->eve message must never appear in hank history"
    );

    // 4. POST /query enforces strict header auth for message bodies (401 missing/invalid, 403 foreign scope, no query-string secrets).
    let all_msgs_query = Query::messages(MessageFilter::default());
    let unauth = http
        .query_with_auth(&all_msgs_query, None, None)
        .await
        .unwrap();
    assert_eq!(unauth.status_code, 401);

    let invalid_secret = http
        .query_with_auth(&all_msgs_query, Some("hank"), Some("bad-secret"))
        .await
        .unwrap();
    assert_eq!(invalid_secret.status_code, 403);

    let qs_secret_no_hdr = raw_http
        .post(format!(
            "{}/query?session_id=hank&session_secret={}",
            server.base_url,
            hank_secret.as_str()
        ))
        .json(&all_msgs_query)
        .send()
        .await
        .unwrap();
    assert_eq!(qs_secret_no_hdr.status(), reqwest::StatusCode::UNAUTHORIZED);

    let qs_secret_with_hdr = raw_http
        .post(format!(
            "{}/query?session_secret={}",
            server.base_url,
            hank_secret.as_str()
        ))
        .header(HEADER_SESSION_ID, "hank")
        .header(HEADER_SESSION_SECRET, hank_secret.as_str())
        .json(&all_msgs_query)
        .send()
        .await
        .unwrap();
    assert_eq!(
        qs_secret_with_hdr.status(),
        reqwest::StatusCode::BAD_REQUEST
    );

    // 5. POST /query filtering by peer, thread_id, since_id, and limit.
    let mut deploy_query = Query::messages(MessageFilter {
        peer: Some("agnes".to_owned()),
        thread_id: Some("Deploy".to_owned()),
        ..MessageFilter::default()
    });
    deploy_query.sort = Some(QuerySort::CreatedAsc);
    deploy_query.limit = Some(10);
    let deploy_hist = http
        .query_with_auth(&deploy_query, Some("hank"), Some(hank_secret.as_str()))
        .await
        .unwrap();
    assert_eq!(deploy_hist.status_code, 200);
    let QueryResponse::Messages(deploy_msgs) = deploy_hist.body.unwrap().data else {
        panic!("expected messages view");
    };
    assert_eq!(
        deploy_msgs.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![m1.id, m2.id, m5.id, m6.id]
    );
    assert_eq!(deploy_msgs[1].state, DeliveryState::Delivered);
    assert_eq!(deploy_msgs[3].state, DeliveryState::Pending);

    // Tail limit (sort: CreatedDesc, limit: 2) returns latest 2 (m6, m5).
    let mut tail_query = Query::messages(MessageFilter {
        peer: Some("agnes".to_owned()),
        thread_id: Some("Deploy".to_owned()),
        ..MessageFilter::default()
    });
    tail_query.sort = Some(QuerySort::CreatedDesc);
    tail_query.limit = Some(2);
    let QueryResponse::Messages(mut tail_two) = http
        .query_with_auth(&tail_query, Some("hank"), Some(hank_secret.as_str()))
        .await
        .unwrap()
        .body
        .unwrap()
        .data
    else {
        panic!("expected messages view");
    };
    tail_two.reverse();
    assert_eq!(
        tail_two.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![m5.id, m6.id]
    );

    // Cursor pagination (since_id: Some(m1), limit: 2) defaults to IdAsc and returns earliest 2 after m1.
    let mut paged_query = Query::messages(MessageFilter {
        peer: Some("agnes".to_owned()),
        thread_id: Some("Deploy".to_owned()),
        since_id: Some(m1.id),
        ..MessageFilter::default()
    });
    paged_query.limit = Some(2);
    let QueryResponse::Messages(paged) = http
        .query_with_auth(&paged_query, Some("hank"), Some(hank_secret.as_str()))
        .await
        .unwrap()
        .body
        .unwrap()
        .data
    else {
        panic!("expected messages view");
    };
    assert_eq!(
        paged.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![m2.id, m5.id]
    );

    // Third-party eve cannot read hank <-> agnes history.
    let eve_agnes_query = Query::messages(MessageFilter {
        peer: Some("agnes".to_owned()),
        ..MessageFilter::default()
    });
    let QueryResponse::Messages(eve_probe) = http
        .query_with_auth(&eve_agnes_query, Some("eve"), Some(&eve_secret))
        .await
        .unwrap()
        .body
        .unwrap()
        .data
    else {
        panic!("expected messages view");
    };
    assert_eq!(
        eve_probe.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![m3.id]
    );
    let eve_hank_query = Query::messages(MessageFilter {
        peer: Some("hank".to_owned()),
        ..MessageFilter::default()
    });
    let QueryResponse::Messages(eve_hank) = http
        .query_with_auth(&eve_hank_query, Some("eve"), Some(&eve_secret))
        .await
        .unwrap()
        .body
        .unwrap()
        .data
    else {
        panic!("expected messages view");
    };
    assert!(eve_hank.is_empty());

    // 6. CLI `agentelegraph messages` E2E against live broker (JSON, human, filters, and auth error).
    let port = server
        .base_url
        .rsplit(':')
        .next()
        .expect("base_url must include port")
        .to_owned();

    let cli_json_out = TokioCommand::new(bin_path())
        .args([
            "messages",
            "--peer",
            "agnes",
            "--thread",
            "Deploy",
            "--since-id",
            &m1.id.as_i64().to_string(),
            "--limit",
            "2",
            "--from",
            "hank",
            "--secret",
            hank_secret.as_str(),
            "--port",
            &port,
            "--json",
        ])
        .output()
        .await
        .unwrap();
    assert!(
        cli_json_out.status.success(),
        "cli messages --json failed: {}",
        String::from_utf8_lossy(&cli_json_out.stderr)
    );
    let cli_parsed: serde_json::Value = serde_json::from_slice(&cli_json_out.stdout).unwrap();
    let cli_ids: Vec<i64> = cli_parsed["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_i64().unwrap())
        .collect();
    assert_eq!(cli_ids, vec![m2.id.as_i64(), m5.id.as_i64()]);

    let cli_human_out = TokioCommand::new(bin_path())
        .args([
            "messages",
            "--peer",
            "agnes",
            "--thread",
            "Notes",
            "--from",
            "hank",
            "--secret",
            hank_secret.as_str(),
            "--port",
            &port,
        ])
        .output()
        .await
        .unwrap();
    assert!(
        cli_human_out.status.success(),
        "cli messages human failed: {}",
        String::from_utf8_lossy(&cli_human_out.stderr)
    );
    let cli_human_text = String::from_utf8_lossy(&cli_human_out.stdout);
    assert!(cli_human_text.contains("remember changelog"));
    assert!(cli_human_text.contains("agnes"));

    let cli_unauth = TokioCommand::new(bin_path())
        .args([
            "messages",
            "--from",
            "hank",
            "--secret",
            "wrong-secret",
            "--port",
            &port,
        ])
        .output()
        .await
        .unwrap();
    assert!(
        !cli_unauth.status.success(),
        "cli messages with wrong secret must exit non-zero"
    );

    // 7. Non-destructive guarantee: m6 is still pending and drainable by hank_codex after all reads!
    let codex_drain = hank_codex
        .call_tool("wait", json!({ "timeout_seconds": 0 }))
        .await;
    let drained_msgs = codex_drain["messages"].as_array().unwrap();
    assert_eq!(drained_msgs.len(), 1);
    assert_eq!(drained_msgs[0]["id"], m6.id.as_i64());

    // 8. History survives full broker restart over SQLite WAL DB.
    server.stop().await;
    let server2 = TestServer::start_with_broker_options(
        &db_path,
        Some(Duration::from_secs(15)),
        make_options(),
    )
    .await;
    let http2 = BrokerClient::from_base_url(&server2.base_url, DEFAULT_CLIENT_TIMEOUT).unwrap();
    let mut restart_query = Query::messages(MessageFilter {
        peer: Some("agnes".to_owned()),
        ..MessageFilter::default()
    });
    restart_query.sort = Some(QuerySort::CreatedAsc);
    let after_restart = http2
        .query_with_auth(&restart_query, Some("hank"), Some(hank_secret.as_str()))
        .await
        .unwrap();
    assert_eq!(after_restart.status_code, 200);
    let QueryResponse::Messages(after_msgs) = after_restart.body.unwrap().data else {
        panic!("expected messages view");
    };
    let after_ids: Vec<i64> = after_msgs.iter().map(|m| m.id.as_i64()).collect();
    assert_eq!(
        after_ids,
        vec![
            m1.id.as_i64(),
            m2.id.as_i64(),
            m4.id.as_i64(),
            m5.id.as_i64(),
            m6.id.as_i64(),
        ]
    );

    server2.stop().await;
}

#[tokio::test]
async fn security_hardening_blocks_spoofing_redacts_query_metadata_and_validates_since_id_sort() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("spoofing-privacy-pagination.sqlite3");
    let server = TestServer::start(&db_path).await;
    let raw_http = super::support::localhost_http_client();

    // 1. Registering the reserved BROKER_SYSTEM_SESSION_ID ("_broker") is rejected with 400,
    // while normal sessions named "agentelegraph" register cleanly.
    let reserved_reg = raw_http
        .post(format!("{}/sessions/register", server.base_url))
        .json(&json!({
            "session_id": "_broker",
            "vendor": "codex",
            "workspace": "/repo"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(reserved_reg.status(), reqwest::StatusCode::BAD_REQUEST);

    let repo_name_reg = raw_http
        .post(format!("{}/sessions/register", server.base_url))
        .json(&json!({
            "session_id": "agentelegraph",
            "vendor": "codex",
            "workspace": "/repo"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(repo_name_reg.status(), reqwest::StatusCode::OK);

    // 2. Session metadata containing control characters in values is rejected with 400.
    let bad_meta_reg = raw_http
        .post(format!("{}/sessions/register", server.base_url))
        .json(&json!({
            "session_id": "alice",
            "vendor": "codex",
            "workspace": "/repo",
            "metadata": { "pane": "bad\nvalue" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_meta_reg.status(), reqwest::StatusCode::BAD_REQUEST);

    // Register valid alice and bob sessions.
    let alice_reg: serde_json::Value = raw_http
        .post(format!("{}/sessions/register", server.base_url))
        .json(&json!({
            "session_id": "alice",
            "vendor": "codex",
            "workspace": "/repo"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let alice_secret = alice_reg["session_secret"].as_str().unwrap().to_owned();

    let bob_reg: serde_json::Value = raw_http
        .post(format!("{}/sessions/register", server.base_url))
        .json(&json!({
            "session_id": "bob",
            "vendor": "codex",
            "workspace": "/repo"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bob_secret = bob_reg["session_secret"].as_str().unwrap().to_owned();

    // 3. Forged agentelegraph.* and trusted envelope metadata keys are rejected with 400.
    for key in [
        "agentelegraph.kind",
        "from_session",
        "to_session",
        "message_id",
    ] {
        let spoof_resp = raw_http
            .post(format!("{}/messages/send", server.base_url))
            .json(&json!({
                "from_session": "alice",
                "session_secret": alice_secret,
                "to_session": "bob",
                "body": "spoof attempt",
                "metadata": { key: "forged" }
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            spoof_resp.status(),
            reqwest::StatusCode::BAD_REQUEST,
            "expected 400 for reserved metadata key {key}"
        );
    }

    // Send a legitimate message with idempotency_key + metadata, drain, and ack with a note.
    let sent: serde_json::Value = raw_http
        .post(format!("{}/messages/send", server.base_url))
        .json(&json!({
            "from_session": "alice",
            "session_secret": alice_secret,
            "to_session": "bob",
            "body": "classified payload",
            "idempotency_key": "idem-private-1",
            "metadata": { "ticket": "SEC-1" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let msg_id = sent["message"]["id"].as_i64().unwrap();

    let _ = raw_http
        .post(format!("{}/messages/wait", server.base_url))
        .json(&json!({
            "session_id": "bob",
            "session_secret": bob_secret,
            "timeout_seconds": 0
        }))
        .send()
        .await
        .unwrap();

    let ack_resp = raw_http
        .post(format!("{}/messages/{msg_id}/status", server.base_url))
        .header(HEADER_SESSION_ID, "bob")
        .header(HEADER_SESSION_SECRET, bob_secret.as_str())
        .json(&json!({
            "status": "accepted",
            "note": "private ack note"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ack_resp.status(), reqwest::StatusCode::OK);

    // 4. Negative TimestampMs in POST /query fails deserialization with 400 Bad Request.
    let neg_ts = raw_http
        .post(format!("{}/query", server.base_url))
        .json(&json!({
            "view": "messages",
            "include_body": false,
            "messages": { "created_after_ms": -1 }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(neg_ts.status(), reqwest::StatusCode::BAD_REQUEST);

    // 5. include_body: false redacts body, ack_note, idempotency_key, and metadata.
    let redacted_resp = raw_http
        .post(format!("{}/query", server.base_url))
        .json(&json!({
            "view": "messages",
            "include_body": false
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(redacted_resp.status(), reqwest::StatusCode::OK);
    let redacted_json: serde_json::Value = redacted_resp.json().await.unwrap();
    let row = &redacted_json["items"][0];
    assert!(row.get("body").is_none());
    assert!(row.get("ack_note").is_none());
    assert!(row.get("idempotency_key").is_none());
    assert!(row.get("metadata").is_none());

    // 6. include_body: true without auth headers fails closed with 401 Unauthorized.
    let unauth_body = raw_http
        .post(format!("{}/query", server.base_url))
        .json(&json!({
            "view": "messages",
            "include_body": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_body.status(), reqwest::StatusCode::UNAUTHORIZED);

    // 7. since_id combined with incompatible sort fails with 400; id_asc / omitted sort succeeds.
    for bad_sort in ["created_desc", "created_asc", "age_desc"] {
        let bad_sort_resp = raw_http
            .post(format!("{}/query", server.base_url))
            .json(&json!({
                "view": "messages",
                "include_body": false,
                "messages": { "since_id": msg_id },
                "sort": bad_sort
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            bad_sort_resp.status(),
            reqwest::StatusCode::BAD_REQUEST,
            "expected 400 for since_id + sort={bad_sort}"
        );
    }

    let ok_since = raw_http
        .post(format!("{}/query", server.base_url))
        .json(&json!({
            "view": "messages",
            "include_body": false,
            "messages": { "since_id": msg_id },
            "sort": "id_asc"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_since.status(), reqwest::StatusCode::OK);

    server.stop().await;
}
