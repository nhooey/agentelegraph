//! Antigravity `PreToolUse` register and `wait_for_message` hook handler.

use std::path::Path;

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::hooks::{
    HookDecision, HookError, is_register_tool_name, is_wait_for_message_tool_name,
    validate_session_name_parity,
};
use crate::util::now_unix_ms;
use crate::util::xdg::non_empty_trimmed;

use super::client::{
    ConversationServiceEnv, conversation_service_client, get_conversation_title,
    update_conversation_title,
};
use super::state_cache::{
    AntigravityConversationState, load_conversation_state, record_conversation_title,
};
use super::{AntigravityToolCall, is_broker_server_name};

const ANTIGRAVITY_RENAME_HINT: &str =
    "run `agentelegraph session-title --ensure` or `/rename <name>`";

#[derive(Debug, Clone, PartialEq, Eq)]
enum ToolInputShape {
    Direct(Map<String, Value>),
    CallMcpTool(Map<String, Value>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum BrokerPreToolInput<'a> {
    NotBrokerTool,
    Register {
        session_id: Option<&'a str>,
        has_session_secret: bool,
        shape: ToolInputShape,
    },
    WaitForMessage {
        session_id: Option<&'a str>,
        has_session_secret: bool,
        shape: ToolInputShape,
    },
}

#[derive(Debug, Deserialize)]
struct AntigravityPreToolUsePayload {
    #[serde(default, rename = "conversationId", alias = "conversation_id")]
    conversation_id: Option<String>,
    #[serde(default, rename = "toolCall")]
    tool_call: Option<AntigravityToolCall>,
    #[serde(default)]
    tool_name: String,
    #[serde(default)]
    tool_input: Value,
    #[serde(default)]
    arguments: Value,
}

/// Pure decision for synchronizing an Antigravity conversation title with a
/// `register` call's requested `session_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TitleSyncAction {
    /// Conversation has no title yet and a non-empty `session_id` was requested;
    /// initialize the conversation title to match.
    SetInitialTitle(String),
    /// Delegate to standard session-name parity validation.
    ValidateParity,
}

/// Decides whether to initialize an unset conversation title or validate parity
/// against the existing title.
pub fn decide_title_sync_action(
    current_title: Option<&str>,
    requested: Option<&str>,
) -> TitleSyncAction {
    match (
        non_empty_trimmed(current_title),
        non_empty_trimmed(requested),
    ) {
        (None, Some(req)) => TitleSyncAction::SetInitialTitle(req.to_owned()),
        (None, None) | (Some(_), _) => TitleSyncAction::ValidateParity,
    }
}

/// Outcome of evaluating an Antigravity `PreToolUse` payload for `register` or `wait_for_message`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreRegisterOutcome {
    pub decision: HookDecision,
    pub resolved_title: Option<String>,
}

/// Extracts `conversationId` (or `conversation_id`) from a raw Antigravity hook JSON payload.
pub fn extract_payload_conversation_id(raw_json: &str) -> Option<String> {
    let parsed: Value = serde_json::from_str(raw_json).ok()?;
    parsed
        .get("conversationId")
        .or_else(|| parsed.get("conversation_id"))
        .and_then(Value::as_str)
        .and_then(|s| non_empty_trimmed(Some(s)))
        .map(ToOwned::to_owned)
}

/// Evaluates an Antigravity `PreToolUse` payload against live `ConversationService` and the
/// local per-conversation state cache.
///
/// - For `register`:
///   - When `env` is `Some`, live `ConversationService` takes precedence (auto-setting an unset
///     title or validating parity, and persisting the confirmed title into `state_dir`).
///   - When `env` is `None`, falls back to validating parity against any cached `title` for
///     `conversationId` (blocking drifted/guessed `session_id`s after compaction), while still
///     allowing brand-new conversations with no cached title yet.
///   - When allowed and `session_secret` is omitted, injects the cached `session_secret` via
///     `updatedInput` if a cached record exists with a matching `session_id`.
/// - For `wait_for_message`:
///   - When `session_secret` is omitted and a cached record exists for `conversationId` with a
///     matching `session_id`, injects `session_secret` via `updatedInput`.
pub async fn evaluate_pre_register_with_state(
    raw_json: &str,
    env: Option<&ConversationServiceEnv>,
    state_dir: Option<&Path>,
    fallback_conversation_id: Option<&str>,
    now_ms: i64,
) -> Result<PreRegisterOutcome, HookError> {
    let payload: AntigravityPreToolUsePayload = serde_json::from_str(raw_json)?;
    let conv_id = non_empty_trimmed(payload.conversation_id.as_deref())
        .or_else(|| env.map(|e| e.conversation_id.as_str()))
        .or_else(|| non_empty_trimmed(fallback_conversation_id));
    let cached = state_dir
        .zip(conv_id)
        .and_then(|(dir, cid)| load_conversation_state(dir, cid));

    match extract_broker_pre_tool_input(&payload) {
        BrokerPreToolInput::NotBrokerTool => Ok(PreRegisterOutcome {
            decision: HookDecision::Allow,
            resolved_title: None,
        }),
        BrokerPreToolInput::WaitForMessage {
            session_id,
            has_session_secret,
            shape,
        } => Ok(PreRegisterOutcome {
            decision: maybe_inject_cached_secret(
                session_id,
                has_session_secret,
                cached.as_ref(),
                shape,
            ),
            resolved_title: None,
        }),
        BrokerPreToolInput::Register {
            session_id: requested,
            has_session_secret,
            shape,
        } => {
            if let Some(env) = env {
                let client = conversation_service_client()?;
                let current_title = get_conversation_title(&client, env).await?;

                match decide_title_sync_action(current_title.as_deref(), requested) {
                    TitleSyncAction::SetInitialTitle(title) => {
                        update_conversation_title(&client, env, &title).await?;
                        if let Some(dir) = state_dir {
                            let _ = record_conversation_title(
                                dir,
                                &env.conversation_id,
                                &title,
                                now_ms,
                            );
                        }
                        let decision = maybe_inject_cached_secret(
                            Some(title.as_str()),
                            has_session_secret,
                            cached.as_ref(),
                            shape,
                        );
                        Ok(PreRegisterOutcome {
                            decision,
                            resolved_title: Some(title),
                        })
                    }
                    TitleSyncAction::ValidateParity => {
                        let parity = validate_session_name_parity(
                            requested,
                            current_title.as_deref(),
                            ANTIGRAVITY_RENAME_HINT,
                        );
                        match parity {
                            HookDecision::Deny { reason } => Ok(PreRegisterOutcome {
                                decision: HookDecision::Deny { reason },
                                resolved_title: None,
                            }),
                            HookDecision::Allow | HookDecision::AllowWithUpdatedInput(_) => {
                                if let (Some(dir), Some(title)) =
                                    (state_dir, current_title.as_deref())
                                {
                                    let _ = record_conversation_title(
                                        dir,
                                        &env.conversation_id,
                                        title,
                                        now_ms,
                                    );
                                }
                                let decision = maybe_inject_cached_secret(
                                    requested,
                                    has_session_secret,
                                    cached.as_ref(),
                                    shape,
                                );
                                Ok(PreRegisterOutcome {
                                    decision,
                                    resolved_title: current_title,
                                })
                            }
                        }
                    }
                }
            } else {
                let cached_title = cached
                    .as_ref()
                    .and_then(|state| non_empty_trimmed(state.title.as_deref()));
                if let Some(expected_title) = cached_title {
                    let parity = validate_session_name_parity(
                        requested,
                        Some(expected_title),
                        ANTIGRAVITY_RENAME_HINT,
                    );
                    match parity {
                        HookDecision::Deny { reason } => Ok(PreRegisterOutcome {
                            decision: HookDecision::Deny { reason },
                            resolved_title: None,
                        }),
                        HookDecision::Allow | HookDecision::AllowWithUpdatedInput(_) => {
                            let decision = maybe_inject_cached_secret(
                                requested,
                                has_session_secret,
                                cached.as_ref(),
                                shape,
                            );
                            Ok(PreRegisterOutcome {
                                decision,
                                resolved_title: Some(expected_title.to_owned()),
                            })
                        }
                    }
                } else {
                    let decision = maybe_inject_cached_secret(
                        requested,
                        has_session_secret,
                        cached.as_ref(),
                        shape,
                    );
                    Ok(PreRegisterOutcome {
                        decision,
                        resolved_title: requested.map(ToOwned::to_owned),
                    })
                }
            }
        }
    }
}

/// Evaluates an Antigravity `PreToolUse` payload against `ConversationService` without
/// touching local disk state (used by hermetic callers and unit tests).
pub async fn evaluate_pre_register(
    raw_json: &str,
    env: Option<&ConversationServiceEnv>,
) -> Result<PreRegisterOutcome, HookError> {
    evaluate_pre_register_with_state(raw_json, env, None, None, now_unix_ms()).await
}

/// Evaluates an Antigravity `PreToolUse` payload against `ConversationService`.
///
/// When `env` is `None` (because `ANTIGRAVITY_*` variables are not injected into
/// the hook subprocess), allows the tool call so `register` is not blocked.
/// When `env` is `Some`, enforces conversation-title parity and sets an unset
/// conversation title via `UpdateConversation` so both names match identically.
pub async fn evaluate_payload(
    raw_json: &str,
    env: Option<&ConversationServiceEnv>,
) -> Result<HookDecision, HookError> {
    Ok(evaluate_pre_register(raw_json, env).await?.decision)
}

fn maybe_inject_cached_secret(
    requested_session_id: Option<&str>,
    has_session_secret: bool,
    cached: Option<&AntigravityConversationState>,
    shape: ToolInputShape,
) -> HookDecision {
    if has_session_secret {
        return HookDecision::Allow;
    }
    let Some(req) = non_empty_trimmed(requested_session_id) else {
        return HookDecision::Allow;
    };
    let Some(state) = cached else {
        return HookDecision::Allow;
    };
    if non_empty_trimmed(state.session_id.as_deref()) != Some(req) {
        return HookDecision::Allow;
    }
    let Some(secret) = non_empty_trimmed(state.session_secret.as_deref()) else {
        return HookDecision::Allow;
    };
    HookDecision::AllowWithUpdatedInput(inject_session_secret(shape, secret))
}

fn inject_session_secret(shape: ToolInputShape, secret: &str) -> Value {
    match shape {
        ToolInputShape::Direct(base) => {
            let updated: Map<String, Value> = base
                .into_iter()
                .chain(std::iter::once((
                    "session_secret".to_owned(),
                    Value::String(secret.to_owned()),
                )))
                .collect();
            Value::Object(updated)
        }
        ToolInputShape::CallMcpTool(base) => {
            let inner_args: Map<String, Value> = base
                .get("Arguments")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .chain(std::iter::once((
                    "session_secret".to_owned(),
                    Value::String(secret.to_owned()),
                )))
                .collect();
            let updated: Map<String, Value> = base
                .into_iter()
                .chain(std::iter::once((
                    "Arguments".to_owned(),
                    Value::Object(inner_args),
                )))
                .collect();
            Value::Object(updated)
        }
    }
}

fn has_non_empty_string_field(value: &Value, key: &str) -> bool {
    value
        .get(key)
        .and_then(Value::as_str)
        .and_then(|s| non_empty_trimmed(Some(s)))
        .is_some()
}

/// Extracts `register` or `wait_for_message` arguments if the hook payload targets `agentelegraph`.
fn extract_broker_pre_tool_input(payload: &AntigravityPreToolUsePayload) -> BrokerPreToolInput<'_> {
    let (name, args) = match &payload.tool_call {
        Some(tc) => (tc.name.as_str(), &tc.args),
        None => {
            let input = if !payload.tool_input.is_null() {
                &payload.tool_input
            } else {
                &payload.arguments
            };
            (payload.tool_name.as_str(), input)
        }
    };

    if name == "call_mcp_tool" {
        let Some(server) = args.get("ServerName").and_then(Value::as_str) else {
            return BrokerPreToolInput::NotBrokerTool;
        };
        let Some(tool) = args.get("ToolName").and_then(Value::as_str) else {
            return BrokerPreToolInput::NotBrokerTool;
        };
        if !is_broker_server_name(server) {
            return BrokerPreToolInput::NotBrokerTool;
        }
        let inner = args.get("Arguments");
        let session_id = inner
            .and_then(|a| a.get("session_id"))
            .and_then(Value::as_str)
            .and_then(|s| non_empty_trimmed(Some(s)));
        let has_session_secret =
            inner.is_some_and(|a| has_non_empty_string_field(a, "session_secret"));
        let shape = ToolInputShape::CallMcpTool(args.as_object().cloned().unwrap_or_default());
        return match tool {
            "register" => BrokerPreToolInput::Register {
                session_id,
                has_session_secret,
                shape,
            },
            "wait_for_message" => BrokerPreToolInput::WaitForMessage {
                session_id,
                has_session_secret,
                shape,
            },
            _ => BrokerPreToolInput::NotBrokerTool,
        };
    }

    let is_register = is_register_tool_name(name);
    let is_wait = is_wait_for_message_tool_name(name);
    if !is_register && !is_wait {
        return BrokerPreToolInput::NotBrokerTool;
    }

    let session_id = args
        .get("session_id")
        .or_else(|| payload.arguments.get("session_id"))
        .and_then(Value::as_str)
        .and_then(|s| non_empty_trimmed(Some(s)));
    let has_session_secret = has_non_empty_string_field(args, "session_secret")
        || has_non_empty_string_field(&payload.arguments, "session_secret");
    let base_map = args
        .as_object()
        .or_else(|| payload.arguments.as_object())
        .cloned()
        .unwrap_or_default();
    let shape = ToolInputShape::Direct(base_map);

    if is_register {
        BrokerPreToolInput::Register {
            session_id,
            has_session_secret,
            shape,
        }
    } else {
        BrokerPreToolInput::WaitForMessage {
            session_id,
            has_session_secret,
            shape,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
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
                        |State(state): State<Arc<Mutex<Option<String>>>>,
                         Json(body): Json<Value>| async move {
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

        // 1. Unset title auto-syncs to requested session_id and allows.
        let first_payload = json!({
            "tool_name": "agentelegraph:register",
            "tool_input": { "session_id": "agy-alpha" },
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
                        "Arguments": { "session_id": "agy-alpha" }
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
                post(|| async {
                    Json(json!({ "id": "conv-1", "annotations": { "title": null } }))
                }),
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
                    "Arguments": { "session_id": "agentelegraph" }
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
                    "Arguments": { "session_id": "agentelegraph: renamed" }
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
                    "Arguments": { "session_id": "first-name" }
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
            "tool_input": { "session_id": "agy-real" }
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
        record_conversation_title(state_dir.path(), "conv-live", "stale-cached-title", 1_000)
            .unwrap();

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
            "tool_input": { "session_id": "live-renamed-title" }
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
                "updatedInput": {
                    "session_id": "agy-peer",
                    "vendor": "antigravity",
                    "workspace": "/work/repo",
                    "session_secret": "sec-cached-999",
                }
            })
        );

        // 2. call_mcp_tool register call injects session_secret inside Arguments.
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
                    "session_secret": "sec-cached-999",
                }
            }))
        );

        // 3. Explicit session_secret is not overwritten (returns plain Allow).
        let explicit_secret = json!({
            "conversationId": "conv-sec",
            "tool_name": "mcp_agentelegraph_broker_register",
            "tool_input": {
                "session_id": "agy-peer",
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

        // 4. wait_for_message (direct and call_mcp_tool) injects session_secret when session_id matches.
        let wait_direct = json!({
            "conversationId": "conv-sec",
            "tool_name": "mcp_agentelegraph_broker_wait_for_message",
            "tool_input": {
                "session_id": "agy-peer",
                "timeout_seconds": -1
            }
        })
        .to_string();
        let wait_direct_out = evaluate_pre_register_with_state(
            &wait_direct,
            None,
            Some(state_dir.path()),
            None,
            3_500,
        )
        .await
        .unwrap();
        assert_eq!(
            wait_direct_out.decision,
            HookDecision::AllowWithUpdatedInput(json!({
                "session_id": "agy-peer",
                "timeout_seconds": -1,
                "session_secret": "sec-cached-999",
            }))
        );
        assert_eq!(wait_direct_out.resolved_title, None);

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
        let wait_wrapped_out = evaluate_pre_register_with_state(
            &wait_wrapped,
            None,
            Some(state_dir.path()),
            None,
            4_000,
        )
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
                    "session_secret": "sec-cached-999",
                }
            }))
        );

        // 5. wait_for_message for a different session_id does NOT receive the cached secret.
        let wait_other = json!({
            "conversationId": "conv-sec",
            "tool_name": "mcp_agentelegraph_broker_wait_for_message",
            "tool_input": { "session_id": "other-peer", "timeout_seconds": 0 }
        })
        .to_string();
        let wait_other_out = evaluate_pre_register_with_state(
            &wait_other,
            None,
            Some(state_dir.path()),
            None,
            4_500,
        )
        .await
        .unwrap();
        assert_eq!(wait_other_out.decision, HookDecision::Allow);
    }
}
