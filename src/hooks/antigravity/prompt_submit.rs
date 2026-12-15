//! Antigravity `PreInvocation` prompt-submit hook handler.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::config::{FlagOverrides, load_from_environment};
use crate::core::RegisterMode;
use crate::hooks::timing::{
    RegisterTimingRecord, default_register_timing_dir, parse_register_prompt,
    record_register_timing,
};
use crate::launch::{ENV_LAUNCH_MODE, default_session_name};
use crate::protocol::http::RegisterResponse;
use crate::util::now_unix_ms;
use crate::util::xdg::non_empty_trimmed;

use super::client::{
    ConversationServiceEnv, conversation_service_client, get_conversation_title,
    update_conversation_title,
};
use super::post_invocation::{format_user_markdown_inject_steps, format_user_markdown_step};
use super::session_start::{
    attempt_http_pre_register, default_broker_base_url, format_pre_registered_inject_steps,
    format_session_start_system_message, resolve_registration_markdown,
};
use super::state_cache::{
    default_state_dir, drain_display_cards, is_duplicate_pre_invocation_and_record,
    load_conversation_state, record_conversation_title, record_registration_credentials,
    record_surface_conversation_state, resolve_surface_key_with,
};

/// Minimum `agy` CLI version known to handle `PreInvocation` `terminationBehavior: "terminate"`
/// paired with `systemMessage.metadata.user_markdown` without protobuf scrubbing panics.
pub const MIN_SAFE_TERMINATE_AGY_VERSION: (u64, u64, u64) = (1, 5, 29);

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
    #[serde(default, rename = "invocationNum", alias = "invocation_num")]
    pub invocation_num: Option<u64>,
}

/// Environment inputs read by the Antigravity `PreInvocation` hook (injectable for hermetic tests).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AntigravityPromptSubmitEnv {
    pub launch_mode: Option<RegisterMode>,
    pub ls_address: Option<String>,
    pub csrf_token: Option<String>,
    pub conversation_id: Option<String>,
    pub state_dir: Option<PathBuf>,
    pub timing_dir: Option<PathBuf>,
    pub surface_key: Option<String>,
    pub cwd: Option<PathBuf>,
    pub broker_base_url: Option<String>,
    pub allow_terminate: bool,
    pub agy_version: Option<String>,
}

impl AntigravityPromptSubmitEnv {
    /// Reads `AGENTELEGRAPH_LAUNCH_MODE`, `ANTIGRAVITY_*`, and multiplexer surface variables
    /// via an injectable lookup.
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
        Self {
            launch_mode,
            ls_address: clean("ANTIGRAVITY_LS_ADDRESS"),
            csrf_token: clean("ANTIGRAVITY_CSRF_TOKEN"),
            conversation_id: clean("ANTIGRAVITY_CONVERSATION_ID"),
            state_dir: None,
            timing_dir: None,
            surface_key,
            cwd: None,
            broker_base_url: None,
            allow_terminate: false,
            agy_version: None,
        }
    }

    /// Reads runtime environment variables, XDG directories, effective configuration, and
    /// (only when `hooks.antigravity_pre_invocation_terminate` is enabled) the installed `agy`
    /// CLI version.
    pub fn from_env() -> Self {
        let effective = load_from_environment(None, &FlagOverrides::default()).ok();
        let allow_terminate = effective
            .as_ref()
            .is_some_and(|e| e.config.hooks.antigravity_pre_invocation_terminate);
        let broker_base_url = effective
            .as_ref()
            .and_then(|e| e.config.bind_addr().ok())
            .map(|addr| format!("http://{addr}"))
            .or_else(default_broker_base_url);
        let agy_version = if allow_terminate {
            detect_installed_agy_version()
        } else {
            None
        };
        Self {
            state_dir: default_state_dir(),
            timing_dir: default_register_timing_dir(),
            cwd: std::env::current_dir().ok(),
            broker_base_url,
            allow_terminate,
            agy_version,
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

/// Parses a `MAJOR.MINOR.PATCH` semver triple from an `agy --version` output string.
#[must_use]
pub fn parse_semver_triple(raw: &str) -> Option<(u64, u64, u64)> {
    for token in raw.split_whitespace() {
        let candidate = token.trim_start_matches('v').trim_start_matches('V');
        let core = candidate
            .split(['-', '+'])
            .next()
            .unwrap_or_default()
            .trim_end_matches(|c: char| !c.is_ascii_digit());
        let mut parts = core.split('.');
        let (Some(major), Some(minor), Some(patch), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if let (Ok(maj), Ok(min), Ok(pat)) = (
            major.parse::<u64>(),
            minor.parse::<u64>(),
            patch.parse::<u64>(),
        ) {
            return Some((maj, min, pat));
        }
    }
    None
}

/// Returns `true` when `agy_version` is parseable and `>= 1.5.29` (safe to combine
/// `terminationBehavior: "terminate"` with `systemMessage.metadata.user_markdown`).
#[must_use]
pub fn is_pre_invocation_terminate_safe(agy_version: Option<&str>) -> bool {
    agy_version
        .and_then(parse_semver_triple)
        .is_some_and(|version| version >= MIN_SAFE_TERMINATE_AGY_VERSION)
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

fn detect_installed_agy_version() -> Option<String> {
    let output = std::process::Command::new("agy")
        .arg("--version")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let trimmed = stdout.trim();
    if !trimmed.is_empty() {
        return Some(trimmed.to_owned());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let err_trimmed = stderr.trim();
    (!err_trimmed.is_empty()).then(|| err_trimmed.to_owned())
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

fn prepend_pending_display_step(mut hook_output: Value, pending_cards: Option<&str>) -> Value {
    let Some(cards) = pending_cards.filter(|s| !s.trim().is_empty()) else {
        return hook_output;
    };
    let step = format_user_markdown_step(cards);
    if let Some(steps) = hook_output
        .as_object_mut()
        .and_then(|obj| obj.get_mut("injectSteps"))
        .and_then(Value::as_array_mut)
    {
        steps.insert(0, step);
        hook_output
    } else {
        format_user_markdown_inject_steps(cards)
    }
}

/// Handles an Antigravity `PreInvocation` hook payload asynchronously at timestamp `now_ms`.
///
/// - Fast-exits with `{}` whenever `invocationNum > 0`.
/// - On `invocationNum == 0`, atomically drains any pending Markdown display cards queued for
///   this conversation (for example from a completed background `wait_for_message` via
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
    let pending_cards = env
        .state_dir
        .as_deref()
        .zip(conv_id)
        .and_then(|(dir, cid)| drain_display_cards(dir, cid));

    let Some(prompt) = payload
        .last_user_input
        .as_deref()
        .or(payload.prompt.as_deref())
    else {
        return PromptSubmitOutcome {
            hook_output: prepend_pending_display_step(json!({}), pending_cards.as_deref()),
            ..PromptSubmitOutcome::noop()
        };
    };
    let Some(matched) = parse_register_prompt(prompt) else {
        return PromptSubmitOutcome {
            hook_output: prepend_pending_display_step(json!({}), pending_cards.as_deref()),
            ..PromptSubmitOutcome::noop()
        };
    };

    if let (Some(state_dir), Some(cid)) = (env.state_dir.as_deref(), conv_id)
        && is_duplicate_pre_invocation_and_record(state_dir, cid, prompt, now_ms)
    {
        return PromptSubmitOutcome {
            hook_output: prepend_pending_display_step(json!({}), pending_cards.as_deref()),
            ..PromptSubmitOutcome::noop()
        };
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

    let cached_state = env
        .state_dir
        .as_deref()
        .zip(conv_id)
        .and_then(|(dir, cid)| load_conversation_state(dir, cid));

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
                    .or_else(|| non_empty_trimmed(s.session_id.as_deref()))
                    .map(ToOwned::to_owned)
            })
            .or(fallback_basename);
    }

    if title_synced
        && let (Some(state_dir), Some(cid), Some(title)) =
            (env.state_dir.as_deref(), conv_id, resolved_name.as_deref())
    {
        let _ = record_conversation_title(state_dir, cid, title, now_ms);
    }

    if let (Some(state_dir), Some(surface_key), Some(cid), Some(ws)) = (
        env.state_dir.as_deref(),
        env.surface_key.as_deref(),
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
    ) && let Some(reg_resp) =
        attempt_http_pre_register(broker_url, sid, ws, effective_mode, cached_state.as_ref()).await
    {
        let confirmed_sid = reg_resp.session.session_id.as_str();
        if let (Some(dir), Some(cid)) = (env.state_dir.as_deref(), conv_id) {
            let _ = record_registration_credentials(
                dir,
                cid,
                confirmed_sid,
                &reg_resp.session_secret,
                now_ms,
            );
        }
        if let (Some(state_dir), Some(surface_key), Some(cid)) = (
            env.state_dir.as_deref(),
            env.surface_key.as_deref(),
            conv_id,
        ) {
            let _ = record_surface_conversation_state(
                state_dir,
                surface_key,
                ws,
                cid,
                Some(confirmed_sid),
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
            format_pre_registered_inject_steps(&reg_resp, title_synced)
        };
        let hook_output = prepend_pending_display_step(base_output, pending_cards.as_deref());
        return PromptSubmitOutcome {
            mux_title: Some(confirmed_sid.to_owned()),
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
    let hook_output = prepend_pending_display_step(base_output, pending_cards.as_deref());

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
    let Some(workspace) = resolve_prompt_workspace(&payload, None) else {
        return false;
    };
    let record = RegisterTimingRecord {
        started_at_ms: now_ms,
        workspace: workspace.to_string_lossy().into_owned(),
        session_id: matched.session_id,
        conversation_id: payload.conversation_id,
    };
    record_register_timing(dir, &record, true).unwrap_or(false)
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
            ls_address: Some(conv_addr.to_string()),
            csrf_token: Some("csrf-pre".to_owned()),
            conversation_id: None,
            state_dir: Some(state_dir.path().to_path_buf()),
            timing_dir: Some(timing_dir.path().to_path_buf()),
            surface_key: Some("cmux:surface:5".to_owned()),
            cwd: None,
            broker_base_url: Some(format!("http://{broker_addr}")),
            allow_terminate: false,
            agy_version: Some("1.5.29".to_owned()),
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
        assert_eq!(cached.session_id.as_deref(), Some("agy-manual"));
        let secret = cached.session_secret.as_deref().unwrap();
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

        let env = AntigravityPromptSubmitEnv {
            state_dir: Some(state_dir.path().to_path_buf()),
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

        // invocationNum == 0 with non-register prompt drains queued cards inline with empty systemMessage.
        let step_zero = json!({
            "conversationId": "conv-wake",
            "lastUserInput": "",
            "invocationNum": 0
        })
        .to_string();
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
}
