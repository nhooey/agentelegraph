//! Opt-in, strictly guarded Antigravity `Stop` hook handler that reminds `listen`-mode
//! sessions to re-park `wait(timeout_seconds: -1)` if they finish a turn
//! without an active listener on the broker.

use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::client::BrokerClient;
use crate::core::{
    Query, QueryResponse, RecipientStatus, RegisterMode, SessionId, SessionQueryRow,
    SessionSelector,
};
use crate::util::xdg::non_empty_trimmed;

use super::state_cache::{SurfaceKey, load_conversation_state, load_surface_conversation_state};

/// Continuation reason emitted when a `listen`-mode session stops without an active listener.
pub const REPARK_CONTINUE_REASON: &str =
    "Re-park wait(timeout_seconds: -1) to remain in listen mode.";

/// Tight loopback timeout for the `Stop` hook's `POST /query` check so hook teardown never stalls.
pub const STOP_HOOK_BROKER_TIMEOUT: Duration = Duration::from_secs(1);

/// Subset of Antigravity `Stop` hook stdin JSON evaluated by the listener-park guardrail.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct AntigravityStopPayload {
    #[serde(default, alias = "conversationId")]
    pub conversation_id: Option<String>,
    #[serde(default, alias = "terminationReason")]
    pub termination_reason: Option<String>,
    #[serde(default, alias = "fullyIdle")]
    pub fully_idle: Option<bool>,
    #[serde(default, alias = "continuationActive")]
    pub continuation_active: Option<bool>,
    #[serde(default, alias = "stopHookActive")]
    pub stop_hook_active: Option<bool>,
}

/// Pure decision produced by the Antigravity `Stop` hook guardrail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopHookDecision {
    Allow,
    Continue { reason: &'static str },
}

impl StopHookDecision {
    /// Serializes this decision into the Antigravity `Stop` hook JSON stdout envelope.
    #[must_use]
    pub fn to_json(self) -> Value {
        match self {
            Self::Allow => json!({}),
            Self::Continue { reason } => json!({
                "decision": "continue",
                "reason": reason,
            }),
        }
    }
}

/// Returns `true` when the raw `Stop` payload satisfies every non-broker precondition for
/// emitting a single listener re-park continuation.
#[must_use]
pub fn payload_eligible_for_repark(payload: &AntigravityStopPayload) -> bool {
    payload.termination_reason.as_deref() == Some("NO_TOOL_CALL")
        && payload.fully_idle == Some(true)
        && payload.continuation_active == Some(false)
        && payload.stop_hook_active != Some(true)
}

/// Pure guardrail deciding whether to allow the turn to stop or emit a single continuation
/// to re-park `wait(timeout_seconds: -1)`.
#[must_use]
pub fn decide_stop_action(
    enabled: bool,
    payload: &AntigravityStopPayload,
    session: Option<&SessionQueryRow>,
) -> StopHookDecision {
    if !enabled || !payload_eligible_for_repark(payload) {
        return StopHookDecision::Allow;
    }
    let Some(session) = session else {
        return StopHookDecision::Allow;
    };
    if session.mode != RegisterMode::Listen {
        return StopHookDecision::Allow;
    }
    if session.status == RecipientStatus::Listening {
        return StopHookDecision::Allow;
    }
    StopHookDecision::Continue {
        reason: REPARK_CONTINUE_REASON,
    }
}

/// Context inputs for evaluating the Antigravity `Stop` hook against the local broker.
pub struct AntigravityStopContext<'a> {
    pub enabled: bool,
    pub state_dir: Option<&'a Path>,
    pub env_conversation_id: Option<&'a str>,
    pub surface_key: Option<&'a SurfaceKey>,
    pub cwd: Option<&'a Path>,
    pub launch_name: Option<&'a str>,
    pub broker_client: Option<&'a BrokerClient>,
}

/// Evaluates an Antigravity `Stop` hook stdin payload against local session caches and
/// the broker's `POST /query` endpoint, failing open (`{}`) on any disabled flag,
/// guard mismatch, or broker connectivity error.
pub async fn handle_stop(raw_json: &str, ctx: &AntigravityStopContext<'_>) -> Value {
    if !ctx.enabled {
        return StopHookDecision::Allow.to_json();
    }
    let Ok(payload) = serde_json::from_str::<AntigravityStopPayload>(raw_json) else {
        return StopHookDecision::Allow.to_json();
    };
    if !payload_eligible_for_repark(&payload) {
        return StopHookDecision::Allow.to_json();
    }

    let Some(session_id) = resolve_stop_session_id(&payload, ctx) else {
        return StopHookDecision::Allow.to_json();
    };
    let Some(client) = ctx.broker_client else {
        return StopHookDecision::Allow.to_json();
    };
    let query = Query::sessions(SessionSelector {
        session_id: Some(session_id.clone()),
        ..SessionSelector::default()
    });
    let Ok(resp) = client.query(&query).await else {
        return StopHookDecision::Allow.to_json();
    };
    let Ok(envelope) = resp.body else {
        return StopHookDecision::Allow.to_json();
    };
    let QueryResponse::Sessions(sessions) = envelope.data else {
        return StopHookDecision::Allow.to_json();
    };
    let matched = sessions
        .iter()
        .find(|s| s.session_id.as_str() == session_id);
    decide_stop_action(ctx.enabled, &payload, matched).to_json()
}

fn resolve_stop_session_id(
    payload: &AntigravityStopPayload,
    ctx: &AntigravityStopContext<'_>,
) -> Option<String> {
    let conv_id = non_empty_trimmed(payload.conversation_id.as_deref())
        .or_else(|| non_empty_trimmed(ctx.env_conversation_id));

    if let (Some(state_dir), Some(cid)) = (ctx.state_dir, conv_id)
        && let Some(state) = load_conversation_state(state_dir, cid)
        && let Some(sid) = state
            .session_id
            .as_ref()
            .map(SessionId::as_str)
            .or_else(|| non_empty_trimmed(state.title.as_deref()))
    {
        return Some(sid.to_owned());
    }

    if let (Some(state_dir), Some(surface_key), Some(cwd)) =
        (ctx.state_dir, ctx.surface_key, ctx.cwd)
        && let Some(surface) = load_surface_conversation_state(state_dir, surface_key, cwd)
    {
        if let Some(state) = load_conversation_state(state_dir, surface.conversation_id.as_str())
            && let Some(sid) = state
                .session_id
                .as_ref()
                .map(SessionId::as_str)
                .or_else(|| non_empty_trimmed(state.title.as_deref()))
        {
            return Some(sid.to_owned());
        }
        if let Some(sid) = surface.session_id.as_ref().map(SessionId::as_str) {
            return Some(sid.to_owned());
        }
    }

    non_empty_trimmed(ctx.launch_name).map(ToOwned::to_owned)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::collections::BTreeMap;

    use tokio::net::TcpListener;

    use crate::broker::BrokerService;
    use crate::config::{FlagOverrides, load_config};
    use crate::core::{ClientVendor, SessionId, TimestampMs};
    use crate::hooks::antigravity::record_registration_credentials;
    use crate::protocol::mcp::{RegisterParams, WaitForMessageParams};
    use crate::server::build_router;
    use crate::storage::sqlite::SqliteStore;

    use super::*;

    fn sample_session(mode: RegisterMode, status: RecipientStatus) -> SessionQueryRow {
        SessionQueryRow {
            session_id: SessionId::parse("agy-main").unwrap(),
            vendor: ClientVendor::parse("antigravity").unwrap(),
            workspace: "/repo".to_owned(),
            description: None,
            conversation_id: None,
            metadata: BTreeMap::new(),
            supports_claude_channel: false,
            mode,
            status,
            registered_at: TimestampMs::new(900).unwrap(),
            last_seen_at: TimestampMs::new(1_000).unwrap(),
            unread_count: 0,
        }
    }

    fn eligible_payload() -> AntigravityStopPayload {
        AntigravityStopPayload {
            conversation_id: Some("conv-1".to_owned()),
            termination_reason: Some("NO_TOOL_CALL".to_owned()),
            fully_idle: Some(true),
            continuation_active: Some(false),
            stop_hook_active: Some(false),
        }
    }

    #[test]
    fn decide_stop_action_enforces_all_guardrails() {
        let payload = eligible_payload();
        let idle_listen = sample_session(RegisterMode::Listen, RecipientStatus::Idle);
        let active_listen = sample_session(RegisterMode::Listen, RecipientStatus::Listening);
        let on_demand = sample_session(RegisterMode::OnDemand, RecipientStatus::Idle);
        let send_only = sample_session(RegisterMode::SendOnly, RecipientStatus::Idle);

        // Opt-in disabled -> Allow
        assert_eq!(
            decide_stop_action(false, &payload, Some(&idle_listen)),
            StopHookDecision::Allow
        );

        // Enabled + idle listen session -> Continue
        assert_eq!(
            decide_stop_action(true, &payload, Some(&idle_listen)),
            StopHookDecision::Continue {
                reason: REPARK_CONTINUE_REASON
            }
        );

        // Already listening -> Allow
        assert_eq!(
            decide_stop_action(true, &payload, Some(&active_listen)),
            StopHookDecision::Allow
        );

        // on-demand / send-only -> Allow
        assert_eq!(
            decide_stop_action(true, &payload, Some(&on_demand)),
            StopHookDecision::Allow
        );
        assert_eq!(
            decide_stop_action(true, &payload, Some(&send_only)),
            StopHookDecision::Allow
        );

        // USER_CANCELED / ERROR -> Allow
        for reason in ["USER_CANCELED", "ERROR", "MAX_STEPS"] {
            let mut p = eligible_payload();
            p.termination_reason = Some(reason.to_owned());
            assert_eq!(
                decide_stop_action(true, &p, Some(&idle_listen)),
                StopHookDecision::Allow
            );
        }

        // continuationActive: true -> Allow (at most once per turn)
        let mut cont = eligible_payload();
        cont.continuation_active = Some(true);
        assert_eq!(
            decide_stop_action(true, &cont, Some(&idle_listen)),
            StopHookDecision::Allow
        );

        // fullyIdle: false -> Allow
        let mut not_idle = eligible_payload();
        not_idle.fully_idle = Some(false);
        assert_eq!(
            decide_stop_action(true, &not_idle, Some(&idle_listen)),
            StopHookDecision::Allow
        );
    }

    #[tokio::test]
    async fn handle_stop_checks_live_broker_listener_state() {
        let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
            .unwrap()
            .config;
        let broker = BrokerService::new(
            Box::new(SqliteStore::open_in_memory().unwrap()),
            config.sessions.clone(),
            config.display.clone(),
        );
        let reg = broker
            .register(
                RegisterParams {
                    session_id: Some("agy-stop".to_owned()),
                    vendor: "antigravity".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: Some(RegisterMode::Listen),
                    include_recent_messages: None,
                    ..RegisterParams::default()
                },
                None,
                None,
            )
            .await
            .unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(broker.clone(), &config);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = BrokerClient::from_socket_addr(addr, STOP_HOOK_BROKER_TIMEOUT).unwrap();
        let state_dir = tempfile::TempDir::new().unwrap();
        record_registration_credentials(
            state_dir.path(),
            "conv-stop",
            "agy-stop",
            &reg.data.session_secret,
            1_000,
        )
        .unwrap();

        let raw_payload = serde_json::json!({
            "conversationId": "conv-stop",
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": true,
            "continuationActive": false,
        })
        .to_string();

        let ctx = AntigravityStopContext {
            enabled: true,
            state_dir: Some(state_dir.path()),
            env_conversation_id: None,
            surface_key: None,
            cwd: None,
            launch_name: None,
            broker_client: Some(&client),
        };

        // 1. No parked listener -> emits continue decision.
        let decision = handle_stop(&raw_payload, &ctx).await;
        assert_eq!(decision["decision"], "continue");
        assert_eq!(decision["reason"], REPARK_CONTINUE_REASON);

        // 2. Park a wait listener -> emits empty allow object.
        let cancel = tokio_util::sync::CancellationToken::new();
        let wait_cancel = cancel.clone();
        let wait_broker = broker.clone();
        let secret = reg.data.session_secret.clone();
        let waiter = tokio::spawn(async move {
            let _ = wait_broker
                .wait_for_message(
                    WaitForMessageParams {
                        session_id: Some("agy-stop".to_owned()),
                        timeout_seconds: Some(-1),
                        session_secret: Some(secret),
                        ..WaitForMessageParams::default()
                    },
                    None,
                    None,
                    wait_cancel,
                )
                .await;
        });

        // Wait briefly for the waiter to register in WakeupHub.
        let sid = SessionId::parse("agy-stop").unwrap();
        for _ in 0..50 {
            if broker.has_active_listener(&sid) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(broker.has_active_listener(&sid));

        let parked_decision = handle_stop(&raw_payload, &ctx).await;
        assert_eq!(parked_decision, json!({}));

        cancel.cancel();
        let _ = waiter.await;
        server.abort();
    }
}
