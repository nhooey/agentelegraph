#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::io::Write;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::broker::BrokerService;
use crate::config::{FlagOverrides, load_config};
use crate::core::SessionId;
use crate::hooks::antigravity::SurfaceKey;
use crate::protocol::mcp::{RegisterParams, WaitForMessageParams};
use crate::server::build_router;
use crate::storage::InMemoryStore;

use super::PtyCancelContext;
use super::cancel::{
    PostExitDrainCtx, cancel_agy_session_waiters_with_state_dir, drain_post_exit_banner,
    record_pty_exit_surface_mapping_with_state_dir, resolve_cancel_session_id,
};
use super::io::inject_prompt_into_pty;
use super::state_machine::{CancelPhase, format_pty_prompt_payload};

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
    tokio::task::yield_now().await;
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
