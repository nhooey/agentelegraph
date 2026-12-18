use std::path::Path;
use std::process::Command;
use std::time::Duration;

use agentelegraph::client::BrokerClient;
use agentelegraph::core::Harness;
use agentelegraph::core::env::{
    ENV_AGY_WRAPPED, ENV_LAUNCH_SYNC_MUX_TITLE, ENV_REGISTER_TIMING_DIR, ENV_SERVER_PORT_OVERRIDE,
    ENV_URL, SCRUBBED_ROLE_ENV_VARS,
};
use agentelegraph::util::fs::ensure_owner_only_dir;
use agentelegraph::util::path::find_on_path;
use agentelegraph::util::{format_shell_command, pick_ephemeral_loopback_port};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::cli::{
    Backend, DriverError, EXIT_FAIL, EXIT_USAGE, PeerHarness, RoleLaunchArgs, RunConfig, Scenario,
    TransportArg,
};
use crate::live_verify::{
    matches_agy_thought_prompt, matches_ink_bypass_prompt, matches_ink_option,
    matches_ink_trust_prompt,
};
use crate::mux_tmux;
use crate::state::{
    DesiredPeerSpec, DesiredSpec, OpStatus, PeerStartupTiming, PlanSummary, build_plan,
    compute_desired_spec, elapsed_ms, mux_observe_for, observe_state, pid_is_alive,
    read_broker_port, read_pid_file, render_plan_human, require_broker_bin_ready,
    session_is_listening, to_pretty_json,
};

const EMBEDDED_SKILL_MD: &str = include_str!("../../../skills/agentelegraph/SKILL.md");
const EMBEDDED_AGY_MCP_CONFIG: &str = include_str!("../../../plugins/antigravity/mcp_config.json");
const EMBEDDED_AGY_HOOKS: &str = include_str!("../../../plugins/antigravity/hooks.json");
const EMBEDDED_CLAUDE_PLUGIN_JSON: &str =
    include_str!("../../../plugins/claude/.claude-plugin/plugin.json");
const EMBEDDED_CLAUDE_MCP_JSON: &str = include_str!("../../../plugins/claude/.mcp.json");
const EMBEDDED_CLAUDE_HOOKS: &str = include_str!("../../../plugins/claude/hooks/hooks.json");
const EMBEDDED_CODEX_PLUGIN_JSON: &str =
    include_str!("../../../plugins/codex/.codex-plugin/plugin.json");
const EMBEDDED_CODEX_MCP_JSON: &str = include_str!("../../../plugins/codex/.mcp.json");
const EMBEDDED_OPENCODE_PLUGIN_TS: &str =
    include_str!("../../../plugins/opencode/agentelegraph.ts");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OpOutcome {
    Applied,
    Skipped,
    SkippedDependencyFailed,
    Failed,
    TimedOut,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ApplyOpResult {
    pub(crate) id: String,
    pub(crate) outcome: OpOutcome,
    pub(crate) duration_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ApplyReport {
    pub(crate) run_id: String,
    pub(crate) backend: Backend,
    pub(crate) scenario: Scenario,
    pub(crate) transport: TransportArg,
    pub(crate) converged: bool,
    pub(crate) total_apply_ms: u64,
    pub(crate) operations: Vec<ApplyOpResult>,
    pub(crate) peer_startup: Vec<PeerStartupTiming>,
    pub(crate) summary: PlanSummary,
}

/// Executes the hidden `_role-launch` subcommand inside a mux pane:
/// scrubs parent-agent and mux env vars, records PID, sets cwd, and execs target.
pub(crate) fn run_role_launch(args: RoleLaunchArgs) -> u8 {
    let Some((program, rest)) = args.command.split_first() else {
        eprintln!("_role-launch: target command after -- is required");
        return EXIT_USAGE;
    };

    if let Err(err) = std::fs::write(&args.pid_file, format!("{}\n", std::process::id())) {
        eprintln!(
            "_role-launch: failed to write pid file {}: {err}",
            args.pid_file.display()
        );
        return EXIT_FAIL;
    }

    if let Err(err) = std::env::set_current_dir(&args.work_dir) {
        eprintln!(
            "_role-launch: failed to chdir to {}: {err}",
            args.work_dir.display()
        );
        return EXIT_FAIL;
    }

    let mut cmd = Command::new(program);
    cmd.args(rest);
    for key in SCRUBBED_ROLE_ENV_VARS {
        cmd.env_remove(key);
    }
    for entry in &args.envs {
        if let Some((k, v)) = entry.split_once('=') {
            cmd.env(k, v);
        } else {
            cmd.env(entry, "");
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = cmd.exec();
        eprintln!("_role-launch: exec {program} failed: {err}");
        EXIT_FAIL
    }
    #[cfg(not(unix))]
    {
        match cmd.status() {
            Ok(status) => u8::try_from(status.code().unwrap_or(1)).unwrap_or(EXIT_FAIL),
            Err(err) => {
                eprintln!("_role-launch: spawn {program} failed: {err}");
                EXIT_FAIL
            }
        }
    }
}

fn read_asset(relative_path: &str, embedded: &str) -> String {
    if let Ok(override_dir) = std::env::var("AGENTELEGRAPH_MUX_E2E_ASSETS_DIR") {
        let candidate = Path::new(&override_dir).join(relative_path);
        if let Ok(content) = std::fs::read_to_string(&candidate) {
            return content;
        }
    }
    embedded.to_owned()
}

pub(crate) fn rewrite_hooks_json(value: Value, prefix: &str) -> Value {
    match value {
        Value::Object(mut map) => {
            for (_, v) in &mut map {
                let taken = std::mem::replace(v, Value::Null);
                *v = rewrite_hooks_json(taken, prefix);
            }
            if let Some(Value::String(cmd)) = map.get("command")
                && let Some(rest) = cmd.strip_prefix("agentelegraph hook")
            {
                map.insert(
                    "command".to_owned(),
                    Value::String(format!("{prefix}{rest}")),
                );
            }
            Value::Object(map)
        }
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| rewrite_hooks_json(item, prefix))
                .collect(),
        ),
        other @ (Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_)) => other,
    }
}

fn rewrite_hooks_str(raw_json: &str, broker_bin: &str) -> Result<String, DriverError> {
    let parsed: Value = serde_json::from_str(raw_json)
        .map_err(|err| DriverError::Runtime(format!("parse hooks JSON template: {err}")))?;
    let hook_prefix = format_shell_command(broker_bin, &["hook".to_owned()]);
    let rewritten = rewrite_hooks_json(parsed, &hook_prefix);
    to_pretty_json(&rewritten)
}

fn create_symlink_force(target: &Path, link_path: &Path) -> Result<(), DriverError> {
    if link_path.symlink_metadata().is_ok() {
        let _ = std::fs::remove_file(link_path);
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link_path).map_err(|err| {
            DriverError::Runtime(format!(
                "symlink {} -> {}: {err}",
                link_path.display(),
                target.display()
            ))
        })
    }
    #[cfg(not(unix))]
    {
        std::fs::copy(target, link_path).map(|_| ()).map_err(|err| {
            DriverError::Runtime(format!(
                "copy {} -> {}: {err}",
                target.display(),
                link_path.display()
            ))
        })
    }
}

fn current_driver_exe() -> Result<std::path::PathBuf, DriverError> {
    std::env::current_exe()
        .map_err(|err| DriverError::Runtime(format!("resolve current executable path: {err}")))
}

async fn mux_ensure_session(cfg: &RunConfig) -> Result<(), DriverError> {
    match cfg.backend {
        Backend::Tmux => mux_tmux::ensure_session(&cfg.run_id, &cfg.run_dir),
    }
}

pub(crate) async fn mux_ensure_pane(
    cfg: &RunConfig,
    role: &str,
    work_dir: &Path,
    command: &[String],
) -> Result<(), DriverError> {
    match cfg.backend {
        Backend::Tmux => mux_tmux::ensure_pane(&cfg.run_id, role, work_dir, command),
    }
}

pub(crate) fn mux_capture_screen(cfg: &RunConfig, role: &str) -> Result<String, DriverError> {
    match cfg.backend {
        Backend::Tmux => mux_tmux::capture_screen(&cfg.run_id, role),
    }
}

pub(crate) async fn mux_send_line(
    cfg: &RunConfig,
    role: &str,
    text: &str,
) -> Result<(), DriverError> {
    match cfg.backend {
        Backend::Tmux => {
            let enter_delay = match cfg.scenario {
                Scenario::Mock => Duration::ZERO,
                Scenario::Live => Duration::from_millis(50),
            };
            mux_tmux::send_line(&cfg.run_id, role, text, enter_delay).await
        }
    }
}

pub(crate) fn mux_send_key(cfg: &RunConfig, role: &str, key: &str) -> Result<(), DriverError> {
    match cfg.backend {
        Backend::Tmux => mux_tmux::send_key(&cfg.run_id, role, key),
    }
}

fn mux_require_bin(backend: Backend) -> Result<(), DriverError> {
    match backend {
        Backend::Tmux => mux_tmux::require_bin(),
    }
}

fn op_ensure_workspace(
    cfg: &RunConfig,
    desired: &DesiredSpec,
    broker_bin_path: &Path,
) -> Result<(), DriverError> {
    create_private_dir(&cfg.run_dir)?;
    for dir in [
        cfg.run_dir.join("bin"),
        cfg.run_dir.join("pids"),
        cfg.run_dir.join("logs"),
        cfg.run_dir.join("config"),
        cfg.run_dir.join("register-timing"),
        desired.broker.work_dir.clone(),
    ] {
        std::fs::create_dir_all(&dir)
            .map_err(|err| DriverError::Runtime(format!("create dir {}: {err}", dir.display())))?;
    }

    create_symlink_force(broker_bin_path, &desired.broker.launcher_path)?;
    create_symlink_force(broker_bin_path, &cfg.run_dir.join("bin/agentelegraph"))?;

    if read_broker_port(&cfg.run_dir).is_none() {
        let port = pick_ephemeral_loopback_port().map_err(|err| {
            DriverError::Runtime(format!("allocate ephemeral loopback port: {err}"))
        })?;
        std::fs::write(cfg.run_dir.join("broker.port"), format!("{port}\n"))
            .map_err(|err| DriverError::Runtime(format!("write broker.port: {err}")))?;
    }

    let desired_json = to_pretty_json(desired)?;
    std::fs::write(
        cfg.run_dir.join("desired.json"),
        format!("{desired_json}\n"),
    )
    .map_err(|err| DriverError::Runtime(format!("write desired.json: {err}")))?;
    Ok(())
}

pub(crate) async fn op_ensure_pane_broker(
    cfg: &RunConfig,
    desired: &DesiredSpec,
) -> Result<(), DriverError> {
    let port = read_broker_port(&cfg.run_dir)
        .ok_or_else(|| DriverError::Runtime("broker.port missing".to_owned()))?;
    let driver_exe = current_driver_exe()?;
    let timing_dir = cfg.run_dir.join("register-timing");
    let command = vec![
        driver_exe.display().to_string(),
        "_role-launch".to_owned(),
        "--pid-file".to_owned(),
        desired.broker.pid_file.display().to_string(),
        "--work-dir".to_owned(),
        desired.broker.work_dir.display().to_string(),
        "--env".to_owned(),
        format!("{ENV_REGISTER_TIMING_DIR}={}", timing_dir.display()),
        "--".to_owned(),
        desired.broker.launcher_path.display().to_string(),
        "serve".to_owned(),
        "--host".to_owned(),
        "127.0.0.1".to_owned(),
        "--port".to_owned(),
        port.to_string(),
        "--db-path".to_owned(),
        desired.db_path.display().to_string(),
        "--log-level".to_owned(),
        "info".to_owned(),
    ];

    mux_ensure_pane(cfg, "broker", &desired.broker.work_dir, &command).await?;

    let deadline = Instant::now() + Duration::from_secs(cfg.timeout_seconds);
    let pid_file = desired.broker.pid_file.as_path();
    loop {
        if let Some(pid) = read_pid_file(pid_file)
            && pid_is_alive(pid)
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(DriverError::Timeout(format!(
                "timed out waiting for broker PID file {}",
                pid_file.display()
            )));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

pub(crate) async fn op_ensure_broker_ready(
    cfg: &RunConfig,
    desired: &DesiredSpec,
) -> Result<(), DriverError> {
    let port = read_broker_port(&cfg.run_dir)
        .ok_or_else(|| DriverError::Runtime("broker.port missing".to_owned()))?;
    let db_path = desired.db_path.as_path();
    let base_url = format!("http://127.0.0.1:{port}");
    let client = BrokerClient::from_base_url(base_url, Duration::from_secs(2))
        .map_err(|err| DriverError::Runtime(err.to_string()))?;
    let deadline = Instant::now() + Duration::from_secs(cfg.timeout_seconds);
    let mut poll_delay = Duration::from_millis(25);

    loop {
        if let Ok(reply) = client.healthz().await
            && reply.is_healthy()
            && db_path.is_file()
        {
            return Ok(());
        }
        let mux_obs = mux_observe_for(cfg);
        if mux_obs
            .panes
            .iter()
            .any(|p| p.role == "broker" && !p.liveness.is_alive())
        {
            if let Ok(screen) = mux_capture_screen(cfg, "broker") {
                eprintln!("{screen}");
            }
            return Err(DriverError::Runtime(
                "broker pane exited unexpectedly before becoming healthy".to_owned(),
            ));
        }
        if Instant::now() >= deadline {
            if let Ok(screen) = mux_capture_screen(cfg, "broker") {
                eprintln!("{screen}");
            }
            return Err(DriverError::Timeout(format!(
                "timed out waiting for broker /healthz on 127.0.0.1:{port}"
            )));
        }
        tokio::time::sleep(poll_delay).await;
        poll_delay = (poll_delay * 2).min(Duration::from_millis(200));
    }
}

fn create_private_dir(path: &Path) -> Result<(), DriverError> {
    ensure_owner_only_dir(path).map_err(|err| {
        DriverError::Runtime(format!("create owner-only dir {}: {err}", path.display()))
    })
}

pub(crate) fn peer_xdg_state_dir(run_dir: &Path, role: &str) -> std::path::PathBuf {
    run_dir.join(format!("xdg-state-{role}"))
}

pub(crate) fn peer_xdg_cache_dir(run_dir: &Path, role: &str) -> std::path::PathBuf {
    run_dir.join(format!("xdg-cache-{role}"))
}

pub(crate) fn peer_mock_state_file(run_dir: &Path, role: &str) -> std::path::PathBuf {
    run_dir.join(format!("config/mock-state-{role}.json"))
}

pub(crate) fn codex_mcp_config_override(
    transport: TransportArg,
    broker_bin: &str,
    mcp_url: &str,
) -> Result<String, DriverError> {
    match transport {
        TransportArg::DirectHttp => {
            let quoted_url = serde_json::to_string(mcp_url)
                .map_err(|err| DriverError::Runtime(err.to_string()))?;
            Ok(format!("mcp_servers.agentelegraph.url={quoted_url}"))
        }
        TransportArg::StdioProxy => {
            let quoted_bin = serde_json::to_string(broker_bin)
                .map_err(|err| DriverError::Runtime(err.to_string()))?;
            let proxy_args = agentelegraph::setup::proxy_args_for_broker_url(mcp_url);
            let args_toml = serde_json::to_string(&proxy_args)
                .map_err(|err| DriverError::Runtime(err.to_string()))?;
            Ok(format!(
                "mcp_servers.agentelegraph={{command={quoted_bin},args={args_toml}}}"
            ))
        }
    }
}

fn op_ensure_config_peer(
    cfg: &RunConfig,
    peer: &DesiredPeerSpec,
    broker_bin: &str,
) -> Result<(), DriverError> {
    let port = read_broker_port(&cfg.run_dir)
        .ok_or_else(|| DriverError::Runtime("broker.port missing".to_owned()))?;
    let mcp_url = format!("http://127.0.0.1:{port}/mcp");
    let work_dir = peer.work_dir.as_path();
    let work_dir_str = work_dir.display().to_string();
    let setup_transport = cfg.transport.to_setup_mode();

    std::fs::create_dir_all(work_dir).map_err(|err| {
        DriverError::Runtime(format!("create work_dir {}: {err}", work_dir.display()))
    })?;

    if cfg.scenario == Scenario::Live {
        if !work_dir.join(".git").is_dir() {
            let out = Command::new("git")
                .args(["-C", &work_dir_str, "init", "--quiet"])
                .output()
                .map_err(|err| DriverError::Runtime(format!("git init {work_dir_str}: {err}")))?;
            if !out.status.success() {
                return Err(DriverError::Runtime(format!(
                    "git init failed in {work_dir_str}: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                )));
            }
        }

        create_private_dir(&peer_xdg_state_dir(&cfg.run_dir, &peer.role))?;
        create_private_dir(&peer_xdg_cache_dir(&cfg.run_dir, &peer.role))?;

        let skill_md = read_asset("skills/agentelegraph/SKILL.md", EMBEDDED_SKILL_MD);
        match peer.harness {
            PeerHarness::Live(Harness::Antigravity) => {
                // Stage under `.agents/plugins/agentelegraph` so workspace plugin precedence
                // shadows any globally installed `agentelegraph` plugin (preventing duplicate
                // MCP servers and stale global hook binaries during live runs).
                let pdir = work_dir.join(".agents/plugins/agentelegraph");
                std::fs::create_dir_all(pdir.join("skills/agentelegraph"))
                    .map_err(|err| DriverError::Runtime(err.to_string()))?;
                std::fs::write(
                    pdir.join("plugin.json"),
                    to_pretty_json(&json!({"name": "agentelegraph", "version": "0.1.0"}))?,
                )
                .map_err(|err| DriverError::Runtime(err.to_string()))?;

                let mcp_raw = read_asset(
                    "plugins/antigravity/mcp_config.json",
                    EMBEDDED_AGY_MCP_CONFIG,
                );
                let rendered_mcp = agentelegraph::setup::render_mcp_config(
                    &mcp_raw,
                    broker_bin,
                    &mcp_url,
                    setup_transport,
                );
                std::fs::write(pdir.join("mcp_config.json"), rendered_mcp)
                    .map_err(|err| DriverError::Runtime(err.to_string()))?;

                let hooks_raw = read_asset("plugins/antigravity/hooks.json", EMBEDDED_AGY_HOOKS);
                std::fs::write(
                    pdir.join("hooks.json"),
                    rewrite_hooks_str(&hooks_raw, broker_bin)?,
                )
                .map_err(|err| DriverError::Runtime(err.to_string()))?;

                std::fs::write(pdir.join("skills/agentelegraph/SKILL.md"), &skill_md)
                    .map_err(|err| DriverError::Runtime(err.to_string()))?;
            }
            PeerHarness::Live(Harness::ClaudeCode) => {
                let cdir = cfg.run_dir.join(format!("plugins/claude-{}", peer.role));
                for d in [
                    cdir.join(".claude-plugin"),
                    cdir.join("hooks"),
                    cdir.join("skills/agentelegraph"),
                ] {
                    std::fs::create_dir_all(&d)
                        .map_err(|err| DriverError::Runtime(err.to_string()))?;
                }
                let mcp_raw = read_asset("plugins/claude/.mcp.json", EMBEDDED_CLAUDE_MCP_JSON);
                let rendered_mcp = agentelegraph::setup::render_mcp_config(
                    &mcp_raw,
                    broker_bin,
                    &mcp_url,
                    setup_transport,
                );
                std::fs::write(
                    cfg.run_dir
                        .join(format!("config/claude-mcp-{}.json", peer.role)),
                    rendered_mcp,
                )
                .map_err(|err| DriverError::Runtime(err.to_string()))?;

                let plugin_json = read_asset(
                    "plugins/claude/.claude-plugin/plugin.json",
                    EMBEDDED_CLAUDE_PLUGIN_JSON,
                );
                std::fs::write(cdir.join(".claude-plugin/plugin.json"), plugin_json)
                    .map_err(|err| DriverError::Runtime(err.to_string()))?;

                let hooks_raw =
                    read_asset("plugins/claude/hooks/hooks.json", EMBEDDED_CLAUDE_HOOKS);
                std::fs::write(
                    cdir.join("hooks/hooks.json"),
                    rewrite_hooks_str(&hooks_raw, broker_bin)?,
                )
                .map_err(|err| DriverError::Runtime(err.to_string()))?;

                std::fs::write(cdir.join("skills/agentelegraph/SKILL.md"), &skill_md)
                    .map_err(|err| DriverError::Runtime(err.to_string()))?;
            }
            PeerHarness::Live(Harness::Codex) => {
                let xdir = work_dir.join(".codex/plugins/agentelegraph-e2e");
                std::fs::create_dir_all(xdir.join(".codex-plugin"))
                    .map_err(|err| DriverError::Runtime(err.to_string()))?;
                std::fs::create_dir_all(xdir.join("skills/agentelegraph"))
                    .map_err(|err| DriverError::Runtime(err.to_string()))?;

                let plugin_json = read_asset(
                    "plugins/codex/.codex-plugin/plugin.json",
                    EMBEDDED_CODEX_PLUGIN_JSON,
                );
                std::fs::write(xdir.join(".codex-plugin/plugin.json"), plugin_json)
                    .map_err(|err| DriverError::Runtime(err.to_string()))?;

                let mcp_raw = read_asset("plugins/codex/.mcp.json", EMBEDDED_CODEX_MCP_JSON);
                let rendered_mcp = agentelegraph::setup::render_mcp_config(
                    &mcp_raw,
                    broker_bin,
                    &mcp_url,
                    setup_transport,
                );
                std::fs::write(xdir.join(".mcp.json"), rendered_mcp)
                    .map_err(|err| DriverError::Runtime(err.to_string()))?;

                std::fs::write(xdir.join("skills/agentelegraph/SKILL.md"), &skill_md)
                    .map_err(|err| DriverError::Runtime(err.to_string()))?;
            }
            PeerHarness::Live(Harness::OpenCode) => {
                let odir = work_dir.join(".opencode");
                std::fs::create_dir_all(odir.join("plugins"))
                    .map_err(|err| DriverError::Runtime(err.to_string()))?;
                std::fs::create_dir_all(odir.join("skills/agentelegraph"))
                    .map_err(|err| DriverError::Runtime(err.to_string()))?;

                let plugin_ts = read_asset(
                    "plugins/opencode/agentelegraph.ts",
                    EMBEDDED_OPENCODE_PLUGIN_TS,
                );
                std::fs::write(odir.join("plugins/agentelegraph.ts"), plugin_ts)
                    .map_err(|err| DriverError::Runtime(err.to_string()))?;
                std::fs::write(odir.join("skills/agentelegraph/SKILL.md"), &skill_md)
                    .map_err(|err| DriverError::Runtime(err.to_string()))?;
                std::fs::write(
                    cfg.run_dir
                        .join(format!("config/opencode-{}.json", peer.role)),
                    to_pretty_json(&json!({
                        "mcp": {
                            "agentelegraph": {
                                "type": "remote",
                                "url": mcp_url,
                                "enabled": true
                            }
                        }
                    }))?,
                )
                .map_err(|err| DriverError::Runtime(err.to_string()))?;
            }
            PeerHarness::Mock => {
                return Err(DriverError::Runtime(
                    "unsupported live harness: mock".to_owned(),
                ));
            }
        }
    }

    let marker = json!({
        "role": peer.role,
        "harness": peer.harness,
        "session_id": peer.session_id,
        "transport": cfg.transport.as_str(),
        "mcp_url": mcp_url,
        "work_dir": peer.work_dir,
    });
    std::fs::write(
        &peer.config_marker,
        format!("{}\n", to_pretty_json(&marker)?),
    )
    .map_err(|err| {
        DriverError::Runtime(format!("write {}: {err}", peer.config_marker.display()))
    })?;
    Ok(())
}

fn sqlite_session_registered(db_path: &Path, session_id: &str) -> bool {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(conn) = Connection::open_with_flags(db_path, flags) else {
        return false;
    };
    conn.query_row(
        "SELECT COUNT(*) FROM sessions WHERE session_id = ?1",
        [session_id],
        |row| row.get::<_, i64>(0),
    )
    .is_ok_and(|count| count >= 1)
}

#[derive(Debug, Default)]
pub(crate) struct LivePromptState {
    handled_trust: bool,
    handled_bypass: bool,
    agy_retry_sent: bool,
}

pub(crate) async fn maybe_handle_live_startup_prompts(
    cfg: &RunConfig,
    peer: &DesiredPeerSpec,
    state: &mut LivePromptState,
    resume: bool,
) {
    if cfg.scenario != Scenario::Live {
        return;
    }
    let Ok(screen) = mux_capture_screen(cfg, &peer.role) else {
        return;
    };
    if !state.handled_trust && matches_ink_trust_prompt(&screen) {
        if matches_ink_option(&screen, "No, exit") {
            let _ = mux_send_key(cfg, &peer.role, "down");
            tokio::time::sleep(Duration::from_millis(250)).await;
        } else if matches_ink_option(&screen, "Yes") || screen.contains("Yes, proceed") {
            let _ = mux_send_key(cfg, &peer.role, "enter");
            state.handled_trust = true;
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    } else if !state.handled_bypass && matches_ink_bypass_prompt(&screen) {
        if matches_ink_option(&screen, "No, exit") {
            let _ = mux_send_key(cfg, &peer.role, "down");
            tokio::time::sleep(Duration::from_millis(250)).await;
        } else if matches_ink_option(&screen, "Yes") {
            let _ = mux_send_key(cfg, &peer.role, "enter");
            state.handled_bypass = true;
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    } else if peer.harness == PeerHarness::Live(Harness::Antigravity)
        && !resume
        && !state.agy_retry_sent
        && matches_agy_thought_prompt(&screen)
    {
        cfg.log_info(&format!(
            "[apply] retrying agy registration in {} after startup MCP initialization",
            peer.role
        ));
        tokio::time::sleep(Duration::from_secs(1)).await;
        let retry_prompt = if resume {
            "Check your MCP tools now and re-register with the agentelegraph broker preserving your existing session name in listen mode.".to_owned()
        } else {
            format!(
                "Check your MCP tools now and register with the agentelegraph broker as \"{}\" in listen mode.",
                peer.session_id
            )
        };
        let _ = mux_send_line(cfg, &peer.role, &retry_prompt).await;
        state.agy_retry_sent = true;
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

pub(crate) fn build_peer_command_with_paths(
    cfg: &RunConfig,
    peer: &DesiredPeerSpec,
    driver_exe: &Path,
    broker_bin: &str,
    port: u16,
    harness_bin_str: Option<&str>,
    resume: bool,
) -> Result<Vec<String>, DriverError> {
    let mcp_url = format!("http://127.0.0.1:{port}/mcp");
    let state_file = peer_mock_state_file(&cfg.run_dir, &peer.role);

    match cfg.scenario {
        Scenario::Mock => {
            let pid_file_str = peer.pid_file.display().to_string();
            let work_dir_str = peer.work_dir.display().to_string();
            let mut cmd = vec![
                driver_exe.display().to_string(),
                "_role-launch".to_owned(),
                "--pid-file".to_owned(),
                pid_file_str.clone(),
                "--work-dir".to_owned(),
                work_dir_str.clone(),
                "--env".to_owned(),
                format!("AGENTELEGRAPH_E2E_PID_FILE={pid_file_str}"),
                "--".to_owned(),
                peer.launcher_path.display().to_string(),
                "_mock-peer".to_owned(),
                "--run-id".to_owned(),
                cfg.run_id.clone(),
                "--role".to_owned(),
                peer.role.clone(),
                "--vendor".to_owned(),
                peer.vendor.clone(),
                "--workspace".to_owned(),
                work_dir_str,
                "--mcp-url".to_owned(),
                mcp_url,
                "--transport".to_owned(),
                cfg.transport.as_str().to_owned(),
                "--broker-bin".to_owned(),
                broker_bin.to_owned(),
                "--state-file".to_owned(),
                state_file.display().to_string(),
            ];
            if resume {
                cmd.push("--resume".to_owned());
            } else {
                cmd.push("--session-id".to_owned());
                cmd.push(peer.session_id.clone());
            }
            Ok(cmd)
        }
        Scenario::Live => {
            let harness_bin_owned;
            let harness_bin = match harness_bin_str {
                Some(path) => path,
                None => {
                    let found = find_on_path(peer.harness.as_str()).ok_or_else(|| {
                        DriverError::Runtime(format!(
                            "live harness CLI '{}' not found on PATH",
                            peer.harness
                        ))
                    })?;
                    harness_bin_owned = found.display().to_string();
                    &harness_bin_owned
                }
            };
            let xdg_state = peer_xdg_state_dir(&cfg.run_dir, &peer.role);
            let xdg_cache = peer_xdg_cache_dir(&cfg.run_dir, &peer.role);
            let timing_dir = cfg.run_dir.join("register-timing");
            let bin_dir = cfg.run_dir.join("bin");
            let prepended_path = match std::env::var("PATH") {
                Ok(existing) if !existing.is_empty() => {
                    format!("{}:{existing}", bin_dir.display())
                }
                _ => bin_dir.display().to_string(),
            };
            let mut base = vec![
                driver_exe.display().to_string(),
                "_role-launch".to_owned(),
                "--pid-file".to_owned(),
                peer.pid_file.display().to_string(),
                "--work-dir".to_owned(),
                peer.work_dir.display().to_string(),
                "--env".to_owned(),
                format!("PATH={prepended_path}"),
                "--env".to_owned(),
                format!("XDG_STATE_HOME={}", xdg_state.display()),
                "--env".to_owned(),
                format!("XDG_CACHE_HOME={}", xdg_cache.display()),
                "--env".to_owned(),
                format!("{ENV_REGISTER_TIMING_DIR}={}", timing_dir.display()),
                "--env".to_owned(),
                format!("{ENV_URL}={mcp_url}"),
                "--env".to_owned(),
                format!("{ENV_SERVER_PORT_OVERRIDE}={port}"),
                "--env".to_owned(),
                format!("{ENV_LAUNCH_SYNC_MUX_TITLE}=false"),
            ];
            match peer.harness {
                PeerHarness::Live(Harness::Antigravity) => {
                    base.extend(["--env".to_owned(), format!("{ENV_AGY_WRAPPED}=1")]);
                    base.extend([
                        "--".to_owned(),
                        broker_bin.to_owned(),
                        "launch".to_owned(),
                        "agy".to_owned(),
                        "--bin".to_owned(),
                        harness_bin.to_owned(),
                    ]);
                    if !resume {
                        base.extend(["--name".to_owned(), peer.session_id.clone()]);
                    }
                    base.extend([
                        "--mode".to_owned(),
                        "listen".to_owned(),
                        "--port".to_owned(),
                        port.to_string(),
                        "--check-broker".to_owned(),
                        "--".to_owned(),
                    ]);
                    if resume {
                        base.push("--continue".to_owned());
                    }
                    let log_file = if resume {
                        cfg.run_dir
                            .join(format!("logs/agy-{}-resume.log", peer.role))
                    } else {
                        cfg.run_dir.join(format!("logs/agy-{}.log", peer.role))
                    };
                    base.extend([
                        "--dangerously-skip-permissions".to_owned(),
                        "--log-file".to_owned(),
                        log_file.display().to_string(),
                    ]);
                }
                PeerHarness::Live(Harness::ClaudeCode) => {
                    base.extend([
                        "--".to_owned(),
                        broker_bin.to_owned(),
                        "launch".to_owned(),
                        "claude".to_owned(),
                        "--bin".to_owned(),
                        harness_bin.to_owned(),
                    ]);
                    if !resume {
                        base.extend(["--name".to_owned(), peer.session_id.clone()]);
                    }
                    base.extend([
                        "--mode".to_owned(),
                        "listen".to_owned(),
                        "--port".to_owned(),
                        port.to_string(),
                        "--check-broker".to_owned(),
                        "--".to_owned(),
                    ]);
                    if resume {
                        base.push("--continue".to_owned());
                    }
                    base.extend([
                        "--mcp-config".to_owned(),
                        cfg.run_dir
                            .join(format!("config/claude-mcp-{}.json", peer.role))
                            .display()
                            .to_string(),
                        "--strict-mcp-config".to_owned(),
                        "--plugin-dir".to_owned(),
                        cfg.run_dir
                            .join(format!("plugins/claude-{}", peer.role))
                            .display()
                            .to_string(),
                        "--setting-sources".to_owned(),
                        "project,local".to_owned(),
                        "--dangerously-skip-permissions".to_owned(),
                    ]);
                }
                PeerHarness::Live(Harness::Codex) => {
                    if resume {
                        return Err(DriverError::Runtime(
                            "codex CLI does not support --continue resume".to_owned(),
                        ));
                    }
                    let codex_mcp = codex_mcp_config_override(cfg.transport, broker_bin, &mcp_url)?;
                    base.extend([
                        "--".to_owned(),
                        broker_bin.to_owned(),
                        "launch".to_owned(),
                        "codex".to_owned(),
                        "--bin".to_owned(),
                        harness_bin.to_owned(),
                        "--name".to_owned(),
                        peer.session_id.clone(),
                        "--mode".to_owned(),
                        "listen".to_owned(),
                        "--port".to_owned(),
                        port.to_string(),
                        "--check-broker".to_owned(),
                        "--".to_owned(),
                        "--no-alt-screen".to_owned(),
                        "--dangerously-bypass-approvals-and-sandbox".to_owned(),
                        "-C".to_owned(),
                        peer.work_dir.display().to_string(),
                        "-c".to_owned(),
                        codex_mcp,
                    ]);
                }
                PeerHarness::Live(Harness::OpenCode) => {
                    let oc_path = cfg
                        .run_dir
                        .join(format!("config/opencode-{}.json", peer.role));
                    let oc_raw = std::fs::read_to_string(&oc_path).map_err(|err| {
                        DriverError::Runtime(format!("read {}: {err}", oc_path.display()))
                    })?;
                    let oc_val: Value = serde_json::from_str(&oc_raw)
                        .map_err(|err| DriverError::Runtime(err.to_string()))?;
                    let oc_compact = serde_json::to_string(&oc_val)
                        .map_err(|err| DriverError::Runtime(err.to_string()))?;
                    base.extend([
                        "--env".to_owned(),
                        format!("OPENCODE_CONFIG_CONTENT={oc_compact}"),
                        "--".to_owned(),
                        broker_bin.to_owned(),
                        "launch".to_owned(),
                        "opencode".to_owned(),
                        "--bin".to_owned(),
                        harness_bin.to_owned(),
                    ]);
                    if !resume {
                        base.extend(["--name".to_owned(), peer.session_id.clone()]);
                    }
                    base.extend([
                        "--mode".to_owned(),
                        "listen".to_owned(),
                        "--port".to_owned(),
                        port.to_string(),
                        "--check-broker".to_owned(),
                        "--".to_owned(),
                    ]);
                    if resume {
                        base.push("--continue".to_owned());
                    }
                    base.extend(["--standalone".to_owned(), "--auto".to_owned()]);
                }
                PeerHarness::Mock => {
                    return Err(DriverError::Runtime(
                        "unsupported live harness: mock".to_owned(),
                    ));
                }
            }
            Ok(base)
        }
    }
}

pub(crate) fn build_peer_command(
    cfg: &RunConfig,
    peer: &DesiredPeerSpec,
    broker_bin: &Path,
    port: u16,
    resume: bool,
) -> Result<Vec<String>, DriverError> {
    let driver_exe = current_driver_exe()?;
    if cfg.scenario == Scenario::Mock {
        create_symlink_force(&driver_exe, &peer.launcher_path)?;
    }
    let broker_bin_str = broker_bin.display().to_string();
    build_peer_command_with_paths(cfg, peer, &driver_exe, &broker_bin_str, port, None, resume)
}

fn live_listener_grace_window(harness: PeerHarness, timeout_seconds: u64) -> Duration {
    let max_secs = match harness {
        PeerHarness::Live(Harness::Codex) => 15,
        PeerHarness::Mock
        | PeerHarness::Live(Harness::Antigravity | Harness::ClaudeCode | Harness::OpenCode) => 45,
    };
    Duration::from_secs(timeout_seconds.min(max_secs))
}

async fn op_ensure_pane_peer(
    cfg: &RunConfig,
    desired: &DesiredSpec,
    peer: &DesiredPeerSpec,
    broker_bin: &Path,
) -> Result<PeerStartupTiming, DriverError> {
    let port = read_broker_port(&cfg.run_dir)
        .ok_or_else(|| DriverError::Runtime("broker.port missing".to_owned()))?;
    let command = build_peer_command(cfg, peer, broker_bin, port, false)?;

    let peer_started = Instant::now();
    mux_ensure_pane(cfg, &peer.role, &peer.work_dir, &command).await?;
    let pane_spawn_ms = elapsed_ms(peer_started);

    let deadline = Instant::now() + Duration::from_secs(cfg.timeout_seconds);
    let db_path = desired.db_path.as_path();
    let pid_file = peer.pid_file.as_path();
    let client =
        BrokerClient::from_base_url(format!("http://127.0.0.1:{port}"), Duration::from_secs(2))
            .map_err(|err| DriverError::Runtime(err.to_string()))?;

    let mut prompt_state = LivePromptState::default();
    let mut poll_delay = Duration::from_millis(25);
    let mut registered_ms: Option<u64> = None;
    let mut listener_deadline: Option<Instant> = None;

    loop {
        let mux_obs = mux_observe_for(cfg);
        if mux_obs
            .panes
            .iter()
            .any(|p| p.role == peer.role && !p.liveness.is_alive())
        {
            if let Ok(screen) = mux_capture_screen(cfg, &peer.role) {
                eprintln!("{screen}");
            }
            return Err(DriverError::Runtime(format!(
                "peer pane {} ({}) exited unexpectedly",
                peer.role, peer.session_id
            )));
        }

        maybe_handle_live_startup_prompts(cfg, peer, &mut prompt_state, false).await;

        if read_pid_file(pid_file).is_some()
            && let Ok(resp) = client.sessions().await
            && let Ok(body) = resp.body
            && body
                .sessions
                .iter()
                .any(|s| s.session_id.as_str() == peer.session_id)
            && sqlite_session_registered(db_path, &peer.session_id)
        {
            let ready_for_registration = match cfg.scenario {
                Scenario::Mock => mux_capture_screen(cfg, &peer.role)
                    .is_ok_and(|screen| screen.contains(&format!("[READY] {}", peer.session_id))),
                Scenario::Live => true,
            };

            if ready_for_registration {
                let reg_ms = *registered_ms.get_or_insert_with(|| elapsed_ms(peer_started));
                let is_listening = session_is_listening(&body.sessions, &peer.session_id);
                if is_listening {
                    return Ok(PeerStartupTiming {
                        role: peer.role.clone(),
                        harness: peer.harness,
                        session_id: peer.session_id.clone(),
                        pane_spawn_ms,
                        registered_ms: reg_ms,
                        listener_parked_ms: Some(elapsed_ms(peer_started)),
                    });
                }

                match cfg.scenario {
                    Scenario::Mock => {
                        return Ok(PeerStartupTiming {
                            role: peer.role.clone(),
                            harness: peer.harness,
                            session_id: peer.session_id.clone(),
                            pane_spawn_ms,
                            registered_ms: reg_ms,
                            listener_parked_ms: None,
                        });
                    }
                    Scenario::Live => {
                        let wait_until = *listener_deadline.get_or_insert_with(|| {
                            (Instant::now()
                                + live_listener_grace_window(peer.harness, cfg.timeout_seconds))
                            .min(deadline)
                        });
                        if Instant::now() >= wait_until {
                            cfg.log_info(&format!(
                                "[apply] peer {} ({}) registered in {}ms; listener not yet parked within grace window",
                                peer.role, peer.session_id, reg_ms
                            ));
                            return Ok(PeerStartupTiming {
                                role: peer.role.clone(),
                                harness: peer.harness,
                                session_id: peer.session_id.clone(),
                                pane_spawn_ms,
                                registered_ms: reg_ms,
                                listener_parked_ms: None,
                            });
                        }
                    }
                }
            }
        }

        if Instant::now() >= deadline {
            if let Some(reg_ms) = registered_ms {
                return Ok(PeerStartupTiming {
                    role: peer.role.clone(),
                    harness: peer.harness,
                    session_id: peer.session_id.clone(),
                    pane_spawn_ms,
                    registered_ms: reg_ms,
                    listener_parked_ms: None,
                });
            }
            if let Ok(screen) = mux_capture_screen(cfg, &peer.role) {
                eprintln!("{screen}");
            }
            return Err(DriverError::Timeout(format!(
                "timed out waiting for peer {} ({}) to become ready and registered",
                peer.session_id, peer.role
            )));
        }
        tokio::time::sleep(poll_delay).await;
        poll_delay = (poll_delay * 2).min(Duration::from_millis(250));
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PersistedApplyTimings {
    pub(crate) total_apply_ms: u64,
    pub(crate) peer_startup: Vec<PeerStartupTiming>,
}

pub(crate) fn load_apply_timings(run_dir: &Path) -> Option<PersistedApplyTimings> {
    let raw = std::fs::read_to_string(run_dir.join("apply-timings.json")).ok()?;
    serde_json::from_str(&raw).ok()
}

pub(crate) async fn execute_apply(
    cfg: &RunConfig,
    resolved_broker_bin: &Path,
) -> Result<(ApplyReport, u8), DriverError> {
    let apply_started = Instant::now();
    let broker_bin_path = require_broker_bin_ready(resolved_broker_bin)?;
    let broker_bin_str = broker_bin_path.display().to_string();
    mux_require_bin(cfg.backend)?;

    let desired = compute_desired_spec(cfg, &broker_bin_path);
    if cfg.scenario == Scenario::Live {
        for peer in &desired.peers {
            if find_on_path(peer.harness.as_str()).is_none() {
                return Err(DriverError::Runtime(format!(
                    "live harness CLI '{}' not found on PATH",
                    peer.harness
                )));
            }
        }
    }

    let initial_obs = observe_state(cfg, &desired).await;
    let initial_plan = build_plan(&desired, &initial_obs);
    let op_ids: Vec<String> = initial_plan
        .operations
        .iter()
        .map(|op| op.id.clone())
        .collect();

    let mut op_results: Vec<ApplyOpResult> = Vec::with_capacity(op_ids.len());
    let mut peer_startup: Vec<PeerStartupTiming> = Vec::with_capacity(desired.peers.len());
    let mut failed = false;
    let mut timeout_hit = false;

    for op_id in op_ids {
        let fresh_obs = observe_state(cfg, &desired).await;
        let fresh_plan = build_plan(&desired, &fresh_obs);
        let Some(op_entry) = fresh_plan.operations.iter().find(|op| op.id == op_id) else {
            continue;
        };

        if op_entry.status == OpStatus::Satisfied {
            cfg.log_info(&format!("[skip] {op_id}: postcondition already satisfied"));
            op_results.push(ApplyOpResult {
                id: op_id,
                outcome: OpOutcome::Skipped,
                duration_ms: 0,
            });
            continue;
        }

        let dep_failed = op_entry.depends_on.iter().any(|dep| {
            op_results.iter().any(|res| {
                res.id == *dep
                    && matches!(
                        res.outcome,
                        OpOutcome::Failed
                            | OpOutcome::TimedOut
                            | OpOutcome::SkippedDependencyFailed
                    )
            })
        });
        if dep_failed {
            cfg.log_info(&format!("[skip] {op_id}: upstream dependency failed"));
            op_results.push(ApplyOpResult {
                id: op_id,
                outcome: OpOutcome::SkippedDependencyFailed,
                duration_ms: 0,
            });
            continue;
        }

        cfg.log_info(&format!("[apply] {op_id}"));
        let op_started = Instant::now();
        let mut recorded_startup: Option<PeerStartupTiming> = None;
        let op_res = if op_id == "ensure-workspace" {
            op_ensure_workspace(cfg, &desired, &broker_bin_path)
        } else if op_id == "ensure-mux-session" {
            mux_ensure_session(cfg).await
        } else if op_id == "ensure-pane-broker" {
            op_ensure_pane_broker(cfg, &desired).await
        } else if op_id == "ensure-broker-ready" {
            op_ensure_broker_ready(cfg, &desired).await
        } else if let Some(role) = op_id.strip_prefix("ensure-config-") {
            match desired.peers.iter().find(|p| p.role == role) {
                Some(peer) => op_ensure_config_peer(cfg, peer, &broker_bin_str),
                None => Err(DriverError::Runtime(format!("unknown peer role: {role}"))),
            }
        } else if let Some(role) = op_id.strip_prefix("ensure-pane-") {
            match desired.peers.iter().find(|p| p.role == role) {
                Some(peer) => {
                    match op_ensure_pane_peer(cfg, &desired, peer, &broker_bin_path).await {
                        Ok(timing) => {
                            recorded_startup = Some(timing);
                            Ok(())
                        }
                        Err(err) => Err(err),
                    }
                }
                None => Err(DriverError::Runtime(format!("unknown peer role: {role}"))),
            }
        } else {
            Err(DriverError::Runtime(format!(
                "unknown plan operation: {op_id}"
            )))
        };

        if let Err(err) = op_res {
            let duration_ms = elapsed_ms(op_started);
            eprintln!("error: {err}");
            match err {
                DriverError::Timeout(_) => {
                    timeout_hit = true;
                    op_results.push(ApplyOpResult {
                        id: op_id,
                        outcome: OpOutcome::TimedOut,
                        duration_ms,
                    });
                }
                DriverError::Runtime(_) | DriverError::Usage(_) => {
                    failed = true;
                    op_results.push(ApplyOpResult {
                        id: op_id,
                        outcome: OpOutcome::Failed,
                        duration_ms,
                    });
                }
            }
            continue;
        }

        let verify_obs = observe_state(cfg, &desired).await;
        let verify_plan = build_plan(&desired, &verify_obs);
        let satisfied = verify_plan
            .operations
            .iter()
            .find(|op| op.id == op_id)
            .is_some_and(|op| op.status == OpStatus::Satisfied);
        let duration_ms = elapsed_ms(op_started);
        if !satisfied {
            eprintln!("error: postcondition verification failed after {op_id}");
            failed = true;
            op_results.push(ApplyOpResult {
                id: op_id,
                outcome: OpOutcome::Failed,
                duration_ms,
            });
        } else {
            if let Some(timing) = recorded_startup {
                peer_startup.push(timing);
            }
            op_results.push(ApplyOpResult {
                id: op_id,
                outcome: OpOutcome::Applied,
                duration_ms,
            });
        }
    }

    let final_obs = observe_state(cfg, &desired).await;
    let final_plan = build_plan(&desired, &final_obs);
    let converged = final_plan.summary.converged;
    let total_apply_ms = elapsed_ms(apply_started);

    if cfg.run_dir.is_dir() && !peer_startup.is_empty() {
        let persisted = PersistedApplyTimings {
            total_apply_ms,
            peer_startup: peer_startup.clone(),
        };
        if let Ok(json_str) = to_pretty_json(&persisted) {
            let _ = std::fs::write(
                cfg.run_dir.join("apply-timings.json"),
                format!("{json_str}\n"),
            );
        }
    }

    let report = ApplyReport {
        run_id: cfg.run_id.clone(),
        backend: cfg.backend,
        scenario: cfg.scenario,
        transport: cfg.transport,
        converged,
        total_apply_ms,
        operations: op_results,
        peer_startup,
        summary: final_plan.summary,
    };

    let code = if timeout_hit {
        crate::cli::EXIT_TIMEOUT
    } else if failed || !converged {
        EXIT_FAIL
    } else {
        crate::cli::EXIT_OK
    };

    Ok((report, code))
}

pub(crate) async fn cmd_apply(
    cfg: &RunConfig,
    resolved_broker_bin: &Path,
) -> Result<u8, DriverError> {
    let _ = require_broker_bin_ready(resolved_broker_bin)?;
    if cfg.dry_run {
        let desired = compute_desired_spec(cfg, resolved_broker_bin);
        let obs = observe_state(cfg, &desired).await;
        let plan = build_plan(&desired, &obs);
        if cfg.json {
            println!("{}", to_pretty_json(&plan)?);
        } else {
            print!("{}", render_plan_human(&plan, &cfg.checkpoints_raw));
        }
        return Ok(crate::cli::EXIT_OK);
    }

    let (report, code) = execute_apply(cfg, resolved_broker_bin).await?;
    if cfg.json {
        println!("{}", to_pretty_json(&report)?);
    } else {
        println!(
            "Apply completed: run-id={} converged={} transport={} total_apply_ms={}",
            cfg.run_id,
            report.converged,
            report.transport.as_str(),
            report.total_apply_ms
        );
    }
    Ok(code)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::cli::{CommandKind, PeerInput, WorkflowSet};

    fn sample_live_cfg(run_dir: &Path, transport: TransportArg) -> RunConfig {
        RunConfig {
            command: CommandKind::Run,
            backend: Backend::Tmux,
            scenario: Scenario::Live,
            transport,
            workflows: WorkflowSet::core_only(),
            run_id: "unit-01".to_owned(),
            timeout_seconds: 30,
            checkpoints: Vec::new(),
            checkpoints_raw: String::new(),
            peers: vec![
                PeerInput {
                    role: "peer-alpha".to_owned(),
                    harness: PeerHarness::Live(Harness::Antigravity),
                    vendor: "antigravity".to_owned(),
                },
                PeerInput {
                    role: "peer-beta".to_owned(),
                    harness: PeerHarness::Live(Harness::ClaudeCode),
                    vendor: "claude-code".to_owned(),
                },
                PeerInput {
                    role: "peer-gamma".to_owned(),
                    harness: PeerHarness::Live(Harness::Codex),
                    vendor: "codex".to_owned(),
                },
                PeerInput {
                    role: "peer-delta".to_owned(),
                    harness: PeerHarness::Live(Harness::OpenCode),
                    vendor: "opencode".to_owned(),
                },
            ],
            broker_bin_opt: Some("/opt/bin/agentelegraph".to_owned()),
            run_dir: run_dir.to_path_buf(),
            keep_temp: false,
            dry_run: false,
            json: false,
        }
    }

    #[test]
    fn rewrite_hooks_json_rewrites_agentelegraph_hook_commands_only() {
        let input = json!({
            "hooks": {
                "SessionStart": [{
                    "hooks": [
                        { "command": "agentelegraph hook claude-session-start" },
                        { "command": "other-tool run" }
                    ]
                }]
            }
        });
        let out = rewrite_hooks_json(input, "'/opt/bin/agentelegraph' hook");
        assert_eq!(
            out["hooks"]["SessionStart"][0]["hooks"][0]["command"],
            "'/opt/bin/agentelegraph' hook claude-session-start"
        );
        assert_eq!(
            out["hooks"]["SessionStart"][0]["hooks"][1]["command"],
            "other-tool run"
        );
    }

    #[test]
    fn rewrite_hooks_str_quotes_broker_bin_via_format_shell_command() {
        let raw = r#"{"hooks":{"SessionStart":[{"hooks":[{"command":"agentelegraph hook claude-session-start"}]}]}}"#;
        let plain: Value =
            serde_json::from_str(&rewrite_hooks_str(raw, "/opt/bin/agentelegraph").unwrap())
                .unwrap();
        assert_eq!(
            plain["hooks"]["SessionStart"][0]["hooks"][0]["command"],
            "/opt/bin/agentelegraph hook claude-session-start"
        );

        let spaced: Value = serde_json::from_str(
            &rewrite_hooks_str(raw, "/opt/my bin/ag's/agentelegraph").unwrap(),
        )
        .unwrap();
        let cmd = spaced["hooks"]["SessionStart"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        assert_eq!(
            shlex::split(cmd),
            Some(vec![
                "/opt/my bin/ag's/agentelegraph".to_owned(),
                "hook".to_owned(),
                "claude-session-start".to_owned(),
            ])
        );
    }

    #[test]
    fn codex_mcp_config_override_supports_stdio_proxy_and_direct_http() {
        let stdio = codex_mcp_config_override(
            TransportArg::StdioProxy,
            "/opt/bin/agentelegraph",
            "http://127.0.0.1:8123/mcp",
        )
        .unwrap();
        assert_eq!(
            stdio,
            r#"mcp_servers.agentelegraph={command="/opt/bin/agentelegraph",args=["mcp-proxy","--port","8123"]}"#
        );

        let direct = codex_mcp_config_override(
            TransportArg::DirectHttp,
            "/opt/bin/agentelegraph",
            "http://127.0.0.1:8123/mcp",
        )
        .unwrap();
        assert_eq!(
            direct,
            r#"mcp_servers.agentelegraph.url="http://127.0.0.1:8123/mcp""#
        );
    }

    #[test]
    fn build_peer_command_isolates_xdg_sets_agy_wrapped_and_supports_continue_resume() {
        let temp = tempfile::tempdir().unwrap();
        let run_dir = temp.path().join("agentelegraph-e2e-unit-01");
        std::fs::create_dir_all(run_dir.join("config")).unwrap();
        std::fs::write(
            run_dir.join("config/opencode-peer-delta.json"),
            r#"{"mcp":{"agentelegraph":{"type":"remote","url":"http://127.0.0.1:8123/mcp","enabled":true}}}"#,
        )
        .unwrap();

        let cfg = sample_live_cfg(&run_dir, TransportArg::StdioProxy);
        let desired = compute_desired_spec(&cfg, Path::new("/opt/bin/agentelegraph"));
        let driver_exe = Path::new("/opt/bin/agentelegraph-mux-e2e");

        // agy initial launch: isolates XDG_STATE_HOME & XDG_CACHE_HOME, sets AGY_WRAPPED=1, passes --name.
        let agy_init = build_peer_command_with_paths(
            &cfg,
            &desired.peers[0],
            driver_exe,
            "/opt/bin/agentelegraph",
            8123,
            Some("/opt/bin/agy"),
            false,
        )
        .unwrap();
        assert!(agy_init.iter().any(|a| a == "AGY_WRAPPED=1"));
        assert!(agy_init.iter().any(|a| a
            == &format!(
                "XDG_STATE_HOME={}",
                peer_xdg_state_dir(&run_dir, "peer-alpha").display()
            )));
        assert!(agy_init.iter().any(|a| a
            == &format!(
                "XDG_CACHE_HOME={}",
                peer_xdg_cache_dir(&run_dir, "peer-alpha").display()
            )));
        assert!(agy_init.iter().any(|a| a == "--name"));
        assert!(!agy_init.iter().any(|a| a == "--continue"));

        // agy --continue resume: omits --name and passes --continue after --.
        let agy_resume = build_peer_command_with_paths(
            &cfg,
            &desired.peers[0],
            driver_exe,
            "/opt/bin/agentelegraph",
            8123,
            Some("/opt/bin/agy"),
            true,
        )
        .unwrap();
        assert!(agy_resume.iter().any(|a| a == "AGY_WRAPPED=1"));
        assert!(!agy_resume.iter().any(|a| a == "--name"));
        assert!(agy_resume.iter().any(|a| a == "--continue"));
        assert!(
            agy_resume
                .iter()
                .any(|a| a.ends_with("logs/agy-peer-alpha-resume.log"))
        );
        assert!(
            agy_init
                .iter()
                .any(|a| a.starts_with("AGENTELEGRAPH_REGISTER_TIMING_DIR="))
        );
        assert!(
            agy_init
                .iter()
                .any(|a| a.starts_with(&format!("PATH={}", run_dir.join("bin").display())))
        );

        // claude & opencode --continue resume: isolate XDG, omit --name, pass --continue.
        for (idx, bin) in [(1, "/opt/bin/claude"), (3, "/opt/bin/opencode")] {
            let cmd = build_peer_command_with_paths(
                &cfg,
                &desired.peers[idx],
                driver_exe,
                "/opt/bin/agentelegraph",
                8123,
                Some(bin),
                true,
            )
            .unwrap();
            assert!(!cmd.iter().any(|a| a == "--name"));
            assert!(cmd.iter().any(|a| a == "--continue"));
            assert!(cmd.iter().any(|a| a.starts_with("XDG_STATE_HOME=")));
            assert!(cmd.iter().any(|a| a.starts_with("XDG_CACHE_HOME=")));
        }

        // codex --continue resume is explicitly unsupported.
        assert!(
            build_peer_command_with_paths(
                &cfg,
                &desired.peers[2],
                driver_exe,
                "/opt/bin/agentelegraph",
                8123,
                Some("/opt/bin/codex"),
                true,
            )
            .is_err()
        );
    }
}
