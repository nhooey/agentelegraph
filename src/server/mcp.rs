use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, CallToolResult, ContentBlock, ErrorCode, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerInfo, Tool, ToolsCapability,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{ErrorData as McpError, ServerHandler};
use serde::Serialize;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::broker::{BrokerError, BrokerService, WaitAuthPlan};
use crate::channels::advertised_mcp_capabilities;
use crate::core::SessionId;
use crate::protocol::mcp::{
    AckMessageParams, ListSessionsParams, RegisterParams, RevokeMessageParams, SendMessageParams,
    WaitForMessageParams, tool_definitions,
};

const MCP_SESSION_ID_HEADER: &str = "mcp-session-id";
const BIND_BARRIER_WAIT_TIMEOUT: Duration = Duration::from_secs(2);

/// Per-`Mcp-Session-Id` registration barrier that serializes concurrent sibling tool calls
/// (`wait_for_message`, `send_message`, `revoke_message`, `ack_message`) behind an in-flight
/// `register` (or auto-registering `wait_for_message`) until `bound_session` and SQLite
/// persistence finish.
#[derive(Clone)]
struct BindBarrier {
    in_flight: Arc<watch::Sender<usize>>,
}

impl Default for BindBarrier {
    fn default() -> Self {
        let (tx, _rx) = watch::channel(0usize);
        Self {
            in_flight: Arc::new(tx),
        }
    }
}

impl BindBarrier {
    fn new() -> Self {
        Self::default()
    }

    fn begin_register(&self) -> RegisterFlightGuard {
        self.in_flight.send_modify(|count| {
            *count = count.saturating_add(1);
        });
        RegisterFlightGuard {
            in_flight: Arc::clone(&self.in_flight),
        }
    }

    async fn wait_if_in_flight(&self, cancel: &CancellationToken) {
        self.wait_if_in_flight_with_timeout(cancel, BIND_BARRIER_WAIT_TIMEOUT)
            .await;
    }

    async fn wait_if_in_flight_with_timeout(&self, cancel: &CancellationToken, timeout: Duration) {
        let mut rx = self.in_flight.subscribe();
        if *rx.borrow_and_update() == 0 {
            return;
        }
        let wait_zero = async {
            let _ = rx.wait_for(|count| *count == 0).await;
        };
        tokio::select! {
            biased;
            () = cancel.cancelled() => {}
            () = tokio::time::sleep(timeout) => {}
            () = wait_zero => {}
        }
    }
}

/// RAII guard that decrements the in-flight registration counter on completion, cancellation, or panic.
struct RegisterFlightGuard {
    in_flight: Arc<watch::Sender<usize>>,
}

impl Drop for RegisterFlightGuard {
    fn drop(&mut self) {
        self.in_flight.send_modify(|count| {
            *count = count.saturating_sub(1);
        });
    }
}

/// Tracks per-`Mcp-Session-Id` cancellation tokens for in-flight `wait_for_message` calls
/// so `DELETE /mcp` immediately cancels and drops parked listeners instead of leaving
/// orphaned tasks in `WakeupHub`.
#[derive(Clone, Default)]
pub struct McpSessionCancellations {
    tokens: Arc<Mutex<BTreeMap<String, Vec<CancellationToken>>>>,
}

impl McpSessionCancellations {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a fresh cancellation token for `mcp_session_id`, returning an RAII guard
    /// that removes the token when the in-flight `wait_for_message` completes or drops.
    pub fn register(&self, mcp_session_id: String) -> McpSessionCancelGuard {
        let token = CancellationToken::new();
        {
            let mut map = self
                .tokens
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.entry(mcp_session_id.clone())
                .or_default()
                .push(token.clone());
        }
        McpSessionCancelGuard {
            registry: self.clone(),
            mcp_session_id,
            token,
        }
    }

    /// Cancels and removes all in-flight tokens registered under `mcp_session_id`.
    pub fn cancel_session(&self, mcp_session_id: &str) -> usize {
        let removed = {
            let mut map = self
                .tokens
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.remove(mcp_session_id).unwrap_or_default()
        };
        let count = removed.len();
        for token in removed {
            token.cancel();
        }
        count
    }

    fn remove_cancelled(&self, mcp_session_id: &str) {
        let mut map = self
            .tokens
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(list) = map.get_mut(mcp_session_id) {
            list.retain(|entry| !entry.is_cancelled());
            if list.is_empty() {
                map.remove(mcp_session_id);
            }
        }
    }
}

/// RAII registration for a single in-flight `wait_for_message` call under an HTTP `Mcp-Session-Id`.
pub struct McpSessionCancelGuard {
    registry: McpSessionCancellations,
    mcp_session_id: String,
    token: CancellationToken,
}

impl McpSessionCancelGuard {
    pub const fn token(&self) -> &CancellationToken {
        &self.token
    }
}

impl Drop for McpSessionCancelGuard {
    fn drop(&mut self) {
        self.token.cancel();
        self.registry.remove_cancelled(&self.mcp_session_id);
    }
}

/// `rmcp::ServerHandler` exposing `agentelegraph`'s six peer-messaging tools
/// and advertising experimental push-channel capabilities.
///
/// One instance is created per Streamable HTTP `Mcp-Session-Id` connection, so
/// `bound_session` binds this HTTP connection to its registered `SessionId`.
#[derive(Clone)]
pub struct BrokerMcpHandler {
    broker: BrokerService,
    tools: Vec<Tool>,
    bound_session: Arc<Mutex<Option<SessionId>>>,
    bind_barrier: BindBarrier,
    session_cancellations: McpSessionCancellations,
}

impl BrokerMcpHandler {
    pub fn new(broker: BrokerService) -> Self {
        Self::with_session_cancellations(broker, McpSessionCancellations::new())
    }

    pub fn with_session_cancellations(
        broker: BrokerService,
        session_cancellations: McpSessionCancellations,
    ) -> Self {
        let tools = tool_definitions(broker.display_format());
        Self {
            broker,
            tools,
            bound_session: Arc::new(Mutex::new(None)),
            bind_barrier: BindBarrier::new(),
            session_cancellations,
        }
    }

    fn current_bound_session(&self) -> Option<SessionId> {
        self.bound_session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn set_bound_session(&self, session_id: SessionId) {
        let mut guard = self
            .bound_session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(session_id);
    }

    async fn persist_bound_session(&self, mcp_session_id: Option<&str>, session_id: SessionId) {
        if let Some(mcp_id) = mcp_session_id
            && let Err(err) = self.broker.bind_mcp_session(mcp_id, &session_id).await
        {
            tracing::warn!(
                mcp_session_id = mcp_id,
                session_id = %session_id,
                error = %err,
                "failed to persist bound session for MCP transport session"
            );
        }
        self.set_bound_session(session_id);
    }

    async fn resolve_bound_session(&self, mcp_session_id: Option<&str>) -> Option<SessionId> {
        if let Some(id) = self.current_bound_session() {
            return Some(id);
        }
        if let Some(mcp_id) = mcp_session_id
            && let Ok(Some(stored)) = self.broker.load_mcp_session(mcp_id).await
            && let Some(restored) = stored.bound_session_id
        {
            self.set_bound_session(restored.clone());
            return Some(restored);
        }
        None
    }

    async fn resolve_bound_session_after_barrier(
        &self,
        mcp_session_id: Option<&str>,
        cancel: &CancellationToken,
    ) -> Option<SessionId> {
        if let Some(id) = self.current_bound_session() {
            return Some(id);
        }
        self.bind_barrier.wait_if_in_flight(cancel).await;
        self.resolve_bound_session(mcp_session_id).await
    }
}

fn extract_mcp_session_id(context: &RequestContext<RoleServer>) -> Option<String> {
    context
        .extensions
        .get::<axum::http::request::Parts>()
        .and_then(|parts| parts.headers.get(MCP_SESSION_ID_HEADER))
        .and_then(|val| val.to_str().ok())
        .map(str::to_owned)
}

impl ServerHandler for BrokerMcpHandler {
    fn get_info(&self) -> ServerInfo {
        let experimental = advertised_mcp_capabilities();

        let mut capabilities = ServerCapabilities::default();
        let mut tools_cap = ToolsCapability::default();
        tools_cap.list_changed = Some(false);
        capabilities.tools = Some(tools_cap);
        capabilities.experimental = Some(experimental);

        let mut info = ServerInfo::new(capabilities);
        info.server_info = Implementation::new("agentelegraph", crate::VERSION);
        info.instructions = Some(
            "Local peer MCP broker: register, list_sessions, send_message, revoke_message, wait_for_message, ack_message (or Claude Channels)."
                .to_owned(),
        );
        info
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<ListToolsResult, McpError>> + Send + '_ {
        self.broker.record_mcp_tools_listed();
        std::future::ready(Ok(ListToolsResult::with_all_items(self.tools.clone())))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.tools
            .iter()
            .find(|tool| tool.name.as_ref() == name)
            .cloned()
    }

    fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<CallToolResult, McpError>> + Send + '_ {
        let broker = self.broker.clone();
        let handler = self.clone();
        async move {
            let args = serde_json::Value::Object(request.arguments.unwrap_or_default());
            let mcp_session_id = extract_mcp_session_id(&context);
            match request.name.as_ref() {
                "register" => {
                    let params: RegisterParams = match serde_json::from_value(args) {
                        Ok(p) => p,
                        Err(err) => {
                            return Ok(tool_error_result(&format!("invalid arguments: {err}")));
                        }
                    };
                    if handler.current_bound_session().is_none() {
                        handler.bind_barrier.wait_if_in_flight(&context.ct).await;
                    }
                    let _register_guard = handler.bind_barrier.begin_register();
                    let bound = handler
                        .resolve_bound_session(mcp_session_id.as_deref())
                        .await;
                    match broker
                        .register(params, bound.as_ref(), Some(context.peer))
                        .await
                    {
                        Ok(resp) => {
                            handler
                                .persist_bound_session(
                                    mcp_session_id.as_deref(),
                                    resp.data.session.session_id.clone(),
                                )
                                .await;
                            drop(_register_guard);
                            ok_json_result(&resp)
                        }
                        Err(err) => Ok(tool_error_result(&format_broker_error(&err))),
                    }
                }
                "list_sessions" => {
                    let params: ListSessionsParams = match serde_json::from_value(args) {
                        Ok(p) => p,
                        Err(err) => {
                            return Ok(tool_error_result(&format!("invalid arguments: {err}")));
                        }
                    };
                    let bound = handler
                        .resolve_bound_session(mcp_session_id.as_deref())
                        .await;
                    match broker.list_sessions(params, bound.as_ref()).await {
                        Ok(resp) => ok_json_result(&resp),
                        Err(err) => Ok(tool_error_result(&format_broker_error(&err))),
                    }
                }
                "send_message" => {
                    let params: SendMessageParams = match serde_json::from_value(args) {
                        Ok(p) => p,
                        Err(err) => {
                            return Ok(tool_error_result(&format!("invalid arguments: {err}")));
                        }
                    };
                    let bound = handler
                        .resolve_bound_session_after_barrier(mcp_session_id.as_deref(), &context.ct)
                        .await;
                    let requested_from = params.from_session.clone();
                    match broker
                        .send_message_with_cancel(params, bound.as_ref(), context.ct)
                        .await
                    {
                        Ok(resp) => {
                            if let Some(ref msg) = resp.data.message {
                                if bound.as_ref() != Some(&msg.from_session) {
                                    handler
                                        .persist_bound_session(
                                            mcp_session_id.as_deref(),
                                            msg.from_session.clone(),
                                        )
                                        .await;
                                }
                            } else if let Some(ref raw) = requested_from
                                && let Ok(parsed) = SessionId::parse(raw)
                                && bound.as_ref() != Some(&parsed)
                            {
                                handler
                                    .persist_bound_session(mcp_session_id.as_deref(), parsed)
                                    .await;
                            }
                            ok_json_result(&resp)
                        }
                        Err(err) => Ok(tool_error_result(&format_broker_error(&err))),
                    }
                }
                "revoke_message" => {
                    let params: RevokeMessageParams = match serde_json::from_value(args) {
                        Ok(p) => p,
                        Err(err) => {
                            return Ok(tool_error_result(&format!("invalid arguments: {err}")));
                        }
                    };
                    let bound = handler
                        .resolve_bound_session_after_barrier(mcp_session_id.as_deref(), &context.ct)
                        .await;
                    match broker.revoke_message(params, bound.as_ref()).await {
                        Ok(resp) => {
                            if bound.as_ref() != Some(&resp.data.message.from_session) {
                                handler
                                    .persist_bound_session(
                                        mcp_session_id.as_deref(),
                                        resp.data.message.from_session.clone(),
                                    )
                                    .await;
                            }
                            ok_json_result(&resp)
                        }
                        Err(err) => Ok(tool_error_result(&format_broker_error(&err))),
                    }
                }
                "ack_message" => {
                    let params: AckMessageParams = match serde_json::from_value(args) {
                        Ok(p) => p,
                        Err(err) => {
                            return Ok(tool_error_result(&format!("invalid arguments: {err}")));
                        }
                    };
                    let bound = handler
                        .resolve_bound_session_after_barrier(mcp_session_id.as_deref(), &context.ct)
                        .await;
                    match broker.ack_message(params, bound.as_ref()).await {
                        Ok(resp) => {
                            if bound.as_ref() != Some(&resp.data.message.to_session) {
                                handler
                                    .persist_bound_session(
                                        mcp_session_id.as_deref(),
                                        resp.data.message.to_session.clone(),
                                    )
                                    .await;
                            }
                            ok_json_result(&resp)
                        }
                        Err(err) => Ok(tool_error_result(&format_broker_error(&err))),
                    }
                }
                "wait_for_message" => {
                    let params: WaitForMessageParams = match serde_json::from_value(args) {
                        Ok(p) => p,
                        Err(err) => {
                            return Ok(tool_error_result(&format!("invalid arguments: {err}")));
                        }
                    };
                    let mcp_session_guard = mcp_session_id
                        .as_deref()
                        .map(|id| handler.session_cancellations.register(id.to_owned()));

                    let bound = if let Some(ref guard) = mcp_session_guard {
                        tokio::select! {
                            biased;
                            () = guard.token().cancelled() => {
                                return Ok(tool_error_result("MCP session closed"));
                            }
                            resolved = handler.resolve_bound_session_after_barrier(
                                mcp_session_id.as_deref(),
                                &context.ct,
                            ) => resolved,
                        }
                    } else {
                        handler
                            .resolve_bound_session_after_barrier(
                                mcp_session_id.as_deref(),
                                &context.ct,
                            )
                            .await
                    };

                    let was_unbound = bound.is_none();
                    let mut bind_guard = (was_unbound
                        && matches!(
                            WaitAuthPlan::plan(None, &params),
                            WaitAuthPlan::AutoRegister
                                | WaitAuthPlan::AuthenticateOrRecover {
                                    can_recover_missing: true
                                }
                        ))
                    .then(|| handler.bind_barrier.begin_register());

                    let handler_for_bind = handler.clone();
                    let mcp_id_for_bind = mcp_session_id.clone();
                    let bound_for_bind = bound.clone();
                    let wait_fut = broker.wait_for_message_with_on_bind(
                        params,
                        bound.as_ref(),
                        Some(context.peer),
                        context.ct,
                        move |session_id| async move {
                            if bound_for_bind.as_ref() != Some(&session_id) {
                                handler_for_bind
                                    .persist_bound_session(mcp_id_for_bind.as_deref(), session_id)
                                    .await;
                            }
                            drop(bind_guard.take());
                        },
                    );
                    let wait_result = match mcp_session_guard {
                        Some(ref guard) => {
                            tokio::select! {
                                biased;
                                () = guard.token().cancelled() => {
                                    return Ok(tool_error_result("MCP session closed"));
                                }
                                res = wait_fut => res,
                            }
                        }
                        None => wait_fut.await,
                    };
                    match wait_result {
                        Ok((_session_id, resp)) => ok_json_result(&resp),
                        Err(err) => Ok(tool_error_result(&format_broker_error(&err))),
                    }
                }
                other => Err(McpError::new(
                    ErrorCode::METHOD_NOT_FOUND,
                    format!("unknown tool \"{other}\""),
                    None,
                )),
            }
        }
    }
}

fn ok_json_result<T: Serialize>(value: &T) -> Result<CallToolResult, McpError> {
    let serialized = serde_json::to_string(value).map_err(|err| {
        McpError::internal_error(format!("failed to serialize tool response: {err}"), None)
    })?;
    Ok(CallToolResult::success(vec![ContentBlock::text(
        serialized,
    )]))
}

fn tool_error_result(message: &str) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(message.to_owned())])
}

fn format_broker_error(err: &BrokerError) -> String {
    err.to_string()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::time::Duration;

    use tokio_util::sync::CancellationToken;

    use super::BindBarrier;

    #[tokio::test]
    async fn bind_barrier_returns_immediately_when_idle() {
        let barrier = BindBarrier::new();
        let cancel = CancellationToken::new();
        tokio::time::timeout(
            Duration::from_millis(50),
            barrier.wait_if_in_flight(&cancel),
        )
        .await
        .expect("idle barrier must return immediately");
    }

    #[tokio::test]
    async fn bind_barrier_blocks_waiters_until_register_guard_drops() {
        let barrier = BindBarrier::new();
        let guard = barrier.begin_register();

        let waiter_barrier = barrier.clone();
        let cancel = CancellationToken::new();
        let waiter = tokio::spawn(async move {
            waiter_barrier.wait_if_in_flight(&cancel).await;
        });

        tokio::task::yield_now().await;
        assert!(
            !waiter.is_finished(),
            "waiter must remain blocked while register guard is held"
        );

        drop(guard);
        tokio::time::timeout(Duration::from_millis(200), waiter)
            .await
            .expect("waiter must unblock promptly after guard drops")
            .unwrap();
    }

    #[tokio::test]
    async fn bind_barrier_releases_on_panic_and_respects_cancel_and_timeout() {
        let barrier = BindBarrier::new();

        // 1. Panic inside a task holding RegisterFlightGuard must still release the barrier.
        let panic_barrier = barrier.clone();
        let panicking = tokio::spawn(async move {
            let _guard = panic_barrier.begin_register();
            panic!("simulated register panic");
        });
        let join_err = panicking.await.unwrap_err();
        assert!(join_err.is_panic());

        let cancel = CancellationToken::new();
        tokio::time::timeout(
            Duration::from_millis(50),
            barrier.wait_if_in_flight(&cancel),
        )
        .await
        .expect("barrier must be released after guard drops during panic unwind");

        // 2. CancellationToken cancels a waiting sibling even while a guard is still held.
        let _held = barrier.begin_register();
        let cancel_waiter_token = CancellationToken::new();
        let waiter_token = cancel_waiter_token.clone();
        let waiter_barrier = barrier.clone();
        let cancelled_waiter = tokio::spawn(async move {
            waiter_barrier.wait_if_in_flight(&waiter_token).await;
        });
        tokio::task::yield_now().await;
        assert!(!cancelled_waiter.is_finished());
        cancel_waiter_token.cancel();
        tokio::time::timeout(Duration::from_millis(200), cancelled_waiter)
            .await
            .expect("cancelled waiter must exit promptly")
            .unwrap();

        // 3. Timeout bounds waiting even while a guard is still held.
        let timeout_cancel = CancellationToken::new();
        tokio::time::timeout(
            Duration::from_millis(200),
            barrier.wait_if_in_flight_with_timeout(&timeout_cancel, Duration::from_millis(20)),
        )
        .await
        .expect("timed wait must exit after its configured timeout");
    }
}
