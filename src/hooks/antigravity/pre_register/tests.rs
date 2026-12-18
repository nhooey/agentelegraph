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

    // 1. Unset title auto-syncs to requested session_id and allows (injecting missing vendor).
    let first_payload = json!({
        "tool_name": "agentelegraph:register",
        "tool_input": { "session_id": "agy-alpha", "vendor": "antigravity" },
    })
    .to_string();
    assert_eq!(
        evaluate_payload(&first_payload, Some(&env)).await.unwrap(),
        HookDecision::Allow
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
            HookDecision::Allow,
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
                "ToolName": "list_sessions",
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
async fn antigravity_hook_errors_on_non_2xx_update_conversation() {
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
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let env = ConversationServiceEnv {
        ls_address: addr.to_string(),
        csrf_token: "test-token".to_owned(),
        conversation_id: "conv-1".to_owned(),
    };

    let payload = json!({
        "tool_name": "agentelegraph:register",
        "tool_input": { "session_id": "agy-alpha" },
    })
    .to_string();
    let err = evaluate_payload(&payload, Some(&env)).await.unwrap_err();
    assert!(
        matches!(err, HookError::Http(_)),
        "expected HookError::Http, got: {err:?}"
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
    assert_eq!(decision, HookDecision::Allow);
    assert_eq!(
        decision.to_antigravity_pre_tool_use_json(),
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
                "ToolName": "list_sessions",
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
    assert_eq!(new_out.decision, HookDecision::Allow);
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
    assert_eq!(matched.decision, HookDecision::Allow);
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
    assert_eq!(live_out.decision, HookDecision::Allow);
    assert_eq!(
        live_out.resolved_title.as_deref(),
        Some("live-renamed-title")
    );
    let refreshed = load_conversation_state(state_dir.path(), "conv-live").unwrap();
    assert_eq!(refreshed.title.as_deref(), Some("live-renamed-title"));
}

#[tokio::test]
async fn pre_register_injects_cached_secret_for_register_and_wait_for_message() {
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
            "session_secret": "sec-explicit"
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

    // 4. wait_for_message (direct and call_mcp_tool) injects vendor and session_secret when session_id matches.
    let wait_direct = json!({
        "conversationId": "conv-sec",
        "tool_name": "mcp_agentelegraph_broker_wait_for_message",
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
                "ToolName": "wait_for_message",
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
            "ToolName": "wait_for_message",
            "Arguments": {
                "session_id": "agy-peer",
                "timeout_seconds": 0,
                "vendor": "antigravity",
                "session_secret": "sec-cached-999",
            }
        }))
    );

    // 5. wait_for_message with a divergent session_id against a cached title is denied for parity.
    let wait_other = json!({
        "conversationId": "conv-sec",
        "tool_name": "mcp_agentelegraph_broker_wait_for_message",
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
    //    wait_for_message targeting a different session_id is allowed without leaking the secret.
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
        "tool_name": "mcp_agentelegraph_broker_wait_for_message",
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
async fn auto_registering_wait_for_message_syncs_unset_title_and_enforces_parity() {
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
    };

    // 1. Auto-registering wait_for_message sets unset title via ConversationService and injects missing fields.
    let auto_wait = json!({
        "conversationId": "conv-wait-sync",
        "tool_name": "mcp_agentelegraph_broker_wait_for_message",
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

    // 2. Subsequent wait_for_message with divergent session_id is denied.
    let mismatch_wait = json!({
        "conversationId": "conv-wait-sync",
        "toolCall": {
            "name": "call_mcp_tool",
            "args": {
                "ServerName": "agentelegraph_broker",
                "ToolName": "wait_for_message",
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
    };

    // 1. Direct register omitting session_id, vendor, workspace, mode, session_secret
    //    populates all 5 fields (preferring payload cwd over context workspace).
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
            }
        })
    );

    // 2. CallMcpTool wait_for_message omitting session_id/vendor/workspace/mode/secret
    //    populates all 5 inside Arguments while preserving explicit timeout_seconds.
    let wait_minimal = json!({
        "conversationId": "conv-full",
        "workspacePaths": ["/ws/from-paths"],
        "toolCall": {
            "name": "call_mcp_tool",
            "args": {
                "ServerName": "agentelegraph_broker",
                "ToolName": "wait_for_message",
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
                "ToolName": "wait_for_message",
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
        last_resume_token: None,
        host_runtime: None,
        app_data_dir: None,
        updated_at_ms: 1_000,
    };
    let ctx = AntigravityPreRegisterContext {
        workspace: Some("/repo"),
        launch_mode: Some("listen"),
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

    // 3. Untitled wait_for_message targeting a different session_id does not inject cached secret.
    let untitled_cached = AntigravityConversationState {
        title: None,
        ..cached
    };
    let wait_other = json!({
        "tool_name": "mcp_agentelegraph_broker_wait_for_message",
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
