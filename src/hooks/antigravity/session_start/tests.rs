#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use tokio::net::TcpListener;

use super::super::state_cache::record_registration_credentials;
use super::*;
use crate::core::SessionSecret;

#[test]
fn session_start_env_prefers_stdin_conversation_id_and_falls_back_to_env() {
    let env = AntigravitySessionStartEnv::from_lookup(|k| match k {
        "AGENTELEGRAPH_LAUNCH_NAME" => Some("  agy-main  ".to_owned()),
        "ANTIGRAVITY_LS_ADDRESS" => Some("127.0.0.1:4321".to_owned()),
        "ANTIGRAVITY_CSRF_TOKEN" => Some("tok-1".to_owned()),
        "ANTIGRAVITY_CONVERSATION_ID" => Some("env-conv".to_owned()),
        _ => None,
    });
    assert_eq!(env.launch_name.as_deref(), Some("agy-main"));
    assert_eq!(
        env.resolve_conversation_service_env(Some("stdin-conv")),
        Some(ConversationServiceEnv {
            ls_address: "127.0.0.1:4321".to_owned(),
            csrf_token: "tok-1".to_owned(),
            conversation_id: "stdin-conv".to_owned(),
        })
    );
    assert_eq!(
        env.resolve_conversation_service_env(Some("   ")),
        Some(ConversationServiceEnv {
            ls_address: "127.0.0.1:4321".to_owned(),
            csrf_token: "tok-1".to_owned(),
            conversation_id: "env-conv".to_owned(),
        })
    );
    assert_eq!(
        env.resolve_conversation_service_env(None),
        Some(ConversationServiceEnv {
            ls_address: "127.0.0.1:4321".to_owned(),
            csrf_token: "tok-1".to_owned(),
            conversation_id: "env-conv".to_owned(),
        })
    );
}

#[test]
fn decide_session_start_title_action_handles_unset_matching_and_divergent_titles() {
    assert_eq!(
        decide_session_start_title_action(None, "agy-alpha"),
        SessionStartTitleAction::UpdateTitle("agy-alpha".to_owned())
    );
    assert_eq!(
        decide_session_start_title_action(Some("   "), "agy-alpha"),
        SessionStartTitleAction::UpdateTitle("agy-alpha".to_owned())
    );
    assert_eq!(
        decide_session_start_title_action(Some("agy-alpha"), "agy-alpha"),
        SessionStartTitleAction::AlreadyMatches
    );
    assert_eq!(
        decide_session_start_title_action(Some("old-title"), "agy-alpha"),
        SessionStartTitleAction::UpdateTitle("agy-alpha".to_owned())
    );
}

#[tokio::test]
async fn session_start_updates_title_and_emits_inject_steps_when_env_present() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Clone)]
    struct MockState {
        title: Arc<Mutex<Option<String>>>,
        update_calls: Arc<AtomicUsize>,
    }

    let state = MockState {
        title: Arc::new(Mutex::new(None)),
        update_calls: Arc::new(AtomicUsize::new(0)),
    };

    let app = Router::new()
        .route(
            "/product.v1.ConversationService/GetConversation",
            post(|State(st): State<MockState>| async move {
                let title = st.title.lock().unwrap().clone();
                Json(json!({
                    "id": "conv-start",
                    "annotations": { "title": title },
                }))
            }),
        )
        .route(
            "/product.v1.ConversationService/UpdateConversation",
            post(
                |State(st): State<MockState>, Json(body): Json<Value>| async move {
                    assert_eq!(body["conversationId"], "conv-start");
                    st.update_calls.fetch_add(1, Ordering::SeqCst);
                    if let Some(t) = body
                        .get("annotations")
                        .and_then(|a| a.get("title"))
                        .and_then(Value::as_str)
                    {
                        *st.title.lock().unwrap() = Some(t.to_owned());
                    }
                    Json(json!({}))
                },
            ),
        )
        .with_state(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let state_dir = tempfile::tempdir().unwrap();
    let env = AntigravitySessionStartEnv {
        launch_name: Some("agy-launch".to_owned()),
        ls_address: Some(addr.to_string()),
        csrf_token: Some("test-token".to_owned()),
        state_dir: Some(state_dir.path().to_path_buf()),
        ..Default::default()
    };
    let stdin_json = json!({
        "conversationId": "conv-start",
        "hookEventName": "SessionStart",
        "cwd": "/work/agentelegraph"
    })
    .to_string();

    // 1. Unset title triggers UpdateConversation, persists cache, and emits injectSteps systemMessage.
    let outcome = handle_session_start_at(&stdin_json, &env, 10_000).await;
    assert_eq!(outcome.mux_title.as_deref(), Some("agy-launch"));
    assert!(outcome.title_updated);
    assert_eq!(state.title.lock().unwrap().as_deref(), Some("agy-launch"));
    assert_eq!(state.update_calls.load(Ordering::SeqCst), 1);
    let cached = load_conversation_state(state_dir.path(), "conv-start").unwrap();
    assert_eq!(cached.title.as_deref(), Some("agy-launch"));
    assert_eq!(cached.updated_at_ms, 10_000);
    let msg = outcome.hook_output["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .expect("injectSteps systemMessage must be a string");
    assert!(msg.contains("agy-launch"));
    assert!(msg.contains("agentelegraph session-title"));

    // 2. When title already matches, skips redundant UpdateConversation but still emits injectSteps.
    let second = handle_session_start(&stdin_json, &env).await;
    assert_eq!(second.mux_title.as_deref(), Some("agy-launch"));
    assert!(!second.title_updated);
    assert_eq!(state.update_calls.load(Ordering::SeqCst), 1);
    assert!(
        second.hook_output["injectSteps"][0]["systemMessage"]["systemMessage"]
            .as_str()
            .is_some()
    );

    // 3. Explicit new launch name overwrites divergent title (matching --set semantics).
    let rename_env = AntigravitySessionStartEnv {
        launch_name: Some("agy-renamed".to_owned()),
        ..env
    };
    let renamed = handle_session_start_at(&stdin_json, &rename_env, 12_000).await;
    assert_eq!(renamed.mux_title.as_deref(), Some("agy-renamed"));
    assert!(renamed.title_updated);
    assert_eq!(state.title.lock().unwrap().as_deref(), Some("agy-renamed"));
    assert_eq!(state.update_calls.load(Ordering::SeqCst), 2);
    let cached_renamed = load_conversation_state(state_dir.path(), "conv-start").unwrap();
    assert_eq!(cached_renamed.title.as_deref(), Some("agy-renamed"));
    assert_eq!(cached_renamed.updated_at_ms, 12_000);
}

#[tokio::test]
async fn session_start_falls_back_cleanly_when_conversation_service_env_absent_or_failing() {
    let stdin_json = json!({
        "conversationId": "conv-1",
        "hookEventName": "SessionStart"
    })
    .to_string();

    // Missing LS address & CSRF token: still returns mux_title, emits {}.
    let env_missing = AntigravitySessionStartEnv {
        launch_name: Some("agy-main".to_owned()),
        conversation_id: Some("conv-1".to_owned()),
        ..Default::default()
    };
    let outcome = handle_session_start(&stdin_json, &env_missing).await;
    assert_eq!(
        outcome,
        SessionStartOutcome {
            mux_title: Some("agy-main".to_owned()),
            title_updated: false,
            hook_output: json!({}),
        }
    );

    // Non-2xx from ConversationService degrades cleanly to {} without failing.
    let app = Router::new().route(
        "/product.v1.ConversationService/GetConversation",
        post(|| async { axum::http::StatusCode::INTERNAL_SERVER_ERROR }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let env_failing = AntigravitySessionStartEnv {
        launch_name: Some("agy-main".to_owned()),
        ls_address: Some(addr.to_string()),
        csrf_token: Some("tok".to_owned()),
        ..Default::default()
    };
    let failed = handle_session_start(&stdin_json, &env_failing).await;
    assert_eq!(
        failed,
        SessionStartOutcome {
            mux_title: Some("agy-main".to_owned()),
            title_updated: false,
            hook_output: json!({}),
        }
    );
}

#[tokio::test]
async fn session_start_is_noop_when_launch_name_unset() {
    let env = AntigravitySessionStartEnv {
        ls_address: Some("127.0.0.1:9999".to_owned()),
        csrf_token: Some("tok".to_owned()),
        conversation_id: Some("conv-1".to_owned()),
        ..Default::default()
    };
    let outcome = handle_session_start(r#"{"conversationId":"conv-1"}"#, &env).await;
    assert_eq!(
        outcome,
        SessionStartOutcome {
            mux_title: None,
            title_updated: false,
            hook_output: json!({}),
        }
    );

    // Blank launch name is also treated as unset.
    let blank_env = AntigravitySessionStartEnv {
        launch_name: Some("   ".to_owned()),
        ..env
    };
    let blank = handle_session_start("not-json", &blank_env).await;
    assert_eq!(
        blank,
        SessionStartOutcome {
            mux_title: None,
            title_updated: false,
            hook_output: json!({}),
        }
    );
}

#[tokio::test]
async fn session_start_resumed_emits_cached_state_without_leaking_secret_and_syncs_mux_title() {
    let state_dir = tempfile::tempdir().unwrap();
    record_conversation_title(state_dir.path(), "conv-resume", "agy-resumed", 1_000).unwrap();
    record_registration_credentials(
        state_dir.path(),
        "conv-resume",
        "agy-resumed",
        "sec-must-never-appear-in-prose",
        1_500,
    )
    .unwrap();

    let env = AntigravitySessionStartEnv {
        state_dir: Some(state_dir.path().to_path_buf()),
        ..Default::default()
    };
    let stdin_json = json!({
        "conversationId": "conv-resume",
        "hookEventName": "SessionStart"
    })
    .to_string();

    let outcome = handle_session_start_at(&stdin_json, &env, 2_000).await;
    assert_eq!(outcome.mux_title.as_deref(), Some("agy-resumed"));
    assert!(!outcome.title_updated);
    let msg = outcome.hook_output["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .expect("resumed SessionStart must emit injectSteps systemMessage");
    assert!(msg.contains("agy-resumed"), "got: {msg}");
    assert!(
        msg.contains("skip running `agentelegraph session-title`"),
        "resumed cached title should tell the model to skip session-title, got: {msg}"
    );
    assert!(msg.contains("updatedInput"), "got: {msg}");
    assert!(
        !msg.contains("sec-must-never-appear-in-prose"),
        "raw session_secret must never be leaked into visible prose: {msg}"
    );

    // Resumed conversation with no cache file still degrades cleanly to {}.
    let uncached =
        handle_session_start_at(r#"{"conversationId":"conv-unknown"}"#, &env, 2_500).await;
    assert_eq!(
        uncached,
        SessionStartOutcome {
            mux_title: None,
            title_updated: false,
            hook_output: json!({}),
        }
    );
}

#[tokio::test]
async fn session_start_resumed_uncached_queries_get_conversation_persists_cache_and_skips_repeat_rpc()
 {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let get_calls = Arc::new(AtomicUsize::new(0));
    let get_calls_handler = get_calls.clone();
    let app = Router::new().route(
        "/product.v1.ConversationService/GetConversation",
        post(move |Json(body): Json<Value>| {
            let calls = get_calls_handler.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                assert_eq!(body["conversationId"], "conv-live-resume");
                Json(json!({
                    "id": "conv-live-resume",
                    "annotations": { "title": "agy-live-resumed" },
                }))
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let state_dir = tempfile::tempdir().unwrap();
    let env = AntigravitySessionStartEnv {
        ls_address: Some(addr.to_string()),
        csrf_token: Some("csrf-live".to_owned()),
        state_dir: Some(state_dir.path().to_path_buf()),
        ..Default::default()
    };
    let stdin_json = json!({
        "conversationId": "conv-live-resume",
        "hookEventName": "SessionStart"
    })
    .to_string();

    // 1. Uncached resume queries GetConversation, seeds state cache, syncs mux_title,
    // and confirms title sync so the model skips `agentelegraph session-title`.
    let first = handle_session_start_at(&stdin_json, &env, 3_000).await;
    assert_eq!(first.mux_title.as_deref(), Some("agy-live-resumed"));
    assert!(!first.title_updated);
    assert_eq!(get_calls.load(Ordering::SeqCst), 1);
    let msg = first.hook_output["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .expect("uncached resume with live title must emit injectSteps");
    assert!(msg.contains("agy-live-resumed"), "got: {msg}");
    assert!(
        msg.contains("skip running `agentelegraph session-title`"),
        "got: {msg}"
    );

    let cached = load_conversation_state(state_dir.path(), "conv-live-resume").unwrap();
    assert_eq!(cached.title.as_deref(), Some("agy-live-resumed"));
    assert_eq!(cached.updated_at_ms, 3_000);

    // 2. Subsequent resume uses the seeded cache without another GetConversation round-trip.
    let second = handle_session_start_at(&stdin_json, &env, 4_000).await;
    assert_eq!(second.mux_title.as_deref(), Some("agy-live-resumed"));
    assert!(!second.title_updated);
    assert_eq!(get_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn session_start_resumed_backfills_missing_title_preserving_credentials_and_handles_missing_live_title()
 {
    let app = Router::new().route(
        "/product.v1.ConversationService/GetConversation",
        post(|Json(body): Json<Value>| async move {
            let conv_id = body["conversationId"].as_str().unwrap_or_default();
            let title = if conv_id == "conv-creds-only" {
                Some("agy-backfilled")
            } else {
                None
            };
            Json(json!({
                "id": conv_id,
                "annotations": { "title": title },
            }))
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let state_dir = tempfile::tempdir().unwrap();
    record_registration_credentials(
        state_dir.path(),
        "conv-creds-only",
        "agy-backfilled",
        "sec-keep-private",
        1_000,
    )
    .unwrap();

    let env = AntigravitySessionStartEnv {
        ls_address: Some(addr.to_string()),
        csrf_token: Some("csrf-live".to_owned()),
        state_dir: Some(state_dir.path().to_path_buf()),
        ..Default::default()
    };

    // 1. Cache has credentials but no title -> GetConversation backfills title while preserving secret.
    let outcome =
        handle_session_start_at(r#"{"conversationId":"conv-creds-only"}"#, &env, 2_000).await;
    assert_eq!(outcome.mux_title.as_deref(), Some("agy-backfilled"));
    assert!(!outcome.title_updated);
    let msg = outcome.hook_output["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap();
    assert!(
        msg.contains("skip running `agentelegraph session-title`"),
        "got: {msg}"
    );
    assert!(msg.contains("updatedInput"), "got: {msg}");
    assert!(!msg.contains("sec-keep-private"), "secret leaked: {msg}");

    let persisted = load_conversation_state(state_dir.path(), "conv-creds-only").unwrap();
    assert_eq!(persisted.title.as_deref(), Some("agy-backfilled"));
    assert_eq!(
        persisted.session_id.as_ref().map(SessionId::as_str),
        Some("agy-backfilled")
    );
    assert_eq!(
        persisted.session_secret.as_ref().map(SessionSecret::as_str),
        Some("sec-keep-private")
    );

    // 2. Uncached conversation whose live title is unset returns {} cleanly.
    let unset = handle_session_start_at(r#"{"conversationId":"conv-no-title"}"#, &env, 3_000).await;
    assert_eq!(
        unset,
        SessionStartOutcome {
            mux_title: None,
            title_updated: false,
            hook_output: json!({}),
        }
    );

    // 3. Cached session_id without a known title keeps the --ensure fallback hint.
    let sid_only_state = AntigravityConversationState {
        conversation_id: super::super::state_cache::ConversationId::parse("conv-sid-only").unwrap(),
        title: None,
        session_id: Some(SessionId::parse("agy-sid-only").unwrap()),
        session_secret: None,
        mode: None,
        last_resume_token: None,
        host_runtime: None,
        app_data_dir: None,
        updated_at_ms: 4_000,
    };
    let sid_only_msg = format_resumed_session_start_system_message(&sid_only_state).unwrap();
    let sid_only_text = sid_only_msg["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap();
    assert!(
        sid_only_text.contains("agentelegraph session-title --ensure"),
        "got: {sid_only_text}"
    );
    assert!(
        !sid_only_text.contains("skip running `agentelegraph session-title`"),
        "got: {sid_only_text}"
    );
}

#[tokio::test]
async fn session_start_records_surface_mapping_for_fresh_and_resumed_sessions() {
    use super::super::state_cache::load_surface_conversation_state;

    let state_dir = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();

    let cmux_11 = SurfaceKey::Cmux("surface:11".to_owned());
    let tmux_22 = SurfaceKey::Tmux("%22".to_owned());

    // Fresh launch with payload cwd and CMUX surface key.
    let fresh_env = AntigravitySessionStartEnv {
        launch_name: Some("agy-tab-1".to_owned()),
        state_dir: Some(state_dir.path().to_path_buf()),
        surface_key: Some(cmux_11.clone()),
        ..Default::default()
    };
    let fresh_stdin = json!({
        "conversationId": "conv-fresh-11",
        "cwd": ws.path().to_string_lossy(),
    })
    .to_string();
    let _ = handle_session_start_at(&fresh_stdin, &fresh_env, 10_000).await;
    let fresh_surface =
        load_surface_conversation_state(state_dir.path(), &cmux_11, ws.path()).unwrap();
    assert_eq!(fresh_surface.conversation_id, "conv-fresh-11");
    assert_eq!(
        fresh_surface.session_id.as_ref().map(SessionId::as_str),
        Some("agy-tab-1")
    );
    assert_eq!(fresh_surface.updated_at_ms, 10_000);

    // Resumed launch (no launch_name) with fallback env.cwd and cached session_id.
    record_registration_credentials(
        state_dir.path(),
        "conv-resumed-22",
        "agy-resumed-22",
        "sec-22",
        11_000,
    )
    .unwrap();
    let resumed_env = AntigravitySessionStartEnv {
        conversation_id: Some("conv-resumed-22".to_owned()),
        state_dir: Some(state_dir.path().to_path_buf()),
        surface_key: Some(tmux_22.clone()),
        cwd: Some(ws.path().to_path_buf()),
        ..Default::default()
    };
    let _ = handle_session_start_at("{}", &resumed_env, 12_000).await;
    let resumed_surface =
        load_surface_conversation_state(state_dir.path(), &tmux_22, ws.path()).unwrap();
    assert_eq!(resumed_surface.conversation_id, "conv-resumed-22");
    assert_eq!(
        resumed_surface.session_id.as_ref().map(SessionId::as_str),
        Some("agy-resumed-22")
    );
    assert_eq!(resumed_surface.updated_at_ms, 12_000);
}

#[tokio::test]
async fn session_start_pre_registers_fresh_resumed_and_degrades_when_broker_down() {
    use std::collections::BTreeMap;

    use crate::broker::BrokerService;
    use crate::config::{FlagOverrides, load_config};
    use crate::protocol::mcp::SendMessageParams;
    use crate::server::build_router;
    use crate::storage::InMemoryStore;

    let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
        .unwrap()
        .config;
    let broker = BrokerService::new(
        Box::new(InMemoryStore::new()),
        config.sessions.clone(),
        config.display.clone(),
    );

    // Register a peer so active_peers is non-empty and we can send an unread message later.
    let peer_reg = broker
        .register(
            RegisterParams {
                session_id: Some("claude-peer".to_owned()),
                vendor: "claude-code".to_owned(),
                workspace: "/work/agentelegraph".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: Some(RegisterMode::Listen),
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let broker_addr = listener.local_addr().unwrap();
    let app = build_router(broker.clone(), &config);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let state_dir = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let stdin_json = json!({
        "conversationId": "conv-http-1",
        "cwd": ws.path().to_string_lossy(),
        "hookEventName": "SessionStart"
    })
    .to_string();

    // 1. Fresh on-demand launch on agy >= 1.5.29 pre-registers over HTTP, caches secret,
    // injects peers, and includes metadata.user_markdown.
    let fresh_env = AntigravitySessionStartEnv {
        launch_name: Some("agy-pre-1".to_owned()),
        launch_mode: Some(RegisterMode::OnDemand),
        state_dir: Some(state_dir.path().to_path_buf()),
        surface_key: Some(SurfaceKey::Cmux("surface:99".to_owned())),
        broker_base_url: Some(format!("http://{broker_addr}")),
        agy_version: Some("cli-1.5.29".to_owned()),
        ..Default::default()
    };
    let fresh = handle_session_start_at(&stdin_json, &fresh_env, 50_000).await;
    assert_eq!(fresh.mux_title.as_deref(), Some("agy-pre-1"));
    let cached = load_conversation_state(state_dir.path(), "conv-http-1").unwrap();
    assert_eq!(
        cached.session_id.as_ref().map(SessionId::as_str),
        Some("agy-pre-1")
    );
    let secret = cached.session_secret.as_ref().unwrap().as_str().to_owned();
    assert!(!secret.is_empty());

    let msg = fresh.hook_output["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap();
    assert!(msg.contains("agy-pre-1"), "got: {msg}");
    assert!(msg.contains("mode: on-demand"), "got: {msg}");
    assert!(msg.contains("unread_count: 0"), "got: {msg}");
    assert!(
        msg.contains("claude-peer (claude-code, listen)"),
        "got: {msg}"
    );
    assert!(
        msg.contains("Skip calling `register` completely"),
        "got: {msg}"
    );
    assert!(!msg.contains(&secret), "secret leaked into prose: {msg}");
    let user_md = fresh.hook_output["injectSteps"][0]["systemMessage"]["metadata"]["user_markdown"]
        .as_str()
        .unwrap();
    assert!(user_md.contains("agy-pre-1"), "got: {user_md}");
    assert!(
        !user_md.contains(&secret),
        "secret leaked into user_markdown"
    );

    // Send a message to agy-pre-1 so unread_count becomes 1 on resumed reconnect.
    broker
        .send_message(
            SendMessageParams {
                from_session: Some("claude-peer".to_owned()),
                to_session: Some("agy-pre-1".to_owned()),
                body: "hello resumed peer".to_owned(),
                session_secret: Some(peer_reg.data.session_secret),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();

    // 2. Resumed listen launch reuses cached session_secret, refreshes without 409, and
    // reports unread_count: 1 plus wait(timeout_seconds: -1) guidance.
    let resumed_env = AntigravitySessionStartEnv {
        launch_name: None,
        launch_mode: Some(RegisterMode::Listen),
        state_dir: Some(state_dir.path().to_path_buf()),
        broker_base_url: Some(format!("http://{broker_addr}")),
        ..Default::default()
    };
    let resumed = handle_session_start_at(&stdin_json, &resumed_env, 51_000).await;
    assert_eq!(resumed.mux_title.as_deref(), Some("agy-pre-1"));
    let resumed_msg = resumed.hook_output["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap();
    assert!(resumed_msg.contains("mode: listen"), "got: {resumed_msg}");
    assert!(
        resumed_msg.contains("unread_count: 1"),
        "got: {resumed_msg}"
    );
    assert!(
        resumed_msg.contains("wait(timeout_seconds: -1)"),
        "got: {resumed_msg}"
    );
    assert!(
        !resumed_msg.contains(&secret),
        "secret leaked on resumed pre-register: {resumed_msg}"
    );

    // 2b. Pre-1.5.29 fresh listen launch omits metadata.user_markdown (preventing protobuf
    // panics), directs parallel session-title + wait, and deduplicates Turn 1.
    let legacy_stdin = json!({
        "conversationId": "conv-legacy-1",
        "cwd": ws.path().to_string_lossy(),
        "hookEventName": "SessionStart",
        "lastUserInput": "/agentelegraph-e2e:agentelegraph register as \"agy-legacy\""
    })
    .to_string();
    let legacy_env = AntigravitySessionStartEnv {
        launch_name: Some("agy-legacy".to_owned()),
        launch_mode: Some(RegisterMode::Listen),
        state_dir: Some(state_dir.path().to_path_buf()),
        broker_base_url: Some(format!("http://{broker_addr}")),
        agy_version: Some("cli-1.5.26".to_owned()),
        ..Default::default()
    };
    let legacy = handle_session_start_at(&legacy_stdin, &legacy_env, 51_500).await;
    let legacy_step = &legacy.hook_output["injectSteps"][0]["systemMessage"];
    assert!(
        legacy_step.get("metadata").is_none(),
        "agy < 1.5.29 must never emit metadata.user_markdown: {legacy_step}"
    );
    let legacy_msg = legacy_step["systemMessage"].as_str().unwrap();
    assert!(legacy_msg.contains("agy-legacy"), "got: {legacy_msg}");
    assert!(
        legacy_msg.contains("session-title --set \"agy-legacy\""),
        "got: {legacy_msg}"
    );
    assert!(
        legacy_msg.contains("wait(timeout_seconds: -1)"),
        "got: {legacy_msg}"
    );
    assert!(
        legacy_msg.contains("Display this registration status verbatim"),
        "got: {legacy_msg}"
    );
    // Duplicate SessionStart for the same Turn 1 prompt returns {} (and PreInvocation also skips).
    let legacy_dup = handle_session_start_at(&legacy_stdin, &legacy_env, 51_600).await;
    assert_eq!(legacy_dup.hook_output, json!({}));

    // 3. Broker down degrades cleanly to {} (or cached resumed injectSteps) without failing.
    server.abort();
    let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_addr = closed_listener.local_addr().unwrap();
    drop(closed_listener);

    let down_env = AntigravitySessionStartEnv {
        launch_name: Some("agy-down".to_owned()),
        launch_mode: Some(RegisterMode::OnDemand),
        broker_base_url: Some(format!("http://{closed_addr}")),
        ..Default::default()
    };
    let down = handle_session_start_at(&stdin_json, &down_env, 52_000).await;
    assert_eq!(down.mux_title.as_deref(), Some("agy-down"));
    assert!(!down.title_updated);
    assert_eq!(down.hook_output, json!({}));
}

#[test]
fn plan_session_start_classifies_modes_and_title_plans_purely() {
    let payload = AntigravitySessionStartPayload {
        conversation_id: Some("conv-plan-1".to_owned()),
        cwd: Some("/work/repo".to_owned()),
        ..Default::default()
    };
    let base_env = AntigravitySessionStartEnv {
        ls_address: Some("127.0.0.1:4321".to_owned()),
        csrf_token: Some("tok-plan".to_owned()),
        broker_base_url: Some("http://127.0.0.1:7337".to_owned()),
        ..Default::default()
    };

    // 1. Named launch plans SyncLaunchTitle.
    let named_env = AntigravitySessionStartEnv {
        launch_name: Some("agy-alpha".to_owned()),
        ..base_env.clone()
    };
    let named_plan = plan_session_start(&payload, &named_env, None);
    assert_eq!(
        named_plan.mode,
        SessionStartMode::NamedLaunch {
            launch_name: "agy-alpha".to_owned()
        }
    );
    assert!(matches!(
        named_plan.title_plan,
        SessionStartTitlePlan::SyncLaunchTitle { ref target, .. } if target == "agy-alpha"
    ));

    // 2. Resumed launch with cached title skips ConversationService lookup.
    let cached_with_title = AntigravityConversationState {
        conversation_id: super::super::state_cache::ConversationId::parse("conv-plan-1").unwrap(),
        title: Some("agy-resumed".to_owned()),
        session_id: Some(SessionId::parse("agy-resumed").unwrap()),
        session_secret: None,
        mode: None,
        last_resume_token: None,
        host_runtime: None,
        app_data_dir: None,
        updated_at_ms: 1_000,
    };
    let cached_plan = plan_session_start(&payload, &base_env, Some(&cached_with_title));
    assert_eq!(
        cached_plan.mode,
        SessionStartMode::ResumedWithCachedTitle {
            title: "agy-resumed".to_owned()
        }
    );
    assert_eq!(cached_plan.title_plan, SessionStartTitlePlan::Skip);

    // 3. Resumed launch without cached title plans FetchLiveTitle when LS env exists.
    let uncached_plan = plan_session_start(&payload, &base_env, None);
    assert_eq!(
        uncached_plan.mode,
        SessionStartMode::ResumedWithoutCachedTitle
    );
    assert!(matches!(
        uncached_plan.title_plan,
        SessionStartTitlePlan::FetchLiveTitle(_)
    ));
}

#[tokio::test]
async fn session_start_pre_register_propagates_cmux_workspace_transcript_path_and_mode() {
    use crate::broker::BrokerService;
    use crate::config::load_config;
    use crate::server::build_router;
    use crate::storage::InMemoryStore;

    let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
        .unwrap()
        .config;
    let broker = BrokerService::new(
        Box::new(InMemoryStore::new()),
        config.sessions.clone(),
        config.display.clone(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = build_router(broker.clone(), &config);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let state_dir = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let env = AntigravitySessionStartEnv {
        launch_name: Some("agy-meta-peer".to_owned()),
        launch_mode: Some(RegisterMode::OnDemand),
        state_dir: Some(state_dir.path().to_path_buf()),
        surface_key: Some(SurfaceKey::Cmux("surface:7".to_owned())),
        cmux_workspace: Some("ws-alpha".to_owned()),
        cwd: Some(ws.path().to_path_buf()),
        broker_base_url: Some(format!("http://{addr}")),
        ..AntigravitySessionStartEnv::default()
    };
    let payload = json!({
        "conversationId": "conv-meta-1",
        "cwd": ws.path().to_string_lossy(),
        "transcriptPath": "/tmp/agy/conv-meta-1.jsonl",
    })
    .to_string();

    let outcome = handle_session_start_at(&payload, &env, 10_000).await;
    assert_eq!(outcome.mux_title.as_deref(), Some("agy-meta-peer"));

    let crate::core::QueryResponse::Sessions(sessions) = broker
        .query(crate::core::Query::default(), None)
        .await
        .unwrap()
        .data
    else {
        panic!("expected sessions response");
    };
    let peer = sessions
        .iter()
        .find(|s| s.session_id.as_str() == "agy-meta-peer")
        .unwrap();
    assert_eq!(peer.mode, RegisterMode::OnDemand);
    assert_eq!(
        peer.metadata.get("cmux_pane").map(String::as_str),
        Some("surface:7")
    );
    assert_eq!(
        peer.metadata.get("cmux_workspace").map(String::as_str),
        Some("ws-alpha")
    );
    assert_eq!(
        peer.metadata.get("transcript_path").map(String::as_str),
        Some("/tmp/agy/conv-meta-1.jsonl")
    );

    // Persisted conversation state records mode so resumed SessionStart preserves it.
    let cached = load_conversation_state(state_dir.path(), "conv-meta-1").unwrap();
    assert_eq!(cached.mode.as_deref(), Some("on-demand"));

    let resumed_env = AntigravitySessionStartEnv {
        launch_name: None,
        launch_mode: None,
        state_dir: Some(state_dir.path().to_path_buf()),
        cwd: Some(ws.path().to_path_buf()),
        broker_base_url: Some(format!("http://{addr}")),
        ..AntigravitySessionStartEnv::default()
    };
    let _ = handle_session_start_at(&payload, &resumed_env, 11_000).await;
    let crate::core::QueryResponse::Sessions(sessions_after) = broker
        .query(crate::core::Query::default(), None)
        .await
        .unwrap()
        .data
    else {
        panic!("expected sessions response");
    };
    let peer_after = sessions_after
        .iter()
        .find(|s| s.session_id.as_str() == "agy-meta-peer")
        .unwrap();
    assert_eq!(peer_after.mode, RegisterMode::OnDemand);

    server.abort();
}
