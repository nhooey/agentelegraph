//! Antigravity `SessionStart`, `PreInvocation`, `PreToolUse`, `PostToolUse`, and `Stop` hooks for `agentelegraph`.

mod client;
mod post_invocation;
mod post_register;
mod pre_register;
mod prompt_submit;
mod session_start;
mod state_cache;
mod stop;
mod version;

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::hooks::patch::McpToolKind;
use crate::util::xdg::non_empty_trimmed;

pub use client::{
    CONVERSATION_SERVICE_CONNECT_TIMEOUT, CONVERSATION_SERVICE_REQUEST_TIMEOUT,
    ConversationServiceEnv, conversation_service_client, conversation_service_client_with_timeouts,
    extract_conversation_title, get_conversation_title, normalize_loopback_address,
    update_conversation_title,
};
pub use post_invocation::{
    AntigravityPostInvocationPayload, format_user_markdown_inject_steps, format_user_markdown_step,
    handle_post_invocation, handle_post_invocation_with_version,
};
pub use post_register::{
    AntigravityPostRegisterOutcome, evaluate_post_register, evaluate_post_register_with_state,
    evaluate_post_register_with_surface,
};
pub use pre_register::{
    AntigravityPreRegisterContext, LiveTitleLookup, PreRegisterDecision, PreRegisterOutcome,
    PreRegisterTitleEffect, TitleSyncAction, decide_pre_register, decide_title_sync_action,
    evaluate_payload, evaluate_pre_register, evaluate_pre_register_with_context,
    evaluate_pre_register_with_state, extract_payload_conversation_id,
};
pub use prompt_submit::{
    AntigravityPreInvocationPayload, AntigravityPromptSubmitEnv, MIN_SAFE_TERMINATE_AGY_VERSION,
    PromptSubmitOutcome, format_terminated_pre_invocation_output, handle_prompt_submit,
    handle_prompt_submit_at, handle_prompt_submit_with_dir, is_pre_invocation_terminate_safe,
    parse_semver_triple, should_terminate_pre_invocation,
};
pub use session_start::{
    AntigravitySessionStartEnv, AntigravitySessionStartPayload, SessionStartMode,
    SessionStartOutcome, SessionStartPlan, SessionStartTitleAction, SessionStartTitlePlan,
    build_session_start_fallback_outcome, decide_session_start_title_action,
    format_active_peers_summary, format_pre_registered_inject_steps,
    format_pre_registered_inject_steps_with_options, format_resumed_session_start_system_message,
    format_session_start_system_message, handle_session_start, handle_session_start_at,
    plan_session_start,
};
pub use state_cache::{
    AntigravityConversationState, AntigravityHostRuntime, AntigravitySurfaceState, ConversationId,
    ConversationStateUpdate, ENV_ANTIGRAVITY_APP_DATA_DIR, PRE_INVOCATION_DEDUPE_WINDOW_MS,
    SurfaceKey, TranscriptTail, antigravity_app_data_dir_from_env, canonicalize_workspace_path,
    conversation_state_path, default_state_dir, detect_antigravity_host_runtime,
    detect_antigravity_host_runtime_from_env, detect_antigravity_host_runtime_with,
    display_queue_dir, drain_display_cards, enqueue_display_card,
    find_conversation_state_by_session_id, inspect_transcript_tail,
    is_duplicate_pre_invocation_and_record, is_duplicate_pre_invocation_with_step_and_record,
    is_non_user_wakeup, load_conversation_state, load_surface_conversation_state,
    merge_conversation_state, parse_transcript_tail_lines, record_conversation_title,
    record_registration_credentials, record_registration_credentials_clearing_stale_title,
    record_registration_credentials_clearing_stale_title_with_provenance,
    record_registration_credentials_with_provenance, record_resume_token_handled,
    record_surface_conversation_state, resolve_surface_key_from_env, resolve_surface_key_with,
    surface_state_path, update_conversation_state,
};
pub use stop::{
    AntigravityStopContext, AntigravityStopPayload, REPARK_CONTINUE_REASON,
    STOP_HOOK_BROKER_TIMEOUT, StopHookDecision, decide_stop_action, handle_stop,
    payload_eligible_for_repark,
};
pub use version::{
    ENV_ANTIGRAVITY_LS_VERSION, MIN_SAFE_USER_MARKDOWN_AGY_VERSION, detect_agy_version,
    detect_agy_version_from_env, detect_agy_version_with, is_user_markdown_safe,
};

#[derive(Debug, Deserialize)]
pub(super) struct AntigravityToolCall {
    #[serde(default)]
    pub(super) name: String,
    #[serde(default)]
    pub(super) args: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ExtractedAntigravityToolCall<'a> {
    Direct {
        tool: McpToolKind,
        args: &'a Value,
    },
    CallMcpTool {
        tool: McpToolKind,
        outer_args: &'a Map<String, Value>,
        arguments_key: &'a str,
        inner_args: Option<&'a Value>,
    },
}

impl<'a> ExtractedAntigravityToolCall<'a> {
    pub(super) const fn tool(&self) -> McpToolKind {
        match self {
            Self::Direct { tool, .. } | Self::CallMcpTool { tool, .. } => *tool,
        }
    }

    pub(super) fn inner_args(&self) -> Option<&'a Value> {
        match self {
            Self::Direct { args, .. } => Some(args),
            Self::CallMcpTool { inner_args, .. } => *inner_args,
        }
    }
}

pub(super) fn is_broker_server_name(server: &str) -> bool {
    let lower = server.trim().to_ascii_lowercase();
    lower.contains("agentelegraph") || lower == "broker" || lower.ends_with("_broker")
}

fn find_key_ci<'a>(
    map: &'a Map<String, Value>,
    candidates: &[&str],
) -> Option<(&'a str, &'a Value)> {
    for &candidate in candidates {
        if let Some((k, v)) = map.get_key_value(candidate) {
            return Some((k.as_str(), v));
        }
    }
    map.iter().find_map(|(k, v)| {
        candidates
            .iter()
            .any(|candidate| k.eq_ignore_ascii_case(candidate))
            .then_some((k.as_str(), v))
    })
}

/// Shared case-insensitive extractor classifying an Antigravity hook tool call
/// (`toolCall`, `tool_name` + `tool_input`, or `call_mcp_tool` wrapper) into one of the
/// six compact `agentelegraph` MCP tools.
pub(super) fn extract_broker_tool_call<'a>(
    tool_call: Option<&'a AntigravityToolCall>,
    tool_name: &'a str,
    tool_input: &'a Value,
    arguments: &'a Value,
) -> Option<ExtractedAntigravityToolCall<'a>> {
    let (name, args) = match tool_call {
        Some(tc) => (tc.name.as_str(), &tc.args),
        None => {
            let input = if !tool_input.is_null() {
                tool_input
            } else {
                arguments
            };
            (tool_name, input)
        }
    };

    if name.trim().eq_ignore_ascii_case("call_mcp_tool") {
        let outer = args.as_object()?;
        let (_, server_val) = find_key_ci(outer, &["ServerName", "serverName", "server_name"])?;
        let server = non_empty_trimmed(server_val.as_str())?;
        if !is_broker_server_name(server) {
            return None;
        }
        let (_, tool_val) = find_key_ci(outer, &["ToolName", "toolName", "tool_name"])?;
        let raw_tool = non_empty_trimmed(tool_val.as_str())?;
        let tool = McpToolKind::from_tool_name(raw_tool)?;
        let (arguments_key, inner_args) = match find_key_ci(outer, &["Arguments", "arguments"]) {
            Some((key, val)) => (key, Some(val)),
            None => ("Arguments", None),
        };
        return Some(ExtractedAntigravityToolCall::CallMcpTool {
            tool,
            outer_args: outer,
            arguments_key,
            inner_args,
        });
    }

    let tool = McpToolKind::from_tool_name(name.trim())?;
    Some(ExtractedAntigravityToolCall::Direct { tool, args })
}
