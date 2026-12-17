#![forbid(unsafe_code)]

//! Live multi-vendor integration test harness for `agentelegraph`.
//!
//! Spawns a local `agentelegraph` broker backed by a temporary SQLite database,
//! configures Nix-packaged `claude`, `agy`, `codex`, and `opencode` CLIs against
//! its Streamable HTTP MCP endpoint, runs a ring-relay conversation across all
//! participating agents, verifies every registration and delivered hop in SQLite,
//! and reports per-harness latency benchmarks.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::time::Duration;

use agentelegraph::client::BrokerClient;
use agentelegraph::core::Harness;
use agentelegraph::util::now_unix_ms;
use clap::{Parser, ValueEnum};
use rusqlite::Connection;
use serde::Serialize;
use serde_json::json;
use tokio::process::{Child, Command};
use tokio::time::Instant;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum HarnessArg {
    Claude,
    Agy,
    Codex,
    Opencode,
}

impl From<HarnessArg> for Harness {
    fn from(value: HarnessArg) -> Self {
        match value {
            HarnessArg::Claude => Self::ClaudeCode,
            HarnessArg::Agy => Self::Antigravity,
            HarnessArg::Codex => Self::Codex,
            HarnessArg::Opencode => Self::OpenCode,
        }
    }
}

impl std::fmt::Display for HarnessArg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(Harness::from(*self).binary_name())
    }
}

const fn test_session_id(harness: Harness) -> &'static str {
    match harness {
        Harness::ClaudeCode => "claude-test",
        Harness::Antigravity => "agy-test",
        Harness::Codex => "codex-test",
        Harness::OpenCode => "opencode-test",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum AgentRole {
    Initiator,
    Relay,
}

impl AgentRole {
    const fn label(self) -> &'static str {
        match self {
            Self::Initiator => "initiator",
            Self::Relay => "relay",
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "agentelegraph-live-test",
    about = "End-to-end ring-relay integration test using Nix-packaged claude, agy, codex, and opencode CLIs"
)]
struct Cli {
    /// Agents to include in the relay ring (in hop order).
    #[arg(
        long,
        value_delimiter = ',',
        default_values_t = [HarnessArg::Claude, HarnessArg::Agy, HarnessArg::Codex, HarnessArg::Opencode]
    )]
    agents: Vec<HarnessArg>,

    /// Overall timeout in seconds for each phase (peer registration and ring completion).
    #[arg(long, default_value_t = 120)]
    timeout_seconds: u64,

    /// Path to the `agentelegraph` broker binary (defaults to `agentelegraph` on PATH).
    #[arg(long, default_value = "agentelegraph")]
    broker_bin: PathBuf,

    /// Keep the temporary workspace, SQLite database, and per-agent logs on exit.
    #[arg(long)]
    keep_temp: bool,

    /// Emit machine-readable benchmark telemetry JSON on stdout (progress logs go to stderr).
    #[arg(long)]
    json: bool,

    /// Also benchmark resuming each supported harness (`agy`, `claude`, `opencode`) via `--continue`.
    #[arg(long)]
    test_continue: bool,
}

struct SpawnedAgent {
    child: Child,
    spawn_epoch_ms: i64,
    spawn_instant: Instant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AgentRunOutput {
    harness: Harness,
    role: AgentRole,
    spawn_epoch_ms: i64,
    exit_epoch_ms: i64,
    wall_ms: u64,
    success: bool,
    exit_code: Option<i32>,
    stdout_path: PathBuf,
    stderr_path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StoredSessionRow {
    session_id: String,
    vendor: String,
    registered_at_ms: i64,
    last_seen_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StoredMessageRow {
    id: i64,
    from_session: String,
    to_session: String,
    body: String,
    delivery_state: String,
    created_at_ms: i64,
    delivered_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct AgentBenchmark {
    agent: String,
    session_id: String,
    vendor: String,
    role: AgentRole,
    spawn_epoch_ms: i64,
    registered_at_ms: i64,
    registration_ms: i64,
    exit_epoch_ms: i64,
    wall_ms: u64,
    exit_code: Option<i32>,
    success: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct HopBenchmark {
    hop_index: usize,
    from_session: String,
    to_session: String,
    message_id: i64,
    created_at_ms: i64,
    delivered_at_ms: i64,
    broker_delivery_ms: i64,
    hop_turn_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct ContinueResumeBenchmark {
    agent: String,
    session_id: String,
    supported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    skipped_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    relaunch_register_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    wall_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_id_preserved: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exit_code: Option<i32>,
    success: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct BenchmarkReport {
    nonce: String,
    broker_startup_ms: u64,
    peer_registration_phase_ms: u64,
    ring_round_trip_ms: Option<i64>,
    total_wall_ms: u64,
    agents: Vec<AgentBenchmark>,
    hops: Vec<HopBenchmark>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    continue_resume: Vec<ContinueResumeBenchmark>,
}

const fn continue_resume_support(harness: Harness) -> Result<(), &'static str> {
    match harness {
        Harness::ClaudeCode | Harness::Antigravity | Harness::OpenCode => Ok(()),
        Harness::Codex => Err("codex CLI does not support --continue resume flag"),
    }
}

#[derive(Debug, thiserror::Error)]
enum LiveTestError {
    #[error("timed out waiting for agent processes to exit")]
    AgentExitTimeout(#[source] tokio::time::error::Elapsed),
}

struct BenchmarkInputs<'a> {
    nonce: &'a str,
    agents_order: &'a [Harness],
    broker_startup_ms: u64,
    peer_registration_phase_ms: u64,
    total_wall_ms: u64,
    run_outputs: &'a [AgentRunOutput],
    sessions: &'a [StoredSessionRow],
    messages: &'a [StoredMessageRow],
    continue_resume: &'a [ContinueResumeBenchmark],
}

fn log_info(json_mode: bool, msg: &str) {
    if json_mode {
        eprintln!("{msg}");
    } else {
        println!("{msg}");
    }
}

fn elapsed_ms(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    if cli.agents.len() < 2 {
        eprintln!("error: --agents must specify at least 2 agents to form a relay ring");
        return ExitCode::FAILURE;
    }

    match run_test(&cli).await {
        Ok(report) => {
            if cli.json {
                match serde_json::to_string_pretty(&report) {
                    Ok(serialized) => println!("{serialized}"),
                    Err(err) => {
                        eprintln!("FAIL: failed to serialize benchmark JSON: {err}");
                        return ExitCode::FAILURE;
                    }
                }
            } else {
                println!();
                print!("{}", format_benchmark_tables(&report));
                println!();
                println!(
                    "PASS: all agents registered, relayed messages over MCP, and persisted delivered hops in SQLite."
                );
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            if let Some(source) = err.source() {
                eprintln!("FAIL: {err}: {source}");
            } else {
                eprintln!("FAIL: {err}");
            }
            ExitCode::FAILURE
        }
    }
}

async fn run_test(cli: &Cli) -> Result<BenchmarkReport, Box<dyn std::error::Error>> {
    let temp = tempfile::Builder::new()
        .prefix("agentelegraph-live-test-")
        .tempdir()?;
    let root = temp.path().to_path_buf();

    let result = run_test_in_dir(cli, &root).await;
    if cli.keep_temp || result.is_err() {
        let preserved = temp.keep();
        log_info(
            cli.json,
            &format!("Preserved test artifacts at {}", preserved.display()),
        );
    }
    result
}

async fn run_test_in_dir(
    cli: &Cli,
    root: &Path,
) -> Result<BenchmarkReport, Box<dyn std::error::Error>> {
    let run_start = Instant::now();
    let logs_dir = root.join("logs");
    tokio::fs::create_dir_all(&logs_dir).await?;

    let db_path = root.join("broker.sqlite3");
    let port = pick_ephemeral_port()?;
    let base_url = format!("http://127.0.0.1:{port}");
    let mcp_url = format!("{base_url}/mcp");
    let nonce = format!("relay-{}", &Uuid::new_v4().to_string()[..8]);

    log_info(
        cli.json,
        &format!(
            "Starting agentelegraph broker at {mcp_url} (db: {})",
            db_path.display()
        ),
    );
    let broker_start = Instant::now();
    let mut broker = spawn_broker(&cli.broker_bin, port, &db_path, &logs_dir)?;
    let broker_client = BrokerClient::from_base_url(&base_url, Duration::from_secs(1))?;
    broker_client
        .wait_for_healthz(Duration::from_secs(15))
        .await?;
    let broker_startup_ms = elapsed_ms(broker_start);

    let agents: Vec<Harness> = cli.agents.iter().copied().map(Harness::from).collect();
    let relay_peers = &agents[1..];
    let initiator = agents[0];
    let wait_secs = cli.timeout_seconds.saturating_sub(15).max(30);

    // 1. Spawn all relay listeners in parallel so they register and block on wait_for_message.
    let peer_reg_start = Instant::now();
    let mut tasks = Vec::new();
    for (idx, &agent) in relay_peers.iter().enumerate() {
        let next_agent = if idx + 1 < relay_peers.len() {
            relay_peers[idx + 1]
        } else {
            initiator
        };
        let prompt = build_relay_prompt(agent, next_agent, root, wait_secs);
        let spawned = spawn_agent(
            agent,
            root,
            &logs_dir,
            &mcp_url,
            &prompt,
            cli.timeout_seconds,
            cli.test_continue,
        )?;
        tasks.push(spawn_collector(
            agent,
            AgentRole::Relay,
            spawned,
            logs_dir.clone(),
        ));
    }

    // 2. Wait until every relay peer has called `register` on the broker.
    let required_peers: Vec<&str> = relay_peers.iter().copied().map(test_session_id).collect();
    log_info(
        cli.json,
        &format!(
            "Waiting for relay peers to register: {}",
            required_peers.join(", ")
        ),
    );
    if let Err(err) = wait_for_sessions(
        &db_path,
        &required_peers,
        Duration::from_secs(cli.timeout_seconds),
        cli.json,
    )
    .await
    {
        let _ = broker.start_kill();
        let _ = broker.wait().await;
        return Err(err);
    }
    let peer_registration_phase_ms = elapsed_ms(peer_reg_start);

    // 3. Spawn the initiator to list_sessions, send the nonce into the ring, and await its return.
    let first_target = relay_peers[0];
    let initiator_prompt =
        build_initiator_prompt(initiator, first_target, &agents, &nonce, root, wait_secs);
    log_info(
        cli.json,
        &format!(
            "Launching initiator {} -> {} (nonce: {nonce})",
            test_session_id(initiator),
            test_session_id(first_target)
        ),
    );
    let initiator_spawned = spawn_agent(
        initiator,
        root,
        &logs_dir,
        &mcp_url,
        &initiator_prompt,
        cli.timeout_seconds,
        cli.test_continue,
    )?;
    tasks.push(spawn_collector(
        initiator,
        AgentRole::Initiator,
        initiator_spawned,
        logs_dir.clone(),
    ));

    // 4. Wait for all agent CLIs to exit.
    let mut results = Vec::with_capacity(tasks.len());
    for task in tasks {
        let output = tokio::time::timeout(
            Duration::from_secs(cli.timeout_seconds.saturating_add(30)),
            task,
        )
        .await
        .map_err(LiveTestError::AgentExitTimeout)??;
        results.push(output);
    }

    for res in &results {
        log_info(
            cli.json,
            &format!(
                "  [{:8}] exit={:?} wall={}ms stdout={} stderr={}",
                res.harness.binary_name(),
                res.exit_code,
                res.wall_ms,
                res.stdout_path.display(),
                res.stderr_path.display()
            ),
        );
    }

    let failed_agents: Vec<&str> = results
        .iter()
        .filter(|r| !r.success)
        .map(|r| r.harness.binary_name())
        .collect();
    if !failed_agents.is_empty() {
        let _ = broker.start_kill();
        let _ = broker.wait().await;
        return Err(format!(
            "one or more agent CLIs exited non-zero: {}",
            failed_agents.join(", ")
        )
        .into());
    }

    let (sessions, messages) = read_sqlite_telemetry(&db_path)?;

    // 5. Optionally benchmark `--continue` resume per harness while the broker is still up.
    let continue_resume = if cli.test_continue {
        let res = run_continue_resume_phase(
            &agents,
            root,
            &logs_dir,
            &db_path,
            &mcp_url,
            &nonce,
            cli.timeout_seconds,
            cli.json,
        )
        .await;
        if let Err(err) = res {
            let _ = broker.start_kill();
            let _ = broker.wait().await;
            return Err(err);
        }
        res?
    } else {
        Vec::new()
    };

    // Stop the broker cleanly after all phases complete.
    let _ = broker.start_kill();
    let _ = broker.wait().await;
    let total_wall_ms = elapsed_ms(run_start);

    let report = build_benchmark_report(&BenchmarkInputs {
        nonce: &nonce,
        agents_order: &agents,
        broker_startup_ms,
        peer_registration_phase_ms,
        total_wall_ms,
        run_outputs: &results,
        sessions: &sessions,
        messages: &messages,
        continue_resume: &continue_resume,
    })?;
    Ok(report)
}

fn pick_ephemeral_port() -> Result<u16, std::io::Error> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

fn spawn_broker(
    broker_bin: &Path,
    port: u16,
    db_path: &Path,
    logs_dir: &Path,
) -> Result<Child, std::io::Error> {
    let stdout = std::fs::File::create(logs_dir.join("broker.stdout.log"))?;
    let stderr = std::fs::File::create(logs_dir.join("broker.stderr.log"))?;

    Command::new(broker_bin)
        .arg("serve")
        .arg("--host")
        .arg("127.0.0.1")
        .arg("--port")
        .arg(port.to_string())
        .arg("--db-path")
        .arg(db_path)
        .arg("--log-level")
        .arg("info")
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .kill_on_drop(true)
        .spawn()
}

async fn wait_for_sessions(
    db_path: &Path,
    required: &[&str],
    timeout: Duration,
    json_mode: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let deadline = Instant::now() + timeout;
    let mut last_present = BTreeSet::new();
    loop {
        if let Ok(conn) = Connection::open(db_path)
            && let Ok(mut stmt) = conn.prepare("SELECT session_id FROM sessions")
            && let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(0))
        {
            let present: BTreeSet<String> = rows.flatten().collect();
            if present != last_present {
                let joined: Vec<&str> = present.iter().map(String::as_str).collect();
                log_info(
                    json_mode,
                    &format!("  registered so far: [{}]", joined.join(", ")),
                );
                last_present = present;
            }
            if required.iter().all(|id| last_present.contains(*id)) {
                return Ok(());
            }
        }
        if Instant::now() >= deadline {
            let missing: Vec<&str> = required
                .iter()
                .copied()
                .filter(|id| !last_present.contains(*id))
                .collect();
            return Err(format!(
                "timed out waiting for relay peers to register; missing: [{}], registered: [{}]",
                missing.join(", "),
                last_present
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
            .into());
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn build_agy_mcp_config(mcp_url: &str) -> serde_json::Value {
    // Align with `plugins/antigravity/mcp_config.json` (`"broker"` server key,
    // `timeoutSeconds: -1`, and all 5 eager tools) while keeping
    // `wait_for_message` synchronous (no `background: "always"`) so headless
    // `--print` mode blocks until delivery and exits cleanly.
    json!({
        "mcpServers": {
            "broker": {
                "url": mcp_url,
                "timeoutSeconds": -1,
                "tools": {
                    "register": { "eager": true },
                    "list_sessions": { "eager": true },
                    "send_message": { "eager": true },
                    "revoke_message": { "eager": true },
                    "wait_for_message": { "eager": true }
                }
            }
        }
    })
}

fn spawn_agent(
    harness: Harness,
    root: &Path,
    logs_dir: &Path,
    mcp_url: &str,
    prompt: &str,
    timeout_seconds: u64,
    keep_unarchived_for_continue: bool,
) -> Result<SpawnedAgent, Box<dyn std::error::Error>> {
    let workdir = root.join(format!("work-{}", harness.binary_name()));
    std::fs::create_dir_all(&workdir)?;
    init_git_repo(&workdir)?;
    let xdg_state = root.join(format!("xdg-state-{}", harness.binary_name()));
    let xdg_cache = root.join(format!("xdg-cache-{}", harness.binary_name()));
    std::fs::create_dir_all(&xdg_state)?;
    std::fs::create_dir_all(&xdg_cache)?;

    let mut cmd = match harness {
        Harness::ClaudeCode => {
            let mcp_config_path = root.join("claude-mcp.json");
            let mcp_config = json!({
                "mcpServers": {
                    "agentelegraph": {
                        "type": "http",
                        "url": mcp_url
                    }
                }
            });
            std::fs::write(&mcp_config_path, serde_json::to_string_pretty(&mcp_config)?)?;

            let mut c = Command::new(harness.binary_name());
            c.current_dir(&workdir)
                .env("XDG_STATE_HOME", &xdg_state)
                .env("XDG_CACHE_HOME", &xdg_cache)
                .arg("--mcp-config")
                .arg(&mcp_config_path)
                .arg("--strict-mcp-config")
                .arg("--dangerously-skip-permissions")
                .arg("--name")
                .arg(test_session_id(harness))
                .arg("--output-format")
                .arg("text")
                .arg("-p")
                .arg(prompt);
            c
        }
        Harness::Antigravity => {
            let plugin_dir = workdir
                .join(".agents")
                .join("plugins")
                .join("agentelegraph-test");
            std::fs::create_dir_all(&plugin_dir)?;
            std::fs::write(
                plugin_dir.join("plugin.json"),
                serde_json::to_string_pretty(&json!({
                    "name": "agentelegraph-test",
                    "version": "0.1.0"
                }))?,
            )?;
            std::fs::write(
                plugin_dir.join("mcp_config.json"),
                serde_json::to_string_pretty(&build_agy_mcp_config(mcp_url))?,
            )?;

            let mut c = Command::new(harness.binary_name());
            c.current_dir(&workdir)
                .env("XDG_STATE_HOME", &xdg_state)
                .env("XDG_CACHE_HOME", &xdg_cache)
                .env("AGY_WRAPPED", "1")
                .arg("--dangerously-skip-permissions")
                .arg("--disable-slash-commands")
                .arg("--print-timeout")
                .arg(format!("{timeout_seconds}s"))
                .arg("--print")
                .arg(prompt);
            c
        }
        Harness::Codex => {
            let mut c = Command::new(harness.binary_name());
            c.current_dir(&workdir)
                .env("XDG_STATE_HOME", &xdg_state)
                .env("XDG_CACHE_HOME", &xdg_cache)
                .arg("exec")
                .arg("--ignore-user-config")
                .arg("--ephemeral")
                .arg("--dangerously-bypass-approvals-and-sandbox")
                .arg("-c")
                .arg(format!("mcp_servers.agentelegraph.url=\"{mcp_url}\""))
                .arg(prompt);
            c
        }
        Harness::OpenCode => {
            let oc_config = json!({
                "mcp": {
                    "agentelegraph": {
                        "type": "remote",
                        "url": mcp_url,
                        "enabled": true
                    }
                }
            });
            let mut c = Command::new(harness.binary_name());
            c.current_dir(&workdir)
                .env("XDG_STATE_HOME", &xdg_state)
                .env("XDG_CACHE_HOME", &xdg_cache)
                .env(
                    "OPENCODE_CONFIG_CONTENT",
                    serde_json::to_string(&oc_config)?,
                )
                .arg("run")
                .arg("--standalone")
                .arg("--auto");
            if !keep_unarchived_for_continue {
                c.arg("--archived");
            }
            c.arg(prompt);
            c
        }
    };

    let stdout_file =
        std::fs::File::create(logs_dir.join(format!("{}.stdout.log", harness.binary_name())))?;
    let stderr_file =
        std::fs::File::create(logs_dir.join(format!("{}.stderr.log", harness.binary_name())))?;

    cmd.stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .kill_on_drop(true);

    let spawn_epoch_ms = now_unix_ms();
    let spawn_instant = Instant::now();
    let child = cmd.spawn()?;
    Ok(SpawnedAgent {
        child,
        spawn_epoch_ms,
        spawn_instant,
    })
}

fn build_continue_prompt(harness: Harness, workspace: &Path, continue_nonce: &str) -> String {
    format!(
        "You are resuming an automated agentelegraph MCP integration test with --continue. \
         Preserve your existing session identity ({:?}) and perform these exact steps in order:\n\
         1. Call `register` with session_id={:?}, vendor={:?}, workspace={:?}.\n\
         2. Call `list_sessions` to confirm you are active on the broker.\n\
         3. Respond with `CONTINUE_OK {continue_nonce}` and stop immediately.",
        test_session_id(harness),
        test_session_id(harness),
        harness.canonical_vendor_label(),
        workspace.display().to_string(),
    )
}

fn spawn_continue_agent(
    harness: Harness,
    root: &Path,
    logs_dir: &Path,
    mcp_url: &str,
    prompt: &str,
    timeout_seconds: u64,
) -> Result<SpawnedAgent, Box<dyn std::error::Error>> {
    let workdir = root.join(format!("work-{}", harness.binary_name()));
    let xdg_state = root.join(format!("xdg-state-{}", harness.binary_name()));
    let xdg_cache = root.join(format!("xdg-cache-{}", harness.binary_name()));

    let mut cmd = match harness {
        Harness::ClaudeCode => {
            let mcp_config_path = root.join("claude-mcp.json");
            let mut c = Command::new(harness.binary_name());
            c.current_dir(&workdir)
                .env("XDG_STATE_HOME", &xdg_state)
                .env("XDG_CACHE_HOME", &xdg_cache)
                .arg("--continue")
                .arg("--mcp-config")
                .arg(&mcp_config_path)
                .arg("--strict-mcp-config")
                .arg("--dangerously-skip-permissions")
                .arg("--output-format")
                .arg("text")
                .arg("-p")
                .arg(prompt);
            c
        }
        Harness::Antigravity => {
            let mut c = Command::new(harness.binary_name());
            c.current_dir(&workdir)
                .env("XDG_STATE_HOME", &xdg_state)
                .env("XDG_CACHE_HOME", &xdg_cache)
                .env("AGY_WRAPPED", "1")
                .arg("--continue")
                .arg("--dangerously-skip-permissions")
                .arg("--disable-slash-commands")
                .arg("--print-timeout")
                .arg(format!("{timeout_seconds}s"))
                .arg("--print")
                .arg(prompt);
            c
        }
        Harness::OpenCode => {
            let oc_config = json!({
                "mcp": {
                    "agentelegraph": {
                        "type": "remote",
                        "url": mcp_url,
                        "enabled": true
                    }
                }
            });
            let mut c = Command::new(harness.binary_name());
            c.current_dir(&workdir)
                .env("XDG_STATE_HOME", &xdg_state)
                .env("XDG_CACHE_HOME", &xdg_cache)
                .env(
                    "OPENCODE_CONFIG_CONTENT",
                    serde_json::to_string(&oc_config)?,
                )
                .arg("run")
                .arg("--continue")
                .arg("--standalone")
                .arg("--auto")
                .arg(prompt);
            c
        }
        Harness::Codex => {
            return Err("codex CLI does not support --continue resume flag".into());
        }
    };

    let stdout_file = std::fs::File::create(
        logs_dir.join(format!("{}.continue.stdout.log", harness.binary_name())),
    )?;
    let stderr_file = std::fs::File::create(
        logs_dir.join(format!("{}.continue.stderr.log", harness.binary_name())),
    )?;

    cmd.stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .kill_on_drop(true);

    let spawn_epoch_ms = now_unix_ms();
    let spawn_instant = Instant::now();
    let child = cmd.spawn()?;
    Ok(SpawnedAgent {
        child,
        spawn_epoch_ms,
        spawn_instant,
    })
}

#[allow(clippy::too_many_arguments)]
async fn run_continue_resume_phase(
    agents: &[Harness],
    root: &Path,
    logs_dir: &Path,
    db_path: &Path,
    mcp_url: &str,
    nonce: &str,
    timeout_seconds: u64,
    json_mode: bool,
) -> Result<Vec<ContinueResumeBenchmark>, Box<dyn std::error::Error>> {
    let mut rows = Vec::with_capacity(agents.len());

    for &harness in agents {
        let session_id = test_session_id(harness);
        if let Err(reason) = continue_resume_support(harness) {
            log_info(
                json_mode,
                &format!(
                    "  [continue:{:8}] skipped ({reason})",
                    harness.binary_name()
                ),
            );
            rows.push(ContinueResumeBenchmark {
                agent: harness.binary_name().to_owned(),
                session_id: session_id.to_owned(),
                supported: false,
                skipped_reason: Some(reason.to_owned()),
                relaunch_register_ms: None,
                wall_ms: None,
                session_id_preserved: None,
                exit_code: None,
                success: true,
            });
            continue;
        }

        let continue_nonce = format!("{nonce}-cont-{}", harness.binary_name());
        let prompt = build_continue_prompt(harness, root, &continue_nonce);
        log_info(
            json_mode,
            &format!(
                "  [continue:{:8}] resuming session {session_id} via --continue",
                harness.binary_name()
            ),
        );

        let mut spawned =
            spawn_continue_agent(harness, root, logs_dir, mcp_url, &prompt, timeout_seconds)?;
        let status = tokio::time::timeout(
            Duration::from_secs(timeout_seconds.saturating_add(30)),
            spawned.child.wait(),
        )
        .await
        .map_err(LiveTestError::AgentExitTimeout)??;
        let wall_ms = elapsed_ms(spawned.spawn_instant);

        let (post_sessions, _) = read_sqlite_telemetry(db_path)?;
        let matched = post_sessions
            .iter()
            .find(|row| row.session_id == session_id);
        let session_id_preserved =
            matched.is_some_and(|row| row.last_seen_at_ms >= spawned.spawn_epoch_ms);
        let relaunch_register_ms = matched
            .filter(|row| row.last_seen_at_ms >= spawned.spawn_epoch_ms)
            .map(|row| row.last_seen_at_ms.saturating_sub(spawned.spawn_epoch_ms));
        let success = status.success() && session_id_preserved;

        rows.push(ContinueResumeBenchmark {
            agent: harness.binary_name().to_owned(),
            session_id: session_id.to_owned(),
            supported: true,
            skipped_reason: None,
            relaunch_register_ms,
            wall_ms: Some(wall_ms),
            session_id_preserved: Some(session_id_preserved),
            exit_code: status.code(),
            success,
        });

        if !success {
            return Err(format!(
                "--continue resume failed for {} (exit={:?}, session_id_preserved={session_id_preserved})",
                harness.binary_name(),
                status.code()
            )
            .into());
        }
    }

    Ok(rows)
}

fn init_git_repo(dir: &Path) -> Result<(), std::io::Error> {
    let status = std::process::Command::new("git")
        .arg("init")
        .arg("--quiet")
        .current_dir(dir)
        .status()?;
    if !status.success() {
        return Err(std::io::Error::other(format!(
            "git init failed in {}",
            dir.display()
        )));
    }
    Ok(())
}

fn spawn_collector(
    harness: Harness,
    role: AgentRole,
    mut spawned: SpawnedAgent,
    logs_dir: PathBuf,
) -> tokio::task::JoinHandle<AgentRunOutput> {
    tokio::spawn(async move {
        let stdout_path = logs_dir.join(format!("{}.stdout.log", harness.binary_name()));
        let stderr_path = logs_dir.join(format!("{}.stderr.log", harness.binary_name()));
        match spawned.child.wait().await {
            Ok(status) => AgentRunOutput {
                harness,
                role,
                spawn_epoch_ms: spawned.spawn_epoch_ms,
                exit_epoch_ms: now_unix_ms(),
                wall_ms: elapsed_ms(spawned.spawn_instant),
                success: status.success(),
                exit_code: status.code(),
                stdout_path,
                stderr_path,
            },
            Err(err) => {
                let _ = tokio::fs::write(&stderr_path, err.to_string()).await;
                AgentRunOutput {
                    harness,
                    role,
                    spawn_epoch_ms: spawned.spawn_epoch_ms,
                    exit_epoch_ms: now_unix_ms(),
                    wall_ms: elapsed_ms(spawned.spawn_instant),
                    success: false,
                    exit_code: None,
                    stdout_path,
                    stderr_path,
                }
            }
        }
    })
}

fn build_relay_prompt(
    agent: Harness,
    next_agent: Harness,
    workspace: &Path,
    wait_secs: u64,
) -> String {
    format!(
        "You are running an automated agentelegraph MCP integration test. \
         Use ONLY the agentelegraph MCP tools and perform these exact steps in order:\n\
         1. Call `register` with session_id={:?}, vendor={:?}, workspace={:?}.\n\
         2. Call `wait_for_message` with session_id={:?} and timeout_seconds={wait_secs}.\n\
         3. Take the `body` of the first message you receive and call `send_message` with \
            from_session={:?}, to_session={:?}, and body set to `<received_body> -> {}`.\n\
         4. Respond with `DONE` and stop immediately.",
        test_session_id(agent),
        agent.canonical_vendor_label(),
        workspace.display().to_string(),
        test_session_id(agent),
        test_session_id(agent),
        test_session_id(next_agent),
        test_session_id(agent),
    )
}

fn build_initiator_prompt(
    initiator: Harness,
    first_target: Harness,
    all_agents: &[Harness],
    nonce: &str,
    workspace: &Path,
    wait_secs: u64,
) -> String {
    let expected_peers: Vec<&str> = all_agents.iter().copied().map(test_session_id).collect();
    format!(
        "You are running an automated agentelegraph MCP integration test as the ring initiator. \
         Use ONLY the agentelegraph MCP tools and perform these exact steps in order:\n\
         1. Call `register` with session_id={:?}, vendor={:?}, workspace={:?}.\n\
         2. Call `list_sessions` to confirm peers ({}) are registered.\n\
         3. Call `send_message` with from_session={:?}, to_session={:?}, and body={:?}.\n\
         4. Call `wait_for_message` with session_id={:?} and timeout_seconds={wait_secs} to receive the relayed message back.\n\
         5. Print the final received message body and stop immediately.",
        test_session_id(initiator),
        initiator.canonical_vendor_label(),
        workspace.display().to_string(),
        expected_peers.join(", "),
        test_session_id(initiator),
        test_session_id(first_target),
        format!("RELAY {nonce}: {}", test_session_id(initiator)),
        test_session_id(initiator),
    )
}

fn read_sqlite_telemetry(
    db_path: &Path,
) -> Result<(Vec<StoredSessionRow>, Vec<StoredMessageRow>), Box<dyn std::error::Error>> {
    let conn = Connection::open(db_path)?;

    let mut session_stmt = conn.prepare(
        "SELECT session_id, vendor, registered_at_ms, last_seen_at_ms
         FROM sessions
         ORDER BY session_id ASC",
    )?;
    let sessions: Vec<StoredSessionRow> = session_stmt
        .query_map([], |row| {
            Ok(StoredSessionRow {
                session_id: row.get(0)?,
                vendor: row.get(1)?,
                registered_at_ms: row.get(2)?,
                last_seen_at_ms: row.get(3)?,
            })
        })?
        .collect::<Result<_, _>>()?;

    let mut msg_stmt = conn.prepare(
        "SELECT id, from_session, to_session, body, delivery_state, created_at_ms, delivered_at_ms
         FROM messages
         ORDER BY id ASC",
    )?;
    let messages: Vec<StoredMessageRow> = msg_stmt
        .query_map([], |row| {
            Ok(StoredMessageRow {
                id: row.get(0)?,
                from_session: row.get(1)?,
                to_session: row.get(2)?,
                body: row.get(3)?,
                delivery_state: row.get(4)?,
                created_at_ms: row.get(5)?,
                delivered_at_ms: row.get(6)?,
            })
        })?
        .collect::<Result<_, _>>()?;

    Ok((sessions, messages))
}

fn build_benchmark_report(inputs: &BenchmarkInputs<'_>) -> Result<BenchmarkReport, String> {
    let BenchmarkInputs {
        nonce,
        agents_order,
        broker_startup_ms,
        peer_registration_phase_ms,
        total_wall_ms,
        run_outputs,
        sessions,
        messages,
        continue_resume,
    } = *inputs;
    let session_by_id: BTreeMap<&str, &StoredSessionRow> = sessions
        .iter()
        .map(|row| (row.session_id.as_str(), row))
        .collect();
    let output_by_harness: BTreeMap<Harness, &AgentRunOutput> = run_outputs
        .iter()
        .map(|output| (output.harness, output))
        .collect();

    let agents = agents_order
        .iter()
        .map(|&harness| {
            let session_id = test_session_id(harness);
            let session = session_by_id
                .get(session_id)
                .ok_or_else(|| format!("missing registered session {session_id:?}"))?;
            let output = output_by_harness.get(&harness).ok_or_else(|| {
                format!("missing run timing for agent {:?}", harness.binary_name())
            })?;
            Ok(AgentBenchmark {
                agent: harness.binary_name().to_string(),
                session_id: session.session_id.clone(),
                vendor: session.vendor.clone(),
                role: output.role,
                spawn_epoch_ms: output.spawn_epoch_ms,
                registered_at_ms: session.registered_at_ms,
                registration_ms: session
                    .registered_at_ms
                    .saturating_sub(output.spawn_epoch_ms),
                exit_epoch_ms: output.exit_epoch_ms,
                wall_ms: output.wall_ms,
                exit_code: output.exit_code,
                success: output.success,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;

    let hops = (0..agents_order.len())
        .try_fold(
            (Vec::with_capacity(agents_order.len()), Option::<i64>::None),
            |(mut acc, prev_delivered_at_ms), idx| {
                let from = test_session_id(agents_order[idx]);
                let to = test_session_id(agents_order[(idx + 1) % agents_order.len()]);
                let matched = messages.iter().find(|msg| {
                    msg.from_session == from
                        && msg.to_session == to
                        && msg.body.contains(nonce)
                        && msg.delivery_state == "delivered"
                        && msg.delivered_at_ms.is_some()
                });
                let msg = matched.ok_or_else(|| {
                    format!(
                        "missing delivered hop {from:?} -> {to:?} containing nonce {nonce:?}; recorded messages: {messages:?}"
                    )
                })?;
                let delivered_at_ms = msg.delivered_at_ms.ok_or_else(|| {
                    format!("hop {from:?} -> {to:?} is missing delivered_at_ms")
                })?;
                let broker_delivery_ms = delivered_at_ms.saturating_sub(msg.created_at_ms);
                let hop_turn_ms = prev_delivered_at_ms
                    .map(|prev| msg.created_at_ms.saturating_sub(prev));
                acc.push(HopBenchmark {
                    hop_index: idx + 1,
                    from_session: from.to_string(),
                    to_session: to.to_string(),
                    message_id: msg.id,
                    created_at_ms: msg.created_at_ms,
                    delivered_at_ms,
                    broker_delivery_ms,
                    hop_turn_ms,
                });
                Ok::<_, String>((acc, Some(delivered_at_ms)))
            },
        )?
        .0;

    let ring_round_trip_ms = hops
        .first()
        .zip(hops.last())
        .map(|(first, last)| last.delivered_at_ms.saturating_sub(first.created_at_ms));

    Ok(BenchmarkReport {
        nonce: nonce.to_string(),
        broker_startup_ms,
        peer_registration_phase_ms,
        ring_round_trip_ms,
        total_wall_ms,
        agents,
        hops,
        continue_resume: continue_resume.to_vec(),
    })
}

fn format_ms_i64(ms: i64) -> String {
    format!("{ms} ms")
}

fn format_ms_u64(ms: u64) -> String {
    format!("{ms} ms")
}

fn format_optional_ms(ms: Option<i64>) -> String {
    ms.map_or_else(|| "-".to_string(), format_ms_i64)
}

fn format_optional_u64_ms(ms: Option<u64>) -> String {
    ms.map_or_else(|| "-".to_string(), format_ms_u64)
}

fn render_table(headers: &[&str], rows: &[Vec<String>], right_align: &[bool]) -> String {
    let widths: Vec<usize> = headers
        .iter()
        .enumerate()
        .map(|(col, header)| {
            rows.iter()
                .filter_map(|row| row.get(col))
                .map(String::len)
                .fold(header.len(), usize::max)
        })
        .collect();

    let format_row = |cells: &[String]| -> String {
        cells
            .iter()
            .enumerate()
            .map(|(col, cell)| {
                let width = widths.get(col).copied().unwrap_or(0);
                if right_align.get(col).copied().unwrap_or(false) {
                    format!("{cell:>width$}")
                } else {
                    format!("{cell:<width$}")
                }
            })
            .collect::<Vec<_>>()
            .join("  ")
    };

    let header_cells: Vec<String> = headers.iter().map(|h| (*h).to_string()).collect();
    let separator_cells: Vec<String> = widths.iter().map(|&w| "-".repeat(w)).collect();

    std::iter::once(format_row(&header_cells))
        .chain(std::iter::once(format_row(&separator_cells)))
        .chain(rows.iter().map(|row| format_row(row)))
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_benchmark_tables(report: &BenchmarkReport) -> String {
    let agent_rows: Vec<Vec<String>> = report
        .agents
        .iter()
        .map(|agent| {
            vec![
                agent.agent.clone(),
                agent.role.label().to_string(),
                agent.session_id.clone(),
                format_ms_i64(agent.registration_ms),
                format_ms_u64(agent.wall_ms),
                agent
                    .exit_code
                    .map_or_else(|| "-".to_string(), |code| code.to_string()),
            ]
        })
        .collect();

    let agents_table = render_table(
        &["Agent", "Role", "Session", "Register", "Wall Time", "Exit"],
        &agent_rows,
        &[false, false, false, true, true, true],
    );

    let hop_rows: Vec<Vec<String>> = report
        .hops
        .iter()
        .map(|hop| {
            vec![
                hop.hop_index.to_string(),
                format!("{} -> {}", hop.from_session, hop.to_session),
                format_ms_i64(hop.broker_delivery_ms),
                format_optional_ms(hop.hop_turn_ms),
            ]
        })
        .collect();

    let hops_table = render_table(
        &["Hop", "Route", "Broker Delivery", "Agent Turn"],
        &hop_rows,
        &[true, false, true, true],
    );

    let continue_section = if report.continue_resume.is_empty() {
        String::new()
    } else {
        let continue_rows: Vec<Vec<String>> = report
            .continue_resume
            .iter()
            .map(|row| {
                let (status, detail) = match row.skipped_reason.as_deref() {
                    Some(reason) => ("skipped".to_string(), reason.to_string()),
                    None => (
                        if row.success { "ok" } else { "fail" }.to_string(),
                        "-".to_string(),
                    ),
                };
                let preserved = match row.session_id_preserved {
                    Some(true) => "yes",
                    Some(false) => "no",
                    None => "-",
                };
                vec![
                    row.agent.clone(),
                    row.session_id.clone(),
                    status,
                    format_optional_ms(row.relaunch_register_ms),
                    format_optional_u64_ms(row.wall_ms),
                    preserved.to_string(),
                    detail,
                ]
            })
            .collect();
        let continue_table = render_table(
            &[
                "Agent",
                "Session",
                "Status",
                "Re-Register",
                "Wall Time",
                "Preserved",
                "Detail",
            ],
            &continue_rows,
            &[false, false, false, true, true, false, false],
        );
        format!("\nContinue / Resume Timings\n{continue_table}\n")
    };

    format!(
        "Benchmark Summary (nonce: {})\n\
         \x20 Broker startup:          {:>9}\n\
         \x20 Peer registration phase: {:>9}\n\
         \x20 Ring round-trip:         {:>9}\n\
         \x20 Total wall time:         {:>9}\n\
         \n\
         Per-Agent Timings\n\
         {agents_table}\n\
         \n\
         Ring Relay Hops\n\
         {hops_table}\n\
         {continue_section}",
        report.nonce,
        format_ms_u64(report.broker_startup_ms),
        format_ms_u64(report.peer_registration_phase_ms),
        format_optional_ms(report.ring_round_trip_ms),
        format_ms_u64(report.total_wall_ms),
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn sample_run_outputs() -> Vec<AgentRunOutput> {
        vec![
            AgentRunOutput {
                harness: Harness::ClaudeCode,
                role: AgentRole::Initiator,
                spawn_epoch_ms: 10_000,
                exit_epoch_ms: 28_000,
                wall_ms: 18_000,
                success: true,
                exit_code: Some(0),
                stdout_path: PathBuf::from("claude.stdout.log"),
                stderr_path: PathBuf::from("claude.stderr.log"),
            },
            AgentRunOutput {
                harness: Harness::Antigravity,
                role: AgentRole::Relay,
                spawn_epoch_ms: 1_000,
                exit_epoch_ms: 21_500,
                wall_ms: 20_500,
                success: true,
                exit_code: Some(0),
                stdout_path: PathBuf::from("agy.stdout.log"),
                stderr_path: PathBuf::from("agy.stderr.log"),
            },
            AgentRunOutput {
                harness: Harness::Codex,
                role: AgentRole::Relay,
                spawn_epoch_ms: 1_010,
                exit_epoch_ms: 25_010,
                wall_ms: 24_000,
                success: true,
                exit_code: Some(0),
                stdout_path: PathBuf::from("codex.stdout.log"),
                stderr_path: PathBuf::from("codex.stderr.log"),
            },
        ]
    }

    fn sample_sessions() -> Vec<StoredSessionRow> {
        vec![
            StoredSessionRow {
                session_id: "agy-test".to_string(),
                vendor: "antigravity".to_string(),
                registered_at_ms: 5_200,
                last_seen_at_ms: 20_000,
            },
            StoredSessionRow {
                session_id: "claude-test".to_string(),
                vendor: "claude-code".to_string(),
                registered_at_ms: 13_500,
                last_seen_at_ms: 27_500,
            },
            StoredSessionRow {
                session_id: "codex-test".to_string(),
                vendor: "codex".to_string(),
                registered_at_ms: 7_010,
                last_seen_at_ms: 24_500,
            },
        ]
    }

    fn sample_messages() -> Vec<StoredMessageRow> {
        vec![
            StoredMessageRow {
                id: 1,
                from_session: "claude-test".to_string(),
                to_session: "agy-test".to_string(),
                body: "RELAY relay-abc12345: claude-test".to_string(),
                delivery_state: "delivered".to_string(),
                created_at_ms: 15_000,
                delivered_at_ms: Some(15_006),
            },
            StoredMessageRow {
                id: 2,
                from_session: "agy-test".to_string(),
                to_session: "codex-test".to_string(),
                body: "RELAY relay-abc12345: claude-test -> agy-test".to_string(),
                delivery_state: "delivered".to_string(),
                created_at_ms: 19_206,
                delivered_at_ms: Some(19_211),
            },
            StoredMessageRow {
                id: 3,
                from_session: "codex-test".to_string(),
                to_session: "claude-test".to_string(),
                body: "RELAY relay-abc12345: claude-test -> agy-test -> codex-test".to_string(),
                delivery_state: "delivered".to_string(),
                created_at_ms: 23_711,
                delivered_at_ms: Some(23_715),
            },
        ]
    }

    #[test]
    fn computes_registration_broker_delivery_and_hop_turn_latencies() {
        let agents_order = [Harness::ClaudeCode, Harness::Antigravity, Harness::Codex];
        let run_outputs = sample_run_outputs();
        let sessions = sample_sessions();
        let messages = sample_messages();
        let report = build_benchmark_report(&BenchmarkInputs {
            nonce: "relay-abc12345",
            agents_order: &agents_order,
            broker_startup_ms: 45,
            peer_registration_phase_ms: 8_900,
            total_wall_ms: 28_500,
            run_outputs: &run_outputs,
            sessions: &sessions,
            messages: &messages,
            continue_resume: &[],
        })
        .expect("benchmark report should succeed");

        assert_eq!(report.broker_startup_ms, 45);
        assert_eq!(report.peer_registration_phase_ms, 8_900);
        assert_eq!(report.ring_round_trip_ms, Some(8_715));
        assert_eq!(report.total_wall_ms, 28_500);

        assert_eq!(report.agents.len(), 3);
        assert_eq!(report.agents[0].agent, "claude");
        assert_eq!(report.agents[0].registration_ms, 3_500);
        assert_eq!(report.agents[0].wall_ms, 18_000);
        assert_eq!(report.agents[1].agent, "agy");
        assert_eq!(report.agents[1].registration_ms, 4_200);
        assert_eq!(report.agents[2].agent, "codex");
        assert_eq!(report.agents[2].registration_ms, 6_000);

        assert_eq!(report.hops.len(), 3);
        assert_eq!(report.hops[0].broker_delivery_ms, 6);
        assert_eq!(report.hops[0].hop_turn_ms, None);
        assert_eq!(report.hops[1].broker_delivery_ms, 5);
        assert_eq!(report.hops[1].hop_turn_ms, Some(4_200));
        assert_eq!(report.hops[2].broker_delivery_ms, 4);
        assert_eq!(report.hops[2].hop_turn_ms, Some(4_500));
    }

    #[test]
    fn rejects_missing_delivered_hop() {
        let agents_order = [Harness::ClaudeCode, Harness::Antigravity, Harness::Codex];
        let run_outputs = sample_run_outputs();
        let sessions = sample_sessions();
        let mut messages = sample_messages();
        messages.pop();

        let err = build_benchmark_report(&BenchmarkInputs {
            nonce: "relay-abc12345",
            agents_order: &agents_order,
            broker_startup_ms: 45,
            peer_registration_phase_ms: 8_900,
            total_wall_ms: 28_500,
            run_outputs: &run_outputs,
            sessions: &sessions,
            messages: &messages,
            continue_resume: &[],
        })
        .expect_err("missing hop must fail");

        assert!(err.contains("codex-test"));
        assert!(err.contains("claude-test"));
    }

    #[test]
    fn formats_aligned_tables_and_valid_json() {
        let agents_order = [Harness::ClaudeCode, Harness::Antigravity, Harness::Codex];
        let run_outputs = sample_run_outputs();
        let sessions = sample_sessions();
        let messages = sample_messages();
        let report = build_benchmark_report(&BenchmarkInputs {
            nonce: "relay-abc12345",
            agents_order: &agents_order,
            broker_startup_ms: 45,
            peer_registration_phase_ms: 8_900,
            total_wall_ms: 28_500,
            run_outputs: &run_outputs,
            sessions: &sessions,
            messages: &messages,
            continue_resume: &[],
        })
        .expect("benchmark report should succeed");

        let rendered = format_benchmark_tables(&report);
        assert!(rendered.contains("Benchmark Summary (nonce: relay-abc12345)"));
        assert!(rendered.contains("Broker startup:              45 ms"));
        assert!(rendered.contains("Ring round-trip:           8715 ms"));
        assert!(rendered.contains("claude-test -> agy-test"));
        assert!(rendered.contains("4200 ms"));
        assert!(rendered.contains("4500 ms"));

        let json_str = serde_json::to_string(&report).expect("report should serialize to JSON");
        let parsed: serde_json::Value =
            serde_json::from_str(&json_str).expect("serialized JSON should parse");
        assert_eq!(parsed["ring_round_trip_ms"], 8_715);
        assert_eq!(parsed["hops"][1]["hop_turn_ms"], 4_200);
        assert_eq!(parsed["agents"][0]["role"], "initiator");
    }

    #[test]
    fn agy_mcp_config_sets_no_timeout_and_eager_tools_without_background() {
        let config = build_agy_mcp_config("http://127.0.0.1:7337/mcp");
        assert!(config["mcpServers"].get("agentelegraph").is_none());
        let server = &config["mcpServers"]["broker"];
        assert_eq!(server["url"], "http://127.0.0.1:7337/mcp");
        assert_eq!(server["timeoutSeconds"], -1);
        for tool in [
            "register",
            "list_sessions",
            "send_message",
            "revoke_message",
            "wait_for_message",
        ] {
            assert_eq!(server["tools"][tool]["eager"], true);
            assert!(server["tools"][tool].get("background").is_none());
        }
    }

    #[test]
    fn cli_parses_test_continue_flag_and_continue_support_classifies_harnesses() {
        let default_cli = Cli::try_parse_from(["agentelegraph-live-test"]).unwrap();
        assert!(!default_cli.test_continue);

        let enabled_cli =
            Cli::try_parse_from(["agentelegraph-live-test", "--test-continue"]).unwrap();
        assert!(enabled_cli.test_continue);

        assert!(continue_resume_support(Harness::Antigravity).is_ok());
        assert!(continue_resume_support(Harness::ClaudeCode).is_ok());
        assert!(continue_resume_support(Harness::OpenCode).is_ok());
        let codex_reason = continue_resume_support(Harness::Codex).unwrap_err();
        assert!(codex_reason.contains("codex"));
        assert!(codex_reason.contains("--continue"));
    }

    #[test]
    fn continue_resume_benchmarks_serialize_and_render_aligned_table_with_codex_skipped() {
        let agents_order = [Harness::ClaudeCode, Harness::Antigravity, Harness::Codex];
        let run_outputs = sample_run_outputs();
        let sessions = sample_sessions();
        let messages = sample_messages();
        let continue_rows = vec![
            ContinueResumeBenchmark {
                agent: "claude".to_owned(),
                session_id: "claude-test".to_owned(),
                supported: true,
                skipped_reason: None,
                relaunch_register_ms: Some(1_850),
                wall_ms: Some(4_200),
                session_id_preserved: Some(true),
                exit_code: Some(0),
                success: true,
            },
            ContinueResumeBenchmark {
                agent: "agy".to_owned(),
                session_id: "agy-test".to_owned(),
                supported: true,
                skipped_reason: None,
                relaunch_register_ms: Some(2_100),
                wall_ms: Some(5_100),
                session_id_preserved: Some(true),
                exit_code: Some(0),
                success: true,
            },
            ContinueResumeBenchmark {
                agent: "opencode".to_owned(),
                session_id: "opencode-test".to_owned(),
                supported: true,
                skipped_reason: None,
                relaunch_register_ms: Some(980),
                wall_ms: Some(2_400),
                session_id_preserved: Some(true),
                exit_code: Some(0),
                success: true,
            },
            ContinueResumeBenchmark {
                agent: "codex".to_owned(),
                session_id: "codex-test".to_owned(),
                supported: false,
                skipped_reason: Some(
                    "codex CLI does not support --continue resume flag".to_owned(),
                ),
                relaunch_register_ms: None,
                wall_ms: None,
                session_id_preserved: None,
                exit_code: None,
                success: true,
            },
        ];

        let report = build_benchmark_report(&BenchmarkInputs {
            nonce: "relay-abc12345",
            agents_order: &agents_order,
            broker_startup_ms: 45,
            peer_registration_phase_ms: 8_900,
            total_wall_ms: 40_200,
            run_outputs: &run_outputs,
            sessions: &sessions,
            messages: &messages,
            continue_resume: &continue_rows,
        })
        .expect("benchmark report with continue_resume should succeed");

        assert_eq!(report.continue_resume.len(), 4);
        let rendered = format_benchmark_tables(&report);
        for needle in [
            "Continue / Resume Timings",
            "Re-Register",
            "Preserved",
            "claude",
            "1850 ms",
            "4200 ms",
            "agy",
            "2100 ms",
            "opencode",
            "980 ms",
            "codex",
            "skipped",
            "codex CLI does not support --continue resume flag",
        ] {
            assert!(
                rendered.contains(needle),
                "expected {needle:?} in rendered continue table:\n{rendered}"
            );
        }

        let json_val: serde_json::Value =
            serde_json::to_value(&report).expect("serialize benchmark report");
        let cont_arr = json_val["continue_resume"].as_array().unwrap();
        assert_eq!(cont_arr.len(), 4);
        assert_eq!(cont_arr[0]["agent"], "claude");
        assert_eq!(cont_arr[0]["relaunch_register_ms"], 1_850);
        assert_eq!(cont_arr[0]["session_id_preserved"], true);
        assert_eq!(cont_arr[1]["agent"], "agy");
        assert_eq!(cont_arr[2]["agent"], "opencode");
        assert_eq!(cont_arr[3]["agent"], "codex");
        assert_eq!(cont_arr[3]["supported"], false);
        assert_eq!(
            cont_arr[3]["skipped_reason"],
            "codex CLI does not support --continue resume flag"
        );
    }
}
