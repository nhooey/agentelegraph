//! OS PTY allocation, signal forwarding, broker cancellation, and async I/O loops.

use std::io::{IsTerminal, Read, Write};
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use rustix::process::{Pid, Signal, kill_process};
use rustix::termios::{OptionalActions, Termios, tcgetattr, tcsetattr};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::oneshot;

use crate::client::BrokerClient;
use crate::core::SessionId;
use crate::hooks::antigravity::{
    SurfaceKey, default_state_dir, load_conversation_state, record_surface_conversation_state,
    resolve_surface_key_from_env,
};
use crate::launch::LaunchSpec;
use crate::launch::exit_banner::{ExitBannerWatcher, PromptReadyWatcher};
use crate::util::now_unix_ms;

use super::state_machine::{
    CancelPhase, PromptPhase, PtyEffect, PtyEvent, UserInputWatcher, format_pty_prompt_payload,
    step_pty,
};
use super::{
    DEFAULT_MCP_READY_FALLBACK_TIMEOUT, ENV_MCP_READY_FALLBACK_MS, PtyCancelContext,
    PtyPromptInjection,
};

const CANCEL_HTTP_TIMEOUT: Duration = Duration::from_millis(750);
const HEALTHZ_SNAPSHOT_TIMEOUT: Duration = Duration::from_millis(500);
const MCP_READY_POLL_INTERVAL: Duration = Duration::from_millis(100);
const PROMPT_ENTER_DELAY: Duration = Duration::from_millis(50);
const READER_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);
const DEFAULT_PTY_COLS: u16 = 80;
const DEFAULT_PTY_ROWS: u16 = 24;

/// Resolves the fallback timeout for MCP-ready prompt injection, honoring
/// [`ENV_MCP_READY_FALLBACK_MS`] when set to a positive integer.
#[must_use]
pub fn resolve_mcp_ready_fallback_timeout() -> Duration {
    std::env::var(ENV_MCP_READY_FALLBACK_MS)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|&ms| ms > 0)
        .map_or(DEFAULT_MCP_READY_FALLBACK_TIMEOUT, Duration::from_millis)
}

/// Snapshots the broker's current `mcp_tools_listed_count` from `GET /healthz`.
///
/// Returns `None` if the broker is unreachable, degraded, or does not report
/// `mcp_tools_listed_count` (allowing the caller to fall back cleanly).
pub async fn snapshot_mcp_tools_listed_count(broker_addr: SocketAddr) -> Option<u64> {
    let client = BrokerClient::from_socket_addr(broker_addr, HEALTHZ_SNAPSHOT_TIMEOUT).ok()?;
    let reply = client.healthz().await.ok()?;
    if reply.is_healthy() {
        reply.body.mcp_tools_listed_count
    } else {
        None
    }
}

/// Returns `true` when both stdin and stdout are connected to interactive TTYs
/// and the PTY exit-watcher proxy should wrap `agy`.
#[must_use]
pub fn should_use_pty_proxy() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

/// RAII guard that switches outer stdin into raw mode and restores the exact
/// original `termios` attributes on drop (normal return, error, or panic).
struct RawModeGuard {
    original: Termios,
}

impl RawModeGuard {
    fn enter() -> std::io::Result<Self> {
        let stdin = std::io::stdin();
        let original = tcgetattr(&stdin).map_err(std::io::Error::from)?;
        let mut raw = original.clone();
        raw.make_raw();
        tcsetattr(&stdin, OptionalActions::Now, &raw).map_err(std::io::Error::from)?;
        Ok(Self { original })
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        let stdin = std::io::stdin();
        let _ = tcsetattr(&stdin, OptionalActions::Now, &self.original);
    }
}

fn current_pty_size() -> PtySize {
    let (cols, rows) = terminal_size::terminal_size().map_or(
        (DEFAULT_PTY_COLS, DEFAULT_PTY_ROWS),
        |(terminal_size::Width(w), terminal_size::Height(h))| (w.max(1), h.max(1)),
    );
    PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }
}

fn map_pty_io_error(
    err: impl AsRef<dyn std::error::Error + Send + Sync + 'static>,
) -> std::io::Error {
    if let Some(io_err) = err.as_ref().downcast_ref::<std::io::Error>() {
        return std::io::Error::new(io_err.kind(), io_err.to_string());
    }
    std::io::Error::other(err.as_ref().to_string())
}

fn resolve_cancel_session_id(
    ctx: &PtyCancelContext,
    conversation_id: Option<&str>,
    state_dir: Option<&Path>,
) -> Option<SessionId> {
    if let Some(conv_id) = conversation_id
        && let Some(dir) = state_dir
        && let Some(state) = load_conversation_state(dir, conv_id)
    {
        if let Some(session_id) = state.session_id {
            return Some(session_id);
        }
        if let Some(session_id) = state
            .title
            .as_deref()
            .and_then(|raw| SessionId::parse(raw).ok())
        {
            return Some(session_id);
        }
    }

    ctx.session_name
        .as_deref()
        .and_then(|raw_name| SessionId::parse(raw_name).ok())
}

/// Cancels the parked `wait_for_message` listener belonging to the launched `agy` session
/// without ever performing a workspace-wide cancellation sweep.
///
/// Resolution order:
/// 1. When the exit footer supplies a `conversation_id`, read
///    `$XDG_STATE_HOME/agentelegraph/antigravity/<conversation_id>.json` and resolve
///    cached `state.session_id`, falling back to cached `state.title`
///    (covering `--continue`/`--resume`, uncached `PostToolUse`, and mid-session `/rename`).
/// 2. Otherwise, fall back to `ctx.session_name` when set.
/// 3. If a `session_id` is resolved, call `POST /waiters/cancel` for that session alone
///    and return its cancelled count (including `0`).
/// 4. If neither source resolves a `session_id`, leave sibling workspace listeners untouched.
pub async fn cancel_agy_session_waiters(
    ctx: &PtyCancelContext,
    conversation_id: Option<&str>,
) -> usize {
    let state_dir = default_state_dir();
    cancel_agy_session_waiters_with_state_dir(ctx, conversation_id, state_dir.as_deref()).await
}

/// Variant of [`cancel_agy_session_waiters`] accepting an explicit Antigravity state
/// directory (useful for deterministic testing without mutating process environment).
pub async fn cancel_agy_session_waiters_with_state_dir(
    ctx: &PtyCancelContext,
    conversation_id: Option<&str>,
    state_dir: Option<&Path>,
) -> usize {
    let Some(session_id) = resolve_cancel_session_id(ctx, conversation_id, state_dir) else {
        return 0;
    };
    let Ok(client) = BrokerClient::from_socket_addr(ctx.broker_addr, CANCEL_HTTP_TIMEOUT) else {
        return 0;
    };
    let Ok(resp) = client.cancel_waiters_on_exit(&session_id).await else {
        return 0;
    };
    resp.body.map_or(0, |payload| payload.cancelled)
}

/// Persists the `conversation_id` observed in `agy`'s two-line exit footer into the
/// per-surface, per-workspace mapping under `state_dir` when `surface_key` is present.
pub fn record_pty_exit_surface_mapping_with_state_dir(
    ctx: &PtyCancelContext,
    conversation_id: &str,
    surface_key: Option<&SurfaceKey>,
    state_dir: Option<&Path>,
    now_ms: i64,
) -> bool {
    let (Some(skey), Some(dir)) = (surface_key, state_dir) else {
        return false;
    };
    let resolved_session_id = load_conversation_state(dir, conversation_id)
        .and_then(|state| {
            state
                .session_id
                .map(|sid| sid.as_str().to_owned())
                .or(state.title)
        })
        .or_else(|| ctx.session_name.clone());
    record_surface_conversation_state(
        dir,
        skey,
        &ctx.workspace,
        conversation_id,
        resolved_session_id.as_deref(),
        now_ms,
    )
    .ok()
    .flatten()
    .is_some()
}

fn spawn_cancel_waiters(ctx: &PtyCancelContext, conversation_id: Option<String>) {
    let ctx_clone = ctx.clone();
    tokio::spawn(async move {
        let _ = cancel_agy_session_waiters(&ctx_clone, conversation_id.as_deref()).await;
    });
}

fn forward_signal(child_pid: Option<u32>, sig: Signal) {
    if let Some(raw_pid) = child_pid
        && let Ok(signed) = i32::try_from(raw_pid)
        && let Some(pid) = Pid::from_raw(signed)
    {
        let _ = kill_process(pid, sig);
    }
}

fn exit_status_to_code(status: &portable_pty::ExitStatus) -> ExitCode {
    if status.success() {
        ExitCode::SUCCESS
    } else {
        let code = u8::try_from(status.exit_code()).unwrap_or(1);
        ExitCode::from(code.max(1))
    }
}

fn inject_prompt_into_pty(
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    user_input_seen: Arc<AtomicBool>,
    prompt: String,
) -> Option<tokio::task::JoinHandle<bool>> {
    if user_input_seen.load(Ordering::Acquire) {
        return None;
    }
    Some(tokio::spawn(async move {
        let payload = format_pty_prompt_payload(&prompt);
        let writer_for_text = Arc::clone(&writer);
        let text_ok = tokio::task::spawn_blocking(move || {
            let mut guard = writer_for_text
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if user_input_seen.load(Ordering::Acquire) {
                return false;
            }
            guard.write_all(&payload).is_ok() && guard.flush().is_ok()
        })
        .await
        .unwrap_or(false);
        if !text_ok {
            return false;
        }
        // Separate the prompt text from CR so Ink TUI treats Enter as submit rather than paste.
        tokio::time::sleep(PROMPT_ENTER_DELAY).await;
        tokio::task::spawn_blocking(move || {
            let mut guard = writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.write_all(b"\r").is_ok() && guard.flush().is_ok()
        })
        .await
        .unwrap_or(false)
    }))
}

struct PostExitDrainCtx<'a> {
    cancel_phase: CancelPhase,
    cancel_ctx: &'a PtyCancelContext,
    surface_key: Option<&'a SurfaceKey>,
    state_dir: Option<&'a Path>,
    now_ms: i64,
}

async fn drain_post_exit_banner(
    reader_done_rx: oneshot::Receiver<()>,
    banner_rx: &mut oneshot::Receiver<String>,
    ctx: PostExitDrainCtx<'_>,
) -> usize {
    let _ = tokio::time::timeout(READER_DRAIN_TIMEOUT, reader_done_rx).await;
    let Ok(conv_id) = banner_rx.try_recv() else {
        return 0;
    };
    if !ctx.cancel_phase.has_recorded_surface() {
        record_pty_exit_surface_mapping_with_state_dir(
            ctx.cancel_ctx,
            &conv_id,
            ctx.surface_key,
            ctx.state_dir,
            ctx.now_ms,
        );
    }
    if ctx.cancel_phase.is_armed() {
        cancel_agy_session_waiters_with_state_dir(ctx.cancel_ctx, Some(&conv_id), ctx.state_dir)
            .await
    } else {
        0
    }
}

fn spawn_mcp_ready_poller(
    broker_addr: SocketAddr,
    baseline: u64,
    ready_tx: oneshot::Sender<()>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let Ok(client) = BrokerClient::from_socket_addr(broker_addr, HEALTHZ_SNAPSHOT_TIMEOUT)
        else {
            return;
        };
        let mut interval = tokio::time::interval(MCP_READY_POLL_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            if let Ok(reply) = client.healthz().await
                && reply.is_healthy()
                && reply
                    .body
                    .mcp_tools_listed_count
                    .is_some_and(|count| count > baseline)
            {
                let _ = ready_tx.send(());
                return;
            }
        }
    })
}

/// Spawns `spec` inside a PTY, forwards interactive terminal I/O and `SIGWINCH`,
/// optionally injects the registration prompt once `agy`'s TUI is ready and
/// MCP `tools/list` has incremented past baseline (or after the fallback timeout),
/// watches for `agy`'s exit banner or `SIGTERM`/`SIGHUP` to cancel the session's
/// parked waiter, restores outer `termios`, and returns `agy`'s exit code.
pub async fn run_pty_launch(
    spec: &LaunchSpec,
    cancel_ctx: PtyCancelContext,
    prompt_injection: Option<PtyPromptInjection>,
) -> std::io::Result<ExitCode> {
    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(current_pty_size())
        .map_err(map_pty_io_error)?;

    let mut cmd = CommandBuilder::new(&spec.program);
    cmd.args(&spec.args);
    cmd.cwd(&cancel_ctx.workspace);
    for (key, value) in &spec.env {
        cmd.env(key, value);
    }

    let mut child = pair.slave.spawn_command(cmd).map_err(map_pty_io_error)?;
    // Close the slave side in the parent immediately so master reads hit EOF when child exits.
    drop(pair.slave);

    let child_pid = child.process_id();
    let mut reader = pair.master.try_clone_reader().map_err(map_pty_io_error)?;
    let writer = Arc::new(Mutex::new(
        pair.master.take_writer().map_err(map_pty_io_error)?,
    ));

    let _raw_mode_guard = if std::io::stdin().is_terminal() {
        Some(RawModeGuard::enter()?)
    } else {
        None
    };

    let (banner_tx, mut banner_rx) = oneshot::channel::<String>();
    let (prompt_ready_tx, mut prompt_ready_rx) = oneshot::channel::<()>();
    let (mcp_ready_tx, mut mcp_ready_rx) = oneshot::channel::<()>();
    let (user_input_tx, mut user_input_rx) = oneshot::channel::<()>();
    let (reader_done_tx, reader_done_rx) = oneshot::channel::<()>();
    let user_input_seen = Arc::new(AtomicBool::new(false));

    let watch_prompt = prompt_injection.is_some();
    std::thread::Builder::new()
        .name("agy-pty-reader".to_owned())
        .spawn(move || {
            let mut exit_watcher = ExitBannerWatcher::default();
            let mut prompt_watcher = watch_prompt.then(PromptReadyWatcher::default);
            let mut banner_tx = Some(banner_tx);
            let mut prompt_ready_tx = watch_prompt.then_some(prompt_ready_tx);
            let mut buf = [0u8; 4096];
            let stdout = std::io::stdout();
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let chunk = &buf[..n];
                        {
                            let mut out = stdout.lock();
                            let _ = out.write_all(chunk);
                            let _ = out.flush();
                        }
                        if let Some(ref mut pw) = prompt_watcher
                            && pw.feed(chunk)
                            && let Some(tx) = prompt_ready_tx.take()
                        {
                            let _ = tx.send(());
                        }
                        if let Some(conversation_id) = exit_watcher.feed(chunk)
                            && let Some(tx) = banner_tx.take()
                        {
                            let _ = tx.send(conversation_id);
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            let _ = reader_done_tx.send(());
        })?;

    let stdin_writer = Arc::clone(&writer);
    let stdin_user_input_seen = Arc::clone(&user_input_seen);
    std::thread::Builder::new()
        .name("agy-pty-stdin".to_owned())
        .spawn(move || {
            let mut stdin = std::io::stdin();
            let mut buf = [0u8; 1024];
            let mut input_watcher = watch_prompt.then(UserInputWatcher::new);
            let mut user_input_tx = watch_prompt.then_some(user_input_tx);
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let chunk = &buf[..n];
                        let detected_user_input = input_watcher
                            .as_mut()
                            .is_some_and(|watcher| watcher.feed(chunk));
                        let write_ok = {
                            let mut guard = stdin_writer
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            if detected_user_input {
                                stdin_user_input_seen.store(true, Ordering::Release);
                            }
                            guard.write_all(chunk).is_ok() && guard.flush().is_ok()
                        };
                        if detected_user_input && let Some(tx) = user_input_tx.take() {
                            let _ = tx.send(());
                        }
                        if !write_ok {
                            break;
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        })?;

    let (exit_tx, mut exit_rx) = oneshot::channel::<std::io::Result<portable_pty::ExitStatus>>();
    tokio::task::spawn_blocking(move || {
        let _ = exit_tx.send(child.wait());
    });

    let mut sigwinch = signal(SignalKind::window_change())?;
    let mut sigterm = signal(SignalKind::terminate())?;
    let mut sighup = signal(SignalKind::hangup())?;

    let mut prompt_phase = PromptPhase::from_injection(prompt_injection.as_ref());
    let mut cancel_phase = CancelPhase::Armed;
    let (fallback_timeout, mut mcp_poll_handle) = match prompt_injection {
        Some(cfg) => {
            let handle = spawn_mcp_ready_poller(
                cancel_ctx.broker_addr,
                cfg.baseline_tools_listed,
                mcp_ready_tx,
            );
            (cfg.fallback_timeout, Some(handle))
        }
        None => {
            drop(mcp_ready_tx);
            (DEFAULT_MCP_READY_FALLBACK_TIMEOUT, None)
        }
    };
    let surface_key = resolve_surface_key_from_env();
    let state_dir = default_state_dir();

    let mut fallback_sleep: Option<Pin<Box<tokio::time::Sleep>>> = None;
    let mut banner_open = true;

    let exit_result = loop {
        let event = tokio::select! {
            biased;
            res = &mut exit_rx => {
                break res.unwrap_or_else(|_| Err(std::io::Error::other("child wait task dropped")));
            }
            _ = &mut user_input_rx, if prompt_phase.is_waiting() => Some(PtyEvent::UserInput),
            _ = &mut prompt_ready_rx, if prompt_phase.wants_tui_ready() => Some(PtyEvent::TuiReady),
            _ = &mut mcp_ready_rx, if prompt_phase.wants_mcp_ready() => Some(PtyEvent::McpReady),
            () = async {
                if let Some(sleep) = fallback_sleep.as_mut() {
                    sleep.as_mut().await;
                }
            }, if fallback_sleep.is_some() => Some(PtyEvent::FallbackExpired),
            res = &mut banner_rx, if banner_open && cancel_phase.is_armed() => {
                banner_open = false;
                res.ok().map(|conversation_id| PtyEvent::ExitBanner { conversation_id })
            }
            Some(()) = sigwinch.recv() => Some(PtyEvent::SigWinch),
            Some(()) = sigterm.recv() => Some(PtyEvent::SigTerm),
            Some(()) = sighup.recv() => Some(PtyEvent::SigHup),
        };
        let Some(event) = event else {
            continue;
        };

        let (next_prompt, next_cancel, effects) = step_pty(prompt_phase, cancel_phase, event);
        prompt_phase = next_prompt;
        cancel_phase = next_cancel;

        for effect in effects {
            match effect {
                PtyEffect::StartFallbackTimer => {
                    fallback_sleep = Some(Box::pin(tokio::time::sleep(fallback_timeout)));
                }
                PtyEffect::CancelFallbackTimer => {
                    fallback_sleep = None;
                }
                PtyEffect::AbortMcpPoller => {
                    if let Some(handle) = mcp_poll_handle.take() {
                        handle.abort();
                    }
                }
                PtyEffect::InjectPrompt(prompt) => {
                    let _ = inject_prompt_into_pty(
                        Arc::clone(&writer),
                        Arc::clone(&user_input_seen),
                        prompt,
                    );
                }
                PtyEffect::TriggerCancel { conversation_id } => {
                    if let Some(conv_id) = conversation_id.as_deref() {
                        record_pty_exit_surface_mapping_with_state_dir(
                            &cancel_ctx,
                            conv_id,
                            surface_key.as_ref(),
                            state_dir.as_deref(),
                            now_unix_ms(),
                        );
                    }
                    spawn_cancel_waiters(&cancel_ctx, conversation_id);
                }
                PtyEffect::ForwardSignal(sig) => {
                    forward_signal(child_pid, sig);
                }
                PtyEffect::ResizePty => {
                    let _ = pair.master.resize(current_pty_size());
                }
            }
        }
    };

    if let Some(handle) = mcp_poll_handle.take() {
        handle.abort();
    }

    // Give the reader thread a brief window to flush final output (e.g. exit banner),
    // recording the surface mapping and cancelling any still-parked waiter if exit_rx
    // won `tokio::select!` before `banner_rx` was polled.
    let _ = drain_post_exit_banner(
        reader_done_rx,
        &mut banner_rx,
        PostExitDrainCtx {
            cancel_phase,
            cancel_ctx: &cancel_ctx,
            surface_key: surface_key.as_ref(),
            state_dir: state_dir.as_deref(),
            now_ms: now_unix_ms(),
        },
    )
    .await;
    drop(pair.master);
    drop(_raw_mode_guard);

    let status = exit_result?;
    Ok(exit_status_to_code(&status))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::collections::BTreeMap;

    use tokio::net::TcpListener;
    use tokio_util::sync::CancellationToken;

    use crate::broker::BrokerService;
    use crate::config::{FlagOverrides, load_config};
    use crate::protocol::mcp::{RegisterParams, WaitForMessageParams};
    use crate::server::build_router;
    use crate::storage::InMemoryStore;

    use super::*;

    async fn register_and_park(
        broker: &BrokerService,
        session_id: &str,
        vendor: &str,
        workspace: &Path,
    ) -> tokio::task::JoinHandle<bool> {
        let reg = broker
            .register(
                RegisterParams {
                    session_id: Some(session_id.to_owned()),
                    vendor: vendor.to_owned(),
                    workspace: workspace.to_string_lossy().into_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: None,
                    include_recent_messages: None,
                },
                None,
                None,
            )
            .await
            .unwrap();
        let broker_clone = broker.clone();
        let sid = session_id.to_owned();
        let secret = reg.session_secret;
        tokio::spawn(async move {
            let (_, resp) = broker_clone
                .wait_for_message(
                    WaitForMessageParams {
                        session_id: Some(sid),
                        session_secret: Some(secret),
                        timeout_seconds: Some(-1),
                        vendor: None,
                        workspace: None,
                        description: None,
                        mode: None,
                    },
                    None,
                    None,
                    CancellationToken::new(),
                )
                .await
                .unwrap();
            resp.cancelled
        })
    }

    #[tokio::test]
    async fn cancel_agy_session_waiters_scopes_to_conversation_or_session_and_never_sweeps_workspace()
     {
        use crate::hooks::antigravity::{ConversationStateUpdate, update_conversation_state};

        let ws_a = tempfile::tempdir().unwrap();
        let ws_b = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();

        let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
            .unwrap()
            .config;
        let broker = BrokerService::new(
            Box::new(InMemoryStore::new()),
            config.sessions.clone(),
            config.display.clone(),
        );

        let agy_named = register_and_park(&broker, "agy-named", "antigravity", ws_a.path()).await;
        let agy_resumed =
            register_and_park(&broker, "agy-resumed", "antigravity", ws_a.path()).await;
        let agy_renamed =
            register_and_park(&broker, "agy-renamed", "antigravity", ws_a.path()).await;
        let agy_sibling =
            register_and_park(&broker, "agy-sibling", "antigravity", ws_a.path()).await;
        let agy_other_ws =
            register_and_park(&broker, "agy-other-ws", "antigravity", ws_b.path()).await;
        let codex_same_ws = register_and_park(&broker, "codex-same", "codex", ws_a.path()).await;

        // Persist cached conversation_id -> session_id mappings for resumed and renamed sessions.
        update_conversation_state(
            state_dir.path(),
            "conv-resumed",
            ConversationStateUpdate {
                title: Some("agy-resumed"),
                session_id: Some("agy-resumed"),
                session_secret: Some("sec-resumed"),
                ..ConversationStateUpdate::default()
            },
            1_000,
        )
        .unwrap();
        update_conversation_state(
            state_dir.path(),
            "conv-renamed",
            ConversationStateUpdate {
                title: Some("agy-renamed"),
                session_id: Some("agy-renamed"),
                session_secret: Some("sec-renamed"),
                ..ConversationStateUpdate::default()
            },
            1_000,
        )
        .unwrap();

        tokio::time::sleep(Duration::from_millis(40)).await;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(broker.clone(), &config);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        // 1. Explicit session_name (no cached conversation_id) cancels ONLY that session.
        let cancelled = cancel_agy_session_waiters_with_state_dir(
            &PtyCancelContext {
                broker_addr: addr,
                workspace: ws_a.path().to_path_buf(),
                session_name: Some("agy-named".to_owned()),
            },
            Some("conv-uncached"),
            Some(state_dir.path()),
        )
        .await;
        assert_eq!(cancelled, 1);
        assert!(
            tokio::time::timeout(Duration::from_secs(2), agy_named)
                .await
                .unwrap()
                .unwrap()
        );
        assert!(!agy_resumed.is_finished());
        assert!(!agy_renamed.is_finished());
        assert!(!agy_sibling.is_finished());
        assert!(!agy_other_ws.is_finished());
        assert!(!codex_same_ws.is_finished());

        // 2. Named exit with cancelled == 0 (e.g. idle or already unparked) MUST NOT
        //    fall back to cancelling sibling antigravity waiters in the same workspace.
        let cancelled_zero = cancel_agy_session_waiters_with_state_dir(
            &PtyCancelContext {
                broker_addr: addr,
                workspace: ws_a.path().to_path_buf(),
                session_name: Some("agy-named".to_owned()),
            },
            None,
            Some(state_dir.path()),
        )
        .await;
        assert_eq!(cancelled_zero, 0);
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(!agy_resumed.is_finished());
        assert!(!agy_renamed.is_finished());
        assert!(!agy_sibling.is_finished());

        // 3. `--continue` (session_name: None) with cached conversation_id cancels ONLY
        //    the mapped session and preserves sibling waiters in ws_a.
        let cancelled_resumed = cancel_agy_session_waiters_with_state_dir(
            &PtyCancelContext {
                broker_addr: addr,
                workspace: ws_a.path().to_path_buf(),
                session_name: None,
            },
            Some("conv-resumed"),
            Some(state_dir.path()),
        )
        .await;
        assert_eq!(cancelled_resumed, 1);
        assert!(
            tokio::time::timeout(Duration::from_secs(2), agy_resumed)
                .await
                .unwrap()
                .unwrap()
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(!agy_renamed.is_finished());
        assert!(!agy_sibling.is_finished());

        // 4. Mid-session `/rename`: cached conversation_id overrides stale initial session_name
        //    and cancels ONLY the renamed session.
        let cancelled_renamed = cancel_agy_session_waiters_with_state_dir(
            &PtyCancelContext {
                broker_addr: addr,
                workspace: ws_a.path().to_path_buf(),
                session_name: Some("agy-old-initial-name".to_owned()),
            },
            Some("conv-renamed"),
            Some(state_dir.path()),
        )
        .await;
        assert_eq!(cancelled_renamed, 1);
        assert!(
            tokio::time::timeout(Duration::from_secs(2), agy_renamed)
                .await
                .unwrap()
                .unwrap()
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(!agy_sibling.is_finished());

        // 5. No session_name and no cached conversation_id (e.g. SIGTERM/SIGHUP on `--continue`
        //    or uncached conversation) leaves sibling waiters untouched.
        for conv_id in [None, Some("conv-missing")] {
            let cancelled_none = cancel_agy_session_waiters_with_state_dir(
                &PtyCancelContext {
                    broker_addr: addr,
                    workspace: ws_a.path().to_path_buf(),
                    session_name: None,
                },
                conv_id,
                Some(state_dir.path()),
            )
            .await;
            assert_eq!(cancelled_none, 0);
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(!agy_sibling.is_finished());
        assert!(!agy_other_ws.is_finished());
        assert!(!codex_same_ws.is_finished());

        broker.cancel_all_waiters();
        let _ = tokio::time::timeout(Duration::from_secs(2), agy_sibling).await;
        let _ = tokio::time::timeout(Duration::from_secs(2), agy_other_ws).await;
        let _ = tokio::time::timeout(Duration::from_secs(2), codex_same_ws).await;
        server.abort();
    }

    #[test]
    fn record_pty_exit_surface_mapping_persists_with_cached_or_fallback_session_id() {
        use crate::hooks::antigravity::{
            load_surface_conversation_state, record_registration_credentials,
        };

        let ws = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let addr: SocketAddr = "127.0.0.1:1".parse().unwrap();

        // 1. No surface_key -> no-op.
        let ctx_named = PtyCancelContext {
            broker_addr: addr,
            workspace: ws.path().to_path_buf(),
            session_name: Some("agy-initial".to_owned()),
        };
        assert!(!record_pty_exit_surface_mapping_with_state_dir(
            &ctx_named,
            "conv-exit-1",
            None,
            Some(state_dir.path()),
            1_000,
        ));

        let cmux_77 = SurfaceKey::Cmux("surface:77".to_owned());

        // 2. With surface_key and no conversation cache, falls back to ctx.session_name.
        assert!(record_pty_exit_surface_mapping_with_state_dir(
            &ctx_named,
            "conv-exit-1",
            Some(&cmux_77),
            Some(state_dir.path()),
            2_000,
        ));
        let rec = load_surface_conversation_state(state_dir.path(), &cmux_77, ws.path()).unwrap();
        assert_eq!(rec.conversation_id, "conv-exit-1");
        assert_eq!(
            rec.session_id.as_ref().map(SessionId::as_str),
            Some("agy-initial")
        );

        // 3. When conversation cache has a registered session_id (e.g. after /rename), it wins.
        record_registration_credentials(
            state_dir.path(),
            "conv-exit-2",
            "agy-renamed",
            "sec-2",
            2_500,
        )
        .unwrap();
        assert!(record_pty_exit_surface_mapping_with_state_dir(
            &ctx_named,
            "conv-exit-2",
            Some(&cmux_77),
            Some(state_dir.path()),
            3_000,
        ));
        let rec2 = load_surface_conversation_state(state_dir.path(), &cmux_77, ws.path()).unwrap();
        assert_eq!(rec2.conversation_id, "conv-exit-2");
        assert_eq!(
            rec2.session_id.as_ref().map(SessionId::as_str),
            Some("agy-renamed")
        );
    }

    #[tokio::test]
    async fn inject_prompt_into_pty_writes_bracketed_multiline_prompt_and_cr() {
        struct SharedBuf(Arc<Mutex<Vec<u8>>>);

        impl Write for SharedBuf {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
        let writer: Arc<Mutex<Box<dyn Write + Send>>> =
            Arc::new(Mutex::new(Box::new(SharedBuf(Arc::clone(&captured)))));
        let user_input_seen = Arc::new(AtomicBool::new(false));
        let prompt = "/agentelegraph register as \"peer\"\n> (hint)";

        let handle = inject_prompt_into_pty(writer, user_input_seen, prompt.to_owned())
            .expect("injection must spawn when no user input was observed");
        assert!(handle.await.unwrap());

        let mut expected = format_pty_prompt_payload(prompt);
        expected.push(b'\r');
        assert_eq!(*captured.lock().unwrap(), expected);
    }

    #[test]
    fn resolve_cancel_session_id_prefers_session_id_then_title_then_ctx_name() {
        use crate::hooks::antigravity::{
            ConversationStateUpdate, record_conversation_title, update_conversation_state,
        };

        let ws = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let addr: SocketAddr = "127.0.0.1:1".parse().unwrap();

        // 1. Both session_id and title cached -> session_id wins.
        update_conversation_state(
            state_dir.path(),
            "conv-both",
            ConversationStateUpdate {
                title: Some("cached-title"),
                session_id: Some("cached-sid"),
                session_secret: None,
                ..ConversationStateUpdate::default()
            },
            1_000,
        )
        .unwrap();
        let ctx_none = PtyCancelContext {
            broker_addr: addr,
            workspace: ws.path().to_path_buf(),
            session_name: None,
        };
        assert_eq!(
            resolve_cancel_session_id(&ctx_none, Some("conv-both"), Some(state_dir.path()))
                .as_ref()
                .map(SessionId::as_str),
            Some("cached-sid")
        );

        // 2. Only title cached (PostToolUse uncached) -> title wins even when ctx.session_name is None or stale.
        record_conversation_title(state_dir.path(), "conv-title-only", "resumed-title", 2_000)
            .unwrap();
        assert_eq!(
            resolve_cancel_session_id(&ctx_none, Some("conv-title-only"), Some(state_dir.path()))
                .as_ref()
                .map(SessionId::as_str),
            Some("resumed-title")
        );
        let ctx_stale = PtyCancelContext {
            broker_addr: addr,
            workspace: ws.path().to_path_buf(),
            session_name: Some("stale-name".to_owned()),
        };
        assert_eq!(
            resolve_cancel_session_id(&ctx_stale, Some("conv-title-only"), Some(state_dir.path()))
                .as_ref()
                .map(SessionId::as_str),
            Some("resumed-title")
        );

        // 3. No cached state -> falls back to ctx.session_name, or None when absent.
        assert_eq!(
            resolve_cancel_session_id(&ctx_stale, Some("conv-missing"), Some(state_dir.path()))
                .as_ref()
                .map(SessionId::as_str),
            Some("stale-name")
        );
        assert_eq!(
            resolve_cancel_session_id(&ctx_none, Some("conv-missing"), Some(state_dir.path())),
            None
        );
    }

    #[tokio::test]
    async fn cancel_and_post_exit_drain_cancel_resumed_session_via_title_fallback() {
        use crate::hooks::antigravity::{
            load_surface_conversation_state, record_conversation_title,
        };

        let ws = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();

        let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
            .unwrap()
            .config;
        let broker = BrokerService::new(
            Box::new(InMemoryStore::new()),
            config.sessions.clone(),
            config.display.clone(),
        );

        let resumed_waiter =
            register_and_park(&broker, "resumed-title-peer", "antigravity", ws.path()).await;
        let sibling_waiter =
            register_and_park(&broker, "sibling-peer", "antigravity", ws.path()).await;
        record_conversation_title(
            state_dir.path(),
            "conv-resumed-title",
            "resumed-title-peer",
            1_000,
        )
        .unwrap();

        tokio::time::sleep(Duration::from_millis(40)).await;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(broker.clone(), &config);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let ctx = PtyCancelContext {
            broker_addr: addr,
            workspace: ws.path().to_path_buf(),
            session_name: None,
        };

        // Simulate `exit_rx` winning `tokio::select!` while `cancel_phase` is still `Armed`
        // and the reader thread has already delivered the exit banner onto `banner_rx`.
        let (banner_tx, mut banner_rx) = oneshot::channel::<String>();
        let (reader_done_tx, reader_done_rx) = oneshot::channel::<()>();
        banner_tx.send("conv-resumed-title".to_owned()).unwrap();
        reader_done_tx.send(()).unwrap();

        let drain_surface = SurfaceKey::Cmux("surface:drain-1".to_owned());
        let cancelled = drain_post_exit_banner(
            reader_done_rx,
            &mut banner_rx,
            PostExitDrainCtx {
                cancel_phase: CancelPhase::Armed,
                cancel_ctx: &ctx,
                surface_key: Some(&drain_surface),
                state_dir: Some(state_dir.path()),
                now_ms: 5_000,
            },
        )
        .await;
        assert_eq!(cancelled, 1);
        assert!(
            tokio::time::timeout(Duration::from_secs(2), resumed_waiter)
                .await
                .unwrap()
                .unwrap()
        );

        // Surface mapping was also recorded with the title-derived session_id.
        let surface =
            load_surface_conversation_state(state_dir.path(), &drain_surface, ws.path()).unwrap();
        assert_eq!(surface.conversation_id, "conv-resumed-title");
        assert_eq!(
            surface.session_id.as_ref().map(SessionId::as_str),
            Some("resumed-title-peer")
        );

        // Sibling waiter in the same workspace remains untouched.
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(!sibling_waiter.is_finished());

        // When `CancelPhase::Triggered { recorded_surface: true }` is already reached,
        // post-exit drain must NOT cancel again.
        let (banner_tx2, mut banner_rx2) = oneshot::channel::<String>();
        let (reader_done_tx2, reader_done_rx2) = oneshot::channel::<()>();
        banner_tx2.send("conv-resumed-title".to_owned()).unwrap();
        reader_done_tx2.send(()).unwrap();
        let fired_cancelled = drain_post_exit_banner(
            reader_done_rx2,
            &mut banner_rx2,
            PostExitDrainCtx {
                cancel_phase: CancelPhase::Triggered {
                    recorded_surface: true,
                },
                cancel_ctx: &ctx,
                surface_key: Some(&drain_surface),
                state_dir: Some(state_dir.path()),
                now_ms: 6_000,
            },
        )
        .await;
        assert_eq!(fired_cancelled, 0);

        // When `CancelPhase::Triggered { recorded_surface: false }` (e.g. SIGTERM before banner),
        // post-exit drain still records the surface mapping without re-cancelling waiters.
        let drain_surface_2 = SurfaceKey::Cmux("surface:drain-2".to_owned());
        let (banner_tx3, mut banner_rx3) = oneshot::channel::<String>();
        let (reader_done_tx3, reader_done_rx3) = oneshot::channel::<()>();
        banner_tx3.send("conv-resumed-title".to_owned()).unwrap();
        reader_done_tx3.send(()).unwrap();
        let sigterm_cancelled = drain_post_exit_banner(
            reader_done_rx3,
            &mut banner_rx3,
            PostExitDrainCtx {
                cancel_phase: CancelPhase::Triggered {
                    recorded_surface: false,
                },
                cancel_ctx: &ctx,
                surface_key: Some(&drain_surface_2),
                state_dir: Some(state_dir.path()),
                now_ms: 7_000,
            },
        )
        .await;
        assert_eq!(sigterm_cancelled, 0);
        let surface_after_sigterm =
            load_surface_conversation_state(state_dir.path(), &drain_surface_2, ws.path()).unwrap();
        assert_eq!(surface_after_sigterm.conversation_id, "conv-resumed-title");

        broker.cancel_all_waiters();
        let _ = tokio::time::timeout(Duration::from_secs(2), sibling_waiter).await;
        server.abort();
    }

    #[tokio::test]
    async fn inject_prompt_into_pty_writes_nothing_when_user_input_already_seen() {
        #[derive(Clone, Default)]
        struct SharedBuf(Arc<Mutex<Vec<u8>>>);
        impl Write for SharedBuf {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let buf = SharedBuf::default();
        let writer: Arc<Mutex<Box<dyn Write + Send>>> = Arc::new(Mutex::new(Box::new(buf.clone())));
        let user_input_seen = Arc::new(AtomicBool::new(true));

        let handle = inject_prompt_into_pty(
            Arc::clone(&writer),
            Arc::clone(&user_input_seen),
            "/agentelegraph register".to_owned(),
        );
        assert!(handle.is_none());
        assert!(buf.0.lock().unwrap().is_empty());

        // When user_input_seen is false, injection writes the prompt followed by CR.
        user_input_seen.store(false, Ordering::Release);
        let handle = inject_prompt_into_pty(
            writer,
            user_input_seen,
            "/agentelegraph register".to_owned(),
        )
        .unwrap();
        assert!(handle.await.unwrap());
        assert_eq!(
            buf.0.lock().unwrap().as_slice(),
            b"/agentelegraph register\r"
        );
    }
}
