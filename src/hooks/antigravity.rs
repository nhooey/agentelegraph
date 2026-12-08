//! Antigravity `SessionStart`, `PreInvocation`, `PreToolUse`, and `PostToolUse` hooks for `agentelegraph`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::hooks::timing::{RegisterTimingRecord, parse_register_prompt, record_register_timing};
use crate::hooks::{
    HookDecision, HookError, is_register_tool_name, is_wait_for_message_tool_name,
    validate_session_name_parity,
};
use crate::launch::ENV_LAUNCH_NAME;
use crate::util::now_unix_ms;
use crate::util::xdg::{app_state_dir, non_empty_trimmed, sanitize_filename_component};

const CONVERSATION_SERVICE_TIMEOUT: Duration = Duration::from_secs(5);
const ANTIGRAVITY_RENAME_HINT: &str =
    "run `agentelegraph session-title --ensure` or `/rename <name>`";

static STATE_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Resolves `$XDG_STATE_HOME/agentelegraph/antigravity`
/// (falling back to `$HOME/.local/state/agentelegraph/antigravity`).
pub fn default_state_dir() -> Option<PathBuf> {
    app_state_dir().map(|dir| dir.join("antigravity"))
}

/// Per-conversation local state persisted under
/// `$XDG_STATE_HOME/agentelegraph/antigravity/<conversation_id>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AntigravityConversationState {
    pub conversation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_secret: Option<String>,
    pub updated_at_ms: i64,
}

/// Partial update merged into an existing [`AntigravityConversationState`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConversationStateUpdate<'a> {
    pub title: Option<&'a str>,
    pub session_id: Option<&'a str>,
    pub session_secret: Option<&'a str>,
}

/// Resolves the sanitized per-conversation state file path under `state_dir`.
pub fn conversation_state_path(state_dir: &Path, conversation_id: &str) -> Option<PathBuf> {
    sanitize_filename_component(conversation_id).map(|stem| state_dir.join(format!("{stem}.json")))
}

/// Pure read-modify-write merge of a partial [`ConversationStateUpdate`] into an
/// optional existing [`AntigravityConversationState`].
pub fn merge_conversation_state(
    existing: Option<AntigravityConversationState>,
    conversation_id: &str,
    update: ConversationStateUpdate<'_>,
    now_ms: i64,
) -> Option<AntigravityConversationState> {
    let conv_id = non_empty_trimmed(Some(conversation_id))?;
    let title = non_empty_trimmed(update.title)
        .map(ToOwned::to_owned)
        .or_else(|| existing.as_ref().and_then(|s| s.title.clone()));
    let session_id = non_empty_trimmed(update.session_id)
        .map(ToOwned::to_owned)
        .or_else(|| existing.as_ref().and_then(|s| s.session_id.clone()));
    let session_secret = non_empty_trimmed(update.session_secret)
        .map(ToOwned::to_owned)
        .or_else(|| existing.as_ref().and_then(|s| s.session_secret.clone()));

    Some(AntigravityConversationState {
        conversation_id: conv_id.to_owned(),
        title,
        session_id,
        session_secret,
        updated_at_ms: now_ms,
    })
}

/// Loads the cached [`AntigravityConversationState`] for `conversation_id`, if present and valid.
pub fn load_conversation_state(
    state_dir: &Path,
    conversation_id: &str,
) -> Option<AntigravityConversationState> {
    let path = conversation_state_path(state_dir, conversation_id)?;
    let contents = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<AntigravityConversationState>(&contents).ok()
}

/// Atomically merges `update` into `$XDG_STATE_HOME/agentelegraph/antigravity/<conversation_id>.json`
/// with owner-only (`0o600`) file permissions inside a `0o700` directory.
pub fn update_conversation_state(
    state_dir: &Path,
    conversation_id: &str,
    update: ConversationStateUpdate<'_>,
    now_ms: i64,
) -> Result<Option<AntigravityConversationState>, std::io::Error> {
    let Some(path) = conversation_state_path(state_dir, conversation_id) else {
        return Ok(None);
    };
    let existing = load_conversation_state(state_dir, conversation_id);
    let Some(merged) = merge_conversation_state(existing, conversation_id, update, now_ms) else {
        return Ok(None);
    };
    std::fs::create_dir_all(state_dir)?;
    restrict_dir_permissions(state_dir)?;
    let payload = serde_json::to_string_pretty(&merged)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    write_owner_only_atomic(state_dir, &path, payload.as_bytes())?;
    Ok(Some(merged))
}

/// Persists a resolved conversation `title` into the per-conversation state cache while
/// preserving any cached `session_id` and `session_secret`.
pub fn record_conversation_title(
    state_dir: &Path,
    conversation_id: &str,
    title: &str,
    now_ms: i64,
) -> Result<Option<AntigravityConversationState>, std::io::Error> {
    let Some(clean_title) = non_empty_trimmed(Some(title)) else {
        return Ok(None);
    };
    update_conversation_state(
        state_dir,
        conversation_id,
        ConversationStateUpdate {
            title: Some(clean_title),
            session_id: None,
            session_secret: None,
        },
        now_ms,
    )
}

/// Persists `session_id` and `session_secret` from a `register` response into the
/// per-conversation state cache while preserving any cached `title`.
pub fn record_registration_credentials(
    state_dir: &Path,
    conversation_id: &str,
    session_id: &str,
    session_secret: &str,
    now_ms: i64,
) -> Result<Option<AntigravityConversationState>, std::io::Error> {
    let (Some(clean_sid), Some(clean_secret)) = (
        non_empty_trimmed(Some(session_id)),
        non_empty_trimmed(Some(session_secret)),
    ) else {
        return Ok(None);
    };
    update_conversation_state(
        state_dir,
        conversation_id,
        ConversationStateUpdate {
            title: None,
            session_id: Some(clean_sid),
            session_secret: Some(clean_secret),
        },
        now_ms,
    )
}

#[cfg(unix)]
fn restrict_dir_permissions(dir: &Path) -> Result<(), std::io::Error> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn restrict_dir_permissions(_dir: &Path) -> Result<(), std::io::Error> {
    Ok(())
}

#[cfg(unix)]
fn write_owner_only_atomic(
    state_dir: &Path,
    final_path: &Path,
    bytes: &[u8],
) -> Result<(), std::io::Error> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let stem = final_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("state");
    let seq = STATE_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = state_dir.join(format!(".{stem}.{}.{seq}.tmp", std::process::id()));

    let write_res = (|| -> Result<(), std::io::Error> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o600))?;
        std::fs::rename(&tmp_path, final_path)?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    write_res
}

#[cfg(not(unix))]
fn write_owner_only_atomic(
    state_dir: &Path,
    final_path: &Path,
    bytes: &[u8],
) -> Result<(), std::io::Error> {
    let stem = final_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("state");
    let seq = STATE_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = state_dir.join(format!(".{stem}.{}.{seq}.tmp", std::process::id()));
    let write_res =
        std::fs::write(&tmp_path, bytes).and_then(|()| std::fs::rename(&tmp_path, final_path));
    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    write_res
}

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
struct AntigravityToolCall {
    #[serde(default)]
    name: String,
    #[serde(default)]
    args: Value,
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
    pub state_dir: Option<PathBuf>,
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
            state_dir: None,
        }
    }

    /// Reads `AGENTELEGRAPH_LAUNCH_NAME`, `ANTIGRAVITY_*`, and the XDG state directory
    /// from the process environment.
    pub fn from_env() -> Self {
        Self {
            state_dir: default_state_dir(),
            ..Self::from_lookup(|key| std::env::var(key).ok())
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
/// (`AGENTELEGRAPH_LAUNCH_NAME` unset) from cached local conversation state.
///
/// Never exposes the raw `session_secret` value in visible prose; reports only whether a
/// cached secret exists and how `PreToolUse` `updatedInput` (and its fallback while upstream
/// `agy` does not yet apply `updatedInput`) handles reconnects.
pub fn format_resumed_session_start_system_message(
    state: &AntigravityConversationState,
) -> Option<Value> {
    let title = non_empty_trimmed(state.title.as_deref());
    let session_id = non_empty_trimmed(state.session_id.as_deref());
    let expected = title.or(session_id)?;
    let has_secret = non_empty_trimmed(state.session_secret.as_deref()).is_some();

    let identity_summary = match (title, session_id) {
        (Some(t), Some(sid)) if t == sid => {
            format!("cached conversation title and registered broker `session_id` are {t:?}")
        }
        (Some(t), Some(sid)) => format!(
            "cached conversation title is {t:?} and last registered broker `session_id` is {sid:?}"
        ),
        (Some(t), None) => format!("cached conversation title is {t:?}"),
        (None, Some(sid)) => format!("last registered broker `session_id` is {sid:?}"),
        (None, None) => return None,
    };

    let secret_note = if has_secret {
        " A cached `session_secret` is stored locally and injected automatically by `PreToolUse` `updatedInput` when supported by `agy`; if upstream `agy` does not yet apply `updatedInput` and `register` rejects a live duplicate, pass your retained `session_secret` or wait for TTL expiry."
    } else {
        ""
    };

    let message = format!(
        "Resumed Antigravity session: {identity_summary}.{secret_note} Pass `session_id: {expected:?}` when calling `register` (or run `agentelegraph session-title --ensure` if you need to verify the live title)."
    );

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

/// Handles an Antigravity `SessionStart` hook payload at a caller-supplied timestamp `now_ms`.
///
/// - When `AGENTELEGRAPH_LAUNCH_NAME` is absent or blank (e.g. resumed `agy --continue` sessions),
///   checks the per-conversation state cache; if cached state exists, syncs `mux_title` and emits
///   a concise `injectSteps` `systemMessage` without leaking raw `session_secret` values.
/// - When `AGENTELEGRAPH_LAUNCH_NAME` is set, returns `mux_title = Some(name)` so the CLI
///   shell immediately syncs the multiplexer tab title before Turn 1.
/// - When `ANTIGRAVITY_LS_ADDRESS`, `ANTIGRAVITY_CSRF_TOKEN`, and a conversation ID (stdin
///   `conversationId`, falling back to `ANTIGRAVITY_CONVERSATION_ID`) are all present, queries
///   `GetConversation`, calls `UpdateConversation` when needed, persists the confirmed title into
///   the per-conversation state cache, and emits an `injectSteps` `systemMessage` telling the
///   model to skip `agentelegraph session-title`.
/// - Never fails or blocks startup; missing env vars or HTTP failures degrade cleanly to `{}`.
pub async fn handle_session_start_at(
    raw_json: &str,
    env: &AntigravitySessionStartEnv,
    now_ms: i64,
) -> SessionStartOutcome {
    let payload =
        serde_json::from_str::<AntigravitySessionStartPayload>(raw_json).unwrap_or_default();

    let Some(launch_name) = non_empty_trimmed(env.launch_name.as_deref()) else {
        let cached = env
            .state_dir
            .as_deref()
            .zip(env.resolve_conversation_id(payload.conversation_id.as_deref()))
            .and_then(|(dir, conv_id)| load_conversation_state(dir, conv_id));
        if let Some(state) = cached
            && let Some(hook_output) = format_resumed_session_start_system_message(&state)
        {
            let mux_title = non_empty_trimmed(state.title.as_deref())
                .or_else(|| non_empty_trimmed(state.session_id.as_deref()))
                .map(ToOwned::to_owned);
            return SessionStartOutcome {
                mux_title,
                title_updated: false,
                hook_output,
            };
        }
        return SessionStartOutcome {
            mux_title: None,
            title_updated: false,
            hook_output: json!({}),
        };
    };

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

    if let Some(state_dir) = env.state_dir.as_deref() {
        let _ =
            record_conversation_title(state_dir, &conv_env.conversation_id, launch_name, now_ms);
    }

    SessionStartOutcome {
        mux_title: Some(launch_name.to_owned()),
        title_updated,
        hook_output: format_session_start_system_message(launch_name),
    }
}

/// Handles an Antigravity `SessionStart` hook payload using the current wall-clock timestamp.
pub async fn handle_session_start(
    raw_json: &str,
    env: &AntigravitySessionStartEnv,
) -> SessionStartOutcome {
    handle_session_start_at(raw_json, env, now_unix_ms()).await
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

fn is_broker_server_name(server: &str) -> bool {
    server.contains("agentelegraph") || server == "broker" || server.ends_with("_broker")
}

#[derive(Debug, Deserialize)]
struct AntigravityPostToolUsePayload {
    #[serde(default, rename = "conversationId", alias = "conversation_id")]
    conversation_id: Option<String>,
    #[serde(default, rename = "toolCall")]
    tool_call: Option<AntigravityToolCall>,
    #[serde(default)]
    tool_name: String,
    #[serde(default, rename = "toolResponse", alias = "tool_response")]
    tool_response: Value,
    #[serde(default)]
    result: Value,
    #[serde(default, rename = "toolResult")]
    tool_result: Value,
}

/// Outcome of evaluating an Antigravity `PostToolUse` payload for `register`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityPostRegisterOutcome {
    pub registered_session_id: String,
    pub cached: bool,
    pub hook_output: Value,
}

/// Evaluates an Antigravity `PostToolUse` payload for `register` at timestamp `now_ms`,
/// extracting `session.session_id` and `session_secret` and persisting them under
/// `conversationId` (falling back to `fallback_conversation_id`).
pub fn evaluate_post_register_with_state(
    raw_json: &str,
    state_dir: Option<&Path>,
    fallback_conversation_id: Option<&str>,
    now_ms: i64,
) -> Option<AntigravityPostRegisterOutcome> {
    let payload: AntigravityPostToolUsePayload = serde_json::from_str(raw_json).ok()?;
    if !is_post_register_tool(&payload) {
        return None;
    }

    let response_value = if !payload.tool_response.is_null() {
        &payload.tool_response
    } else if !payload.result.is_null() {
        &payload.result
    } else {
        &payload.tool_result
    };

    let envelope = unwrap_register_response_json(response_value, 0)?;
    let registered_id = envelope
        .get("session")
        .and_then(|s| s.get("session_id"))
        .and_then(Value::as_str)
        .and_then(|s| non_empty_trimmed(Some(s)))?;
    let session_secret = envelope
        .get("session_secret")
        .and_then(Value::as_str)
        .and_then(|s| non_empty_trimmed(Some(s)))?;

    let conv_id = non_empty_trimmed(payload.conversation_id.as_deref())
        .or_else(|| non_empty_trimmed(fallback_conversation_id));

    let cached = match (state_dir, conv_id) {
        (Some(dir), Some(cid)) => {
            record_registration_credentials(dir, cid, registered_id, session_secret, now_ms)
                .ok()
                .flatten()
                .is_some()
        }
        _ => false,
    };

    Some(AntigravityPostRegisterOutcome {
        registered_session_id: registered_id.to_owned(),
        cached,
        hook_output: json!({}),
    })
}

/// Evaluates an Antigravity `PostToolUse` payload for `register` using the current timestamp.
pub fn evaluate_post_register(
    raw_json: &str,
    state_dir: Option<&Path>,
    fallback_conversation_id: Option<&str>,
) -> Option<AntigravityPostRegisterOutcome> {
    evaluate_post_register_with_state(raw_json, state_dir, fallback_conversation_id, now_unix_ms())
}

fn is_post_register_tool(payload: &AntigravityPostToolUsePayload) -> bool {
    if let Some(tc) = &payload.tool_call {
        if tc.name == "call_mcp_tool" {
            let server = tc
                .args
                .get("ServerName")
                .and_then(Value::as_str)
                .unwrap_or("");
            let tool = tc
                .args
                .get("ToolName")
                .and_then(Value::as_str)
                .unwrap_or("");
            return is_broker_server_name(server) && tool == "register";
        }
        return is_register_tool_name(&tc.name);
    }
    payload.tool_name.is_empty() || is_register_tool_name(&payload.tool_name)
}

fn unwrap_register_response_json(value: &Value, depth: u8) -> Option<Value> {
    if depth > 4 {
        return None;
    }
    match value {
        Value::Object(map) => {
            if map.contains_key("session_secret") && map.contains_key("session") {
                return Some(value.clone());
            }
            if let Some(Value::Array(blocks)) = map.get("content")
                && let Some(found) = extract_register_from_blocks(blocks, depth + 1)
            {
                return Some(found);
            }
            for key in ["result", "output", "response", "text"] {
                if let Some(inner) = map.get(key)
                    && let Some(found) = unwrap_register_response_json(inner, depth + 1)
                {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(blocks) => extract_register_from_blocks(blocks, depth + 1),
        Value::String(raw) => {
            let parsed = serde_json::from_str::<Value>(raw).ok()?;
            unwrap_register_response_json(&parsed, depth + 1)
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => None,
    }
}

fn extract_register_from_blocks(blocks: &[Value], depth: u8) -> Option<Value> {
    blocks.iter().find_map(|block| {
        let text = block.get("text").and_then(Value::as_str)?;
        let parsed = serde_json::from_str::<Value>(text).ok()?;
        unwrap_register_response_json(&parsed, depth)
    })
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

        let state_dir = tempfile::tempdir().unwrap();
        let env = AntigravitySessionStartEnv {
            launch_name: Some("agy-launch".to_owned()),
            ls_address: Some(addr.to_string()),
            csrf_token: Some("test-token".to_owned()),
            conversation_id: None,
            state_dir: Some(state_dir.path().to_path_buf()),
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
            ls_address: None,
            csrf_token: None,
            conversation_id: Some("conv-1".to_owned()),
            state_dir: None,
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
            state_dir: None,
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
            state_dir: None,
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

    #[test]
    fn conversation_state_atomic_write_permissions_and_merge() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("antigravity");

        // 1. Initial title write creates 0o700 dir and 0o600 file atomically.
        let first = record_conversation_title(&state_dir, "conv-abc-123", "agy-main", 1_000)
            .unwrap()
            .unwrap();
        assert_eq!(
            first,
            AntigravityConversationState {
                conversation_id: "conv-abc-123".to_owned(),
                title: Some("agy-main".to_owned()),
                session_id: None,
                session_secret: None,
                updated_at_ms: 1_000,
            }
        );

        // 2. Credential update preserves cached title.
        let second = record_registration_credentials(
            &state_dir,
            "conv-abc-123",
            "agy-main",
            "sec-top-secret",
            2_000,
        )
        .unwrap()
        .unwrap();
        assert_eq!(second.title.as_deref(), Some("agy-main"));
        assert_eq!(second.session_id.as_deref(), Some("agy-main"));
        assert_eq!(second.session_secret.as_deref(), Some("sec-top-secret"));
        assert_eq!(second.updated_at_ms, 2_000);

        // 3. Subsequent title rename preserves cached session_id and session_secret.
        let third = record_conversation_title(&state_dir, "conv-abc-123", "agy-renamed", 3_000)
            .unwrap()
            .unwrap();
        assert_eq!(third.title.as_deref(), Some("agy-renamed"));
        assert_eq!(third.session_id.as_deref(), Some("agy-main"));
        assert_eq!(third.session_secret.as_deref(), Some("sec-top-secret"));
        assert_eq!(third.updated_at_ms, 3_000);

        // No temporary files remain after atomic rename.
        let entries: Vec<String> = std::fs::read_dir(&state_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["conv-abc-123.json".to_owned()]);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = std::fs::metadata(&state_dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
            let file_mode = std::fs::metadata(state_dir.join("conv-abc-123.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(file_mode, 0o600);
        }

        // Unsafe characters in conversation_id are sanitized into a single filename inside state_dir.
        let sanitized_path = conversation_state_path(&state_dir, "../conv/1:2").unwrap();
        assert_eq!(sanitized_path.parent(), Some(state_dir.as_path()));
        assert_eq!(
            sanitized_path.file_name().and_then(|n| n.to_str()),
            Some("___conv_1_2.json")
        );
    }

    #[test]
    fn antigravity_post_register_caches_credentials_and_preserves_title() {
        let state_dir = tempfile::tempdir().unwrap();
        record_conversation_title(state_dir.path(), "conv-post", "agy-worker", 1_000).unwrap();

        // call_mcp_tool envelope with content-block JSON string.
        let post_payload = json!({
            "conversationId": "conv-post",
            "toolCall": {
                "name": "call_mcp_tool",
                "args": {
                    "ServerName": "agentelegraph_broker",
                    "ToolName": "register",
                    "Arguments": { "session_id": "agy-worker" }
                }
            },
            "toolResponse": {
                "content": [{
                    "type": "text",
                    "text": json!({
                        "session": { "session_id": "agy-worker" },
                        "session_secret": "sec-post-123",
                        "mode": "listen"
                    }).to_string()
                }]
            }
        })
        .to_string();

        let outcome =
            evaluate_post_register_with_state(&post_payload, Some(state_dir.path()), None, 2_000)
                .unwrap();
        assert_eq!(outcome.registered_session_id, "agy-worker");
        assert!(outcome.cached);
        assert_eq!(outcome.hook_output, json!({}));

        let cached = load_conversation_state(state_dir.path(), "conv-post").unwrap();
        assert_eq!(cached.title.as_deref(), Some("agy-worker"));
        assert_eq!(cached.session_id.as_deref(), Some("agy-worker"));
        assert_eq!(cached.session_secret.as_deref(), Some("sec-post-123"));
        assert_eq!(cached.updated_at_ms, 2_000);

        // Falls back to ANTIGRAVITY_CONVERSATION_ID when stdin omits conversationId.
        let fallback_payload = json!({
            "tool_name": "mcp_agentelegraph_broker_register",
            "tool_response": {
                "session": { "session_id": "agy-fallback" },
                "session_secret": "sec-fallback-456"
            }
        })
        .to_string();
        let fallback_out = evaluate_post_register_with_state(
            &fallback_payload,
            Some(state_dir.path()),
            Some("conv-env-fallback"),
            3_000,
        )
        .unwrap();
        assert_eq!(fallback_out.registered_session_id, "agy-fallback");
        assert!(fallback_out.cached);
        let cached_fallback =
            load_conversation_state(state_dir.path(), "conv-env-fallback").unwrap();
        assert_eq!(
            cached_fallback.session_secret.as_deref(),
            Some("sec-fallback-456")
        );

        // Non-register tools are ignored cleanly.
        let other_payload = json!({
            "conversationId": "conv-post",
            "toolCall": {
                "name": "call_mcp_tool",
                "args": {
                    "ServerName": "agentelegraph_broker",
                    "ToolName": "list_sessions",
                    "Arguments": {}
                }
            },
            "toolResponse": {
                "session": { "session_id": "ignored" },
                "session_secret": "ignored"
            }
        })
        .to_string();
        assert_eq!(
            evaluate_post_register_with_state(&other_payload, Some(state_dir.path()), None, 4_000),
            None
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
            launch_name: None,
            ls_address: None,
            csrf_token: None,
            conversation_id: None,
            state_dir: Some(state_dir.path().to_path_buf()),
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
}
