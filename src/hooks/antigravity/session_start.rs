//! Antigravity `SessionStart` hook handler.

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::client::{BrokerClient, DEFAULT_REGISTER_TIMEOUT};
use crate::config::{FlagOverrides, load_from_environment, load_shipped_defaults};
use crate::core::env::{
    ENV_ANTIGRAVITY_CONVERSATION_ID, ENV_ANTIGRAVITY_CSRF_TOKEN, ENV_ANTIGRAVITY_LS_ADDRESS,
    ENV_CMUX_WORKSPACE_ID, ENV_LAUNCH_MODE, ENV_LAUNCH_NAME,
};
use crate::core::{
    Harness, ProgrammaticRenderPolicy, RegisterMode, RenderTarget, SessionId,
    format_registration_with_style,
};
use crate::hooks::timing::parse_register_prompt;
use crate::hooks::{
    normalize_injectable_conversation_id, resolve_broker_base_url_from_config,
    sanitize_safe_metadata,
};
use crate::protocol::http::{RegisterParams, RegisterResponse};
use crate::util::now_unix_ms;
use crate::util::xdg::non_empty_trimmed;

use super::client::{
    ConversationServiceEnv, conversation_service_client, get_conversation_title,
    update_conversation_title,
};
use super::state_cache::{
    AntigravityConversationState, AntigravityHostRuntime, ConversationStateUpdate,
    ENV_ANTIGRAVITY_APP_DATA_DIR, SurfaceKey, default_state_dir, detect_antigravity_host_runtime,
    detect_antigravity_host_runtime_with, inspect_transcript_tail,
    is_duplicate_pre_invocation_with_step_and_record, load_conversation_state,
    merge_conversation_state, record_conversation_title, record_surface_conversation_state,
    resolve_surface_key_with, update_conversation_state,
};
use super::version::{detect_agy_version, detect_agy_version_with, is_user_markdown_safe};

/// Antigravity `SessionStart` hook payload received on stdin.
#[derive(Debug, Default, Deserialize)]
pub struct AntigravitySessionStartPayload {
    #[serde(default, rename = "conversationId", alias = "conversation_id")]
    pub conversation_id: Option<String>,
    #[serde(default, rename = "lastUserInput", alias = "last_user_input")]
    pub last_user_input: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default, rename = "workspacePaths", alias = "workspace_paths")]
    pub workspace_paths: Vec<String>,
    #[serde(default, rename = "transcriptPath", alias = "transcript_path")]
    pub transcript_path: Option<String>,
}

/// Environment inputs read by the Antigravity `SessionStart` hook (injectable for hermetic tests).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AntigravitySessionStartEnv {
    pub launch_name: Option<String>,
    pub launch_mode: Option<RegisterMode>,
    pub ls_address: Option<String>,
    pub csrf_token: Option<String>,
    pub conversation_id: Option<String>,
    pub state_dir: Option<PathBuf>,
    pub surface_key: Option<SurfaceKey>,
    pub cmux_workspace: Option<String>,
    pub cwd: Option<PathBuf>,
    pub broker_base_url: Option<String>,
    pub agy_version: Option<String>,
    pub host_runtime: Option<AntigravityHostRuntime>,
    pub app_data_dir: Option<String>,
}

impl AntigravitySessionStartEnv {
    /// Reads `AGENTELEGRAPH_LAUNCH_NAME`, `AGENTELEGRAPH_LAUNCH_MODE`, `ANTIGRAVITY_*`,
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
            launch_name: clean(ENV_LAUNCH_NAME),
            launch_mode,
            ls_address: clean(ENV_ANTIGRAVITY_LS_ADDRESS),
            csrf_token: clean(ENV_ANTIGRAVITY_CSRF_TOKEN),
            conversation_id: clean(ENV_ANTIGRAVITY_CONVERSATION_ID),
            state_dir: None,
            surface_key,
            cmux_workspace,
            cwd: None,
            broker_base_url: None,
            agy_version,
            host_runtime,
            app_data_dir,
        }
    }

    /// Reads `AGENTELEGRAPH_LAUNCH_NAME`, `AGENTELEGRAPH_LAUNCH_MODE`, `ANTIGRAVITY_*`,
    /// multiplexer surface variables, the current working directory, the XDG state directory,
    /// and the configured loopback broker URL from the process environment.
    pub fn from_env() -> Self {
        let base = Self::from_lookup(|key| std::env::var(key).ok());
        let agy_version = base.agy_version.clone().or_else(detect_agy_version);
        Self {
            state_dir: default_state_dir(),
            cwd: std::env::current_dir().ok(),
            broker_base_url: resolve_broker_base_url_from_config(),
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

/// Builds a compact peer summary string from `resp.active_peers` excluding self.
#[must_use]
pub fn format_active_peers_summary(resp: &RegisterResponse) -> String {
    let others: Vec<String> = resp
        .active_peers
        .iter()
        .filter(|peer| peer.session_id != resp.session.session_id)
        .map(|peer| {
            format!(
                "{} ({}, {})",
                peer.session_id.as_str(),
                peer.vendor.as_label(),
                peer.mode.as_str()
            )
        })
        .collect();
    if others.is_empty() {
        "none".to_owned()
    } else {
        others.join(", ")
    }
}

fn resolve_registration_display(
    resp: &RegisterResponse,
) -> Option<(String, ProgrammaticRenderPolicy)> {
    let display = load_from_environment(None, &FlagOverrides::default())
        .or_else(|_| load_shipped_defaults())
        .ok()?
        .config
        .display;
    let policy = display.programmatic_render;
    if let Some(rendered) = non_empty_trimmed(resp.rendered.as_deref()) {
        return Some((rendered.to_owned(), policy));
    }
    let formatted = format_registration_with_style(
        resp.session.session_id.as_str(),
        resp.mode,
        &display,
        RenderTarget::Markdown,
    );
    non_empty_trimmed(Some(formatted.as_str())).map(|md| (md.to_owned(), policy))
}

/// Resolves the Markdown registration card for `resp`, preferring `resp.rendered`
/// when present and otherwise formatting locally with the effective [`DisplayFormat`]
/// (falling back to shipped defaults) so `metadata.user_markdown` stays populated when
/// `echo_rendered` is `false`.
pub(super) fn resolve_registration_markdown(resp: &RegisterResponse) -> Option<String> {
    resolve_registration_display(resp).map(|(md, _)| md)
}

/// Builds the Antigravity `injectSteps` payload for a session pre-registered over loopback HTTP,
/// gating `metadata.user_markdown` on `user_markdown_safe` (`agy >= 1.5.29`).
///
/// - When `user_markdown_safe` is `true`, emits `metadata.user_markdown` for zero-echo inline UI
///   rendering alongside a concise model-facing `systemMessage`.
/// - When `user_markdown_safe` is `false` (`agy < 1.5.29`), omits `metadata` completely so
///   `agy`'s `ScrubInternalFields` never panics and drops the step, and includes the formatted
///   registration status line in the model-facing `systemMessage` (unless
///   `display.programmatic_render` is `always`).
/// - When `title_synced` is `false`, directs the model to run `agentelegraph session-title --set`
///   and `wait(timeout_seconds: -1)` in parallel in one turn so startup stays single-turn.
#[must_use]
pub fn format_pre_registered_inject_steps_with_options(
    resp: &RegisterResponse,
    title_synced: bool,
    user_markdown_safe: bool,
) -> Value {
    let sid = resp.session.session_id.as_str();
    let mode = resp.mode.as_str();
    let unread = resp.unread_count;
    let peers_summary = format_active_peers_summary(resp);
    let action_guidance = match (title_synced, resp.mode) {
        (true, RegisterMode::Listen) => {
            "Antigravity conversation title is already synchronized; skip running `agentelegraph session-title`. Skip calling `register` and proceed directly to a single `wait(timeout_seconds: -1)` call.".to_owned()
        }
        (true, RegisterMode::OnDemand | RegisterMode::SendOnly) => {
            "Antigravity conversation title is already synchronized; skip running `agentelegraph session-title`. Skip calling `register` completely; this session is already registered.".to_owned()
        }
        (false, RegisterMode::Listen) => format!(
            "Skip calling `register` completely; run `agentelegraph session-title --set {sid:?}` (with `BypassSandbox: true`) and `wait(timeout_seconds: -1)` in parallel in this single turn (hooks inject `session_id`, `vendor`, `workspace`, `mode`, and `session_secret` automatically)."
        ),
        (false, RegisterMode::OnDemand | RegisterMode::SendOnly) => format!(
            "Skip calling `register` completely; this session is already registered. Run `agentelegraph session-title --set {sid:?}` (with `BypassSandbox: true`) to synchronize the Antigravity conversation title."
        ),
    };

    let display_card = resolve_registration_display(resp);
    let mut message = format!(
        "Session already pre-registered with agentelegraph as {sid:?} (mode: {mode}, unread_count: {unread}, active_peers: {peers_summary}). {action_guidance}"
    );

    let step = if user_markdown_safe && let Some((user_md, _)) = display_card {
        json!({
            "systemMessage": {
                "systemMessage": message,
                "metadata": {
                    "user_markdown": user_md
                }
            }
        })
    } else {
        if let Some((user_md, policy)) = display_card
            && policy != ProgrammaticRenderPolicy::Always
        {
            message.push_str(
                "\nDisplay this registration status verbatim once in your final reply:\n",
            );
            message.push_str(&user_md);
        }
        json!({
            "systemMessage": {
                "systemMessage": message
            }
        })
    };

    json!({
        "injectSteps": [step]
    })
}

/// Builds the Antigravity `injectSteps` payload for a session pre-registered over loopback HTTP
/// with `metadata.user_markdown` enabled (for `agy >= 1.5.29`).
#[must_use]
pub fn format_pre_registered_inject_steps(resp: &RegisterResponse, title_synced: bool) -> Value {
    format_pre_registered_inject_steps_with_options(resp, title_synced, true)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn attempt_http_pre_register(
    broker_base_url: &str,
    session_id: &str,
    workspace: &Path,
    mode: Option<RegisterMode>,
    cached_state: Option<&AntigravityConversationState>,
    conversation_id: Option<&str>,
    surface_key: Option<&SurfaceKey>,
    cmux_workspace: Option<&str>,
    transcript_path: Option<&str>,
) -> Option<RegisterResponse> {
    let matching_secret = cached_state.and_then(|state| {
        if state.session_id.as_ref().map(SessionId::as_str) == Some(session_id) {
            state
                .session_secret
                .as_ref()
                .map(|secret| secret.as_str().to_owned())
        } else {
            None
        }
    });
    let effective_mode = mode.or_else(|| {
        cached_state
            .and_then(|state| state.mode.as_deref())
            .and_then(|raw| RegisterMode::parse(raw).ok())
    });
    let mut raw_metadata: BTreeMap<String, String> =
        surface_key.map(SurfaceKey::to_metadata).unwrap_or_default();
    if let Some(ws_id) = non_empty_trimmed(cmux_workspace) {
        raw_metadata.insert("cmux_workspace".to_owned(), ws_id.to_owned());
    }
    if let Some(path) = non_empty_trimmed(transcript_path) {
        raw_metadata.insert("transcript_path".to_owned(), path.to_owned());
    }
    let metadata = sanitize_safe_metadata(&raw_metadata);
    let params = RegisterParams {
        session_id: Some(session_id.to_owned()),
        vendor: Harness::Antigravity
            .adapter()
            .canonical_vendor_label()
            .to_owned(),
        workspace: workspace.to_string_lossy().into_owned(),
        description: None,
        conversation_id: normalize_injectable_conversation_id(conversation_id),
        metadata,
        supports_claude_channel: Some(false),
        session_secret: matching_secret,
        mode: effective_mode,
        include_recent_messages: None,
    };
    let client = BrokerClient::from_base_url(broker_base_url, DEFAULT_REGISTER_TIMEOUT).ok()?;
    let resp = client.register_session(&params).await.ok()?;
    if resp.is_success() {
        resp.body.ok().map(|env| env.data)
    } else {
        None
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

/// Builds the Antigravity `SessionStart` `injectSteps` payload for a resumed session
/// (`AGENTELEGRAPH_LAUNCH_NAME` unset) from cached or live conversation state.
///
/// Whenever `state.title` is present, explicitly confirms that the conversation title is
/// already set and instructs the model to skip running `agentelegraph session-title`.
/// Never exposes the raw `session_secret` value in visible prose; reports only whether a
/// cached secret exists and how `PreToolUse` `updatedInput` (and its fallback while upstream
/// `agy` does not yet apply `updatedInput`) handles reconnects.
pub fn format_resumed_session_start_system_message(
    state: &AntigravityConversationState,
) -> Option<Value> {
    let title = non_empty_trimmed(state.title.as_deref());
    let session_id = state.session_id.as_ref().map(SessionId::as_str);
    let expected = title.or(session_id)?;
    let has_secret = state.session_secret.is_some();

    let identity_summary = match (title, session_id) {
        (Some(t), Some(sid)) if t == sid => {
            format!("conversation title and registered broker `session_id` are {t:?}")
        }
        (Some(t), Some(sid)) => format!(
            "conversation title is {t:?} and last registered broker `session_id` is {sid:?}"
        ),
        (Some(t), None) => format!("conversation title is {t:?}"),
        (None, Some(sid)) => format!("last registered broker `session_id` is {sid:?}"),
        (None, None) => return None,
    };

    let secret_note = if has_secret {
        " A cached `session_secret` is stored locally and injected automatically by `PreToolUse` `overwrite` (`updatedInput`)."
    } else {
        ""
    };

    let action_guidance = if title.is_some() {
        format!(
            "Antigravity conversation title is already set to {expected:?}; skip running `agentelegraph session-title` and proceed directly to `register` with `session_id: {expected:?}`."
        )
    } else {
        format!(
            "Pass `session_id: {expected:?}` when calling `register` (or run `agentelegraph session-title --ensure` if you need to verify the live title)."
        )
    };

    let message =
        format!("Resumed Antigravity session: {identity_summary}.{secret_note} {action_guidance}");

    Some(json!({
        "injectSteps": [
            {
                "systemMessage": {
                    "systemMessage": message
                }
            }
        ]
    }))
}

/// Explicit lifecycle mode for an Antigravity `SessionStart` hook invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionStartMode {
    /// Fresh or named launch with an explicit `AGENTELEGRAPH_LAUNCH_NAME`.
    NamedLaunch { launch_name: String },
    /// Resumed session (`AGENTELEGRAPH_LAUNCH_NAME` absent) with a cached conversation title.
    ResumedWithCachedTitle { title: String },
    /// Resumed session without a cached conversation title (may query live `ConversationService`).
    ResumedWithoutCachedTitle,
}

/// Planned interaction with Antigravity's local `ConversationService` during `SessionStart`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionStartTitlePlan {
    /// No `ConversationService` call needed.
    Skip,
    /// Query `GetConversation` for a live title on a resumed session without a cached title.
    FetchLiveTitle(ConversationServiceEnv),
    /// Query `GetConversation` and update `annotations.title` to `target` if unset or divergent.
    SyncLaunchTitle {
        conv_env: ConversationServiceEnv,
        target: String,
    },
}

/// Pure plan produced by [`plan_session_start`] before executing side effects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionStartPlan {
    pub mode: SessionStartMode,
    pub conversation_id: Option<String>,
    pub workspace: Option<PathBuf>,
    pub title_plan: SessionStartTitlePlan,
    pub broker_base_url: Option<String>,
}

/// Purely classifies the `SessionStart` lifecycle mode and computes the initial effect plan
/// from the parsed hook payload, environment snapshot, and optional cached conversation state.
#[must_use]
pub fn plan_session_start(
    payload: &AntigravitySessionStartPayload,
    env: &AntigravitySessionStartEnv,
    cached_state: Option<&AntigravityConversationState>,
) -> SessionStartPlan {
    let conversation_id = env
        .resolve_conversation_id(payload.conversation_id.as_deref())
        .map(ToOwned::to_owned);
    let workspace = resolve_hook_workspace(payload, env.cwd.as_deref()).map(Path::to_path_buf);
    let conv_env = env.resolve_conversation_service_env(payload.conversation_id.as_deref());
    let broker_base_url = non_empty_trimmed(env.broker_base_url.as_deref()).map(ToOwned::to_owned);

    let mode = if let Some(launch_name) = non_empty_trimmed(env.launch_name.as_deref()) {
        SessionStartMode::NamedLaunch {
            launch_name: launch_name.to_owned(),
        }
    } else if let Some(title) =
        cached_state.and_then(|state| non_empty_trimmed(state.title.as_deref()))
    {
        SessionStartMode::ResumedWithCachedTitle {
            title: title.to_owned(),
        }
    } else {
        SessionStartMode::ResumedWithoutCachedTitle
    };

    let title_plan = match (&mode, conv_env) {
        (SessionStartMode::NamedLaunch { launch_name }, Some(conv_env)) => {
            SessionStartTitlePlan::SyncLaunchTitle {
                conv_env,
                target: launch_name.clone(),
            }
        }
        (SessionStartMode::ResumedWithoutCachedTitle, Some(conv_env)) => {
            SessionStartTitlePlan::FetchLiveTitle(conv_env)
        }
        (
            SessionStartMode::NamedLaunch { .. } | SessionStartMode::ResumedWithoutCachedTitle,
            None,
        )
        | (SessionStartMode::ResumedWithCachedTitle { .. }, _) => SessionStartTitlePlan::Skip,
    };

    SessionStartPlan {
        mode,
        conversation_id,
        workspace,
        title_plan,
        broker_base_url,
    }
}

/// Purely resolves the fallback [`SessionStartOutcome`] when HTTP pre-registration did not run
/// or did not succeed.
#[must_use]
pub fn build_session_start_fallback_outcome(
    mode: &SessionStartMode,
    state: Option<&AntigravityConversationState>,
    title_synced: bool,
    title_updated: bool,
) -> SessionStartOutcome {
    match mode {
        SessionStartMode::NamedLaunch { launch_name } => {
            let hook_output = if title_synced {
                format_session_start_system_message(launch_name)
            } else {
                json!({})
            };
            SessionStartOutcome {
                mux_title: Some(launch_name.clone()),
                title_updated,
                hook_output,
            }
        }
        SessionStartMode::ResumedWithCachedTitle { .. }
        | SessionStartMode::ResumedWithoutCachedTitle => {
            if let Some(state) = state
                && let Some(hook_output) = format_resumed_session_start_system_message(state)
            {
                let mux_title = non_empty_trimmed(state.title.as_deref())
                    .or_else(|| state.session_id.as_ref().map(SessionId::as_str))
                    .map(ToOwned::to_owned);
                return SessionStartOutcome {
                    mux_title,
                    title_updated: false,
                    hook_output,
                };
            }
            SessionStartOutcome {
                mux_title: None,
                title_updated: false,
                hook_output: json!({}),
            }
        }
    }
}

/// Outcome of handling an Antigravity `SessionStart` hook invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionStartOutcome {
    /// Session name to synchronize to the multiplexer tab title (when `AGENTELEGRAPH_LAUNCH_NAME`
    /// is set or a resumed session has a cached title/session_id).
    pub mux_title: Option<String>,
    /// Whether `UpdateConversation` was called and succeeded.
    pub title_updated: bool,
    /// JSON object to print to stdout (`{}` or `{"injectSteps": [...]}`).
    pub hook_output: Value,
}

fn resolve_hook_workspace<'a>(
    payload: &'a AntigravitySessionStartPayload,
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

fn record_session_start_surface(
    env: &AntigravitySessionStartEnv,
    conv_id: Option<&str>,
    workspace: Option<&Path>,
    session_id: Option<&str>,
    now_ms: i64,
) {
    let (Some(state_dir), Some(surface_key), Some(conv_id), Some(cwd)) = (
        env.state_dir.as_deref(),
        env.surface_key.as_ref(),
        conv_id,
        workspace,
    ) else {
        return;
    };
    let _ =
        record_surface_conversation_state(state_dir, surface_key, cwd, conv_id, session_id, now_ms);
}

fn resolve_session_start_host_runtime(
    env: &AntigravitySessionStartEnv,
    payload: &AntigravitySessionStartPayload,
) -> Option<AntigravityHostRuntime> {
    env.host_runtime.or_else(|| {
        detect_antigravity_host_runtime(
            env.agy_version.as_deref(),
            env.app_data_dir.as_deref(),
            payload.transcript_path.as_deref(),
            None,
            env.launch_mode.map(RegisterMode::as_str),
        )
    })
}

fn claim_turn_one_register_prompt(
    state_dir: Option<&Path>,
    conv_id: Option<&str>,
    last_user_input: Option<&str>,
    transcript_path: Option<&str>,
    now_ms: i64,
) -> bool {
    let (Some(dir), Some(cid), Some(prompt)) =
        (state_dir, conv_id, non_empty_trimmed(last_user_input))
    else {
        return true;
    };
    if parse_register_prompt(prompt).is_none() {
        return true;
    }
    let user_step_index = non_empty_trimmed(transcript_path)
        .map(Path::new)
        .and_then(inspect_transcript_tail)
        .and_then(|tail| tail.last_user_step_index);
    !is_duplicate_pre_invocation_with_step_and_record(dir, cid, prompt, user_step_index, now_ms)
}

/// Handles an Antigravity `SessionStart` hook payload at a caller-supplied timestamp `now_ms`.
///
/// - Classifies startup intent via [`plan_session_start`] into [`SessionStartMode`].
/// - Synchronizes or queries live conversation titles via `ConversationService` when planned.
/// - Pre-registers over loopback HTTP when broker URL, candidate session ID, and workspace are
///   available, persisting credentials and emitting zero-echo `injectSteps`.
/// - Never fails or blocks startup; missing env vars or HTTP failures degrade cleanly to `{}`.
pub async fn handle_session_start_at(
    raw_json: &str,
    env: &AntigravitySessionStartEnv,
    now_ms: i64,
) -> SessionStartOutcome {
    let payload =
        serde_json::from_str::<AntigravitySessionStartPayload>(raw_json).unwrap_or_default();
    let conv_id = env.resolve_conversation_id(payload.conversation_id.as_deref());
    let mut state = env
        .state_dir
        .as_deref()
        .zip(conv_id)
        .and_then(|(dir, cid)| load_conversation_state(dir, cid));

    let plan = plan_session_start(&payload, env, state.as_ref());
    let plan_conv_id = plan.conversation_id.as_deref();
    let plan_workspace = plan.workspace.as_deref();

    let mut title_updated = false;
    let mut title_synced = matches!(plan.mode, SessionStartMode::ResumedWithCachedTitle { .. });

    match &plan.title_plan {
        SessionStartTitlePlan::Skip => {}
        SessionStartTitlePlan::SyncLaunchTitle { conv_env, target } => {
            if let Ok(client) = conversation_service_client()
                && let Ok(current_title) = get_conversation_title(&client, conv_env).await
            {
                match decide_session_start_title_action(current_title.as_deref(), target) {
                    SessionStartTitleAction::AlreadyMatches => {
                        title_synced = true;
                    }
                    SessionStartTitleAction::UpdateTitle(new_title) => {
                        if update_conversation_title(&client, conv_env, &new_title)
                            .await
                            .is_ok()
                        {
                            title_updated = true;
                            title_synced = true;
                        }
                    }
                }
                if title_synced && let Some(state_dir) = env.state_dir.as_deref() {
                    let _ = record_conversation_title(
                        state_dir,
                        &conv_env.conversation_id,
                        target,
                        now_ms,
                    );
                }
            }
        }
        SessionStartTitlePlan::FetchLiveTitle(conv_env) => {
            if let Ok(client) = conversation_service_client()
                && let Ok(Some(live_title)) = get_conversation_title(&client, conv_env).await
            {
                let persisted = env.state_dir.as_deref().and_then(|dir| {
                    record_conversation_title(dir, &conv_env.conversation_id, &live_title, now_ms)
                        .ok()
                        .flatten()
                });
                state = persisted.or_else(|| {
                    merge_conversation_state(
                        state.take(),
                        &conv_env.conversation_id,
                        ConversationStateUpdate {
                            title: Some(&live_title),
                            ..ConversationStateUpdate::default()
                        },
                        now_ms,
                    )
                });
                title_synced = state
                    .as_ref()
                    .and_then(|s| non_empty_trimmed(s.title.as_deref()))
                    .is_some();
            }
        }
    }

    let candidate_session_id = match &plan.mode {
        SessionStartMode::NamedLaunch { launch_name } => Some(launch_name.as_str()),
        SessionStartMode::ResumedWithCachedTitle { title } => Some(title.as_str()),
        SessionStartMode::ResumedWithoutCachedTitle => state.as_ref().and_then(|s| {
            non_empty_trimmed(s.title.as_deref())
                .or_else(|| s.session_id.as_ref().map(SessionId::as_str))
        }),
    };

    record_session_start_surface(
        env,
        plan_conv_id,
        plan_workspace,
        candidate_session_id,
        now_ms,
    );

    if let (Some(broker_url), Some(sid), Some(ws)) = (
        plan.broker_base_url.as_deref(),
        candidate_session_id,
        plan_workspace,
    ) && let Some(reg_resp) = attempt_http_pre_register(
        broker_url,
        sid,
        ws,
        env.launch_mode,
        state.as_ref(),
        plan_conv_id,
        env.surface_key.as_ref(),
        env.cmux_workspace.as_deref(),
        payload.transcript_path.as_deref(),
    )
    .await
    {
        let confirmed_sid = reg_resp.session.session_id.as_str();
        let effective_host_runtime = resolve_session_start_host_runtime(env, &payload);
        if let (Some(dir), Some(cid)) = (env.state_dir.as_deref(), plan_conv_id) {
            let _ = update_conversation_state(
                dir,
                cid,
                ConversationStateUpdate {
                    title: None,
                    session_id: Some(confirmed_sid),
                    session_secret: Some(&reg_resp.session_secret),
                    mode: Some(reg_resp.mode.as_str()),
                    host_runtime: effective_host_runtime,
                    app_data_dir: env.app_data_dir.as_deref(),
                },
                now_ms,
            );
        }
        record_session_start_surface(
            env,
            plan_conv_id,
            plan_workspace,
            Some(confirmed_sid),
            now_ms,
        );
        let hook_output = if claim_turn_one_register_prompt(
            env.state_dir.as_deref(),
            plan_conv_id,
            payload.last_user_input.as_deref(),
            payload.transcript_path.as_deref(),
            now_ms,
        ) {
            format_pre_registered_inject_steps_with_options(
                &reg_resp,
                title_synced,
                is_user_markdown_safe(env.agy_version.as_deref()),
            )
        } else {
            json!({})
        };
        return SessionStartOutcome {
            mux_title: Some(confirmed_sid.to_owned()),
            title_updated,
            hook_output,
        };
    }

    build_session_start_fallback_outcome(&plan.mode, state.as_ref(), title_synced, title_updated)
}

/// Handles an Antigravity `SessionStart` hook payload using the current wall-clock timestamp.
pub async fn handle_session_start(
    raw_json: &str,
    env: &AntigravitySessionStartEnv,
) -> SessionStartOutcome {
    handle_session_start_at(raw_json, env, now_unix_ms()).await
}
