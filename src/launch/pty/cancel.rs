//! Broker waiter cancellation and post-exit surface-mapping orchestration for the `agy` PTY proxy.

use std::path::Path;
use std::time::Duration;

use tokio::sync::oneshot;

use crate::client::BrokerClient;
use crate::core::SessionId;
use crate::hooks::antigravity::{
    SurfaceKey, default_state_dir, find_conversation_state_by_session_id, load_conversation_state,
    record_surface_conversation_state,
};

use super::PtyCancelContext;
use super::state_machine::CancelPhase;

const CANCEL_HTTP_TIMEOUT: Duration = Duration::from_millis(750);
const READER_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);

#[cfg(test)]
pub(super) fn resolve_cancel_session_id(
    ctx: &PtyCancelContext,
    conversation_id: Option<&str>,
    state_dir: Option<&Path>,
) -> Option<SessionId> {
    resolve_cancel_credentials(ctx, conversation_id, state_dir).map(|(sid, _)| sid)
}

fn resolve_cancel_credentials(
    ctx: &PtyCancelContext,
    conversation_id: Option<&str>,
    state_dir: Option<&Path>,
) -> Option<(SessionId, Option<String>)> {
    if let Some(conv_id) = conversation_id
        && let Some(dir) = state_dir
        && let Some(state) = load_conversation_state(dir, conv_id)
    {
        let resolved_id = state.session_id.or_else(|| {
            state
                .title
                .as_deref()
                .and_then(|raw| SessionId::parse(raw).ok())
        });
        if let Some(session_id) = resolved_id {
            let secret = state
                .session_secret
                .map(|sec| sec.as_str().to_owned())
                .or_else(|| {
                    find_conversation_state_by_session_id(dir, session_id.as_str())
                        .and_then(|s| s.session_secret.map(|sec| sec.as_str().to_owned()))
                });
            return Some((session_id, secret));
        }
    }

    let session_id = ctx
        .session_name
        .as_deref()
        .and_then(|raw_name| SessionId::parse(raw_name).ok())?;
    let secret = state_dir
        .and_then(|dir| find_conversation_state_by_session_id(dir, session_id.as_str()))
        .and_then(|state| state.session_secret.map(|sec| sec.as_str().to_owned()));
    Some((session_id, secret))
}

/// Cancels the parked `wait` listener belonging to the launched `agy` session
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
    let Some((session_id, session_secret)) =
        resolve_cancel_credentials(ctx, conversation_id, state_dir)
    else {
        return 0;
    };
    let Ok(client) = BrokerClient::from_socket_addr(ctx.broker_addr, CANCEL_HTTP_TIMEOUT) else {
        return 0;
    };
    let Ok(resp) = client
        .cancel_waiters_on_exit_with_secret(&session_id, session_secret.as_deref())
        .await
    else {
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

pub(super) fn spawn_cancel_waiters(ctx: &PtyCancelContext, conversation_id: Option<String>) {
    let ctx_clone = ctx.clone();
    tokio::spawn(async move {
        let _ = cancel_agy_session_waiters(&ctx_clone, conversation_id.as_deref()).await;
    });
}

pub(super) struct PostExitDrainCtx<'a> {
    pub(super) cancel_phase: CancelPhase,
    pub(super) cancel_ctx: &'a PtyCancelContext,
    pub(super) surface_key: Option<&'a SurfaceKey>,
    pub(super) state_dir: Option<&'a Path>,
    pub(super) now_ms: i64,
}

pub(super) async fn drain_post_exit_banner(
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
