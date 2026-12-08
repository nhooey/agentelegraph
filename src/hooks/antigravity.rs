//! Antigravity `SessionStart`, `PreInvocation`, and `PreToolUse` hooks for `agentelegraph`.

use std::path::Path;
use std::time::Duration;

use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::hooks::timing::{RegisterTimingRecord, parse_register_prompt, record_register_timing};
use crate::hooks::{HookDecision, HookError, is_register_tool_name, validate_session_name_parity};
use crate::launch::ENV_LAUNCH_NAME;
use crate::util::xdg::non_empty_trimmed;

const CONVERSATION_SERVICE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RegisterHookInput<'a> {
    NotRegisterTool,
    Register { session_id: Option<&'a str> },
}

#[derive(Debug, Deserialize)]
struct AntigravityToolCall {
    #[serde(default)]
    name: String,
    #[serde(default)]
    args: Value,
}

#[derive(Debug, Deserialize)]
struct AntigravityPreToolUsePayload {
    #[serde(default, rename = "toolCall")]
    tool_call: Option<AntigravityToolCall>,
    #[serde(default)]
    tool_name: String,
    #[serde(default)]
    tool_input: Value,
    #[serde(default)]
    arguments: Value,
}

/// Antigravity `SessionStart` hook payload received on stdin.
#[derive(Debug, Default, Deserialize)]
pub struct AntigravitySessionStartPayload {
    #[serde(default, rename = "conversationId")]
    pub conversation_id: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default, rename = "workspacePaths")]
    pub workspace_paths: Vec<String>,
}

/// Environment inputs read by the Antigravity `SessionStart` hook (injectable for hermetic tests).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AntigravitySessionStartEnv {
    pub launch_name: Option<String>,
    pub ls_address: Option<String>,
    pub csrf_token: Option<String>,
    pub conversation_id: Option<String>,
}

impl AntigravitySessionStartEnv {
    /// Reads `AGENTELEGRAPH_LAUNCH_NAME` and `ANTIGRAVITY_*` variables via an injectable lookup.
    pub fn from_lookup<F>(lookup: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let clean = |key: &str| {
            let raw = lookup(key);
            non_empty_trimmed(raw.as_deref()).map(ToOwned::to_owned)
        };
        Self {
            launch_name: clean(ENV_LAUNCH_NAME),
            ls_address: clean("ANTIGRAVITY_LS_ADDRESS"),
            csrf_token: clean("ANTIGRAVITY_CSRF_TOKEN"),
            conversation_id: clean("ANTIGRAVITY_CONVERSATION_ID"),
        }
    }

    /// Reads `AGENTELEGRAPH_LAUNCH_NAME` and `ANTIGRAVITY_*` variables from the process environment.
    pub fn from_env() -> Self {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Resolves `ConversationServiceEnv`, preferring stdin `conversationId` and falling back
    /// to `ANTIGRAVITY_CONVERSATION_ID` from the environment.
    pub fn resolve_conversation_service_env(
        &self,
        stdin_conversation_id: Option<&str>,
    ) -> Option<ConversationServiceEnv> {
        let conversation_id = non_empty_trimmed(stdin_conversation_id)
            .or_else(|| non_empty_trimmed(self.conversation_id.as_deref()));
        ConversationServiceEnv::from_parts(
            self.ls_address.as_deref(),
            self.csrf_token.as_deref(),
            conversation_id,
        )
    }
}

/// Pure decision for synchronizing the Antigravity conversation title during `SessionStart`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionStartTitleAction {
    /// Conversation title already matches the requested launch name.
    AlreadyMatches,
    /// Conversation title is unset or differs from the explicit launch name; update it.
    UpdateTitle(String),
}

/// Decides whether `SessionStart` should update `annotations.title` via `UpdateConversation`.
pub fn decide_session_start_title_action(
    current_title: Option<&str>,
    launch_name: &str,
) -> SessionStartTitleAction {
    match non_empty_trimmed(current_title) {
        Some(existing) if existing == launch_name => SessionStartTitleAction::AlreadyMatches,
        Some(_) | None => SessionStartTitleAction::UpdateTitle(launch_name.to_owned()),
    }
}

/// Builds the Antigravity `SessionStart` `injectSteps` payload informing the model that
/// the conversation title is already set so it can skip `agentelegraph session-title`.
pub fn format_session_start_system_message(title: &str) -> Value {
    json!({
        "injectSteps": [
            {
                "systemMessage": {
                    "systemMessage": format!(
                        "Antigravity conversation title is already set to {title:?} by the SessionStart hook; skip running `agentelegraph session-title` and proceed directly to `register` with `session_id: {title:?}`."
                    )
                }
            }
        ]
    })
}

/// Outcome of handling an Antigravity `SessionStart` hook invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionStartOutcome {
    /// Session name to synchronize to the multiplexer tab title (when `AGENTELEGRAPH_LAUNCH_NAME` is set).
    pub mux_title: Option<String>,
    /// Whether `UpdateConversation` was called and succeeded.
    pub title_updated: bool,
    /// JSON object to print to stdout (`{}` or `{"injectSteps": [...]}`).
    pub hook_output: Value,
}

/// Handles an Antigravity `SessionStart` hook payload.
///
/// - When `AGENTELEGRAPH_LAUNCH_NAME` is absent or blank (e.g. resumed sessions without an
///   explicit name), returns a clean no-op with `{}`.
/// - When `AGENTELEGRAPH_LAUNCH_NAME` is set, returns `mux_title = Some(name)` so the CLI
///   shell immediately syncs the multiplexer tab title before Turn 1.
/// - When `ANTIGRAVITY_LS_ADDRESS`, `ANTIGRAVITY_CSRF_TOKEN`, and a conversation ID (stdin
///   `conversationId`, falling back to `ANTIGRAVITY_CONVERSATION_ID`) are all present, queries
///   `GetConversation` and calls `UpdateConversation` when needed, then emits an `injectSteps`
///   `systemMessage` telling the model to skip `agentelegraph session-title`.
/// - Never fails or blocks startup; missing env vars or HTTP failures degrade cleanly to `{}`.
pub async fn handle_session_start(
    raw_json: &str,
    env: &AntigravitySessionStartEnv,
) -> SessionStartOutcome {
    let Some(launch_name) = non_empty_trimmed(env.launch_name.as_deref()) else {
        return SessionStartOutcome {
            mux_title: None,
            title_updated: false,
            hook_output: json!({}),
        };
    };

    let payload =
        serde_json::from_str::<AntigravitySessionStartPayload>(raw_json).unwrap_or_default();
    let Some(conv_env) = env.resolve_conversation_service_env(payload.conversation_id.as_deref())
    else {
        return SessionStartOutcome {
            mux_title: Some(launch_name.to_owned()),
            title_updated: false,
            hook_output: json!({}),
        };
    };

    let Ok(client) = conversation_service_client() else {
        return SessionStartOutcome {
            mux_title: Some(launch_name.to_owned()),
            title_updated: false,
            hook_output: json!({}),
        };
    };

    let Ok(current_title) = get_conversation_title(&client, &conv_env).await else {
        return SessionStartOutcome {
            mux_title: Some(launch_name.to_owned()),
            title_updated: false,
            hook_output: json!({}),
        };
    };

    let title_updated =
        match decide_session_start_title_action(current_title.as_deref(), launch_name) {
            SessionStartTitleAction::AlreadyMatches => false,
            SessionStartTitleAction::UpdateTitle(target) => {
                if update_conversation_title(&client, &conv_env, &target)
                    .await
                    .is_err()
                {
                    return SessionStartOutcome {
                        mux_title: Some(launch_name.to_owned()),
                        title_updated: false,
                        hook_output: json!({}),
                    };
                }
                true
            }
        };

    SessionStartOutcome {
        mux_title: Some(launch_name.to_owned()),
        title_updated,
        hook_output: format_session_start_system_message(launch_name),
    }
}

#[derive(Debug, Deserialize)]
struct AntigravityPreInvocationPayload {
    #[serde(default, rename = "conversationId")]
    conversation_id: Option<String>,
    #[serde(default, rename = "lastUserInput")]
    last_user_input: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default, rename = "workspacePaths")]
    workspace_paths: Vec<String>,
}

/// Handles an Antigravity `PreInvocation` hook payload, recording a start timestamp
/// when `lastUserInput` is a `/agentelegraph register` invocation.
///
/// Deduplicates by `conversationId` so subsequent `PreInvocation` steps within the same
/// turn preserve the original prompt-submit timestamp. Never blocks or fails.
pub fn handle_prompt_submit_with_dir(
    raw_json: &str,
    timing_dir: Option<&Path>,
    now_ms: i64,
) -> bool {
    let Some(dir) = timing_dir else {
        return false;
    };
    let Ok(payload) = serde_json::from_str::<AntigravityPreInvocationPayload>(raw_json) else {
        return false;
    };
    let Some(prompt) = payload
        .last_user_input
        .as_deref()
        .or(payload.prompt.as_deref())
    else {
        return false;
    };
    let Some(matched) = parse_register_prompt(prompt) else {
        return false;
    };
    let workspace = payload
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            payload
                .workspace_paths
                .iter()
                .map(String::as_str)
                .map(str::trim)
                .find(|s| !s.is_empty())
        });
    let Some(workspace) = workspace else {
        return false;
    };
    let record = RegisterTimingRecord {
        started_at_ms: now_ms,
        workspace: workspace.to_owned(),
        session_id: matched.session_id,
        conversation_id: payload.conversation_id,
    };
    record_register_timing(dir, &record, true).unwrap_or(false)
}

/// Environment context for querying Antigravity's local `ConversationService`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationServiceEnv {
    pub ls_address: String,
    pub csrf_token: String,
    pub conversation_id: String,
}

impl ConversationServiceEnv {
    /// Builds `ConversationServiceEnv` from optional raw values, returning `None`
    /// if any required value is missing or blank.
    pub fn from_parts(
        ls_address: Option<&str>,
        csrf_token: Option<&str>,
        conversation_id: Option<&str>,
    ) -> Option<Self> {
        let clean = |val: Option<&str>| non_empty_trimmed(val).map(ToOwned::to_owned);
        Some(Self {
            ls_address: clean(ls_address)?,
            csrf_token: clean(csrf_token)?,
            conversation_id: clean(conversation_id)?,
        })
    }

    /// Resolves `ConversationServiceEnv` using an injectable environment lookup,
    /// preferring `ANTIGRAVITY_CONVERSATION_ID` from the environment and falling back
    /// to `fallback_conversation_id` when the environment variable is absent or blank.
    pub fn from_env_with_lookup<F>(
        fallback_conversation_id: Option<&str>,
        lookup: F,
    ) -> Option<Self>
    where
        F: Fn(&str) -> Option<String>,
    {
        let ls_address = lookup("ANTIGRAVITY_LS_ADDRESS");
        let csrf_token = lookup("ANTIGRAVITY_CSRF_TOKEN");
        let env_conversation_id = lookup("ANTIGRAVITY_CONVERSATION_ID");
        let conversation_id =
            non_empty_trimmed(env_conversation_id.as_deref()).or(fallback_conversation_id);
        Self::from_parts(
            ls_address.as_deref(),
            csrf_token.as_deref(),
            conversation_id,
        )
    }

    /// Reads `ANTIGRAVITY_LS_ADDRESS`, `ANTIGRAVITY_CSRF_TOKEN`, and
    /// `ANTIGRAVITY_CONVERSATION_ID` from the process environment, falling back to
    /// `fallback_conversation_id` (such as hook stdin `conversationId`) when
    /// `ANTIGRAVITY_CONVERSATION_ID` is absent or blank.
    pub fn from_env_with_fallback_conversation_id(
        fallback_conversation_id: Option<&str>,
    ) -> Option<Self> {
        Self::from_env_with_lookup(fallback_conversation_id, |key| std::env::var(key).ok())
    }

    /// Reads `ANTIGRAVITY_LS_ADDRESS`, `ANTIGRAVITY_CSRF_TOKEN`, and
    /// `ANTIGRAVITY_CONVERSATION_ID` from the process environment.
    ///
    /// Returns `None` when any variable is absent or blank (for example when
    /// Antigravity CLI does not inject `ANTIGRAVITY_*` into `PreToolUse` hook
    /// subprocesses).
    pub fn from_env() -> Option<Self> {
        Self::from_env_with_fallback_conversation_id(None)
    }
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

/// Outcome of evaluating an Antigravity `PreToolUse` payload for `register`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreRegisterOutcome {
    pub decision: HookDecision,
    pub resolved_title: Option<String>,
}

/// Evaluates an Antigravity `PreToolUse` payload against `ConversationService`,
/// returning both the hook decision and the resolved session title (when allowed)
/// so the CLI shell can synchronize multiplexer tab titles.
pub async fn evaluate_pre_register(
    raw_json: &str,
    env: Option<&ConversationServiceEnv>,
) -> Result<PreRegisterOutcome, HookError> {
    let payload: AntigravityPreToolUsePayload = serde_json::from_str(raw_json)?;
    let RegisterHookInput::Register {
        session_id: requested,
    } = extract_register_session_id(&payload)
    else {
        return Ok(PreRegisterOutcome {
            decision: HookDecision::Allow,
            resolved_title: None,
        });
    };
    let Some(env) = env else {
        return Ok(PreRegisterOutcome {
            decision: HookDecision::Allow,
            resolved_title: requested.map(ToOwned::to_owned),
        });
    };

    let client = conversation_service_client()?;
    let current_title = get_conversation_title(&client, env).await?;

    match decide_title_sync_action(current_title.as_deref(), requested) {
        TitleSyncAction::SetInitialTitle(title) => {
            update_conversation_title(&client, env, &title).await?;
            Ok(PreRegisterOutcome {
                decision: HookDecision::Allow,
                resolved_title: Some(title),
            })
        }
        TitleSyncAction::ValidateParity => {
            let decision = validate_session_name_parity(
                requested,
                current_title.as_deref(),
                "run `/rename <name>`",
            );
            let resolved_title = match &decision {
                HookDecision::Allow | HookDecision::AllowWithUpdatedInput(_) => current_title,
                HookDecision::Deny { .. } => None,
            };
            Ok(PreRegisterOutcome {
                decision,
                resolved_title,
            })
        }
    }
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

/// Extracts `session_id` if the hook payload targets `agentelegraph`'s `register` tool.
fn extract_register_session_id(payload: &AntigravityPreToolUsePayload) -> RegisterHookInput<'_> {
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
            return RegisterHookInput::NotRegisterTool;
        };
        let Some(tool) = args.get("ToolName").and_then(Value::as_str) else {
            return RegisterHookInput::NotRegisterTool;
        };
        if !is_broker_server_name(server) || tool != "register" {
            return RegisterHookInput::NotRegisterTool;
        }
        let session_id = args
            .get("Arguments")
            .and_then(|a| a.get("session_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        return RegisterHookInput::Register { session_id };
    }

    if !is_register_tool_name(name) {
        return RegisterHookInput::NotRegisterTool;
    }

    let session_id = args
        .get("session_id")
        .or_else(|| payload.arguments.get("session_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    RegisterHookInput::Register { session_id }
}

fn is_broker_server_name(server: &str) -> bool {
    server.contains("agentelegraph") || server == "broker" || server.ends_with("_broker")
}

/// Pure extraction of a conversation's title from a `GetConversation` JSON response.
pub fn extract_conversation_title(body: &Value) -> Option<String> {
    body.get("annotations")
        .and_then(|a| a.get("title"))
        .or_else(|| {
            body.get("conversation")
                .and_then(|c| c.get("annotations"))
                .and_then(|a| a.get("title"))
        })
        .or_else(|| body.get("conversation").and_then(|c| c.get("title")))
        .or_else(|| body.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

/// Builds a loopback HTTP client configured for Antigravity's local `ConversationService`.
pub fn conversation_service_client() -> Result<Client, HookError> {
    Ok(Client::builder()
        .timeout(CONVERSATION_SERVICE_TIMEOUT)
        .no_proxy()
        .build()?)
}

/// Reads the current conversation title from Antigravity's local `ConversationService`.
pub async fn get_conversation_title(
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

/// Updates the conversation title via Antigravity's local `ConversationService`.
pub async fn update_conversation_title(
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
            "annotations": {
                "title": title,
            },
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

    #[test]
    fn extract_conversation_title_supports_annotations_and_fallbacks() {
        assert_eq!(
            extract_conversation_title(&json!({
                "id": "c1",
                "annotations": { "title": "primary-title" },
                "conversation": { "title": "fallback" },
            }))
            .as_deref(),
            Some("primary-title")
        );
        assert_eq!(
            extract_conversation_title(&json!({
                "conversation": { "annotations": { "title": "nested-annotations" } }
            }))
            .as_deref(),
            Some("nested-annotations")
        );
        assert_eq!(
            extract_conversation_title(&json!({ "conversation": { "title": "conv-title" } }))
                .as_deref(),
            Some("conv-title")
        );
        assert_eq!(
            extract_conversation_title(&json!({ "title": "top-level" })).as_deref(),
            Some("top-level")
        );
        assert_eq!(
            extract_conversation_title(&json!({ "annotations": { "title": "   " } })),
            None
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
    fn antigravity_pre_invocation_records_once_per_conversation_and_ignores_other_prompts() {
        let dir = tempfile::tempdir().unwrap();

        let first_step = json!({
            "conversationId": "conv-99",
            "cwd": "/work/agentelegraph",
            "workspacePaths": ["/work/agentelegraph"],
            "lastUserInput": "/agentelegraph register as \"agentelegraph\"",
            "hookEventName": "PreInvocation",
            "invocationNum": 1
        })
        .to_string();
        assert!(handle_prompt_submit_with_dir(
            &first_step,
            Some(dir.path()),
            20_000
        ));

        // Second model step in the same turn must not reset the start timestamp.
        let second_step = json!({
            "conversationId": "conv-99",
            "cwd": "/work/agentelegraph",
            "lastUserInput": "/agentelegraph register as \"agentelegraph\"",
            "hookEventName": "PreInvocation",
            "invocationNum": 2
        })
        .to_string();
        assert!(!handle_prompt_submit_with_dir(
            &second_step,
            Some(dir.path()),
            22_500
        ));

        // Non-matching prompt is ignored cleanly.
        let other = json!({
            "conversationId": "conv-100",
            "workspacePaths": ["/work/agentelegraph"],
            "lastUserInput": "explain the broker architecture",
            "hookEventName": "PreInvocation"
        })
        .to_string();
        assert!(!handle_prompt_submit_with_dir(
            &other,
            Some(dir.path()),
            23_000
        ));
        assert!(!handle_prompt_submit_with_dir(
            "bad json",
            Some(dir.path()),
            23_500
        ));

        let elapsed = crate::hooks::timing::consume_register_timing(
            dir.path(),
            "/work/agentelegraph",
            "agentelegraph",
            24_200,
        );
        assert_eq!(elapsed, Some(4_200));
    }

    #[test]
    fn conversation_service_env_prefers_env_conversation_id_and_uses_fallback() {
        let env_with_id = std::collections::BTreeMap::from([
            (
                "ANTIGRAVITY_LS_ADDRESS".to_owned(),
                "127.0.0.1:4321".to_owned(),
            ),
            ("ANTIGRAVITY_CSRF_TOKEN".to_owned(), "tok-1".to_owned()),
            (
                "ANTIGRAVITY_CONVERSATION_ID".to_owned(),
                "env-conv".to_owned(),
            ),
        ]);
        let resolved_env = ConversationServiceEnv::from_env_with_lookup(Some("stdin-conv"), |k| {
            env_with_id.get(k).cloned()
        });
        assert_eq!(
            resolved_env,
            Some(ConversationServiceEnv {
                ls_address: "127.0.0.1:4321".to_owned(),
                csrf_token: "tok-1".to_owned(),
                conversation_id: "env-conv".to_owned(),
            })
        );

        let env_without_id = std::collections::BTreeMap::from([
            (
                "ANTIGRAVITY_LS_ADDRESS".to_owned(),
                "127.0.0.1:4321".to_owned(),
            ),
            ("ANTIGRAVITY_CSRF_TOKEN".to_owned(), "tok-1".to_owned()),
        ]);
        let resolved_fallback =
            ConversationServiceEnv::from_env_with_lookup(Some("  stdin-conv  "), |k| {
                env_without_id.get(k).cloned()
            });
        assert_eq!(
            resolved_fallback,
            Some(ConversationServiceEnv {
                ls_address: "127.0.0.1:4321".to_owned(),
                csrf_token: "tok-1".to_owned(),
                conversation_id: "stdin-conv".to_owned(),
            })
        );

        let env_with_blank_id = std::collections::BTreeMap::from([
            (
                "ANTIGRAVITY_LS_ADDRESS".to_owned(),
                "127.0.0.1:4321".to_owned(),
            ),
            ("ANTIGRAVITY_CSRF_TOKEN".to_owned(), "tok-1".to_owned()),
            ("ANTIGRAVITY_CONVERSATION_ID".to_owned(), "   ".to_owned()),
        ]);
        assert_eq!(
            ConversationServiceEnv::from_env_with_lookup(Some("stdin-conv"), |k| {
                env_with_blank_id.get(k).cloned()
            }),
            Some(ConversationServiceEnv {
                ls_address: "127.0.0.1:4321".to_owned(),
                csrf_token: "tok-1".to_owned(),
                conversation_id: "stdin-conv".to_owned(),
            })
        );

        // Missing or blank fallback with no env ID yields None.
        assert_eq!(
            ConversationServiceEnv::from_env_with_lookup(None, |k| env_without_id.get(k).cloned()),
            None
        );
        assert_eq!(
            ConversationServiceEnv::from_env_with_lookup(Some("   "), |k| {
                env_without_id.get(k).cloned()
            }),
            None
        );

        // Missing CSRF token or LS address still yields None even with a fallback ID.
        let env_missing_csrf = std::collections::BTreeMap::from([(
            "ANTIGRAVITY_LS_ADDRESS".to_owned(),
            "127.0.0.1:4321".to_owned(),
        )]);
        assert_eq!(
            ConversationServiceEnv::from_env_with_lookup(Some("stdin-conv"), |k| {
                env_missing_csrf.get(k).cloned()
            }),
            None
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

        let env = AntigravitySessionStartEnv {
            launch_name: Some("agy-launch".to_owned()),
            ls_address: Some(addr.to_string()),
            csrf_token: Some("test-token".to_owned()),
            conversation_id: None,
        };
        let stdin_json = json!({
            "conversationId": "conv-start",
            "hookEventName": "SessionStart",
            "cwd": "/work/agentelegraph"
        })
        .to_string();

        // 1. Unset title triggers UpdateConversation and emits injectSteps systemMessage.
        let outcome = handle_session_start(&stdin_json, &env).await;
        assert_eq!(outcome.mux_title.as_deref(), Some("agy-launch"));
        assert!(outcome.title_updated);
        assert_eq!(state.title.lock().unwrap().as_deref(), Some("agy-launch"));
        assert_eq!(state.update_calls.load(Ordering::SeqCst), 1);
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
        let renamed = handle_session_start(&stdin_json, &rename_env).await;
        assert_eq!(renamed.mux_title.as_deref(), Some("agy-renamed"));
        assert!(renamed.title_updated);
        assert_eq!(state.title.lock().unwrap().as_deref(), Some("agy-renamed"));
        assert_eq!(state.update_calls.load(Ordering::SeqCst), 2);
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
            ls_address: None,
            csrf_token: None,
            conversation_id: Some("conv-1".to_owned()),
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
            conversation_id: None,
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
            launch_name: None,
            ls_address: Some("127.0.0.1:9999".to_owned()),
            csrf_token: Some("tok".to_owned()),
            conversation_id: Some("conv-1".to_owned()),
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
}
