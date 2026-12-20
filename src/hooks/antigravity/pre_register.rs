//! Antigravity `PreToolUse` register and `wait` hook handler.

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::core::{Harness, RegisterMode, SessionId, SessionSecret};
use crate::hooks::{
    HookDecision, HookError, is_register_tool_name, is_wait_tool_name, merge_missing_metadata,
    normalize_injectable_conversation_id, validate_session_name_parity,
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
    /// Optional conversation ID resolved from `ANTIGRAVITY_CONVERSATION_ID` /
    /// `ConversationServiceEnv` (falls back to hook payload `conversationId`).
    pub conversation_id: Option<&'a str>,
    /// Optional safe local metadata keys (for example `cmux_pane`, `cmux_workspace`,
    /// `tmux_pane`) merged into `register` `metadata` without overwriting explicit keys.
    pub metadata: BTreeMap<String, String>,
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

/// Outcome of evaluating an Antigravity `PreToolUse` payload for `register` or `wait`.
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
    let rename_hint = Harness::Antigravity.adapter().rename_hint();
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
                            rename_hint,
                        ));
                    };
                    if let Some(req) = requested
                        && req != title
                    {
                        return ParityEvaluation::Deny(validate_session_name_parity(
                            Some(req),
                            Some(title),
                            rename_hint,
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
                        rename_hint,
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
    resolved_conversation_id: Option<&'a str>,
    metadata: &'a BTreeMap<String, String>,
) -> PreRegisterDecision {
    let is_register = matches!(tool, BrokerPreToolInput::Register { .. });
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
        vendor: Some(Harness::Antigravity.adapter().canonical_vendor_label()),
        workspace: resolved_workspace,
        mode: launch_mode,
        session_secret: matching_cached_secret(effective_session_id, cached),
        conversation_id: is_register.then_some(resolved_conversation_id).flatten(),
        metadata: is_register.then_some(metadata),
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

/// Pure decision core for Antigravity `PreToolUse` `register` and `wait` hooks.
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
    let resolved_conversation_id = non_empty_trimmed(context.conversation_id)
        .or_else(|| non_empty_trimmed(payload.conversation_id.as_deref()));
    let tool = extract_broker_pre_tool_input(&payload);
    Ok(decide_parsed_pre_register(
        tool,
        live_title,
        cached,
        resolved_workspace,
        context.launch_mode,
        resolved_conversation_id,
        &context.metadata,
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
/// - For `wait`:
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
        .or_else(|| non_empty_trimmed(fallback_conversation_id))
        .or_else(|| non_empty_trimmed(context.conversation_id));
    let injection_conv_id = non_empty_trimmed(context.conversation_id)
        .or_else(|| env.and_then(|e| non_empty_trimmed(Some(e.conversation_id.as_str()))))
        .or_else(|| non_empty_trimmed(fallback_conversation_id))
        .or_else(|| non_empty_trimmed(payload.conversation_id.as_deref()));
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
        injection_conv_id,
        &context.metadata,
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
    conversation_id: Option<&'a str>,
    metadata: Option<&'a BTreeMap<String, String>>,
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
    let conversation_id = normalize_injectable_conversation_id(fields.conversation_id);
    let candidates: [(&'static str, Option<&str>); 6] = [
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
        ("conversation_id", conversation_id.as_deref()),
    ];

    let mut patch: BTreeMap<&'static str, Value> = candidates
        .into_iter()
        .filter(|(key, _)| is_missing_string_field(existing_args, key))
        .filter_map(|(key, value)| value.map(|v| (key, Value::String(v.to_owned()))))
        .collect();

    if let Some(meta_candidates) = fields.metadata
        && let Some(merged_metadata) = merge_missing_metadata(existing_args, meta_candidates)
    {
        patch.insert("metadata", merged_metadata);
    }

    patch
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

/// Extracts `register` or `wait` arguments if the hook payload targets `agentelegraph`.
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
            "wait" => BrokerPreToolInput::WaitForMessage {
                session_id,
                has_registration_metadata: has_reg_meta,
                shape,
            },
            _ => BrokerPreToolInput::NotBrokerTool,
        };
    }

    let is_register = is_register_tool_name(name);
    let is_wait = is_wait_tool_name(name);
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
