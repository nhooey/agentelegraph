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
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use rustix::process::{Pid, Signal, kill_process};
use rustix::termios::{OptionalActions, Termios, tcgetattr, tcsetattr};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::oneshot;

use crate::client::BrokerClient;
use crate::core::SessionId;
use crate::launch::LaunchSpec;
use crate::launch::exit_banner::ExitBannerWatcher;
use crate::protocol::http::CancelTarget;

const CANCEL_HTTP_TIMEOUT: Duration = Duration::from_millis(750);
const READER_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);
const DEFAULT_PTY_COLS: u16 = 80;
const DEFAULT_PTY_ROWS: u16 = 24;

/// Context needed by the PTY proxy to cancel the launched `agy` session's
/// parked `wait_for_message` listener on exit.
#[derive(Debug, Clone)]
pub struct PtyCancelContext {
    pub broker_addr: SocketAddr,
    pub workspace: PathBuf,
    pub session_name: Option<String>,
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

/// Spawns `spec` inside a PTY, forwards interactive terminal I/O and `SIGWINCH`,
/// watches for `agy`'s exit banner or `SIGTERM`/`SIGHUP` to cancel the session's
/// parked waiter, restores outer `termios`, and returns `agy`'s exit code.
pub async fn run_pty_launch(
    spec: &LaunchSpec,
    cancel_ctx: PtyCancelContext,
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
    let mut writer = pair.master.take_writer().map_err(map_pty_io_error)?;

    let _raw_mode_guard = if std::io::stdin().is_terminal() {
        Some(RawModeGuard::enter()?)
    } else {
        None
    };

    let (banner_tx, mut banner_rx) = oneshot::channel::<()>();
    let (reader_done_tx, reader_done_rx) = oneshot::channel::<()>();
    std::thread::Builder::new()
        .name("agy-pty-reader".to_owned())
        .spawn(move || {
            let mut watcher = ExitBannerWatcher::default();
            let mut banner_tx = Some(banner_tx);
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
                        if watcher.feed(chunk)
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

    std::thread::Builder::new()
        .name("agy-pty-stdin".to_owned())
        .spawn(move || {
            let mut stdin = std::io::stdin();
            let mut buf = [0u8; 1024];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if writer.write_all(&buf[..n]).is_err() {
                            break;
                        }
                        let _ = writer.flush();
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

    let exit_result = loop {
        tokio::select! {
            res = &mut exit_rx => {
                break res.unwrap_or_else(|_| Err(std::io::Error::other("child wait task dropped")));
            }
            _ = &mut banner_rx, if banner_pending => {
                banner_pending = false;
                trigger_cancel_once(&cancel_fired, &cancel_ctx);
            }
            Some(()) = sigwinch.recv() => {
                let _ = pair.master.resize(current_pty_size());
            }
            Some(()) = sigterm.recv() => {
                trigger_cancel_once(&cancel_fired, &cancel_ctx);
                forward_signal(child_pid, Signal::TERM);
            }
            Some(()) = sighup.recv() => {
                trigger_cancel_once(&cancel_fired, &cancel_ctx);
                forward_signal(child_pid, Signal::HUP);
            }
        }
    };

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
