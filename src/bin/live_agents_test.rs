#![forbid(unsafe_code)]

//! Live multi-vendor integration test harness for `agentelegraph`.
//!
//! Spawns a local `agentelegraph` broker backed by a temporary SQLite database,
//! configures Nix-packaged `claude`, `agy`, `codex`, and `opencode` CLIs against
//! its Streamable HTTP MCP endpoint, runs a ring-relay conversation across all
//! participating agents, and verifies every registration and delivered hop in SQLite.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::time::Duration;

use clap::{Parser, ValueEnum};
use reqwest::Client;
use rusqlite::Connection;
use serde_json::json;
use tokio::process::{Child, Command};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, ValueEnum)]
enum AgentKind {
    Claude,
    Agy,
    Codex,
    Opencode,
}

impl AgentKind {
    const fn session_id(self) -> &'static str {
        match self {
            Self::Claude => "claude-test",
            Self::Agy => "agy-test",
            Self::Codex => "codex-test",
            Self::Opencode => "opencode-test",
        }
    }

    const fn vendor_label(self) -> &'static str {
        match self {
            Self::Claude => "claude-code",
            Self::Agy => "antigravity",
            Self::Codex => "codex",
            Self::Opencode => "opencode",
        }
    }

    const fn binary_name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Agy => "agy",
            Self::Codex => "codex",
            Self::Opencode => "opencode",
        }
    }
}

impl std::fmt::Display for AgentKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.binary_name())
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
        default_values_t = [AgentKind::Claude, AgentKind::Agy, AgentKind::Codex, AgentKind::Opencode]
    )]
    agents: Vec<AgentKind>,

    /// Overall timeout in seconds for each phase (peer registration and ring completion).
    #[arg(long, default_value_t = 120)]
    timeout_seconds: u64,

    /// Path to the `agentelegraph` broker binary (defaults to `agentelegraph` on PATH).
    #[arg(long, default_value = "agentelegraph")]
    broker_bin: PathBuf,

    /// Keep the temporary workspace, SQLite database, and per-agent logs on exit.
    #[arg(long)]
    keep_temp: bool,
}

struct AgentRunOutput {
    kind: AgentKind,
    success: bool,
    exit_code: Option<i32>,
    stdout_path: PathBuf,
    stderr_path: PathBuf,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    if cli.agents.len() < 2 {
        eprintln!("error: --agents must specify at least 2 agents to form a relay ring");
        return ExitCode::FAILURE;
    }

    match run_test(&cli).await {
        Ok(()) => {
            println!(
                "PASS: all agents registered, relayed messages over MCP, and persisted delivered hops in SQLite."
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("FAIL: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run_test(cli: &Cli) -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::Builder::new()
        .prefix("agentelegraph-live-test-")
        .tempdir()?;
    let root = temp.path().to_path_buf();

    let result = run_test_in_dir(cli, &root).await;
    if cli.keep_temp || result.is_err() {
        let preserved = temp.keep();
        println!("Preserved test artifacts at {}", preserved.display());
    }
    result
}

async fn run_test_in_dir(cli: &Cli, root: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let logs_dir = root.join("logs");
    std::fs::create_dir_all(&logs_dir)?;

    let db_path = root.join("broker.sqlite3");
    let port = pick_ephemeral_port()?;
    let base_url = format!("http://127.0.0.1:{port}");
    let mcp_url = format!("{base_url}/mcp");
    let nonce = format!("relay-{}", &Uuid::new_v4().to_string()[..8]);

    println!(
        "Starting agentelegraph broker at {mcp_url} (db: {})",
        db_path.display()
    );
    let mut broker = spawn_broker(&cli.broker_bin, port, &db_path, &logs_dir)?;
    wait_for_healthz(&base_url, Duration::from_secs(15)).await?;

    let relay_peers = &cli.agents[1..];
    let initiator = cli.agents[0];
    let wait_secs = cli.timeout_seconds.saturating_sub(15).max(30);

    // 1. Spawn all relay listeners in parallel so they register and block on wait_for_message.
    let mut tasks = Vec::new();
    for (idx, &agent) in relay_peers.iter().enumerate() {
        let next_agent = if idx + 1 < relay_peers.len() {
            relay_peers[idx + 1]
        } else {
            initiator
        };
        let prompt = build_relay_prompt(agent, next_agent, root, wait_secs);
        let child = spawn_agent(
            agent,
            root,
            &logs_dir,
            &mcp_url,
            &prompt,
            cli.timeout_seconds,
        )?;
        tasks.push(spawn_collector(agent, child, logs_dir.clone()));
    }

    // 2. Wait until every relay peer has called `register` on the broker.
    let required_peers: Vec<&str> = relay_peers.iter().map(|a| a.session_id()).collect();
    println!(
        "Waiting for relay peers to register: {}",
        required_peers.join(", ")
    );
    if let Err(err) = wait_for_sessions(
        &db_path,
        &required_peers,
        Duration::from_secs(cli.timeout_seconds),
    )
    .await
    {
        let _ = broker.start_kill();
        let _ = broker.wait().await;
        return Err(err);
    }

    // 3. Spawn the initiator to list_sessions, send the nonce into the ring, and await its return.
    let first_target = relay_peers[0];
    let initiator_prompt = build_initiator_prompt(
        initiator,
        first_target,
        &cli.agents,
        &nonce,
        root,
        wait_secs,
    );
    println!(
        "Launching initiator {} -> {} (nonce: {nonce})",
        initiator.session_id(),
        first_target.session_id()
    );
    let initiator_child = spawn_agent(
        initiator,
        root,
        &logs_dir,
        &mcp_url,
        &initiator_prompt,
        cli.timeout_seconds,
    )?;
    tasks.push(spawn_collector(
        initiator,
        initiator_child,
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
        .map_err(|_| "timed out waiting for agent processes to exit")??;
        results.push(output);
    }

    // Stop the broker cleanly before verifying SQLite.
    let _ = broker.start_kill();
    let _ = broker.wait().await;

    for res in &results {
        println!(
            "  [{:8}] exit={:?} stdout={} stderr={}",
            res.kind.binary_name(),
            res.exit_code,
            res.stdout_path.display(),
            res.stderr_path.display()
        );
    }

    let failed_agents: Vec<&str> = results
        .iter()
        .filter(|r| !r.success)
        .map(|r| r.kind.binary_name())
        .collect();
    if !failed_agents.is_empty() {
        return Err(format!(
            "one or more agent CLIs exited non-zero: {}",
            failed_agents.join(", ")
        )
        .into());
    }

    verify_sqlite_ring(&db_path, &cli.agents, &nonce)?;
    Ok(())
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

async fn wait_for_healthz(
    base_url: &str,
    timeout: Duration,
) -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::new();
    let url = format!("{base_url}/healthz");
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Ok(resp) = client.get(&url).send().await
            && resp.status().is_success()
        {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!("broker did not become healthy at {url}").into());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn wait_for_sessions(
    db_path: &Path,
    required: &[&str],
    timeout: Duration,
) -> Result<(), Box<dyn std::error::Error>> {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut last_present = BTreeSet::new();
    loop {
        if let Ok(conn) = Connection::open(db_path)
            && let Ok(mut stmt) = conn.prepare("SELECT session_id FROM sessions")
            && let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(0))
        {
            let present: BTreeSet<String> = rows.flatten().collect();
            if present != last_present {
                let joined: Vec<&str> = present.iter().map(String::as_str).collect();
                println!("  registered so far: [{}]", joined.join(", "));
                last_present = present;
            }
            if required.iter().all(|id| last_present.contains(*id)) {
                return Ok(());
            }
        }
        if tokio::time::Instant::now() >= deadline {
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

fn spawn_agent(
    kind: AgentKind,
    root: &Path,
    logs_dir: &Path,
    mcp_url: &str,
    prompt: &str,
    timeout_seconds: u64,
) -> Result<Child, Box<dyn std::error::Error>> {
    let workdir = root.join(format!("work-{}", kind.binary_name()));
    std::fs::create_dir_all(&workdir)?;
    init_git_repo(&workdir)?;

    let mut cmd = match kind {
        AgentKind::Claude => {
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

            let mut c = Command::new("claude");
            c.current_dir(&workdir)
                .arg("--mcp-config")
                .arg(&mcp_config_path)
                .arg("--strict-mcp-config")
                .arg("--dangerously-skip-permissions")
                .arg("--name")
                .arg(kind.session_id())
                .arg("--output-format")
                .arg("text")
                .arg("-p")
                .arg(prompt);
            c
        }
        AgentKind::Agy => {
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
                serde_json::to_string_pretty(&json!({
                    "mcpServers": {
                        "agentelegraph": {
                            "url": mcp_url
                        }
                    }
                }))?,
            )?;

            let mut c = Command::new("agy");
            c.current_dir(&workdir)
                .arg("--dangerously-skip-permissions")
                .arg("--disable-slash-commands")
                .arg("--print-timeout")
                .arg(format!("{timeout_seconds}s"))
                .arg("--print")
                .arg(prompt);
            c
        }
        AgentKind::Codex => {
            let mut c = Command::new("codex");
            c.current_dir(&workdir)
                .arg("exec")
                .arg("--ignore-user-config")
                .arg("--ephemeral")
                .arg("--dangerously-bypass-approvals-and-sandbox")
                .arg("-c")
                .arg(format!("mcp_servers.agentelegraph.url=\"{mcp_url}\""))
                .arg(prompt);
            c
        }
        AgentKind::Opencode => {
            let oc_config = json!({
                "mcp": {
                    "agentelegraph": {
                        "type": "remote",
                        "url": mcp_url,
                        "enabled": true
                    }
                }
            });
            let mut c = Command::new("opencode");
            c.current_dir(&workdir)
                .env(
                    "OPENCODE_CONFIG_CONTENT",
                    serde_json::to_string(&oc_config)?,
                )
                .arg("run")
                .arg("--standalone")
                .arg("--auto")
                .arg("--archived")
                .arg(prompt);
            c
        }
    };

    let stdout_file =
        std::fs::File::create(logs_dir.join(format!("{}.stdout.log", kind.binary_name())))?;
    let stderr_file =
        std::fs::File::create(logs_dir.join(format!("{}.stderr.log", kind.binary_name())))?;

    cmd.stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .kill_on_drop(true);

    Ok(cmd.spawn()?)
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
    kind: AgentKind,
    mut child: Child,
    logs_dir: PathBuf,
) -> tokio::task::JoinHandle<AgentRunOutput> {
    tokio::spawn(async move {
        let stdout_path = logs_dir.join(format!("{}.stdout.log", kind.binary_name()));
        let stderr_path = logs_dir.join(format!("{}.stderr.log", kind.binary_name()));
        match child.wait().await {
            Ok(status) => AgentRunOutput {
                kind,
                success: status.success(),
                exit_code: status.code(),
                stdout_path,
                stderr_path,
            },
            Err(err) => {
                let _ = std::fs::write(&stderr_path, err.to_string());
                AgentRunOutput {
                    kind,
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
    agent: AgentKind,
    next_agent: AgentKind,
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
        agent.session_id(),
        agent.vendor_label(),
        workspace.display().to_string(),
        agent.session_id(),
        agent.session_id(),
        next_agent.session_id(),
        agent.session_id(),
    )
}

fn build_initiator_prompt(
    initiator: AgentKind,
    first_target: AgentKind,
    all_agents: &[AgentKind],
    nonce: &str,
    workspace: &Path,
    wait_secs: u64,
) -> String {
    let expected_peers: Vec<&str> = all_agents.iter().map(|a| a.session_id()).collect();
    format!(
        "You are running an automated agentelegraph MCP integration test as the ring initiator. \
         Use ONLY the agentelegraph MCP tools and perform these exact steps in order:\n\
         1. Call `register` with session_id={:?}, vendor={:?}, workspace={:?}.\n\
         2. Call `list_sessions` to confirm peers ({}) are registered.\n\
         3. Call `send_message` with from_session={:?}, to_session={:?}, and body={:?}.\n\
         4. Call `wait_for_message` with session_id={:?} and timeout_seconds={wait_secs} to receive the relayed message back.\n\
         5. Print the final received message body and stop immediately.",
        initiator.session_id(),
        initiator.vendor_label(),
        workspace.display().to_string(),
        expected_peers.join(", "),
        initiator.session_id(),
        first_target.session_id(),
        format!("RELAY {nonce}: {}", initiator.session_id()),
        initiator.session_id(),
    )
}

fn verify_sqlite_ring(
    db_path: &Path,
    agents: &[AgentKind],
    nonce: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let conn = Connection::open(db_path)?;

    let mut session_stmt = conn.prepare("SELECT session_id FROM sessions")?;
    let registered: BTreeSet<String> = session_stmt
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<_, _>>()?;

    for agent in agents {
        if !registered.contains(agent.session_id()) {
            return Err(format!("missing registered session {:?}", agent.session_id()).into());
        }
    }

    let mut msg_stmt = conn.prepare(
        "SELECT from_session, to_session, body, delivery_state FROM messages ORDER BY id ASC",
    )?;
    let messages: Vec<(String, String, String, String)> = msg_stmt
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<Result<_, _>>()?;

    for idx in 0..agents.len() {
        let from = agents[idx].session_id();
        let to = agents[(idx + 1) % agents.len()].session_id();
        let matched = messages.iter().any(|(f, t, body, state)| {
            f == from && t == to && body.contains(nonce) && state == "delivered"
        });
        if !matched {
            return Err(format!(
                "missing delivered hop {from:?} -> {to:?} containing nonce {nonce:?}; recorded messages: {messages:?}"
            )
            .into());
        }
    }

    Ok(())
}
