use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use agentelegraph::client::BrokerClient;
use agentelegraph::config::{FlagOverrides, LaunchConfig, PromptNamePolicy, load_from_environment};
use agentelegraph::core::{Harness, RegisterMode};
use agentelegraph::healthz::{EXIT_BROKER_UNAVAILABLE, probe_healthz};
use agentelegraph::hooks::timing::{
    RegisterTimingRecord, default_register_timing_dir, record_register_timing,
};
use agentelegraph::launch::{
    ENV_LAUNCH_MODE, ENV_LAUNCH_NAME, LaunchInputs, MuxTitleOptions, NameSource, PromptDecision,
    PromptEligibilityInput, ResolvedName, TtyPromptOutcome, build_launch_spec_from_inputs,
    exec_launch, is_tty_available, prompt_session_name_on_tty, resolve_launch_inputs,
    should_prompt_for_name, should_query_broker_for_prompt, sync_mux_title,
};
#[cfg(unix)]
use agentelegraph::launch::{
    PtyCancelContext, PtyPromptInjection, resolve_mcp_ready_fallback_timeout, run_pty_launch,
    should_use_pty_proxy, snapshot_mcp_tools_listed_count,
};
use agentelegraph::util::{format_shell_command_with_env, now_unix_ms};

use super::BrokerEndpointArgs;

/// Standard POSIX exit code for interruption by `SIGINT` (`128 + 2`).
const EXIT_SIGINT: u8 = 130;

pub struct LaunchRequest<'a> {
    pub harness: Harness,
    pub broker: &'a BrokerEndpointArgs,
    pub bin: Option<&'a Path>,
    pub name: Option<&'a str>,
    pub mode: Option<RegisterMode>,
    pub prompt_name_override: Option<PromptNamePolicy>,
    pub check_broker: bool,
    pub healthz_timeout_ms: u64,
    pub dry_run: bool,
    pub extra_args: &'a [String],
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

async fn resolve_final_launch_name<F, Fut>(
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

pub async fn run(req: LaunchRequest<'_>) -> ExitCode {
    let flags = FlagOverrides {
        prompt_name: req.prompt_name_override,
        ..FlagOverrides::from(req.broker)
    };
    let effective = match load_from_environment(req.broker.config.as_deref(), &flags) {
        Ok(effective) => effective,
        Err(err) => {
            eprintln!("config error: {err}");
            return ExitCode::FAILURE;
        }
    };
    let bind_addr = match effective.config.bind_addr() {
        Ok(addr) => addr,
        Err(err) => {
            eprintln!("config error: {err}");
            return ExitCode::FAILURE;
        }
    };

    #[cfg(unix)]
    let use_pty_proxy =
        req.harness == Harness::Antigravity && !req.dry_run && should_use_pty_proxy();

    if req.check_broker
        && let Err(err) =
            probe_healthz(bind_addr, Duration::from_millis(req.healthz_timeout_ms)).await
    {
        eprintln!("launch error: {err}");
        return ExitCode::from(EXIT_BROKER_UNAVAILABLE);
    }

    let workspace = match std::env::current_dir() {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("launch error: failed to determine current directory: {err}");
            return ExitCode::FAILURE;
        }
    };
    let inherited_name = std::env::var(ENV_LAUNCH_NAME).ok();
    let effective_mode = req.mode.unwrap_or_else(|| {
        std::env::var(ENV_LAUNCH_MODE)
            .ok()
            .and_then(|raw| RegisterMode::parse(raw.trim()).ok())
            .unwrap_or(RegisterMode::Listen)
    });
    let inputs = resolve_launch_inputs(
        req.harness,
        req.name,
        inherited_name.as_deref(),
        &workspace,
        req.extra_args,
    );
    let tty_available = should_query_broker_for_prompt(
        effective.config.launch.prompt_name,
        inputs.initial_name.name_source,
        inputs.is_resuming,
        req.dry_run,
    ) && is_tty_available();
    let final_name = match resolve_final_launch_name(
        &inputs,
        &effective.config.launch,
        bind_addr,
        Duration::from_millis(req.healthz_timeout_ms),
        req.dry_run,
        tty_available,
        |default_name, repo_basename, colliding_name, active_sessions, name_shorthand| async move {
            tokio::task::spawn_blocking(move || {
                prompt_session_name_on_tty(
                    &default_name,
                    &repo_basename,
                    colliding_name.as_deref(),
                    &active_sessions,
                    name_shorthand,
                )
            })
            .await
            .unwrap_or(TtyPromptOutcome::Unavailable)
        },
    )
    .await
    {
        Ok(name) => name,
        Err(code) => return code,
    };
    let spec = build_launch_spec_from_inputs(inputs, final_name, effective_mode, req.bin);

    if req.dry_run {
        println!(
            "{}",
            format_shell_command_with_env(&spec.env, &spec.program, &spec.args)
        );
        return ExitCode::SUCCESS;
    }

    let launch_session_name = spec
        .env
        .iter()
        .find(|(k, _)| k == ENV_LAUNCH_NAME)
        .map(|(_, v)| v.clone());

    if let Some(session_name) = launch_session_name.as_deref() {
        sync_mux_title(
            session_name,
            MuxTitleOptions::from(&effective.config.launch),
        );
    }

    if let Some(timing_dir) = default_register_timing_dir() {
        let record = RegisterTimingRecord {
            started_at_ms: now_unix_ms(),
            workspace: workspace.to_string_lossy().into_owned(),
            session_id: launch_session_name.clone(),
            conversation_id: None,
        };
        let _ = record_register_timing(&timing_dir, &record, false);
    }

    #[cfg(unix)]
    if use_pty_proxy {
        let cancel_ctx = PtyCancelContext {
            broker_addr: bind_addr,
            workspace,
            session_name: launch_session_name,
        };
        let (pty_spec, prompt_injection) = match snapshot_mcp_tools_listed_count(bind_addr).await {
            Some(baseline) => match spec.take_agy_interactive_prompt() {
                Some((stripped, prompt)) => (
                    stripped,
                    Some(PtyPromptInjection {
                        prompt,
                        baseline_tools_listed: baseline,
                        fallback_timeout: resolve_mcp_ready_fallback_timeout(),
                    }),
                ),
                None => (spec.clone(), None),
            },
            None => (spec.clone(), None),
        };
        return match run_pty_launch(&pty_spec, cancel_ctx, prompt_injection).await {
            Ok(code) => code,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                if req.bin.is_some_and(|p| !p.as_os_str().is_empty()) {
                    eprintln!("launch error: executable {:?} not found", pty_spec.program);
                } else {
                    eprintln!("launch error: \"{}\" not found on PATH", pty_spec.program);
                }
                ExitCode::FAILURE
            }
            Err(err) => {
                eprintln!(
                    "launch error: failed to spawn {:?} in PTY: {err}",
                    pty_spec.program
                );
                ExitCode::FAILURE
            }
        };
    }

    match exec_launch(&spec) {
        Ok(code) => code,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if req.bin.is_some_and(|p| !p.as_os_str().is_empty()) {
                eprintln!("launch error: executable {:?} not found", spec.program);
            } else {
                eprintln!("launch error: \"{}\" not found on PATH", spec.program);
            }
            ExitCode::FAILURE
        }
        Err(err) => {
            eprintln!("launch error: failed to exec {:?}: {err}", spec.program);
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use agentelegraph::launch::build_launch_spec;
    use tokio::net::TcpListener;

    use super::*;

    #[test]
    fn format_shell_command_quotes_bin_override_paths_with_spaces() {
        let ws = Path::new("/tmp/my-repo");
        let spec = build_launch_spec(
            Harness::Antigravity,
            Some("my-agy"),
            ws,
            RegisterMode::Listen,
            &[],
            Some(Path::new("/opt/my wrappers/agy-env")),
        );
        assert_eq!(
            format_shell_command_with_env(&spec.env, &spec.program, &spec.args),
            "AGENTELEGRAPH_LAUNCH_MODE=listen AGENTELEGRAPH_LAUNCH_NAME=my-agy '/opt/my wrappers/agy-env' --prompt-interactive '/agentelegraph register as \"my-agy\"\n> (from --session-title; to change later, /rename and re-run /agentelegraph register)'"
        );
    }

    #[tokio::test]
    async fn run_launch_check_broker_succeeds_when_healthy_and_fails_with_69_when_unavailable() {
        use axum::Router;
        use axum::http::StatusCode;
        use axum::routing::get;

        // 1. Healthy broker -> ExitCode::SUCCESS with --dry-run
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/healthz",
            get(|| async {
                (
                    StatusCode::OK,
                    axum::Json(serde_json::json!({ "status": "ok" })),
                )
            }),
        );
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let broker = BrokerEndpointArgs {
            config: None,
            host: Some(addr.ip().to_string()),
            port: Some(addr.port()),
        };
        let ok_code = run(LaunchRequest {
            harness: Harness::Antigravity,
            broker: &broker,
            bin: Some(Path::new("/opt/wrappers/agy-env")),
            name: Some("test-session"),
            mode: Some(RegisterMode::Listen),
            prompt_name_override: None,
            check_broker: true,
            healthz_timeout_ms: 300,
            dry_run: true,
            extra_args: &[],
        })
        .await;
        assert_eq!(ok_code, ExitCode::SUCCESS);
        server.abort();

        // 2. Closed port -> EXIT_BROKER_UNAVAILABLE (69)
        let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_addr = closed_listener.local_addr().unwrap();
        drop(closed_listener);
        let closed_broker = BrokerEndpointArgs {
            config: None,
            host: Some(closed_addr.ip().to_string()),
            port: Some(closed_addr.port()),
        };
        let closed_code = run(LaunchRequest {
            harness: Harness::Antigravity,
            broker: &closed_broker,
            bin: Some(Path::new("/opt/wrappers/agy-env")),
            name: Some("test-session"),
            mode: Some(RegisterMode::Listen),
            prompt_name_override: None,
            check_broker: true,
            healthz_timeout_ms: 300,
            dry_run: true,
            extra_args: &[],
        })
        .await;
        assert_eq!(closed_code, ExitCode::from(EXIT_BROKER_UNAVAILABLE));

        // 3. Without --check-broker, --dry-run succeeds even on a closed port
        let unchecked_code = run(LaunchRequest {
            harness: Harness::Antigravity,
            broker: &closed_broker,
            bin: Some(Path::new("/opt/wrappers/agy-env")),
            name: Some("test-session"),
            mode: Some(RegisterMode::Listen),
            prompt_name_override: None,
            check_broker: false,
            healthz_timeout_ms: 300,
            dry_run: true,
            extra_args: &[],
        })
        .await;
        assert_eq!(unchecked_code, ExitCode::SUCCESS);
    }

    #[tokio::test]
    async fn run_launch_loads_config_unconditionally_for_all_harnesses_without_check_broker() {
        let invalid_host_broker = BrokerEndpointArgs {
            config: None,
            host: Some("not-an-ip-address".to_owned()),
            port: None,
        };
        let valid_broker = BrokerEndpointArgs {
            config: None,
            host: Some("127.0.0.1".to_owned()),
            port: Some(1),
        };

        for harness in Harness::ALL {
            let invalid_code = run(LaunchRequest {
                harness,
                broker: &invalid_host_broker,
                bin: Some(Path::new("/opt/wrappers/harness-bin")),
                name: Some("test-session"),
                mode: Some(RegisterMode::Listen),
                prompt_name_override: None,
                check_broker: false,
                healthz_timeout_ms: 300,
                dry_run: true,
                extra_args: &[],
            })
            .await;
            assert_eq!(
                invalid_code,
                ExitCode::FAILURE,
                "expected config validation failure for {harness:?} when check_broker=false"
            );

            let valid_code = run(LaunchRequest {
                harness,
                broker: &valid_broker,
                bin: Some(Path::new("/opt/wrappers/harness-bin")),
                name: Some("test-session"),
                mode: Some(RegisterMode::Listen),
                prompt_name_override: None,
                check_broker: false,
                healthz_timeout_ms: 300,
                dry_run: true,
                extra_args: &[],
            })
            .await;
            assert_eq!(
                valid_code,
                ExitCode::SUCCESS,
                "expected dry-run success for {harness:?} when check_broker=false"
            );
        }
    }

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
