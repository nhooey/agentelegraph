//! Pre-launch broker session lookup and interactive session-name resolution.

use std::future::Future;
use std::net::SocketAddr;
use std::process::ExitCode;
use std::time::Duration;

use agentelegraph::client::BrokerClient;
use agentelegraph::config::LaunchConfig;
use agentelegraph::core::{Query, QueryResponse};
use agentelegraph::launch::{
    LaunchInputs, NameSource, PromptDecision, PromptEligibilityInput, ResolvedName,
    SessionNamePrompt, TtyPromptOutcome, should_prompt_for_name, should_query_broker_for_prompt,
};

/// Standard POSIX exit code for interruption by `SIGINT` (`128 + 2`).
pub(super) const EXIT_SIGINT: u8 = 130;

/// Owned payload passed to the interactive `/dev/tty` session-name prompt callback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OwnedSessionNamePrompt {
    pub harness_exe: String,
    pub default_name: String,
    pub repo_basename: String,
    pub colliding_name: Option<String>,
    pub active_sessions: Vec<String>,
    pub name_shorthand: bool,
}

impl OwnedSessionNamePrompt {
    pub(super) fn as_prompt(&self) -> SessionNamePrompt<'_> {
        SessionNamePrompt {
            harness_exe: &self.harness_exe,
            default_name: &self.default_name,
            repo_basename: &self.repo_basename,
            colliding_name: self.colliding_name.as_deref(),
            active_sessions: &self.active_sessions,
            name_shorthand: self.name_shorthand,
        }
    }
}

/// Result of pre-launch session-name resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum LaunchNameResolution {
    /// Proceed with `agentelegraph` registration using the resolved session name.
    Register(ResolvedName),
    /// User entered `-` at the prompt to bypass `agentelegraph` registration.
    SkipRegistration,
}

async fn fetch_active_session_names(
    bind_addr: SocketAddr,
    timeout: Duration,
) -> Option<Vec<String>> {
    let client = match BrokerClient::from_socket_addr(bind_addr, timeout) {
        Ok(client) => client,
        Err(err) => {
            tracing::debug!(%bind_addr, error = %err, "skipping pre-launch session lookup");
            return None;
        }
    };
    let response = match client.query(&Query::default()).await {
        Ok(response) => response,
        Err(err) => {
            tracing::debug!(%bind_addr, error = %err, "broker unreachable during pre-launch session lookup");
            return None;
        }
    };
    if !response.is_success() {
        tracing::debug!(%bind_addr, status = response.status_code, "broker POST /query returned non-success");
        return None;
    }
    match response.body {
        Ok(envelope) => match envelope.data {
            QueryResponse::Sessions(sessions) => Some(
                sessions
                    .into_iter()
                    .map(|session| session.session_id.as_str().to_owned())
                    .collect(),
            ),
            QueryResponse::Messages(_) | QueryResponse::Threads(_) | QueryResponse::Summary(_) => {
                None
            }
        },
        Err(err) => {
            tracing::debug!(%bind_addr, error = %err.error, "broker POST /query returned error body");
            None
        }
    }
}

pub(super) async fn resolve_final_launch_name<F, Fut>(
    inputs: &LaunchInputs,
    launch_config: &LaunchConfig,
    bind_addr: SocketAddr,
    lookup_timeout: Duration,
    dry_run: bool,
    tty_available: bool,
    prompt_tty: F,
) -> Result<LaunchNameResolution, ExitCode>
where
    F: FnOnce(OwnedSessionNamePrompt) -> Fut,
    Fut: Future<Output = TtyPromptOutcome>,
{
    let Some(base_name) = inputs.initial_name.session_name.as_deref() else {
        return Ok(LaunchNameResolution::Register(inputs.initial_name.clone()));
    };
    if !should_query_broker_for_prompt(
        launch_config.prompt_name,
        inputs.initial_name.name_source,
        inputs.is_resuming,
        dry_run,
    ) {
        return Ok(LaunchNameResolution::Register(inputs.initial_name.clone()));
    }

    let active_sessions = fetch_active_session_names(bind_addr, lookup_timeout).await;
    let decision = should_prompt_for_name(&PromptEligibilityInput {
        policy: launch_config.prompt_name,
        name_source: inputs.initial_name.name_source,
        is_resuming: inputs.is_resuming,
        dry_run,
        tty_available,
        base_name,
        active_sessions: active_sessions.as_deref(),
    });

    match decision {
        PromptDecision::Skip => Ok(LaunchNameResolution::Register(inputs.initial_name.clone())),
        PromptDecision::AutoRename {
            resolved_name,
            colliding_name,
        } => {
            eprintln!(
                "launch: session {colliding_name:?} is already active; using {resolved_name:?} (no TTY available)"
            );
            Ok(LaunchNameResolution::Register(ResolvedName {
                session_name: Some(resolved_name),
                name_source: NameSource::Explicit,
            }))
        }
        PromptDecision::Prompt {
            default_name,
            colliding_name,
            active_sessions,
        } => match prompt_tty(OwnedSessionNamePrompt {
            harness_exe: inputs.harness.binary_name().to_owned(),
            default_name: default_name.clone(),
            repo_basename: base_name.to_owned(),
            colliding_name: colliding_name.clone(),
            active_sessions,
            name_shorthand: launch_config.name_shorthand,
        })
        .await
        {
            TtyPromptOutcome::Confirmed(confirmed) => {
                Ok(LaunchNameResolution::Register(ResolvedName {
                    session_name: Some(confirmed),
                    name_source: NameSource::Explicit,
                }))
            }
            TtyPromptOutcome::SkipRegistration => Ok(LaunchNameResolution::SkipRegistration),
            TtyPromptOutcome::Aborted => Err(ExitCode::from(EXIT_SIGINT)),
            TtyPromptOutcome::Unavailable => match colliding_name {
                Some(colliding) => {
                    eprintln!(
                        "launch: session {colliding:?} is already active; using {default_name:?} (no TTY available)"
                    );
                    Ok(LaunchNameResolution::Register(ResolvedName {
                        session_name: Some(default_name),
                        name_source: NameSource::Explicit,
                    }))
                }
                None => Ok(LaunchNameResolution::Register(inputs.initial_name.clone())),
            },
        },
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::path::Path;

    use agentelegraph::config::PromptNamePolicy;
    use agentelegraph::core::{Harness, RegisterMode};
    use agentelegraph::launch::{
        ENV_LAUNCH_NAME, build_launch_spec_from_inputs, resolve_launch_inputs,
    };
    use tokio::net::TcpListener;

    use super::*;

    async fn spawn_mock_sessions_server(
        session_ids: Vec<&'static str>,
    ) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        use axum::Router;
        use axum::http::StatusCode;
        use axum::routing::post;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let payload = serde_json::json!({
            "view": "sessions",
            "items": session_ids.into_iter().map(|id| {
                serde_json::json!({
                    "session_id": id,
                    "vendor": "antigravity",
                    "workspace": "/tmp/my-repo",
                    "description": null,
                    "supports_claude_channel": false,
                    "mode": "listen",
                    "status": "idle",
                    "registered_at": 1_699_999_900_000_u64,
                    "last_seen_at": 1_700_000_000_000_u64,
                    "unread_count": 0,
                })
            }).collect::<Vec<_>>(),
        });
        let app = Router::new().route(
            "/query",
            post(move || {
                let body = payload.clone();
                async move { (StatusCode::OK, axum::Json(body)) }
            }),
        );
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (addr, handle)
    }

    fn default_launch_config(policy: PromptNamePolicy) -> LaunchConfig {
        LaunchConfig {
            prompt_name: policy,
            name_shorthand: true,
            sync_mux_title: true,
            sync_cmux_workspace: false,
            hook_pre_register: true,
        }
    }

    #[tokio::test]
    async fn resolve_final_launch_name_queries_sessions_and_handles_non_tty_collision_fallback() {
        let (addr, server) = spawn_mock_sessions_server(vec!["my-repo", "my-repo-2"]).await;
        let ws = Path::new("/tmp/my-repo");
        let cfg = default_launch_config(PromptNamePolicy::OnCollision);

        for harness in Harness::ALL {
            let inputs = resolve_launch_inputs(harness, None, None, ws, &[]);
            let resolved = resolve_final_launch_name(
                &inputs,
                &cfg,
                addr,
                Duration::from_millis(500),
                false,
                false,
                |_prompt| async {
                    panic!("prompt_tty must not be called when tty_available is false")
                },
            )
            .await
            .unwrap();
            let LaunchNameResolution::Register(resolved_name) = resolved else {
                panic!("expected Register resolution");
            };
            assert_eq!(
                resolved_name,
                ResolvedName {
                    session_name: Some("my-repo-3".to_owned()),
                    name_source: NameSource::Explicit,
                }
            );
            let spec =
                build_launch_spec_from_inputs(inputs, resolved_name, RegisterMode::Listen, None);
            assert!(
                spec.env
                    .iter()
                    .any(|(k, v)| k == ENV_LAUNCH_NAME && v == "my-repo-3"),
                "expected AGENTELEGRAPH_LAUNCH_NAME=my-repo-3 for {harness:?}"
            );
        }

        server.abort();
    }

    #[tokio::test]
    async fn resolve_final_launch_name_honors_prompt_name_and_no_prompt_name_and_tty_outcomes() {
        use agentelegraph::launch::prompt_session_name_with_io;
        use std::io::Cursor;

        let (addr, server) = spawn_mock_sessions_server(vec!["my-repo"]).await;
        let ws = Path::new("/tmp/my-repo");

        // 1. --no-prompt-name (Never): skips prompt and keeps workspace default.
        let inputs = resolve_launch_inputs(Harness::Antigravity, None, None, ws, &[]);
        let never_cfg = default_launch_config(PromptNamePolicy::Never);
        let never_resolved = resolve_final_launch_name(
            &inputs,
            &never_cfg,
            addr,
            Duration::from_millis(500),
            false,
            true,
            |_prompt| async { panic!("prompt_tty must not be called when policy is Never") },
        )
        .await
        .unwrap();
        assert_eq!(
            never_resolved,
            LaunchNameResolution::Register(ResolvedName {
                session_name: Some("my-repo".to_owned()),
                name_source: NameSource::WorkspaceDefault,
            })
        );

        // 2. OnCollision + interactive TTY typing shorthand "research" -> "my-repo: research".
        let on_collision_cfg = default_launch_config(PromptNamePolicy::OnCollision);
        let confirmed = resolve_final_launch_name(
            &inputs,
            &on_collision_cfg,
            addr,
            Duration::from_millis(500),
            false,
            true,
            |prompt| async move {
                assert_eq!(prompt.harness_exe, "agy");
                assert_eq!(prompt.default_name, "my-repo-2");
                assert_eq!(prompt.colliding_name.as_deref(), Some("my-repo"));
                let mut reader = Cursor::new(b"research\n".as_slice());
                let mut writer = Vec::new();
                prompt_session_name_with_io(&mut reader, &mut writer, &prompt.as_prompt()).unwrap()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            confirmed,
            LaunchNameResolution::Register(ResolvedName {
                session_name: Some("my-repo: research".to_owned()),
                name_source: NameSource::Explicit,
            })
        );

        // 3. Entering "-" at the collision prompt skips agentelegraph registration.
        let skipped = resolve_final_launch_name(
            &inputs,
            &on_collision_cfg,
            addr,
            Duration::from_millis(500),
            false,
            true,
            |prompt| async move {
                let mut reader = Cursor::new(b"-\n".as_slice());
                let mut writer = Vec::new();
                prompt_session_name_with_io(&mut reader, &mut writer, &prompt.as_prompt()).unwrap()
            },
        )
        .await
        .unwrap();
        assert_eq!(skipped, LaunchNameResolution::SkipRegistration);

        // 4. Interactive TTY abort (Ctrl-C) returns EXIT_SIGINT without spawning.
        let aborted = resolve_final_launch_name(
            &inputs,
            &on_collision_cfg,
            addr,
            Duration::from_millis(500),
            false,
            true,
            |_prompt| async { TtyPromptOutcome::Aborted },
        )
        .await;
        assert_eq!(aborted, Err(ExitCode::from(EXIT_SIGINT)));

        // 5. --dry-run skips prompting even when colliding.
        let dry_run_resolved = resolve_final_launch_name(
            &inputs,
            &default_launch_config(PromptNamePolicy::Always),
            addr,
            Duration::from_millis(500),
            true,
            true,
            |_prompt| async { panic!("prompt_tty must not be called on --dry-run") },
        )
        .await
        .unwrap();
        assert_eq!(
            dry_run_resolved,
            LaunchNameResolution::Register(ResolvedName {
                session_name: Some("my-repo".to_owned()),
                name_source: NameSource::WorkspaceDefault,
            })
        );

        server.abort();
    }

    #[tokio::test]
    async fn resolve_final_launch_name_degrades_gracefully_when_broker_is_offline() {
        let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_addr = closed_listener.local_addr().unwrap();
        drop(closed_listener);

        let ws = Path::new("/tmp/my-repo");
        let inputs = resolve_launch_inputs(Harness::ClaudeCode, None, None, ws, &[]);

        // OnCollision + offline broker -> skips prompting cleanly.
        let on_collision = resolve_final_launch_name(
            &inputs,
            &default_launch_config(PromptNamePolicy::OnCollision),
            closed_addr,
            Duration::from_millis(200),
            false,
            true,
            |_prompt| async {
                panic!("prompt_tty must not be called in OnCollision mode when broker is offline")
            },
        )
        .await
        .unwrap();
        assert_eq!(
            on_collision,
            LaunchNameResolution::Register(ResolvedName {
                session_name: Some("my-repo".to_owned()),
                name_source: NameSource::WorkspaceDefault,
            })
        );

        // Always (--prompt-name) + offline broker + TTY -> still prompts with <cwd-basename>.
        let always = resolve_final_launch_name(
            &inputs,
            &default_launch_config(PromptNamePolicy::Always),
            closed_addr,
            Duration::from_millis(200),
            false,
            true,
            |prompt| async move {
                assert_eq!(prompt.harness_exe, "claude");
                assert_eq!(prompt.default_name, "my-repo");
                assert_eq!(prompt.colliding_name, None);
                TtyPromptOutcome::Confirmed("my-repo: custom".to_owned())
            },
        )
        .await
        .unwrap();
        assert_eq!(
            always,
            LaunchNameResolution::Register(ResolvedName {
                session_name: Some("my-repo: custom".to_owned()),
                name_source: NameSource::Explicit,
            })
        );
    }
}
