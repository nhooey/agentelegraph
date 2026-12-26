//! OS PTY allocation, signal forwarding, prompt injection, and async I/O loops.

use std::io::{IsTerminal, Read, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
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
use crate::hooks::antigravity::{default_state_dir, resolve_surface_key_from_env};
use crate::launch::LaunchSpec;
use crate::launch::exit_banner::{ExitBannerWatcher, PromptReadyWatcher};
use crate::util::now_unix_ms;

use super::cancel::{
    PostExitDrainCtx, await_cancel_handle, drain_post_exit_banner,
    record_pty_exit_surface_mapping_with_state_dir, spawn_cancel_waiters,
};
use super::state_machine::{
    CancelPhase, PromptPhase, PtyEffect, PtyEvent, UserInputWatcher, format_pty_prompt_payload,
    step_pty,
};
use super::{
    DEFAULT_MCP_READY_FALLBACK_TIMEOUT, ENV_MCP_READY_FALLBACK_MS, PromptOrigin, PtyCancelContext,
    PtyPromptInjection,
};

const HEALTHZ_SNAPSHOT_TIMEOUT: Duration = Duration::from_millis(500);
const MCP_READY_POLL_INTERVAL: Duration = Duration::from_millis(100);
const PROMPT_ENTER_DELAY: Duration = Duration::from_millis(50);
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

pub(super) fn inject_prompt_into_pty(
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    user_input_seen: Arc<AtomicBool>,
    prompt: String,
    origin: PromptOrigin,
) -> Option<tokio::task::JoinHandle<bool>> {
    let cancel_on_user_input = origin == PromptOrigin::AutoRegister;
    if cancel_on_user_input && user_input_seen.load(Ordering::Acquire) {
        return None;
    }
    Some(tokio::spawn(async move {
        let payload = format_pty_prompt_payload(&prompt);
        let writer_for_text = Arc::clone(&writer);
        let input_for_text = Arc::clone(&user_input_seen);
        let text_ok = tokio::task::spawn_blocking(move || {
            let mut guard = writer_for_text
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if cancel_on_user_input && input_for_text.load(Ordering::Acquire) {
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
        if cancel_on_user_input && user_input_seen.load(Ordering::Acquire) {
            return false;
        }
        tokio::task::spawn_blocking(move || {
            let mut guard = writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if cancel_on_user_input && user_input_seen.load(Ordering::Acquire) {
                return false;
            }
            guard.write_all(b"\r").is_ok() && guard.flush().is_ok()
        })
        .await
        .unwrap_or(false)
    }))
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
    run_pty_launch_with_state_dir(spec, cancel_ctx, prompt_injection, default_state_dir()).await
}

pub(super) async fn run_pty_launch_with_state_dir(
    spec: &LaunchSpec,
    cancel_ctx: PtyCancelContext,
    prompt_injection: Option<PtyPromptInjection>,
    state_dir: Option<PathBuf>,
) -> std::io::Result<ExitCode> {
    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(current_pty_size())
        .map_err(map_pty_io_error)?;

    let mut cmd = CommandBuilder::new(&spec.program);
    cmd.args(&spec.args);
    cmd.cwd(&cancel_ctx.workspace);
    for key in &spec.env_remove {
        cmd.env_remove(key);
    }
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
    let watch_user_input = prompt_injection
        .as_ref()
        .is_some_and(|cfg| cfg.origin == PromptOrigin::AutoRegister);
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
            let mut input_watcher = watch_user_input.then(UserInputWatcher::new);
            let mut user_input_tx = watch_user_input.then_some(user_input_tx);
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

    let has_session_name = cancel_ctx
        .session_name
        .as_deref()
        .is_some_and(|raw| SessionId::parse(raw).is_ok());
    let mut prompt_phase = PromptPhase::from_injection(prompt_injection.as_ref());
    let mut cancel_phase = CancelPhase::new(has_session_name);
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

    let mut fallback_sleep: Option<Pin<Box<tokio::time::Sleep>>> = None;
    let mut prompt_inject_handle: Option<tokio::task::JoinHandle<bool>> = None;
    let mut cancel_task: Option<tokio::task::JoinHandle<usize>> = None;
    let mut banner_open = true;
    let mut user_input_open = watch_user_input;

    let exit_result = loop {
        let event = tokio::select! {
            biased;
            res = &mut exit_rx => {
                break res.unwrap_or_else(|_| Err(std::io::Error::other("child wait task dropped")));
            }
            res = &mut user_input_rx, if user_input_open && (prompt_phase.cancels_on_user_input() || prompt_inject_handle.is_some()) => {
                user_input_open = false;
                if res.is_ok() {
                    if let Some(handle) = prompt_inject_handle.take() {
                        handle.abort();
                    }
                    Some(PtyEvent::UserInput)
                } else {
                    None
                }
            }
            _ = &mut prompt_ready_rx, if prompt_phase.wants_tui_ready() => Some(PtyEvent::TuiReady),
            _ = &mut mcp_ready_rx, if prompt_phase.wants_mcp_ready() => Some(PtyEvent::McpReady),
            () = async {
                if let Some(sleep) = fallback_sleep.as_mut() {
                    sleep.as_mut().await;
                }
            }, if fallback_sleep.is_some() => Some(PtyEvent::FallbackExpired),
            res = &mut banner_rx, if banner_open && !cancel_phase.has_cancelled_session() => {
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
                PtyEffect::InjectPrompt { prompt, origin } => {
                    prompt_inject_handle = inject_prompt_into_pty(
                        Arc::clone(&writer),
                        Arc::clone(&user_input_seen),
                        prompt,
                        origin,
                    );
                }
                PtyEffect::TriggerCancel { conversation_id } => {
                    if let Some(handle) = prompt_inject_handle.take() {
                        handle.abort();
                    }
                    if let Some(conv_id) = conversation_id.as_deref() {
                        record_pty_exit_surface_mapping_with_state_dir(
                            &cancel_ctx,
                            conv_id,
                            surface_key.as_ref(),
                            state_dir.as_deref(),
                            now_unix_ms(),
                        );
                    }
                    cancel_task = Some(spawn_cancel_waiters(
                        &cancel_ctx,
                        conversation_id,
                        state_dir.clone(),
                    ));
                }
                PtyEffect::ForwardSignal(sig) => {
                    if let Some(handle) = prompt_inject_handle.take() {
                        handle.abort();
                    }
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
    if let Some(handle) = prompt_inject_handle.take() {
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
    if let Some(handle) = cancel_task.take() {
        let _ = await_cancel_handle(handle).await;
    }
    drop(pair.master);
    drop(_raw_mode_guard);

    let status = exit_result?;
    Ok(exit_status_to_code(&status))
}
