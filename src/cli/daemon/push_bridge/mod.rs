//! Opt-in Antigravity App (desktop) sidecar push bridge (`agentelegraph push-bridge`).
//!
//! Subscribes to inbound broker messages for registered `antigravity` sessions carrying a
//! recorded `conversation_id` (from the local Antigravity state cache) and delivers them via
//! Antigravity App's documented `agentapi send-message <conversation_id> <message>` executable.
//!
//! Strictly refuses to invoke undocumented `ConversationService` RPCs; if `agentapi` is absent
//! on `PATH` (for example under `agy` CLI or IDE extensions), exits cleanly with status 0 so
//! sidecar supervisors do not enter retry storms.

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{ExitCode, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use agentelegraph::client::mcp::McpHttpClient;
use agentelegraph::client::{BrokerClient, DEFAULT_CLIENT_TIMEOUT};
use agentelegraph::config::{FlagOverrides, load_from_environment};
use agentelegraph::core::{
    BROKER_SYSTEM_SESSION_ID, CallerAwareness, CardRenderContext, DisplayFormat, Query,
    QueryResponse, RecipientStatus, RegisterMode, RenderTarget, SessionId, SessionQueryRow,
    SessionSelector, append_awareness_footer, build_broker_alert_card_parts,
    is_broker_alert_metadata, render_card,
};
use agentelegraph::hooks::antigravity::{
    AntigravityConversationState, AntigravityHostRuntime, antigravity_app_data_dir_from_env,
    default_state_dir, detect_antigravity_host_runtime_from_env,
};
use agentelegraph::util::fs::{ensure_owner_only_dir, write_owner_only_atomic};
use agentelegraph::util::now_unix_ms;
use agentelegraph::util::path::find_on_path;
use agentelegraph::util::xdg::non_empty_trimmed;

/// Subdirectory under `state_dir` holding owner-only (`0o600`) pending retry outbox files.
pub const OUTBOX_DIR_NAME: &str = "outbox";

static OUTBOX_SEQUENCE: AtomicU64 = AtomicU64::new(1);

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

/// Builds the argument vector for `agentapi get-conversation-metadata` with a `--` separator
/// before positional arguments so leading-dash `conversation_id` values are never parsed as flags.
#[must_use]
pub const fn build_verify_conversation_args(conversation_id: &str) -> [&str; 3] {
    ["get-conversation-metadata", "--", conversation_id]
}

/// Builds the argument vector for `agentapi send-message` with a `--` separator before
/// positional arguments so leading-dash `conversation_id` or `message` values are never parsed as flags.
#[must_use]
pub const fn build_send_message_args<'a>(
    conversation_id: &'a str,
    message: &'a str,
) -> [&'a str; 4] {
    ["send-message", "--", conversation_id, message]
}

/// Production [`AgentApiRunner`] resolving `agentapi` from `PATH` and executing it directly.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemAgentApiRunner;

impl AgentApiRunner for SystemAgentApiRunner {
    fn resolve_executable(&self) -> Option<PathBuf> {
        find_on_path(AGENTAPI_EXECUTABLE)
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
            let args = build_verify_conversation_args(&conversation_id);
            let child = Command::new(&executable)
                .args(args)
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
            let args = build_send_message_args(&conversation_id, &message);
            let child = Command::new(&executable)
                .args(args)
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

/// Persisted payload awaiting confirmed `agentapi send-message` delivery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxEntry {
    pub session_id: String,
    pub conversation_id: String,
    pub payload: String,
    pub created_at_ms: i64,
    pub sequence: u64,
}

/// A persisted [`OutboxEntry`] paired with its on-disk path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredOutboxEntry {
    pub path: PathBuf,
    pub entry: OutboxEntry,
}

/// Encodes `conversation_id` into a collision-free, path-traversal-safe directory component.
#[must_use]
pub fn encode_conversation_outbox_dir(conversation_id: &str) -> String {
    if conversation_id.is_empty() {
        return "_empty".to_owned();
    }
    let mut encoded = String::with_capacity(conversation_id.len());
    for byte in conversation_id.bytes() {
        if byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_' {
            encoded.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

/// Atomically writes a pending outbox payload with `0o600` permissions under
/// `<state_dir>/outbox/<encoded_conversation_id>/`.
pub fn persist_outbox_entry(
    state_dir: &Path,
    session_id: &SessionId,
    conversation_id: &str,
    payload: &str,
) -> Result<PathBuf, std::io::Error> {
    let outbox_root = state_dir.join(OUTBOX_DIR_NAME);
    ensure_owner_only_dir(&outbox_root)?;
    let conv_dir = outbox_root.join(encode_conversation_outbox_dir(conversation_id));
    ensure_owner_only_dir(&conv_dir)?;

    let created_at_ms = now_unix_ms();
    let (sequence, path) = loop {
        let seq = OUTBOX_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let candidate = conv_dir.join(format!("{created_at_ms:020}-{seq:010}.json"));
        if !candidate.exists() {
            break (seq, candidate);
        }
    };

    let entry = OutboxEntry {
        session_id: session_id.as_str().to_owned(),
        conversation_id: conversation_id.to_owned(),
        payload: payload.to_owned(),
        created_at_ms,
        sequence,
    };
    let bytes = serde_json::to_vec(&entry).map_err(std::io::Error::other)?;
    write_owner_only_atomic(&path, &bytes)?;
    Ok(path)
}

/// Loads all pending outbox entries under `<state_dir>/outbox`, grouped by `conversation_id`
/// and ordered deterministically by `(created_at_ms, sequence, path)`.
#[must_use]
pub fn load_pending_outbox_entries(state_dir: &Path) -> BTreeMap<String, Vec<StoredOutboxEntry>> {
    let mut grouped: BTreeMap<String, Vec<StoredOutboxEntry>> = BTreeMap::new();
    let outbox_root = state_dir.join(OUTBOX_DIR_NAME);
    let Ok(conv_dirs) = std::fs::read_dir(&outbox_root) else {
        return grouped;
    };

    for dir_entry in conv_dirs.flatten() {
        let dir_path = dir_entry.path();
        if !dir_path.is_dir() {
            continue;
        }
        let Ok(files) = std::fs::read_dir(&dir_path) else {
            continue;
        };
        for file_entry in files.flatten() {
            let path = file_entry.path();
            if !path.is_file() || path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let Ok(contents) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok(entry) = serde_json::from_str::<OutboxEntry>(&contents) else {
                tracing::warn!(
                    path = %path.display(),
                    "push-bridge: ignoring malformed outbox file"
                );
                continue;
            };
            grouped
                .entry(entry.conversation_id.clone())
                .or_default()
                .push(StoredOutboxEntry { path, entry });
        }
    }

    for entries in grouped.values_mut() {
        entries.sort_by(|a, b| {
            (a.entry.created_at_ms, a.entry.sequence, &a.path).cmp(&(
                b.entry.created_at_ms,
                b.entry.sequence,
                &b.path,
            ))
        });
    }

    grouped
}

/// Removes a confirmed outbox entry and best-effort prunes its parent conversation directory
/// once empty.
pub fn remove_outbox_entry(path: &Path) {
    if let Err(err) = std::fs::remove_file(path)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(
            path = %path.display(),
            error = %err,
            "push-bridge: failed to remove delivered outbox entry"
        );
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::remove_dir(parent);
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

fn is_session_eligible_for_drain(session: &SessionQueryRow) -> bool {
    session.vendor.as_label() == "antigravity"
        && session.unread_count > 0
        && session.mode == RegisterMode::Listen
        && session.status != RecipientStatus::Listening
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
        .filter(|session| is_session_eligible_for_drain(session))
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

fn parse_string_metadata(value: Option<&Value>) -> BTreeMap<String, String> {
    value
        .and_then(Value::as_object)
        .map(|obj| {
            obj.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

/// Formats a `wait` JSON tool response into a plain text payload suitable for
/// `agentapi send-message <conversation_id> <payload>`.
///
/// Prefers the broker's `rendered` text when non-empty; otherwise formats each item in
/// `messages` using `display` (routing synthetic unread-timeout and ack-timeout alerts
/// through [`build_broker_alert_card_parts`]) so the bridge stays compatible with zero-echo
/// responses.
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
        let metadata = parse_string_metadata(item.get("metadata"));
        let thread = item
            .get("thread_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let body = item.get("body").and_then(Value::as_str).unwrap_or_default();

        let from = item
            .get("from_session")
            .and_then(Value::as_str)
            .unwrap_or("unknown");

        if from == BROKER_SYSTEM_SESSION_ID && is_broker_alert_metadata(&metadata) {
            let id = item.get("id").and_then(Value::as_i64).unwrap_or(0);
            let card = build_broker_alert_card_parts(id, thread, body, &metadata, display);
            let rendered = render_card(
                &card,
                &CardRenderContext {
                    fmt: display,
                    target: RenderTarget::Plain,
                    terminal_width: None,
                },
            );
            cards.push(rendered);
            continue;
        }

        let id = item
            .get("id")
            .and_then(Value::as_i64)
            .map_or_else(|| "?".to_owned(), |n| n.to_string());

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
        let joined = cards.join("\n\n");
        let awareness = wait_result
            .get("caller_awareness")
            .and_then(|val| serde_json::from_value::<CallerAwareness>(val.clone()).ok());
        Some(append_awareness_footer(
            &joined,
            awareness.as_ref(),
            display,
        ))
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
    spawn_shutdown_signal_listener(shutdown.clone());

    run_bridge_with_runner(&cfg, &SystemAgentApiRunner, shutdown).await
}

/// Registers `SIGINT` and (on Unix) `SIGTERM` signal handlers that cancel `shutdown`.
///
/// On Unix, the `SIGTERM` handler is registered synchronously before spawning the background
/// waiter task so signal delivery cannot race against task startup.
pub fn spawn_shutdown_signal_listener(shutdown: CancellationToken) {
    #[cfg(unix)]
    let terminate_signal =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();

    tokio::spawn(async move {
        let ctrl_c = async {
            let _ = tokio::signal::ctrl_c().await;
        };

        #[cfg(unix)]
        let terminate = async move {
            if let Some(mut sig) = terminate_signal {
                sig.recv().await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        #[cfg(not(unix))]
        let terminate = std::future::pending::<()>();

        tokio::select! {
            () = ctrl_c => {},
            () = terminate => {},
        }
        shutdown.cancel();
    });
}

async fn close_all_mcp_clients(mcp_clients: &mut BTreeMap<SessionId, McpHttpClient>) {
    let drained = std::mem::take(mcp_clients);
    for (session_id, client) in drained {
        if let Err(err) = client.delete_session().await {
            tracing::debug!(
                session_id = %session_id,
                error = %err,
                "push-bridge: failed to send DELETE /mcp during shutdown"
            );
        }
    }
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

    let exit_code = loop {
        if shutdown.is_cancelled() {
            break ExitCode::SUCCESS;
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
            break if report.failed == 0 {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            };
        }

        let sleep_for = backoff.next_delay(report.failed > 0);
        tokio::select! {
            biased;
            () = shutdown.cancelled() => break ExitCode::SUCCESS,
            () = tokio::time::sleep(sleep_for) => {}
        }
    };

    close_all_mcp_clients(&mut mcp_clients).await;
    exit_code
}

async fn replay_pending_outbox<R: AgentApiRunner>(
    state_dir: &Path,
    timeout: Duration,
    runner: &R,
    executable: &Path,
    report: &mut CycleReport,
) -> BTreeSet<String> {
    let mut blocked_conversations = BTreeSet::new();
    let pending = load_pending_outbox_entries(state_dir);

    for (conversation_id, entries) in pending {
        for stored in entries {
            match runner
                .send_message(
                    executable,
                    &stored.entry.conversation_id,
                    &stored.entry.payload,
                    timeout,
                )
                .await
            {
                Ok(()) => {
                    remove_outbox_entry(&stored.path);
                    tracing::info!(
                        session_id = %stored.entry.session_id,
                        conversation_id = %stored.entry.conversation_id,
                        "push-bridge: replayed pending outbox message via agentapi"
                    );
                    report.delivered += 1;
                }
                Err(err) => {
                    tracing::error!(
                        session_id = %stored.entry.session_id,
                        conversation_id = %stored.entry.conversation_id,
                        path = %stored.path.display(),
                        error = %err,
                        "push-bridge: outbox replay via agentapi failed; retaining for retry"
                    );
                    report.failed += 1;
                    blocked_conversations.insert(conversation_id.clone());
                    break;
                }
            }
        }
    }

    blocked_conversations
}

async fn evict_stale_caches(
    sessions: &[SessionQueryRow],
    mappings: &BTreeMap<SessionId, ConversationTarget>,
    mcp_clients: &mut BTreeMap<SessionId, McpHttpClient>,
    ownership_cache: &mut BTreeMap<(String, i64), bool>,
) {
    let active_sessions: BTreeSet<&SessionId> = sessions.iter().map(|s| &s.session_id).collect();

    let stale_sessions: Vec<SessionId> = mcp_clients
        .keys()
        .filter(|sid| !active_sessions.contains(sid) || !mappings.contains_key(*sid))
        .cloned()
        .collect();
    for sid in stale_sessions {
        if let Some(client) = mcp_clients.remove(&sid)
            && let Err(err) = client.delete_session().await
        {
            tracing::debug!(
                session_id = %sid,
                error = %err,
                "push-bridge: failed to send DELETE /mcp for evicted session"
            );
        }
    }

    let live_ownership_keys: BTreeSet<(&str, i64)> = mappings
        .iter()
        .filter(|(sid, _)| active_sessions.contains(sid))
        .map(|(_, target)| (target.conversation_id.as_str(), target.updated_at_ms))
        .collect();
    ownership_cache.retain(|(conv_id, updated_at_ms), _| {
        live_ownership_keys.contains(&(conv_id.as_str(), *updated_at_ms))
    });
}

async fn recheck_session_eligible_for_drain(
    broker_client: &BrokerClient,
    session_id: &SessionId,
) -> Result<bool, String> {
    let query = Query {
        sessions: Some(SessionSelector {
            session_id: Some(session_id.as_str().to_owned()),
            ..SessionSelector::default()
        }),
        ..Query::default()
    };
    let resp = broker_client
        .query(&query)
        .await
        .map_err(|err| err.to_string())?;
    if !resp.is_success() {
        return Err(format!("non-success status {}", resp.status_code));
    }
    let envelope = resp.body.map_err(|api_err| api_err.error)?;
    let QueryResponse::Sessions(sessions) = envelope.data else {
        return Ok(false);
    };
    Ok(sessions
        .iter()
        .find(|row| &row.session_id == session_id)
        .is_some_and(is_session_eligible_for_drain))
}

/// Runs one outbox replay + broker poll + eviction + ownership check + listener liveness re-check
/// + unread drain + atomic outbox persist + `agentapi send-message` delivery cycle.
pub async fn run_single_cycle<R: AgentApiRunner>(
    cfg: &PushBridgeConfig,
    broker_client: &BrokerClient,
    mcp_clients: &mut BTreeMap<SessionId, McpHttpClient>,
    ownership_cache: &mut BTreeMap<(String, i64), bool>,
    runner: &R,
    executable: &Path,
) -> CycleReport {
    let mut report = CycleReport::default();

    let blocked_conversations = match cfg.state_dir.as_deref() {
        Some(state_dir) => {
            replay_pending_outbox(
                state_dir,
                cfg.agentapi_timeout,
                runner,
                executable,
                &mut report,
            )
            .await
        }
        None => BTreeSet::new(),
    };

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
    evict_stale_caches(&sessions_resp, &mappings, mcp_clients, ownership_cache).await;

    let targets = match_antigravity_targets(
        &sessions_resp,
        &mappings,
        cfg.bridge_app_data_dir.as_deref(),
    );

    for target in targets {
        if blocked_conversations.contains(&target.conversation_id) {
            tracing::debug!(
                session_id = %target.session_id,
                conversation_id = %target.conversation_id,
                "push-bridge: skipping drain while conversation has pending outbox failure"
            );
            continue;
        }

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

        match recheck_session_eligible_for_drain(broker_client, &target.session_id).await {
            Ok(true) => {}
            Ok(false) => {
                tracing::debug!(
                    session_id = %target.session_id,
                    conversation_id = %target.conversation_id,
                    "push-bridge: session is no longer eligible (active listener or already drained); skipping drain"
                );
                continue;
            }
            Err(err) => {
                tracing::warn!(
                    session_id = %target.session_id,
                    conversation_id = %target.conversation_id,
                    error = %err,
                    "push-bridge: failed liveness re-check before drain; skipping drain"
                );
                report.failed += 1;
                continue;
            }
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

        let outbox_path = match persist_outbox_entry(
            state_dir,
            &target.session_id,
            &target.conversation_id,
            &payload,
        ) {
            Ok(path) => Some(path),
            Err(err) => {
                tracing::error!(
                    session_id = %target.session_id,
                    conversation_id = %target.conversation_id,
                    error = %err,
                    "push-bridge: failed to persist payload to local retry outbox before delivery"
                );
                None
            }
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
                if let Some(path) = outbox_path.as_deref() {
                    remove_outbox_entry(path);
                }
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
                    outbox_path = ?outbox_path,
                    error = %err,
                    "push-bridge: agentapi send-message failed; payload retained in outbox for retry"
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
