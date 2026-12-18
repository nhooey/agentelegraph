//! Antigravity `PreToolUse` register and `wait_for_message` hook handler.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::core::{RegisterMode, SessionId, SessionSecret};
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
        shape: ToolInputShape,
    },
    WaitForMessage {
        session_id: Option<&'a str>,
        has_registration_metadata: bool,
        shape: ToolInputShape,
    },
}

#[derive(Debug, Deserialize)]
struct AntigravityPreToolUsePayload {
    #[serde(default, rename = "conversationId", alias = "conversation_id")]
    conversation_id: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default, rename = "workspacePaths", alias = "workspace_paths")]
    workspace_paths: Vec<String>,
    #[serde(default, rename = "toolCall")]
    tool_call: Option<AntigravityToolCall>,
    #[serde(default)]
    tool_name: String,
    #[serde(default)]
    tool_input: Value,
    #[serde(default)]
    arguments: Value,
}

/// Optional hook environment defaults used to inject missing registration fields
/// in Antigravity `PreToolUse` hooks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AntigravityPreRegisterContext<'a> {
    pub workspace: Option<&'a str>,
    pub launch_mode: Option<&'a str>,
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

/// Result of querying live `ConversationService` for the current conversation title.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveTitleLookup<'a> {
    /// `ConversationService` was not configured or not queried for this invocation.
    Unavailable,
    /// `ConversationService::GetConversation` returned the optional live title.
    Fetched(Option<&'a str>),
}

/// Side effect on conversation title persistence requested by [`decide_pre_register`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreRegisterTitleEffect {
    /// No title update or local cache write required.
    None,
    /// Update the live title via `UpdateConversation` and persist it in the local cache.
    UpdateLiveAndCache(String),
    /// Persist the confirmed live title in the local cache without calling `UpdateConversation`.
    CacheOnly(String),
}

/// Pure decision produced by [`decide_pre_register`] separating policy from async I/O effects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreRegisterDecision {
    pub outcome: PreRegisterOutcome,
    pub title_effect: PreRegisterTitleEffect,
}

enum ParityEvaluation<'a> {
    Deny(HookDecision),
    Allow {
        effective_session_id: Option<&'a str>,
        resolved_title: Option<String>,
        title_effect: PreRegisterTitleEffect,
    },
}

fn needs_live_title_lookup(
    tool: &BrokerPreToolInput<'_>,
    cached: Option<&AntigravityConversationState>,
) -> bool {
    match tool {
        BrokerPreToolInput::NotBrokerTool => false,
        BrokerPreToolInput::Register { .. } => true,
        BrokerPreToolInput::WaitForMessage {
            has_registration_metadata,
            ..
        } => {
            *has_registration_metadata
                || cached
                    .and_then(|state| non_empty_trimmed(state.title.as_deref()))
                    .is_some()
        }
    }
}

fn evaluate_parity<'a>(
    requested: Option<&'a str>,
    live_title: LiveTitleLookup<'a>,
    cached: Option<&'a AntigravityConversationState>,
) -> ParityEvaluation<'a> {
    match live_title {
        LiveTitleLookup::Fetched(current_title) => {
            match decide_title_sync_action(current_title, requested) {
                TitleSyncAction::SetInitialTitle(title) => ParityEvaluation::Allow {
                    effective_session_id: requested,
                    resolved_title: Some(title.clone()),
                    title_effect: PreRegisterTitleEffect::UpdateLiveAndCache(title),
                },
                TitleSyncAction::ValidateParity => {
                    let Some(title) = non_empty_trimmed(current_title) else {
                        return ParityEvaluation::Deny(validate_session_name_parity(
                            requested,
                            None,
                            ANTIGRAVITY_RENAME_HINT,
                        ));
                    };
                    if let Some(req) = requested
                        && req != title
                    {
                        return ParityEvaluation::Deny(validate_session_name_parity(
                            Some(req),
                            Some(title),
                            ANTIGRAVITY_RENAME_HINT,
                        ));
                    }
                    ParityEvaluation::Allow {
                        effective_session_id: Some(title),
                        resolved_title: Some(title.to_owned()),
                        title_effect: PreRegisterTitleEffect::CacheOnly(title.to_owned()),
                    }
                }
            }
        }
        LiveTitleLookup::Unavailable => {
            let cached_title = cached.and_then(|state| non_empty_trimmed(state.title.as_deref()));
            if let Some(expected_title) = cached_title {
                if let Some(req) = requested
                    && req != expected_title
                {
                    return ParityEvaluation::Deny(validate_session_name_parity(
                        Some(req),
                        Some(expected_title),
                        ANTIGRAVITY_RENAME_HINT,
                    ));
                }
                ParityEvaluation::Allow {
                    effective_session_id: Some(expected_title),
                    resolved_title: Some(expected_title.to_owned()),
                    title_effect: PreRegisterTitleEffect::None,
                }
            } else {
                let effective_sid = requested.or_else(|| {
                    cached.and_then(|state| state.session_id.as_ref().map(SessionId::as_str))
                });
                ParityEvaluation::Allow {
                    effective_session_id: effective_sid,
                    resolved_title: effective_sid.map(ToOwned::to_owned),
                    title_effect: PreRegisterTitleEffect::None,
                }
            }
        }
    }
}

fn decide_parsed_pre_register<'a>(
    tool: BrokerPreToolInput<'a>,
    live_title: LiveTitleLookup<'a>,
    cached: Option<&'a AntigravityConversationState>,
    resolved_workspace: Option<&'a str>,
    launch_mode: Option<&'a str>,
) -> PreRegisterDecision {
    let (shape, effective_session_id, resolved_title, title_effect) = match tool {
        BrokerPreToolInput::NotBrokerTool => {
            return PreRegisterDecision {
                outcome: PreRegisterOutcome {
                    decision: HookDecision::Allow,
                    resolved_title: None,
                },
                title_effect: PreRegisterTitleEffect::None,
            };
        }
        BrokerPreToolInput::WaitForMessage {
            session_id: requested,
            has_registration_metadata,
            shape,
        } if !has_registration_metadata
            && cached
                .and_then(|state| non_empty_trimmed(state.title.as_deref()))
                .is_none() =>
        {
            let cached_sid =
                cached.and_then(|state| state.session_id.as_ref().map(SessionId::as_str));
            if let (Some(req), Some(csid)) = (non_empty_trimmed(requested), cached_sid)
                && req != csid
            {
                return PreRegisterDecision {
                    outcome: PreRegisterOutcome {
                        decision: HookDecision::Allow,
                        resolved_title: None,
                    },
                    title_effect: PreRegisterTitleEffect::None,
                };
            }
            let effective_sid = non_empty_trimmed(requested).or(cached_sid);
            (shape, effective_sid, None, PreRegisterTitleEffect::None)
        }
        BrokerPreToolInput::Register {
            session_id: requested,
            shape,
        }
        | BrokerPreToolInput::WaitForMessage {
            session_id: requested,
            shape,
            ..
        } => match evaluate_parity(requested, live_title, cached) {
            ParityEvaluation::Deny(decision) => {
                return PreRegisterDecision {
                    outcome: PreRegisterOutcome {
                        decision,
                        resolved_title: None,
                    },
                    title_effect: PreRegisterTitleEffect::None,
                };
            }
            ParityEvaluation::Allow {
                effective_session_id,
                resolved_title,
                title_effect,
            } => (shape, effective_session_id, resolved_title, title_effect),
        },
    };

    let fields = AntigravityPatchFields {
        session_id: effective_session_id,
        vendor: Some("antigravity"),
        workspace: resolved_workspace,
        mode: launch_mode,
        session_secret: matching_cached_secret(effective_session_id, cached),
    };
    let decision = apply_missing_fields_patch(shape, &fields);
    PreRegisterDecision {
        outcome: PreRegisterOutcome {
            decision,
            resolved_title,
        },
        title_effect,
    }
}

/// Pure decision core for Antigravity `PreToolUse` `register` and `wait_for_message` hooks.
///
/// Performs zero I/O: callers supply the parsed or fetched [`LiveTitleLookup`] and optional
/// cached [`AntigravityConversationState`], then execute the returned [`PreRegisterTitleEffect`].
pub fn decide_pre_register(
    raw_json: &str,
    live_title: LiveTitleLookup<'_>,
    cached: Option<&AntigravityConversationState>,
    context: &AntigravityPreRegisterContext<'_>,
) -> Result<PreRegisterDecision, HookError> {
    let payload: AntigravityPreToolUsePayload = serde_json::from_str(raw_json)?;
    let resolved_workspace = resolve_workspace(&payload, context.workspace);
    let tool = extract_broker_pre_tool_input(&payload);
    Ok(decide_parsed_pre_register(
        tool,
        live_title,
        cached,
        resolved_workspace,
        context.launch_mode,
    ))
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
///   - When allowed, injects missing `session_id`, `vendor`, `workspace`, `mode`, and matching
///     cached `session_secret` via Antigravity `"overwrite"` while preserving explicit non-empty
///     values.
/// - For `wait_for_message`:
///   - Enforces title parity (and sets an unset conversation title via `ConversationService`
///     when available) whenever the call carries registration metadata (`vendor` or `workspace`)
///     or the conversation has cached title state.
///   - Injects missing `session_id`, `vendor`, `workspace`, `mode`, and matching cached
///     `session_secret` via Antigravity `"overwrite"` without clobbering explicit values,
///     unless an untitled conversation explicitly targets a different `session_id` than its
///     cached session.
pub async fn evaluate_pre_register_with_state(
    raw_json: &str,
    env: Option<&ConversationServiceEnv>,
    state_dir: Option<&Path>,
    fallback_conversation_id: Option<&str>,
    now_ms: i64,
) -> Result<PreRegisterOutcome, HookError> {
    evaluate_pre_register_with_context(
        raw_json,
        env,
        state_dir,
        fallback_conversation_id,
        &AntigravityPreRegisterContext::default(),
        now_ms,
    )
    .await
}

/// Thin async effect shell around [`decide_pre_register`] that loads local state cache,
/// queries/updates `ConversationService` when configured, and persists confirmed titles.
pub async fn evaluate_pre_register_with_context(
    raw_json: &str,
    env: Option<&ConversationServiceEnv>,
    state_dir: Option<&Path>,
    fallback_conversation_id: Option<&str>,
    context: &AntigravityPreRegisterContext<'_>,
    now_ms: i64,
) -> Result<PreRegisterOutcome, HookError> {
    let payload: AntigravityPreToolUsePayload = serde_json::from_str(raw_json)?;
    let conv_id = non_empty_trimmed(payload.conversation_id.as_deref())
        .or_else(|| env.map(|e| e.conversation_id.as_str()))
        .or_else(|| non_empty_trimmed(fallback_conversation_id));
    let cached = state_dir
        .zip(conv_id)
        .and_then(|(dir, cid)| load_conversation_state(dir, cid));
    let resolved_workspace = resolve_workspace(&payload, context.workspace);
    let tool = extract_broker_pre_tool_input(&payload);

    let (client, live_title_owned) = if let Some(conv_env) = env
        && needs_live_title_lookup(&tool, cached.as_ref())
    {
        let client = conversation_service_client()?;
        let current_title = get_conversation_title(&client, conv_env).await?;
        (Some(client), Some(current_title))
    } else {
        (None, None)
    };

    let live_title = match &live_title_owned {
        Some(opt) => LiveTitleLookup::Fetched(opt.as_deref()),
        None => LiveTitleLookup::Unavailable,
    };

    let decided = decide_parsed_pre_register(
        tool,
        live_title,
        cached.as_ref(),
        resolved_workspace,
        context.launch_mode,
    );

    match decided.title_effect {
        PreRegisterTitleEffect::None => {}
        PreRegisterTitleEffect::UpdateLiveAndCache(ref title) => {
            if let (Some(client), Some(conv_env)) = (client.as_ref(), env) {
                update_conversation_title(client, conv_env, title).await?;
                if let Some(dir) = state_dir {
                    let _ =
                        record_conversation_title(dir, &conv_env.conversation_id, title, now_ms);
                }
            }
        }
        PreRegisterTitleEffect::CacheOnly(ref title) => {
            if let (Some(dir), Some(conv_env)) = (state_dir, env) {
                let _ = record_conversation_title(dir, &conv_env.conversation_id, title, now_ms);
            }
        }
    }

    Ok(decided.outcome)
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

struct AntigravityPatchFields<'a> {
    session_id: Option<&'a str>,
    vendor: Option<&'a str>,
    workspace: Option<&'a str>,
    mode: Option<&'a str>,
    session_secret: Option<&'a str>,
}

fn resolve_workspace<'a>(
    payload: &'a AntigravityPreToolUsePayload,
    context_workspace: Option<&'a str>,
) -> Option<&'a str> {
    non_empty_trimmed(payload.cwd.as_deref())
        .or_else(|| {
            payload
                .workspace_paths
                .iter()
                .find_map(|p| non_empty_trimmed(Some(p.as_str())))
        })
        .or_else(|| non_empty_trimmed(context_workspace))
}

fn matching_cached_secret<'a>(
    effective_session_id: Option<&str>,
    cached: Option<&'a AntigravityConversationState>,
) -> Option<&'a str> {
    let sid = non_empty_trimmed(effective_session_id)?;
    let state = cached?;
    if state.session_id.as_ref().map(SessionId::as_str) != Some(sid) {
        return None;
    }
    state.session_secret.as_ref().map(SessionSecret::as_str)
}

fn compute_missing_fields_patch(
    existing_args: &Map<String, Value>,
    fields: &AntigravityPatchFields<'_>,
) -> BTreeMap<&'static str, Value> {
    let candidates: [(&'static str, Option<&str>); 5] = [
        ("session_id", non_empty_trimmed(fields.session_id)),
        ("vendor", non_empty_trimmed(fields.vendor)),
        ("workspace", non_empty_trimmed(fields.workspace)),
        (
            "mode",
            fields
                .mode
                .and_then(|raw| RegisterMode::parse(raw).ok().map(RegisterMode::as_str)),
        ),
        ("session_secret", non_empty_trimmed(fields.session_secret)),
    ];

    candidates
        .into_iter()
        .filter(|(key, _)| is_missing_string_field(existing_args, key))
        .filter_map(|(key, value)| value.map(|v| (key, Value::String(v.to_owned()))))
        .collect()
}

fn apply_missing_fields_patch(
    shape: ToolInputShape,
    fields: &AntigravityPatchFields<'_>,
) -> HookDecision {
    match shape {
        ToolInputShape::Direct(base) => {
            let patch = compute_missing_fields_patch(&base, fields);
            if patch.is_empty() {
                return HookDecision::Allow;
            }
            let updated: Map<String, Value> = base
                .into_iter()
                .chain(patch.into_iter().map(|(k, v)| (k.to_owned(), v)))
                .collect();
            HookDecision::AllowWithUpdatedInput(Value::Object(updated))
        }
        ToolInputShape::CallMcpTool(base) => {
            let existing_inner = base
                .get("Arguments")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let patch = compute_missing_fields_patch(&existing_inner, fields);
            if patch.is_empty() {
                return HookDecision::Allow;
            }
            let inner_args: Map<String, Value> = existing_inner
                .into_iter()
                .chain(patch.into_iter().map(|(k, v)| (k.to_owned(), v)))
                .collect();
            let updated: Map<String, Value> = base
                .into_iter()
                .chain(std::iter::once((
                    "Arguments".to_owned(),
                    Value::Object(inner_args),
                )))
                .collect();
            HookDecision::AllowWithUpdatedInput(Value::Object(updated))
        }
    }
}

fn is_missing_string_field(map: &Map<String, Value>, key: &str) -> bool {
    map.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .is_none_or(str::is_empty)
}

fn has_registration_metadata(args: &Value) -> bool {
    ["vendor", "workspace"].into_iter().any(|key| {
        args.get(key)
            .and_then(Value::as_str)
            .and_then(|s| non_empty_trimmed(Some(s)))
            .is_some()
    })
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
        let has_reg_meta = inner.is_some_and(has_registration_metadata);
        let shape = ToolInputShape::CallMcpTool(args.as_object().cloned().unwrap_or_default());
        return match tool {
            "register" => BrokerPreToolInput::Register { session_id, shape },
            "wait_for_message" => BrokerPreToolInput::WaitForMessage {
                session_id,
                has_registration_metadata: has_reg_meta,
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
    let has_reg_meta =
        has_registration_metadata(args) || has_registration_metadata(&payload.arguments);
    let base_map = args
        .as_object()
        .or_else(|| payload.arguments.as_object())
        .cloned()
        .unwrap_or_default();
    let shape = ToolInputShape::Direct(base_map);

    if is_register {
        BrokerPreToolInput::Register { session_id, shape }
    } else {
        BrokerPreToolInput::WaitForMessage {
            session_id,
            has_registration_metadata: has_reg_meta,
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
        let wait_other_out = evaluate_pre_register_with_state(
            &wait_other,
            None,
            Some(state_dir.path()),
            None,
            4_500,
        )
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

        let app =
            Router::new()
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
                        |State(state): State<Arc<Mutex<Option<String>>>>,
                         Json(body): Json<Value>| async move {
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
}
