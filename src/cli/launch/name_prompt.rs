//! Pre-launch broker session lookup and interactive session-name resolution.

use std::future::Future;
use std::net::SocketAddr;
use std::process::ExitCode;
use std::time::Duration;

use agentelegraph::client::BrokerClient;
use agentelegraph::config::LaunchConfig;
use agentelegraph::launch::{
    LaunchInputs, NameSource, PromptDecision, PromptEligibilityInput, ResolvedName,
    TtyPromptOutcome, should_prompt_for_name, should_query_broker_for_prompt,
};

/// Standard POSIX exit code for interruption by `SIGINT` (`128 + 2`).
pub(super) const EXIT_SIGINT: u8 = 130;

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
    let response = match client.sessions().await {
        Ok(response) => response,
        Err(err) => {
            tracing::debug!(%bind_addr, error = %err, "broker unreachable during pre-launch session lookup");
            return None;
        }
    };
    if !response.is_success() {
        tracing::debug!(%bind_addr, status = response.status_code, "broker /sessions returned non-success");
        return None;
    }
    match response.body {
        Ok(payload) => Some(
            payload
                .sessions
                .into_iter()
                .map(|session| session.session_id.as_str().to_owned())
                .collect(),
        ),
        Err(err) => {
            tracing::debug!(%bind_addr, error = %err.error, "broker /sessions returned error body");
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
) -> Result<ResolvedName, ExitCode>
where
    F: FnOnce(String, String, Option<String>, Vec<String>, bool) -> Fut,
    Fut: Future<Output = TtyPromptOutcome>,
{
    let Some(base_name) = inputs.initial_name.session_name.as_deref() else {
        return Ok(inputs.initial_name.clone());
    };
    if !should_query_broker_for_prompt(
        launch_config.prompt_name,
        inputs.initial_name.name_source,
        inputs.is_resuming,
        dry_run,
    ) {
        return Ok(inputs.initial_name.clone());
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
        PromptDecision::Skip => Ok(inputs.initial_name.clone()),
        PromptDecision::AutoRename {
            resolved_name,
            colliding_name,
        } => {
            eprintln!(
                "launch: session {colliding_name:?} is already active; using {resolved_name:?} (no TTY available)"
            );
            Ok(ResolvedName {
                session_name: Some(resolved_name),
                name_source: NameSource::Explicit,
            })
        }
        PromptDecision::Prompt {
            default_name,
            colliding_name,
            active_sessions,
        } => match prompt_tty(
            default_name.clone(),
            base_name.to_owned(),
            colliding_name.clone(),
            active_sessions,
            launch_config.name_shorthand,
        )
        .await
        {
            TtyPromptOutcome::Confirmed(confirmed) => Ok(ResolvedName {
                session_name: Some(confirmed),
                name_source: NameSource::Explicit,
            }),
            TtyPromptOutcome::Aborted => Err(ExitCode::from(EXIT_SIGINT)),
            TtyPromptOutcome::Unavailable => match colliding_name {
                Some(colliding) => {
                    eprintln!(
                        "launch: session {colliding:?} is already active; using {default_name:?} (no TTY available)"
                    );
                    Ok(ResolvedName {
                        session_name: Some(default_name),
                        name_source: NameSource::Explicit,
                    })
                }
                None => Ok(inputs.initial_name.clone()),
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
        use axum::routing::get;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let payload = serde_json::json!({
            "sessions": session_ids.into_iter().map(|id| {
                serde_json::json!({
                    "session_id": id,
                    "vendor": "antigravity",
                    "workspace": "/tmp/my-repo",
                    "description": null,
                    "unread_count": 0,
                    "last_seen_at": 1_700_000_000_000_u64,
                    "expires_at": 1_700_000_300_000_u64,
                })
            }).collect::<Vec<_>>()
        });
        let app = Router::new().route(
            "/sessions",
            get(move || {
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
                |_default, _repo, _colliding, _active, _shorthand| async {
                    panic!("prompt_tty must not be called when tty_available is false")
                },
            )
            .await
            .unwrap();
            assert_eq!(
                resolved,
                ResolvedName {
                    session_name: Some("my-repo-3".to_owned()),
                    name_source: NameSource::Explicit,
                }
            );
            let spec = build_launch_spec_from_inputs(inputs, resolved, RegisterMode::Listen, None);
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
            |_default, _repo, _colliding, _active, _shorthand| async {
                panic!("prompt_tty must not be called when policy is Never")
            },
        )
        .await
        .unwrap();
        assert_eq!(
            never_resolved,
            ResolvedName {
                session_name: Some("my-repo".to_owned()),
                name_source: NameSource::WorkspaceDefault,
            }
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
            |default, repo, colliding, active, shorthand| async move {
                assert_eq!(default, "my-repo-2");
                assert_eq!(colliding.as_deref(), Some("my-repo"));
                let mut reader = Cursor::new(b"research\n".as_slice());
                let mut writer = Vec::new();
                prompt_session_name_with_io(
                    &mut reader,
                    &mut writer,
                    &default,
                    &repo,
                    colliding.as_deref(),
                    &active,
                    shorthand,
                )
                .unwrap()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            confirmed,
            ResolvedName {
                session_name: Some("my-repo: research".to_owned()),
                name_source: NameSource::Explicit,
            }
        );

        // 3. Interactive TTY abort (Ctrl-C) returns EXIT_SIGINT without spawning.
        let aborted = resolve_final_launch_name(
            &inputs,
            &on_collision_cfg,
            addr,
            Duration::from_millis(500),
            false,
            true,
            |_default, _repo, _colliding, _active, _shorthand| async { TtyPromptOutcome::Aborted },
        )
        .await;
        assert_eq!(aborted, Err(ExitCode::from(EXIT_SIGINT)));

        // 4. --dry-run skips prompting even when colliding.
        let dry_run_resolved = resolve_final_launch_name(
            &inputs,
            &default_launch_config(PromptNamePolicy::Always),
            addr,
            Duration::from_millis(500),
            true,
            true,
            |_default, _repo, _colliding, _active, _shorthand| async {
                panic!("prompt_tty must not be called on --dry-run")
            },
        )
        .await
        .unwrap();
        assert_eq!(
            dry_run_resolved,
            ResolvedName {
                session_name: Some("my-repo".to_owned()),
                name_source: NameSource::WorkspaceDefault,
            }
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
            |_default, _repo, _colliding, _active, _shorthand| async {
                panic!("prompt_tty must not be called in OnCollision mode when broker is offline")
            },
        )
        .await
        .unwrap();
        assert_eq!(
            on_collision,
            ResolvedName {
                session_name: Some("my-repo".to_owned()),
                name_source: NameSource::WorkspaceDefault,
            }
        );

        // Always (--prompt-name) + offline broker + TTY -> still prompts with <cwd-basename>.
        let always = resolve_final_launch_name(
            &inputs,
            &default_launch_config(PromptNamePolicy::Always),
            closed_addr,
            Duration::from_millis(200),
            false,
            true,
            |default, _repo, colliding, _active, _shorthand| async move {
                assert_eq!(default, "my-repo");
                assert_eq!(colliding, None);
                TtyPromptOutcome::Confirmed("my-repo: custom".to_owned())
            },
        )
        .await
        .unwrap();
        assert_eq!(
            always,
            ResolvedName {
                session_name: Some("my-repo: custom".to_owned()),
                name_source: NameSource::Explicit,
            }
        );
    }
}
