//! Antigravity `PreToolUse` hook enforcing session-name parity via local `ConversationService`.

use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::hooks::{HookDecision, HookError, is_register_tool_name, validate_session_name_parity};

#[derive(Debug, Deserialize)]
struct AntigravityPreToolUsePayload {
    #[serde(default)]
    tool_name: String,
    #[serde(default)]
    tool_input: Value,
    #[serde(default)]
    arguments: Value,
}

/// Environment context injected by Antigravity CLI into hook subprocesses.
#[derive(Debug, Clone)]
pub struct ConversationServiceEnv {
    pub ls_address: String,
    pub csrf_token: String,
    pub conversation_id: String,
}

impl ConversationServiceEnv {
    pub fn from_env() -> Result<Self, HookError> {
        let read_var = |var: &str| {
            std::env::var(var)
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| HookError::MissingEnv {
                    var: var.to_owned(),
                })
        };
        Ok(Self {
            ls_address: read_var("ANTIGRAVITY_LS_ADDRESS")?,
            csrf_token: read_var("ANTIGRAVITY_CSRF_TOKEN")?,
            conversation_id: read_var("ANTIGRAVITY_CONVERSATION_ID")?,
        })
    }
}

/// Evaluates an Antigravity `PreToolUse` payload against `ConversationService`.
///
/// If the conversation has no title yet and `session_id` is provided, sets the
/// conversation title via `UpdateConversation` so both names match identically.
pub async fn evaluate_payload(
    raw_json: &str,
    env: &ConversationServiceEnv,
) -> Result<HookDecision, HookError> {
    let payload: AntigravityPreToolUsePayload = serde_json::from_str(raw_json)?;
    if !is_register_tool_name(&payload.tool_name) {
        return Ok(HookDecision::Allow);
    }

    let requested = payload
        .tool_input
        .get("session_id")
        .or_else(|| payload.arguments.get("session_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let client = Client::new();
    let current_title = get_conversation_title(&client, env).await?;

    if current_title.is_none()
        && let Some(req) = requested
    {
        update_conversation_title(&client, env, req).await?;
        return Ok(HookDecision::Allow);
    }

    Ok(validate_session_name_parity(
        requested,
        current_title.as_deref(),
        "run `/rename <name>`",
    ))
}

/// Pure extraction of a conversation's title from a `GetConversation` JSON response.
pub fn extract_conversation_title(body: &Value) -> Option<String> {
    body.get("conversation")
        .and_then(|c| c.get("title"))
        .or_else(|| body.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

async fn get_conversation_title(
    client: &Client,
    env: &ConversationServiceEnv,
) -> Result<Option<String>, HookError> {
    let url = format!(
        "http://{}/product.v1.ConversationService/GetConversation",
        env.ls_address
    );
    let resp = client
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Connect-Protocol-Version", "1")
        .header("x-antigravity-csrf-token", &env.csrf_token)
        .json(&json!({ "conversationId": env.conversation_id }))
        .send()
        .await?
        .error_for_status()?;
    let body: Value = resp.json().await?;
    Ok(extract_conversation_title(&body))
}

async fn update_conversation_title(
    client: &Client,
    env: &ConversationServiceEnv,
    title: &str,
) -> Result<(), HookError> {
    let url = format!(
        "http://{}/product.v1.ConversationService/UpdateConversation",
        env.ls_address
    );
    let _ = client
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Connect-Protocol-Version", "1")
        .header("x-antigravity-csrf-token", &env.csrf_token)
        .json(&json!({
            "conversationId": env.conversation_id,
            "title": title,
        }))
        .send()
        .await?
        .error_for_status()?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::extract::State;
    use axum::routing::post;
    use axum::{Json, Router};
    use tokio::net::TcpListener;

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
                            Json(json!({ "conversation": { "title": title } }))
                        },
                    ),
                )
                .route(
                    "/product.v1.ConversationService/UpdateConversation",
                    post(
                        |State(state): State<Arc<Mutex<Option<String>>>>,
                         Json(body): Json<Value>| async move {
                            if let Some(t) = body.get("title").and_then(Value::as_str) {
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

        // 1. Unset title auto-syncs to requested session_id and allows.
        let first_payload = json!({
            "tool_name": "agentelegraph:register",
            "tool_input": { "session_id": "agy-alpha" },
        })
        .to_string();
        assert_eq!(
            evaluate_payload(&first_payload, &env).await.unwrap(),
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
            evaluate_payload(&mismatch_payload, &env).await.unwrap(),
            HookDecision::Deny { .. }
        ));
    }

    #[tokio::test]
    async fn antigravity_hook_errors_on_non_2xx_update_conversation() {
        let app = Router::new()
            .route(
                "/product.v1.ConversationService/GetConversation",
                post(|| async { Json(json!({ "conversation": { "title": null } })) }),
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
        let err = evaluate_payload(&payload, &env).await.unwrap_err();
        assert!(
            matches!(err, HookError::Http(_)),
            "expected HookError::Http, got: {err:?}"
        );
    }
}
