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
use agentelegraph::core::{DisplayFormat, SessionId};
use agentelegraph::hooks::antigravity::{AntigravityConversationState, default_state_dir};
use agentelegraph::protocol::http::SessionSummaryDto;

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

/// Injectable command-runner seam for `agentapi` discovery and `send-message` invocation.
pub trait AgentApiRunner: Send + Sync {
    /// Resolves the `agentapi` executable path from `PATH`, or returns `None` when absent.
    fn resolve_executable(&self) -> Option<PathBuf>;

    /// Invokes `<executable> send-message <conversation_id> <message>` with a bounded timeout.
    fn send_message<'a>(
        &'a self,
        executable: &'a Path,
        conversation_id: &'a str,
        message: &'a str,
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentApiError>> + Send + 'a>>;
}

/// Production [`AgentApiRunner`] resolving `agentapi` from `PATH` and executing it directly.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemAgentApiRunner;

impl AgentApiRunner for SystemAgentApiRunner {
    fn resolve_executable(&self) -> Option<PathBuf> {
        let path_env = std::env::var_os("PATH")?;
        find_executable_in_path(AGENTAPI_EXECUTABLE, &path_env)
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
/// Antigravity `conversation_id` and authentication `session_secret`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationTarget {
    pub conversation_id: String,
    pub session_secret: String,
    pub updated_at_ms: i64,
}

/// Active broker session paired with its local Antigravity `conversation_id` credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeTarget {
    pub session_id: SessionId,
    pub conversation_id: String,
    pub session_secret: String,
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
        let conv_id = state.conversation_id.trim();
        if conv_id.is_empty() {
            continue;
        }
        let Some(raw_session_id) = state.session_id.as_deref().map(str::trim) else {
            continue;
        };
        let Ok(session_id) = SessionId::parse(raw_session_id) else {
            continue;
        };
        let Some(secret) = state
            .session_secret
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };

        let should_replace = mappings
            .get(&session_id)
            .is_none_or(|existing| state.updated_at_ms >= existing.updated_at_ms);
        if should_replace {
            mappings.insert(
                session_id,
                ConversationTarget {
                    conversation_id: conv_id.to_owned(),
                    session_secret: secret.to_owned(),
                    updated_at_ms: state.updated_at_ms,
                },
            );
        }
    }

    mappings
}

/// Matches active `antigravity` broker sessions with unread messages against local
/// `conversation_id` mappings.
#[must_use]
pub fn match_antigravity_targets(
    sessions: &[SessionSummaryDto],
    mappings: &BTreeMap<SessionId, ConversationTarget>,
) -> Vec<BridgeTarget> {
    sessions
        .iter()
        .filter(|session| session.vendor == "antigravity" && session.unread_count > 0)
        .filter_map(|session| {
            let target = mappings.get(&session.session_id)?;
            Some(BridgeTarget {
                session_id: session.session_id.clone(),
                conversation_id: target.conversation_id.clone(),
                session_secret: target.session_secret.clone(),
            })
        })
        .collect()
}

/// Formats a `wait_for_message` JSON tool response into a plain text payload suitable for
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
    let Some(executable) = runner.resolve_executable() else {
        eprintln!(
            "agentelegraph push-bridge ({:?}): `{AGENTAPI_EXECUTABLE}` executable not found on PATH; \
             exiting cleanly (Antigravity App sidecars inject `{AGENTAPI_EXECUTABLE}` automatically, \
             whereas `agy` CLI uses parked `wait_for_message`)",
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
    let mut backoff = BackoffState::new(cfg.poll_interval, MAX_BACKOFF_DELAY);

    loop {
        if shutdown.is_cancelled() {
            return ExitCode::SUCCESS;
        }

        let report =
            run_single_cycle(cfg, &broker_client, &mut mcp_clients, runner, &executable).await;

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

/// Runs one broker poll + unread drain + `agentapi send-message` delivery cycle.
pub async fn run_single_cycle<R: AgentApiRunner>(
    cfg: &PushBridgeConfig,
    broker_client: &BrokerClient,
    mcp_clients: &mut BTreeMap<SessionId, McpHttpClient>,
    runner: &R,
    executable: &Path,
) -> CycleReport {
    let mut report = CycleReport::default();

    let sessions_resp = match broker_client.sessions().await {
        Ok(resp) if resp.is_success() => match resp.body {
            Ok(body) => body.sessions,
            Err(api_err) => {
                tracing::warn!(
                    status_code = resp.status_code,
                    error = %api_err.error,
                    "push-bridge: broker /sessions returned error body"
                );
                report.failed += 1;
                return report;
            }
        },
        Ok(resp) => {
            tracing::warn!(
                status_code = resp.status_code,
                "push-bridge: broker /sessions returned non-success status"
            );
            report.failed += 1;
            return report;
        }
        Err(err) => {
            tracing::warn!(
                error = %err,
                "push-bridge: failed to poll broker /sessions"
            );
            report.failed += 1;
            return report;
        }
    };

    let Some(state_dir) = cfg.state_dir.as_deref() else {
        return report;
    };
    let mappings = load_antigravity_session_mappings(state_dir);
    let targets = match_antigravity_targets(&sessions_resp, &mappings);

    for target in targets {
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
                "wait_for_message",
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
                    "push-bridge: failed to drain unread messages via wait_for_message"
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
    use agentelegraph::storage::InMemoryStore;

    use super::*;

    #[derive(Clone)]
    struct MockAgentApiRunner {
        executable: Option<PathBuf>,
        calls: Arc<Mutex<Vec<(String, String)>>>,
        fail_next: Arc<Mutex<bool>>,
    }

    impl MockAgentApiRunner {
        fn missing() -> Self {
            Self {
                executable: None,
                calls: Arc::new(Mutex::new(Vec::new())),
                fail_next: Arc::new(Mutex::new(false)),
            }
        }

        fn available() -> Self {
            Self {
                executable: Some(PathBuf::from("/mock/bin/agentapi")),
                calls: Arc::new(Mutex::new(Vec::new())),
                fail_next: Arc::new(Mutex::new(false)),
            }
        }

        fn recorded_calls(&self) -> Vec<(String, String)> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl AgentApiRunner for MockAgentApiRunner {
        fn resolve_executable(&self) -> Option<PathBuf> {
            self.executable.clone()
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
        std::fs::write(
            dir.path().join("conv-incomplete.json"),
            r#"{"conversation_id":"conv-incomplete","session_id":"agy-main","updated_at_ms":500}"#,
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
            Box::new(InMemoryStore::new()),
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
                },
                None,
                None,
            )
            .await
            .unwrap();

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
            &agy_reg.session_secret,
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
}
