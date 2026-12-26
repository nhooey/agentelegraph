#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::io::Write;
use std::net::SocketAddr;
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::routing::post;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::broker::BrokerService;
use crate::config::{FlagOverrides, load_config};
use crate::core::{Harness, SessionId};
use crate::hooks::antigravity::SurfaceKey;
use crate::hooks::state_store::{CredentialUpdate, save_credential_in_dir};
use crate::launch::LaunchSpec;
use crate::protocol::mcp::{RegisterParams, WaitForMessageParams};
use crate::server::build_router;
use crate::storage::InMemoryStore;

use super::cancel::{
    PostExitDrainCtx, cancel_agy_session_waiters_with_state_dir, drain_post_exit_banner,
    record_pty_exit_surface_mapping_with_state_dir, resolve_cancel_credentials,
    resolve_cancel_session_id,
};
use super::io::{inject_prompt_into_pty, run_pty_launch_with_state_dir};
use super::state_machine::{CancelPhase, format_pty_prompt_payload};
use super::{PromptOrigin, PtyCancelContext};

async fn register_and_park(
    broker: &BrokerService,
    session_id: &str,
    vendor: &str,
    workspace: &Path,
) -> (tokio::task::JoinHandle<bool>, String) {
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
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    let broker_clone = broker.clone();
    let sid = session_id.to_owned();
    let secret = reg.data.session_secret;
    let secret_for_wait = secret.clone();
    let handle = tokio::spawn(async move {
        let (_, resp) = broker_clone
            .wait_for_message(
                WaitForMessageParams {
                    session_id: Some(sid),
                    session_secret: Some(secret_for_wait),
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
        resp.data.cancelled
    });
    (handle, secret)
}

#[tokio::test]
async fn cancel_agy_session_waiters_scopes_to_conversation_or_session_and_never_sweeps_workspace() {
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

    let (agy_named, sec_named) =
        register_and_park(&broker, "agy-named", "antigravity", ws_a.path()).await;
    let (agy_resumed, sec_resumed) =
        register_and_park(&broker, "agy-resumed", "antigravity", ws_a.path()).await;
    let (agy_renamed, sec_renamed) =
        register_and_park(&broker, "agy-renamed", "antigravity", ws_a.path()).await;
    let (agy_sibling, _) =
        register_and_park(&broker, "agy-sibling", "antigravity", ws_a.path()).await;
    let (agy_other_ws, _) =
        register_and_park(&broker, "agy-other-ws", "antigravity", ws_b.path()).await;
    let (codex_same_ws, _) = register_and_park(&broker, "codex-same", "codex", ws_a.path()).await;

    // Persist cached conversation_id -> session_id/secret mappings for named, resumed, and renamed sessions.
    update_conversation_state(
        state_dir.path(),
        "conv-named",
        ConversationStateUpdate {
            title: Some("agy-named"),
            session_id: Some("agy-named"),
            session_secret: Some(&sec_named),
            ..ConversationStateUpdate::default()
        },
        1_000,
    )
    .unwrap();
    update_conversation_state(
        state_dir.path(),
        "conv-resumed",
        ConversationStateUpdate {
            title: Some("agy-resumed"),
            session_id: Some("agy-resumed"),
            session_secret: Some(&sec_resumed),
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
            session_secret: Some(&sec_renamed),
            ..ConversationStateUpdate::default()
        },
        1_000,
    )
    .unwrap();

    while broker.active_waiter_count() < 6 {
        tokio::task::yield_now().await;
    }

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
    tokio::task::yield_now().await;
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
    tokio::task::yield_now().await;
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
    tokio::task::yield_now().await;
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
    tokio::task::yield_now().await;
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

#[tokio::test(start_paused = true)]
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

    let handle = inject_prompt_into_pty(
        writer,
        user_input_seen,
        prompt.to_owned(),
        PromptOrigin::AutoRegister,
    )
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
    record_conversation_title(state_dir.path(), "conv-title-only", "resumed-title", 2_000).unwrap();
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
    use crate::hooks::antigravity::{load_surface_conversation_state, record_conversation_title};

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

    let (resumed_waiter, resumed_secret) =
        register_and_park(&broker, "resumed-title-peer", "antigravity", ws.path()).await;
    let (sibling_waiter, _) =
        register_and_park(&broker, "sibling-peer", "antigravity", ws.path()).await;
    record_conversation_title(
        state_dir.path(),
        "conv-resumed-title",
        "resumed-title-peer",
        1_000,
    )
    .unwrap();
    crate::hooks::antigravity::update_conversation_state(
        state_dir.path(),
        "conv-resumed-title",
        crate::hooks::antigravity::ConversationStateUpdate {
            session_secret: Some(&resumed_secret),
            ..crate::hooks::antigravity::ConversationStateUpdate::default()
        },
        1_000,
    )
    .unwrap();

    while broker.active_waiter_count() < 2 {
        tokio::task::yield_now().await;
    }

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
            cancel_phase: CancelPhase::new(false),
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
    tokio::task::yield_now().await;
    assert!(!sibling_waiter.is_finished());

    // When a session has already been cancelled and surface recorded,
    // post-exit drain must NOT cancel again.
    let (banner_tx2, mut banner_rx2) = oneshot::channel::<String>();
    let (reader_done_tx2, reader_done_rx2) = oneshot::channel::<()>();
    banner_tx2.send("conv-resumed-title".to_owned()).unwrap();
    reader_done_tx2.send(()).unwrap();
    let fired_cancelled = drain_post_exit_banner(
        reader_done_rx2,
        &mut banner_rx2,
        PostExitDrainCtx {
            cancel_phase: CancelPhase {
                has_session_name: false,
                signal_forwarded: false,
                cancelled_session: true,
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

    // When a named session already cancelled on SIGTERM before the banner arrived,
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
            cancel_phase: CancelPhase {
                has_session_name: true,
                signal_forwarded: true,
                cancelled_session: true,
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

    // When SIGTERM arrived on an unnamed resumed session (signal_forwarded: true,
    // cancelled_session: false), post-exit drain still cancels the resumed waiter!
    let (resumed_waiter_2, resumed_secret_2) =
        register_and_park(&broker, "resumed-sigterm-peer", "antigravity", ws.path()).await;
    save_credential_in_dir(
        state_dir.path(),
        Harness::Antigravity,
        "conv-resumed-sigterm",
        CredentialUpdate {
            session_id: Some("resumed-sigterm-peer"),
            session_secret: Some(&resumed_secret_2),
            ..CredentialUpdate::default()
        },
        8_000,
    )
    .unwrap();
    while broker.active_waiter_count() < 2 {
        tokio::task::yield_now().await;
    }
    let drain_surface_3 = SurfaceKey::Cmux("surface:drain-3".to_owned());
    let (banner_tx4, mut banner_rx4) = oneshot::channel::<String>();
    let (reader_done_tx4, reader_done_rx4) = oneshot::channel::<()>();
    banner_tx4.send("conv-resumed-sigterm".to_owned()).unwrap();
    reader_done_tx4.send(()).unwrap();
    let unnamed_sigterm_cancelled = drain_post_exit_banner(
        reader_done_rx4,
        &mut banner_rx4,
        PostExitDrainCtx {
            cancel_phase: CancelPhase {
                has_session_name: false,
                signal_forwarded: true,
                cancelled_session: false,
                recorded_surface: false,
            },
            cancel_ctx: &ctx,
            surface_key: Some(&drain_surface_3),
            state_dir: Some(state_dir.path()),
            now_ms: 8_500,
        },
    )
    .await;
    assert_eq!(unnamed_sigterm_cancelled, 1);
    assert!(
        tokio::time::timeout(Duration::from_secs(2), resumed_waiter_2)
            .await
            .unwrap()
            .unwrap()
    );

    broker.cancel_all_waiters();
    let _ = tokio::time::timeout(Duration::from_secs(2), sibling_waiter).await;
    server.abort();
}

#[tokio::test(start_paused = true)]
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
        PromptOrigin::AutoRegister,
    );
    assert!(handle.is_none());
    assert!(buf.0.lock().unwrap().is_empty());

    // When user_input_seen is false, injection writes the prompt followed by CR.
    user_input_seen.store(false, Ordering::Release);
    let handle = inject_prompt_into_pty(
        writer,
        user_input_seen,
        "/agentelegraph register".to_owned(),
        PromptOrigin::AutoRegister,
    )
    .unwrap();
    assert!(handle.await.unwrap());
    assert_eq!(
        buf.0.lock().unwrap().as_slice(),
        b"/agentelegraph register\r"
    );
}

#[tokio::test(start_paused = true)]
async fn inject_prompt_rechecks_user_input_before_cr_and_never_drops_explicit_user_prompt() {
    struct FlipOnFirstWrite {
        buf: Arc<Mutex<Vec<u8>>>,
        flag: Arc<AtomicBool>,
    }

    impl Write for FlipOnFirstWrite {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.buf.lock().unwrap().extend_from_slice(data);
            self.flag.store(true, Ordering::Release);
            Ok(data.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    // 1. AutoRegister: user keypress arriving during the delayed CR window cancels the trailing CR.
    let auto_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let auto_input_seen = Arc::new(AtomicBool::new(false));
    let auto_writer: Arc<Mutex<Box<dyn Write + Send>>> =
        Arc::new(Mutex::new(Box::new(FlipOnFirstWrite {
            buf: Arc::clone(&auto_buf),
            flag: Arc::clone(&auto_input_seen),
        })));
    let handle = inject_prompt_into_pty(
        auto_writer,
        auto_input_seen,
        "/agentelegraph register".to_owned(),
        PromptOrigin::AutoRegister,
    )
    .unwrap();
    assert!(!handle.await.unwrap());
    assert_eq!(
        auto_buf.lock().unwrap().as_slice(),
        b"/agentelegraph register"
    );

    // 2. ExplicitUser (`-i` / `--prompt-interactive`): early keypress BEFORE injection
    //    AND during the CR delay must NEVER drop the prompt or trailing CR.
    let explicit_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let explicit_input_seen = Arc::new(AtomicBool::new(true));
    let explicit_writer: Arc<Mutex<Box<dyn Write + Send>>> =
        Arc::new(Mutex::new(Box::new(FlipOnFirstWrite {
            buf: Arc::clone(&explicit_buf),
            flag: Arc::clone(&explicit_input_seen),
        })));
    let handle = inject_prompt_into_pty(
        explicit_writer,
        explicit_input_seen,
        "fix failing tests".to_owned(),
        PromptOrigin::ExplicitUser,
    )
    .expect("explicit user prompt must never be dropped by early keypresses");
    assert!(handle.await.unwrap());
    assert_eq!(
        explicit_buf.lock().unwrap().as_slice(),
        b"fix failing tests\r"
    );
}

#[test]
fn resolve_cancel_credentials_reads_state_store_by_conversation_id_or_session_name() {
    let ws = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let addr: SocketAddr = "127.0.0.1:1".parse().unwrap();

    // Save via state_store directly (SessionCredentialRecord without AntigravityConversationState fields).
    save_credential_in_dir(
        state_dir.path(),
        Harness::Antigravity,
        "conv-store-1",
        CredentialUpdate {
            session_id: Some("peer-by-conv"),
            session_secret: Some("sec-by-conv"),
            ..CredentialUpdate::default()
        },
        1_000,
    )
    .unwrap();
    save_credential_in_dir(
        state_dir.path(),
        Harness::Antigravity,
        "peer-by-name",
        CredentialUpdate {
            session_id: Some("peer-by-name"),
            session_secret: Some("sec-by-name"),
            ..CredentialUpdate::default()
        },
        2_000,
    )
    .unwrap();

    let ctx_unnamed = PtyCancelContext {
        broker_addr: addr,
        workspace: ws.path().to_path_buf(),
        session_name: None,
    };
    let (sid, secret) =
        resolve_cancel_credentials(&ctx_unnamed, Some("conv-store-1"), Some(state_dir.path()))
            .unwrap();
    assert_eq!(sid.as_str(), "peer-by-conv");
    assert_eq!(secret.as_deref(), Some("sec-by-conv"));

    let ctx_named = PtyCancelContext {
        broker_addr: addr,
        workspace: ws.path().to_path_buf(),
        session_name: Some("peer-by-name".to_owned()),
    };
    let (sid2, secret2) =
        resolve_cancel_credentials(&ctx_named, None, Some(state_dir.path())).unwrap();
    assert_eq!(sid2.as_str(), "peer-by-name");
    assert_eq!(secret2.as_deref(), Some("sec-by-name"));
}

#[tokio::test]
async fn run_pty_launch_flushes_authenticated_cancel_http_before_returning() {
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

    let (waiter, secret) =
        register_and_park(&broker, "agy-flush-peer", "antigravity", ws.path()).await;
    save_credential_in_dir(
        state_dir.path(),
        Harness::Antigravity,
        "conv-flush-1",
        CredentialUpdate {
            session_id: Some("agy-flush-peer"),
            session_secret: Some(&secret),
            ..CredentialUpdate::default()
        },
        1_000,
    )
    .unwrap();
    while broker.active_waiter_count() < 1 {
        tokio::task::yield_now().await;
    }

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = build_router(broker.clone(), &config);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // Child emits the exit banner and exits immediately; run_pty_launch must flush
    // the authenticated cancel HTTP request before returning.
    let spec = LaunchSpec {
        program: "/bin/sh".to_owned(),
        args: vec![
            "-c".to_owned(),
            "printf 'Resume with -c (or command below):\\nagy --conversation=conv-flush-1\\n'"
                .to_owned(),
        ],
        ..LaunchSpec::default()
    };
    let code = run_pty_launch_with_state_dir(
        &spec,
        PtyCancelContext {
            broker_addr: addr,
            workspace: ws.path().to_path_buf(),
            session_name: None,
        },
        None,
        Some(state_dir.path().to_path_buf()),
    )
    .await
    .unwrap();
    assert_eq!(code, ExitCode::SUCCESS);
    assert_eq!(broker.active_waiter_count(), 0);
    assert!(
        tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .unwrap()
            .unwrap()
    );
    server.abort();
}

#[tokio::test]
async fn run_pty_launch_awaits_slow_in_flight_cancel_http_handle_before_returning() {
    let ws = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    save_credential_in_dir(
        state_dir.path(),
        Harness::Antigravity,
        "conv-slow-cancel",
        CredentialUpdate {
            session_id: Some("agy-slow-peer"),
            session_secret: Some("sec-slow-peer"),
            ..CredentialUpdate::default()
        },
        1_000,
    )
    .unwrap();

    let cancel_completed = Arc::new(AtomicBool::new(false));
    let cancel_completed_handler = Arc::clone(&cancel_completed);
    let app = Router::new().route(
        "/waiters/cancel",
        post(move || {
            let flag = Arc::clone(&cancel_completed_handler);
            async move {
                tokio::time::sleep(Duration::from_millis(150)).await;
                flag.store(true, Ordering::Release);
                axum::Json(serde_json::json!({ "cancelled": 1 }))
            }
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // Child prints the exit banner, sleeps briefly so the select loop spawns the
    // cancel handle before child exit, then exits while the HTTP call is still in flight.
    let spec = LaunchSpec {
        program: "/bin/sh".to_owned(),
        args: vec![
            "-c".to_owned(),
            "printf 'Resume with -c (or command below):\\nagy --conversation=conv-slow-cancel\\n'; sleep 0.05"
                .to_owned(),
        ],
        ..LaunchSpec::default()
    };
    let code = run_pty_launch_with_state_dir(
        &spec,
        PtyCancelContext {
            broker_addr: addr,
            workspace: ws.path().to_path_buf(),
            session_name: None,
        },
        None,
        Some(state_dir.path().to_path_buf()),
    )
    .await
    .unwrap();
    assert_eq!(code, ExitCode::SUCCESS);
    assert!(
        cancel_completed.load(Ordering::Acquire),
        "run_pty_launch must await the in-flight cancel HTTP task before returning"
    );
    server.abort();
}
