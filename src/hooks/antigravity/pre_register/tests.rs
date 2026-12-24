#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::json;
use tokio::net::TcpListener;

use super::super::state_cache::record_registration_credentials;
use super::*;

#[tokio::test]
async fn antigravity_hook_syncs_unset_title_and_blocks_mismatch() {
    let stored_title: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

    let app =
        Router::new()
            .route(
                "/product.v1.ConversationService/GetConversation",
                post(
                    |State(state): State<Arc<Mutex<Option<String>>>>| async move {
                        let title = state.lock().unwrap().clone();
                        Json(json!({
                            "id": "conv-1",
                            "annotations": { "title": title },
                            "metadata": {},
                            "state": {},
                        }))
                    },
                ),
            )
            .route(
                "/product.v1.ConversationService/UpdateConversation",
                post(
                    |State(state): State<Arc<Mutex<Option<String>>>>, Json(body): Json<Value>| async move {
                        assert_eq!(body["conversationId"], "conv-1");
                        assert!(
                            body.get("title").is_none(),
                            "UpdateConversation must send annotations.title, not top-level title"
                        );
                        if let Some(t) = body
                            .get("annotations")
                            .and_then(|a| a.get("title"))
                            .and_then(Value::as_str)
                        {
                            *state.lock().unwrap() = Some(t.to_owned());
                        }
                        Json(json!({}))
                    },
                ),
            )
            .with_state(stored_title.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let env = ConversationServiceEnv {
        ls_address: addr.to_string(),
        csrf_token: "test-token".to_owned(),
        conversation_id: "conv-1".to_owned(),
    };

    // 1. Unset title auto-syncs to requested session_id and injects conversation_id from env.
    let first_payload = json!({
        "tool_name": "agentelegraph:register",
        "tool_input": { "session_id": "agy-alpha", "vendor": "antigravity" },
    })
    .to_string();
    assert_eq!(
        evaluate_payload(&first_payload, Some(&env)).await.unwrap(),
        HookDecision::AllowWithUpdatedInput(json!({
            "session_id": "agy-alpha",
            "vendor": "antigravity",
            "conversation_id": "conv-1",
        }))
    );
    assert_eq!(stored_title.lock().unwrap().as_deref(), Some("agy-alpha"));

    // 2. Divergent session_id is denied once title is set.
    let mismatch_payload = json!({
        "tool_name": "agentelegraph:register",
        "tool_input": { "session_id": "agy-wrong" },
    })
    .to_string();
    assert!(matches!(
        evaluate_payload(&mismatch_payload, Some(&env))
            .await
            .unwrap(),
        HookDecision::Deny { .. }
    ));

    // 3. Antigravity protojson `toolCall` with `call_mcp_tool` works for plugin-prefixed and raw broker keys.
    for server_name in [
        "agentelegraph_broker",
        "agentelegraph_agentelegraph",
        "agentelegraph",
        "broker",
    ] {
        let call_mcp_match = json!({
            "toolCall": {
                "id": "toolu_01",
                "name": "call_mcp_tool",
                "args": {
                    "ServerName": server_name,
                    "ToolName": "register",
                    "Arguments": { "session_id": "agy-alpha", "vendor": "antigravity" }
                }
            }
        })
        .to_string();
        assert_eq!(
            evaluate_payload(&call_mcp_match, Some(&env)).await.unwrap(),
            HookDecision::AllowWithUpdatedInput(json!({
                "ServerName": server_name,
                "ToolName": "register",
                "Arguments": {
                    "session_id": "agy-alpha",
                    "vendor": "antigravity",
                    "conversation_id": "conv-1",
                }
            })),
            "ServerName={server_name} must enforce parity and allow matching title"
        );

        let call_mcp_mismatch = json!({
            "toolCall": {
                "id": "toolu_02",
                "name": "call_mcp_tool",
                "args": {
                    "ServerName": server_name,
                    "ToolName": "register",
                    "Arguments": { "session_id": "agy-wrong" }
                }
            }
        })
        .to_string();
        assert!(
            matches!(
                evaluate_payload(&call_mcp_mismatch, Some(&env))
                    .await
                    .unwrap(),
                HookDecision::Deny { .. }
            ),
            "ServerName={server_name} must deny divergent session_id"
        );
    }

    // Unrelated servers (including similarly named prefixes like `brokerage`) are ignored.
    for ignored_server in ["brokerage", "other_server"] {
        let call_mcp_ignored = json!({
            "toolCall": {
                "id": "toolu_03",
                "name": "call_mcp_tool",
                "args": {
                    "ServerName": ignored_server,
                    "ToolName": "register",
                    "Arguments": { "session_id": "agy-wrong" }
                }
            }
        })
        .to_string();
        assert_eq!(
            evaluate_payload(&call_mcp_ignored, Some(&env))
                .await
                .unwrap(),
            HookDecision::Allow,
            "ServerName={ignored_server} should not be treated as agentelegraph broker"
        );
    }

    let call_mcp_other = json!({
        "toolCall": {
            "id": "toolu_02",
            "name": "call_mcp_tool",
            "args": {
                "ServerName": "agentelegraph",
                "ToolName": "query",
                "Arguments": {}
            }
        }
    })
    .to_string();
    assert_eq!(
        evaluate_payload(&call_mcp_other, Some(&env)).await.unwrap(),
        HookDecision::Allow
    );
}

#[tokio::test]
async fn antigravity_hook_degrades_gracefully_on_conversation_service_rpc_errors() {
    let app = Router::new()
        .route(
            "/product.v1.ConversationService/GetConversation",
            post(|| async { Json(json!({ "id": "conv-1", "annotations": { "title": null } })) }),
        )
        .route(
            "/product.v1.ConversationService/UpdateConversation",
            post(|| async { axum::http::StatusCode::INTERNAL_SERVER_ERROR }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let state_dir = tempfile::tempdir().unwrap();
    let env = ConversationServiceEnv {
        ls_address: addr.to_string(),
        csrf_token: "test-token".to_owned(),
        conversation_id: "conv-1".to_owned(),
    };

    let payload = json!({
        "conversationId": "conv-1",
        "tool_name": "agentelegraph:register",
        "tool_input": { "session_id": "agy-alpha" },
    })
    .to_string();
    // Non-2xx UpdateConversation degrades cleanly (fail-open) without persisting an unconfirmed title.
    let outcome =
        evaluate_pre_register_with_state(&payload, Some(&env), Some(state_dir.path()), None, 1_000)
            .await
            .expect("UpdateConversation HTTP error must degrade fail-open");
    assert_eq!(
        outcome.decision,
        HookDecision::AllowWithUpdatedInput(json!({
            "session_id": "agy-alpha",
            "vendor": "antigravity",
            "conversation_id": "conv-1",
        }))
    );
    assert!(load_conversation_state(state_dir.path(), "conv-1").is_none());
    server.abort();

    // Unreachable GetConversation degrades to cached state (injecting cached secret + enforcing cached title).
    record_conversation_title(state_dir.path(), "conv-2", "agy-cached", 1_000).unwrap();
    record_registration_credentials(
        state_dir.path(),
        "conv-2",
        "agy-cached",
        "sec-cached-fallback",
        1_000,
    )
    .unwrap();
    let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_addr = closed_listener.local_addr().unwrap();
    drop(closed_listener);
    let broken_env = ConversationServiceEnv {
        ls_address: closed_addr.to_string(),
        csrf_token: "test-token".to_owned(),
        conversation_id: "conv-2".to_owned(),
    };
    let cached_payload = json!({
        "conversationId": "conv-2",
        "tool_name": "agentelegraph:register",
        "tool_input": {},
    })
    .to_string();
    let fallback_outcome = evaluate_pre_register_with_state(
        &cached_payload,
        Some(&broken_env),
        Some(state_dir.path()),
        None,
        2_000,
    )
    .await
    .expect("GetConversation HTTP error must degrade to cached fallback");
    assert_eq!(
        fallback_outcome.decision,
        HookDecision::AllowWithUpdatedInput(json!({
            "session_id": "agy-cached",
            "session_secret": "sec-cached-fallback",
            "vendor": "antigravity",
            "conversation_id": "conv-2",
        }))
    );
}

#[tokio::test]
async fn antigravity_hook_allows_when_conversation_service_env_is_absent() {
    assert_eq!(ConversationServiceEnv::from_parts(None, None, None), None);
    assert_eq!(
        ConversationServiceEnv::from_parts(Some("127.0.0.1:1234"), None, Some("conv-1")),
        None
    );
    assert_eq!(
        ConversationServiceEnv::from_parts(Some("  "), Some("tok"), Some("conv-1")),
        None
    );

    let payload = json!({
        "conversationId": "conv-1",
        "toolCall": {
            "id": "toolu_01",
            "name": "call_mcp_tool",
            "args": {
                "ServerName": "agentelegraph_agentelegraph",
                "ToolName": "register",
                "Arguments": { "session_id": "agentelegraph", "vendor": "antigravity" }
            }
        }
    })
    .to_string();

    let decision = evaluate_payload(&payload, None).await.unwrap();
    assert_eq!(
        decision,
        HookDecision::AllowWithUpdatedInput(json!({
            "ServerName": "agentelegraph_agentelegraph",
            "ToolName": "register",
            "Arguments": {
                "session_id": "agentelegraph",
                "vendor": "antigravity",
                "conversation_id": "conv-1",
            }
        }))
    );
    assert_eq!(
        decision.to_antigravity_pre_tool_use_json(),
        json!({
            "decision": "allow",
            "overwrite": {
                "ServerName": "agentelegraph_agentelegraph",
                "ToolName": "register",
                "Arguments": {
                    "session_id": "agentelegraph",
                    "vendor": "antigravity",
                    "conversation_id": "conv-1",
                }
            }
        })
    );

    // Without conversationId in payload or env, returns plain Allow.
    let no_conv_payload = json!({
        "toolCall": {
            "id": "toolu_01",
            "name": "call_mcp_tool",
            "args": {
                "ServerName": "agentelegraph_agentelegraph",
                "ToolName": "register",
                "Arguments": { "session_id": "agentelegraph", "vendor": "antigravity" }
            }
        }
    })
    .to_string();
    let plain_decision = evaluate_payload(&no_conv_payload, None).await.unwrap();
    assert_eq!(plain_decision, HookDecision::Allow);
    assert_eq!(
        plain_decision.to_antigravity_pre_tool_use_json(),
        json!({ "decision": "allow" })
    );
}

#[test]
fn decide_title_sync_action_covers_all_title_and_requested_combinations() {
    assert_eq!(
        decide_title_sync_action(None, Some("agy-alpha")),
        TitleSyncAction::SetInitialTitle("agy-alpha".to_owned())
    );
    assert_eq!(
        decide_title_sync_action(Some("   "), Some("  agy-alpha  ")),
        TitleSyncAction::SetInitialTitle("agy-alpha".to_owned())
    );
    assert_eq!(
        decide_title_sync_action(None, None),
        TitleSyncAction::ValidateParity
    );
    assert_eq!(
        decide_title_sync_action(None, Some("   ")),
        TitleSyncAction::ValidateParity
    );
    assert_eq!(
        decide_title_sync_action(Some("existing"), None),
        TitleSyncAction::ValidateParity
    );
    assert_eq!(
        decide_title_sync_action(Some("existing"), Some("existing")),
        TitleSyncAction::ValidateParity
    );
    assert_eq!(
        decide_title_sync_action(Some("existing"), Some("different")),
        TitleSyncAction::ValidateParity
    );
}

#[tokio::test]
async fn evaluate_pre_register_resolves_title_on_allow_and_omits_on_deny_or_other_tool() {
    // Without ConversationServiceEnv, register still resolves the requested session_id.
    let register_payload = json!({
        "toolCall": {
            "id": "toolu_01",
            "name": "call_mcp_tool",
            "args": {
                "ServerName": "agentelegraph_broker",
                "ToolName": "register",
                "Arguments": { "session_id": "agentelegraph: renamed", "vendor": "antigravity" }
            }
        }
    })
    .to_string();
    let no_env = evaluate_pre_register(&register_payload, None)
        .await
        .unwrap();
    assert_eq!(
        no_env,
        PreRegisterOutcome {
            decision: HookDecision::Allow,
            resolved_title: Some("agentelegraph: renamed".to_owned()),
        }
    );

    // Non-register tools yield no title to sync.
    let other_payload = json!({
        "toolCall": {
            "id": "toolu_02",
            "name": "call_mcp_tool",
            "args": {
                "ServerName": "agentelegraph_broker",
                "ToolName": "query",
                "Arguments": {}
            }
        }
    })
    .to_string();
    let other = evaluate_pre_register(&other_payload, None).await.unwrap();
    assert_eq!(
        other,
        PreRegisterOutcome {
            decision: HookDecision::Allow,
            resolved_title: None,
        }
    );
}

#[tokio::test]
async fn pre_register_enforces_cached_title_parity_when_env_absent_and_allows_brand_new() {
    let state_dir = tempfile::tempdir().unwrap();

    // Brand-new conversation (no cached state yet): allowed cleanly without false-blocking.
    let new_conv_payload = json!({
        "conversationId": "conv-brand-new",
        "toolCall": {
            "name": "call_mcp_tool",
            "args": {
                "ServerName": "agentelegraph_broker",
                "ToolName": "register",
                "Arguments": { "session_id": "first-name", "vendor": "antigravity" }
            }
        }
    })
    .to_string();
    let new_out = evaluate_pre_register_with_state(
        &new_conv_payload,
        None,
        Some(state_dir.path()),
        None,
        1_000,
    )
    .await
    .unwrap();
    assert_eq!(
        new_out.decision,
        HookDecision::AllowWithUpdatedInput(json!({
            "ServerName": "agentelegraph_broker",
            "ToolName": "register",
            "Arguments": {
                "session_id": "first-name",
                "vendor": "antigravity",
                "conversation_id": "conv-brand-new",
            }
        }))
    );
    assert_eq!(new_out.resolved_title.as_deref(), Some("first-name"));

    // Persist cached title for conv-compacted, then verify drifted session_id is denied when env is None.
    record_conversation_title(state_dir.path(), "conv-compacted", "agy-real", 1_500).unwrap();

    let drifted_payload = json!({
        "conversationId": "conv-compacted",
        "toolCall": {
            "name": "call_mcp_tool",
            "args": {
                "ServerName": "agentelegraph_broker",
                "ToolName": "register",
                "Arguments": { "session_id": "agy-guessed" }
            }
        }
    })
    .to_string();
    let drifted = evaluate_pre_register_with_state(
        &drifted_payload,
        None,
        Some(state_dir.path()),
        None,
        2_000,
    )
    .await
    .unwrap();
    match drifted.decision {
        HookDecision::Deny { reason } => {
            assert!(reason.contains("agy-guessed"), "got: {reason}");
            assert!(reason.contains("agy-real"), "got: {reason}");
            assert!(
                reason.contains("agentelegraph session-title --ensure"),
                "got: {reason}"
            );
        }
        HookDecision::Allow | HookDecision::AllowWithUpdatedInput(_) => {
            panic!("expected Deny on drifted session_id against cached title");
        }
    }
    assert_eq!(drifted.resolved_title, None);

    // Matching session_id against cached title is allowed (also works via env conversation_id fallback).
    let matching_payload = json!({
        "tool_name": "mcp_agentelegraph_broker_register",
        "tool_input": { "session_id": "agy-real", "vendor": "antigravity" }
    })
    .to_string();
    let matched = evaluate_pre_register_with_state(
        &matching_payload,
        None,
        Some(state_dir.path()),
        Some("conv-compacted"),
        2_500,
    )
    .await
    .unwrap();
    assert_eq!(
        matched.decision,
        HookDecision::AllowWithUpdatedInput(json!({
            "session_id": "agy-real",
            "vendor": "antigravity",
            "conversation_id": "conv-compacted",
        }))
    );
    assert_eq!(matched.resolved_title.as_deref(), Some("agy-real"));
}

#[tokio::test]
async fn pre_register_prefers_live_conversation_service_over_stale_cache() {
    let state_dir = tempfile::tempdir().unwrap();
    record_conversation_title(state_dir.path(), "conv-live", "stale-cached-title", 1_000).unwrap();

    let app = Router::new().route(
        "/product.v1.ConversationService/GetConversation",
        post(|| async {
            Json(json!({
                "id": "conv-live",
                "annotations": { "title": "live-renamed-title" },
            }))
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let env = ConversationServiceEnv {
        ls_address: addr.to_string(),
        csrf_token: "tok".to_owned(),
        conversation_id: "conv-live".to_owned(),
    };

    // Stale cached name is rejected because live ConversationService has a newer title.
    let stale_payload = json!({
        "conversationId": "conv-live",
        "tool_name": "agentelegraph:register",
        "tool_input": { "session_id": "stale-cached-title" }
    })
    .to_string();
    let stale_out = evaluate_pre_register_with_state(
        &stale_payload,
        Some(&env),
        Some(state_dir.path()),
        None,
        2_000,
    )
    .await
    .unwrap();
    assert!(matches!(stale_out.decision, HookDecision::Deny { .. }));

    // Live title is allowed and refreshes the cached title on disk.
    let live_payload = json!({
        "conversationId": "conv-live",
        "tool_name": "agentelegraph:register",
        "tool_input": { "session_id": "live-renamed-title", "vendor": "antigravity" }
    })
    .to_string();
    let live_out = evaluate_pre_register_with_state(
        &live_payload,
        Some(&env),
        Some(state_dir.path()),
        None,
        3_000,
    )
    .await
    .unwrap();
    assert_eq!(
        live_out.decision,
        HookDecision::AllowWithUpdatedInput(json!({
            "session_id": "live-renamed-title",
            "vendor": "antigravity",
            "conversation_id": "conv-live",
        }))
    );
    assert_eq!(
        live_out.resolved_title.as_deref(),
        Some("live-renamed-title")
    );
    let refreshed = load_conversation_state(state_dir.path(), "conv-live").unwrap();
    assert_eq!(refreshed.title.as_deref(), Some("live-renamed-title"));
}

#[tokio::test]
async fn pre_register_injects_cached_secret_for_register_and_wait() {
    let state_dir = tempfile::tempdir().unwrap();
    record_conversation_title(state_dir.path(), "conv-sec", "agy-peer", 1_000).unwrap();
    record_registration_credentials(
        state_dir.path(),
        "conv-sec",
        "agy-peer",
        "sec-cached-999",
        1_500,
    )
    .unwrap();

    // 1. Direct register call omitting session_secret gets updatedInput with session_secret.
    let direct_register = json!({
        "conversationId": "conv-sec",
        "tool_name": "mcp_agentelegraph_broker_register",
        "tool_input": {
            "session_id": "agy-peer",
            "vendor": "antigravity",
            "workspace": "/work/repo"
        }
    })
    .to_string();
    let direct_out = evaluate_pre_register_with_state(
        &direct_register,
        None,
        Some(state_dir.path()),
        None,
        2_000,
    )
    .await
    .unwrap();
    assert_eq!(
        direct_out.decision,
        HookDecision::AllowWithUpdatedInput(json!({
            "session_id": "agy-peer",
            "vendor": "antigravity",
            "workspace": "/work/repo",
            "session_secret": "sec-cached-999",
            "conversation_id": "conv-sec",
        }))
    );
    assert_eq!(
        direct_out.decision.to_antigravity_pre_tool_use_json(),
        json!({
            "decision": "allow",
            "overwrite": {
                "session_id": "agy-peer",
                "vendor": "antigravity",
                "workspace": "/work/repo",
                "session_secret": "sec-cached-999",
                "conversation_id": "conv-sec",
            }
        })
    );

    // 2. call_mcp_tool register call injects missing vendor and session_secret inside Arguments.
    let wrapped_register = json!({
        "conversationId": "conv-sec",
        "toolCall": {
            "name": "call_mcp_tool",
            "args": {
                "ServerName": "agentelegraph_broker",
                "ToolName": "register",
                "Arguments": { "session_id": "agy-peer", "mode": "listen" }
            }
        }
    })
    .to_string();
    let wrapped_out = evaluate_pre_register_with_state(
        &wrapped_register,
        None,
        Some(state_dir.path()),
        None,
        2_500,
    )
    .await
    .unwrap();
    assert_eq!(
        wrapped_out.decision,
        HookDecision::AllowWithUpdatedInput(json!({
            "ServerName": "agentelegraph_broker",
            "ToolName": "register",
            "Arguments": {
                "session_id": "agy-peer",
                "mode": "listen",
                "vendor": "antigravity",
                "session_secret": "sec-cached-999",
                "conversation_id": "conv-sec",
            }
        }))
    );

    // 3. Explicit non-empty fields are not overwritten (returns plain Allow when complete).
    let explicit_secret = json!({
        "conversationId": "conv-sec",
        "tool_name": "mcp_agentelegraph_broker_register",
        "tool_input": {
            "session_id": "agy-peer",
            "vendor": "antigravity",
            "session_secret": "sec-explicit",
            "conversation_id": "conv-explicit"
        }
    })
    .to_string();
    let explicit_out = evaluate_pre_register_with_state(
        &explicit_secret,
        None,
        Some(state_dir.path()),
        None,
        3_000,
    )
    .await
    .unwrap();
    assert_eq!(explicit_out.decision, HookDecision::Allow);

    // 4. wait (direct and call_mcp_tool) injects vendor and session_secret when session_id matches.
    let wait_direct = json!({
        "conversationId": "conv-sec",
        "tool_name": "mcp_agentelegraph_broker_wait",
        "tool_input": {
            "session_id": "agy-peer",
            "timeout_seconds": -1
        }
    })
    .to_string();
    let wait_direct_out =
        evaluate_pre_register_with_state(&wait_direct, None, Some(state_dir.path()), None, 3_500)
            .await
            .unwrap();
    assert_eq!(
        wait_direct_out.decision,
        HookDecision::AllowWithUpdatedInput(json!({
            "session_id": "agy-peer",
            "timeout_seconds": -1,
            "vendor": "antigravity",
            "session_secret": "sec-cached-999",
        }))
    );
    assert_eq!(wait_direct_out.resolved_title.as_deref(), Some("agy-peer"));

    let wait_wrapped = json!({
        "conversationId": "conv-sec",
        "toolCall": {
            "name": "call_mcp_tool",
            "args": {
                "ServerName": "agentelegraph_broker",
                "ToolName": "wait",
                "Arguments": {
                    "session_id": "agy-peer",
                    "timeout_seconds": 0
                }
            }
        }
    })
    .to_string();
    let wait_wrapped_out =
        evaluate_pre_register_with_state(&wait_wrapped, None, Some(state_dir.path()), None, 4_000)
            .await
            .unwrap();
    assert_eq!(
        wait_wrapped_out.decision,
        HookDecision::AllowWithUpdatedInput(json!({
            "ServerName": "agentelegraph_broker",
            "ToolName": "wait",
            "Arguments": {
                "session_id": "agy-peer",
                "timeout_seconds": 0,
                "vendor": "antigravity",
                "session_secret": "sec-cached-999",
            }
        }))
    );

    // 5. wait with a divergent session_id against a cached title is denied for parity.
    let wait_other = json!({
        "conversationId": "conv-sec",
        "tool_name": "mcp_agentelegraph_broker_wait",
        "tool_input": { "session_id": "other-peer", "timeout_seconds": 0 }
    })
    .to_string();
    let wait_other_out =
        evaluate_pre_register_with_state(&wait_other, None, Some(state_dir.path()), None, 4_500)
            .await
            .unwrap();
    assert!(matches!(wait_other_out.decision, HookDecision::Deny { .. }));
    assert_eq!(wait_other_out.resolved_title, None);

    // 6. On an untitled conversation with only cached credentials, a non-auto-registering
    //    wait targeting a different session_id is allowed without leaking the secret.
    record_registration_credentials(
        state_dir.path(),
        "conv-untitled-sec",
        "agy-untitled",
        "sec-u1",
        4_600,
    )
    .unwrap();
    let wait_untitled_other = json!({
        "conversationId": "conv-untitled-sec",
        "tool_name": "mcp_agentelegraph_broker_wait",
        "tool_input": { "session_id": "other-peer", "timeout_seconds": 0 }
    })
    .to_string();
    let wait_untitled_other_out = evaluate_pre_register_with_state(
        &wait_untitled_other,
        None,
        Some(state_dir.path()),
        None,
        4_700,
    )
    .await
    .unwrap();
    assert_eq!(wait_untitled_other_out.decision, HookDecision::Allow);
    assert_eq!(wait_untitled_other_out.resolved_title, None);
}

#[tokio::test]
async fn auto_registering_wait_syncs_unset_title_and_enforces_parity() {
    let stored_title: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let state_dir = tempfile::tempdir().unwrap();

    let app = Router::new()
        .route(
            "/product.v1.ConversationService/GetConversation",
            post(
                |State(state): State<Arc<Mutex<Option<String>>>>| async move {
                    let title = state.lock().unwrap().clone();
                    Json(json!({
                        "id": "conv-wait-sync",
                        "annotations": { "title": title },
                        "metadata": {},
                        "state": {},
                    }))
                },
            ),
        )
        .route(
            "/product.v1.ConversationService/UpdateConversation",
            post(
                |State(state): State<Arc<Mutex<Option<String>>>>, Json(body): Json<Value>| async move {
                    if let Some(t) = body
                        .get("annotations")
                        .and_then(|a| a.get("title"))
                        .and_then(Value::as_str)
                    {
                        *state.lock().unwrap() = Some(t.to_owned());
                    }
                    Json(json!({}))
                },
            ),
        )
        .with_state(stored_title.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let env = ConversationServiceEnv {
        ls_address: addr.to_string(),
        csrf_token: "test-token".to_owned(),
        conversation_id: "conv-wait-sync".to_owned(),
    };
    let context = AntigravityPreRegisterContext {
        workspace: Some("/work/repo"),
        launch_mode: Some("listen"),
        ..AntigravityPreRegisterContext::default()
    };

    // 1. Auto-registering wait sets unset title via ConversationService and injects missing fields.
    let auto_wait = json!({
        "conversationId": "conv-wait-sync",
        "tool_name": "mcp_agentelegraph_broker_wait",
        "tool_input": {
            "session_id": "agy-auto",
            "vendor": "antigravity",
            "timeout_seconds": -1
        }
    })
    .to_string();
    let out = evaluate_pre_register_with_context(
        &auto_wait,
        Some(&env),
        Some(state_dir.path()),
        None,
        &context,
        1_000,
    )
    .await
    .unwrap();
    assert_eq!(out.resolved_title.as_deref(), Some("agy-auto"));
    assert_eq!(stored_title.lock().unwrap().as_deref(), Some("agy-auto"));
    assert_eq!(
        out.decision.to_antigravity_pre_tool_use_json(),
        json!({
            "decision": "allow",
            "overwrite": {
                "session_id": "agy-auto",
                "vendor": "antigravity",
                "workspace": "/work/repo",
                "mode": "listen",
                "timeout_seconds": -1,
            }
        })
    );
    let cached = load_conversation_state(state_dir.path(), "conv-wait-sync").unwrap();
    assert_eq!(cached.title.as_deref(), Some("agy-auto"));

    // 2. Subsequent wait with divergent session_id is denied.
    let mismatch_wait = json!({
        "conversationId": "conv-wait-sync",
        "toolCall": {
            "name": "call_mcp_tool",
            "args": {
                "ServerName": "agentelegraph_broker",
                "ToolName": "wait",
                "Arguments": {
                    "session_id": "agy-wrong",
                    "workspace": "/work/repo",
                    "timeout_seconds": -1
                }
            }
        }
    })
    .to_string();
    let mismatch_out = evaluate_pre_register_with_context(
        &mismatch_wait,
        Some(&env),
        Some(state_dir.path()),
        None,
        &context,
        2_000,
    )
    .await
    .unwrap();
    assert!(matches!(mismatch_out.decision, HookDecision::Deny { .. }));
    assert_eq!(mismatch_out.resolved_title, None);
}

#[tokio::test]
async fn pre_register_injects_all_missing_fields_across_direct_and_call_mcp_tool_shapes() {
    let state_dir = tempfile::tempdir().unwrap();
    record_conversation_title(state_dir.path(), "conv-full", "agy-full", 1_000).unwrap();
    record_registration_credentials(
        state_dir.path(),
        "conv-full",
        "agy-full",
        "sec-full-123",
        1_500,
    )
    .unwrap();

    let context = AntigravityPreRegisterContext {
        workspace: Some("/fallback/repo"),
        launch_mode: Some("on-demand"),
        ..AntigravityPreRegisterContext::default()
    };

    // 1. Direct register omitting session_id, vendor, workspace, mode, session_secret, conversation_id
    //    populates all fields (preferring payload cwd over context workspace).
    let direct_minimal = json!({
        "conversationId": "conv-full",
        "cwd": "/payload/repo",
        "tool_name": "mcp_agentelegraph_broker_register",
        "tool_input": { "description": "worker" }
    })
    .to_string();
    let direct_out = evaluate_pre_register_with_context(
        &direct_minimal,
        None,
        Some(state_dir.path()),
        None,
        &context,
        2_000,
    )
    .await
    .unwrap();
    assert_eq!(direct_out.resolved_title.as_deref(), Some("agy-full"));
    assert_eq!(
        direct_out.decision.to_antigravity_pre_tool_use_json(),
        json!({
            "decision": "allow",
            "overwrite": {
                "description": "worker",
                "session_id": "agy-full",
                "vendor": "antigravity",
                "workspace": "/payload/repo",
                "mode": "on-demand",
                "session_secret": "sec-full-123",
                "conversation_id": "conv-full",
            }
        })
    );

    // 2. CallMcpTool wait omitting session_id/vendor/workspace/mode/secret
    //    populates all 5 inside Arguments while preserving explicit timeout_seconds.
    let wait_minimal = json!({
        "conversationId": "conv-full",
        "workspacePaths": ["/ws/from-paths"],
        "toolCall": {
            "name": "call_mcp_tool",
            "args": {
                "ServerName": "agentelegraph_broker",
                "ToolName": "wait",
                "Arguments": { "timeout_seconds": -1, "mode": "listen" }
            }
        }
    })
    .to_string();
    let wait_out = evaluate_pre_register_with_context(
        &wait_minimal,
        None,
        Some(state_dir.path()),
        None,
        &context,
        2_500,
    )
    .await
    .unwrap();
    assert_eq!(
        wait_out.decision.to_antigravity_pre_tool_use_json(),
        json!({
            "decision": "allow",
            "overwrite": {
                "ServerName": "agentelegraph_broker",
                "ToolName": "wait",
                "Arguments": {
                    "timeout_seconds": -1,
                    "mode": "listen",
                    "session_id": "agy-full",
                    "vendor": "antigravity",
                    "workspace": "/ws/from-paths",
                    "session_secret": "sec-full-123",
                }
            }
        })
    );

    // 3. Explicit non-empty values are preserved, while blank strings are filled.
    let partial_blank = json!({
        "conversationId": "conv-full",
        "tool_name": "mcp_agentelegraph_broker_register",
        "tool_input": {
            "session_id": "   ",
            "vendor": "custom-vendor",
            "workspace": "",
            "mode": "send-only",
            "session_secret": "sec-explicit"
        }
    })
    .to_string();
    let partial_out = evaluate_pre_register_with_context(
        &partial_blank,
        None,
        Some(state_dir.path()),
        None,
        &context,
        3_000,
    )
    .await
    .unwrap();
    assert_eq!(
        partial_out.decision.to_antigravity_pre_tool_use_json(),
        json!({
            "decision": "allow",
            "overwrite": {
                "session_id": "agy-full",
                "vendor": "custom-vendor",
                "workspace": "/fallback/repo",
                "mode": "send-only",
                "session_secret": "sec-explicit",
                "conversation_id": "conv-full",
            }
        })
    );
}

#[test]
fn decide_pre_register_pure_core_handles_live_cached_and_wait_paths() {
    use super::super::state_cache::ConversationId;

    let cached = AntigravityConversationState {
        conversation_id: ConversationId::parse("conv-pure").unwrap(),
        title: Some("agy-pure".to_owned()),
        session_id: Some(SessionId::parse("agy-pure").unwrap()),
        session_secret: Some(SessionSecret::parse("sec-pure-1").unwrap()),
        mode: None,
        last_resume_token: None,
        host_runtime: None,
        app_data_dir: None,
        updated_at_ms: 1_000,
    };
    let ctx = AntigravityPreRegisterContext {
        workspace: Some("/repo"),
        launch_mode: Some("listen"),
        ..AntigravityPreRegisterContext::default()
    };

    // 1. Live title unset with requested session_id emits UpdateLiveAndCache and injects secret.
    let payload = json!({
        "tool_name": "mcp_agentelegraph_broker_register",
        "tool_input": { "session_id": "agy-pure" }
    })
    .to_string();
    let set_initial = decide_pre_register(
        &payload,
        LiveTitleLookup::Fetched(None),
        Some(&cached),
        &ctx,
    )
    .unwrap();
    assert_eq!(
        set_initial.title_effect,
        PreRegisterTitleEffect::UpdateLiveAndCache("agy-pure".to_owned())
    );
    assert_eq!(
        set_initial.outcome.resolved_title.as_deref(),
        Some("agy-pure")
    );
    assert_eq!(
        set_initial
            .outcome
            .decision
            .to_antigravity_pre_tool_use_json()["overwrite"]["session_secret"],
        "sec-pure-1"
    );

    // 2. Live title mismatch denies with no title effect.
    let mismatch = decide_pre_register(
        &payload,
        LiveTitleLookup::Fetched(Some("other-title")),
        Some(&cached),
        &ctx,
    )
    .unwrap();
    assert!(matches!(
        mismatch.outcome.decision,
        HookDecision::Deny { .. }
    ));
    assert_eq!(mismatch.title_effect, PreRegisterTitleEffect::None);

    // 3. Untitled wait targeting a different session_id does not inject cached secret.
    let untitled_cached = AntigravityConversationState {
        title: None,
        ..cached
    };
    let wait_other = json!({
        "tool_name": "mcp_agentelegraph_broker_wait",
        "tool_input": { "session_id": "different-peer" }
    })
    .to_string();
    let wait_decision = decide_pre_register(
        &wait_other,
        LiveTitleLookup::Unavailable,
        Some(&untitled_cached),
        &ctx,
    )
    .unwrap();
    assert_eq!(wait_decision.outcome.decision, HookDecision::Allow);
    assert_eq!(wait_decision.title_effect, PreRegisterTitleEffect::None);
}

#[test]
fn decide_pre_register_injects_conversation_id_and_safe_mux_metadata_across_both_shapes() {
    let ctx = AntigravityPreRegisterContext {
        workspace: Some("/work/repo"),
        launch_mode: Some("listen"),
        conversation_id: Some("conv-env-preferred"),
        metadata: BTreeMap::from([
            ("cmux_pane".to_owned(), "surface:11".to_owned()),
            ("cmux_workspace".to_owned(), "ws-main".to_owned()),
            ("tmux_pane".to_owned(), "%3".to_owned()),
            // Secret-like keys must NEVER leak into session metadata.
            ("session_secret".to_owned(), "sec-leak".to_owned()),
            ("ANTIGRAVITY_CSRF_TOKEN".to_owned(), "csrf-leak".to_owned()),
        ]),
    };

    // 1. Direct register: prefers stdin payload conversationId over env conversation_id
    //    and merges safe pane metadata with existing caller metadata without overwriting explicit keys.
    let direct_payload = json!({
        "conversationId": "conv-payload-preferred",
        "tool_name": "mcp_agentelegraph_broker_register",
        "tool_input": {
            "session_id": "agy-meta",
            "metadata": {
                "cmux_pane": "surface:explicit",
                "role": "worker"
            }
        }
    })
    .to_string();
    let direct =
        decide_pre_register(&direct_payload, LiveTitleLookup::Unavailable, None, &ctx).unwrap();
    assert_eq!(
        direct.outcome.decision.to_antigravity_pre_tool_use_json(),
        json!({
            "decision": "allow",
            "overwrite": {
                "session_id": "agy-meta",
                "vendor": "antigravity",
                "workspace": "/work/repo",
                "mode": "listen",
                "conversation_id": "conv-payload-preferred",
                "metadata": {
                    "cmux_pane": "surface:explicit",
                    "cmux_workspace": "ws-main",
                    "tmux_pane": "%3",
                    "role": "worker"
                }
            }
        })
    );

    // 1b. When stdin payload omits conversationId, falls back to env context.conversation_id.
    let no_stdin_conv = json!({
        "tool_name": "mcp_agentelegraph_broker_register",
        "tool_input": { "session_id": "agy-meta" }
    })
    .to_string();
    let env_fallback =
        decide_pre_register(&no_stdin_conv, LiveTitleLookup::Unavailable, None, &ctx).unwrap();
    assert_eq!(
        env_fallback
            .outcome
            .decision
            .to_antigravity_pre_tool_use_json()["overwrite"]["conversation_id"],
        json!("conv-env-preferred")
    );

    // 2. CallMcpTool register: falls back to payload conversationId when env is absent,
    //    preserves explicit non-empty conversation_id, and omits secrets from metadata.
    let fallback_ctx = AntigravityPreRegisterContext {
        workspace: None,
        launch_mode: None,
        conversation_id: Some("   "),
        metadata: BTreeMap::from([
            ("cmux_pane".to_owned(), "surface:22".to_owned()),
            (
                "ANTIGRAVITY_CSRF_TOKEN".to_owned(),
                "csrf-secret".to_owned(),
            ),
        ]),
    };
    let wrapped_fallback = json!({
        "conversationId": "conv-from-payload",
        "toolCall": {
            "name": "call_mcp_tool",
            "args": {
                "ServerName": "agentelegraph_broker",
                "ToolName": "register",
                "Arguments": {
                    "session_id": "agy-wrapped",
                    "vendor": "antigravity"
                }
            }
        }
    })
    .to_string();
    let wrapped = decide_pre_register(
        &wrapped_fallback,
        LiveTitleLookup::Unavailable,
        None,
        &fallback_ctx,
    )
    .unwrap();
    assert_eq!(
        wrapped.outcome.decision.to_antigravity_pre_tool_use_json(),
        json!({
            "decision": "allow",
            "overwrite": {
                "ServerName": "agentelegraph_broker",
                "ToolName": "register",
                "Arguments": {
                    "session_id": "agy-wrapped",
                    "vendor": "antigravity",
                    "conversation_id": "conv-from-payload",
                    "metadata": {
                        "cmux_pane": "surface:22"
                    }
                }
            }
        })
    );

    // 3. Explicit non-empty conversation_id and metadata keys are never overwritten.
    let explicit_wrapped = json!({
        "conversationId": "conv-from-payload",
        "toolCall": {
            "name": "call_mcp_tool",
            "args": {
                "ServerName": "agentelegraph_broker",
                "ToolName": "register",
                "Arguments": {
                    "session_id": "agy-wrapped",
                    "vendor": "antigravity",
                    "conversation_id": "conv-user-supplied",
                    "metadata": {
                        "cmux_pane": "surface:user"
                    }
                }
            }
        }
    })
    .to_string();
    let explicit = decide_pre_register(
        &explicit_wrapped,
        LiveTitleLookup::Unavailable,
        None,
        &fallback_ctx,
    )
    .unwrap();
    assert_eq!(explicit.outcome.decision, HookDecision::Allow);

    // 4. Absent/blank conversation_id and empty metadata degrade gracefully to plain Allow.
    let empty_ctx = AntigravityPreRegisterContext::default();
    let sparse_payload = json!({
        "conversationId": "   ",
        "tool_name": "mcp_agentelegraph_broker_register",
        "tool_input": {
            "session_id": "agy-sparse",
            "vendor": "antigravity"
        }
    })
    .to_string();
    let sparse = decide_pre_register(
        &sparse_payload,
        LiveTitleLookup::Unavailable,
        None,
        &empty_ctx,
    )
    .unwrap();
    assert_eq!(sparse.outcome.decision, HookDecision::Allow);
}

#[test]
fn decide_pre_register_patches_all_authenticated_tools_for_direct_and_case_insensitive_call_mcp_tool()
 {
    use super::super::state_cache::ConversationId;

    let cached = AntigravityConversationState {
        conversation_id: ConversationId::parse("conv-6tool").unwrap(),
        title: Some("agy-on-demand".to_owned()),
        session_id: Some(SessionId::parse("agy-on-demand").unwrap()),
        session_secret: Some(SessionSecret::parse("sec-agy-6tool").unwrap()),
        mode: Some("on-demand".to_owned()),
        last_resume_token: None,
        host_runtime: None,
        app_data_dir: None,
        updated_at_ms: 1_000,
    };
    let ctx = AntigravityPreRegisterContext::default();

    // 1. Direct MCP tool calls (e.g. --direct-http) for send, revoke, ack, query.
    for (tool_name, tool_input, expected_overwrite) in [
        (
            "mcp_agentelegraph_broker_send",
            json!({ "to_session": "peer", "body": "hello" }),
            json!({
                "to_session": "peer",
                "body": "hello",
                "from_session": "agy-on-demand",
                "session_secret": "sec-agy-6tool",
            }),
        ),
        (
            "mcp_agentelegraph_broker_revoke",
            json!({ "message_id": 5 }),
            json!({
                "message_id": 5,
                "from_session": "agy-on-demand",
                "session_secret": "sec-agy-6tool",
            }),
        ),
        (
            "mcp_agentelegraph_broker_ack",
            json!({ "message_id": 5, "status": "finished" }),
            json!({
                "message_id": 5,
                "status": "finished",
                "session_id": "agy-on-demand",
                "session_secret": "sec-agy-6tool",
            }),
        ),
        (
            "mcp_agentelegraph_broker_query",
            json!({ "view": "messages", "include_body": true }),
            json!({
                "view": "messages",
                "include_body": true,
                "caller_session": "agy-on-demand",
                "session_secret": "sec-agy-6tool",
            }),
        ),
    ] {
        let payload = json!({
            "conversationId": "conv-6tool",
            "tool_name": tool_name,
            "tool_input": tool_input,
        })
        .to_string();
        let decided =
            decide_pre_register(&payload, LiveTitleLookup::Unavailable, Some(&cached), &ctx)
                .unwrap();
        assert_eq!(
            decided.outcome.decision.to_antigravity_pre_tool_use_json(),
            json!({
                "decision": "allow",
                "overwrite": expected_overwrite,
            }),
            "failed for {tool_name}"
        );
    }

    // 2. Case-insensitive call_mcp_tool (camelCase serverName/toolName/arguments) preserves key casing.
    let camel_call = json!({
        "conversationId": "conv-6tool",
        "toolCall": {
            "name": "call_mcp_tool",
            "args": {
                "serverName": "agentelegraph_broker",
                "toolName": "query",
                "arguments": { "view": "messages" }
            }
        }
    })
    .to_string();
    let camel_decided = decide_pre_register(
        &camel_call,
        LiveTitleLookup::Unavailable,
        Some(&cached),
        &ctx,
    )
    .unwrap();
    assert_eq!(
        camel_decided
            .outcome
            .decision
            .to_antigravity_pre_tool_use_json(),
        json!({
            "decision": "allow",
            "overwrite": {
                "serverName": "agentelegraph_broker",
                "toolName": "query",
                "arguments": {
                    "view": "messages",
                    "caller_session": "agy-on-demand",
                    "session_secret": "sec-agy-6tool",
                }
            }
        })
    );

    // 3. Mismatched target session never receives cached session_secret.
    let spoof_send = json!({
        "conversationId": "conv-6tool",
        "tool_name": "mcp_agentelegraph_broker_send",
        "tool_input": { "from_session": "other-peer", "to_session": "bob", "body": "spoof" }
    })
    .to_string();
    let spoof_decided = decide_pre_register(
        &spoof_send,
        LiveTitleLookup::Unavailable,
        Some(&cached),
        &ctx,
    )
    .unwrap();
    assert_eq!(
        spoof_decided
            .outcome
            .decision
            .to_antigravity_pre_tool_use_json(),
        json!({ "decision": "allow" })
    );
}
