//! Opt-in Antigravity App (desktop) sidecar push bridge (`agentelegraph push-bridge`).
//!
//! Subscribes to inbound broker messages for registered `antigravity` sessions carrying a
//! recorded `conversation_id` (from the local Antigravity state cache) and delivers them via
//! Antigravity App's documented `agentapi send-message <conversation_id> <message>` executable.
//!
//! Strictly refuses to invoke undocumented `ConversationService` RPCs; if `agentapi` is absent
//! on `PATH` (for example under `agy` CLI or IDE extensions), exits cleanly with status 0 so
//! sidecar supervisors do not enter retry storms.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{ExitCode, Stdio};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use agentelegraph::client::mcp::McpHttpClient;
use agentelegraph::client::{BrokerClient, DEFAULT_CLIENT_TIMEOUT};
use agentelegraph::config::{FlagOverrides, load_from_environment};
use agentelegraph::core::{
    DisplayFormat, Query, QueryResponse, RecipientStatus, RegisterMode, SessionId, SessionQueryRow,
};
use agentelegraph::hooks::antigravity::{
    AntigravityConversationState, AntigravityHostRuntime, antigravity_app_data_dir_from_env,
    default_state_dir, detect_antigravity_host_runtime_from_env,
};
use agentelegraph::util::xdg::non_empty_trimmed;

/// Executable name injected on `PATH` by Antigravity App's sidecar runtime.
pub const AGENTAPI_EXECUTABLE: &str = "agentapi";

/// Default polling interval between broker inbox checks in milliseconds.
pub const DEFAULT_POLL_INTERVAL_MS: u64 = 1_000;

/// Default bounded timeout for each `agentapi send-message` invocation in milliseconds.
pub const DEFAULT_AGENTAPI_TIMEOUT_MS: u64 = 10_000;

/// Upper bound on exponential backoff delay during broker or `agentapi` failures.
pub const MAX_BACKOFF_DELAY: Duration = Duration::from_secs(30);

/// Supported target harness adapters for `agentelegraph push-bridge`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushBridgeHarness {
    AntigravityApp,
}

/// Configuration for running `agentelegraph push-bridge`.
#[derive(Debug, Clone)]
pub struct PushBridgeConfig {
    pub harness: PushBridgeHarness,
    pub base_url: String,
    pub mcp_url: String,
    pub state_dir: Option<PathBuf>,
    pub bridge_host_runtime: Option<AntigravityHostRuntime>,
    pub bridge_app_data_dir: Option<String>,
    pub display: DisplayFormat,
    pub poll_interval: Duration,
    pub agentapi_timeout: Duration,
    pub once: bool,
}

/// Typed errors returned when invoking `agentapi send-message`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AgentApiError {
    #[error("failed to spawn {executable}: {message}")]
    SpawnFailed { executable: String, message: String },
    #[error("{executable} send-message timed out after {timeout_ms}ms")]
    TimedOut { executable: String, timeout_ms: u64 },
    #[error("{executable} send-message exited with status {code:?}: {stderr}")]
    NonZeroExit {
        executable: String,
        code: Option<i32>,
        stderr: String,
    },
}

/// Injectable command-runner seam for `agentapi` discovery, ownership verification,
/// and `send-message` invocation.
pub trait AgentApiRunner: Send + Sync {
    /// Resolves the `agentapi` executable path from `PATH`, or returns `None` when absent.
    fn resolve_executable(&self) -> Option<PathBuf>;

    /// Verifies non-destructively (via `agentapi get-conversation-metadata <conversation_id>`)
    /// whether this Antigravity App host owns `conversation_id` before draining broker unread
    /// messages.
    ///
    /// Returns `Ok(true)` when confirmed owned by this App host, `Ok(false)` when unknown or
    /// owned by a CLI runtime, and `Err(...)` on transient execution/transport errors.
    fn verify_conversation<'a>(
        &'a self,
        executable: &'a Path,
        conversation_id: &'a str,
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<bool, AgentApiError>> + Send + 'a>>;

    /// Invokes `<executable> send-message <conversation_id> <message>` with a bounded timeout.
    fn send_message<'a>(
        &'a self,
        executable: &'a Path,
        conversation_id: &'a str,
        message: &'a str,
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentApiError>> + Send + 'a>>;
}

fn is_not_found_error_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("not_found")
        || lower.contains("notfound")
        || lower.contains("trajectory not found")
}

/// Classifies `agentapi get-conversation-metadata <conversation_id>` output into
/// `Ok(true)` (owned by this Antigravity App host), `Ok(false)` (not owned or CLI
/// conversation), or `Err(reason)` (transient RPC/transport failure).
pub fn parse_agentapi_conversation_ownership(
    exit_success: bool,
    stdout: &str,
    stderr: &str,
) -> Result<bool, String> {
    if let Ok(parsed) = serde_json::from_str::<Value>(stdout) {
        if let Some(error_msg) = parsed
            .get("error")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|msg| !msg.is_empty())
        {
            if is_not_found_error_text(error_msg) {
                return Ok(false);
            }
            return Err(error_msg.to_owned());
        }
        if exit_success {
            let Some(conv_meta) = parsed
                .get("response")
                .and_then(|resp| resp.get("conversationMetadata"))
                .filter(|meta| !meta.is_null())
            else {
                return Ok(false);
            };
            let is_cli_project = conv_meta
                .get("metadata")
                .and_then(|meta| meta.get("projectId"))
                .and_then(Value::as_str)
                .is_some_and(|project_id| project_id == "default-cli-project");
            return Ok(!is_cli_project);
        }
    }

    if exit_success {
        return Ok(false);
    }

    if is_not_found_error_text(stdout) || is_not_found_error_text(stderr) {
        return Ok(false);
    }

    let detail = if !stderr.trim().is_empty() {
        stderr.trim()
    } else {
        stdout.trim()
    };
    Err(detail.to_owned())
}

/// Production [`AgentApiRunner`] resolving `agentapi` from `PATH` and executing it directly.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemAgentApiRunner;

impl AgentApiRunner for SystemAgentApiRunner {
    fn resolve_executable(&self) -> Option<PathBuf> {
        let path_env = std::env::var_os("PATH")?;
        find_executable_in_path(AGENTAPI_EXECUTABLE, &path_env)
    }

    fn verify_conversation<'a>(
        &'a self,
        executable: &'a Path,
        conversation_id: &'a str,
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<bool, AgentApiError>> + Send + 'a>> {
        let executable = executable.to_path_buf();
        let conversation_id = conversation_id.to_owned();
        Box::pin(async move {
            let exe_display = executable.display().to_string();
            let child = Command::new(&executable)
                .args(["get-conversation-metadata", &conversation_id])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .map_err(|err| AgentApiError::SpawnFailed {
                    executable: exe_display.clone(),
                    message: err.to_string(),
                })?;

            let output = match tokio::time::timeout(timeout, child.wait_with_output()).await {
                Ok(Ok(output)) => output,
                Ok(Err(err)) => {
                    return Err(AgentApiError::SpawnFailed {
                        executable: exe_display,
                        message: err.to_string(),
                    });
                }
                Err(_) => {
                    return Err(AgentApiError::TimedOut {
                        executable: exe_display,
                        timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                    });
                }
            };

            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            parse_agentapi_conversation_ownership(output.status.success(), &stdout, &stderr)
                .map_err(|detail| AgentApiError::NonZeroExit {
                    executable: exe_display,
                    code: output.status.code(),
                    stderr: detail,
                })
        })
    }

    fn send_message<'a>(
        &'a self,
        executable: &'a Path,
        conversation_id: &'a str,
        message: &'a str,
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentApiError>> + Send + 'a>> {
        let executable = executable.to_path_buf();
        let conversation_id = conversation_id.to_owned();
        let message = message.to_owned();
        Box::pin(async move {
            let exe_display = executable.display().to_string();
            let child = Command::new(&executable)
                .args(["send-message", &conversation_id, &message])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .map_err(|err| AgentApiError::SpawnFailed {
                    executable: exe_display.clone(),
                    message: err.to_string(),
                })?;

            let output = match tokio::time::timeout(timeout, child.wait_with_output()).await {
                Ok(Ok(output)) => output,
                Ok(Err(err)) => {
                    return Err(AgentApiError::SpawnFailed {
                        executable: exe_display,
                        message: err.to_string(),
                    });
                }
                Err(_) => {
                    return Err(AgentApiError::TimedOut {
                        executable: exe_display,
                        timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                    });
                }
            };

            if output.status.success() {
                Ok(())
            } else {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                Err(AgentApiError::NonZeroExit {
                    executable: exe_display,
                    code: output.status.code(),
                    stderr,
                })
            }
        })
    }
}

/// Searches `path_env` for an executable file named `binary_name`.
pub fn find_executable_in_path(binary_name: &str, path_env: &std::ffi::OsStr) -> Option<PathBuf> {
    for dir in std::env::split_paths(path_env) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(binary_name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Cached local mapping linking a registered `antigravity` broker session to its
/// Antigravity `conversation_id`, authentication `session_secret`, and host provenance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationTarget {
    pub conversation_id: String,
    pub session_secret: String,
    pub host_runtime: Option<AntigravityHostRuntime>,
    pub app_data_dir: Option<String>,
    pub updated_at_ms: i64,
}

/// Active broker session paired with its local Antigravity `conversation_id` credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeTarget {
    pub session_id: SessionId,
    pub conversation_id: String,
    pub session_secret: String,
    pub updated_at_ms: i64,
}

/// Pure exponential backoff state with bounded ceiling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackoffState {
    base_delay: Duration,
    max_delay: Duration,
    current_delay: Duration,
    consecutive_failures: u32,
}

impl BackoffState {
    #[must_use]
    pub fn new(base_delay: Duration, max_delay: Duration) -> Self {
        let clamped_max = max_delay.max(base_delay);
        Self {
            base_delay,
            max_delay: clamped_max,
            current_delay: base_delay,
            consecutive_failures: 0,
        }
    }

    /// Resets the backoff delay to `base_delay` after a healthy cycle.
    pub const fn record_success(&mut self) {
        self.current_delay = self.base_delay;
        self.consecutive_failures = 0;
    }

    /// Advances the backoff delay exponentially (capped at `max_delay`) and returns the delay to wait.
    pub fn record_failure(&mut self) -> Duration {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        let delay = self.current_delay;
        self.current_delay = self.current_delay.saturating_mul(2).min(self.max_delay);
        delay
    }

    /// Returns the delay to wait after a cycle based on whether any failure occurred.
    pub fn next_delay(&mut self, had_failure: bool) -> Duration {
        if had_failure {
            self.record_failure()
        } else {
            self.record_success();
            self.base_delay
        }
    }

    #[cfg(test)]
    #[must_use]
    pub const fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }
}

/// Scans `state_dir/*.json` for valid [`AntigravityConversationState`] entries carrying
/// `conversation_id`, `session_id`, and `session_secret`, keeping the most recently updated
/// entry per `SessionId`.
#[must_use]
pub fn load_antigravity_session_mappings(
    state_dir: &Path,
) -> BTreeMap<SessionId, ConversationTarget> {
    let mut mappings: BTreeMap<SessionId, ConversationTarget> = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(state_dir) else {
        return mappings;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() || path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Ok(contents) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(state) = serde_json::from_str::<AntigravityConversationState>(&contents) else {
            continue;
        };
        let Some(session_id) = state.session_id else {
            continue;
        };
        let Some(secret) = state.session_secret else {
            continue;
        };

        let should_replace = mappings
            .get(&session_id)
            .is_none_or(|existing| state.updated_at_ms >= existing.updated_at_ms);
        if should_replace {
            mappings.insert(
                session_id,
                ConversationTarget {
                    conversation_id: state.conversation_id.as_str().to_owned(),
                    session_secret: secret.as_str().to_owned(),
                    host_runtime: state.host_runtime,
                    app_data_dir: state.app_data_dir,
                    updated_at_ms: state.updated_at_ms,
                },
            );
        }
    }

    mappings
}

/// Matches active `antigravity` `listen`-mode broker sessions with unread messages
/// against local `conversation_id` mappings eligible for an Antigravity App push bridge.
///
/// Excludes `on-demand`/`send-only` sessions, sessions with an active parked
/// `wait` listener (`RecipientStatus::Listening`), sessions tagged as
/// `cli`/`ide` host runtimes, and sessions whose recorded `app_data_dir` differs
/// from `bridge_app_data_dir`.
#[must_use]
pub fn match_antigravity_targets(
    sessions: &[SessionQueryRow],
    mappings: &BTreeMap<SessionId, ConversationTarget>,
    bridge_app_data_dir: Option<&str>,
) -> Vec<BridgeTarget> {
    let clean_bridge_dir = non_empty_trimmed(bridge_app_data_dir);
    sessions
        .iter()
        .filter(|session| {
            session.vendor.as_label() == "antigravity"
                && session.unread_count > 0
                && session.mode == RegisterMode::Listen
                && session.status != RecipientStatus::Listening
        })
        .filter_map(|session| {
            let target = mappings.get(&session.session_id)?;
            if matches!(
                target.host_runtime,
                Some(AntigravityHostRuntime::Cli | AntigravityHostRuntime::Ide)
            ) {
                return None;
            }
            if let (Some(bridge_dir), Some(mapped_dir)) = (
                clean_bridge_dir,
                non_empty_trimmed(target.app_data_dir.as_deref()),
            ) && bridge_dir != mapped_dir
            {
                return None;
            }
            Some(BridgeTarget {
                session_id: session.session_id.clone(),
                conversation_id: target.conversation_id.clone(),
                session_secret: target.session_secret.clone(),
                updated_at_ms: target.updated_at_ms,
            })
        })
        .collect()
}

/// Formats a `wait` JSON tool response into a plain text payload suitable for
/// `agentapi send-message <conversation_id> <payload>`.
///
/// Prefers the broker's `rendered` text when non-empty; otherwise formats each item in
/// `messages` using `display` so the bridge stays compatible with zero-echo responses.
#[must_use]
pub fn format_bridge_payload(wait_result: &Value, display: &DisplayFormat) -> Option<String> {
    if let Some(rendered) = wait_result
        .get("rendered")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(rendered.to_owned());
    }

    let messages = wait_result.get("messages").and_then(Value::as_array)?;
    if messages.is_empty() {
        return None;
    }

    let mut cards = Vec::with_capacity(messages.len());
    for item in messages {
        let from = item
            .get("from_session")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let id = item
            .get("id")
            .and_then(Value::as_i64)
            .map_or_else(|| "?".to_owned(), |n| n.to_string());
        let thread = item
            .get("thread_id")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty());
        let body = item.get("body").and_then(Value::as_str).unwrap_or_default();

        let mut header_parts = vec![format!(
            "{}{}{from}",
            display.session_emoji, display.field_connector
        )];
        if let Some(thread_id) = thread {
            let formatted_thread = if display.quote_thread {
                format!("\"{thread_id}\"")
            } else {
                thread_id.to_owned()
            };
            header_parts.push(format!(
                "{}{}{formatted_thread}",
                display.thread_emoji, display.field_connector
            ));
        }
        header_parts.push(format!(
            "{}{}{id}",
            display.sequence_emoji, display.field_connector
        ));
        let header = format!(
            "{} {}",
            display.inbound_prefix,
            header_parts.join(&display.group_separator)
        );
        if body.is_empty() {
            cards.push(header);
        } else {
            cards.push(format!("{header}\n{body}"));
        }
    }

    if cards.is_empty() {
        None
    } else {
        Some(cards.join("\n\n"))
    }
}

/// Summary of a single push-bridge discovery and delivery cycle.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CycleReport {
    pub delivered: usize,
    pub failed: usize,
}

/// Entrypoint for `agentelegraph push-bridge`.
pub async fn run(
    harness: PushBridgeHarness,
    config_path: Option<&Path>,
    flags: &FlagOverrides,
    state_dir: Option<PathBuf>,
    poll_interval_ms: u64,
    agentapi_timeout_ms: u64,
    once: bool,
) -> ExitCode {
    let effective = match load_from_environment(config_path, flags) {
        Ok(effective) => effective,
        Err(err) => {
            eprintln!("config error: {err}");
            return ExitCode::FAILURE;
        }
    };
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                tracing_subscriber::EnvFilter::new(effective.config.logging.level.as_str())
            }),
        )
        .try_init();
    let bind_addr = match effective.config.bind_addr() {
        Ok(addr) => addr,
        Err(err) => {
            eprintln!("config error: {err}");
            return ExitCode::FAILURE;
        }
    };

    let base_url = format!("http://{bind_addr}");
    let mcp_url = format!("{base_url}{}", effective.config.server.mcp_path);
    let cfg = PushBridgeConfig {
        harness,
        base_url,
        mcp_url,
        state_dir: state_dir.or_else(default_state_dir),
        bridge_host_runtime: detect_antigravity_host_runtime_from_env(None),
        bridge_app_data_dir: antigravity_app_data_dir_from_env(),
        display: effective.config.display,
        poll_interval: Duration::from_millis(poll_interval_ms),
        agentapi_timeout: Duration::from_millis(agentapi_timeout_ms),
        once,
    };

    let shutdown = CancellationToken::new();
    let signal_token = shutdown.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            signal_token.cancel();
        }
    });

    run_bridge_with_runner(&cfg, &SystemAgentApiRunner, shutdown).await
}

/// Runs the push-bridge loop with an injectable [`AgentApiRunner`] and [`CancellationToken`].
pub async fn run_bridge_with_runner<R: AgentApiRunner>(
    cfg: &PushBridgeConfig,
    runner: &R,
    shutdown: CancellationToken,
) -> ExitCode {
    if cfg.harness == PushBridgeHarness::AntigravityApp
        && matches!(
            cfg.bridge_host_runtime,
            Some(AntigravityHostRuntime::Cli | AntigravityHostRuntime::Ide)
        )
    {
        eprintln!(
            "agentelegraph push-bridge ({:?}): detected non-App Antigravity runtime ({:?}); \
             exiting cleanly so CLI/IDE parked `wait` listeners are never drained",
            cfg.harness, cfg.bridge_host_runtime
        );
        return ExitCode::SUCCESS;
    }

    let Some(executable) = runner.resolve_executable() else {
        eprintln!(
            "agentelegraph push-bridge ({:?}): `{AGENTAPI_EXECUTABLE}` executable not found on PATH; \
             exiting cleanly (Antigravity App sidecars inject `{AGENTAPI_EXECUTABLE}` automatically, \
             whereas `agy` CLI uses parked `wait`)",
            cfg.harness
        );
        return ExitCode::SUCCESS;
    };

    let broker_client = match BrokerClient::from_base_url(&cfg.base_url, DEFAULT_CLIENT_TIMEOUT) {
        Ok(client) => client,
        Err(err) => {
            eprintln!("agentelegraph push-bridge: invalid broker client config: {err}");
            return ExitCode::FAILURE;
        }
    };

    let mut mcp_clients: BTreeMap<SessionId, McpHttpClient> = BTreeMap::new();
    let mut ownership_cache: BTreeMap<(String, i64), bool> = BTreeMap::new();
    let mut backoff = BackoffState::new(cfg.poll_interval, MAX_BACKOFF_DELAY);

    loop {
        if shutdown.is_cancelled() {
            return ExitCode::SUCCESS;
        }

        let report = run_single_cycle(
            cfg,
            &broker_client,
            &mut mcp_clients,
            &mut ownership_cache,
            runner,
            &executable,
        )
        .await;

        if cfg.once {
            return if report.failed == 0 {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            };
        }

        let sleep_for = backoff.next_delay(report.failed > 0);
        tokio::select! {
            biased;
            () = shutdown.cancelled() => return ExitCode::SUCCESS,
            () = tokio::time::sleep(sleep_for) => {}
        }
    }
}

/// Runs one broker poll + ownership check + unread drain + `agentapi send-message` delivery cycle.
pub async fn run_single_cycle<R: AgentApiRunner>(
    cfg: &PushBridgeConfig,
    broker_client: &BrokerClient,
    mcp_clients: &mut BTreeMap<SessionId, McpHttpClient>,
    ownership_cache: &mut BTreeMap<(String, i64), bool>,
    runner: &R,
    executable: &Path,
) -> CycleReport {
    let mut report = CycleReport::default();

    let sessions_resp = match broker_client.query(&Query::default()).await {
        Ok(resp) if resp.is_success() => match resp.body {
            Ok(envelope) => match envelope.data {
                QueryResponse::Sessions(sessions) => sessions,
                QueryResponse::Messages(_)
                | QueryResponse::Threads(_)
                | QueryResponse::Summary(_) => Vec::new(),
            },
            Err(api_err) => {
                tracing::warn!(
                    status_code = resp.status_code,
                    error = %api_err.error,
                    "push-bridge: broker POST /query returned error body"
                );
                report.failed += 1;
                return report;
            }
        },
        Ok(resp) => {
            tracing::warn!(
                status_code = resp.status_code,
                "push-bridge: broker POST /query returned non-success status"
            );
            report.failed += 1;
            return report;
        }
        Err(err) => {
            tracing::warn!(
                error = %err,
                "push-bridge: failed to poll broker POST /query"
            );
            report.failed += 1;
            return report;
        }
    };

    let Some(state_dir) = cfg.state_dir.as_deref() else {
        return report;
    };
    let mappings = load_antigravity_session_mappings(state_dir);
    let targets = match_antigravity_targets(
        &sessions_resp,
        &mappings,
        cfg.bridge_app_data_dir.as_deref(),
    );

    for target in targets {
        let cache_key = (target.conversation_id.clone(), target.updated_at_ms);
        let owned = match ownership_cache.get(&cache_key).copied() {
            Some(cached) => cached,
            None => match runner
                .verify_conversation(executable, &target.conversation_id, cfg.agentapi_timeout)
                .await
            {
                Ok(is_owned) => {
                    ownership_cache.insert(cache_key, is_owned);
                    is_owned
                }
                Err(err) => {
                    tracing::warn!(
                        session_id = %target.session_id,
                        conversation_id = %target.conversation_id,
                        error = %err,
                        "push-bridge: failed to verify conversation ownership via agentapi; skipping drain"
                    );
                    report.failed += 1;
                    continue;
                }
            },
        };
        if !owned {
            tracing::debug!(
                session_id = %target.session_id,
                conversation_id = %target.conversation_id,
                "push-bridge: conversation is not owned by this Antigravity App host; skipping drain"
            );
            continue;
        }

        let client =
            match get_or_connect_mcp_client(mcp_clients, &target.session_id, &cfg.mcp_url).await {
                Ok(client) => client,
                Err(err) => {
                    tracing::warn!(
                        session_id = %target.session_id,
                        conversation_id = %target.conversation_id,
                        error = %err,
                        "push-bridge: failed to connect MCP client for session"
                    );
                    report.failed += 1;
                    continue;
                }
            };

        let wait_result = match client
            .call_tool(
                "wait",
                json!({
                    "session_id": target.session_id.as_str(),
                    "session_secret": target.session_secret,
                    "timeout_seconds": 0,
                }),
            )
            .await
        {
            Ok(result) => result,
            Err(err) => {
                tracing::warn!(
                    session_id = %target.session_id,
                    conversation_id = %target.conversation_id,
                    error = %err,
                    "push-bridge: failed to drain unread messages via wait"
                );
                mcp_clients.remove(&target.session_id);
                report.failed += 1;
                continue;
            }
        };

        let Some(payload) = format_bridge_payload(&wait_result, &cfg.display) else {
            continue;
        };

        match runner
            .send_message(
                executable,
                &target.conversation_id,
                &payload,
                cfg.agentapi_timeout,
            )
            .await
        {
            Ok(()) => {
                tracing::info!(
                    session_id = %target.session_id,
                    conversation_id = %target.conversation_id,
                    "push-bridge: delivered inbound message via agentapi"
                );
                report.delivered += 1;
            }
            Err(err) => {
                tracing::error!(
                    session_id = %target.session_id,
                    conversation_id = %target.conversation_id,
                    error = %err,
                    "push-bridge: agentapi send-message failed"
                );
                report.failed += 1;
            }
        }
    }

    report
}

async fn get_or_connect_mcp_client<'a>(
    clients: &'a mut BTreeMap<SessionId, McpHttpClient>,
    session_id: &SessionId,
    mcp_url: &str,
) -> Result<&'a mut McpHttpClient, agentelegraph::client::mcp::McpClientError> {
    if !clients.contains_key(session_id) {
        let (client, _) = McpHttpClient::connect_with_timeout(
            mcp_url,
            "agentelegraph-push-bridge",
            DEFAULT_CLIENT_TIMEOUT,
        )
        .await?;
        clients.insert(session_id.clone(), client);
    }
    clients.get_mut(session_id).ok_or_else(|| {
        agentelegraph::client::mcp::McpClientError::Transport {
            url: mcp_url.to_owned(),
            message: format!("missing cached MCP client for session \"{session_id}\""),
        }
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tokio::net::TcpListener;

    use agentelegraph::broker::BrokerService;
    use agentelegraph::config::{FlagOverrides, load_config};
    use agentelegraph::hooks::antigravity::record_registration_credentials;
    use agentelegraph::protocol::mcp::{RegisterParams, SendMessageParams};
    use agentelegraph::server::build_router;
    use agentelegraph::storage::sqlite::SqliteStore;

    use super::*;

    #[derive(Clone)]
    struct MockAgentApiRunner {
        executable: Option<PathBuf>,
        calls: Arc<Mutex<Vec<(String, String)>>>,
        verify_calls: Arc<Mutex<Vec<String>>>,
        unowned_conversations: Arc<Mutex<std::collections::BTreeSet<String>>>,
        fail_next: Arc<Mutex<bool>>,
    }

    impl MockAgentApiRunner {
        fn missing() -> Self {
            Self {
                executable: None,
                calls: Arc::new(Mutex::new(Vec::new())),
                verify_calls: Arc::new(Mutex::new(Vec::new())),
                unowned_conversations: Arc::new(Mutex::new(std::collections::BTreeSet::new())),
                fail_next: Arc::new(Mutex::new(false)),
            }
        }

        fn available() -> Self {
            Self {
                executable: Some(PathBuf::from("/mock/bin/agentapi")),
                calls: Arc::new(Mutex::new(Vec::new())),
                verify_calls: Arc::new(Mutex::new(Vec::new())),
                unowned_conversations: Arc::new(Mutex::new(std::collections::BTreeSet::new())),
                fail_next: Arc::new(Mutex::new(false)),
            }
        }

        fn mark_unowned(&self, conversation_id: &str) {
            self.unowned_conversations
                .lock()
                .unwrap()
                .insert(conversation_id.to_owned());
        }

        fn recorded_calls(&self) -> Vec<(String, String)> {
            self.calls.lock().unwrap().clone()
        }

        fn recorded_verify_calls(&self) -> Vec<String> {
            self.verify_calls.lock().unwrap().clone()
        }
    }

    impl AgentApiRunner for MockAgentApiRunner {
        fn resolve_executable(&self) -> Option<PathBuf> {
            self.executable.clone()
        }

        fn verify_conversation<'a>(
            &'a self,
            _executable: &'a Path,
            conversation_id: &'a str,
            _timeout: Duration,
        ) -> Pin<Box<dyn Future<Output = Result<bool, AgentApiError>> + Send + 'a>> {
            let verify_calls = self.verify_calls.clone();
            let unowned = self.unowned_conversations.clone();
            let conv = conversation_id.to_owned();
            Box::pin(async move {
                verify_calls.lock().unwrap().push(conv.clone());
                Ok(!unowned.lock().unwrap().contains(&conv))
            })
        }

        fn send_message<'a>(
            &'a self,
            executable: &'a Path,
            conversation_id: &'a str,
            message: &'a str,
            _timeout: Duration,
        ) -> Pin<Box<dyn Future<Output = Result<(), AgentApiError>> + Send + 'a>> {
            let calls = self.calls.clone();
            let fail_next = self.fail_next.clone();
            let exe = executable.display().to_string();
            let conv = conversation_id.to_owned();
            let msg = message.to_owned();
            Box::pin(async move {
                let mut fail = fail_next.lock().unwrap();
                if *fail {
                    *fail = false;
                    return Err(AgentApiError::NonZeroExit {
                        executable: exe,
                        code: Some(1),
                        stderr: "simulated agentapi failure".to_owned(),
                    });
                }
                calls.lock().unwrap().push((conv, msg));
                Ok(())
            })
        }
    }

    fn default_display_format() -> DisplayFormat {
        agentelegraph::config::load_shipped_defaults()
            .unwrap()
            .config
            .display
    }

    #[test]
    fn backoff_state_doubles_up_to_cap_and_resets_on_success() {
        let mut backoff = BackoffState::new(Duration::from_millis(100), Duration::from_millis(350));
        assert_eq!(backoff.next_delay(false), Duration::from_millis(100));
        assert_eq!(backoff.consecutive_failures(), 0);

        assert_eq!(backoff.next_delay(true), Duration::from_millis(100));
        assert_eq!(backoff.consecutive_failures(), 1);
        assert_eq!(backoff.next_delay(true), Duration::from_millis(200));
        assert_eq!(backoff.consecutive_failures(), 2);
        assert_eq!(backoff.next_delay(true), Duration::from_millis(350));
        assert_eq!(backoff.next_delay(true), Duration::from_millis(350));

        assert_eq!(backoff.next_delay(false), Duration::from_millis(100));
        assert_eq!(backoff.consecutive_failures(), 0);
    }

    #[test]
    fn load_antigravity_session_mappings_picks_latest_complete_entry() {
        let dir = tempfile::tempdir().unwrap();
        // Subdirectory should be ignored cleanly.
        std::fs::create_dir_all(dir.path().join("surfaces")).unwrap();
        // Incomplete entry without session_secret should be ignored.
        agentelegraph::util::fs::write_atomic(
            &dir.path().join("conv-incomplete.json"),
            br#"{"conversation_id":"conv-incomplete","session_id":"agy-main","updated_at_ms":500}"#,
        )
        .unwrap();
        record_registration_credentials(dir.path(), "conv-old", "agy-main", "secret-old", 100)
            .unwrap();
        record_registration_credentials(dir.path(), "conv-new", "agy-main", "secret-new", 200)
            .unwrap();

        let mappings = load_antigravity_session_mappings(dir.path());
        assert_eq!(mappings.len(), 1);
        let entry = &mappings[&SessionId::parse("agy-main").unwrap()];
        assert_eq!(entry.conversation_id, "conv-new");
        assert_eq!(entry.session_secret, "secret-new");
    }

    #[test]
    fn format_bridge_payload_supports_rendered_and_zero_echo_messages() {
        let display = default_display_format();
        let with_rendered = json!({
            "messages": [{"id": 1, "from_session": "claude-1"}],
            "rendered": "📩 ❮❮❮ 🤖·claude-1  🔖·1\nHello from rendered"
        });
        assert_eq!(
            format_bridge_payload(&with_rendered, &display).as_deref(),
            Some("📩 ❮❮❮ 🤖·claude-1  🔖·1\nHello from rendered")
        );

        let zero_echo = json!({
            "messages": [{
                "id": 42,
                "from_session": "claude-1",
                "thread_id": "sync",
                "body": "Hello without rendered"
            }],
            "rendered": null
        });
        assert_eq!(
            format_bridge_payload(&zero_echo, &display).as_deref(),
            Some("📩 ❮❮❮ 🤖·claude-1  🧵·\"sync\"  🔖·42\nHello without rendered")
        );

        let empty = json!({ "messages": [], "rendered": null });
        assert_eq!(format_bridge_payload(&empty, &display), None);
    }

    #[tokio::test]
    async fn missing_agentapi_exits_cleanly_without_retry_storms() {
        let runner = MockAgentApiRunner::missing();
        let cfg = PushBridgeConfig {
            harness: PushBridgeHarness::AntigravityApp,
            base_url: "http://127.0.0.1:1".to_owned(),
            mcp_url: "http://127.0.0.1:1/mcp".to_owned(),
            state_dir: None,
            bridge_host_runtime: Some(AntigravityHostRuntime::App),
            bridge_app_data_dir: None,
            display: default_display_format(),
            poll_interval: Duration::from_millis(50),
            agentapi_timeout: Duration::from_secs(2),
            once: false,
        };

        let code = run_bridge_with_runner(&cfg, &runner, CancellationToken::new()).await;
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(runner.recorded_calls().is_empty());
    }

    #[tokio::test]
    async fn push_bridge_delivers_unread_messages_via_mock_agentapi_runner() {
        let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
            .unwrap()
            .config;
        let broker = BrokerService::new(
            Box::new(SqliteStore::open_in_memory().unwrap()),
            config.sessions.clone(),
            config.display.clone(),
        );

        let agy_reg = broker
            .register(
                RegisterParams {
                    session_id: Some("agy-desktop".to_owned()),
                    vendor: "antigravity".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: Some("desktop app".to_owned()),
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: None,
                    include_recent_messages: None,
                    ..RegisterParams::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        let claude_reg = broker
            .register(
                RegisterParams {
                    session_id: Some("claude-peer".to_owned()),
                    vendor: "claude-code".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: None,
                    include_recent_messages: None,
                    ..RegisterParams::default()
                },
                None,
                None,
            )
            .await
            .unwrap()
            .data;
        broker
            .send_message(
                SendMessageParams {
                    from_session: Some("claude-peer".to_owned()),
                    to_session: Some("agy-desktop".to_owned()),
                    body: "Please check build output".to_owned(),
                    thread_id: Some("ci-1".to_owned()),
                    session_secret: Some(claude_reg.session_secret),
                    ..SendMessageParams::default()
                },
                None,
            )
            .await
            .unwrap();

        let state_dir = tempfile::tempdir().unwrap();
        record_registration_credentials(
            state_dir.path(),
            "conv-abc-123",
            "agy-desktop",
            &agy_reg.data.session_secret,
            1_000,
        )
        .unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(broker, &config);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let runner = MockAgentApiRunner::available();
        let cfg = PushBridgeConfig {
            harness: PushBridgeHarness::AntigravityApp,
            base_url: format!("http://{addr}"),
            mcp_url: format!("http://{addr}{}", config.server.mcp_path),
            state_dir: Some(state_dir.path().to_path_buf()),
            bridge_host_runtime: Some(AntigravityHostRuntime::App),
            bridge_app_data_dir: Some("/Users/dev/.gemini/antigravity".to_owned()),
            display: config.display.clone(),
            poll_interval: Duration::from_millis(50),
            agentapi_timeout: Duration::from_secs(2),
            once: true,
        };

        let code = run_bridge_with_runner(&cfg, &runner, CancellationToken::new()).await;
        assert_eq!(code, ExitCode::SUCCESS);

        let calls = runner.recorded_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "conv-abc-123");
        assert!(
            calls[0].1.contains("Please check build output"),
            "expected formatted payload to contain message body, got: {}",
            calls[0].1
        );
        assert!(
            calls[0].1.contains("claude-peer"),
            "expected formatted payload to contain sender, got: {}",
            calls[0].1
        );

        server.abort();
    }

    #[test]
    fn parse_agentapi_conversation_ownership_classifies_app_cli_not_found_and_errors() {
        assert_eq!(
            parse_agentapi_conversation_ownership(
                true,
                r#"{"response":{"conversationMetadata":{"metadata":{"projectId":"desktop-app"}}}}"#,
                "",
            ),
            Ok(true)
        );
        assert_eq!(
            parse_agentapi_conversation_ownership(
                true,
                r#"{"response":{"conversationMetadata":{"metadata":{"projectId":"default-cli-project"}}}}"#,
                "",
            ),
            Ok(false)
        );
        assert_eq!(
            parse_agentapi_conversation_ownership(
                false,
                r#"{"response":{},"error":"rpc error: code = NotFound desc = not_found: trajectory not found: abc"}"#,
                "",
            ),
            Ok(false)
        );
        assert!(
            parse_agentapi_conversation_ownership(
                false,
                r#"{"response":{},"error":"rpc error: code = Unavailable desc = connection refused"}"#,
                "",
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn push_bridge_exits_cleanly_under_cli_runtime_and_never_drains_cli_or_unowned_sessions()
    {
        use agentelegraph::hooks::antigravity::record_registration_credentials_with_provenance;
        use agentelegraph::protocol::mcp::WaitForMessageParams;

        // 1. Running push-bridge under a CLI host runtime exits cleanly immediately.
        let cli_runner = MockAgentApiRunner::available();
        let cli_cfg = PushBridgeConfig {
            harness: PushBridgeHarness::AntigravityApp,
            base_url: "http://127.0.0.1:1".to_owned(),
            mcp_url: "http://127.0.0.1:1/mcp".to_owned(),
            state_dir: None,
            bridge_host_runtime: Some(AntigravityHostRuntime::Cli),
            bridge_app_data_dir: Some("/Users/dev/.gemini/antigravity-cli".to_owned()),
            display: default_display_format(),
            poll_interval: Duration::from_millis(50),
            agentapi_timeout: Duration::from_secs(2),
            once: false,
        };
        assert_eq!(
            run_bridge_with_runner(&cli_cfg, &cli_runner, CancellationToken::new()).await,
            ExitCode::SUCCESS
        );
        assert!(cli_runner.recorded_verify_calls().is_empty());

        // 2. Live broker with 3 Antigravity sessions that all have unread messages:
        //    - agy-cli-tagged: tagged host_runtime=Cli -> skipped in memory (zero verify calls!)
        //    - agy-cli-legacy: legacy untagged state -> verify_conversation returns false -> NOT drained!
        //    - agy-on-demand: mode=on-demand -> skipped in memory!
        let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
            .unwrap()
            .config;
        let broker = BrokerService::new(
            Box::new(SqliteStore::open_in_memory().unwrap()),
            config.sessions.clone(),
            config.display.clone(),
        );
        let sender = broker
            .register(
                RegisterParams {
                    session_id: Some("peer-sender".to_owned()),
                    vendor: "antigravity".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: Some(RegisterMode::SendOnly),
                    include_recent_messages: None,
                    ..RegisterParams::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        let cli_tagged = broker
            .register(
                RegisterParams {
                    session_id: Some("agy-cli-tagged".to_owned()),
                    vendor: "antigravity".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: Some(RegisterMode::Listen),
                    include_recent_messages: None,
                    ..RegisterParams::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        let cli_legacy = broker
            .register(
                RegisterParams {
                    session_id: Some("agy-cli-legacy".to_owned()),
                    vendor: "antigravity".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: Some(RegisterMode::Listen),
                    include_recent_messages: None,
                    ..RegisterParams::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        let on_demand = broker
            .register(
                RegisterParams {
                    session_id: Some("agy-on-demand".to_owned()),
                    vendor: "antigravity".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: Some(RegisterMode::OnDemand),
                    include_recent_messages: None,
                    ..RegisterParams::default()
                },
                None,
                None,
            )
            .await
            .unwrap();

        for target in ["agy-cli-tagged", "agy-cli-legacy", "agy-on-demand"] {
            broker
                .send_message(
                    SendMessageParams {
                        from_session: Some("peer-sender".to_owned()),
                        to_session: Some(target.to_owned()),
                        body: format!("message for {target}"),
                        session_secret: Some(sender.data.session_secret.clone()),
                        ..SendMessageParams::default()
                    },
                    None,
                )
                .await
                .unwrap();
        }

        let state_dir = tempfile::tempdir().unwrap();
        record_registration_credentials_with_provenance(
            state_dir.path(),
            "conv-cli-tagged",
            "agy-cli-tagged",
            &cli_tagged.data.session_secret,
            Some(AntigravityHostRuntime::Cli),
            Some("/Users/dev/.gemini/antigravity-cli"),
            1_000,
        )
        .unwrap();
        record_registration_credentials(
            state_dir.path(),
            "conv-cli-legacy",
            "agy-cli-legacy",
            &cli_legacy.data.session_secret,
            1_000,
        )
        .unwrap();
        record_registration_credentials_with_provenance(
            state_dir.path(),
            "conv-on-demand",
            "agy-on-demand",
            &on_demand.data.session_secret,
            Some(AntigravityHostRuntime::App),
            Some("/Users/dev/.gemini/antigravity"),
            1_000,
        )
        .unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(broker.clone(), &config);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let runner = MockAgentApiRunner::available();
        runner.mark_unowned("conv-cli-legacy");
        let cfg = PushBridgeConfig {
            harness: PushBridgeHarness::AntigravityApp,
            base_url: format!("http://{addr}"),
            mcp_url: format!("http://{addr}{}", config.server.mcp_path),
            state_dir: Some(state_dir.path().to_path_buf()),
            bridge_host_runtime: Some(AntigravityHostRuntime::App),
            bridge_app_data_dir: Some("/Users/dev/.gemini/antigravity".to_owned()),
            display: config.display.clone(),
            poll_interval: Duration::from_millis(50),
            agentapi_timeout: Duration::from_secs(2),
            once: true,
        };

        let broker_client =
            BrokerClient::from_base_url(&cfg.base_url, DEFAULT_CLIENT_TIMEOUT).unwrap();
        let mut mcp_clients = BTreeMap::new();
        let mut ownership_cache = BTreeMap::new();
        let exe = PathBuf::from("/mock/bin/agentapi");

        // Run two cycles to verify ownership_cache prevents repeated verify_conversation spawns.
        let r1 = run_single_cycle(
            &cfg,
            &broker_client,
            &mut mcp_clients,
            &mut ownership_cache,
            &runner,
            &exe,
        )
        .await;
        let r2 = run_single_cycle(
            &cfg,
            &broker_client,
            &mut mcp_clients,
            &mut ownership_cache,
            &runner,
            &exe,
        )
        .await;
        assert_eq!(
            r1,
            CycleReport {
                delivered: 0,
                failed: 0
            }
        );
        assert_eq!(
            r2,
            CycleReport {
                delivered: 0,
                failed: 0
            }
        );
        assert!(runner.recorded_calls().is_empty());
        assert_eq!(
            runner.recorded_verify_calls(),
            vec!["conv-cli-legacy".to_owned()]
        );

        // Every session's unread message MUST still be intact in the broker!
        for (sid, secret) in [
            ("agy-cli-tagged", cli_tagged.data.session_secret),
            ("agy-cli-legacy", cli_legacy.data.session_secret),
            ("agy-on-demand", on_demand.data.session_secret),
        ] {
            let (_bound, drained) = broker
                .wait_for_message(
                    WaitForMessageParams {
                        session_id: Some(sid.to_owned()),
                        session_secret: Some(secret),
                        timeout_seconds: Some(0),
                        ..WaitForMessageParams::default()
                    },
                    None,
                    None,
                    CancellationToken::new(),
                )
                .await
                .unwrap();
            assert_eq!(
                drained.data.messages.len(),
                1,
                "message for {sid} must not have been drained by push-bridge"
            );
        }

        server.abort();
    }
}
