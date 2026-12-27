use std::path::Path;
use std::process::ExitCode;
use std::time::Instant;

use reqwest::Client;
use serde::Serialize;

use agentelegraph::hooks::HookError;
use agentelegraph::hooks::antigravity::{
    ConversationServiceEnv, ConversationStateUpdate, antigravity_app_data_dir_from_env,
    conversation_service_client, default_state_dir, detect_antigravity_host_runtime_from_env,
    get_conversation_title, update_conversation_state, update_conversation_title,
};
use agentelegraph::launch::sync_mux_title_from_env_async;
use agentelegraph::util::now_unix_ms;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TitleAction<'a> {
    Get,
    Set(&'a str),
    Ensure(&'a str),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct SessionTitleOutput {
    title: Option<String>,
    updated: bool,
}

async fn execute_title_action_with_client(
    client: &Client,
    env: &ConversationServiceEnv,
    action: TitleAction<'_>,
    state_dir: Option<&Path>,
    now_ms: i64,
) -> Result<SessionTitleOutput, HookError> {
    let output = match action {
        TitleAction::Get => {
            let title = get_conversation_title(client, env).await?;
            SessionTitleOutput {
                title,
                updated: false,
            }
        }
        TitleAction::Set(name) => {
            update_conversation_title(client, env, name).await?;
            SessionTitleOutput {
                title: Some(name.to_owned()),
                updated: true,
            }
        }
        TitleAction::Ensure(default_name) => {
            if let Some(existing) = get_conversation_title(client, env).await? {
                SessionTitleOutput {
                    title: Some(existing),
                    updated: false,
                }
            } else {
                update_conversation_title(client, env, default_name).await?;
                SessionTitleOutput {
                    title: Some(default_name.to_owned()),
                    updated: true,
                }
            }
        }
    };

    if let (Some(dir), Some(title)) = (state_dir, output.title.as_deref()) {
        let host_runtime = detect_antigravity_host_runtime_from_env(None);
        let app_data_dir = antigravity_app_data_dir_from_env();
        let _ = update_conversation_state(
            dir,
            &env.conversation_id,
            ConversationStateUpdate {
                title: Some(title),
                host_runtime,
                app_data_dir: app_data_dir.as_deref(),
                ..ConversationStateUpdate::default()
            },
            now_ms,
        );
    }

    Ok(output)
}

async fn execute_title_action(
    env: &ConversationServiceEnv,
    action: TitleAction<'_>,
    state_dir: Option<&Path>,
    now_ms: i64,
) -> Result<SessionTitleOutput, HookError> {
    let client = conversation_service_client()?;
    execute_title_action_with_client(&client, env, action, state_dir, now_ms).await
}

pub async fn run(set: Option<&str>, ensure: Option<&str>, json_output: bool) -> ExitCode {
    let action = match (set, ensure) {
        (Some(raw), None) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                eprintln!("session-title error: --set value must not be empty");
                return ExitCode::FAILURE;
            }
            TitleAction::Set(trimmed)
        }
        (None, Some(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                eprintln!("session-title error: --ensure value must not be empty");
                return ExitCode::FAILURE;
            }
            TitleAction::Ensure(trimmed)
        }
        (None, None) => TitleAction::Get,
        (Some(_), Some(_)) => {
            eprintln!("session-title error: --set and --ensure are mutually exclusive");
            return ExitCode::FAILURE;
        }
    };

    let Some(env) = ConversationServiceEnv::from_env() else {
        eprintln!(
            "session-title error: ANTIGRAVITY_LS_ADDRESS, ANTIGRAVITY_CSRF_TOKEN, and ANTIGRAVITY_CONVERSATION_ID must be set"
        );
        return ExitCode::FAILURE;
    };

    let state_dir = default_state_dir();
    let rpc_started = Instant::now();
    let result = match execute_title_action(&env, action, state_dir.as_deref(), now_unix_ms()).await
    {
        Ok(out) => {
            tracing::debug!(
                elapsed_ms = rpc_started.elapsed().as_millis(),
                updated = out.updated,
                "ConversationService session-title action completed"
            );
            out
        }
        Err(err) => {
            tracing::debug!(
                elapsed_ms = rpc_started.elapsed().as_millis(),
                error = %err,
                "ConversationService session-title action failed"
            );
            eprintln!("session-title error: {err}");
            return ExitCode::FAILURE;
        }
    };

    if result.updated
        && let Some(title) = result.title.as_deref()
    {
        let mux_started = Instant::now();
        sync_mux_title_from_env_async(title).await;
        tracing::debug!(
            elapsed_ms = mux_started.elapsed().as_millis(),
            "mux title sync completed"
        );
    }

    if json_output {
        match serde_json::to_string_pretty(&result) {
            Ok(rendered) => println!("{rendered}"),
            Err(err) => {
                eprintln!("session-title error: failed to format JSON: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else if let Some(title) = result.title {
        println!("{title}");
    }

    ExitCode::SUCCESS
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::extract::State;
    use axum::routing::post;
    use axum::{Json, Router};
    use serde_json::{Value, json};
    use tokio::net::TcpListener;

    use super::*;

    async fn start_mock_conversation_service(
        initial_title: Option<&str>,
    ) -> (ConversationServiceEnv, Arc<Mutex<Option<String>>>) {
        let state: Arc<Mutex<Option<String>>> =
            Arc::new(Mutex::new(initial_title.map(ToOwned::to_owned)));

        let app =
            Router::new()
                .route(
                    "/product.v1.ConversationService/GetConversation",
                    post(
                        |State(stored): State<Arc<Mutex<Option<String>>>>| async move {
                            let title = stored.lock().unwrap().clone();
                            Json(json!({
                                "id": "conv-1",
                                "annotations": { "title": title },
                            }))
                        },
                    ),
                )
                .route(
                    "/product.v1.ConversationService/UpdateConversation",
                    post(
                        |State(stored): State<Arc<Mutex<Option<String>>>>,
                         Json(body): Json<Value>| async move {
                            if let Some(t) = body
                                .get("annotations")
                                .and_then(|a| a.get("title"))
                                .and_then(Value::as_str)
                            {
                                *stored.lock().unwrap() = Some(t.to_owned());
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

        let env = ConversationServiceEnv {
            ls_address: addr.to_string(),
            csrf_token: "test-csrf".to_owned(),
            conversation_id: "conv-1".to_owned(),
        };
        (env, state)
    }

    #[tokio::test]
    async fn session_title_get_ensure_and_set_round_trip() {
        let (env, state) = start_mock_conversation_service(None).await;
        let state_dir = tempfile::tempdir().unwrap();

        let initial = execute_title_action(&env, TitleAction::Get, Some(state_dir.path()), 1_000)
            .await
            .unwrap();
        assert_eq!(
            initial,
            SessionTitleOutput {
                title: None,
                updated: false,
            }
        );
        assert_eq!(
            agentelegraph::hooks::antigravity::load_conversation_state(state_dir.path(), "conv-1"),
            None
        );

        let ensured_first = execute_title_action(
            &env,
            TitleAction::Ensure("agentelegraph"),
            Some(state_dir.path()),
            2_000,
        )
        .await
        .unwrap();
        assert_eq!(
            ensured_first,
            SessionTitleOutput {
                title: Some("agentelegraph".to_owned()),
                updated: true,
            }
        );
        assert_eq!(state.lock().unwrap().as_deref(), Some("agentelegraph"));
        let cached_after_ensure =
            agentelegraph::hooks::antigravity::load_conversation_state(state_dir.path(), "conv-1")
                .unwrap();
        assert_eq!(cached_after_ensure.title.as_deref(), Some("agentelegraph"));
        assert_eq!(cached_after_ensure.updated_at_ms, 2_000);

        // Pre-populate registration credentials and verify --set preserves them while updating title.
        agentelegraph::hooks::antigravity::record_registration_credentials(
            state_dir.path(),
            "conv-1",
            "agentelegraph",
            "sec-keep-me",
            2_500,
        )
        .unwrap();

        let ensured_second = execute_title_action(
            &env,
            TitleAction::Ensure("other-name"),
            Some(state_dir.path()),
            3_000,
        )
        .await
        .unwrap();
        assert_eq!(
            ensured_second,
            SessionTitleOutput {
                title: Some("agentelegraph".to_owned()),
                updated: false,
            }
        );

        let forced = execute_title_action(
            &env,
            TitleAction::Set("renamed-agy"),
            Some(state_dir.path()),
            4_000,
        )
        .await
        .unwrap();
        assert_eq!(
            forced,
            SessionTitleOutput {
                title: Some("renamed-agy".to_owned()),
                updated: true,
            }
        );
        assert_eq!(state.lock().unwrap().as_deref(), Some("renamed-agy"));

        let cached_after_set =
            agentelegraph::hooks::antigravity::load_conversation_state(state_dir.path(), "conv-1")
                .unwrap();
        assert_eq!(cached_after_set.title.as_deref(), Some("renamed-agy"));
        assert_eq!(
            cached_after_set
                .session_id
                .as_ref()
                .map(agentelegraph::core::SessionId::as_str),
            Some("agentelegraph")
        );
        assert_eq!(
            cached_after_set
                .session_secret
                .as_ref()
                .map(agentelegraph::core::SessionSecret::as_str),
            Some("sec-keep-me")
        );
        assert_eq!(cached_after_set.updated_at_ms, 4_000);
    }

    #[tokio::test]
    async fn session_title_set_fails_fast_on_stalled_conversation_service_without_writing_cache() {
        use std::time::Duration;

        use agentelegraph::hooks::antigravity::{
            conversation_service_client_with_timeouts, load_conversation_state,
        };

        let app = Router::new().route(
            "/product.v1.ConversationService/UpdateConversation",
            post(|| async {
                tokio::time::sleep(Duration::from_secs(2)).await;
                Json(json!({}))
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let env = ConversationServiceEnv {
            ls_address: addr.to_string(),
            csrf_token: "test-csrf".to_owned(),
            conversation_id: "conv-slow".to_owned(),
        };
        let state_dir = tempfile::tempdir().unwrap();
        let client = conversation_service_client_with_timeouts(
            Duration::from_millis(200),
            Duration::from_millis(150),
        )
        .unwrap();

        let started = Instant::now();
        let err = execute_title_action_with_client(
            &client,
            &env,
            TitleAction::Set("never-cached"),
            Some(state_dir.path()),
            5_000,
        )
        .await
        .expect_err("stalled UpdateConversation must fail fast");

        assert!(
            started.elapsed() < Duration::from_secs(1),
            "expected bounded timeout, took {:?}",
            started.elapsed()
        );
        assert!(matches!(err, HookError::Http(_)), "got: {err:?}");
        assert_eq!(load_conversation_state(state_dir.path(), "conv-slow"), None);
    }
}
