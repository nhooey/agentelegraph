//! Safe Unix PTY proxy for `agentelegraph launch agy`.
//!
//! Antigravity CLI (`agy`) awaits in-flight `background: always` MCP tool calls
//! (`wait_for_message(timeout_seconds: -1)`) on `/exit` and `Ctrl+D Ctrl+D`
//! before sending `DELETE /mcp` or firing any hook. Wrapping `agy` in a PTY
//! lets `agentelegraph launch` detect `agy`'s immediate exit banner
//! (`Resume with -c (or command below):`) — as well as `SIGTERM`/`SIGHUP` —
//! and call `POST /waiters/cancel` for this session so `agy` exits cleanly
//! in milliseconds while preserving infinite `listen` mode.

use std::io::{IsTerminal, Read, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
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
use crate::launch::LaunchSpec;
use crate::launch::exit_banner::{ExitBannerWatcher, PromptReadyWatcher};
use crate::protocol::http::CancelTarget;

const CANCEL_HTTP_TIMEOUT: Duration = Duration::from_millis(750);
const HEALTHZ_SNAPSHOT_TIMEOUT: Duration = Duration::from_millis(500);
const MCP_READY_POLL_INTERVAL: Duration = Duration::from_millis(100);
const PROMPT_ENTER_DELAY: Duration = Duration::from_millis(50);
const READER_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);
const DEFAULT_PTY_COLS: u16 = 80;
const DEFAULT_PTY_ROWS: u16 = 24;

/// Default maximum time to wait after `agy`'s TUI prompt is ready before injecting
/// the registration prompt even if `mcp_tools_listed_count` has not incremented.
pub const DEFAULT_MCP_READY_FALLBACK_TIMEOUT: Duration = Duration::from_secs(5);

/// Optional environment variable overriding [`DEFAULT_MCP_READY_FALLBACK_TIMEOUT`] in milliseconds.
pub const ENV_MCP_READY_FALLBACK_MS: &str = "AGENTELEGRAPH_MCP_READY_FALLBACK_MS";

/// Context needed by the PTY proxy to cancel the launched `agy` session's
/// parked `wait_for_message` listener on exit.
#[derive(Debug, Clone)]
pub struct PtyCancelContext {
    pub broker_addr: SocketAddr,
    pub workspace: PathBuf,
    pub session_name: Option<String>,
}

/// Configuration for deterministic post-`tools/list` prompt injection into `agy`'s PTY.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtyPromptInjection {
    pub prompt: String,
    pub baseline_tools_listed: u64,
    pub fallback_timeout: Duration,
}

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

fn canonicalize_lossy(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn workspaces_match(session_workspace: &str, canonical_target: &Path, raw_target: &Path) -> bool {
    let trimmed = session_workspace.trim();
    if trimmed.is_empty() {
        return false;
    }
    let candidate = Path::new(trimmed);
    if candidate == raw_target || candidate == canonical_target {
        return true;
    }
    std::fs::canonicalize(candidate)
        .map(|canon| canon == canonical_target)
        .unwrap_or(false)
}

/// Cancels parked `wait_for_message` listener(s) belonging to the launched `agy` session.
///
/// Strategy:
/// 1. If `ctx.session_name` was provided (explicit `--name` or non-resume default),
///    try cancelling that exact `session_id` first. If it cancelled at least one waiter,
///    stop immediately so sibling `agy` sessions in the same workspace are untouched.
/// 2. If `ctx.session_name` is `None` (e.g. `agy --continue` / `--resume`) or cancelling
///    the initial name returned `cancelled == 0` (e.g. renamed mid-session), query
///    `GET /sessions` and cancel active `antigravity` sessions matching `ctx.workspace`
///    (by canonical path).
pub async fn cancel_agy_session_waiters(ctx: &PtyCancelContext) -> usize {
    let Ok(client) = BrokerClient::from_socket_addr(ctx.broker_addr, CANCEL_HTTP_TIMEOUT) else {
        return 0;
    };

    if let Some(ref raw_name) = ctx.session_name
        && let Ok(session_id) = SessionId::parse(raw_name)
        && let Ok(resp) = client
            .cancel_waiters(&CancelTarget::Session(session_id))
            .await
        && let Ok(payload) = resp.body
        && payload.cancelled > 0
    {
        return payload.cancelled;
    }

    let Ok(sessions_resp) = client.sessions().await else {
        return 0;
    };
    let Ok(sessions_body) = sessions_resp.body else {
        return 0;
    };

    let canonical_target = canonicalize_lossy(&ctx.workspace);
    let mut total_cancelled = 0usize;
    for session in sessions_body.sessions {
        if session.vendor == "antigravity"
            && workspaces_match(&session.workspace, &canonical_target, &ctx.workspace)
            && let Ok(resp) = client
                .cancel_waiters(&CancelTarget::Session(session.session_id))
                .await
            && let Ok(payload) = resp.body
        {
            total_cancelled = total_cancelled.saturating_add(payload.cancelled);
        }
    }
    total_cancelled
}

fn trigger_cancel_once(fired: &Arc<AtomicBool>, ctx: &PtyCancelContext) {
    if fired
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        let ctx_clone = ctx.clone();
        tokio::spawn(async move {
            let _ = cancel_agy_session_waiters(&ctx_clone).await;
        });
    }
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

const BRACKETED_PASTE_START: &str = "\x1b[200~";
const BRACKETED_PASTE_END: &str = "\x1b[201~";

/// Encodes a prompt for PTY injection.
///
/// Multi-line prompts are wrapped in ANSI bracketed paste (`ESC[200~ ... ESC[201~`)
/// so terminal UIs (such as `agy`'s Ink input box) insert embedded newlines as
/// literal line breaks rather than submitting after line 1.
#[must_use]
pub fn format_pty_prompt_payload(prompt: &str) -> Vec<u8> {
    if prompt.contains('\n') {
        let mut payload = Vec::with_capacity(
            BRACKETED_PASTE_START.len() + prompt.len() + BRACKETED_PASTE_END.len(),
        );
        payload.extend_from_slice(BRACKETED_PASTE_START.as_bytes());
        payload.extend_from_slice(prompt.as_bytes());
        payload.extend_from_slice(BRACKETED_PASTE_END.as_bytes());
        payload
    } else {
        prompt.as_bytes().to_vec()
    }
}

fn inject_prompt_into_pty(writer: Arc<Mutex<Box<dyn Write + Send>>>, prompt: String) {
    tokio::spawn(async move {
        let payload = format_pty_prompt_payload(&prompt);
        let writer_for_text = Arc::clone(&writer);
        let text_ok = tokio::task::spawn_blocking(move || {
            let mut guard = writer_for_text
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.write_all(&payload).is_ok() && guard.flush().is_ok()
        })
        .await
        .unwrap_or(false);
        if !text_ok {
            return;
        }
        // Separate the prompt text from CR so Ink TUI treats Enter as submit rather than paste.
        tokio::time::sleep(PROMPT_ENTER_DELAY).await;
        let _ = tokio::task::spawn_blocking(move || {
            let mut guard = writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = guard.write_all(b"\r");
            let _ = guard.flush();
        })
        .await;
    });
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

    let (banner_tx, mut banner_rx) = oneshot::channel::<()>();
    let (prompt_ready_tx, mut prompt_ready_rx) = oneshot::channel::<()>();
    let (mcp_ready_tx, mut mcp_ready_rx) = oneshot::channel::<()>();
    let (reader_done_tx, reader_done_rx) = oneshot::channel::<()>();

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
                        if exit_watcher.feed(chunk)
                            && let Some(tx) = banner_tx.take()
                        {
                            let _ = tx.send(());
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            let _ = reader_done_tx.send(());
        })?;

    let stdin_writer = Arc::clone(&writer);
    std::thread::Builder::new()
        .name("agy-pty-stdin".to_owned())
        .spawn(move || {
            let mut stdin = std::io::stdin();
            let mut buf = [0u8; 1024];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let write_ok = {
                            let mut guard = stdin_writer
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            guard.write_all(&buf[..n]).is_ok() && guard.flush().is_ok()
                        };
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

    let cancel_fired = Arc::new(AtomicBool::new(false));
    let mut banner_pending = true;

    let (mut pending_prompt, fallback_timeout, mut mcp_poll_handle) = match prompt_injection {
        Some(cfg) => {
            let handle = spawn_mcp_ready_poller(
                cancel_ctx.broker_addr,
                cfg.baseline_tools_listed,
                mcp_ready_tx,
            );
            (Some(cfg.prompt), cfg.fallback_timeout, Some(handle))
        }
        None => {
            drop(mcp_ready_tx);
            (None, DEFAULT_MCP_READY_FALLBACK_TIMEOUT, None)
        }
    };
    let mut prompt_ready_pending = pending_prompt.is_some();
    let mut mcp_ready_pending = pending_prompt.is_some();
    let mut tui_ready = false;
    let mut mcp_ready = false;
    let mut fallback_sleep: Option<Pin<Box<tokio::time::Sleep>>> = None;

    let exit_result = loop {
        tokio::select! {
            res = &mut exit_rx => {
                break res.unwrap_or_else(|_| Err(std::io::Error::other("child wait task dropped")));
            }
            _ = &mut prompt_ready_rx, if prompt_ready_pending => {
                prompt_ready_pending = false;
                tui_ready = true;
                if mcp_ready {
                    fallback_sleep = None;
                    if !cancel_fired.load(Ordering::Acquire)
                        && let Some(prompt) = pending_prompt.take()
                    {
                        if let Some(handle) = mcp_poll_handle.take() {
                            handle.abort();
                        }
                        inject_prompt_into_pty(Arc::clone(&writer), prompt);
                    }
                } else if pending_prompt.is_some() {
                    fallback_sleep = Some(Box::pin(tokio::time::sleep(fallback_timeout)));
                }
            }
            _ = &mut mcp_ready_rx, if mcp_ready_pending => {
                mcp_ready_pending = false;
                mcp_ready = true;
                if let Some(handle) = mcp_poll_handle.take() {
                    handle.abort();
                }
                if tui_ready {
                    fallback_sleep = None;
                    if !cancel_fired.load(Ordering::Acquire)
                        && let Some(prompt) = pending_prompt.take()
                    {
                        inject_prompt_into_pty(Arc::clone(&writer), prompt);
                    }
                }
            }
            () = async {
                if let Some(sleep) = fallback_sleep.as_mut() {
                    sleep.as_mut().await;
                }
            }, if fallback_sleep.is_some() => {
                fallback_sleep = None;
                mcp_ready_pending = false;
                if let Some(handle) = mcp_poll_handle.take() {
                    handle.abort();
                }
                if !cancel_fired.load(Ordering::Acquire)
                    && let Some(prompt) = pending_prompt.take()
                {
                    inject_prompt_into_pty(Arc::clone(&writer), prompt);
                }
            }
            _ = &mut banner_rx, if banner_pending => {
                banner_pending = false;
                pending_prompt = None;
                fallback_sleep = None;
                if let Some(handle) = mcp_poll_handle.take() {
                    handle.abort();
                }
                trigger_cancel_once(&cancel_fired, &cancel_ctx);
            }
            Some(()) = sigwinch.recv() => {
                let _ = pair.master.resize(current_pty_size());
            }
            Some(()) = sigterm.recv() => {
                pending_prompt = None;
                fallback_sleep = None;
                if let Some(handle) = mcp_poll_handle.take() {
                    handle.abort();
                }
                trigger_cancel_once(&cancel_fired, &cancel_ctx);
                forward_signal(child_pid, Signal::TERM);
            }
            Some(()) = sighup.recv() => {
                pending_prompt = None;
                fallback_sleep = None;
                if let Some(handle) = mcp_poll_handle.take() {
                    handle.abort();
                }
                trigger_cancel_once(&cancel_fired, &cancel_ctx);
                forward_signal(child_pid, Signal::HUP);
            }
        }
    };

    if let Some(handle) = mcp_poll_handle.take() {
        handle.abort();
    }

    // Give the reader thread a brief window to flush final output (e.g. exit banner).
    let _ = tokio::time::timeout(READER_DRAIN_TIMEOUT, reader_done_rx).await;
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

    #[test]
    fn format_pty_prompt_payload_wraps_multiline_prompts_in_bracketed_paste() {
        let single = "/agentelegraph register as \"peer\"";
        assert_eq!(format_pty_prompt_payload(single), single.as_bytes());

        let multiline = "/agentelegraph register as \"peer\"\n               (from --session-title; to change later, /rename and re-run /agentelegraph register)";
        assert_eq!(
            format_pty_prompt_payload(multiline),
            format!("\x1b[200~{multiline}\x1b[201~").into_bytes()
        );
    }

    #[tokio::test]
    async fn cancel_agy_session_waiters_targets_named_session_and_falls_back_to_workspace() {
        let ws_a = tempfile::tempdir().unwrap();
        let ws_b = tempfile::tempdir().unwrap();

        let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
            .unwrap()
            .config;
        let broker = BrokerService::new(Box::new(InMemoryStore::new()), config.sessions.clone());

        let agy_named = register_and_park(&broker, "agy-named", "antigravity", ws_a.path()).await;
        let agy_sibling =
            register_and_park(&broker, "agy-renamed", "antigravity", ws_a.path()).await;
        let agy_other_ws =
            register_and_park(&broker, "agy-other-ws", "antigravity", ws_b.path()).await;
        let codex_same_ws = register_and_park(&broker, "codex-same", "codex", ws_a.path()).await;

        tokio::time::sleep(Duration::from_millis(40)).await;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(broker.clone(), &config);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        // 1. Explicit session_name cancels ONLY that session, leaving sibling untouched.
        let cancelled = cancel_agy_session_waiters(&PtyCancelContext {
            broker_addr: addr,
            workspace: ws_a.path().to_path_buf(),
            session_name: Some("agy-named".to_owned()),
        })
        .await;
        assert_eq!(cancelled, 1);
        assert!(
            tokio::time::timeout(Duration::from_secs(2), agy_named)
                .await
                .unwrap()
                .unwrap()
        );
        assert!(!agy_sibling.is_finished());
        assert!(!agy_other_ws.is_finished());
        assert!(!codex_same_ws.is_finished());

        // 2. Omitted session_name (--continue) cancels only antigravity sessions in ws_a,
        //    leaving codex in ws_a and antigravity in ws_b untouched.
        let cancelled_ws = cancel_agy_session_waiters(&PtyCancelContext {
            broker_addr: addr,
            workspace: ws_a.path().to_path_buf(),
            session_name: None,
        })
        .await;
        assert_eq!(cancelled_ws, 1);
        assert!(
            tokio::time::timeout(Duration::from_secs(2), agy_sibling)
                .await
                .unwrap()
                .unwrap()
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(!agy_other_ws.is_finished());
        assert!(!codex_same_ws.is_finished());

        broker.cancel_all_waiters();
        let _ = tokio::time::timeout(Duration::from_secs(2), agy_other_ws).await;
        let _ = tokio::time::timeout(Duration::from_secs(2), codex_same_ws).await;
        server.abort();
    }
}
