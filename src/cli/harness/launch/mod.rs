//! `agentelegraph launch` CLI subcommand handler.

mod name_prompt;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use agentelegraph::client::{BrokerClient, DEFAULT_REGISTER_TIMEOUT, EXIT_BROKER_UNAVAILABLE};
use agentelegraph::config::{FlagOverrides, PromptNamePolicy, load_from_environment};
use agentelegraph::core::{Harness, RegisterMode};
use agentelegraph::hooks::antigravity::{
    default_state_dir, load_surface_conversation_state, resolve_surface_key_from_env,
};
use agentelegraph::hooks::codex::{CodexSessionIdentity, resolve_codex_identity_from_env};
use agentelegraph::hooks::state_store::{
    CredentialUpdate, default_harness_state_dir, load_credential_in_dir, save_credential_in_dir,
};
use agentelegraph::hooks::timing::{
    RegisterTimingRecord, default_register_timing_dir, record_register_timing,
};
use agentelegraph::hooks::{normalize_injectable_conversation_id, sanitize_safe_metadata};
use agentelegraph::launch::{
    ENV_DISABLE, ENV_LAUNCH_MODE, ENV_LAUNCH_NAME, ENV_LAUNCH_RESUME_TOKEN, LaunchPromptOptions,
    LaunchSpec, MuxTitleOptions, TtyPromptOutcome, build_direct_launch_spec,
    build_launch_spec_from_inputs_with_options, collect_mux_pane_metadata_from_env,
    exec_direct_launch, exec_launch, extract_no_agentelegraph_from_extra_args,
    is_disable_env_value, is_tty_available, mux_pane_env_overrides_from_env,
    prompt_session_name_on_tty, resolve_launch_inputs, rewrite_agy_continue_arg,
    should_query_broker_for_prompt, sync_mux_title_async,
};
#[cfg(unix)]
use agentelegraph::launch::{
    PromptOrigin, PtyCancelContext, PtyPromptInjection, has_existing_prompt_arg,
    resolve_mcp_ready_fallback_timeout, run_pty_launch, should_use_pty_proxy,
    snapshot_mcp_tools_listed_count,
};
use agentelegraph::protocol::http::RegisterParams;
use agentelegraph::util::xdg::non_empty_trimmed;
use agentelegraph::util::{format_shell_command_with_env, now_unix_ms};

use crate::cli::BrokerEndpointArgs;
use name_prompt::{LaunchNameResolution, resolve_final_launch_name};

pub struct LaunchRequest<'a> {
    pub harness: Harness,
    pub broker: &'a BrokerEndpointArgs,
    pub bin: Option<&'a Path>,
    pub name: Option<&'a str>,
    pub mode: Option<RegisterMode>,
    pub prompt_name_override: Option<PromptNamePolicy>,
    pub no_agentelegraph: bool,
    pub check_broker: bool,
    pub healthz_timeout_ms: u64,
    pub dry_run: bool,
    pub extra_args: &'a [String],
}

struct LaunchPreRegisterContext<'a> {
    state_dir: Option<&'a Path>,
    conversation_id: Option<&'a str>,
    metadata: &'a BTreeMap<String, String>,
}

/// Attempts loopback HTTP `POST /sessions/register` for a harness session before `exec`,
/// caching returned credentials under `ctx.state_dir` (`0o600`) via [`agentelegraph::hooks::state_store`].
///
/// Returns `true` when pre-registration succeeds; returns `false` cleanly on connectivity
/// or broker errors so the launcher degrades to the prompt flow.
async fn pre_register_harness_session(
    harness: Harness,
    bind_addr: SocketAddr,
    workspace: &Path,
    session_name: &str,
    mode: RegisterMode,
    ctx: LaunchPreRegisterContext<'_>,
) -> bool {
    let adapter = harness.adapter();
    let vendor_label = adapter.canonical_vendor_label();
    let workspace_str = workspace.to_string_lossy().into_owned();
    let cached_secret = ctx
        .state_dir
        .and_then(|dir| load_credential_in_dir(dir, session_name))
        .filter(|cached| cached.session_id.as_deref() == Some(session_name))
        .and_then(|cached| {
            non_empty_trimmed(cached.session_secret.as_deref()).map(ToOwned::to_owned)
        });

    let Ok(client) = BrokerClient::from_socket_addr(bind_addr, DEFAULT_REGISTER_TIMEOUT) else {
        return false;
    };
    let params = RegisterParams {
        session_id: Some(session_name.to_owned()),
        vendor: vendor_label.to_owned(),
        workspace: workspace_str.clone(),
        description: None,
        conversation_id: normalize_injectable_conversation_id(ctx.conversation_id),
        metadata: sanitize_safe_metadata(ctx.metadata),
        supports_claude_channel: Some(adapter.default_supports_claude_channel()),
        session_secret: cached_secret,
        mode: Some(mode),
        include_recent_messages: None,
    };
    let Ok(resp) = client.register_session(&params).await else {
        return false;
    };
    if !resp.is_success() {
        return false;
    }
    let Ok(envelope) = resp.body else {
        return false;
    };
    let reg = envelope.data;

    if let Some(dir) = ctx.state_dir {
        let update = CredentialUpdate {
            session_id: Some(reg.session.session_id.as_str()),
            session_secret: Some(reg.session_secret.as_str()),
            vendor: Some(vendor_label),
            mode: Some(reg.mode.as_str()),
            workspace: Some(workspace_str.as_str()),
        };
        let _ = save_credential_in_dir(
            dir,
            harness,
            reg.session.session_id.as_str(),
            update,
            now_unix_ms(),
        );
    }
    true
}

fn resolve_codex_pre_register_identity<F>(
    is_resuming: bool,
    resolver: F,
) -> Option<CodexSessionIdentity>
where
    F: FnOnce() -> Option<CodexSessionIdentity>,
{
    if is_resuming { resolver() } else { None }
}

fn exec_direct_or_dry_run(spec: &LaunchSpec, bin: Option<&Path>, dry_run: bool) -> ExitCode {
    if dry_run {
        return match format_shell_command_with_env(&spec.env, &spec.program, &spec.args) {
            Ok(rendered) => {
                println!("{rendered}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("launch error: {err}");
                ExitCode::FAILURE
            }
        };
    }

    match exec_direct_launch(spec) {
        Ok(code) => code,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if bin.is_some_and(|p| !p.as_os_str().is_empty()) {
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

pub async fn run(req: LaunchRequest<'_>) -> ExitCode {
    let env_disabled = std::env::var(ENV_DISABLE)
        .ok()
        .as_deref()
        .is_some_and(is_disable_env_value);
    let (extra_args_disabled, _) = extract_no_agentelegraph_from_extra_args(req.extra_args);
    if req.no_agentelegraph || env_disabled || extra_args_disabled {
        let direct_spec = build_direct_launch_spec(req.harness, req.extra_args, req.bin);
        return exec_direct_or_dry_run(&direct_spec, req.bin, req.dry_run);
    }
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
        && let Err(err) = BrokerClient::probe_socket_healthz(
            bind_addr,
            Duration::from_millis(req.healthz_timeout_ms),
        )
        .await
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
    let mut inputs = resolve_launch_inputs(
        req.harness,
        req.name,
        inherited_name.as_deref(),
        &workspace,
        req.extra_args,
    );
    if inputs.harness == Harness::Antigravity {
        let surface_conversation_id = resolve_surface_key_from_env().and_then(|surface_key| {
            default_state_dir()
                .and_then(|dir| load_surface_conversation_state(&dir, &surface_key, &workspace))
                .map(|state| state.conversation_id)
        });
        inputs.filtered_extra_args = rewrite_agy_continue_arg(
            inputs.harness,
            &inputs.filtered_extra_args,
            surface_conversation_id.as_ref().map(|id| id.as_str()),
        );
    }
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
        |prompt| async move {
            tokio::task::spawn_blocking(move || prompt_session_name_on_tty(&prompt.as_prompt()))
                .await
                .unwrap_or(TtyPromptOutcome::Unavailable)
        },
    )
    .await
    {
        Ok(LaunchNameResolution::Register(name)) => name,
        Ok(LaunchNameResolution::SkipRegistration) => {
            let direct_spec =
                build_direct_launch_spec(req.harness, &inputs.filtered_extra_args, req.bin);
            return exec_direct_or_dry_run(&direct_spec, req.bin, req.dry_run);
        }
        Err(code) => return code,
    };
    let pre_registered_before_exec = if !req.dry_run
        && effective.config.launch.hook_pre_register
        && req.harness.adapter().supports_launch_pre_register()
        && let Some(session_name) = final_name.session_name.as_deref()
    {
        let harness_state_dir = default_harness_state_dir(req.harness);
        let codex_identity = match req.harness {
            Harness::Codex => resolve_codex_pre_register_identity(
                inputs.is_resuming,
                resolve_codex_identity_from_env,
            ),
            Harness::Antigravity | Harness::ClaudeCode | Harness::Grok | Harness::OpenCode => None,
        };
        let mut launch_metadata = collect_mux_pane_metadata_from_env();
        if let Some(identity) = codex_identity.as_ref() {
            launch_metadata.extend(identity.to_metadata());
        }
        pre_register_harness_session(
            req.harness,
            bind_addr,
            &workspace,
            session_name,
            effective_mode,
            LaunchPreRegisterContext {
                state_dir: harness_state_dir.as_deref(),
                conversation_id: codex_identity
                    .as_ref()
                    .and_then(|id| id.conversation_id.as_deref()),
                metadata: &launch_metadata,
            },
        )
        .await
    } else {
        false
    };

    let is_resuming_agy = inputs.harness == Harness::Antigravity && inputs.is_resuming;
    #[cfg(unix)]
    let prompt_origin = if has_existing_prompt_arg(inputs.harness, &inputs.filtered_extra_args) {
        PromptOrigin::ExplicitUser
    } else {
        PromptOrigin::AutoRegister
    };
    let mut spec = build_launch_spec_from_inputs_with_options(
        inputs,
        final_name,
        effective_mode,
        req.bin,
        LaunchPromptOptions {
            pre_registration_enabled: effective.config.launch.hook_pre_register,
            pre_registered_before_exec,
        },
    );

    if req.dry_run {
        return match format_shell_command_with_env(&spec.env, &spec.program, &spec.args) {
            Ok(rendered) => {
                println!("{rendered}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("launch error: {err}");
                ExitCode::FAILURE
            }
        };
    }

    if is_resuming_agy {
        spec.env.push((
            ENV_LAUNCH_RESUME_TOKEN.to_owned(),
            format!("{}-{}", now_unix_ms(), std::process::id()),
        ));
    }
    spec.propagate_mux_pane_env(&mux_pane_env_overrides_from_env());

    let launch_session_name = spec
        .env
        .iter()
        .find(|(k, _)| k == ENV_LAUNCH_NAME)
        .map(|(_, v)| v.clone());

    if let Some(session_name) = launch_session_name.as_deref() {
        sync_mux_title_async(
            session_name,
            MuxTitleOptions::from(&effective.config.launch),
        )
        .await;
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
                        origin: prompt_origin,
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
            format_shell_command_with_env(&spec.env, &spec.program, &spec.args).unwrap(),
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
            host: Some(addr.ip().to_string()),
            port: Some(addr.port()),
            ..BrokerEndpointArgs::default()
        };
        let ok_code = run(LaunchRequest {
            harness: Harness::Antigravity,
            broker: &broker,
            bin: Some(Path::new("/opt/wrappers/agy-env")),
            name: Some("test-session"),
            mode: Some(RegisterMode::Listen),
            prompt_name_override: None,
            no_agentelegraph: false,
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
            host: Some(closed_addr.ip().to_string()),
            port: Some(closed_addr.port()),
            ..BrokerEndpointArgs::default()
        };
        let closed_code = run(LaunchRequest {
            harness: Harness::Antigravity,
            broker: &closed_broker,
            bin: Some(Path::new("/opt/wrappers/agy-env")),
            name: Some("test-session"),
            mode: Some(RegisterMode::Listen),
            prompt_name_override: None,
            no_agentelegraph: false,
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
            no_agentelegraph: false,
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
            host: Some("not-an-ip-address".to_owned()),
            ..BrokerEndpointArgs::default()
        };
        let valid_broker = BrokerEndpointArgs {
            host: Some("127.0.0.1".to_owned()),
            port: Some(1),
            ..BrokerEndpointArgs::default()
        };

        for harness in Harness::ALL {
            let invalid_code = run(LaunchRequest {
                harness,
                broker: &invalid_host_broker,
                bin: Some(Path::new("/opt/wrappers/harness-bin")),
                name: Some("test-session"),
                mode: Some(RegisterMode::Listen),
                prompt_name_override: None,
                no_agentelegraph: false,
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
                no_agentelegraph: false,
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

    #[tokio::test]
    async fn codex_pre_register_caches_credentials_with_0600_and_degrades_when_unreachable() {
        use std::collections::BTreeMap;

        use agentelegraph::broker::BrokerService;
        use agentelegraph::config::load_config;
        use agentelegraph::server::build_router;
        use agentelegraph::storage::InMemoryStore;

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

        let state_dir = tempfile::tempdir().unwrap();
        let ws = Path::new("/tmp/codex-repo");

        // 1. Pre-register against live broker and cache credentials.
        let codex_meta = BTreeMap::from([
            (
                "rollout_path".to_owned(),
                "/tmp/codex/rollout.jsonl".to_owned(),
            ),
            ("tmux_pane".to_owned(), "%5".to_owned()),
            ("session_secret".to_owned(), "must-not-leak".to_owned()),
        ]);
        assert!(
            pre_register_harness_session(
                Harness::Codex,
                addr,
                ws,
                "codex-alpha",
                RegisterMode::OnDemand,
                LaunchPreRegisterContext {
                    state_dir: Some(state_dir.path()),
                    conversation_id: Some("thr-codex-1"),
                    metadata: &codex_meta,
                },
            )
            .await
        );
        let cached = load_credential_in_dir(state_dir.path(), "codex-alpha").unwrap();
        assert_eq!(cached.session_id.as_deref(), Some("codex-alpha"));
        assert_eq!(cached.mode.as_deref(), Some("on-demand"));
        assert_eq!(cached.workspace.as_deref(), Some("/tmp/codex-repo"));
        assert!(
            cached
                .session_secret
                .as_deref()
                .is_some_and(|s| !s.is_empty())
        );

        let agentelegraph::core::QueryResponse::Sessions(sessions) = broker
            .query(agentelegraph::core::Query::default(), None)
            .await
            .unwrap()
            .data
        else {
            panic!("expected sessions response");
        };
        let codex_peer = sessions
            .iter()
            .find(|s| s.session_id.as_str() == "codex-alpha")
            .unwrap();
        assert_eq!(codex_peer.conversation_id.as_deref(), Some("thr-codex-1"));
        assert_eq!(
            codex_peer.metadata,
            BTreeMap::from([
                (
                    "rollout_path".to_owned(),
                    "/tmp/codex/rollout.jsonl".to_owned(),
                ),
                ("tmux_pane".to_owned(), "%5".to_owned()),
            ])
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file_mode = std::fs::metadata(state_dir.path().join("codex-alpha.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(file_mode, 0o600);
            let dir_mode = std::fs::metadata(state_dir.path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
        }

        // 2. Re-running pre-registration reuses cached secret for idempotent refresh.
        let empty_meta = BTreeMap::new();
        assert!(
            pre_register_harness_session(
                Harness::Codex,
                addr,
                ws,
                "codex-alpha",
                RegisterMode::SendOnly,
                LaunchPreRegisterContext {
                    state_dir: Some(state_dir.path()),
                    conversation_id: None,
                    metadata: &empty_meta,
                },
            )
            .await
        );
        let refreshed = load_credential_in_dir(state_dir.path(), "codex-alpha").unwrap();
        assert_eq!(refreshed.session_secret, cached.session_secret);
        assert_eq!(refreshed.mode.as_deref(), Some("send-only"));

        server.abort();

        // 3. Unreachable broker degrades cleanly (returns false).
        let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_addr = closed_listener.local_addr().unwrap();
        drop(closed_listener);
        assert!(
            !pre_register_harness_session(
                Harness::Codex,
                closed_addr,
                ws,
                "codex-offline",
                RegisterMode::OnDemand,
                LaunchPreRegisterContext {
                    state_dir: Some(state_dir.path()),
                    conversation_id: None,
                    metadata: &empty_meta,
                },
            )
            .await
        );
    }

    fn render_launch_dry_run_from_cli(
        args: &[&str],
        workspace: &Path,
        inherited_name: Option<&str>,
        inherited_mode: Option<RegisterMode>,
        pre_registration_enabled: bool,
    ) -> String {
        use clap::Parser;

        use crate::cli::{Cli, Command};

        let mut argv = Vec::with_capacity(args.len() + 1);
        argv.push("agentelegraph");
        argv.extend_from_slice(args);
        let cli = Cli::try_parse_from(argv).expect("launch CLI args must parse");
        let Some(Command::Launch {
            harness,
            bin,
            name,
            mode,
            dry_run,
            extra_args,
            ..
        }) = cli.command
        else {
            panic!("expected launch subcommand");
        };
        assert!(dry_run, "test helper expects --dry-run");
        let effective_mode = mode
            .map(RegisterMode::from)
            .or(inherited_mode)
            .unwrap_or(RegisterMode::Listen);
        let inputs = resolve_launch_inputs(
            Harness::from(harness),
            name.as_deref(),
            inherited_name,
            workspace,
            &extra_args,
        );
        let final_name = inputs.initial_name.clone();
        let spec = build_launch_spec_from_inputs_with_options(
            inputs,
            final_name,
            effective_mode,
            bin.as_deref(),
            LaunchPromptOptions {
                pre_registration_enabled,
                pre_registered_before_exec: false,
            },
        );
        format_shell_command_with_env(&spec.env, &spec.program, &spec.args).unwrap()
    }

    #[test]
    fn launch_dry_run_matrix_covers_bin_override_session_title_reentry_resume_and_continue() {
        let ws = Path::new("/tmp/demo-repo");

        // 1. `--bin` override + `--name` + extra args.
        assert_eq!(
            render_launch_dry_run_from_cli(
                &[
                    "launch",
                    "agy",
                    "--bin",
                    "/opt/wrappers/agy-env",
                    "--name",
                    "demo-session",
                    "--dry-run",
                    "--",
                    "--model",
                    "fast",
                ],
                ws,
                None,
                None,
                true,
            ),
            "AGENTELEGRAPH_LAUNCH_MODE=listen AGENTELEGRAPH_LAUNCH_NAME=demo-session /opt/wrappers/agy-env --model fast --prompt-interactive '/agentelegraph register as \"demo-session\"\n> (from --session-title; to change later, /rename and re-run /agentelegraph register)'"
        );

        // 2. `--session-title` before `--`, after `--`, and Claude native `--name`.
        assert_eq!(
            render_launch_dry_run_from_cli(
                &[
                    "launch",
                    "agy",
                    "--bin",
                    "/opt/wrappers/agy-env",
                    "--session-title",
                    "My Task",
                    "--dry-run",
                ],
                ws,
                None,
                None,
                true,
            ),
            "AGENTELEGRAPH_LAUNCH_MODE=listen AGENTELEGRAPH_LAUNCH_NAME='My Task' /opt/wrappers/agy-env --prompt-interactive '/agentelegraph register as \"My Task\"\n> (from --session-title; to change later, /rename and re-run /agentelegraph register)'"
        );
        assert_eq!(
            render_launch_dry_run_from_cli(
                &[
                    "launch",
                    "--dry-run",
                    "agy",
                    "--",
                    "--session-title",
                    "My Task",
                ],
                ws,
                None,
                None,
                true,
            ),
            "AGENTELEGRAPH_LAUNCH_MODE=listen AGENTELEGRAPH_LAUNCH_NAME='My Task' agy --prompt-interactive '/agentelegraph register as \"My Task\"\n> (from --session-title; to change later, /rename and re-run /agentelegraph register)'"
        );
        assert_eq!(
            render_launch_dry_run_from_cli(
                &["launch", "--dry-run", "claude", "--", "--name", "My Task"],
                ws,
                None,
                None,
                true,
            ),
            "AGENTELEGRAPH_LAUNCH_MODE=listen AGENTELEGRAPH_LAUNCH_NAME='My Task' claude --name 'My Task' '/agentelegraph register as \"My Task\"\n> (from --session-title; to change later, /rename and re-run /agentelegraph register)'"
        );

        // 3. Wrapper re-entry preserves inherited env name and avoids duplicate prompt.
        let reentry = render_launch_dry_run_from_cli(
            &[
                "launch",
                "--dry-run",
                "--bin",
                "/opt/wrappers/agy-env",
                "agy",
                "--",
                "--prompt-interactive",
                "/agentelegraph register as \"git-marshal\"",
            ],
            Path::new("/tmp/add-c-flag"),
            Some("git-marshal"),
            Some(RegisterMode::Listen),
            true,
        );
        assert_eq!(
            reentry,
            "AGENTELEGRAPH_LAUNCH_MODE=listen AGENTELEGRAPH_LAUNCH_NAME=git-marshal /opt/wrappers/agy-env --prompt-interactive '/agentelegraph register as \"git-marshal\"'"
        );
        assert_eq!(reentry.matches("--prompt-interactive").count(), 1);
        assert!(!reentry.contains("add-c-flag"));

        // 4. `agy -- --conversation=...` and `--conversation ...` are recognized as resume.
        for extra in [
            vec!["--conversation=conv-direct-1"],
            vec!["--conversation", "conv-direct-2"],
        ] {
            let mut args = vec!["launch", "--dry-run", "agy", "--"];
            args.extend(extra);
            let out = render_launch_dry_run_from_cli(&args, ws, None, None, true);
            assert!(
                !out.contains("AGENTELEGRAPH_LAUNCH_NAME="),
                "resuming via --conversation must not force AGENTELEGRAPH_LAUNCH_NAME: {out:?}"
            );
            assert!(
                out.contains("preserving resumed session title"),
                "resuming via --conversation must preserve resumed session title: {out:?}"
            );
        }

        // 5. Workspace default hint mentions `--session-title` and `--no-agentelegraph`.
        assert_eq!(
            render_launch_dry_run_from_cli(&["launch", "--dry-run", "agy"], ws, None, None, true),
            "AGENTELEGRAPH_LAUNCH_MODE=listen AGENTELEGRAPH_LAUNCH_NAME=demo-repo agy --prompt-interactive '/agentelegraph register as \"demo-repo\"\n> (defaulted from workspace directory; pass --session-title \"<name>\" | --no-agentelegraph at launch, or cancel, /rename, and re-run /agentelegraph register)'"
        );

        // 6. `--continue` / `-c` across agy, claude, and opencode (listen, legacy opencode, on-demand).
        let continue_ws = Path::new("/tmp/demo-continue-ws");
        for harness in ["agy", "claude", "opencode"] {
            for flag in ["--continue", "-c"] {
                let out = render_launch_dry_run_from_cli(
                    &["launch", "--dry-run", harness, "--", flag],
                    continue_ws,
                    None,
                    None,
                    true,
                );
                assert!(
                    out.contains(&format!(" {flag}")),
                    "expected {harness} to forward {flag}, got: {out:?}"
                );
                assert!(!out.contains("AGENTELEGRAPH_LAUNCH_NAME="));
                assert!(!out.contains("--name"));
                assert!(!out.contains("demo-continue-ws"));
                if matches!(harness, "agy" | "claude") {
                    assert!(out.contains("preserving resumed session title"));
                }
            }
        }

        let oc_legacy = render_launch_dry_run_from_cli(
            &["launch", "--dry-run", "opencode", "--", "--continue"],
            continue_ws,
            None,
            None,
            false,
        );
        assert!(oc_legacy.contains("opencode --continue --prompt "));
        assert!(oc_legacy.contains("preserving resumed session title"));
        assert!(!oc_legacy.contains("AGENTELEGRAPH_LAUNCH_NAME=") && !oc_legacy.contains("--name"));

        for harness in ["agy", "claude", "opencode"] {
            let out = render_launch_dry_run_from_cli(
                &[
                    "launch",
                    "--dry-run",
                    "--mode",
                    "on-demand",
                    harness,
                    "--",
                    "--continue",
                ],
                continue_ws,
                None,
                None,
                true,
            );
            assert_eq!(
                out,
                format!("AGENTELEGRAPH_LAUNCH_MODE=on-demand {harness} --continue"),
                "unexpected on-demand --continue dry-run for {harness}"
            );
        }
    }

    #[test]
    fn fresh_nested_codex_launch_scrubs_codex_thread_id_while_resume_preserves_it() {
        use std::ffi::OsStr;

        use agentelegraph::core::env::ENV_CODEX_THREAD_ID;
        use agentelegraph::launch::build_launch_command;

        let ws = Path::new("/tmp/codex-nested");
        let parent_identity = CodexSessionIdentity {
            conversation_id: Some("thr-parent-123".to_owned()),
            rollout_path: Some(std::path::PathBuf::from("/tmp/codex/parent-rollout.jsonl")),
        };

        // 1. Fresh non-resume Codex launch ignores parent Codex identity during pre-register
        //    and removes CODEX_THREAD_ID from the child process environment.
        assert_eq!(
            resolve_codex_pre_register_identity(false, || Some(parent_identity.clone())),
            None
        );
        let fresh_spec = build_launch_spec(
            Harness::Codex,
            Some("child-codex"),
            ws,
            RegisterMode::OnDemand,
            &[],
            None,
        );
        assert_eq!(fresh_spec.env_remove, vec![ENV_CODEX_THREAD_ID.to_owned()]);
        let fresh_cmd = build_launch_command(&fresh_spec, false);
        assert!(
            fresh_cmd
                .get_envs()
                .any(|(k, v)| k == OsStr::new(ENV_CODEX_THREAD_ID) && v.is_none()),
            "fresh Codex launch must remove inherited CODEX_THREAD_ID"
        );

        let direct_fresh_spec = build_direct_launch_spec(Harness::Codex, &[], None);
        assert_eq!(
            direct_fresh_spec.env_remove,
            vec![ENV_CODEX_THREAD_ID.to_owned()]
        );

        // 2. Resumed Codex launch preserves inherited CODEX_THREAD_ID and identity lookup.
        assert_eq!(
            resolve_codex_pre_register_identity(true, || Some(parent_identity.clone())),
            Some(parent_identity)
        );
        let resume_args = vec!["--resume".to_owned()];
        let resumed_spec = build_launch_spec(
            Harness::Codex,
            None,
            ws,
            RegisterMode::OnDemand,
            &resume_args,
            None,
        );
        assert!(resumed_spec.env_remove.is_empty());
        let resumed_cmd = build_launch_command(&resumed_spec, false);
        assert!(
            !resumed_cmd
                .get_envs()
                .any(|(k, v)| k == OsStr::new(ENV_CODEX_THREAD_ID) && v.is_none()),
            "resumed Codex launch must preserve CODEX_THREAD_ID"
        );

        // 3. Non-Codex harnesses never scrub CODEX_THREAD_ID.
        for harness in [
            Harness::Antigravity,
            Harness::ClaudeCode,
            Harness::Grok,
            Harness::OpenCode,
        ] {
            let spec =
                build_launch_spec(harness, Some("peer"), ws, RegisterMode::Listen, &[], None);
            assert!(
                !spec.env_remove.iter().any(|k| k == ENV_CODEX_THREAD_ID),
                "{harness:?} should not scrub CODEX_THREAD_ID"
            );
        }
    }

    #[test]
    fn launch_grok_scrubs_grok_session_id_on_fresh_preserves_resumed_title_and_handles_pre_register()
     {
        use std::ffi::OsStr;

        use agentelegraph::core::env::ENV_GROK_SESSION_ID;
        use agentelegraph::launch::{build_launch_command, build_launch_spec};

        let ws = Path::new("/tmp/grok-repo");

        // 1. Fresh launch dry-run appends register prompt positionally and scrubs GROK_SESSION_ID.
        let fresh_dry_run = render_launch_dry_run_from_cli(
            &["launch", "--dry-run", "grok", "--name", "grok-alpha"],
            ws,
            None,
            None,
            true,
        );
        assert_eq!(
            fresh_dry_run,
            "AGENTELEGRAPH_LAUNCH_MODE=listen AGENTELEGRAPH_LAUNCH_NAME=grok-alpha grok '/agentelegraph register as \"grok-alpha\"\n> (from --session-title; to change later, /rename and re-run /agentelegraph register)'"
        );

        let fresh_spec = build_launch_spec(
            Harness::Grok,
            Some("grok-alpha"),
            ws,
            RegisterMode::Listen,
            &[],
            None,
        );
        assert_eq!(fresh_spec.env_remove, vec![ENV_GROK_SESSION_ID.to_owned()]);
        let fresh_cmd = build_launch_command(&fresh_spec, false);
        assert!(
            fresh_cmd
                .get_envs()
                .any(|(k, v)| k == OsStr::new(ENV_GROK_SESSION_ID) && v.is_none()),
            "fresh Grok launch must scrub inherited GROK_SESSION_ID"
        );

        let direct_fresh = build_direct_launch_spec(Harness::Grok, &[], None);
        assert_eq!(
            direct_fresh.env_remove,
            vec![ENV_GROK_SESSION_ID.to_owned()]
        );

        // 2. Resumed launch (-c, --continue, -r, --resume) preserves resumed title and GROK_SESSION_ID.
        for flag in ["-c", "--continue", "-r", "--resume"] {
            let resumed_dry_run = render_launch_dry_run_from_cli(
                &["launch", "--dry-run", "grok", "--", flag],
                ws,
                None,
                None,
                true,
            );
            assert!(
                resumed_dry_run.contains(&format!(" {flag} ")),
                "expected grok dry-run to forward {flag}, got: {resumed_dry_run:?}"
            );
            assert!(!resumed_dry_run.contains("AGENTELEGRAPH_LAUNCH_NAME="));
            assert!(resumed_dry_run.contains("preserving resumed session title"));

            let resumed_spec = build_launch_spec(
                Harness::Grok,
                None,
                ws,
                RegisterMode::Listen,
                &[flag.to_owned()],
                None,
            );
            assert!(
                resumed_spec.env_remove.is_empty(),
                "resumed Grok launch ({flag}) must preserve GROK_SESSION_ID"
            );
        }

        // 3. Pre-registered Grok launch emits minimal listen hint and omits prompt for on-demand/send-only.
        let inputs = resolve_launch_inputs(Harness::Grok, Some("grok-pre"), None, ws, &[]);
        let final_name = inputs.initial_name.clone();
        let listen_pre = build_launch_spec_from_inputs_with_options(
            inputs.clone(),
            final_name.clone(),
            RegisterMode::Listen,
            None,
            LaunchPromptOptions {
                pre_registration_enabled: true,
                pre_registered_before_exec: true,
            },
        );
        assert_eq!(listen_pre.args.len(), 1);
        assert!(listen_pre.args[0].contains("grok-pre"));
        assert!(listen_pre.args[0].contains("call `wait`"));
        assert!(!listen_pre.args[0].contains("/agentelegraph register"));

        for mode in [RegisterMode::OnDemand, RegisterMode::SendOnly] {
            let quiet_pre = build_launch_spec_from_inputs_with_options(
                inputs.clone(),
                final_name.clone(),
                mode,
                None,
                LaunchPromptOptions {
                    pre_registration_enabled: true,
                    pre_registered_before_exec: true,
                },
            );
            assert!(
                quiet_pre.args.is_empty(),
                "pre-registered Grok in {mode:?} should omit startup prompt, got: {:?}",
                quiet_pre.args
            );
        }
    }

    #[tokio::test]
    async fn grok_pre_register_caches_credentials_under_grok_state_dir() {
        use agentelegraph::broker::BrokerService;
        use agentelegraph::config::load_config;
        use agentelegraph::server::build_router;
        use agentelegraph::storage::InMemoryStore;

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

        let state_root = tempfile::tempdir().unwrap();
        let grok_state_dir =
            agentelegraph::hooks::state_store::harness_state_dir(state_root.path(), Harness::Grok);
        assert!(grok_state_dir.ends_with("grok"));
        let ws = Path::new("/tmp/grok-repo");
        let meta = BTreeMap::from([("tmux_pane".to_owned(), "%7".to_owned())]);

        assert!(
            pre_register_harness_session(
                Harness::Grok,
                addr,
                ws,
                "grok-alpha",
                RegisterMode::Listen,
                LaunchPreRegisterContext {
                    state_dir: Some(&grok_state_dir),
                    conversation_id: None,
                    metadata: &meta,
                },
            )
            .await
        );

        let cached = load_credential_in_dir(&grok_state_dir, "grok-alpha").unwrap();
        assert_eq!(cached.session_id.as_deref(), Some("grok-alpha"));
        assert_eq!(cached.vendor.as_deref(), Some("grok"));
        assert_eq!(cached.mode.as_deref(), Some("listen"));
        assert!(
            cached
                .session_secret
                .as_deref()
                .is_some_and(|s| !s.is_empty())
        );

        server.abort();
    }
}
