//! Per-identity idle wake eligibility core and supervised async subprocess dispatcher.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::process::Command;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::core::env::{
    ENV_CLAUDE_SESSION_ID, ENV_HOST, ENV_PORT, ENV_SERVER_HOST_OVERRIDE, ENV_SERVER_PORT_OVERRIDE,
    ENV_SESSION_ID, ENV_SESSION_SECRET, SCRUBBED_ROLE_ENV_VARS,
};
pub use crate::core::env::{
    ENV_HOST as ENV_WAKE_HOST, ENV_PORT as ENV_WAKE_PORT, ENV_SESSION_ID as ENV_WAKE_SESSION_ID,
    ENV_WAKE_FROM_SESSION, ENV_WAKE_MESSAGE_ID, ENV_WAKE_THREAD_ID,
};
use crate::core::{
    ALERT_META_KIND_KEY, BROKER_SYSTEM_SESSION_ID, MessageId, MessageRecord, SessionId, TimestampMs,
};
use crate::util::now_unix_ms;

/// Maximum UTF-8 byte length exported via `AGENTELEGRAPH_THREAD_ID`.
pub const MAX_WAKE_THREAD_ID_BYTES: usize = 256;

/// Maximum grace window `WakeDispatcher::shutdown` waits for in-flight wake tasks
/// before aborting remaining tasks.
const SHUTDOWN_WAKE_GRACE: Duration = Duration::from_secs(5);

/// Startup-resolved wake command settings attached to a permanent static identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWakeConfig {
    /// Non-empty direct `argv` array executed without shell interpolation.
    pub command: Vec<String>,
    /// Minimum cooldown interval in seconds between wake triggers for this identity.
    pub cooldown_seconds: u64,
    /// Maximum wall-clock runtime in seconds before the wake process is terminated.
    pub timeout_seconds: u64,
    /// Optional expanded working directory for the spawned wake process.
    pub working_dir: Option<PathBuf>,
}

/// Optional broker bind address passed to woken subprocesses via `AGENTELEGRAPH_HOST` /
/// `AGENTELEGRAPH_PORT` and `AGENTELEGRAPH__SERVER__HOST` / `AGENTELEGRAPH__SERVER__PORT`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeEndpoint {
    pub host: String,
    pub port: u16,
}

impl WakeEndpoint {
    /// Builds a connectable [`WakeEndpoint`] from a bound [`SocketAddr`], normalizing
    /// unspecified wildcard bind addresses (`0.0.0.0` → `127.0.0.1`, `::` → `::1`).
    #[must_use]
    pub fn from_socket_addr(addr: SocketAddr) -> Self {
        let ip = match addr.ip() {
            IpAddr::V4(v4) if v4.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V4(v4) => IpAddr::V4(v4),
            IpAddr::V6(v6) if v6.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
            IpAddr::V6(v6) => IpAddr::V6(v6),
        };
        Self {
            host: ip.to_string(),
            port: addr.port(),
        }
    }
}

/// Pure sanitizer for peer-controlled `thread_id` values exported via `AGENTELEGRAPH_THREAD_ID`.
///
/// Strips all ASCII and Unicode control characters (including `\0`, `\r`, `\n`, and ESC),
/// trims surrounding whitespace, truncates on a UTF-8 character boundary to at most
/// [`MAX_WAKE_THREAD_ID_BYTES`] bytes, and returns `None` when the result is empty.
#[must_use]
pub fn sanitize_wake_env_thread_id(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    let cleaned: String = raw.chars().filter(|ch| !ch.is_control()).collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    let truncated = if trimmed.len() <= MAX_WAKE_THREAD_ID_BYTES {
        trimmed
    } else {
        let mut end = MAX_WAKE_THREAD_ID_BYTES;
        while end > 0 && !trimmed.is_char_boundary(end) {
            end -= 1;
        }
        trimmed[..end].trim_end()
    };
    (!truncated.is_empty()).then(|| truncated.to_owned())
}

/// Pure, immutable wake invocation descriptor passed to a [`WakeExecutor`].
///
/// Triggering metadata is exposed exclusively through [`Self::env_vars`]; message bodies
/// and session secrets are never interpolated into `command` or environment variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeRequest {
    pub session_id: SessionId,
    pub message_id: MessageId,
    pub from_session: SessionId,
    pub thread_id: Option<String>,
    pub command: Vec<String>,
    pub working_dir: Option<PathBuf>,
    pub timeout: Duration,
    pub endpoint: Option<WakeEndpoint>,
    /// Extra environment variable names (such as sibling identities' `secret_env` names)
    /// that must be scrubbed from the child process environment before spawning.
    pub scrub_env_vars: Vec<String>,
}

impl WakeRequest {
    /// Builds the sanitized `AGENTELEGRAPH_*` environment variable list for the wake subprocess.
    #[must_use]
    pub fn env_vars(&self) -> Vec<(&'static str, String)> {
        let mut vars = Vec::with_capacity(8);
        vars.push((ENV_WAKE_SESSION_ID, self.session_id.as_str().to_owned()));
        vars.push((ENV_WAKE_MESSAGE_ID, self.message_id.as_i64().to_string()));
        vars.push((ENV_WAKE_FROM_SESSION, self.from_session.as_str().to_owned()));
        if let Some(thread_id) = sanitize_wake_env_thread_id(self.thread_id.as_deref()) {
            vars.push((ENV_WAKE_THREAD_ID, thread_id));
        }
        if let Some(ref endpoint) = self.endpoint {
            let port = endpoint.port.to_string();
            vars.push((ENV_WAKE_HOST, endpoint.host.clone()));
            vars.push((ENV_WAKE_PORT, port.clone()));
            vars.push((ENV_SERVER_HOST_OVERRIDE, endpoint.host.clone()));
            vars.push((ENV_SERVER_PORT_OVERRIDE, port));
        }
        vars
    }
}

/// Pure reason an arrival did not spawn a wake subprocess immediately.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeSkipReason {
    /// Broker shutdown is already in progress.
    ShuttingDown,
    /// Target identity has no configured `wake_command`.
    NoWakeCommand,
    /// Triggering message is a synthetic broker alert (anti-loop guardrail).
    SyntheticMessage,
    /// Target session already has an active `wait` listener or push channel subscriber.
    ActiveListener,
    /// A wake subprocess is already in flight for this identity (single-flight coalescing).
    InFlight,
    /// The identity's `wake_cooldown_seconds` interval has not elapsed since the last trigger.
    Cooldown,
}

impl WakeSkipReason {
    /// Returns a stable lowercase label for structured logging.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ShuttingDown => "shutting_down",
            Self::NoWakeCommand => "no_wake_command",
            Self::SyntheticMessage => "synthetic_message",
            Self::ActiveListener => "active_listener",
            Self::InFlight => "in_flight",
            Self::Cooldown => "cooldown",
        }
    }
}

/// Pure eligibility decision computed before spawning any subprocess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WakeDecision {
    Trigger(WakeRequest),
    Skip(WakeSkipReason),
}

/// Coalesced follow-up arrival retained while a wake is in flight or cooling down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingWake {
    pub message: MessageRecord,
    pub wake_config: ResolvedWakeConfig,
    pub target_secret_env: Option<String>,
}

/// Pure per-identity single-flight, cooldown, and deferred follow-up state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdentityWakeState {
    pub in_flight: bool,
    pub last_triggered_at: Option<TimestampMs>,
    pub pending_followup: Option<PendingWake>,
    /// Monotonic counter incremented whenever `pending_followup` is written so an in-flight
    /// readiness probe cannot clobber a newer concurrent arrival.
    pub followup_generation: u64,
    pub timer_scheduled: bool,
}

/// Returns `true` when `message` is a synthetic broker-originated notification
/// that must never trigger a `wake_command` (anti-loop invariant).
#[must_use]
pub fn is_synthetic_broker_message(message: &MessageRecord) -> bool {
    message.from_session.as_str() == BROKER_SYSTEM_SESSION_ID
        || message.metadata.contains_key(ALERT_META_KIND_KEY)
}

/// Pure helper computing remaining cooldown duration until `last_triggered_at + cooldown_seconds`.
#[must_use]
pub fn cooldown_remaining(
    last_triggered_at: Option<TimestampMs>,
    cooldown_seconds: u64,
    now: TimestampMs,
) -> Duration {
    let Some(last) = last_triggered_at else {
        return Duration::ZERO;
    };
    let cooldown_ms = i64::try_from(cooldown_seconds.saturating_mul(1_000)).unwrap_or(i64::MAX);
    let elapsed_ms = now.as_i64().saturating_sub(last.as_i64());
    let remaining_ms = cooldown_ms.saturating_sub(elapsed_ms).max(0);
    Duration::from_millis(u64::try_from(remaining_ms).unwrap_or(0))
}

/// Computes sibling `secret_env` names to scrub for `target_secret_env`.
///
/// Every other identity's `secret_env` is scrubbed so a woken bot cannot read another
/// identity's credentials from the broker's inherited environment, while the target
/// identity's own `secret_env` (if any) remains available for self-authentication.
#[must_use]
pub fn sibling_secret_env_vars(
    all_secret_env_vars: &BTreeSet<String>,
    target_secret_env: Option<&str>,
) -> Vec<String> {
    all_secret_env_vars
        .iter()
        .filter(|var| target_secret_env != Some(var.as_str()))
        .cloned()
        .collect()
}

/// Pure eligibility and cooldown evaluator for waking an idle static identity on arrival.
#[must_use]
pub fn evaluate_wake_eligibility(
    message: &MessageRecord,
    wake_config: Option<&ResolvedWakeConfig>,
    has_active_listener: bool,
    state: &IdentityWakeState,
    now: TimestampMs,
    shutting_down: bool,
    endpoint: Option<&WakeEndpoint>,
) -> WakeDecision {
    if shutting_down {
        return WakeDecision::Skip(WakeSkipReason::ShuttingDown);
    }
    let Some(cfg) = wake_config.filter(|cfg| !cfg.command.is_empty()) else {
        return WakeDecision::Skip(WakeSkipReason::NoWakeCommand);
    };
    if is_synthetic_broker_message(message) {
        return WakeDecision::Skip(WakeSkipReason::SyntheticMessage);
    }
    if has_active_listener {
        return WakeDecision::Skip(WakeSkipReason::ActiveListener);
    }
    if state.in_flight {
        return WakeDecision::Skip(WakeSkipReason::InFlight);
    }
    if !cooldown_remaining(state.last_triggered_at, cfg.cooldown_seconds, now).is_zero() {
        return WakeDecision::Skip(WakeSkipReason::Cooldown);
    }

    WakeDecision::Trigger(WakeRequest {
        session_id: message.to_session.clone(),
        message_id: message.id,
        from_session: message.from_session.clone(),
        thread_id: sanitize_wake_env_thread_id(message.thread_id.as_deref()),
        command: cfg.command.clone(),
        working_dir: cfg.working_dir.clone(),
        timeout: Duration::from_secs(cfg.timeout_seconds),
        endpoint: endpoint.cloned(),
        scrub_env_vars: Vec::new(),
    })
}

/// Result of executing a single wake invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WakeExecutionOutcome {
    /// Subprocess exited normally or via signal with optional exit status code.
    Exited { code: Option<i32> },
    /// Subprocess exceeded `wake_timeout_seconds` and was terminated.
    TimedOut,
    /// Subprocess was terminated because broker shutdown was requested.
    Cancelled,
    /// Subprocess could not be spawned or waited on.
    SpawnFailed { message: String },
}

/// Async effect boundary executing a [`WakeRequest`].
///
/// Production code uses [`ProcessWakeExecutor`]; unit tests inject a mock executor
/// to verify single-flight, cooldown, timeout, and shutdown invariants without spawning OS processes.
pub trait WakeExecutor: Send + Sync + fmt::Debug {
    fn execute(
        &self,
        request: WakeRequest,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = WakeExecutionOutcome> + Send>>;
}

/// Effect boundary queried before firing deferred follow-up wakes so already-drained
/// or actively listening identities are never double-woken.
pub trait WakeReadinessProbe: Send + Sync + fmt::Debug {
    /// Returns `true` when `session_id` currently has at least one `pending` inbound message.
    fn has_pending_messages(
        &self,
        session_id: SessionId,
    ) -> Pin<Box<dyn Future<Output = bool> + Send>>;

    /// Returns `true` when `session_id` currently has an active parked waiter or push subscriber.
    fn has_active_listener(&self, session_id: &SessionId) -> bool;

    /// Returns the broker's current timestamp from its injectable [`super::Clock`].
    fn now_ms(&self) -> Option<TimestampMs>;
}

/// Environment variables always scrubbed from woken child processes before applying
/// [`WakeRequest::env_vars`].
const ALWAYS_SCRUBBED_WAKE_ENV_VARS: &[&str] = &[
    ENV_CLAUDE_SESSION_ID,
    ENV_SESSION_SECRET,
    ENV_SESSION_ID,
    ENV_WAKE_MESSAGE_ID,
    ENV_WAKE_FROM_SESSION,
    ENV_WAKE_THREAD_ID,
    ENV_HOST,
    ENV_PORT,
    ENV_SERVER_HOST_OVERRIDE,
    ENV_SERVER_PORT_OVERRIDE,
];

/// Production [`WakeExecutor`] spawning `tokio::process::Command` directly from `argv`
/// with `.kill_on_drop(true)`, process-group isolation on Unix, environment scrubbing,
/// and bounded execution via `request.timeout` and `cancel`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessWakeExecutor;

impl WakeExecutor for ProcessWakeExecutor {
    fn execute(
        &self,
        request: WakeRequest,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = WakeExecutionOutcome> + Send>> {
        Box::pin(async move {
            let Some((program, args)) = request.command.split_first() else {
                return WakeExecutionOutcome::SpawnFailed {
                    message: "wake_command must not be empty".to_owned(),
                };
            };

            let mut cmd = Command::new(program);
            cmd.args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true);

            #[cfg(unix)]
            cmd.process_group(0);

            for var in SCRUBBED_ROLE_ENV_VARS {
                cmd.env_remove(var);
            }
            for var in ALWAYS_SCRUBBED_WAKE_ENV_VARS {
                cmd.env_remove(var);
            }
            for var in &request.scrub_env_vars {
                cmd.env_remove(var);
            }
            cmd.envs(request.env_vars());

            if let Some(ref working_dir) = request.working_dir {
                cmd.current_dir(working_dir);
            }

            if cancel.is_cancelled() {
                return WakeExecutionOutcome::Cancelled;
            }

            let mut child = match cmd.spawn() {
                Ok(child) => child,
                Err(err) => {
                    return WakeExecutionOutcome::SpawnFailed {
                        message: err.to_string(),
                    };
                }
            };

            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    terminate_child_and_process_group(&mut child).await;
                    WakeExecutionOutcome::Cancelled
                }
                () = tokio::time::sleep(request.timeout) => {
                    terminate_child_and_process_group(&mut child).await;
                    WakeExecutionOutcome::TimedOut
                }
                status = child.wait() => match status {
                    Ok(exit) => WakeExecutionOutcome::Exited { code: exit.code() },
                    Err(err) => WakeExecutionOutcome::SpawnFailed {
                        message: err.to_string(),
                    },
                },
            }
        })
    }
}

async fn terminate_child_and_process_group(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(raw_pid) = child.id()
        && let Ok(pid_i32) = i32::try_from(raw_pid)
        && let Some(pid) = rustix::process::Pid::from_raw(pid_i32)
    {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
    let _ = child.kill().await;
}

/// Outcome returned by [`WakeDispatcher::maybe_wake`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeDispatchStatus {
    /// A supervised wake task was spawned for the target identity.
    Triggered,
    /// No wake task was spawned immediately for the given reason (for `InFlight` and `Cooldown`,
    /// a coalesced follow-up check is recorded automatically).
    Skipped(WakeSkipReason),
}

struct WakeDispatcherInner {
    executor: Arc<dyn WakeExecutor>,
    endpoint: Option<WakeEndpoint>,
    all_secret_env_vars: BTreeSet<String>,
    probe: Option<Arc<dyn WakeReadinessProbe>>,
    states: Mutex<BTreeMap<SessionId, IdentityWakeState>>,
    wake_tasks: Mutex<JoinSet<()>>,
    timer_tasks: Mutex<JoinSet<()>>,
    shutdown: CancellationToken,
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn reap_finished_tasks(tasks: &mut JoinSet<()>) {
    while let Some(result) = tasks.try_join_next() {
        if let Err(err) = result {
            tracing::warn!(error = %err, "supervised wake task exited abnormally");
        }
    }
}

/// RAII guard ensuring `IdentityWakeState::in_flight` is cleared even if a wake task panics
/// or is aborted before reaching normal completion.
struct InFlightGuard {
    inner: Arc<WakeDispatcherInner>,
    session_id: SessionId,
    armed: bool,
}

impl InFlightGuard {
    const fn new(inner: Arc<WakeDispatcherInner>, session_id: SessionId) -> Self {
        Self {
            inner,
            session_id,
            armed: true,
        }
    }

    const fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.armed {
            let mut states = lock_unpoisoned(&self.inner.states);
            if let Some(state) = states.get_mut(&self.session_id) {
                state.in_flight = false;
            }
        }
    }
}

/// RAII guard ensuring `IdentityWakeState::timer_scheduled` is cleared on exit, cancel, or panic.
struct TimerGuard {
    inner: Arc<WakeDispatcherInner>,
    session_id: SessionId,
    armed: bool,
}

impl TimerGuard {
    const fn new(inner: Arc<WakeDispatcherInner>, session_id: SessionId) -> Self {
        Self {
            inner,
            session_id,
            armed: true,
        }
    }

    const fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TimerGuard {
    fn drop(&mut self) {
        if self.armed {
            let mut states = lock_unpoisoned(&self.inner.states);
            if let Some(state) = states.get_mut(&self.session_id) {
                state.timer_scheduled = false;
            }
        }
    }
}

/// Supervised per-identity wake dispatcher tracking single-flight state, cooldown timestamps,
/// deferred follow-up coalescing, and active child tasks inside bounded [`JoinSet`]s cancelled
/// on broker shutdown.
#[derive(Clone)]
pub struct WakeDispatcher {
    inner: Arc<WakeDispatcherInner>,
}

impl WakeDispatcher {
    /// Constructs a new [`WakeDispatcher`] bound to `executor`, optional `endpoint`,
    /// and a shared broker `shutdown` token.
    #[must_use]
    pub fn new(
        executor: Arc<dyn WakeExecutor>,
        endpoint: Option<WakeEndpoint>,
        shutdown: CancellationToken,
    ) -> Self {
        Self::with_context(executor, endpoint, BTreeSet::new(), None, shutdown)
    }

    /// Constructs a [`WakeDispatcher`] with full broker context: sibling `secret_env` names
    /// to scrub and a [`WakeReadinessProbe`] for deferred follow-up re-checks.
    #[must_use]
    pub fn with_context(
        executor: Arc<dyn WakeExecutor>,
        endpoint: Option<WakeEndpoint>,
        all_secret_env_vars: BTreeSet<String>,
        probe: Option<Arc<dyn WakeReadinessProbe>>,
        shutdown: CancellationToken,
    ) -> Self {
        Self {
            inner: Arc::new(WakeDispatcherInner {
                executor,
                endpoint,
                all_secret_env_vars,
                probe,
                states: Mutex::new(BTreeMap::new()),
                wake_tasks: Mutex::new(JoinSet::new()),
                timer_tasks: Mutex::new(JoinSet::new()),
                shutdown,
            }),
        }
    }

    /// Evaluates eligibility for `message` and, when eligible, records single-flight/cooldown
    /// state and spawns a supervised wake task.
    ///
    /// Arrivals suppressed by `InFlight` or `Cooldown` coalesce into a single per-identity
    /// `pending_followup` entry and (for `Cooldown`) at most one cancellation-aware retry timer
    /// so messages are never stranded unread.
    pub async fn maybe_wake(
        &self,
        message: &MessageRecord,
        wake_config: Option<&ResolvedWakeConfig>,
        has_active_listener: bool,
        now: TimestampMs,
    ) -> WakeDispatchStatus {
        self.maybe_wake_with_secret_env(message, wake_config, None, has_active_listener, now)
            .await
    }

    /// Variant of [`Self::maybe_wake`] preserving `target_secret_env` while scrubbing every
    /// sibling identity's `secret_env` from the spawned process environment.
    pub async fn maybe_wake_with_secret_env(
        &self,
        message: &MessageRecord,
        wake_config: Option<&ResolvedWakeConfig>,
        target_secret_env: Option<&str>,
        has_active_listener: bool,
        now: TimestampMs,
    ) -> WakeDispatchStatus {
        let mut spawn_request: Option<WakeRequest> = None;
        let mut schedule_timer: Option<(SessionId, Duration)> = None;
        let outcome: WakeDispatchStatus;

        {
            let mut states = lock_unpoisoned(&self.inner.states);
            let current = states.get(&message.to_session).cloned().unwrap_or_default();
            match evaluate_wake_eligibility(
                message,
                wake_config,
                has_active_listener,
                &current,
                now,
                self.inner.shutdown.is_cancelled(),
                self.inner.endpoint.as_ref(),
            ) {
                WakeDecision::Skip(WakeSkipReason::InFlight) => {
                    if let Some(cfg) = wake_config {
                        let entry = states.entry(message.to_session.clone()).or_default();
                        entry.pending_followup = Some(PendingWake {
                            message: message.clone(),
                            wake_config: cfg.clone(),
                            target_secret_env: target_secret_env.map(str::to_owned),
                        });
                        entry.followup_generation = entry.followup_generation.wrapping_add(1);
                    }
                    tracing::debug!(
                        session_id = %message.to_session,
                        message_id = message.id.as_i64(),
                        reason = WakeSkipReason::InFlight.as_str(),
                        "coalescing arrival behind in-flight identity wake"
                    );
                    outcome = WakeDispatchStatus::Skipped(WakeSkipReason::InFlight);
                }
                WakeDecision::Skip(WakeSkipReason::Cooldown) => {
                    if let Some(cfg) = wake_config {
                        let entry = states.entry(message.to_session.clone()).or_default();
                        let remaining =
                            cooldown_remaining(entry.last_triggered_at, cfg.cooldown_seconds, now);
                        entry.pending_followup = Some(PendingWake {
                            message: message.clone(),
                            wake_config: cfg.clone(),
                            target_secret_env: target_secret_env.map(str::to_owned),
                        });
                        entry.followup_generation = entry.followup_generation.wrapping_add(1);
                        if !entry.timer_scheduled {
                            entry.timer_scheduled = true;
                            schedule_timer = Some((message.to_session.clone(), remaining));
                        }
                    }
                    tracing::debug!(
                        session_id = %message.to_session,
                        message_id = message.id.as_i64(),
                        reason = WakeSkipReason::Cooldown.as_str(),
                        "deferring identity wake until cooldown expires"
                    );
                    outcome = WakeDispatchStatus::Skipped(WakeSkipReason::Cooldown);
                }
                WakeDecision::Skip(reason) => {
                    tracing::debug!(
                        session_id = %message.to_session,
                        message_id = message.id.as_i64(),
                        reason = reason.as_str(),
                        "skipping identity wake"
                    );
                    outcome = WakeDispatchStatus::Skipped(reason);
                }
                WakeDecision::Trigger(mut request) => {
                    request.scrub_env_vars =
                        sibling_secret_env_vars(&self.inner.all_secret_env_vars, target_secret_env);
                    let entry = states.entry(message.to_session.clone()).or_default();
                    entry.in_flight = true;
                    entry.last_triggered_at = Some(now);
                    entry.pending_followup = None;
                    spawn_request = Some(request);
                    outcome = WakeDispatchStatus::Triggered;
                }
            }
        }

        if let Some(request) = spawn_request {
            spawn_wake_task(Arc::clone(&self.inner), request);
        }
        if let Some((session_id, delay)) = schedule_timer {
            spawn_cooldown_timer(Arc::clone(&self.inner), session_id, delay);
        }

        outcome
    }

    /// Cancels all in-flight wake tasks and cooldown timers and awaits their clean completion
    /// within a bounded grace window, aborting any stragglers if an executor hangs.
    pub async fn shutdown(&self) {
        self.inner.shutdown.cancel();
        let mut wake_tasks = {
            let mut guard = lock_unpoisoned(&self.inner.wake_tasks);
            std::mem::take(&mut *guard)
        };
        let mut timer_tasks = {
            let mut guard = lock_unpoisoned(&self.inner.timer_tasks);
            std::mem::take(&mut *guard)
        };

        let drain_all = async {
            while let Some(res) = timer_tasks.join_next().await {
                if let Err(err) = res {
                    tracing::warn!(error = %err, "wake cooldown timer task exited abnormally");
                }
            }
            while let Some(res) = wake_tasks.join_next().await {
                if let Err(err) = res {
                    tracing::warn!(error = %err, "supervised wake task exited abnormally during shutdown");
                }
            }
        };

        if tokio::time::timeout(SHUTDOWN_WAKE_GRACE, drain_all)
            .await
            .is_err()
        {
            tracing::warn!(
                grace_seconds = SHUTDOWN_WAKE_GRACE.as_secs(),
                "aborting unresponsive wake tasks after shutdown grace timeout"
            );
            timer_tasks.abort_all();
            wake_tasks.abort_all();
            while timer_tasks.join_next().await.is_some() {}
            while wake_tasks.join_next().await.is_some() {}
        }
    }

    /// Awaits completion of all currently spawned wake execution tasks without cancelling them
    /// or waiting on deferred cooldown timers.
    pub async fn drain_tasks(&self) {
        loop {
            let mut taken = {
                let mut guard = lock_unpoisoned(&self.inner.wake_tasks);
                std::mem::take(&mut *guard)
            };
            if taken.is_empty() {
                break;
            }
            while let Some(res) = taken.join_next().await {
                if let Err(err) = res {
                    tracing::warn!(error = %err, "supervised wake task exited abnormally");
                }
            }
        }
    }

    /// Returns the number of identities currently running an in-flight wake task.
    pub async fn in_flight_count(&self) -> usize {
        let states = lock_unpoisoned(&self.inner.states);
        states.values().filter(|state| state.in_flight).count()
    }
}

fn spawn_wake_task(inner: Arc<WakeDispatcherInner>, request: WakeRequest) {
    let cancel = inner.shutdown.child_token();
    let guard = InFlightGuard::new(Arc::clone(&inner), request.session_id.clone());
    let task_inner = Arc::clone(&inner);
    let mut tasks = lock_unpoisoned(&inner.wake_tasks);
    if inner.shutdown.is_cancelled() {
        return;
    }
    reap_finished_tasks(&mut tasks);
    tasks.spawn(async move {
        run_wake_task(task_inner, request, cancel, guard).await;
    });
}

fn spawn_cooldown_timer(inner: Arc<WakeDispatcherInner>, session_id: SessionId, delay: Duration) {
    let cancel = inner.shutdown.child_token();
    let guard = TimerGuard::new(Arc::clone(&inner), session_id.clone());
    let task_inner = Arc::clone(&inner);
    let mut timers = lock_unpoisoned(&inner.timer_tasks);
    if inner.shutdown.is_cancelled() {
        return;
    }
    reap_finished_tasks(&mut timers);
    timers.spawn(async move {
        run_cooldown_timer(task_inner, session_id, delay, cancel, guard).await;
    });
}

async fn run_wake_task(
    inner: Arc<WakeDispatcherInner>,
    request: WakeRequest,
    cancel: CancellationToken,
    mut guard: InFlightGuard,
) {
    let session_id = request.session_id.clone();
    let message_id = request.message_id.as_i64();
    let from_session = request.from_session.clone();
    let program = request.command.first().cloned().unwrap_or_default();
    let timeout_seconds = request.timeout.as_secs();

    tracing::info!(
        session_id = %session_id,
        message_id,
        from_session = %from_session,
        program = %program,
        timeout_seconds,
        "waking idle identity"
    );

    let outcome = inner.executor.execute(request, cancel).await;

    match outcome {
        WakeExecutionOutcome::Exited { code: Some(0) } => {
            tracing::info!(
                session_id = %session_id,
                message_id,
                program = %program,
                exit_code = 0,
                "identity wake completed"
            );
        }
        WakeExecutionOutcome::Exited { code } => {
            tracing::warn!(
                session_id = %session_id,
                message_id,
                program = %program,
                exit_code = ?code,
                "identity wake exited unsuccessfully"
            );
        }
        WakeExecutionOutcome::TimedOut => {
            tracing::warn!(
                session_id = %session_id,
                message_id,
                program = %program,
                timeout_seconds,
                "identity wake timed out and was terminated"
            );
        }
        WakeExecutionOutcome::Cancelled => {
            tracing::debug!(
                session_id = %session_id,
                message_id,
                program = %program,
                "identity wake cancelled during broker shutdown"
            );
        }
        WakeExecutionOutcome::SpawnFailed { message } => {
            tracing::warn!(
                session_id = %session_id,
                message_id,
                program = %program,
                error = %message,
                "identity wake failed to spawn"
            );
        }
    }

    let has_followup = {
        let mut states = lock_unpoisoned(&inner.states);
        if let Some(state) = states.get_mut(&session_id) {
            state.in_flight = false;
            guard.disarm();
            state.pending_followup.is_some()
        } else {
            guard.disarm();
            false
        }
    };

    if has_followup && !inner.shutdown.is_cancelled() {
        try_dispatch_followup(inner, session_id).await;
    }
}

async fn run_cooldown_timer(
    inner: Arc<WakeDispatcherInner>,
    session_id: SessionId,
    delay: Duration,
    cancel: CancellationToken,
    mut guard: TimerGuard,
) {
    tokio::select! {
        biased;
        () = cancel.cancelled() => {
            return;
        }
        () = tokio::time::sleep(delay) => {}
    }

    {
        let mut states = lock_unpoisoned(&inner.states);
        if let Some(state) = states.get_mut(&session_id) {
            state.timer_scheduled = false;
        }
        guard.disarm();
    }

    if !inner.shutdown.is_cancelled() {
        try_dispatch_followup(inner, session_id).await;
    }
}

async fn try_dispatch_followup(inner: Arc<WakeDispatcherInner>, session_id: SessionId) {
    if inner.shutdown.is_cancelled() {
        return;
    }

    let Some(probed_generation) = ({
        let states = lock_unpoisoned(&inner.states);
        states
            .get(&session_id)
            .filter(|state| state.pending_followup.is_some())
            .map(|state| state.followup_generation)
    }) else {
        return;
    };

    let (has_active_listener, has_pending, now) = match inner.probe.as_ref() {
        Some(probe) => {
            let active = probe.has_active_listener(&session_id);
            let pending = if active {
                false
            } else {
                probe.has_pending_messages(session_id.clone()).await
            };
            let now = probe
                .now_ms()
                .or_else(|| TimestampMs::new(now_unix_ms()).ok());
            (active, pending, now)
        }
        None => (false, true, TimestampMs::new(now_unix_ms()).ok()),
    };

    if has_active_listener || !has_pending {
        let mut states = lock_unpoisoned(&inner.states);
        if let Some(state) = states.get_mut(&session_id)
            && state.followup_generation == probed_generation
        {
            state.pending_followup = None;
        }
        return;
    }

    let Some(now) = now else {
        return;
    };

    let mut spawn_request: Option<WakeRequest> = None;
    let mut schedule_timer: Option<Duration> = None;

    {
        let mut states = lock_unpoisoned(&inner.states);
        let Some(entry) = states.get_mut(&session_id) else {
            return;
        };
        if entry.in_flight {
            return;
        }
        // Re-check live listener presence synchronously right before claiming `in_flight`
        // so a listener that parked during `has_pending_messages().await` suppresses the wake.
        let active_now = inner
            .probe
            .as_ref()
            .is_some_and(|probe| probe.has_active_listener(&session_id));
        if active_now {
            if entry.followup_generation == probed_generation {
                entry.pending_followup = None;
            }
            return;
        }
        let Some(pending) = entry.pending_followup.take() else {
            return;
        };

        match evaluate_wake_eligibility(
            &pending.message,
            Some(&pending.wake_config),
            false,
            entry,
            now,
            inner.shutdown.is_cancelled(),
            inner.endpoint.as_ref(),
        ) {
            WakeDecision::Trigger(mut request) => {
                request.scrub_env_vars = sibling_secret_env_vars(
                    &inner.all_secret_env_vars,
                    pending.target_secret_env.as_deref(),
                );
                entry.in_flight = true;
                entry.last_triggered_at = Some(now);
                spawn_request = Some(request);
            }
            WakeDecision::Skip(WakeSkipReason::Cooldown) => {
                let remaining = cooldown_remaining(
                    entry.last_triggered_at,
                    pending.wake_config.cooldown_seconds,
                    now,
                );
                entry.pending_followup = Some(pending);
                if !entry.timer_scheduled {
                    entry.timer_scheduled = true;
                    schedule_timer = Some(remaining);
                }
            }
            WakeDecision::Skip(
                WakeSkipReason::ShuttingDown
                | WakeSkipReason::NoWakeCommand
                | WakeSkipReason::SyntheticMessage
                | WakeSkipReason::ActiveListener
                | WakeSkipReason::InFlight,
            ) => {}
        }
    }

    if let Some(request) = spawn_request {
        spawn_wake_task(Arc::clone(&inner), request);
    }
    if let Some(delay) = schedule_timer {
        spawn_cooldown_timer(inner, session_id, delay);
    }
}
