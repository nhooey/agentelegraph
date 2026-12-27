//! Antigravity `PreInvocation` prompt-submit hook handler.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::client::{BrokerClient, DEFAULT_REGISTER_TIMEOUT};
use crate::config::{FlagOverrides, load_from_environment};
use crate::core::env::ENV_CMUX_WORKSPACE_ID;
use crate::core::{RegisterMode, SessionId};
use crate::hooks::resolve_broker_base_url_from_config;
use crate::hooks::timing::{
    RegisterPromptMatch, RegisterTimingRecord, default_register_timing_dir, parse_register_prompt,
    record_prompt_submit_timing, record_register_timing,
};
use crate::launch::{ENV_LAUNCH_MODE, ENV_LAUNCH_RESUME_TOKEN, default_session_name};
use crate::protocol::http::RegisterResponse;
use crate::util::now_unix_ms;
use crate::util::xdg::non_empty_trimmed;

use super::client::{
    ConversationServiceEnv, conversation_service_client, get_conversation_title,
    update_conversation_title,
};
use super::post_invocation::{
    format_plain_display_inject_steps, format_plain_display_step,
    format_user_markdown_inject_steps, format_user_markdown_step,
};
use super::session_start::{
    attempt_http_pre_register, format_pre_registered_inject_steps_with_options,
    format_session_start_system_message, resolve_registration_markdown,
};
use super::state_cache::{
    AntigravityHostRuntime, ConversationStateUpdate, ENV_ANTIGRAVITY_APP_DATA_DIR, SurfaceKey,
    default_state_dir, detect_antigravity_host_runtime, detect_antigravity_host_runtime_with,
    drain_display_cards, inspect_transcript_tail, is_duplicate_pre_invocation_with_step_and_record,
    is_non_user_wakeup, load_conversation_state, record_conversation_title,
    record_registration_credentials_clearing_stale_title_with_mode, record_resume_token_handled,
    record_surface_conversation_state, resolve_surface_key_with, update_conversation_state,
};
pub use super::version::{
    MIN_SAFE_TERMINATE_AGY_VERSION, detect_agy_version, detect_agy_version_with,
    is_user_markdown_safe, parse_semver_triple,
};

/// Antigravity `PreInvocation` hook payload received on stdin.
#[derive(Debug, Default, Deserialize)]
pub struct AntigravityPreInvocationPayload {
    #[serde(default, rename = "conversationId", alias = "conversation_id")]
    pub conversation_id: Option<String>,
    #[serde(default, rename = "lastUserInput", alias = "last_user_input")]
    pub last_user_input: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default, rename = "workspacePaths", alias = "workspace_paths")]
    pub workspace_paths: Vec<String>,
    #[serde(default, rename = "transcriptPath", alias = "transcript_path")]
    pub transcript_path: Option<String>,
    #[serde(default, rename = "invocationNum", alias = "invocation_num")]
    pub invocation_num: Option<u64>,
    #[serde(default, rename = "initialNumSteps", alias = "initial_num_steps")]
    pub initial_num_steps: Option<u64>,
}

/// Environment inputs read by the Antigravity `PreInvocation` hook (injectable for hermetic tests).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AntigravityPromptSubmitEnv {
    pub launch_mode: Option<RegisterMode>,
    pub launch_resume_token: Option<String>,
    pub ls_address: Option<String>,
    pub csrf_token: Option<String>,
    pub conversation_id: Option<String>,
    pub state_dir: Option<PathBuf>,
    pub timing_dir: Option<PathBuf>,
    pub surface_key: Option<SurfaceKey>,
    pub cmux_workspace: Option<String>,
    pub cwd: Option<PathBuf>,
    pub broker_base_url: Option<String>,
    pub allow_terminate: bool,
    pub agy_version: Option<String>,
    pub host_runtime: Option<AntigravityHostRuntime>,
    pub app_data_dir: Option<String>,
}

impl AntigravityPromptSubmitEnv {
    /// Reads `AGENTELEGRAPH_LAUNCH_MODE`, `AGENTELEGRAPH_LAUNCH_RESUME_TOKEN`, `ANTIGRAVITY_*`,
    /// and multiplexer surface variables via an injectable lookup.
    pub fn from_lookup<F>(lookup: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let clean = |key: &str| {
            let raw = lookup(key);
            non_empty_trimmed(raw.as_deref()).map(ToOwned::to_owned)
        };
        let launch_mode = clean(ENV_LAUNCH_MODE).and_then(|raw| RegisterMode::parse(&raw).ok());
        let surface_key = resolve_surface_key_with(&lookup);
        let cmux_workspace = clean(ENV_CMUX_WORKSPACE_ID);
        let agy_version = detect_agy_version_with(&lookup);
        let host_runtime = detect_antigravity_host_runtime_with(&lookup, None);
        let app_data_dir = clean(ENV_ANTIGRAVITY_APP_DATA_DIR);
        Self {
            launch_mode,
            launch_resume_token: clean(ENV_LAUNCH_RESUME_TOKEN),
            ls_address: clean("ANTIGRAVITY_LS_ADDRESS"),
            csrf_token: clean("ANTIGRAVITY_CSRF_TOKEN"),
            conversation_id: clean("ANTIGRAVITY_CONVERSATION_ID"),
            state_dir: None,
            timing_dir: None,
            surface_key,
            cmux_workspace,
            cwd: None,
            broker_base_url: None,
            allow_terminate: false,
            agy_version,
            host_runtime,
            app_data_dir,
        }
    }

    /// Reads runtime environment variables, XDG directories, effective configuration, and
    /// the installed `agy` CLI version (zero-cost from `ANTIGRAVITY_LS_VERSION` when present).
    pub fn from_env() -> Self {
        let base = Self::from_lookup(|key| std::env::var(key).ok());
        let effective = load_from_environment(None, &FlagOverrides::default()).ok();
        let allow_terminate = effective
            .as_ref()
            .is_some_and(|e| e.config.hooks.antigravity_pre_invocation_terminate);
        let broker_base_url = effective
            .as_ref()
            .and_then(|e| e.config.bind_addr().ok())
            .map(|addr| format!("http://{addr}"))
            .or_else(resolve_broker_base_url_from_config);
        let agy_version = base.agy_version.clone().or_else(detect_agy_version);
        Self {
            state_dir: default_state_dir(),
            timing_dir: default_register_timing_dir(),
            cwd: std::env::current_dir().ok(),
            broker_base_url,
            allow_terminate,
            agy_version,
            ..base
        }
    }

    /// Resolves the conversation ID, preferring stdin `conversationId` and falling back
    /// to `ANTIGRAVITY_CONVERSATION_ID` from the environment.
    pub fn resolve_conversation_id<'a>(
        &'a self,
        stdin_conversation_id: Option<&'a str>,
    ) -> Option<&'a str> {
        non_empty_trimmed(stdin_conversation_id)
            .or_else(|| non_empty_trimmed(self.conversation_id.as_deref()))
    }

    /// Resolves `ConversationServiceEnv`, preferring stdin `conversationId` and falling back
    /// to `ANTIGRAVITY_CONVERSATION_ID` from the environment.
    pub fn resolve_conversation_service_env(
        &self,
        stdin_conversation_id: Option<&str>,
    ) -> Option<ConversationServiceEnv> {
        let conversation_id = self.resolve_conversation_id(stdin_conversation_id);
        ConversationServiceEnv::from_parts(
            self.ls_address.as_deref(),
            self.csrf_token.as_deref(),
            conversation_id,
        )
    }
}

/// Outcome of handling an Antigravity `PreInvocation` hook invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptSubmitOutcome {
    /// Session name to synchronize to the multiplexer tab title when resolved.
    pub mux_title: Option<String>,
    /// Whether `UpdateConversation` was called and succeeded.
    pub title_updated: bool,
    /// Whether loopback HTTP pre-registration (`POST /sessions/register`) succeeded.
    pub pre_registered: bool,
    /// Whether `"terminationBehavior": "terminate"` was emitted for zero-turn completion.
    pub terminated: bool,
    /// JSON object to print to stdout (`{}` or `{"injectSteps": [...]}`).
    pub hook_output: Value,
}

impl PromptSubmitOutcome {
    fn noop() -> Self {
        Self {
            mux_title: None,
            title_updated: false,
            pre_registered: false,
            terminated: false,
            hook_output: json!({}),
        }
    }
}

/// Returns `true` when `agy_version` is parseable and `>= 1.5.29` (safe to combine
/// `terminationBehavior: "terminate"` with `systemMessage.metadata.user_markdown`).
#[must_use]
pub fn is_pre_invocation_terminate_safe(agy_version: Option<&str>) -> bool {
    is_user_markdown_safe(agy_version)
}

/// Decides whether `PreInvocation` should emit `"terminationBehavior": "terminate"` for a
/// completed `/agentelegraph register` prompt.
#[must_use]
pub fn should_terminate_pre_invocation(
    mode: RegisterMode,
    allow_terminate: bool,
    agy_version: Option<&str>,
) -> bool {
    allow_terminate
        && matches!(mode, RegisterMode::OnDemand | RegisterMode::SendOnly)
        && is_pre_invocation_terminate_safe(agy_version)
}

/// Builds the zero-turn terminated `PreInvocation` JSON output with inline `metadata.user_markdown`.
#[must_use]
pub fn format_terminated_pre_invocation_output(resp: &RegisterResponse) -> Value {
    let step = if let Some(user_md) = resolve_registration_markdown(resp) {
        format_user_markdown_step(&user_md)
    } else {
        json!({
            "systemMessage": {
                "systemMessage": ""
            }
        })
    };
    json!({
        "terminationBehavior": "terminate",
        "injectSteps": [step]
    })
}

fn resolve_prompt_workspace<'a>(
    payload: &'a AntigravityPreInvocationPayload,
    fallback_cwd: Option<&'a Path>,
) -> Option<&'a Path> {
    non_empty_trimmed(payload.cwd.as_deref())
        .or_else(|| {
            payload
                .workspace_paths
                .iter()
                .find_map(|p| non_empty_trimmed(Some(p.as_str())))
        })
        .map(Path::new)
        .or(fallback_cwd)
}

fn prepend_pending_display_step(
    mut hook_output: Value,
    pending_cards: Option<&str>,
    user_markdown_safe: bool,
) -> Value {
    let Some(cards) = pending_cards.filter(|s| !s.trim().is_empty()) else {
        return hook_output;
    };
    let step = if user_markdown_safe {
        format_user_markdown_step(cards)
    } else {
        format_plain_display_step(cards)
    };
    if let Some(steps) = hook_output
        .as_object_mut()
        .and_then(|obj| obj.get_mut("injectSteps"))
        .and_then(Value::as_array_mut)
    {
        steps.insert(0, step);
        hook_output
    } else if user_markdown_safe {
        format_user_markdown_inject_steps(cards)
    } else {
        format_plain_display_inject_steps(cards)
    }
}

async fn attempt_retire_previous_session(
    broker_base_url: &str,
    previous_session: &SessionId,
    previous_secret: Option<&str>,
) {
    if let Ok(client) = BrokerClient::from_base_url(broker_base_url, DEFAULT_REGISTER_TIMEOUT) {
        let _ = client
            .cancel_waiters_on_exit_with_secret(previous_session, previous_secret)
            .await;
    }
}

/// Handles an Antigravity `PreInvocation` hook payload asynchronously at timestamp `now_ms`.
///
/// - Fast-exits with `{}` whenever `invocationNum > 0`.
/// - On `invocationNum == 0`, atomically drains any pending Markdown display cards queued for
///   this conversation (for example from a completed background `wait` via
///   `mcp-proxy`) and emits `injectSteps` carrying `systemMessage: ""` + `metadata.user_markdown`.
/// - For `/agentelegraph register` prompts (deduplicated per turn window), synchronizes
///   `ConversationService`, updates `state_cache.rs`, records timing + surface mapping, calls
///   `BrokerClient::register_session` over loopback HTTP, and emits `injectSteps` (with guarded
///   zero-turn `terminationBehavior: "terminate"` when explicitly enabled and safe on the
///   installed `agy` version).
pub async fn handle_prompt_submit_at(
    raw_json: &str,
    env: &AntigravityPromptSubmitEnv,
    now_ms: i64,
) -> PromptSubmitOutcome {
    let Ok(payload) = serde_json::from_str::<AntigravityPreInvocationPayload>(raw_json) else {
        return PromptSubmitOutcome::noop();
    };
    if payload.invocation_num.unwrap_or(0) > 0 {
        return PromptSubmitOutcome::noop();
    }

    let conv_id = env.resolve_conversation_id(payload.conversation_id.as_deref());
    let user_markdown_safe = is_user_markdown_safe(env.agy_version.as_deref());
    let pending_cards = env
        .state_dir
        .as_deref()
        .zip(conv_id)
        .and_then(|(dir, cid)| drain_display_cards(dir, cid));

    let cached_state = env
        .state_dir
        .as_deref()
        .zip(conv_id)
        .and_then(|(dir, cid)| load_conversation_state(dir, cid));

    let transcript_tail = payload
        .transcript_path
        .as_deref()
        .and_then(|path| non_empty_trimmed(Some(path)))
        .map(Path::new)
        .and_then(inspect_transcript_tail);
    let non_user_wakeup = transcript_tail
        .as_ref()
        .is_some_and(|tail| is_non_user_wakeup(tail, payload.initial_num_steps));

    let prompt_text = payload
        .last_user_input
        .as_deref()
        .or(payload.prompt.as_deref());
    let prompt_match = if non_user_wakeup {
        None
    } else {
        prompt_text.and_then(parse_register_prompt)
    };
    let resume_token = non_empty_trimmed(env.launch_resume_token.as_deref());
    let resume_token_unused = resume_token.is_some_and(|tok| {
        cached_state.as_ref().is_some_and(|state| {
            state.last_resume_token.as_deref() != Some(tok)
                && (non_empty_trimmed(state.title.as_deref()).is_some()
                    || state.session_id.is_some())
        })
    });

    let (matched, matched_via_prompt) = if let Some(m) = prompt_match {
        (m, true)
    } else if resume_token_unused {
        (
            RegisterPromptMatch {
                session_id: None,
                mode: env.launch_mode,
            },
            false,
        )
    } else {
        return PromptSubmitOutcome {
            hook_output: prepend_pending_display_step(
                json!({}),
                pending_cards.as_deref(),
                user_markdown_safe,
            ),
            ..PromptSubmitOutcome::noop()
        };
    };

    let user_step_index = transcript_tail
        .as_ref()
        .and_then(|tail| tail.last_user_step_index);
    if matched_via_prompt
        && let (Some(state_dir), Some(cid), Some(prompt)) =
            (env.state_dir.as_deref(), conv_id, prompt_text)
        && is_duplicate_pre_invocation_with_step_and_record(
            state_dir,
            cid,
            prompt,
            user_step_index,
            now_ms,
        )
    {
        return PromptSubmitOutcome {
            hook_output: prepend_pending_display_step(
                json!({}),
                pending_cards.as_deref(),
                user_markdown_safe,
            ),
            ..PromptSubmitOutcome::noop()
        };
    }

    let effective_host_runtime = env.host_runtime.or_else(|| {
        detect_antigravity_host_runtime(
            env.agy_version.as_deref(),
            env.app_data_dir.as_deref(),
            payload.transcript_path.as_deref(),
            None,
            env.launch_mode.map(RegisterMode::as_str),
        )
    });

    if let (Some(state_dir), Some(cid), Some(tok)) =
        (env.state_dir.as_deref(), conv_id, resume_token)
    {
        let _ = record_resume_token_handled(state_dir, cid, tok, now_ms);
    }

    let workspace = resolve_prompt_workspace(&payload, env.cwd.as_deref());

    if let (Some(timing_dir), Some(ws)) = (env.timing_dir.as_deref(), workspace) {
        let record = RegisterTimingRecord {
            started_at_ms: now_ms,
            workspace: ws.to_string_lossy().into_owned(),
            session_id: matched.session_id.clone(),
            conversation_id: conv_id.map(ToOwned::to_owned),
        };
        let _ = record_register_timing(timing_dir, &record, true);
    }

    let fallback_basename = workspace
        .map(default_session_name)
        .filter(|name| !name.trim().is_empty());
    let mut title_updated = false;
    let mut title_synced = false;
    let mut resolved_name: Option<String> = matched.session_id.clone();

    if let Some(conv_env) = env.resolve_conversation_service_env(payload.conversation_id.as_deref())
        && let Ok(client) = conversation_service_client()
    {
        if let Some(explicit_name) = matched.session_id.as_deref() {
            if update_conversation_title(&client, &conv_env, explicit_name)
                .await
                .is_ok()
            {
                title_updated = true;
                title_synced = true;
            }
        } else if let Ok(current_title) = get_conversation_title(&client, &conv_env).await {
            if let Some(existing) = non_empty_trimmed(current_title.as_deref()) {
                resolved_name = Some(existing.to_owned());
                title_synced = true;
            } else if let Some(base) = fallback_basename.as_deref() {
                resolved_name = Some(base.to_owned());
                if update_conversation_title(&client, &conv_env, base)
                    .await
                    .is_ok()
                {
                    title_updated = true;
                    title_synced = true;
                }
            }
        }
    }

    if resolved_name.is_none() {
        resolved_name = cached_state
            .as_ref()
            .and_then(|s| {
                non_empty_trimmed(s.title.as_deref())
                    .or_else(|| s.session_id.as_ref().map(SessionId::as_str))
                    .map(ToOwned::to_owned)
            })
            .or(fallback_basename);
    }

    if !title_synced
        && let Some(cached_title) = cached_state
            .as_ref()
            .and_then(|s| non_empty_trimmed(s.title.as_deref()))
        && resolved_name.as_deref() == Some(cached_title)
    {
        title_synced = true;
    }

    if title_synced
        && let (Some(state_dir), Some(cid), Some(title)) =
            (env.state_dir.as_deref(), conv_id, resolved_name.as_deref())
    {
        let _ = record_conversation_title(state_dir, cid, title, now_ms);
    }

    if let (Some(state_dir), Some(surface_key), Some(cid), Some(ws)) = (
        env.state_dir.as_deref(),
        env.surface_key.as_ref(),
        conv_id,
        workspace,
    ) {
        let _ = record_surface_conversation_state(
            state_dir,
            surface_key,
            ws,
            cid,
            resolved_name.as_deref(),
            now_ms,
        );
    }

    let effective_mode = matched.mode.or(env.launch_mode);

    if let (Some(broker_url), Some(sid), Some(ws)) = (
        non_empty_trimmed(env.broker_base_url.as_deref()),
        resolved_name.as_deref(),
        workspace,
    ) && let Some(mut reg_resp) = attempt_http_pre_register(
        broker_url,
        sid,
        ws,
        effective_mode,
        cached_state.as_ref(),
        conv_id,
        env.surface_key.as_ref(),
        env.cmux_workspace.as_deref(),
        payload.transcript_path.as_deref(),
    )
    .await
    {
        let confirmed_sid = reg_resp.session.session_id.as_str().to_owned();
        if let Some(prev_sid) = cached_state
            .as_ref()
            .and_then(|s| s.session_id.as_ref())
            .filter(|prev| prev.as_str() != confirmed_sid.as_str())
        {
            let prev_secret = cached_state
                .as_ref()
                .and_then(|s| s.session_secret.as_ref())
                .map(crate::core::SessionSecret::as_str);
            attempt_retire_previous_session(broker_url, prev_sid, prev_secret).await;
            reg_resp
                .active_peers
                .retain(|peer| peer.session_id.as_str() != prev_sid.as_str());
        }
        if let (Some(dir), Some(cid)) = (env.state_dir.as_deref(), conv_id) {
            let _ = if matched.session_id.is_some() && !title_synced {
                record_registration_credentials_clearing_stale_title_with_mode(
                    dir,
                    cid,
                    &confirmed_sid,
                    &reg_resp.session_secret,
                    Some(reg_resp.mode.as_str()),
                    effective_host_runtime,
                    env.app_data_dir.as_deref(),
                    now_ms,
                )
            } else {
                update_conversation_state(
                    dir,
                    cid,
                    ConversationStateUpdate {
                        title: None,
                        session_id: Some(&confirmed_sid),
                        session_secret: Some(&reg_resp.session_secret),
                        mode: Some(reg_resp.mode.as_str()),
                        host_runtime: effective_host_runtime,
                        app_data_dir: env.app_data_dir.as_deref(),
                    },
                    now_ms,
                )
            };
        }
        if let (Some(state_dir), Some(surface_key), Some(cid)) =
            (env.state_dir.as_deref(), env.surface_key.as_ref(), conv_id)
        {
            let _ = record_surface_conversation_state(
                state_dir,
                surface_key,
                ws,
                cid,
                Some(&confirmed_sid),
                now_ms,
            );
        }

        let terminated = should_terminate_pre_invocation(
            reg_resp.mode,
            env.allow_terminate,
            env.agy_version.as_deref(),
        );
        let base_output = if terminated {
            format_terminated_pre_invocation_output(&reg_resp)
        } else {
            format_pre_registered_inject_steps_with_options(
                &reg_resp,
                title_synced,
                user_markdown_safe,
            )
        };
        let hook_output =
            prepend_pending_display_step(base_output, pending_cards.as_deref(), user_markdown_safe);
        return PromptSubmitOutcome {
            mux_title: Some(confirmed_sid),
            title_updated,
            pre_registered: true,
            terminated,
            hook_output,
        };
    }

    let base_output = if title_synced && let Some(title) = resolved_name.as_deref() {
        format_session_start_system_message(title)
    } else {
        json!({})
    };
    let hook_output =
        prepend_pending_display_step(base_output, pending_cards.as_deref(), user_markdown_safe);

    PromptSubmitOutcome {
        mux_title: resolved_name,
        title_updated,
        pre_registered: false,
        terminated: false,
        hook_output,
    }
}

/// Handles an Antigravity `PreInvocation` hook payload using the current wall-clock timestamp.
pub async fn handle_prompt_submit(
    raw_json: &str,
    env: &AntigravityPromptSubmitEnv,
) -> PromptSubmitOutcome {
    handle_prompt_submit_at(raw_json, env, now_unix_ms()).await
}

/// Legacy synchronous helper recording a start timestamp when `lastUserInput` is a
/// `/agentelegraph register` invocation.
///
/// Deduplicates by `conversationId` so subsequent `PreInvocation` steps within the same
/// turn preserve the original prompt-submit timestamp. Never blocks or fails.
pub fn handle_prompt_submit_with_dir(
    raw_json: &str,
    timing_dir: Option<&Path>,
    now_ms: i64,
) -> bool {
    let Ok(payload) = serde_json::from_str::<AntigravityPreInvocationPayload>(raw_json) else {
        return false;
    };
    let workspace =
        resolve_prompt_workspace(&payload, None).map(|p| p.to_string_lossy().into_owned());
    let prompt = payload
        .last_user_input
        .as_deref()
        .or(payload.prompt.as_deref());
    record_prompt_submit_timing(
        timing_dir,
        prompt,
        workspace.as_deref(),
        payload.conversation_id,
        now_ms,
        true,
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use axum::extract::State;
    use axum::routing::post;
    use axum::{Json, Router};
    use serde_json::json;
    use tokio::net::TcpListener;

    use crate::broker::BrokerService;
    use crate::config::{FlagOverrides, load_config};
    use crate::server::build_router;
    use crate::storage::InMemoryStore;

    use super::super::state_cache::record_registration_credentials;
    use super::*;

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
    fn semver_and_terminate_guard_enforces_mode_config_and_min_version() {
        assert_eq!(parse_semver_triple("1.5.29"), Some((1, 5, 29)));
        assert_eq!(parse_semver_triple("agy 1.5.29 (abc123)"), Some((1, 5, 29)));
        assert_eq!(parse_semver_triple("v1.6.0-rc.1"), Some((1, 6, 0)));
        assert_eq!(parse_semver_triple("unknown"), None);

        assert!(!is_pre_invocation_terminate_safe(None));
        assert!(!is_pre_invocation_terminate_safe(Some("1.5.26")));
        assert!(!is_pre_invocation_terminate_safe(Some("1.5.28")));
        assert!(is_pre_invocation_terminate_safe(Some("1.5.29")));
        assert!(is_pre_invocation_terminate_safe(Some("1.6.0")));
        assert!(is_pre_invocation_terminate_safe(Some("2.0.0")));

        // Listen mode never terminates even when enabled and version is safe.
        assert!(!should_terminate_pre_invocation(
            RegisterMode::Listen,
            true,
            Some("1.5.29")
        ));
        // Disabled config flag never terminates.
        assert!(!should_terminate_pre_invocation(
            RegisterMode::OnDemand,
            false,
            Some("1.5.29")
        ));
        // Pre-1.5.29 never terminates.
        assert!(!should_terminate_pre_invocation(
            RegisterMode::OnDemand,
            true,
            Some("1.5.26")
        ));
        // Enabled + >= 1.5.29 + on-demand/send-only terminates.
        assert!(should_terminate_pre_invocation(
            RegisterMode::OnDemand,
            true,
            Some("1.5.29")
        ));
        assert!(should_terminate_pre_invocation(
            RegisterMode::SendOnly,
            true,
            Some("1.5.30")
        ));
    }

    #[tokio::test]
    async fn pre_invocation_syncs_title_pre_registers_caches_secret_and_gates_follow_up_steps() {
        // Spawn a real in-memory broker HTTP server.
        let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
            .unwrap()
            .config;
        let broker = BrokerService::new(
            Box::new(InMemoryStore::new()),
            config.sessions.clone(),
            config.display.clone(),
        );
        let broker_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let broker_addr = broker_listener.local_addr().unwrap();
        let broker_app = build_router(broker, &config);
        let broker_server = tokio::spawn(async move {
            let _ = axum::serve(broker_listener, broker_app).await;
        });

        // Spawn a mock ConversationService server.
        #[derive(Clone)]
        struct ConvMock {
            title: Arc<Mutex<Option<String>>>,
            update_calls: Arc<AtomicUsize>,
        }
        let conv_state = ConvMock {
            title: Arc::new(Mutex::new(None)),
            update_calls: Arc::new(AtomicUsize::new(0)),
        };
        let conv_app = Router::new()
            .route(
                "/product.v1.ConversationService/GetConversation",
                post(|State(st): State<ConvMock>| async move {
                    let title = st.title.lock().unwrap().clone();
                    Json(json!({ "id": "conv-pre", "annotations": { "title": title } }))
                }),
            )
            .route(
                "/product.v1.ConversationService/UpdateConversation",
                post(
                    |State(st): State<ConvMock>, Json(body): Json<Value>| async move {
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
            .with_state(conv_state.clone());
        let conv_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let conv_addr = conv_listener.local_addr().unwrap();
        let conv_server = tokio::spawn(async move {
            let _ = axum::serve(conv_listener, conv_app).await;
        });

        let state_dir = tempfile::tempdir().unwrap();
        let timing_dir = tempfile::tempdir().unwrap();
        let env = AntigravityPromptSubmitEnv {
            launch_mode: None,
            launch_resume_token: None,
            ls_address: Some(conv_addr.to_string()),
            csrf_token: Some("csrf-pre".to_owned()),
            conversation_id: None,
            state_dir: Some(state_dir.path().to_path_buf()),
            timing_dir: Some(timing_dir.path().to_path_buf()),
            surface_key: Some(SurfaceKey::Cmux("surface:5".to_owned())),
            cwd: None,
            broker_base_url: Some(format!("http://{broker_addr}")),
            allow_terminate: false,
            agy_version: Some("1.5.29".to_owned()),
            ..AntigravityPromptSubmitEnv::default()
        };

        // 1. invocationNum > 0 is gated immediately with zero RPCs.
        let step_two = json!({
            "conversationId": "conv-pre",
            "cwd": "/work/agentelegraph",
            "lastUserInput": "/agentelegraph register as \"agy-manual\" on-demand",
            "invocationNum": 1
        })
        .to_string();
        let gated = handle_prompt_submit_at(&step_two, &env, 10_000).await;
        assert_eq!(gated, PromptSubmitOutcome::noop());
        assert_eq!(conv_state.update_calls.load(Ordering::SeqCst), 0);

        // 2. invocationNum == 0 updates ConversationService, caches credentials, and injects steps.
        let step_zero = json!({
            "conversationId": "conv-pre",
            "cwd": "/work/agentelegraph",
            "lastUserInput": "/agentelegraph register as \"agy-manual\" on-demand",
            "invocationNum": 0
        })
        .to_string();
        let outcome = handle_prompt_submit_at(&step_zero, &env, 10_500).await;
        assert_eq!(outcome.mux_title.as_deref(), Some("agy-manual"));
        assert!(outcome.title_updated);
        assert!(outcome.pre_registered);
        assert!(!outcome.terminated);
        assert_eq!(
            conv_state.title.lock().unwrap().as_deref(),
            Some("agy-manual")
        );
        assert_eq!(conv_state.update_calls.load(Ordering::SeqCst), 1);

        let cached = load_conversation_state(state_dir.path(), "conv-pre").unwrap();
        assert_eq!(cached.title.as_deref(), Some("agy-manual"));
        assert_eq!(
            cached.session_id.as_ref().map(SessionId::as_str),
            Some("agy-manual")
        );
        let secret = cached.session_secret.as_ref().unwrap().as_str();
        assert!(!secret.is_empty());

        let msg = outcome.hook_output["injectSteps"][0]["systemMessage"]["systemMessage"]
            .as_str()
            .unwrap();
        assert!(msg.contains("agy-manual"), "got: {msg}");
        assert!(msg.contains("mode: on-demand"), "got: {msg}");
        assert!(msg.contains("unread_count: 0"), "got: {msg}");
        assert!(
            msg.contains("Skip calling `register` completely"),
            "got: {msg}"
        );
        assert!(
            !msg.contains(secret),
            "session_secret leaked into prose: {msg}"
        );
        let user_md =
            outcome.hook_output["injectSteps"][0]["systemMessage"]["metadata"]["user_markdown"]
                .as_str()
                .unwrap();
        assert!(user_md.contains("agy-manual"), "got: {user_md}");
        assert!(
            !user_md.contains(secret),
            "session_secret leaked into user_markdown"
        );

        // 3. Per-turn deduplication skips identical (conversationId, prompt) within window.
        let dup = handle_prompt_submit_at(&step_zero, &env, 11_000).await;
        assert_eq!(dup, PromptSubmitOutcome::noop());
        assert_eq!(conv_state.update_calls.load(Ordering::SeqCst), 1);

        // 4. Different prompt (with allow_terminate: true and agy >= 1.5.29) terminates cleanly.
        let terminate_env = AntigravityPromptSubmitEnv {
            allow_terminate: true,
            agy_version: Some("1.5.29".to_owned()),
            ..env.clone()
        };
        let send_only_prompt = json!({
            "conversationId": "conv-pre",
            "cwd": "/work/agentelegraph",
            "lastUserInput": "/agentelegraph register as \"agy-manual\" send-only",
            "invocationNum": 0
        })
        .to_string();
        let terminated = handle_prompt_submit_at(&send_only_prompt, &terminate_env, 12_000).await;
        assert!(terminated.pre_registered);
        assert!(terminated.terminated);
        assert_eq!(terminated.hook_output["terminationBehavior"], "terminate");
        assert_eq!(
            terminated.hook_output["injectSteps"][0]["systemMessage"]["systemMessage"],
            ""
        );
        assert!(
            terminated.hook_output["injectSteps"][0]["systemMessage"]["metadata"]["user_markdown"]
                .as_str()
                .is_some_and(|md| md.contains("agy-manual"))
        );

        broker_server.abort();
        conv_server.abort();
    }

    #[tokio::test]
    async fn pre_invocation_without_explicit_name_falls_back_to_cwd_basename_and_degrades_when_broker_down()
     {
        let stored_title: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let conv_app = Router::new()
            .route(
                "/product.v1.ConversationService/GetConversation",
                post(
                    |State(title): State<Arc<Mutex<Option<String>>>>| async move {
                        let current = title.lock().unwrap().clone();
                        Json(json!({ "id": "conv-fallback", "annotations": { "title": current } }))
                    },
                ),
            )
            .route(
                "/product.v1.ConversationService/UpdateConversation",
                post(
                    |State(title): State<Arc<Mutex<Option<String>>>>, Json(body): Json<Value>| async move {
                        if let Some(t) = body
                            .get("annotations")
                            .and_then(|a| a.get("title"))
                            .and_then(Value::as_str)
                        {
                            *title.lock().unwrap() = Some(t.to_owned());
                        }
                        Json(json!({}))
                    },
                ),
            )
            .with_state(stored_title.clone());
        let conv_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let conv_addr = conv_listener.local_addr().unwrap();
        let conv_server = tokio::spawn(async move {
            let _ = axum::serve(conv_listener, conv_app).await;
        });

        let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_addr = closed_listener.local_addr().unwrap();
        drop(closed_listener);

        let state_dir = tempfile::tempdir().unwrap();
        let env = AntigravityPromptSubmitEnv {
            ls_address: Some(conv_addr.to_string()),
            csrf_token: Some("csrf-fallback".to_owned()),
            state_dir: Some(state_dir.path().to_path_buf()),
            broker_base_url: Some(format!("http://{closed_addr}")),
            ..Default::default()
        };

        let payload = json!({
            "conversationId": "conv-fallback",
            "cwd": "/work/example-repo",
            "lastUserInput": "/agentelegraph register",
            "invocationNum": 0
        })
        .to_string();

        let outcome = handle_prompt_submit_at(&payload, &env, 30_000).await;
        assert_eq!(outcome.mux_title.as_deref(), Some("example-repo"));
        assert!(outcome.title_updated);
        assert!(!outcome.pre_registered);
        assert!(!outcome.terminated);
        assert_eq!(
            stored_title.lock().unwrap().as_deref(),
            Some("example-repo")
        );
        let msg = outcome.hook_output["injectSteps"][0]["systemMessage"]["systemMessage"]
            .as_str()
            .unwrap();
        assert!(msg.contains("example-repo"), "got: {msg}");
        assert!(msg.contains("agentelegraph session-title"), "got: {msg}");

        conv_server.abort();
    }

    #[tokio::test]
    async fn pre_invocation_drains_pending_display_cards_on_wakeup_only_at_step_zero() {
        use super::super::state_cache::enqueue_display_card;

        let state_dir = tempfile::tempdir().unwrap();
        enqueue_display_card(
            state_dir.path(),
            "conv-wake",
            "> 📩 ❮❮❮ 🤖·`peer-1`  🔖·`12`\n> ┄┄┄┄┄┄\n> Wake up!",
            5_000,
        )
        .unwrap();

        let legacy_env = AntigravityPromptSubmitEnv {
            state_dir: Some(state_dir.path().to_path_buf()),
            agy_version: Some("cli-1.5.26".to_owned()),
            ..Default::default()
        };

        // Pre-1.5.29 drains queued cards into a plain model-facing systemMessage without metadata
        // (avoids protobuf scrubbing panic while ensuring cards still render visibly).
        let step_zero = json!({
            "conversationId": "conv-wake",
            "lastUserInput": "",
            "invocationNum": 0
        })
        .to_string();
        let legacy_outcome = handle_prompt_submit_at(&step_zero, &legacy_env, 5_050).await;
        let legacy_step = &legacy_outcome.hook_output["injectSteps"][0]["systemMessage"];
        assert!(legacy_step.get("metadata").is_none());
        assert!(
            legacy_step["systemMessage"]
                .as_str()
                .unwrap()
                .contains("Wake up!")
        );

        // Enqueue a fresh card to verify 1.5.29+ inline metadata.user_markdown draining.
        enqueue_display_card(
            state_dir.path(),
            "conv-wake",
            "> 📩 ❮❮❮ 🤖·`peer-1`  🔖·`13`\n> ┄┄┄┄┄┄\n> Wake up!",
            5_080,
        )
        .unwrap();

        let env = AntigravityPromptSubmitEnv {
            state_dir: Some(state_dir.path().to_path_buf()),
            agy_version: Some("cli-1.5.29".to_owned()),
            ..Default::default()
        };

        // invocationNum > 0 must NOT drain pending cards.
        let step_one = json!({
            "conversationId": "conv-wake",
            "lastUserInput": "continue",
            "invocationNum": 1
        })
        .to_string();
        assert_eq!(
            handle_prompt_submit_at(&step_one, &env, 5_100).await,
            PromptSubmitOutcome::noop()
        );

        // invocationNum == 0 with non-register prompt on 1.5.29+ drains queued cards inline.
        let outcome = handle_prompt_submit_at(&step_zero, &env, 5_200).await;
        let step = &outcome.hook_output["injectSteps"][0]["systemMessage"];
        assert_eq!(step["systemMessage"], "");
        assert!(
            step["metadata"]["user_markdown"]
                .as_str()
                .unwrap()
                .contains("Wake up!")
        );

        // Second invocation sees empty queue -> no duplicate render.
        let again = handle_prompt_submit_at(&step_zero, &env, 5_300).await;
        assert_eq!(again, PromptSubmitOutcome::noop());
    }

    #[tokio::test]
    async fn pre_invocation_handles_namespaced_continue_and_explicit_rename_on_legacy_agy() {
        let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
            .unwrap()
            .config;
        let broker = BrokerService::new(
            Box::new(InMemoryStore::new()),
            config.sessions.clone(),
            config.display.clone(),
        );
        let broker_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let broker_addr = broker_listener.local_addr().unwrap();
        let broker_app = build_router(broker.clone(), &config);
        let broker_server = tokio::spawn(async move {
            let _ = axum::serve(broker_listener, broker_app).await;
        });

        let state_dir = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();

        // Seed cached title + secret from prior session (as agy --continue sees).
        let initial_reg = broker
            .register(
                crate::protocol::http::RegisterParams {
                    session_id: Some("opt-alpha".to_owned()),
                    vendor: "antigravity".to_owned(),
                    workspace: ws.path().to_string_lossy().into_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: Some(RegisterMode::Listen),
                    include_recent_messages: None,
                    ..crate::protocol::http::RegisterParams::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        record_conversation_title(state_dir.path(), "conv-cont", "opt-alpha", 1_000).unwrap();
        record_registration_credentials(
            state_dir.path(),
            "conv-cont",
            "opt-alpha",
            &initial_reg.data.session_secret,
            1_050,
        )
        .unwrap();

        // No LS address/CSRF (matching live agy 1.5.26 hook env) + cli-1.5.26 version.
        let env = AntigravityPromptSubmitEnv {
            launch_mode: Some(RegisterMode::Listen),
            state_dir: Some(state_dir.path().to_path_buf()),
            broker_base_url: Some(format!("http://{broker_addr}")),
            agy_version: Some("cli-1.5.26".to_owned()),
            ..Default::default()
        };

        // 1. Plugin-namespaced --continue prompt skips session-title and register without metadata panic.
        let continue_payload = json!({
            "conversationId": "conv-cont",
            "cwd": ws.path().to_string_lossy(),
            "lastUserInput": "/agentelegraph-e2e:agentelegraph register\n> (preserving resumed session title; to change, /rename and re-run /agentelegraph register)",
            "invocationNum": 0
        })
        .to_string();
        let resumed = handle_prompt_submit_at(&continue_payload, &env, 2_000).await;
        assert!(resumed.pre_registered);
        assert_eq!(resumed.mux_title.as_deref(), Some("opt-alpha"));
        let step = &resumed.hook_output["injectSteps"][0]["systemMessage"];
        assert!(
            step.get("metadata").is_none(),
            "cli-1.5.26 must omit metadata: {step}"
        );
        let msg = step["systemMessage"].as_str().unwrap();
        assert!(
            msg.contains("skip running `agentelegraph session-title`"),
            "cached matching title should skip session-title on --continue: {msg}"
        );
        assert!(msg.contains("wait(timeout_seconds: -1)"), "got: {msg}");

        // 2. Explicit rename via plugin-namespaced slash command clears stale cached title
        // so parallel session-title --set and wait do not conflict in PreToolUse.
        let rename_payload = json!({
            "conversationId": "conv-cont",
            "cwd": ws.path().to_string_lossy(),
            "lastUserInput": "/agentelegraph-e2e:agentelegraph register as \"opt-beta\"",
            "invocationNum": 0
        })
        .to_string();
        let renamed = handle_prompt_submit_at(&rename_payload, &env, 3_000).await;
        assert!(renamed.pre_registered);
        assert_eq!(renamed.mux_title.as_deref(), Some("opt-beta"));
        let renamed_step = &renamed.hook_output["injectSteps"][0]["systemMessage"];
        assert!(renamed_step.get("metadata").is_none());
        let renamed_msg = renamed_step["systemMessage"].as_str().unwrap();
        assert!(
            renamed_msg.contains("session-title --set \"opt-beta\""),
            "got: {renamed_msg}"
        );
        assert!(
            !renamed_msg.contains("opt-alpha"),
            "previous session must be retired and excluded from active_peers: {renamed_msg}"
        );
        let crate::core::QueryResponse::Sessions(active_after_rename) = broker
            .query(crate::core::Query::default(), None)
            .await
            .unwrap()
            .data
        else {
            panic!("expected sessions response");
        };
        assert_eq!(active_after_rename.len(), 1);
        assert_eq!(active_after_rename[0].session_id.as_str(), "opt-beta");
        let cached_after_rename = load_conversation_state(state_dir.path(), "conv-cont").unwrap();
        assert_eq!(cached_after_rename.title, None);
        assert_eq!(
            cached_after_rename
                .session_id
                .as_ref()
                .map(SessionId::as_str),
            Some("opt-beta")
        );

        // 3. Stale prior-turn lastUserInput on `agy --continue` still pre-registers ONCE
        // via AGENTELEGRAPH_LAUNCH_RESUME_TOKEN, and subsequent turns with the same token are no-ops.
        record_conversation_title(state_dir.path(), "conv-cont", "opt-beta", 3_100).unwrap();
        let resume_env = AntigravityPromptSubmitEnv {
            launch_resume_token: Some("resume-17000-42".to_owned()),
            ..env.clone()
        };
        let stale_continue_payload = json!({
            "conversationId": "conv-cont",
            "cwd": ws.path().to_string_lossy(),
            "lastUserInput": "Send a message to peer from prior turn before /exit",
            "invocationNum": 0
        })
        .to_string();
        let resumed_stale =
            handle_prompt_submit_at(&stale_continue_payload, &resume_env, 4_000).await;
        assert!(resumed_stale.pre_registered);
        assert_eq!(resumed_stale.mux_title.as_deref(), Some("opt-beta"));
        let stale_step = &resumed_stale.hook_output["injectSteps"][0]["systemMessage"];
        assert!(stale_step.get("metadata").is_none());
        let stale_msg = stale_step["systemMessage"].as_str().unwrap();
        assert!(
            stale_msg.contains("skip running `agentelegraph session-title`"),
            "got: {stale_msg}"
        );
        assert!(
            stale_msg.contains("wait(timeout_seconds: -1)"),
            "got: {stale_msg}"
        );

        // Turn 2 later in the same resumed session (even hours later) must NOT re-trigger.
        let later_turn =
            handle_prompt_submit_at(&stale_continue_payload, &resume_env, 9_999_000).await;
        assert_eq!(later_turn, PromptSubmitOutcome::noop());

        broker_server.abort();
    }

    #[tokio::test]
    async fn prompt_submit_ignores_timer_and_task_wakeups_on_stale_register_input() {
        let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
            .unwrap()
            .config;
        let broker = BrokerService::new(
            Box::new(InMemoryStore::new()),
            config.sessions.clone(),
            config.display.clone(),
        );
        let broker_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let broker_addr = broker_listener.local_addr().unwrap();
        let broker_app = build_router(broker, &config);
        let broker_server = tokio::spawn(async move {
            let _ = axum::serve(broker_listener, broker_app).await;
        });

        let state_dir = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let transcript_dir = tempfile::tempdir().unwrap();
        let cli_root = transcript_dir.path().join("antigravity-cli");
        std::fs::create_dir_all(&cli_root).unwrap();
        let transcript_path = cli_root.join("transcript.jsonl");

        // 1. Real user turn at step 0: PreInvocation pre-registers and records CLI provenance.
        crate::util::fs::write_atomic(
            &transcript_path,
            b"{\"step_index\":0,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\"}\n",
        )
        .unwrap();
        let env = AntigravityPromptSubmitEnv {
            state_dir: Some(state_dir.path().to_path_buf()),
            broker_base_url: Some(format!("http://{broker_addr}")),
            agy_version: Some("1.5.26".to_owned()),
            app_data_dir: Some(cli_root.to_string_lossy().into_owned()),
            ..AntigravityPromptSubmitEnv::default()
        };
        let register_payload = json!({
            "conversationId": "conv-wakeup-guard",
            "cwd": ws.path().to_string_lossy(),
            "lastUserInput": "/agentelegraph register as \"worker-1\"",
            "transcriptPath": transcript_path.to_string_lossy(),
            "invocationNum": 0,
            "initialNumSteps": 1
        })
        .to_string();

        let first = handle_prompt_submit_at(&register_payload, &env, 1_000).await;
        assert!(first.pre_registered);
        let cached = load_conversation_state(state_dir.path(), "conv-wakeup-guard").unwrap();
        assert_eq!(cached.host_runtime, Some(AntigravityHostRuntime::Cli));
        assert_eq!(
            cached.app_data_dir.as_deref(),
            Some(cli_root.to_string_lossy().as_ref())
        );

        // 2. Background task / timer wakeup 10 minutes later (> 60s dedupe window) with the
        // same stale lastUserInput after PLANNER_RESPONSE (step 5) MUST be a no-op!
        crate::util::fs::write_atomic(
            &transcript_path,
            concat!(
                "{\"step_index\":0,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\"}\n",
                "{\"step_index\":1,\"source\":\"SYSTEM_SDK\",\"type\":\"SYSTEM_MESSAGE\"}\n",
                "{\"step_index\":5,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\"}\n",
            )
            .as_bytes(),
        )
        .unwrap();
        let wakeup_payload = json!({
            "conversationId": "conv-wakeup-guard",
            "cwd": ws.path().to_string_lossy(),
            "lastUserInput": "/agentelegraph register as \"worker-1\"",
            "transcriptPath": transcript_path.to_string_lossy(),
            "invocationNum": 0,
            "initialNumSteps": 6
        })
        .to_string();

        let wakeup = handle_prompt_submit_at(&wakeup_payload, &env, 600_000).await;
        assert_eq!(wakeup, PromptSubmitOutcome::noop());

        // 3. A genuine new USER_INPUT /agentelegraph register at step 10 (even 2s after step 0)
        // MUST execute normally.
        crate::util::fs::write_atomic(
            &transcript_path,
            concat!(
                "{\"step_index\":5,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\"}\n",
                "{\"step_index\":10,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\"}\n",
            )
            .as_bytes(),
        )
        .unwrap();
        let explicit_rerun_payload = json!({
            "conversationId": "conv-wakeup-guard",
            "cwd": ws.path().to_string_lossy(),
            "lastUserInput": "/agentelegraph register as \"worker-1\"",
            "transcriptPath": transcript_path.to_string_lossy(),
            "invocationNum": 0,
            "initialNumSteps": 11
        })
        .to_string();

        let rerun = handle_prompt_submit_at(&explicit_rerun_payload, &env, 3_000).await;
        assert!(rerun.pre_registered);

        broker_server.abort();
    }
}
