//! Claude Code `UserPromptSubmit` hook handler.

use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

use crate::core::RegisterMode;
use crate::hooks::timing::{parse_register_prompt, record_prompt_submit_timing};
use crate::util::xdg::non_empty_trimmed;

use super::pre_register::read_transcript_title;
use super::secrets::load_cached_secret;
use super::{ClaudeHookEnv, build_pre_registered_hook_output, pre_register_claude_session};

#[derive(Debug, Deserialize)]
struct ClaudePromptSubmitPayload {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    transcript_path: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
}

/// Outcome of handling a Claude Code `UserPromptSubmit` hook invocation asynchronously.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudePromptSubmitOutcome {
    /// Whether a registration timing record was written.
    pub timing_recorded: bool,
    /// Resolved or confirmed session ID to synchronize to the multiplexer tab title.
    pub mux_title: Option<String>,
    /// Whether loopback `POST /sessions/register` succeeded during `UserPromptSubmit`.
    pub pre_registered: bool,
    /// Optional Claude `UserPromptSubmit` hook JSON output (`hookSpecificOutput`).
    pub hook_output: Option<Value>,
}

/// Handles a Claude Code `UserPromptSubmit` hook payload synchronously, recording a start
/// timestamp when the submitted prompt is a `/agentelegraph register` invocation.
///
/// Never blocks or returns an error: invalid JSON, non-matching prompts, missing `cwd`,
/// or unwritable directories return `false` silently.
pub fn handle_prompt_submit_with_dir(
    raw_json: &str,
    timing_dir: Option<&Path>,
    now_ms: i64,
) -> bool {
    let Ok(payload) = serde_json::from_str::<ClaudePromptSubmitPayload>(raw_json) else {
        return false;
    };
    record_prompt_submit_timing(
        timing_dir,
        payload.prompt.as_deref(),
        payload.cwd.as_deref(),
        payload.session_id,
        now_ms,
        false,
    )
}

/// Handles a Claude Code `UserPromptSubmit` hook payload asynchronously.
///
/// For `/agentelegraph register` prompts:
/// - Records the registration start timestamp in `timing_dir` (when available).
/// - Attempts loopback HTTP `POST /sessions/register` using the resolved session name
///   (prompt `as "<name>"`, transcript `custom-title`, or `AGENTELEGRAPH_LAUNCH_NAME`),
///   `cwd`, mode (prompt override or `AGENTELEGRAPH_LAUNCH_MODE`), and cached `session_secret`.
/// - Persists returned credentials into `env.secrets_dir` (`0o600`), returns `mux_title`,
///   and emits compact `additionalContext` with confirmed `session_id`, `mode`, `unread_count`,
///   and `active_peers` (never exposing `session_secret`).
///
/// Degrades cleanly when the broker is unreachable or the prompt is not a register command.
pub async fn handle_prompt_submit_with_env(
    raw_json: &str,
    timing_dir: Option<&Path>,
    env: &ClaudeHookEnv,
    now_ms: i64,
) -> ClaudePromptSubmitOutcome {
    let Ok(payload) = serde_json::from_str::<ClaudePromptSubmitPayload>(raw_json) else {
        return ClaudePromptSubmitOutcome {
            timing_recorded: false,
            mux_title: None,
            pre_registered: false,
            hook_output: None,
        };
    };
    let Some(prompt) = payload.prompt.as_deref() else {
        return ClaudePromptSubmitOutcome {
            timing_recorded: false,
            mux_title: None,
            pre_registered: false,
            hook_output: None,
        };
    };
    let Some(matched) = parse_register_prompt(prompt) else {
        return ClaudePromptSubmitOutcome {
            timing_recorded: false,
            mux_title: None,
            pre_registered: false,
            hook_output: None,
        };
    };
    let Some(workspace) = non_empty_trimmed(payload.cwd.as_deref()) else {
        return ClaudePromptSubmitOutcome {
            timing_recorded: false,
            mux_title: None,
            pre_registered: false,
            hook_output: None,
        };
    };

    let timing_recorded = record_prompt_submit_timing(
        timing_dir,
        Some(prompt),
        Some(workspace),
        payload.session_id.clone(),
        now_ms,
        false,
    );

    let transcript_title = payload
        .transcript_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|path| read_transcript_title(Path::new(path)).ok().flatten());

    if let (Some(requested), Some(native_title)) =
        (matched.session_id.as_deref(), transcript_title.as_deref())
        && requested != native_title
    {
        return ClaudePromptSubmitOutcome {
            timing_recorded,
            mux_title: None,
            pre_registered: false,
            hook_output: None,
        };
    }

    let session_id = matched
        .session_id
        .or(transcript_title)
        .or_else(|| env.normalized_launch_name().map(ToOwned::to_owned));

    let cached_mode = env
        .secrets_dir
        .as_deref()
        .zip(
            payload
                .session_id
                .as_deref()
                .and_then(|s| non_empty_trimmed(Some(s))),
        )
        .and_then(|(secrets_dir, claude_sid)| load_cached_secret(secrets_dir, claude_sid))
        .and_then(|cached| {
            cached
                .mode
                .as_deref()
                .and_then(|raw| RegisterMode::parse(raw).ok())
        });

    let mode = matched
        .mode
        .or(cached_mode)
        .or_else(|| env.parsed_launch_mode());

    if let Some(sid) = session_id.as_deref()
        && let Some(reg) = pre_register_claude_session(
            env,
            payload.session_id.as_deref(),
            payload.transcript_path.as_deref(),
            sid,
            workspace,
            mode,
        )
        .await
    {
        let confirmed_id = reg.session.session_id.as_str().to_owned();
        let hook_output = build_pre_registered_hook_output("UserPromptSubmit", &reg, workspace);
        return ClaudePromptSubmitOutcome {
            timing_recorded,
            mux_title: Some(confirmed_id),
            pre_registered: true,
            hook_output,
        };
    }

    ClaudePromptSubmitOutcome {
        timing_recorded,
        mux_title: session_id,
        pre_registered: false,
        hook_output: None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn prompt_submit_records_register_prompts_and_ignores_others() {
        let dir = tempdir().unwrap();

        let matched = serde_json::json!({
            "session_id": "claude-uuid-1",
            "cwd": "/work/agentelegraph",
            "hook_event_name": "UserPromptSubmit",
            "prompt": "/agentelegraph register as \"claude-main\""
        })
        .to_string();
        assert!(handle_prompt_submit_with_dir(
            &matched,
            Some(dir.path()),
            10_000
        ));

        let ignored = serde_json::json!({
            "session_id": "claude-uuid-1",
            "cwd": "/work/agentelegraph",
            "hook_event_name": "UserPromptSubmit",
            "prompt": "fix the failing test"
        })
        .to_string();
        assert!(!handle_prompt_submit_with_dir(
            &ignored,
            Some(dir.path()),
            11_000
        ));
        assert!(!handle_prompt_submit_with_dir(
            "not json",
            Some(dir.path()),
            12_000
        ));

        let elapsed = crate::hooks::timing::consume_register_timing(
            dir.path(),
            "/work/agentelegraph",
            "claude-main",
            14_200,
        );
        assert_eq!(elapsed, Some(4_200));
    }

    #[tokio::test]
    async fn prompt_submit_pre_registers_caches_secret_and_degrades_when_unreachable() {
        use std::collections::BTreeMap;

        use tokio::net::TcpListener;

        use crate::broker::BrokerService;
        use crate::config::{FlagOverrides, load_config};
        use crate::hooks::claude::secrets::load_cached_secret;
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
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(broker, &config);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let timing_dir = tempdir().unwrap();
        let secrets_dir = tempdir().unwrap();
        let env = ClaudeHookEnv {
            launch_mode: Some("listen".to_owned()),
            launch_name: None,
            secrets_dir: Some(secrets_dir.path().to_path_buf()),
            broker_base_url: Some(format!("http://{addr}")),
            ..ClaudeHookEnv::default()
        };

        let matched = serde_json::json!({
            "session_id": "claude-uuid-prompt",
            "cwd": "/work/agentelegraph",
            "hook_event_name": "UserPromptSubmit",
            "prompt": "/agentelegraph register as \"claude-prompt\" on-demand"
        })
        .to_string();

        let outcome =
            handle_prompt_submit_with_env(&matched, Some(timing_dir.path()), &env, 20_000).await;
        assert!(outcome.timing_recorded);
        assert!(outcome.pre_registered);
        assert_eq!(outcome.mux_title.as_deref(), Some("claude-prompt"));
        let out = outcome.hook_output.unwrap();
        assert_eq!(
            out["hookSpecificOutput"]["hookEventName"],
            "UserPromptSubmit"
        );
        let ctx = out["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(
            ctx.contains("\"session_id\":\"claude-prompt\""),
            "got: {ctx}"
        );
        assert!(ctx.contains("\"mode\":\"on-demand\""), "got: {ctx}");
        assert!(ctx.contains("\"pre_registered\":true"), "got: {ctx}");

        let cached = load_cached_secret(secrets_dir.path(), "claude-uuid-prompt").unwrap();
        assert_eq!(cached.session_id, "claude-prompt");
        assert!(!ctx.contains(&cached.session_secret));

        // Non-register prompt is ignored.
        let other = serde_json::json!({
            "session_id": "claude-uuid-prompt",
            "cwd": "/work/agentelegraph",
            "prompt": "explain this function"
        })
        .to_string();
        let ignored =
            handle_prompt_submit_with_env(&other, Some(timing_dir.path()), &env, 21_000).await;
        assert!(!ignored.timing_recorded);
        assert!(!ignored.pre_registered);
        assert_eq!(ignored.hook_output, None);

        server.abort();

        // Unreachable broker degrades cleanly while still recording timing.
        let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_addr = closed_listener.local_addr().unwrap();
        drop(closed_listener);
        let offline_env = ClaudeHookEnv {
            broker_base_url: Some(format!("http://{closed_addr}")),
            ..env
        };
        let offline =
            handle_prompt_submit_with_env(&matched, Some(timing_dir.path()), &offline_env, 22_000)
                .await;
        assert!(offline.timing_recorded);
        assert!(!offline.pre_registered);
        assert_eq!(offline.hook_output, None);
    }

    #[tokio::test]
    async fn prompt_submit_skips_mismatched_transcript_title_and_prefers_cached_mode_over_env() {
        use std::collections::BTreeMap;

        use tempfile::NamedTempFile;
        use tokio::net::TcpListener;

        use crate::broker::BrokerService;
        use crate::config::{FlagOverrides, load_config};
        use crate::hooks::claude::secrets::{CachedSessionState, save_cached_secret};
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
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(broker.clone(), &config);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let timing_dir = tempdir().unwrap();
        let secrets_dir = tempdir().unwrap();
        let mut transcript = NamedTempFile::new().unwrap();
        std::io::Write::write_all(
            &mut transcript,
            b"{\"type\":\"custom-title\",\"customTitle\":\"renamed-claude\"}\n",
        )
        .unwrap();

        // Seed cached state with mode = send-only while env.launch_mode = listen.
        save_cached_secret(
            secrets_dir.path(),
            "claude-uuid-mode",
            &CachedSessionState {
                session_id: "renamed-claude".to_owned(),
                session_secret: "sec-mode-1".to_owned(),
                mode: Some("send-only".to_owned()),
            },
        )
        .unwrap();

        let env = ClaudeHookEnv {
            launch_mode: Some("listen".to_owned()),
            launch_name: Some("stale-launch-name".to_owned()),
            secrets_dir: Some(secrets_dir.path().to_path_buf()),
            broker_base_url: Some(format!("http://{addr}")),
            ..ClaudeHookEnv::default()
        };

        // 1. Transcript title mismatch skips pre-registration cleanly.
        let mismatched = serde_json::json!({
            "session_id": "claude-uuid-mode",
            "cwd": "/work/agentelegraph",
            "transcript_path": transcript.path().display().to_string(),
            "prompt": "/agentelegraph register as \"different-name\""
        })
        .to_string();
        let skipped =
            handle_prompt_submit_with_env(&mismatched, Some(timing_dir.path()), &env, 30_000).await;
        assert!(skipped.timing_recorded);
        assert!(!skipped.pre_registered);
        assert_eq!(skipped.mux_title, None);
        assert_eq!(skipped.hook_output, None);

        // 2. Prompt without explicit mode uses transcript title and prefers cached_state.mode
        //    ("send-only") over env.launch_mode ("listen").
        let resume_register = serde_json::json!({
            "session_id": "claude-uuid-mode",
            "cwd": "/work/agentelegraph",
            "transcript_path": transcript.path().display().to_string(),
            "prompt": "/agentelegraph register"
        })
        .to_string();
        let cached_mode_out =
            handle_prompt_submit_with_env(&resume_register, Some(timing_dir.path()), &env, 31_000)
                .await;
        assert!(cached_mode_out.pre_registered);
        assert_eq!(cached_mode_out.mux_title.as_deref(), Some("renamed-claude"));
        let ctx = cached_mode_out.hook_output.unwrap()["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(ctx.contains("\"mode\":\"send-only\""), "got: {ctx}");

        // 3. Explicit mode in prompt (matched.mode) overrides cached_state.mode.
        let explicit_mode = serde_json::json!({
            "session_id": "claude-uuid-mode",
            "cwd": "/work/agentelegraph",
            "transcript_path": transcript.path().display().to_string(),
            "prompt": "/agentelegraph register on-demand"
        })
        .to_string();
        let explicit_out =
            handle_prompt_submit_with_env(&explicit_mode, Some(timing_dir.path()), &env, 32_000)
                .await;
        assert!(explicit_out.pre_registered);
        let explicit_ctx =
            explicit_out.hook_output.unwrap()["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .unwrap()
                .to_owned();
        assert!(
            explicit_ctx.contains("\"mode\":\"on-demand\""),
            "got: {explicit_ctx}"
        );

        server.abort();
    }
}
