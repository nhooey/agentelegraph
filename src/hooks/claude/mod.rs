//! Claude Code `SessionStart`, `UserPromptSubmit`, `PreToolUse`, and `PostToolUse` hooks for `agentelegraph`.
//!
//! - `SessionStart` (`claude-session-start`): pre-registers over loopback HTTP `POST /sessions/register`
//!   when session name and workspace are available, caches `session_secret`, syncs mux title, and
//!   emits compact `additionalContext` with confirmed `session_id`, `mode`, `unread_count`, and
//!   `active_peers` (degrading cleanly to local context when the broker is unreachable).
//! - `UserPromptSubmit` (`claude-prompt-submit`): records registration timing and pre-registers
//!   `/agentelegraph register` prompts over loopback HTTP `POST /sessions/register`.
//! - `PreToolUse` (`claude-pre-register`): enforces `custom-title` parity on `register` and
//!   `wait` and auto-populates missing `session_id`, `vendor`, `workspace`, `mode`,
//!   and cached `session_secret` via `updatedInput`.
//! - `PostToolUse` (`claude-post-register`): caches `session_secret` from `register` and
//!   auto-registering `wait` responses in owner-only local state and surfaces
//!   reconnect `unread_count > 0` via `systemMessage`.
//! - `PostToolUse` (`claude-post-wait-for-message`): surfaces inbound messages via `systemMessage`.

mod post_register;
mod post_wait;
mod pre_register;
mod prompt_submit;
mod secrets;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::client::{BrokerClient, DEFAULT_REGISTER_TIMEOUT};
use crate::config::{FlagOverrides, load_from_environment, load_shipped_defaults};
use crate::core::{Harness, RegisterMode};
use crate::hooks::{normalize_injectable_conversation_id, sanitize_safe_metadata};
use crate::launch::{ENV_LAUNCH_MODE, ENV_LAUNCH_NAME, collect_mux_pane_metadata_from_env};
use crate::protocol::http::{RegisterParams, RegisterResponse};
use crate::util::xdg::{non_empty_trimmed, read_non_empty_env};

pub use post_register::{
    PostRegisterOutcome, evaluate_post_register_outcome, evaluate_post_register_outcome_with_style,
    evaluate_post_register_with_env,
};
pub use post_wait::evaluate_post_wait_for_message_with_style;
pub use pre_register::{
    RegisterPatchContext, compute_register_patch, evaluate_payload, evaluate_pre_register_with_env,
    extract_latest_custom_title,
};
pub use prompt_submit::{
    ClaudePromptSubmitOutcome, handle_prompt_submit_with_dir, handle_prompt_submit_with_env,
};
pub use secrets::{
    CachedSessionState, default_secrets_dir, find_cached_secret_by_session_id, load_cached_secret,
};

use pre_register::read_transcript_title;
use secrets::save_cached_secret;

/// Environment inputs read by Claude Code hooks (injectable for hermetic tests).
#[derive(Debug, Clone, Default)]
pub struct ClaudeHookEnv {
    pub launch_mode: Option<String>,
    pub launch_name: Option<String>,
    pub secrets_dir: Option<PathBuf>,
    pub broker_base_url: Option<String>,
    pub mux_metadata: BTreeMap<String, String>,
}

impl ClaudeHookEnv {
    /// Reads `AGENTELEGRAPH_LAUNCH_*`, safe multiplexer pane metadata, XDG state directory,
    /// and resolved broker base URL from the process environment and configuration.
    pub fn from_env() -> Self {
        let launch_mode = read_non_empty_env(ENV_LAUNCH_MODE);
        let launch_name = read_non_empty_env(ENV_LAUNCH_NAME);
        let secrets_dir = default_secrets_dir();
        let broker_base_url = resolve_broker_base_url_from_config();
        let mux_metadata = collect_mux_pane_metadata_from_env();
        Self {
            launch_mode,
            launch_name,
            secrets_dir,
            broker_base_url,
            mux_metadata,
        }
    }

    fn parsed_launch_mode(&self) -> Option<RegisterMode> {
        RegisterMode::parse(self.launch_mode.as_deref()?).ok()
    }

    fn normalized_launch_mode(&self) -> Option<&'static str> {
        self.parsed_launch_mode().map(RegisterMode::as_str)
    }

    fn normalized_launch_name(&self) -> Option<&str> {
        self.launch_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
}

fn resolve_broker_base_url_from_config() -> Option<String> {
    let effective = load_from_environment(None, &FlagOverrides::default())
        .or_else(|_| load_shipped_defaults())
        .ok()?;
    let addr = effective.config.bind_addr().ok()?;
    Some(format!("http://{addr}"))
}

/// Outcome of handling a Claude Code `SessionStart` hook invocation asynchronously.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeSessionStartOutcome {
    /// Resolved or confirmed session ID to synchronize to the multiplexer tab title.
    pub mux_title: Option<String>,
    /// Whether loopback `POST /sessions/register` succeeded during `SessionStart`.
    pub pre_registered: bool,
    /// Optional Claude `SessionStart` hook JSON output (`hookSpecificOutput`).
    pub hook_output: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct ClaudeSessionStartPayload {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    transcript_path: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
}

/// Attempts loopback HTTP pre-registration for a Claude Code session and persists
/// returned credentials into `env.secrets_dir` (`0o600`) when `claude_session_id` is known.
pub(super) async fn pre_register_claude_session(
    env: &ClaudeHookEnv,
    claude_session_id: Option<&str>,
    transcript_path: Option<&str>,
    session_id: &str,
    workspace: &str,
    mode: Option<RegisterMode>,
) -> Option<RegisterResponse> {
    let base_url = non_empty_trimmed(env.broker_base_url.as_deref())?;
    let cached_secret = env
        .secrets_dir
        .as_deref()
        .zip(claude_session_id.and_then(|s| non_empty_trimmed(Some(s))))
        .and_then(|(secrets_dir, claude_sid)| load_cached_secret(secrets_dir, claude_sid))
        .filter(|cached| cached.session_id == session_id)
        .and_then(|cached| non_empty_trimmed(Some(&cached.session_secret)).map(ToOwned::to_owned));

    let mut raw_metadata = env.mux_metadata.clone();
    if let Some(clean_path) = non_empty_trimmed(transcript_path) {
        raw_metadata.insert("transcript_path".to_owned(), clean_path.to_owned());
    }
    let metadata = sanitize_safe_metadata(&raw_metadata);

    let client = BrokerClient::from_base_url(base_url, DEFAULT_REGISTER_TIMEOUT).ok()?;
    let params = RegisterParams {
        session_id: Some(session_id.to_owned()),
        vendor: Harness::ClaudeCode
            .adapter()
            .canonical_vendor_label()
            .to_owned(),
        workspace: workspace.to_owned(),
        description: None,
        conversation_id: normalize_injectable_conversation_id(claude_session_id),
        metadata,
        supports_claude_channel: None,
        session_secret: cached_secret,
        mode,
        include_recent_messages: None,
    };

    let resp = client.register_session(&params).await.ok()?;
    if !resp.is_success() {
        return None;
    }
    let reg = resp.body.ok()?;

    if let (Some(secrets_dir), Some(claude_sid)) = (
        env.secrets_dir.as_deref(),
        claude_session_id.and_then(|s| non_empty_trimmed(Some(s))),
    ) {
        let cached = CachedSessionState {
            session_id: reg.session.session_id.as_str().to_owned(),
            session_secret: reg.session_secret.clone(),
            mode: Some(reg.mode.as_str().to_owned()),
        };
        let _ = save_cached_secret(secrets_dir, claude_sid, &cached);
    }

    Some(reg)
}

/// Formats compact `additionalContext` for a confirmed HTTP pre-registration,
/// including `unread_count` and `active_peers` while never exposing `session_secret`.
pub(super) fn build_pre_registered_hook_output(
    hook_event_name: &str,
    reg: &RegisterResponse,
    workspace: &str,
) -> Option<Value> {
    let peers: Vec<Value> = reg
        .active_peers
        .iter()
        .map(|peer| {
            json!({
                "session_id": peer.session_id.as_str(),
                "vendor": peer.vendor.as_label(),
                "mode": peer.mode.as_str(),
            })
        })
        .collect();

    let ctx = json!({
        "vendor": Harness::ClaudeCode.adapter().canonical_vendor_label(),
        "session_id": reg.session.session_id.as_str(),
        "mode": reg.mode.as_str(),
        "workspace": workspace,
        "pre_registered": true,
        "unread_count": reg.unread_count,
        "active_peers": peers,
    });
    let summary = serde_json::to_string(&ctx).ok()?;
    Some(json!({
        "hookSpecificOutput": {
            "hookEventName": hook_event_name,
            "additionalContext": format!("agentelegraph session context: {summary}"),
        }
    }))
}

/// Handles a Claude Code `SessionStart` JSON payload asynchronously.
///
/// When a session name (transcript `custom-title` or `AGENTELEGRAPH_LAUNCH_NAME`),
/// `cwd`, and `env.broker_base_url` are available, calls `POST /sessions/register`,
/// caches `session_secret` under `env.secrets_dir` (`0o600`), and emits compact
/// `additionalContext` containing confirmed `session_id`, `mode`, `unread_count`,
/// and `active_peers` (never exposing `session_secret`). Degrades cleanly to local
/// context when the broker is unreachable or rejects registration.
pub async fn handle_session_start_with_env(
    raw_json: &str,
    env: &ClaudeHookEnv,
) -> ClaudeSessionStartOutcome {
    let Ok(payload) = serde_json::from_str::<ClaudeSessionStartPayload>(raw_json) else {
        return ClaudeSessionStartOutcome {
            mux_title: None,
            pre_registered: false,
            hook_output: None,
        };
    };

    let transcript_title = payload
        .transcript_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|path| read_transcript_title(Path::new(path)).ok().flatten());

    let session_id =
        transcript_title.or_else(|| env.normalized_launch_name().map(ToOwned::to_owned));
    let mode = env.parsed_launch_mode();
    let workspace = non_empty_trimmed(payload.cwd.as_deref());

    if let (Some(sid), Some(ws)) = (session_id.as_deref(), workspace)
        && let Some(reg) = pre_register_claude_session(
            env,
            payload.session_id.as_deref(),
            payload.transcript_path.as_deref(),
            sid,
            ws,
            mode,
        )
        .await
    {
        let confirmed_id = reg.session.session_id.as_str().to_owned();
        let hook_output = build_pre_registered_hook_output("SessionStart", &reg, ws);
        return ClaudeSessionStartOutcome {
            mux_title: Some(confirmed_id),
            pre_registered: true,
            hook_output,
        };
    }

    ClaudeSessionStartOutcome {
        mux_title: session_id,
        pre_registered: false,
        hook_output: evaluate_session_start_with_env(raw_json, env),
    }
}

/// Evaluates a Claude Code `SessionStart` JSON payload locally without contacting the broker,
/// emitting compact `additionalContext` with resolved `{ session_id, mode, vendor, workspace }`
/// when available.
pub fn evaluate_session_start_with_env(raw_json: &str, env: &ClaudeHookEnv) -> Option<Value> {
    let payload: ClaudeSessionStartPayload = serde_json::from_str(raw_json).ok()?;

    let transcript_title = payload
        .transcript_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|path| read_transcript_title(Path::new(path)).ok().flatten());

    let session_id =
        transcript_title.or_else(|| env.normalized_launch_name().map(ToOwned::to_owned));
    let mode = env.normalized_launch_mode();
    let workspace = payload
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if session_id.is_none() && mode.is_none() && workspace.is_none() {
        return None;
    }

    let mut ctx = Map::new();
    ctx.insert(
        "vendor".to_owned(),
        Value::String(
            Harness::ClaudeCode
                .adapter()
                .canonical_vendor_label()
                .to_owned(),
        ),
    );
    if let Some(id) = session_id {
        ctx.insert("session_id".to_owned(), Value::String(id));
    }
    if let Some(m) = mode {
        ctx.insert("mode".to_owned(), Value::String(m.to_owned()));
    }
    if let Some(ws) = workspace {
        ctx.insert("workspace".to_owned(), Value::String(ws.to_owned()));
    }

    let summary = serde_json::to_string(&Value::Object(ctx)).ok()?;
    Some(json!({
        "hookSpecificOutput": {
            "hookEventName": "SessionStart",
            "additionalContext": format!("agentelegraph session context: {summary}"),
        }
    }))
}

#[derive(Debug, Deserialize)]
pub(super) struct ClaudePostToolUsePayload {
    #[serde(default)]
    pub(super) session_id: Option<String>,
    #[serde(default)]
    pub(super) tool_name: String,
    #[serde(default)]
    pub(super) tool_input: Value,
    #[serde(default)]
    pub(super) tool_response: Value,
    #[serde(default)]
    pub(super) transcript_path: Option<String>,
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use tempfile::NamedTempFile;

    use super::*;

    #[test]
    fn session_start_emits_compact_context_from_transcript_cwd_and_env() {
        let mut transcript = NamedTempFile::new().unwrap();
        std::io::Write::write_all(
            &mut transcript,
            b"{\"type\":\"custom-title\",\"customTitle\":\"resumed-claude\"}\n",
        )
        .unwrap();
        let env = ClaudeHookEnv {
            launch_mode: Some("listen".to_owned()),
            launch_name: Some("fallback-name".to_owned()),
            secrets_dir: None,
            broker_base_url: None,
            ..ClaudeHookEnv::default()
        };
        let payload = serde_json::json!({
            "transcript_path": transcript.path().display().to_string(),
            "cwd": "/work/agentelegraph"
        })
        .to_string();

        let out = evaluate_session_start_with_env(&payload, &env).unwrap();
        assert_eq!(out["hookSpecificOutput"]["hookEventName"], "SessionStart");
        let ctx = out["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(
            ctx.contains("\"session_id\":\"resumed-claude\""),
            "got: {ctx}"
        );
        assert!(ctx.contains("\"mode\":\"listen\""), "got: {ctx}");
        assert!(ctx.contains("\"vendor\":\"claude-code\""), "got: {ctx}");
        assert!(
            ctx.contains("\"workspace\":\"/work/agentelegraph\""),
            "got: {ctx}"
        );
    }

    #[tokio::test]
    async fn session_start_pre_registers_caches_secret_and_emits_peers_without_leaking_secret() {
        use std::collections::BTreeMap;

        use tempfile::tempdir;
        use tokio::net::TcpListener;

        use crate::broker::BrokerService;
        use crate::config::{FlagOverrides, load_config};
        use crate::hooks::HookDecision;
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
        // Seed an active peer so `active_peers` is populated in pre-registration context.
        broker
            .register(
                RegisterParams {
                    session_id: Some("peer-alpha".to_owned()),
                    vendor: "antigravity".to_owned(),
                    workspace: "/work/agentelegraph".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: Some(RegisterMode::Listen),
                    include_recent_messages: None,
                    ..RegisterParams::default()
                },
                None,
                None,
            )
            .await
            .unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(broker.clone(), &config);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let mut transcript = NamedTempFile::new().unwrap();
        std::io::Write::write_all(
            &mut transcript,
            b"{\"type\":\"custom-title\",\"customTitle\":\"claude-async\"}\n",
        )
        .unwrap();
        let secrets_dir = tempdir().unwrap();
        let env = ClaudeHookEnv {
            launch_mode: Some("on-demand".to_owned()),
            launch_name: Some("fallback-name".to_owned()),
            secrets_dir: Some(secrets_dir.path().to_path_buf()),
            broker_base_url: Some(format!("http://{addr}")),
            ..ClaudeHookEnv::default()
        };
        let payload = serde_json::json!({
            "session_id": "claude-uuid-async",
            "transcript_path": transcript.path().display().to_string(),
            "cwd": "/work/agentelegraph"
        })
        .to_string();

        // 1. First SessionStart pre-registers over HTTP, caches secret (0o600), and emits peers.
        let outcome = handle_session_start_with_env(&payload, &env).await;
        assert!(outcome.pre_registered);
        assert_eq!(outcome.mux_title.as_deref(), Some("claude-async"));
        let out = outcome.hook_output.unwrap();
        assert_eq!(out["hookSpecificOutput"]["hookEventName"], "SessionStart");
        let ctx = out["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(
            ctx.contains("\"session_id\":\"claude-async\""),
            "got: {ctx}"
        );
        assert!(ctx.contains("\"mode\":\"on-demand\""), "got: {ctx}");
        assert!(ctx.contains("\"pre_registered\":true"), "got: {ctx}");
        assert!(ctx.contains("\"unread_count\":0"), "got: {ctx}");
        assert!(ctx.contains("\"peer-alpha\""), "got: {ctx}");

        let cached = load_cached_secret(secrets_dir.path(), "claude-uuid-async").unwrap();
        assert_eq!(cached.session_id, "claude-async");
        assert!(!cached.session_secret.is_empty());
        assert!(
            !ctx.contains(&cached.session_secret),
            "session_secret must never be exposed in additionalContext: {ctx}"
        );

        let sessions = broker
            .list_sessions(crate::protocol::mcp::ListSessionsParams::default(), None)
            .await
            .unwrap()
            .sessions;
        let claude_peer = sessions
            .iter()
            .find(|s| s.session_id.as_str() == "claude-async")
            .unwrap();
        assert_eq!(
            claude_peer.conversation_id.as_deref(),
            Some("claude-uuid-async")
        );
        assert_eq!(
            claude_peer
                .metadata
                .get("transcript_path")
                .map(String::as_str),
            Some(transcript.path().display().to_string().as_str())
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file_mode = std::fs::metadata(secrets_dir.path().join("claude-uuid-async.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(file_mode, 0o600);
        }

        // 2. Subsequent SessionStart reuses cached secret for idempotent refresh.
        let second = handle_session_start_with_env(&payload, &env).await;
        assert!(second.pre_registered);

        // 3. Subsequent `claude-pre-register` auto-injects the cached secret from SessionStart.
        let pre_payload = serde_json::json!({
            "session_id": "claude-uuid-async",
            "cwd": "/work/agentelegraph",
            "tool_name": "mcp__agentelegraph__register",
            "tool_input": {},
            "transcript_path": transcript.path().display().to_string(),
        })
        .to_string();
        let decision = evaluate_pre_register_with_env(&pre_payload, &env).unwrap();
        assert_eq!(
            decision,
            HookDecision::AllowWithUpdatedInput(serde_json::json!({
                "session_id": "claude-async",
                "vendor": "claude-code",
                "workspace": "/work/agentelegraph",
                "mode": "on-demand",
                "session_secret": cached.session_secret,
                "conversation_id": "claude-uuid-async",
                "metadata": {
                    "transcript_path": transcript.path().display().to_string(),
                },
            }))
        );

        server.abort();
    }

    #[tokio::test]
    async fn session_start_degrades_cleanly_when_broker_is_unreachable() {
        use tokio::net::TcpListener;

        let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_addr = closed_listener.local_addr().unwrap();
        drop(closed_listener);

        let env = ClaudeHookEnv {
            launch_mode: Some("listen".to_owned()),
            launch_name: Some("claude-offline".to_owned()),
            secrets_dir: None,
            broker_base_url: Some(format!("http://{closed_addr}")),
            ..ClaudeHookEnv::default()
        };
        let payload = serde_json::json!({
            "session_id": "claude-uuid-offline",
            "cwd": "/work/agentelegraph"
        })
        .to_string();

        let outcome = handle_session_start_with_env(&payload, &env).await;
        assert!(!outcome.pre_registered);
        assert_eq!(outcome.mux_title.as_deref(), Some("claude-offline"));
        let out = outcome.hook_output.unwrap();
        let ctx = out["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(
            ctx.contains("\"session_id\":\"claude-offline\""),
            "got: {ctx}"
        );
    }
}
