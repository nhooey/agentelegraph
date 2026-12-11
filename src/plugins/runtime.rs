//! Child-process plugin runtime supporting long-lived supervised and one-shot execution modes.
//!
//! All process I/O runs asynchronously on Tokio without blocking reactor worker threads.

use std::collections::BTreeMap;
use std::process::Stdio;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until, timeout};

use crate::core::DomainError;
use crate::plugins::protocol::{
    ExecutionMode, HealthCheckParams, HealthCheckResult, InitializeParams, InitializeResult,
    METHOD_HEALTH_CHECK, METHOD_INITIALIZE, METHOD_SHUTDOWN, PROTOCOL_VERSION, RequestId, RpcError,
    RpcRequest, RpcResponse, ShutdownParams, ShutdownResult, WireError, decode_ndjson_line,
    encode_ndjson_line,
};

/// Default per-request timeout in milliseconds for long-lived supervised plugins.
pub const DEFAULT_SUPERVISED_TIMEOUT_MS: u64 = 5_000;

/// Default total invocation timeout in milliseconds for one-shot CLI/hook plugins.
pub const DEFAULT_ONE_SHOT_TIMEOUT_MS: u64 = 1_000;

/// Default graceful shutdown wait budget in milliseconds before `SIGTERM`/`SIGKILL` escalation.
pub const DEFAULT_SHUTDOWN_TIMEOUT_MS: u64 = 2_000;

/// Default initial exponential restart backoff delay in milliseconds.
pub const DEFAULT_INITIAL_BACKOFF_MS: u64 = 100;

/// Default maximum exponential restart backoff delay in milliseconds.
pub const DEFAULT_MAX_BACKOFF_MS: u64 = 5_000;

/// Tracing target used for forwarded plugin `stderr` diagnostics.
pub const PLUGIN_STDERR_TARGET: &str = "agentelegraph::plugin";

/// Startup lifecycle policy for a long-lived supervised plugin.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StartupPolicy {
    /// Spawn and run `initialize` immediately when constructing [`SupervisedPluginClient`].
    #[default]
    Eager,
    /// Defer process spawn and `initialize` until the first RPC call.
    Lazy,
}

/// Restart policy for a long-lived supervised plugin after an unexpected crash or framing error.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RestartPolicy {
    /// Restart with bounded exponential backoff on the next call after a crash or framing error.
    #[default]
    OnFailure,
    /// Do not restart after a crash; fail subsequent calls with [`PluginError::RestartDisabled`].
    Never,
}

/// Typed runtime errors returned by [`SupervisedPluginClient`] and [`OneShotPluginClient`].
#[derive(Debug, Error)]
pub enum PluginError {
    /// Spawning the plugin child process failed.
    #[error("failed to spawn plugin \"{alias}\" ({command}): {source}")]
    SpawnFailed {
        alias: String,
        command: String,
        #[source]
        source: std::io::Error,
    },

    /// Pipe I/O failed while communicating with the plugin child process.
    #[error("plugin \"{alias}\" I/O error ({context}): {source}")]
    Io {
        alias: String,
        context: String,
        #[source]
        source: std::io::Error,
    },

    /// A request or one-shot invocation exceeded its configured timeout budget.
    #[error("plugin \"{alias}\" timed out after {timeout_ms}ms calling `{method}`")]
    Timeout {
        alias: String,
        method: String,
        timeout_ms: u64,
    },

    /// The plugin child process exited unexpectedly or closed `stdout` before answering.
    #[error("plugin \"{alias}\" crashed or closed stdout unexpectedly: {reason}")]
    Crashed { alias: String, reason: String },

    /// The plugin emitted non-JSON `stdout`, a malformed envelope, a mismatched ID, or an
    /// incompatible protocol version.
    #[error("plugin \"{alias}\" protocol error: {reason}")]
    Protocol { alias: String, reason: String },

    /// The supervised plugin client was already shut down.
    #[error("plugin \"{alias}\" is shut down")]
    ShutDown { alias: String },

    /// The plugin crashed and its `restart_policy` is `never`.
    #[error("plugin \"{alias}\" cannot restart under restart_policy=never: {reason}")]
    RestartDisabled { alias: String, reason: String },

    /// Structured domain validation or state error (`kind: "domain"`).
    #[error("domain error from plugin: {0}")]
    Domain(#[from] DomainError),

    /// Structured storage backend error (`kind: "storage"`).
    #[error("storage error from plugin \"{alias}\" (retryable={retryable}): {message}")]
    Storage {
        alias: String,
        retryable: bool,
        message: String,
        code: Option<String>,
    },

    /// Structured multiplexer backend error (`kind: "multiplexer"`).
    #[error("multiplexer error from plugin \"{alias}\" (retryable={retryable}): {message}")]
    Multiplexer {
        alias: String,
        retryable: bool,
        message: String,
        code: Option<String>,
    },

    /// Structured generic plugin error (`kind: "plugin"`).
    #[error("plugin error from \"{alias}\" (retryable={retryable}): {message}")]
    Plugin {
        alias: String,
        retryable: bool,
        message: String,
        code: Option<String>,
    },

    /// Unstructured JSON-RPC 2.0 error returned by the plugin (for example `-32601`).
    #[error("json-rpc error from plugin \"{alias}\": {error}")]
    Rpc { alias: String, error: RpcError },
}

impl PluginError {
    /// Returns `true` when the error represents a transient failure safe to retry.
    pub const fn is_retryable(&self) -> bool {
        match self {
            Self::Timeout { .. } | Self::Crashed { .. } | Self::Io { .. } => true,
            Self::Storage { retryable, .. }
            | Self::Multiplexer { retryable, .. }
            | Self::Plugin { retryable, .. } => *retryable,
            Self::SpawnFailed { .. }
            | Self::Protocol { .. }
            | Self::ShutDown { .. }
            | Self::RestartDisabled { .. }
            | Self::Domain(_)
            | Self::Rpc { .. } => false,
        }
    }
}

/// Configuration for spawning and supervising an out-of-process stdio plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginProcessConfig {
    /// Human-readable plugin alias (used in tracing and error messages).
    pub alias: String,
    /// Optional capability domain label (e.g. `"storage"`, `"multiplexer"`) for tracing tags.
    pub domain: Option<String>,
    /// Executable path or command name to spawn.
    pub command: String,
    /// Command-line arguments passed to the plugin executable.
    pub args: Vec<String>,
    /// Environment variable overrides overlaid onto the inherited host environment.
    pub env: BTreeMap<String, String>,
    /// Opaque JSON options object forwarded verbatim in `initialize.params.options`.
    pub options: serde_json::Map<String, serde_json::Value>,
    /// Per-request timeout budget in milliseconds.
    pub timeout_ms: u64,
    /// Graceful shutdown wait budget in milliseconds before `SIGTERM`/`SIGKILL` escalation.
    pub shutdown_timeout_ms: u64,
    /// Eager vs. lazy startup for [`SupervisedPluginClient`].
    pub startup: StartupPolicy,
    /// Restart behavior after crash or framing corruption for [`SupervisedPluginClient`].
    pub restart_policy: RestartPolicy,
    /// Initial exponential restart backoff delay in milliseconds.
    pub initial_backoff_ms: u64,
    /// Maximum exponential restart backoff delay in milliseconds.
    pub max_backoff_ms: u64,
    /// Host version string sent in `initialize.params.host_version`.
    pub host_version: String,
}

impl PluginProcessConfig {
    /// Creates a supervised plugin configuration with standard defaults (`timeout_ms = 5000`,
    /// `startup = eager`, `restart_policy = on-failure`).
    pub fn new(alias: impl Into<String>, command: impl Into<String>) -> Self {
        Self {
            alias: alias.into(),
            domain: None,
            command: command.into(),
            args: Vec::new(),
            env: BTreeMap::new(),
            options: serde_json::Map::new(),
            timeout_ms: DEFAULT_SUPERVISED_TIMEOUT_MS,
            shutdown_timeout_ms: DEFAULT_SHUTDOWN_TIMEOUT_MS,
            startup: StartupPolicy::Eager,
            restart_policy: RestartPolicy::OnFailure,
            initial_backoff_ms: DEFAULT_INITIAL_BACKOFF_MS,
            max_backoff_ms: DEFAULT_MAX_BACKOFF_MS,
            host_version: crate::VERSION.to_owned(),
        }
    }

    /// Creates a one-shot plugin configuration with a tighter default timeout (`1000` ms).
    pub fn new_one_shot(alias: impl Into<String>, command: impl Into<String>) -> Self {
        Self::new(alias, command).with_timeout_ms(DEFAULT_ONE_SHOT_TIMEOUT_MS)
    }

    /// Sets the capability domain label attached to `stderr` tracing events.
    pub fn with_domain(mut self, domain: impl Into<String>) -> Self {
        self.domain = Some(domain.into());
        self
    }

    /// Sets command-line arguments passed to the plugin executable.
    pub fn with_args(mut self, args: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }

    /// Adds a single environment variable override overlaid onto the inherited environment.
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }

    /// Replaces the opaque `options` object forwarded during `initialize`.
    pub fn with_options(mut self, options: serde_json::Map<String, serde_json::Value>) -> Self {
        self.options = options;
        self
    }

    /// Sets the per-request (or one-shot) timeout budget in milliseconds.
    pub const fn with_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = timeout_ms;
        self
    }

    /// Sets the graceful shutdown wait budget in milliseconds.
    pub const fn with_shutdown_timeout_ms(mut self, shutdown_timeout_ms: u64) -> Self {
        self.shutdown_timeout_ms = shutdown_timeout_ms;
        self
    }

    /// Sets eager or lazy startup policy.
    pub const fn with_startup(mut self, startup: StartupPolicy) -> Self {
        self.startup = startup;
        self
    }

    /// Sets the crash restart policy.
    pub const fn with_restart_policy(mut self, restart_policy: RestartPolicy) -> Self {
        self.restart_policy = restart_policy;
        self
    }

    /// Sets the initial and maximum exponential restart backoff delays in milliseconds.
    pub const fn with_backoff_ms(mut self, initial_ms: u64, max_ms: u64) -> Self {
        self.initial_backoff_ms = initial_ms;
        self.max_backoff_ms = max_ms;
        self
    }
}

/// Computes bounded exponential backoff in milliseconds for `consecutive_failures` (1-indexed).
pub fn compute_backoff_ms(initial_ms: u64, max_ms: u64, consecutive_failures: u32) -> u64 {
    if initial_ms == 0 || max_ms == 0 {
        return 0;
    }
    let shift = consecutive_failures.saturating_sub(1).min(30);
    let factor = 1_u64.checked_shl(shift).unwrap_or(u64::MAX);
    initial_ms.saturating_mul(factor).min(max_ms)
}

struct RunningChild {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    stderr_task: JoinHandle<()>,
    initialize_result: InitializeResult,
    next_id: u64,
}

impl Drop for RunningChild {
    fn drop(&mut self) {
        self.stderr_task.abort();
    }
}

enum StopReason {
    ShutDown,
    RestartDisabled(String),
}

enum LifecycleState {
    Idle {
        consecutive_failures: u32,
        next_restart_at: Option<Instant>,
    },
    Running(Box<RunningChild>),
    Stopped {
        reason: StopReason,
    },
}

/// Long-lived crash-supervised stdio JSON-RPC 2.0 plugin client.
///
/// Serializes requests over the child's stdio pipes, streams `stderr` to `tracing`, enforces
/// per-request timeouts, recycles wedged or corrupt children, restarts with bounded exponential
/// backoff under `RestartPolicy::OnFailure`, and executes ordered graceful shutdown.
pub struct SupervisedPluginClient {
    config: PluginProcessConfig,
    state: Mutex<LifecycleState>,
}

impl SupervisedPluginClient {
    /// Creates a new supervised plugin client.
    ///
    /// Under [`StartupPolicy::Eager`], spawns the plugin and completes the `initialize` handshake
    /// before returning. Under [`StartupPolicy::Lazy`], defers spawning until the first call.
    pub async fn new(config: PluginProcessConfig) -> Result<Self, PluginError> {
        let initial_state = match config.startup {
            StartupPolicy::Eager => {
                let running = spawn_and_initialize(&config, ExecutionMode::LongLived).await?;
                LifecycleState::Running(Box::new(running))
            }
            StartupPolicy::Lazy => LifecycleState::Idle {
                consecutive_failures: 0,
                next_restart_at: None,
            },
        };
        Ok(Self {
            config,
            state: Mutex::new(initial_state),
        })
    }

    /// Returns the plugin's configured alias.
    pub fn alias(&self) -> &str {
        &self.config.alias
    }

    /// Returns the [`InitializeResult`] from the active child process, if currently running.
    pub async fn initialize_result(&self) -> Option<InitializeResult> {
        let guard = self.state.lock().await;
        match &*guard {
            LifecycleState::Running(child) => Some(child.initialize_result.clone()),
            LifecycleState::Idle { .. } | LifecycleState::Stopped { .. } => None,
        }
    }

    /// Returns the OS process ID of the active child process, if currently running.
    pub async fn pid(&self) -> Option<u32> {
        let guard = self.state.lock().await;
        match &*guard {
            LifecycleState::Running(child) => child.child.id(),
            LifecycleState::Idle { .. } | LifecycleState::Stopped { .. } => None,
        }
    }

    /// Sends a typed JSON-RPC 2.0 request and decodes its typed response within `timeout_ms`.
    pub async fn call<P, R>(&self, method: &str, params: &P) -> Result<R, PluginError>
    where
        P: Serialize + Sync,
        R: DeserializeOwned,
    {
        let mut guard = self.state.lock().await;

        // If a running child already exited while idle between requests, recycle it cleanly before
        // deciding whether to restart or stop.
        if let LifecycleState::Running(running) = &mut *guard
            && let Ok(Some(status)) = running.child.try_wait()
        {
            let reason = format!("process exited while idle with {status}");
            let old = std::mem::replace(
                &mut *guard,
                LifecycleState::Idle {
                    consecutive_failures: 0,
                    next_restart_at: None,
                },
            );
            if let LifecycleState::Running(child) = old {
                reap_child(child).await;
            }
            *guard = next_state_after_failure(&self.config, 0, reason);
        }

        // Ensure a running, initialized child is available.
        let failures_before_spawn = match &*guard {
            LifecycleState::Running(_) => 0,
            LifecycleState::Stopped {
                reason: StopReason::ShutDown,
            } => {
                return Err(PluginError::ShutDown {
                    alias: self.config.alias.clone(),
                });
            }
            LifecycleState::Stopped {
                reason: StopReason::RestartDisabled(reason),
            } => {
                return Err(PluginError::RestartDisabled {
                    alias: self.config.alias.clone(),
                    reason: reason.clone(),
                });
            }
            LifecycleState::Idle {
                consecutive_failures,
                next_restart_at,
            } => {
                if let Some(deadline) = *next_restart_at {
                    sleep_until(deadline).await;
                }
                *consecutive_failures
            }
        };

        if matches!(&*guard, LifecycleState::Idle { .. }) {
            match spawn_and_initialize(&self.config, ExecutionMode::LongLived).await {
                Ok(running) => {
                    *guard = LifecycleState::Running(Box::new(running));
                }
                Err(err) => {
                    *guard = next_state_after_failure(
                        &self.config,
                        failures_before_spawn,
                        err.to_string(),
                    );
                    return Err(err);
                }
            }
        }

        let outcome = match &mut *guard {
            LifecycleState::Running(running) => {
                exchange_request(&self.config, running, method, params).await
            }
            LifecycleState::Idle { .. } | LifecycleState::Stopped { .. } => {
                return Err(PluginError::ShutDown {
                    alias: self.config.alias.clone(),
                });
            }
        };

        match outcome {
            ExchangeOutcome::Ok(value) => Ok(value),
            ExchangeOutcome::RpcFailure(err) => Err(err),
            ExchangeOutcome::RecycleChild(err) => {
                let reason = err.to_string();
                let old = std::mem::replace(
                    &mut *guard,
                    LifecycleState::Idle {
                        consecutive_failures: 0,
                        next_restart_at: None,
                    },
                );
                if let LifecycleState::Running(child) = old {
                    reap_child(child).await;
                }
                *guard = next_state_after_failure(&self.config, failures_before_spawn, reason);
                Err(err)
            }
        }
    }

    /// Calls the shared `health_check` lifecycle RPC.
    pub async fn health_check(&self) -> Result<HealthCheckResult, PluginError> {
        self.call(METHOD_HEALTH_CHECK, &HealthCheckParams {}).await
    }

    /// Gracefully shuts down the supervised plugin child process.
    ///
    /// Sends `shutdown`, closes `stdin`, waits up to `shutdown_timeout_ms`, sends `SIGTERM` on
    /// Unix, and escalates to `SIGKILL` so no orphaned child process survives host exit.
    pub async fn shutdown(&self) -> Result<(), PluginError> {
        let old = {
            let mut guard = self.state.lock().await;
            std::mem::replace(
                &mut *guard,
                LifecycleState::Stopped {
                    reason: StopReason::ShutDown,
                },
            )
        };

        let LifecycleState::Running(mut running) = old else {
            return Ok(());
        };

        let grace = Duration::from_millis(self.config.shutdown_timeout_ms);

        // Best-effort `shutdown` RPC before closing stdin.
        let _ = exchange_request_with_timeout::<ShutdownParams, ShutdownResult>(
            &self.config,
            &mut running,
            METHOD_SHUTDOWN,
            &ShutdownParams {},
            grace,
        )
        .await;

        // Close stdin so plugins awaiting EOF exit cleanly.
        drop(running.stdin.take());

        // Wait up to `shutdown_timeout_ms` for graceful exit.
        if timeout(grace, running.child.wait()).await.is_ok() {
            running.stderr_task.abort();
            return Ok(());
        }

        // Escalate to SIGTERM on Unix and wait up to `shutdown_timeout_ms`.
        #[cfg(unix)]
        if let Some(raw_pid) = running.child.id()
            && let Ok(signed_pid) = i32::try_from(raw_pid)
            && let Some(pid) = rustix::process::Pid::from_raw(signed_pid)
        {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
            if timeout(grace, running.child.wait()).await.is_ok() {
                running.stderr_task.abort();
                return Ok(());
            }
        }

        // Final escalation to SIGKILL so no orphaned child survives.
        let _ = running.child.kill().await;
        let _ = running.child.wait().await;
        running.stderr_task.abort();
        Ok(())
    }
}

/// Short-lived one-shot stdio JSON-RPC 2.0 plugin client for CLI commands and hooks.
///
/// Each invocation spawns the plugin, sends `initialize` (`mode: "one-shot"`, `options`) and the
/// target RPC request, closes `stdin`, reads the responses within `timeout_ms`, and ensures child
/// termination via `kill_on_drop(true)` and explicit reaping.
#[derive(Debug, Clone)]
pub struct OneShotPluginClient {
    config: PluginProcessConfig,
}

impl OneShotPluginClient {
    /// Creates a one-shot plugin client from the given process configuration.
    pub fn new(config: PluginProcessConfig) -> Self {
        Self { config }
    }

    /// Returns the plugin's configured alias.
    pub fn alias(&self) -> &str {
        &self.config.alias
    }

    /// Invokes a single RPC method in one-shot mode, discarding the `InitializeResult`.
    pub async fn call<P, R>(&self, method: &str, params: &P) -> Result<R, PluginError>
    where
        P: Serialize + Sync,
        R: DeserializeOwned,
    {
        let (_, result) = self.call_with_init(method, params).await?;
        Ok(result)
    }

    /// Invokes `initialize` (`mode: "one-shot"`) followed by `method`, returning both the
    /// plugin's [`InitializeResult`] and the typed RPC response.
    pub async fn call_with_init<P, R>(
        &self,
        method: &str,
        params: &P,
    ) -> Result<(InitializeResult, R), PluginError>
    where
        P: Serialize + Sync,
        R: DeserializeOwned,
    {
        let (mut child, mut stdin, mut stdout, stderr_task) = spawn_process(&self.config)?;
        let budget = Duration::from_millis(self.config.timeout_ms);

        let init_params = InitializeParams::new(
            self.config.host_version.clone(),
            ExecutionMode::OneShot,
            self.config.options.clone(),
        );
        let init_req =
            RpcRequest::from_params(1_u64, METHOD_INITIALIZE, &init_params).map_err(|err| {
                PluginError::Protocol {
                    alias: self.config.alias.clone(),
                    reason: format!("failed to serialize initialize request: {err}"),
                }
            })?;
        let call_req = RpcRequest::from_params(2_u64, method, params).map_err(|err| {
            PluginError::Protocol {
                alias: self.config.alias.clone(),
                reason: format!("failed to serialize `{method}` request: {err}"),
            }
        })?;

        let init_line = encode_ndjson_line(&init_req).map_err(|err| PluginError::Protocol {
            alias: self.config.alias.clone(),
            reason: format!("failed to encode initialize frame: {err}"),
        })?;
        let call_line = encode_ndjson_line(&call_req).map_err(|err| PluginError::Protocol {
            alias: self.config.alias.clone(),
            reason: format!("failed to encode `{method}` frame: {err}"),
        })?;

        let exchange = async {
            write_line(&self.config.alias, &mut stdin, &init_line).await?;
            write_line(&self.config.alias, &mut stdin, &call_line).await?;
            stdin.flush().await.map_err(|source| {
                classify_write_error(&self.config.alias, "flushing one-shot stdin", source)
            })?;
            // Close stdin immediately so the plugin knows no more requests will arrive.
            drop(stdin);

            let init_resp = read_and_validate_response(
                &self.config.alias,
                &mut stdout,
                &RequestId::Number(1),
                &mut child,
            )
            .await?;
            let init_result: InitializeResult =
                extract_typed_result(&self.config.alias, init_resp)?;
            init_result
                .validate_protocol_version(PROTOCOL_VERSION)
                .map_err(|err| PluginError::Protocol {
                    alias: self.config.alias.clone(),
                    reason: err.to_string(),
                })?;

            let call_resp = read_and_validate_response(
                &self.config.alias,
                &mut stdout,
                &RequestId::Number(2),
                &mut child,
            )
            .await?;
            let result: R = extract_typed_result(&self.config.alias, call_resp)?;

            Ok::<(InitializeResult, R), PluginError>((init_result, result))
        };

        let outcome = match timeout(budget, exchange).await {
            Ok(res) => res,
            Err(_) => Err(PluginError::Timeout {
                alias: self.config.alias.clone(),
                method: method.to_owned(),
                timeout_ms: self.config.timeout_ms,
            }),
        };

        // Ensure the short-lived child terminates and is reaped without leaving zombies.
        match &outcome {
            Ok(_) => {
                let reap_grace = Duration::from_millis(self.config.shutdown_timeout_ms.min(250));
                if timeout(reap_grace, child.wait()).await.is_err() {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                }
            }
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
            }
        }
        stderr_task.abort();
        outcome
    }
}

enum ExchangeOutcome<R> {
    Ok(R),
    /// Valid JSON-RPC error response; child framing is intact and does not need recycling.
    RpcFailure(PluginError),
    /// Timeout, crash, EOF, or corrupt framing; child must be killed and recycled.
    RecycleChild(PluginError),
}

fn next_state_after_failure(
    config: &PluginProcessConfig,
    previous_failures: u32,
    reason: String,
) -> LifecycleState {
    match config.restart_policy {
        RestartPolicy::OnFailure => {
            let consecutive_failures = previous_failures.saturating_add(1);
            let backoff_ms = compute_backoff_ms(
                config.initial_backoff_ms,
                config.max_backoff_ms,
                consecutive_failures,
            );
            LifecycleState::Idle {
                consecutive_failures,
                next_restart_at: Some(Instant::now() + Duration::from_millis(backoff_ms)),
            }
        }
        RestartPolicy::Never => LifecycleState::Stopped {
            reason: StopReason::RestartDisabled(reason),
        },
    }
}

fn spawn_process(
    config: &PluginProcessConfig,
) -> Result<(Child, ChildStdin, BufReader<ChildStdout>, JoinHandle<()>), PluginError> {
    let mut cmd = Command::new(&config.command);
    cmd.args(&config.args)
        .envs(&config.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd.spawn().map_err(|source| PluginError::SpawnFailed {
        alias: config.alias.clone(),
        command: config.command.clone(),
        source,
    })?;

    let stdin = child.stdin.take().ok_or_else(|| PluginError::Protocol {
        alias: config.alias.clone(),
        reason: "child process missing piped stdin".to_owned(),
    })?;
    let stdout = child.stdout.take().ok_or_else(|| PluginError::Protocol {
        alias: config.alias.clone(),
        reason: "child process missing piped stdout".to_owned(),
    })?;
    let stderr = child.stderr.take().ok_or_else(|| PluginError::Protocol {
        alias: config.alias.clone(),
        reason: "child process missing piped stderr".to_owned(),
    })?;

    let alias = config.alias.clone();
    let domain = config
        .domain
        .clone()
        .unwrap_or_else(|| "general".to_owned());
    let stderr_task = tokio::spawn(async move {
        let mut reader = BufReader::new(stderr);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let trimmed = line.trim_end_matches(['\r', '\n']);
                    if !trimmed.is_empty() {
                        tracing::warn!(
                            target: PLUGIN_STDERR_TARGET,
                            plugin = %alias,
                            domain = %domain,
                            "{trimmed}"
                        );
                    }
                }
            }
        }
    });

    Ok((child, stdin, BufReader::new(stdout), stderr_task))
}

async fn spawn_and_initialize(
    config: &PluginProcessConfig,
    mode: ExecutionMode,
) -> Result<RunningChild, PluginError> {
    let (child, stdin, stdout, stderr_task) = spawn_process(config)?;
    let mut running = RunningChild {
        child,
        stdin: Some(stdin),
        stdout,
        stderr_task,
        initialize_result: InitializeResult {
            protocol_version: PROTOCOL_VERSION,
            name: String::new(),
            version: String::new(),
            capabilities: Default::default(),
        },
        next_id: 1,
    };

    let init_params =
        InitializeParams::new(config.host_version.clone(), mode, config.options.clone());
    match exchange_request::<InitializeParams, InitializeResult>(
        config,
        &mut running,
        METHOD_INITIALIZE,
        &init_params,
    )
    .await
    {
        ExchangeOutcome::Ok(init_result) => {
            if let Err(err) = init_result.validate_protocol_version(PROTOCOL_VERSION) {
                reap_child(Box::new(running)).await;
                return Err(PluginError::Protocol {
                    alias: config.alias.clone(),
                    reason: err.to_string(),
                });
            }
            running.initialize_result = init_result;
            Ok(running)
        }
        ExchangeOutcome::RpcFailure(err) | ExchangeOutcome::RecycleChild(err) => {
            reap_child(Box::new(running)).await;
            Err(err)
        }
    }
}

async fn reap_child(mut running: Box<RunningChild>) {
    drop(running.stdin.take());
    let _ = running.child.kill().await;
    let _ = running.child.wait().await;
    running.stderr_task.abort();
}

async fn exchange_request<P, R>(
    config: &PluginProcessConfig,
    running: &mut RunningChild,
    method: &str,
    params: &P,
) -> ExchangeOutcome<R>
where
    P: Serialize + Sync,
    R: DeserializeOwned,
{
    exchange_request_with_timeout(
        config,
        running,
        method,
        params,
        Duration::from_millis(config.timeout_ms),
    )
    .await
}

async fn exchange_request_with_timeout<P, R>(
    config: &PluginProcessConfig,
    running: &mut RunningChild,
    method: &str,
    params: &P,
    budget: Duration,
) -> ExchangeOutcome<R>
where
    P: Serialize + Sync,
    R: DeserializeOwned,
{
    let id_num = running.next_id;
    running.next_id = running.next_id.saturating_add(1);
    let expected_id = RequestId::Number(id_num);

    let req = match RpcRequest::from_params(id_num, method, params) {
        Ok(req) => req,
        Err(err) => {
            return ExchangeOutcome::RpcFailure(PluginError::Protocol {
                alias: config.alias.clone(),
                reason: format!("failed to serialize `{method}` params: {err}"),
            });
        }
    };
    let line = match encode_ndjson_line(&req) {
        Ok(line) => line,
        Err(err) => {
            return ExchangeOutcome::RpcFailure(PluginError::Protocol {
                alias: config.alias.clone(),
                reason: format!("failed to encode `{method}` frame: {err}"),
            });
        }
    };

    let Some(stdin) = running.stdin.as_mut() else {
        return ExchangeOutcome::RecycleChild(PluginError::Crashed {
            alias: config.alias.clone(),
            reason: "child stdin is already closed".to_owned(),
        });
    };

    let io_future = async {
        write_line(&config.alias, stdin, &line).await?;
        stdin.flush().await.map_err(|source| {
            classify_write_error(&config.alias, "flushing request to stdin", source)
        })?;
        read_and_validate_response(
            &config.alias,
            &mut running.stdout,
            &expected_id,
            &mut running.child,
        )
        .await
    };

    let response = match timeout(budget, io_future).await {
        Ok(Ok(resp)) => resp,
        Ok(Err(err)) => return ExchangeOutcome::RecycleChild(err),
        Err(_) => {
            return ExchangeOutcome::RecycleChild(PluginError::Timeout {
                alias: config.alias.clone(),
                method: method.to_owned(),
                timeout_ms: u64::try_from(budget.as_millis()).unwrap_or(config.timeout_ms),
            });
        }
    };

    match extract_typed_result(&config.alias, response) {
        Ok(val) => ExchangeOutcome::Ok(val),
        Err(err) => ExchangeOutcome::RpcFailure(err),
    }
}

async fn write_line(alias: &str, stdin: &mut ChildStdin, line: &str) -> Result<(), PluginError> {
    stdin
        .write_all(line.as_bytes())
        .await
        .map_err(|source| classify_write_error(alias, "writing request to stdin", source))
}

fn classify_write_error(alias: &str, context: &str, source: std::io::Error) -> PluginError {
    if source.kind() == std::io::ErrorKind::BrokenPipe
        || source.kind() == std::io::ErrorKind::UnexpectedEof
    {
        PluginError::Crashed {
            alias: alias.to_owned(),
            reason: format!("{context}: {source}"),
        }
    } else {
        PluginError::Io {
            alias: alias.to_owned(),
            context: context.to_owned(),
            source,
        }
    }
}

async fn read_and_validate_response(
    alias: &str,
    stdout: &mut BufReader<ChildStdout>,
    expected_id: &RequestId,
    child: &mut Child,
) -> Result<RpcResponse, PluginError> {
    let mut buf = String::new();
    let bytes = stdout
        .read_line(&mut buf)
        .await
        .map_err(|source| PluginError::Io {
            alias: alias.to_owned(),
            context: "reading response from stdout".to_owned(),
            source,
        })?;

    if bytes == 0 {
        let status_note = match child.try_wait() {
            Ok(Some(status)) => format!("stdout EOF (exited with {status})"),
            Ok(None) | Err(_) => "stdout EOF".to_owned(),
        };
        return Err(PluginError::Crashed {
            alias: alias.to_owned(),
            reason: status_note,
        });
    }

    let response: RpcResponse = decode_ndjson_line(&buf).map_err(|err| PluginError::Protocol {
        alias: alias.to_owned(),
        reason: format!("invalid JSON-RPC frame on stdout: {err}"),
    })?;

    response.validate().map_err(|err| PluginError::Protocol {
        alias: alias.to_owned(),
        reason: err.to_string(),
    })?;

    if response.id.as_ref() != Some(expected_id) {
        return Err(PluginError::Protocol {
            alias: alias.to_owned(),
            reason: format!(
                "response id mismatch: expected {expected_id}, got {:?}",
                response.id
            ),
        });
    }

    Ok(response)
}

fn extract_typed_result<R: DeserializeOwned>(
    alias: &str,
    response: RpcResponse,
) -> Result<R, PluginError> {
    if let Some(rpc_err) = response.error {
        return Err(map_rpc_error(alias, rpc_err));
    }

    let Some(value) = response.result else {
        return Err(PluginError::Protocol {
            alias: alias.to_owned(),
            reason: "response missing result".to_owned(),
        });
    };

    serde_json::from_value(value).map_err(|err| PluginError::Protocol {
        alias: alias.to_owned(),
        reason: format!("failed to deserialize response result: {err}"),
    })
}

fn map_rpc_error(alias: &str, rpc_err: RpcError) -> PluginError {
    match WireError::from_rpc_error(&rpc_err) {
        Ok(Some(WireError::Domain { error })) => match DomainError::try_from(error) {
            Ok(domain_err) => PluginError::Domain(domain_err),
            Err(validation_err) => PluginError::Protocol {
                alias: alias.to_owned(),
                reason: format!("invalid domain error payload from plugin: {validation_err}"),
            },
        },
        Ok(Some(WireError::Storage(err))) => PluginError::Storage {
            alias: alias.to_owned(),
            retryable: err.retryable,
            message: err.message,
            code: err.code,
        },
        Ok(Some(WireError::Multiplexer(err))) => PluginError::Multiplexer {
            alias: alias.to_owned(),
            retryable: err.retryable,
            message: err.message,
            code: err.code,
        },
        Ok(Some(WireError::Plugin(err))) => PluginError::Plugin {
            alias: alias.to_owned(),
            retryable: err.retryable,
            message: err.message,
            code: err.code,
        },
        Ok(None) | Err(_) => PluginError::Rpc {
            alias: alias.to_owned(),
            error: rpc_err,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exponential_backoff_doubles_and_caps() {
        assert_eq!(compute_backoff_ms(100, 5_000, 1), 100);
        assert_eq!(compute_backoff_ms(100, 5_000, 2), 200);
        assert_eq!(compute_backoff_ms(100, 5_000, 3), 400);
        assert_eq!(compute_backoff_ms(100, 5_000, 4), 800);
        assert_eq!(compute_backoff_ms(100, 5_000, 5), 1_600);
        assert_eq!(compute_backoff_ms(100, 5_000, 6), 3_200);
        assert_eq!(compute_backoff_ms(100, 5_000, 7), 5_000);
        assert_eq!(compute_backoff_ms(100, 5_000, 99), 5_000);
        assert_eq!(compute_backoff_ms(0, 5_000, 1), 0);
        assert_eq!(compute_backoff_ms(100, 0, 1), 0);
    }

    #[test]
    fn plugin_error_retryability_matches_semantics() {
        assert!(
            PluginError::Timeout {
                alias: "p".to_owned(),
                method: "m".to_owned(),
                timeout_ms: 100,
            }
            .is_retryable()
        );
        assert!(
            PluginError::Crashed {
                alias: "p".to_owned(),
                reason: "eof".to_owned(),
            }
            .is_retryable()
        );
        assert!(
            PluginError::Storage {
                alias: "p".to_owned(),
                retryable: true,
                message: "busy".to_owned(),
                code: None,
            }
            .is_retryable()
        );
        assert!(
            !PluginError::Storage {
                alias: "p".to_owned(),
                retryable: false,
                message: "corrupt".to_owned(),
                code: None,
            }
            .is_retryable()
        );
        assert!(!PluginError::Domain(DomainError::EmptyWorkspace).is_retryable());
        assert!(
            !PluginError::Protocol {
                alias: "p".to_owned(),
                reason: "bad json".to_owned(),
            }
            .is_retryable()
        );
    }
}
