use std::process::ExitCode;

use serde::Serialize;

use agentelegraph::hooks::HookError;
use agentelegraph::hooks::antigravity::{
    ConversationServiceEnv, conversation_service_client, get_conversation_title,
    update_conversation_title,
};
use agentelegraph::launch::sync_mux_title_from_env;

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

async fn execute_title_action(
    env: &ConversationServiceEnv,
    action: TitleAction<'_>,
) -> Result<SessionTitleOutput, HookError> {
    let client = conversation_service_client()?;
    match action {
        TitleAction::Get => {
            let title = get_conversation_title(&client, env).await?;
            Ok(SessionTitleOutput {
                title,
                updated: false,
            })
        }
        TitleAction::Set(name) => {
            update_conversation_title(&client, env, name).await?;
            Ok(SessionTitleOutput {
                title: Some(name.to_owned()),
                updated: true,
            })
        }
        TitleAction::Ensure(default_name) => {
            if let Some(existing) = get_conversation_title(&client, env).await? {
                Ok(SessionTitleOutput {
                    title: Some(existing),
                    updated: false,
                })
            } else {
                update_conversation_title(&client, env, default_name).await?;
                Ok(SessionTitleOutput {
                    title: Some(default_name.to_owned()),
                    updated: true,
                })
            }
        }
    }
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

    let result = match execute_title_action(&env, action).await {
        Ok(out) => out,
        Err(err) => {
            eprintln!("session-title error: {err}");
            return ExitCode::FAILURE;
        }
    };

    if result.updated
        && let Some(title) = result.title.as_deref()
    {
        sync_mux_title_from_env(title);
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

        let initial = execute_title_action(&env, TitleAction::Get).await.unwrap();
        assert_eq!(
            initial,
            SessionTitleOutput {
                title: None,
                updated: false,
            }
        );

        let ensured_first = execute_title_action(&env, TitleAction::Ensure("agentelegraph"))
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

        let ensured_second = execute_title_action(&env, TitleAction::Ensure("other-name"))
            .await
            .unwrap();
        assert_eq!(
            ensured_second,
            SessionTitleOutput {
                title: Some("agentelegraph".to_owned()),
                updated: false,
            }
        );

        let forced = execute_title_action(&env, TitleAction::Set("renamed-agy"))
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
    }
}
