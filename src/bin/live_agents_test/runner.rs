//! Process execution, broker lifecycle, and harness spawning for `agentelegraph-live-test`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use agentelegraph::client::BrokerClient;
use agentelegraph::core::{Harness, LiveHeadlessInput};
use agentelegraph::util::{now_unix_ms, pick_ephemeral_loopback_port};
use rusqlite::Connection;
use serde::Serialize;
use tokio::process::{Child, Command};
use tokio::time::Instant;
use uuid::Uuid;

use crate::prompts::{
    build_continue_prompt, build_initiator_prompt, build_relay_prompt, test_session_id,
};
use crate::report::{
    BenchmarkInputs, BenchmarkReport, ContinueResumeBenchmark, build_benchmark_report,
};
use crate::telemetry::read_sqlite_telemetry;
use crate::{Cli, LiveTestError, elapsed_ms, log_info};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AgentRole {
    Initiator,
    Relay,
}

impl AgentRole {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Initiator => "initiator",
            Self::Relay => "relay",
        }
    }
}

/// RAII guard that terminates a spawned [`Child`] on drop unless already shut down.
///
/// Callers should configure the spawned command with `kill_on_drop(true)` (or await
/// [`ChildGuard::shutdown`]) so the child is reaped cleanly even on synchronous drop.
pub(crate) struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    pub(crate) const fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    pub(crate) async fn shutdown(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
            let _ = child.wait().await;
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
        }
    }
}

/// RAII guard that aborts a spawned collector task on drop if it has not completed.
///
/// Polling `&mut self.handle` inside [`AbortOnDropTask::join_with_timeout`] keeps ownership of
/// the [`tokio::task::JoinHandle`] across timeouts and cancellations so [`Drop`] always aborts
/// an unfinished task and drops its owned [`SpawnedAgent`] (`kill_on_drop(true)`).
pub(crate) struct AbortOnDropTask<T> {
    handle: tokio::task::JoinHandle<T>,
}

impl<T> AbortOnDropTask<T> {
    pub(crate) const fn new(handle: tokio::task::JoinHandle<T>) -> Self {
        Self { handle }
    }

    pub(crate) async fn join_with_timeout(
        mut self,
        timeout: Duration,
    ) -> Result<Result<T, tokio::task::JoinError>, tokio::time::error::Elapsed> {
        tokio::time::timeout(timeout, &mut self.handle).await
    }
}

impl<T> Drop for AbortOnDropTask<T> {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

pub(crate) struct SpawnedAgent {
    pub(crate) child: Child,
    pub(crate) spawn_epoch_ms: i64,
    pub(crate) spawn_instant: Instant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentRunOutput {
    pub(crate) harness: Harness,
    pub(crate) role: AgentRole,
    pub(crate) spawn_epoch_ms: i64,
    pub(crate) exit_epoch_ms: i64,
    pub(crate) wall_ms: u64,
    pub(crate) success: bool,
    pub(crate) exit_code: Option<i32>,
    pub(crate) stdout_path: PathBuf,
    pub(crate) stderr_path: PathBuf,
}

pub(crate) fn continue_resume_support(harness: Harness) -> Result<(), &'static str> {
    harness.adapter().supports_continue_resume()
}

pub(crate) async fn run_test(cli: &Cli) -> Result<BenchmarkReport, Box<dyn std::error::Error>> {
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
    let port = pick_ephemeral_loopback_port()?;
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
    let mut broker = ChildGuard::new(spawn_broker(&cli.broker_bin, port, &db_path, &logs_dir)?);
    let broker_client = BrokerClient::from_base_url(&base_url, Duration::from_secs(1))?;
    broker_client
        .wait_for_healthz(Duration::from_secs(15))
        .await?;
    let broker_startup_ms = elapsed_ms(broker_start);

    let agents: Vec<Harness> = cli.agents.iter().copied().map(Harness::from).collect();
    let relay_peers = &agents[1..];
    let initiator = agents[0];
    let wait_secs = cli.timeout_seconds.saturating_sub(15).max(30);

    // 1. Spawn all relay listeners in parallel so they register and block on wait.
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
            false,
        )?;
        tasks.push(AbortOnDropTask::new(spawn_collector(
            agent,
            AgentRole::Relay,
            spawned,
            logs_dir.clone(),
        )));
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
    wait_for_sessions(
        &db_path,
        &required_peers,
        Duration::from_secs(cli.timeout_seconds),
        cli.json,
    )
    .await?;
    let peer_registration_phase_ms = elapsed_ms(peer_reg_start);

    // 3. Spawn the initiator to query sessions, send the nonce into the ring, and await its return.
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
        false,
    )?;
    tasks.push(AbortOnDropTask::new(spawn_collector(
        initiator,
        AgentRole::Initiator,
        initiator_spawned,
        logs_dir.clone(),
    )));

    // 4. Wait for all agent CLIs to exit.
    let mut results = Vec::with_capacity(tasks.len());
    for task in tasks {
        let output = task
            .join_with_timeout(Duration::from_secs(cli.timeout_seconds.saturating_add(30)))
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
        return Err(format!(
            "one or more agent CLIs exited non-zero: {}",
            failed_agents.join(", ")
        )
        .into());
    }

    let (sessions, messages) = read_sqlite_telemetry(&db_path)?;

    // 5. Optionally benchmark `--continue` resume per harness while the broker is still up.
    let continue_resume = if cli.test_continue {
        run_continue_resume_phase(
            &agents,
            root,
            &logs_dir,
            &db_path,
            &mcp_url,
            &nonce,
            cli.timeout_seconds,
            cli.json,
        )
        .await?
    } else {
        Vec::new()
    };

    // Stop the broker cleanly after all phases complete.
    broker.shutdown().await;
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

#[allow(clippy::too_many_arguments)]
fn spawn_agent(
    harness: Harness,
    root: &Path,
    logs_dir: &Path,
    mcp_url: &str,
    prompt: &str,
    timeout_seconds: u64,
    keep_unarchived_for_continue: bool,
    resume_continue: bool,
) -> Result<SpawnedAgent, Box<dyn std::error::Error>> {
    let adapter = harness.adapter();
    let binary = adapter.binary_name();
    let workdir = root.join(format!("work-{binary}"));
    let xdg_state = root.join(format!("xdg-state-{binary}"));
    let xdg_cache = root.join(format!("xdg-cache-{binary}"));

    if !resume_continue {
        std::fs::create_dir_all(&workdir)?;
        init_git_repo(&workdir)?;
        std::fs::create_dir_all(&xdg_state)?;
        std::fs::create_dir_all(&xdg_cache)?;
    }

    let invocation = adapter.build_live_headless_invocation(&LiveHeadlessInput {
        root,
        workdir: &workdir,
        mcp_url,
        prompt,
        timeout_seconds,
        keep_unarchived_for_continue,
        resume_continue,
    })?;

    for (path, contents) in &invocation.staged_files {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        agentelegraph::util::fs::write_atomic(path, contents.as_bytes())?;
    }

    let mut cmd = Command::new(binary);
    cmd.current_dir(&workdir)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("XDG_CACHE_HOME", &xdg_cache);
    for (k, v) in &invocation.extra_env {
        cmd.env(k, v);
    }
    cmd.args(&invocation.args);

    let log_suffix = if resume_continue { ".continue" } else { "" };
    let stdout_file =
        std::fs::File::create(logs_dir.join(format!("{binary}{log_suffix}.stdout.log")))?;
    let stderr_file =
        std::fs::File::create(logs_dir.join(format!("{binary}{log_suffix}.stderr.log")))?;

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

        let mut spawned = spawn_agent(
            harness,
            root,
            logs_dir,
            mcp_url,
            &prompt,
            timeout_seconds,
            true,
            true,
        )?;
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

#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::process::Stdio;
    use std::time::Duration;

    use tokio::process::Command;

    use super::{AbortOnDropTask, ChildGuard};

    fn pid_is_alive(pid: u32) -> bool {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    async fn wait_for_pid_exit(pid: u32, timeout: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if !pid_is_alive(pid) {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn child_guard_kills_child_on_early_drop() {
        let child = Command::new("sleep")
            .arg("60")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pid = child.id().expect("spawned sleep must have pid");

        {
            let _guard = ChildGuard::new(child);
            assert!(pid_is_alive(pid));
        }

        assert!(
            wait_for_pid_exit(pid, Duration::from_secs(3)).await,
            "ChildGuard drop must terminate child pid {pid}"
        );
    }

    #[tokio::test]
    async fn abort_on_drop_task_kills_spawned_child_on_early_drop() {
        let mut child = Command::new("sleep")
            .arg("60")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pid = child.id().expect("spawned sleep must have pid");

        {
            let _task = AbortOnDropTask::new(tokio::spawn(async move {
                let _ = child.wait().await;
            }));
            tokio::task::yield_now().await;
            assert!(pid_is_alive(pid));
        }

        assert!(
            wait_for_pid_exit(pid, Duration::from_secs(3)).await,
            "AbortOnDropTask drop must abort collector and terminate child pid {pid}"
        );
    }

    #[tokio::test]
    async fn abort_on_drop_task_kills_spawned_child_on_timeout() {
        let mut child = Command::new("sleep")
            .arg("60")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pid = child.id().expect("spawned sleep must have pid");

        let task = AbortOnDropTask::new(tokio::spawn(async move {
            let _ = child.wait().await;
        }));
        tokio::task::yield_now().await;
        assert!(pid_is_alive(pid));

        let result = task.join_with_timeout(Duration::from_millis(20)).await;
        assert!(
            result.is_err(),
            "expected join_with_timeout to time out on long-running child"
        );

        assert!(
            wait_for_pid_exit(pid, Duration::from_secs(3)).await,
            "timed-out join_with_timeout must abort collector and terminate child pid {pid}"
        );
    }
}
