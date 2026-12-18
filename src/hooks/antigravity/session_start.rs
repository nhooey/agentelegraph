//! Antigravity `SessionStart` hook handler.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::client::{BrokerClient, DEFAULT_REGISTER_TIMEOUT};
use crate::config::{FlagOverrides, load_from_environment, load_shipped_defaults};
use crate::core::env::{
    ENV_ANTIGRAVITY_CONVERSATION_ID, ENV_ANTIGRAVITY_CSRF_TOKEN, ENV_ANTIGRAVITY_LS_ADDRESS,
    ENV_LAUNCH_MODE, ENV_LAUNCH_NAME,
};
use crate::core::{
    ProgrammaticRenderPolicy, RegisterMode, RenderTarget, SessionId, format_registration_with_style,
};
use crate::hooks::timing::parse_register_prompt;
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
    merge_conversation_state, record_conversation_title,
    record_registration_credentials_with_provenance, record_surface_conversation_state,
    resolve_surface_key_with,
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
            broker_base_url: default_broker_base_url(),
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
///   and `wait_for_message(timeout_seconds: -1)` in parallel in one turn so startup stays single-turn.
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
            "Antigravity conversation title is already synchronized; skip running `agentelegraph session-title`. Skip calling `register` and proceed directly to a single `wait_for_message(timeout_seconds: -1)` call.".to_owned()
        }
        (true, RegisterMode::OnDemand | RegisterMode::SendOnly) => {
            "Antigravity conversation title is already synchronized; skip running `agentelegraph session-title`. Skip calling `register` completely; this session is already registered.".to_owned()
        }
        (false, RegisterMode::Listen) => format!(
            "Skip calling `register` completely; run `agentelegraph session-title --set {sid:?}` (with `BypassSandbox: true`) and `wait_for_message(timeout_seconds: -1)` in parallel in this single turn (hooks inject `session_id`, `vendor`, `workspace`, `mode`, and `session_secret` automatically)."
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

pub(super) fn default_broker_base_url() -> Option<String> {
    let effective = load_from_environment(None, &FlagOverrides::default()).ok()?;
    let bind_addr = effective.config.bind_addr().ok()?;
    Some(format!("http://{bind_addr}"))
}

pub(super) async fn attempt_http_pre_register(
    broker_base_url: &str,
    session_id: &str,
    workspace: &Path,
    mode: Option<RegisterMode>,
    cached_state: Option<&AntigravityConversationState>,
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
    let params = RegisterParams {
        session_id: Some(session_id.to_owned()),
        vendor: "antigravity".to_owned(),
        workspace: workspace.to_string_lossy().into_owned(),
        description: None,
        supports_claude_channel: Some(false),
        session_secret: matching_secret,
        mode,
        include_recent_messages: None,
    };
    let client = BrokerClient::from_base_url(broker_base_url, DEFAULT_REGISTER_TIMEOUT).ok()?;
    let resp = client.register_session(&params).await.ok()?;
    if resp.is_success() {
        resp.body.ok()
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
    ) && let Some(reg_resp) =
        attempt_http_pre_register(broker_url, sid, ws, env.launch_mode, state.as_ref()).await
    {
        let confirmed_sid = reg_resp.session.session_id.as_str();
        let effective_host_runtime = resolve_session_start_host_runtime(env, &payload);
        if let (Some(dir), Some(cid)) = (env.state_dir.as_deref(), plan_conv_id) {
            let _ = record_registration_credentials_with_provenance(
                dir,
                cid,
                confirmed_sid,
                &reg_resp.session_secret,
                effective_host_runtime,
                env.app_data_dir.as_deref(),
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::extract::State;
    use axum::routing::post;
    use axum::{Json, Router};
    use tokio::net::TcpListener;

    use super::super::state_cache::record_registration_credentials;
    use super::*;
    use crate::core::SessionSecret;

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

        let state_dir = tempfile::tempdir().unwrap();
        let env = AntigravitySessionStartEnv {
            launch_name: Some("agy-launch".to_owned()),
            ls_address: Some(addr.to_string()),
            csrf_token: Some("test-token".to_owned()),
            state_dir: Some(state_dir.path().to_path_buf()),
            ..Default::default()
        };
        let stdin_json = json!({
            "conversationId": "conv-start",
            "hookEventName": "SessionStart",
            "cwd": "/work/agentelegraph"
        })
        .to_string();

        // 1. Unset title triggers UpdateConversation, persists cache, and emits injectSteps systemMessage.
        let outcome = handle_session_start_at(&stdin_json, &env, 10_000).await;
        assert_eq!(outcome.mux_title.as_deref(), Some("agy-launch"));
        assert!(outcome.title_updated);
        assert_eq!(state.title.lock().unwrap().as_deref(), Some("agy-launch"));
        assert_eq!(state.update_calls.load(Ordering::SeqCst), 1);
        let cached = load_conversation_state(state_dir.path(), "conv-start").unwrap();
        assert_eq!(cached.title.as_deref(), Some("agy-launch"));
        assert_eq!(cached.updated_at_ms, 10_000);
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
        let renamed = handle_session_start_at(&stdin_json, &rename_env, 12_000).await;
        assert_eq!(renamed.mux_title.as_deref(), Some("agy-renamed"));
        assert!(renamed.title_updated);
        assert_eq!(state.title.lock().unwrap().as_deref(), Some("agy-renamed"));
        assert_eq!(state.update_calls.load(Ordering::SeqCst), 2);
        let cached_renamed = load_conversation_state(state_dir.path(), "conv-start").unwrap();
        assert_eq!(cached_renamed.title.as_deref(), Some("agy-renamed"));
        assert_eq!(cached_renamed.updated_at_ms, 12_000);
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
            conversation_id: Some("conv-1".to_owned()),
            ..Default::default()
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
            ..Default::default()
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
            ls_address: Some("127.0.0.1:9999".to_owned()),
            csrf_token: Some("tok".to_owned()),
            conversation_id: Some("conv-1".to_owned()),
            ..Default::default()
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

    #[tokio::test]
    async fn session_start_resumed_emits_cached_state_without_leaking_secret_and_syncs_mux_title() {
        let state_dir = tempfile::tempdir().unwrap();
        record_conversation_title(state_dir.path(), "conv-resume", "agy-resumed", 1_000).unwrap();
        record_registration_credentials(
            state_dir.path(),
            "conv-resume",
            "agy-resumed",
            "sec-must-never-appear-in-prose",
            1_500,
        )
        .unwrap();

        let env = AntigravitySessionStartEnv {
            state_dir: Some(state_dir.path().to_path_buf()),
            ..Default::default()
        };
        let stdin_json = json!({
            "conversationId": "conv-resume",
            "hookEventName": "SessionStart"
        })
        .to_string();

        let outcome = handle_session_start_at(&stdin_json, &env, 2_000).await;
        assert_eq!(outcome.mux_title.as_deref(), Some("agy-resumed"));
        assert!(!outcome.title_updated);
        let msg = outcome.hook_output["injectSteps"][0]["systemMessage"]["systemMessage"]
            .as_str()
            .expect("resumed SessionStart must emit injectSteps systemMessage");
        assert!(msg.contains("agy-resumed"), "got: {msg}");
        assert!(
            msg.contains("skip running `agentelegraph session-title`"),
            "resumed cached title should tell the model to skip session-title, got: {msg}"
        );
        assert!(msg.contains("updatedInput"), "got: {msg}");
        assert!(
            !msg.contains("sec-must-never-appear-in-prose"),
            "raw session_secret must never be leaked into visible prose: {msg}"
        );

        // Resumed conversation with no cache file still degrades cleanly to {}.
        let uncached =
            handle_session_start_at(r#"{"conversationId":"conv-unknown"}"#, &env, 2_500).await;
        assert_eq!(
            uncached,
            SessionStartOutcome {
                mux_title: None,
                title_updated: false,
                hook_output: json!({}),
            }
        );
    }

    #[tokio::test]
    async fn session_start_resumed_uncached_queries_get_conversation_persists_cache_and_skips_repeat_rpc()
     {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let get_calls = Arc::new(AtomicUsize::new(0));
        let get_calls_handler = get_calls.clone();
        let app = Router::new().route(
            "/product.v1.ConversationService/GetConversation",
            post(move |Json(body): Json<Value>| {
                let calls = get_calls_handler.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(body["conversationId"], "conv-live-resume");
                    Json(json!({
                        "id": "conv-live-resume",
                        "annotations": { "title": "agy-live-resumed" },
                    }))
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let state_dir = tempfile::tempdir().unwrap();
        let env = AntigravitySessionStartEnv {
            ls_address: Some(addr.to_string()),
            csrf_token: Some("csrf-live".to_owned()),
            state_dir: Some(state_dir.path().to_path_buf()),
            ..Default::default()
        };
        let stdin_json = json!({
            "conversationId": "conv-live-resume",
            "hookEventName": "SessionStart"
        })
        .to_string();

        // 1. Uncached resume queries GetConversation, seeds state cache, syncs mux_title,
        // and confirms title sync so the model skips `agentelegraph session-title`.
        let first = handle_session_start_at(&stdin_json, &env, 3_000).await;
        assert_eq!(first.mux_title.as_deref(), Some("agy-live-resumed"));
        assert!(!first.title_updated);
        assert_eq!(get_calls.load(Ordering::SeqCst), 1);
        let msg = first.hook_output["injectSteps"][0]["systemMessage"]["systemMessage"]
            .as_str()
            .expect("uncached resume with live title must emit injectSteps");
        assert!(msg.contains("agy-live-resumed"), "got: {msg}");
        assert!(
            msg.contains("skip running `agentelegraph session-title`"),
            "got: {msg}"
        );

        let cached = load_conversation_state(state_dir.path(), "conv-live-resume").unwrap();
        assert_eq!(cached.title.as_deref(), Some("agy-live-resumed"));
        assert_eq!(cached.updated_at_ms, 3_000);

        // 2. Subsequent resume uses the seeded cache without another GetConversation round-trip.
        let second = handle_session_start_at(&stdin_json, &env, 4_000).await;
        assert_eq!(second.mux_title.as_deref(), Some("agy-live-resumed"));
        assert!(!second.title_updated);
        assert_eq!(get_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn session_start_resumed_backfills_missing_title_preserving_credentials_and_handles_missing_live_title()
     {
        let app = Router::new().route(
            "/product.v1.ConversationService/GetConversation",
            post(|Json(body): Json<Value>| async move {
                let conv_id = body["conversationId"].as_str().unwrap_or_default();
                let title = if conv_id == "conv-creds-only" {
                    Some("agy-backfilled")
                } else {
                    None
                };
                Json(json!({
                    "id": conv_id,
                    "annotations": { "title": title },
                }))
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let state_dir = tempfile::tempdir().unwrap();
        record_registration_credentials(
            state_dir.path(),
            "conv-creds-only",
            "agy-backfilled",
            "sec-keep-private",
            1_000,
        )
        .unwrap();

        let env = AntigravitySessionStartEnv {
            ls_address: Some(addr.to_string()),
            csrf_token: Some("csrf-live".to_owned()),
            state_dir: Some(state_dir.path().to_path_buf()),
            ..Default::default()
        };

        // 1. Cache has credentials but no title -> GetConversation backfills title while preserving secret.
        let outcome =
            handle_session_start_at(r#"{"conversationId":"conv-creds-only"}"#, &env, 2_000).await;
        assert_eq!(outcome.mux_title.as_deref(), Some("agy-backfilled"));
        assert!(!outcome.title_updated);
        let msg = outcome.hook_output["injectSteps"][0]["systemMessage"]["systemMessage"]
            .as_str()
            .unwrap();
        assert!(
            msg.contains("skip running `agentelegraph session-title`"),
            "got: {msg}"
        );
        assert!(msg.contains("updatedInput"), "got: {msg}");
        assert!(!msg.contains("sec-keep-private"), "secret leaked: {msg}");

        let persisted = load_conversation_state(state_dir.path(), "conv-creds-only").unwrap();
        assert_eq!(persisted.title.as_deref(), Some("agy-backfilled"));
        assert_eq!(
            persisted.session_id.as_ref().map(SessionId::as_str),
            Some("agy-backfilled")
        );
        assert_eq!(
            persisted.session_secret.as_ref().map(SessionSecret::as_str),
            Some("sec-keep-private")
        );

        // 2. Uncached conversation whose live title is unset returns {} cleanly.
        let unset =
            handle_session_start_at(r#"{"conversationId":"conv-no-title"}"#, &env, 3_000).await;
        assert_eq!(
            unset,
            SessionStartOutcome {
                mux_title: None,
                title_updated: false,
                hook_output: json!({}),
            }
        );

        // 3. Cached session_id without a known title keeps the --ensure fallback hint.
        let sid_only_state = AntigravityConversationState {
            conversation_id: super::super::state_cache::ConversationId::parse("conv-sid-only")
                .unwrap(),
            title: None,
            session_id: Some(SessionId::parse("agy-sid-only").unwrap()),
            session_secret: None,
            last_resume_token: None,
            host_runtime: None,
            app_data_dir: None,
            updated_at_ms: 4_000,
        };
        let sid_only_msg = format_resumed_session_start_system_message(&sid_only_state).unwrap();
        let sid_only_text = sid_only_msg["injectSteps"][0]["systemMessage"]["systemMessage"]
            .as_str()
            .unwrap();
        assert!(
            sid_only_text.contains("agentelegraph session-title --ensure"),
            "got: {sid_only_text}"
        );
        assert!(
            !sid_only_text.contains("skip running `agentelegraph session-title`"),
            "got: {sid_only_text}"
        );
    }

    #[tokio::test]
    async fn session_start_records_surface_mapping_for_fresh_and_resumed_sessions() {
        use super::super::state_cache::load_surface_conversation_state;

        let state_dir = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();

        let cmux_11 = SurfaceKey::Cmux("surface:11".to_owned());
        let tmux_22 = SurfaceKey::Tmux("%22".to_owned());

        // Fresh launch with payload cwd and CMUX surface key.
        let fresh_env = AntigravitySessionStartEnv {
            launch_name: Some("agy-tab-1".to_owned()),
            state_dir: Some(state_dir.path().to_path_buf()),
            surface_key: Some(cmux_11.clone()),
            ..Default::default()
        };
        let fresh_stdin = json!({
            "conversationId": "conv-fresh-11",
            "cwd": ws.path().to_string_lossy(),
        })
        .to_string();
        let _ = handle_session_start_at(&fresh_stdin, &fresh_env, 10_000).await;
        let fresh_surface =
            load_surface_conversation_state(state_dir.path(), &cmux_11, ws.path()).unwrap();
        assert_eq!(fresh_surface.conversation_id, "conv-fresh-11");
        assert_eq!(
            fresh_surface.session_id.as_ref().map(SessionId::as_str),
            Some("agy-tab-1")
        );
        assert_eq!(fresh_surface.updated_at_ms, 10_000);

        // Resumed launch (no launch_name) with fallback env.cwd and cached session_id.
        record_registration_credentials(
            state_dir.path(),
            "conv-resumed-22",
            "agy-resumed-22",
            "sec-22",
            11_000,
        )
        .unwrap();
        let resumed_env = AntigravitySessionStartEnv {
            conversation_id: Some("conv-resumed-22".to_owned()),
            state_dir: Some(state_dir.path().to_path_buf()),
            surface_key: Some(tmux_22.clone()),
            cwd: Some(ws.path().to_path_buf()),
            ..Default::default()
        };
        let _ = handle_session_start_at("{}", &resumed_env, 12_000).await;
        let resumed_surface =
            load_surface_conversation_state(state_dir.path(), &tmux_22, ws.path()).unwrap();
        assert_eq!(resumed_surface.conversation_id, "conv-resumed-22");
        assert_eq!(
            resumed_surface.session_id.as_ref().map(SessionId::as_str),
            Some("agy-resumed-22")
        );
        assert_eq!(resumed_surface.updated_at_ms, 12_000);
    }

    #[tokio::test]
    async fn session_start_pre_registers_fresh_resumed_and_degrades_when_broker_down() {
        use std::collections::BTreeMap;

        use crate::broker::BrokerService;
        use crate::config::{FlagOverrides, load_config};
        use crate::protocol::mcp::SendMessageParams;
        use crate::server::build_router;
        use crate::storage::InMemoryStore;

        let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
            .unwrap()
            .config;
        let broker = BrokerService::new(
            Box::new(InMemoryStore::new()),
            config.sessions.clone(),
            config.display.clone(),
        );

        // Register a peer so active_peers is non-empty and we can send an unread message later.
        let peer_reg = broker
            .register(
                RegisterParams {
                    session_id: Some("claude-peer".to_owned()),
                    vendor: "claude-code".to_owned(),
                    workspace: "/work/agentelegraph".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: Some(RegisterMode::Listen),
                    include_recent_messages: None,
                },
                None,
                None,
            )
            .await
            .unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let broker_addr = listener.local_addr().unwrap();
        let app = build_router(broker.clone(), &config);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let state_dir = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let stdin_json = json!({
            "conversationId": "conv-http-1",
            "cwd": ws.path().to_string_lossy(),
            "hookEventName": "SessionStart"
        })
        .to_string();

        // 1. Fresh on-demand launch on agy >= 1.5.29 pre-registers over HTTP, caches secret,
        // injects peers, and includes metadata.user_markdown.
        let fresh_env = AntigravitySessionStartEnv {
            launch_name: Some("agy-pre-1".to_owned()),
            launch_mode: Some(RegisterMode::OnDemand),
            state_dir: Some(state_dir.path().to_path_buf()),
            surface_key: Some(SurfaceKey::Cmux("surface:99".to_owned())),
            broker_base_url: Some(format!("http://{broker_addr}")),
            agy_version: Some("cli-1.5.29".to_owned()),
            ..Default::default()
        };
        let fresh = handle_session_start_at(&stdin_json, &fresh_env, 50_000).await;
        assert_eq!(fresh.mux_title.as_deref(), Some("agy-pre-1"));
        let cached = load_conversation_state(state_dir.path(), "conv-http-1").unwrap();
        assert_eq!(
            cached.session_id.as_ref().map(SessionId::as_str),
            Some("agy-pre-1")
        );
        let secret = cached.session_secret.as_ref().unwrap().as_str().to_owned();
        assert!(!secret.is_empty());

        let msg = fresh.hook_output["injectSteps"][0]["systemMessage"]["systemMessage"]
            .as_str()
            .unwrap();
        assert!(msg.contains("agy-pre-1"), "got: {msg}");
        assert!(msg.contains("mode: on-demand"), "got: {msg}");
        assert!(msg.contains("unread_count: 0"), "got: {msg}");
        assert!(
            msg.contains("claude-peer (claude-code, listen)"),
            "got: {msg}"
        );
        assert!(
            msg.contains("Skip calling `register` completely"),
            "got: {msg}"
        );
        assert!(!msg.contains(&secret), "secret leaked into prose: {msg}");
        let user_md =
            fresh.hook_output["injectSteps"][0]["systemMessage"]["metadata"]["user_markdown"]
                .as_str()
                .unwrap();
        assert!(user_md.contains("agy-pre-1"), "got: {user_md}");
        assert!(
            !user_md.contains(&secret),
            "secret leaked into user_markdown"
        );

        // Send a message to agy-pre-1 so unread_count becomes 1 on resumed reconnect.
        broker
            .send_message(
                SendMessageParams {
                    from_session: Some("claude-peer".to_owned()),
                    to_session: Some("agy-pre-1".to_owned()),
                    body: "hello resumed peer".to_owned(),
                    session_secret: Some(peer_reg.session_secret),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();

        // 2. Resumed listen launch reuses cached session_secret, refreshes without 409, and
        // reports unread_count: 1 plus wait_for_message(timeout_seconds: -1) guidance.
        let resumed_env = AntigravitySessionStartEnv {
            launch_name: None,
            launch_mode: Some(RegisterMode::Listen),
            state_dir: Some(state_dir.path().to_path_buf()),
            broker_base_url: Some(format!("http://{broker_addr}")),
            ..Default::default()
        };
        let resumed = handle_session_start_at(&stdin_json, &resumed_env, 51_000).await;
        assert_eq!(resumed.mux_title.as_deref(), Some("agy-pre-1"));
        let resumed_msg = resumed.hook_output["injectSteps"][0]["systemMessage"]["systemMessage"]
            .as_str()
            .unwrap();
        assert!(resumed_msg.contains("mode: listen"), "got: {resumed_msg}");
        assert!(
            resumed_msg.contains("unread_count: 1"),
            "got: {resumed_msg}"
        );
        assert!(
            resumed_msg.contains("wait_for_message(timeout_seconds: -1)"),
            "got: {resumed_msg}"
        );
        assert!(
            !resumed_msg.contains(&secret),
            "secret leaked on resumed pre-register: {resumed_msg}"
        );

        // 2b. Pre-1.5.29 fresh listen launch omits metadata.user_markdown (preventing protobuf
        // panics), directs parallel session-title + wait_for_message, and deduplicates Turn 1.
        let legacy_stdin = json!({
            "conversationId": "conv-legacy-1",
            "cwd": ws.path().to_string_lossy(),
            "hookEventName": "SessionStart",
            "lastUserInput": "/agentelegraph-e2e:agentelegraph register as \"agy-legacy\""
        })
        .to_string();
        let legacy_env = AntigravitySessionStartEnv {
            launch_name: Some("agy-legacy".to_owned()),
            launch_mode: Some(RegisterMode::Listen),
            state_dir: Some(state_dir.path().to_path_buf()),
            broker_base_url: Some(format!("http://{broker_addr}")),
            agy_version: Some("cli-1.5.26".to_owned()),
            ..Default::default()
        };
        let legacy = handle_session_start_at(&legacy_stdin, &legacy_env, 51_500).await;
        let legacy_step = &legacy.hook_output["injectSteps"][0]["systemMessage"];
        assert!(
            legacy_step.get("metadata").is_none(),
            "agy < 1.5.29 must never emit metadata.user_markdown: {legacy_step}"
        );
        let legacy_msg = legacy_step["systemMessage"].as_str().unwrap();
        assert!(legacy_msg.contains("agy-legacy"), "got: {legacy_msg}");
        assert!(
            legacy_msg.contains("session-title --set \"agy-legacy\""),
            "got: {legacy_msg}"
        );
        assert!(
            legacy_msg.contains("wait_for_message(timeout_seconds: -1)"),
            "got: {legacy_msg}"
        );
        assert!(
            legacy_msg.contains("Display this registration status verbatim"),
            "got: {legacy_msg}"
        );
        // Duplicate SessionStart for the same Turn 1 prompt returns {} (and PreInvocation also skips).
        let legacy_dup = handle_session_start_at(&legacy_stdin, &legacy_env, 51_600).await;
        assert_eq!(legacy_dup.hook_output, json!({}));

        // 3. Broker down degrades cleanly to {} (or cached resumed injectSteps) without failing.
        server.abort();
        let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_addr = closed_listener.local_addr().unwrap();
        drop(closed_listener);

        let down_env = AntigravitySessionStartEnv {
            launch_name: Some("agy-down".to_owned()),
            launch_mode: Some(RegisterMode::OnDemand),
            broker_base_url: Some(format!("http://{closed_addr}")),
            ..Default::default()
        };
        let down = handle_session_start_at(&stdin_json, &down_env, 52_000).await;
        assert_eq!(down.mux_title.as_deref(), Some("agy-down"));
        assert!(!down.title_updated);
        assert_eq!(down.hook_output, json!({}));
    }

    #[test]
    fn plan_session_start_classifies_modes_and_title_plans_purely() {
        let payload = AntigravitySessionStartPayload {
            conversation_id: Some("conv-plan-1".to_owned()),
            cwd: Some("/work/repo".to_owned()),
            ..Default::default()
        };
        let base_env = AntigravitySessionStartEnv {
            ls_address: Some("127.0.0.1:4321".to_owned()),
            csrf_token: Some("tok-plan".to_owned()),
            broker_base_url: Some("http://127.0.0.1:7337".to_owned()),
            ..Default::default()
        };

        // 1. Named launch plans SyncLaunchTitle.
        let named_env = AntigravitySessionStartEnv {
            launch_name: Some("agy-alpha".to_owned()),
            ..base_env.clone()
        };
        let named_plan = plan_session_start(&payload, &named_env, None);
        assert_eq!(
            named_plan.mode,
            SessionStartMode::NamedLaunch {
                launch_name: "agy-alpha".to_owned()
            }
        );
        assert!(matches!(
            named_plan.title_plan,
            SessionStartTitlePlan::SyncLaunchTitle { ref target, .. } if target == "agy-alpha"
        ));

        // 2. Resumed launch with cached title skips ConversationService lookup.
        let cached_with_title = AntigravityConversationState {
            conversation_id: super::super::state_cache::ConversationId::parse("conv-plan-1")
                .unwrap(),
            title: Some("agy-resumed".to_owned()),
            session_id: Some(SessionId::parse("agy-resumed").unwrap()),
            session_secret: None,
            last_resume_token: None,
            host_runtime: None,
            app_data_dir: None,
            updated_at_ms: 1_000,
        };
        let cached_plan = plan_session_start(&payload, &base_env, Some(&cached_with_title));
        assert_eq!(
            cached_plan.mode,
            SessionStartMode::ResumedWithCachedTitle {
                title: "agy-resumed".to_owned()
            }
        );
        assert_eq!(cached_plan.title_plan, SessionStartTitlePlan::Skip);

        // 3. Resumed launch without cached title plans FetchLiveTitle when LS env exists.
        let uncached_plan = plan_session_start(&payload, &base_env, None);
        assert_eq!(
            uncached_plan.mode,
            SessionStartMode::ResumedWithoutCachedTitle
        );
        assert!(matches!(
            uncached_plan.title_plan,
            SessionStartTitlePlan::FetchLiveTitle(_)
        ));
    }
}
