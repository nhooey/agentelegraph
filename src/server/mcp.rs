use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, CallToolResult, ContentBlock, ErrorCode, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerInfo, Tool, ToolsCapability,
};
use rmcp::service::{NotificationContext, Peer, RequestContext, RoleServer};
use rmcp::transport::streamable_http_server::SessionRestoreMarker;
use rmcp::{ErrorData as McpError, ServerHandler};
use serde::Serialize;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::broker::{BrokerError, BrokerService, WaitAuthPlan};
use crate::channels::advertised_mcp_capabilities;
use crate::core::SessionId;
use crate::protocol::http::HEADER_INTERNAL_REBIND;
use crate::protocol::mcp::{
    AckMessageParams, QueryParams, RegisterParams, RevokeMessageParams, SendMessageParams,
    WaitForMessageParams, tool_definitions,
};

const MCP_SESSION_ID_HEADER: &str = "mcp-session-id";
const BIND_BARRIER_WAIT_TIMEOUT: Duration = Duration::from_secs(2);

/// Per-`Mcp-Session-Id` registration barrier that serializes concurrent sibling tool calls
/// (`wait`, `send`, `revoke`, `ack`) behind an in-flight
/// `register` (or auto-registering `wait`) until `bound_session` and SQLite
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

/// Per-HTTP-request cancellation token attached to `POST /mcp` request extensions so an aborted
/// SSE response stream cancels only its own tool call without disturbing sibling requests on the
/// same `Mcp-Session-Id`.
#[derive(Clone, Debug)]
pub struct McpRequestCancelToken(pub CancellationToken);

struct CancelForwardGuard(Option<tokio::task::JoinHandle<()>>);

impl Drop for CancelForwardGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

/// Tracks per-`Mcp-Session-Id` cancellation tokens for in-flight `wait` calls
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
    /// that removes the token when the in-flight `wait` completes or drops.
    pub fn register(&self, mcp_session_id: String) -> McpSessionCancelGuard {
        self.register_with_token(mcp_session_id, CancellationToken::new())
    }

    /// Registers an existing cancellation token for `mcp_session_id`, returning an RAII guard
    /// that cancels and removes the token when dropped.
    pub fn register_with_token(
        &self,
        mcp_session_id: String,
        token: CancellationToken,
    ) -> McpSessionCancelGuard {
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

/// RAII registration for a single in-flight `wait` call under an HTTP `Mcp-Session-Id`.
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
/// `bound_session` binds this HTTP connection to its registered `(SessionId, session_epoch)`.
#[derive(Clone)]
pub struct BrokerMcpHandler {
    broker: BrokerService,
    tools: Vec<Tool>,
    bound_session: Arc<Mutex<Option<(SessionId, u64)>>>,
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

    fn current_bound_session(&self) -> Option<(SessionId, u64)> {
        self.bound_session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn set_bound_session(&self, session_id: SessionId, session_epoch: u64) {
        let mut guard = self
            .bound_session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some((session_id, session_epoch));
    }

    async fn persist_bound_session(
        &self,
        mcp_session_id: Option<&str>,
        session_id: SessionId,
        session_epoch: u64,
    ) {
        if let Some(mcp_id) = mcp_session_id
            && let Err(err) = self
                .broker
                .bind_mcp_session(mcp_id, &session_id, session_epoch)
                .await
        {
            tracing::warn!(
                mcp_session_id = mcp_id,
                session_id = %session_id,
                session_epoch,
                error = %err,
                "failed to persist bound session for MCP transport session"
            );
        }
        self.set_bound_session(session_id, session_epoch);
    }

    async fn resolve_bound_session(
        &self,
        mcp_session_id: Option<&str>,
        peer: Option<Peer<RoleServer>>,
    ) -> Option<(SessionId, u64)> {
        let bound = if let Some(bound) = self.current_bound_session() {
            Some(bound)
        } else if let Some(mcp_id) = mcp_session_id
            && let Ok(Some(stored)) = self.broker.load_mcp_session(mcp_id).await
            && let Some(restored) = stored.bound_session_id
        {
            self.set_bound_session(restored.clone(), stored.session_epoch);
            Some((restored, stored.session_epoch))
        } else {
            None
        };

        if let (Some((session_id, session_epoch)), Some(mcp_id), Some(peer)) =
            (&bound, mcp_session_id, peer)
            && !self
                .broker
                .push_channels()
                .has_subscriber_for_mcp_session(session_id, mcp_id)
            && let Err(err) = self
                .broker
                .reregister_claude_channel_if_supported(session_id, *session_epoch, mcp_id, peer)
                .await
        {
            tracing::warn!(
                mcp_session_id = mcp_id,
                session_id = %session_id,
                error = %err,
                "failed to re-register Claude MCP push channel on session restore"
            );
        }

        bound
    }

    async fn resolve_bound_session_after_barrier(
        &self,
        mcp_session_id: Option<&str>,
        peer: Option<Peer<RoleServer>>,
        cancel: &CancellationToken,
    ) -> Option<(SessionId, u64)> {
        if let Some(bound) = self.current_bound_session() {
            return Some(bound);
        }
        self.bind_barrier.wait_if_in_flight(cancel).await;
        self.resolve_bound_session(mcp_session_id, peer).await
    }

    async fn resolve_query_caller(
        &self,
        params: &QueryParams,
        bound: Option<&(SessionId, u64)>,
    ) -> Result<Option<SessionId>, BrokerError> {
        if has_non_empty(params.caller_session.as_deref())
            || has_non_empty(params.session_secret.as_deref())
        {
            let candidate = resolve_query_caller_candidate(params, bound.map(|(id, _)| id));
            let authorized = self
                .broker
                .resolve_authorized_session(bound, candidate, params.session_secret.as_deref())
                .await?;
            Ok(Some(authorized))
        } else if bound.is_some() {
            let authorized = self
                .broker
                .resolve_authorized_session(bound, None, None)
                .await?;
            Ok(Some(authorized))
        } else {
            Ok(None)
        }
    }

    #[cfg(test)]
    async fn dispatch_tool(
        &self,
        tool_name: &str,
        args: serde_json::Value,
        mcp_session_id: Option<String>,
        peer: Option<Peer<RoleServer>>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, McpError> {
        self.dispatch_tool_with_options(tool_name, args, mcp_session_id, peer, cancel, false)
            .await
    }

    async fn dispatch_tool_with_options(
        &self,
        tool_name: &str,
        args: serde_json::Value,
        mcp_session_id: Option<String>,
        peer: Option<Peer<RoleServer>>,
        cancel: CancellationToken,
        internal_rebind: bool,
    ) -> Result<CallToolResult, McpError> {
        match tool_name {
            "register" => {
                self.handle_register(args, mcp_session_id, peer, &cancel, !internal_rebind)
                    .await
            }
            "query" => {
                self.handle_query(args, mcp_session_id, peer, &cancel, !internal_rebind)
                    .await
            }
            "send" => self.handle_send(args, mcp_session_id, peer, cancel).await,
            "revoke" => {
                self.handle_revoke(args, mcp_session_id, peer, &cancel)
                    .await
            }
            "ack" => self.handle_ack(args, mcp_session_id, peer, &cancel).await,
            "wait" => self.handle_wait(args, mcp_session_id, peer, cancel).await,
            other => Err(McpError::new(
                ErrorCode::METHOD_NOT_FOUND,
                format!("unknown tool \"{other}\""),
                None,
            )),
        }
    }

    async fn handle_register(
        &self,
        args: serde_json::Value,
        mcp_session_id: Option<String>,
        peer: Option<Peer<RoleServer>>,
        cancel: &CancellationToken,
        consume_awareness: bool,
    ) -> Result<CallToolResult, McpError> {
        let params: RegisterParams = match serde_json::from_value(args) {
            Ok(p) => p,
            Err(err) => return Ok(tool_error_result(&format!("invalid arguments: {err}"))),
        };
        if self.current_bound_session().is_none() {
            self.bind_barrier.wait_if_in_flight(cancel).await;
        }
        let _register_guard = self.bind_barrier.begin_register();
        let bound = self
            .resolve_bound_session(mcp_session_id.as_deref(), None)
            .await;
        match self
            .broker
            .register_with_awareness_mode(
                params,
                bound.as_ref(),
                peer,
                mcp_session_id.as_deref(),
                consume_awareness,
            )
            .await
        {
            Ok(resp) => {
                self.persist_bound_session(
                    mcp_session_id.as_deref(),
                    resp.data.session.session_id.clone(),
                    resp.data.session.session_epoch,
                )
                .await;
                drop(_register_guard);
                ok_json_result(&resp)
            }
            Err(err) => Ok(tool_error_result(&format_broker_error(&err))),
        }
    }

    async fn handle_query(
        &self,
        args: serde_json::Value,
        mcp_session_id: Option<String>,
        peer: Option<Peer<RoleServer>>,
        cancel: &CancellationToken,
        consume_awareness: bool,
    ) -> Result<CallToolResult, McpError> {
        let params: QueryParams = match serde_json::from_value(args) {
            Ok(p) => p,
            Err(err) => return Ok(tool_error_result(&format!("invalid arguments: {err}"))),
        };
        let query = match params.try_into_query() {
            Ok(q) => q,
            Err(err) => return Ok(tool_error_result(&err.to_string())),
        };
        let bound = self
            .resolve_bound_session_after_barrier(mcp_session_id.as_deref(), peer, cancel)
            .await;
        let caller = match self.resolve_query_caller(&params, bound.as_ref()).await {
            Ok(caller) => caller,
            Err(err) => return Ok(tool_error_result(&format_broker_error(&err))),
        };
        match self
            .broker
            .query_with_awareness_mode(query, caller.as_ref(), consume_awareness)
            .await
        {
            Ok(resp) => ok_json_result(&resp),
            Err(err) => Ok(tool_error_result(&format_broker_error(&err))),
        }
    }

    async fn handle_send(
        &self,
        args: serde_json::Value,
        mcp_session_id: Option<String>,
        peer: Option<Peer<RoleServer>>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, McpError> {
        let params: SendMessageParams = match serde_json::from_value(args) {
            Ok(p) => p,
            Err(err) => return Ok(tool_error_result(&format!("invalid arguments: {err}"))),
        };
        let send_cancel = cancel.child_token();
        let _mcp_session_guard = if params.wait_reply_seconds.is_some() {
            mcp_session_id.as_deref().map(|id| {
                self.session_cancellations
                    .register_with_token(id.to_owned(), send_cancel.clone())
            })
        } else {
            None
        };
        let bound = self
            .resolve_bound_session_after_barrier(mcp_session_id.as_deref(), peer, &send_cancel)
            .await;
        let authorized = match self
            .broker
            .resolve_authorized_session_with_epoch(
                bound.as_ref(),
                params.from_session.as_deref(),
                params.session_secret.as_deref(),
            )
            .await
        {
            Ok(authorized) => authorized,
            Err(err) => return Ok(tool_error_result(&format_broker_error(&err))),
        };
        match self
            .broker
            .send_message_with_cancel_and_owner(
                params,
                Some(&authorized),
                send_cancel,
                mcp_session_id.as_deref(),
            )
            .await
        {
            Ok(resp) => {
                if bound.as_ref() != Some(&authorized) {
                    self.persist_bound_session(
                        mcp_session_id.as_deref(),
                        authorized.0,
                        authorized.1,
                    )
                    .await;
                }
                ok_json_result(&resp)
            }
            Err(err) => Ok(tool_error_result(&format_broker_error(&err))),
        }
    }

    async fn handle_revoke(
        &self,
        args: serde_json::Value,
        mcp_session_id: Option<String>,
        peer: Option<Peer<RoleServer>>,
        cancel: &CancellationToken,
    ) -> Result<CallToolResult, McpError> {
        let params: RevokeMessageParams = match serde_json::from_value(args) {
            Ok(p) => p,
            Err(err) => return Ok(tool_error_result(&format!("invalid arguments: {err}"))),
        };
        let bound = self
            .resolve_bound_session_after_barrier(mcp_session_id.as_deref(), peer, cancel)
            .await;
        let authorized = match self
            .broker
            .resolve_authorized_session_with_epoch(
                bound.as_ref(),
                params.from_session.as_deref(),
                params.session_secret.as_deref(),
            )
            .await
        {
            Ok(authorized) => authorized,
            Err(err) => return Ok(tool_error_result(&format_broker_error(&err))),
        };
        match self.broker.revoke_message(params, Some(&authorized)).await {
            Ok(resp) => {
                if bound.as_ref() != Some(&authorized) {
                    self.persist_bound_session(
                        mcp_session_id.as_deref(),
                        authorized.0,
                        authorized.1,
                    )
                    .await;
                }
                ok_json_result(&resp)
            }
            Err(err) => Ok(tool_error_result(&format_broker_error(&err))),
        }
    }

    async fn handle_ack(
        &self,
        args: serde_json::Value,
        mcp_session_id: Option<String>,
        peer: Option<Peer<RoleServer>>,
        cancel: &CancellationToken,
    ) -> Result<CallToolResult, McpError> {
        let params: AckMessageParams = match serde_json::from_value(args) {
            Ok(p) => p,
            Err(err) => return Ok(tool_error_result(&format!("invalid arguments: {err}"))),
        };
        let bound = self
            .resolve_bound_session_after_barrier(mcp_session_id.as_deref(), peer, cancel)
            .await;
        let authorized = match self
            .broker
            .resolve_authorized_session_with_epoch(
                bound.as_ref(),
                params.session_id.as_deref(),
                params.session_secret.as_deref(),
            )
            .await
        {
            Ok(authorized) => authorized,
            Err(err) => return Ok(tool_error_result(&format_broker_error(&err))),
        };
        match self.broker.ack_message(params, Some(&authorized)).await {
            Ok(resp) => {
                if bound.as_ref() != Some(&authorized) {
                    self.persist_bound_session(
                        mcp_session_id.as_deref(),
                        authorized.0,
                        authorized.1,
                    )
                    .await;
                }
                ok_json_result(&resp)
            }
            Err(err) => Ok(tool_error_result(&format_broker_error(&err))),
        }
    }

    async fn handle_wait(
        &self,
        args: serde_json::Value,
        mcp_session_id: Option<String>,
        peer: Option<Peer<RoleServer>>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, McpError> {
        let params: WaitForMessageParams = match serde_json::from_value(args) {
            Ok(p) => p,
            Err(err) => return Ok(tool_error_result(&format!("invalid arguments: {err}"))),
        };
        let mcp_session_guard = mcp_session_id
            .as_deref()
            .map(|id| self.session_cancellations.register(id.to_owned()));

        let bound = if let Some(ref guard) = mcp_session_guard {
            tokio::select! {
                biased;
                () = guard.token().cancelled() => {
                    return Ok(tool_error_result("MCP session closed"));
                }
                resolved = self.resolve_bound_session_after_barrier(
                    mcp_session_id.as_deref(),
                    peer.clone(),
                    &cancel,
                ) => resolved,
            }
        } else {
            self.resolve_bound_session_after_barrier(
                mcp_session_id.as_deref(),
                peer.clone(),
                &cancel,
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
        .then(|| self.bind_barrier.begin_register());

        let handler_for_bind = self.clone();
        let mcp_id_for_bind = mcp_session_id.clone();
        let bound_for_bind = bound.clone();
        let wait_fut = self.broker.wait_for_message_with_on_bind_and_owner(
            params,
            bound.as_ref(),
            peer,
            cancel,
            mcp_session_id.as_deref(),
            move |session_id, session_epoch| async move {
                if bound_for_bind.as_ref() != Some(&(session_id.clone(), session_epoch)) {
                    handler_for_bind
                        .persist_bound_session(
                            mcp_id_for_bind.as_deref(),
                            session_id,
                            session_epoch,
                        )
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
}

fn has_non_empty(value: Option<&str>) -> bool {
    value.is_some_and(|raw| !raw.trim().is_empty())
}

fn non_glob_value(value: Option<&str>) -> Option<&str> {
    value
        .map(str::trim)
        .filter(|raw| !raw.is_empty() && !raw.contains('*') && !raw.contains('?'))
}

/// Resolves the acting session identity candidate for an explicitly authenticated `query` call.
fn resolve_query_caller_candidate<'a>(
    params: &'a QueryParams,
    bound: Option<&'a SessionId>,
) -> Option<&'a str> {
    if let Some(explicit) = params
        .caller_session
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(explicit);
    }
    bound
        .map(SessionId::as_str)
        .or_else(|| non_glob_value(params.session_id.as_deref()))
        .or_else(|| non_glob_value(params.from_session.as_deref()))
        .or_else(|| non_glob_value(params.to_session.as_deref()))
}

fn extract_mcp_session_id(context: &RequestContext<RoleServer>) -> Option<String> {
    context
        .extensions
        .get::<axum::http::request::Parts>()
        .and_then(|parts| parts.headers.get(MCP_SESSION_ID_HEADER))
        .and_then(|val| val.to_str().ok())
        .map(str::to_owned)
}

fn extract_request_cancel_token(context: &RequestContext<RoleServer>) -> Option<CancellationToken> {
    context
        .extensions
        .get::<axum::http::request::Parts>()
        .and_then(|parts| parts.extensions.get::<McpRequestCancelToken>())
        .map(|wrapper| wrapper.0.clone())
}

fn extract_internal_rebind(context: &RequestContext<RoleServer>) -> bool {
    context
        .extensions
        .get::<axum::http::request::Parts>()
        .and_then(|parts| parts.headers.get(HEADER_INTERNAL_REBIND))
        .and_then(|val| val.to_str().ok())
        .is_some_and(|raw| {
            let trimmed = raw.trim();
            trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
        })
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
            "Local peer MCP broker: register, query, send, revoke, wait, ack (or Claude Channels)."
                .to_owned(),
        );
        info
    }

    fn on_initialized(
        &self,
        context: NotificationContext<RoleServer>,
    ) -> impl std::future::Future<Output = ()> + Send + '_ {
        let handler = self.clone();
        async move {
            if let Some(marker) = context.extensions.get::<SessionRestoreMarker>() {
                let mcp_session_id = marker.id.as_ref();
                let _ = handler
                    .resolve_bound_session(Some(mcp_session_id), Some(context.peer))
                    .await;
            }
        }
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
        let handler = self.clone();
        async move {
            let args = serde_json::Value::Object(request.arguments.unwrap_or_default());
            let mcp_session_id = extract_mcp_session_id(&context);
            let request_cancel = extract_request_cancel_token(&context);
            let internal_rebind = extract_internal_rebind(&context);
            let combined_cancel = context.ct.child_token();
            let _forward_guard = request_cancel.map(|req_ct| {
                let target = combined_cancel.clone();
                CancelForwardGuard(Some(tokio::spawn(async move {
                    req_ct.cancelled().await;
                    target.cancel();
                })))
            });
            handler
                .dispatch_tool_with_options(
                    request.name.as_ref(),
                    args,
                    mcp_session_id,
                    Some(context.peer),
                    combined_cancel,
                    internal_rebind,
                )
                .await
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
    use std::sync::Arc;
    use std::time::Duration;

    use rmcp::ServerHandler;
    use rmcp::model::{CallToolResult, ErrorCode};
    use serde_json::{Value, json};
    use tokio_util::sync::CancellationToken;

    use crate::broker::{BrokerOptions, BrokerService, ManualClock};
    use crate::storage::sqlite::SqliteStore;

    use super::{BindBarrier, BrokerMcpHandler, McpSessionCancellations};

    fn test_broker(clock: &ManualClock) -> BrokerService {
        let mut config = crate::config::load_shipped_defaults().unwrap().config;
        config.display.outbound_unread_min_age_seconds = 0;
        let options = BrokerOptions::new(config.sessions, config.display)
            .with_clock(Arc::new(clock.clone()))
            .with_timing_dir(None);
        BrokerService::with_options(Box::new(SqliteStore::open_in_memory().unwrap()), options)
    }

    fn test_broker_with_defaults(clock: &ManualClock) -> BrokerService {
        let config = crate::config::load_shipped_defaults().unwrap().config;
        let options = BrokerOptions::new(config.sessions, config.display)
            .with_clock(Arc::new(clock.clone()))
            .with_timing_dir(None);
        BrokerService::with_options(Box::new(SqliteStore::open_in_memory().unwrap()), options)
    }

    fn parse_tool_json(result: &CallToolResult) -> Value {
        assert_ne!(
            result.is_error,
            Some(true),
            "expected successful tool result, got error: {result:?}"
        );
        let text = result.content[0].as_text().unwrap().text.as_str();
        serde_json::from_str(text).unwrap()
    }

    fn tool_error_text(result: &CallToolResult) -> &str {
        assert_eq!(
            result.is_error,
            Some(true),
            "expected tool error result, got success: {result:?}"
        );
        result.content[0].as_text().unwrap().text.as_str()
    }

    async fn call_ok(handler: &BrokerMcpHandler, tool: &str, args: Value) -> Value {
        let result = handler
            .dispatch_tool(tool, args, None, None, CancellationToken::new())
            .await
            .unwrap();
        parse_tool_json(&result)
    }

    async fn call_err(handler: &BrokerMcpHandler, tool: &str, args: Value) -> String {
        let result = handler
            .dispatch_tool(tool, args, None, None, CancellationToken::new())
            .await
            .unwrap();
        tool_error_text(&result).to_owned()
    }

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

    #[test]
    fn get_info_and_catalog_advertise_only_six_compact_tools() {
        let clock = ManualClock::from_millis(1_000_000).unwrap();
        let handler = BrokerMcpHandler::new(test_broker(&clock));

        let info = handler.get_info();
        let instructions = info.instructions.as_deref().unwrap();
        assert!(
            instructions.contains("register, query, send, revoke, wait, ack"),
            "unexpected instructions: {instructions}"
        );

        for expected in ["register", "query", "send", "revoke", "wait", "ack"] {
            assert!(
                handler.get_tool(expected).is_some(),
                "expected tool {expected} to be advertised"
            );
        }
        for legacy in [
            "list_sessions",
            "send_message",
            "revoke_message",
            "wait_for_message",
            "ack_message",
        ] {
            assert!(
                handler.get_tool(legacy).is_none(),
                "legacy tool {legacy} must not be advertised in tool catalog"
            );
        }
    }

    #[tokio::test]
    async fn query_dispatch_covers_all_views_and_enforces_body_privacy_and_auth() {
        let clock = ManualClock::from_millis(1_000_000).unwrap();
        let broker = test_broker(&clock);

        let alice = BrokerMcpHandler::new(broker.clone());
        let bob = BrokerMcpHandler::new(broker.clone());
        let eve = BrokerMcpHandler::new(broker.clone());
        let unbound = BrokerMcpHandler::new(broker.clone());

        let alice_reg = call_ok(
            &alice,
            "register",
            json!({ "session_id": "alice", "vendor": "codex", "workspace": "/repo/app" }),
        )
        .await;
        let alice_secret = alice_reg["session_secret"].as_str().unwrap().to_owned();
        call_ok(
            &bob,
            "register",
            json!({ "session_id": "bob", "vendor": "claude-code", "workspace": "/repo/app" }),
        )
        .await;
        call_ok(
            &eve,
            "register",
            json!({ "session_id": "eve", "vendor": "codex", "workspace": "/repo/app" }),
        )
        .await;

        call_ok(
            &alice,
            "send",
            json!({
                "to_session": "bob",
                "thread_id": "plan-04",
                "body": "SECRET_FOR_BOB"
            }),
        )
        .await;
        call_ok(
            &alice,
            "send",
            json!({
                "to_session": "eve",
                "thread_id": "plan-04",
                "body": "HELLO_EVE"
            }),
        )
        .await;

        // 1. Sessions view as bound alice includes caller_awareness for her 2 pending outbound msgs.
        let sessions = call_ok(&alice, "query", json!({ "view": "sessions" })).await;
        assert_eq!(sessions["view"], "sessions");
        assert_eq!(sessions["items"].as_array().unwrap().len(), 3);
        assert_eq!(sessions["caller_awareness"]["pending_outbound_total"], 2);

        // 2. Threads & summary views work unbound and omit empty caller_awareness.
        let threads = call_ok(&unbound, "query", json!({ "view": "threads" })).await;
        assert_eq!(threads["view"], "threads");
        assert_eq!(threads["items"].as_array().unwrap().len(), 1);
        assert!(threads.get("caller_awareness").is_none());

        let summary = call_ok(
            &unbound,
            "query",
            json!({ "view": "summary", "group_by": "counts_by_state" }),
        )
        .await;
        assert_eq!(summary["view"], "summary");
        assert_eq!(summary["items"], json!([{ "key": "pending", "count": 2 }]));
        assert!(summary.get("caller_awareness").is_none());

        // 3. Unauthenticated messages query with default or explicit include_body: true is rejected.
        let err_default = call_err(&unbound, "query", json!({ "view": "messages" })).await;
        assert!(err_default.contains("not bound"), "got: {err_default}");

        let err_explicit = call_err(
            &unbound,
            "query",
            json!({ "view": "messages", "include_body": true }),
        )
        .await;
        assert!(err_explicit.contains("not bound"), "got: {err_explicit}");

        // 4. Unauthenticated metadata-only messages query (include_body: false) succeeds with no bodies.
        let meta_msgs = call_ok(
            &unbound,
            "query",
            json!({ "view": "messages", "include_body": false }),
        )
        .await;
        assert_eq!(meta_msgs["view"], "messages");
        let meta_items = meta_msgs["items"].as_array().unwrap();
        assert_eq!(meta_items.len(), 2);
        assert!(meta_items.iter().all(|row| row.get("body").is_none()));

        // 5. Bound participant (eve) with include_body: true only receives her own messages via
        //    SQL participant scoping, while include_body: false still inspects cross-peer metadata.
        let eve_msgs = call_ok(
            &eve,
            "query",
            json!({ "view": "messages", "include_body": true }),
        )
        .await;
        let eve_items = eve_msgs["items"].as_array().unwrap();
        assert_eq!(
            eve_items.len(),
            1,
            "SQL participant scoping must exclude third-party rows when include_body is true: {eve_items:?}"
        );
        assert_eq!(eve_items[0]["to_session"], "eve");
        assert_eq!(eve_items[0]["body"], "HELLO_EVE");

        let eve_meta = call_ok(
            &eve,
            "query",
            json!({ "view": "messages", "include_body": false }),
        )
        .await;
        let eve_meta_items = eve_meta["items"].as_array().unwrap();
        assert_eq!(eve_meta_items.len(), 2);
        assert!(eve_meta_items.iter().all(|row| row.get("body").is_none()));

        // 6. Unbound caller authenticating via session_id + session_secret sees own bodies + awareness.
        let auth_msgs = call_ok(
            &unbound,
            "query",
            json!({
                "view": "messages",
                "session_id": "alice",
                "session_secret": alice_secret,
            }),
        )
        .await;
        let auth_items = auth_msgs["items"].as_array().unwrap();
        assert_eq!(auth_items.len(), 2);
        assert!(auth_items.iter().all(|row| row.get("body").is_some()));
        assert_eq!(auth_msgs["caller_awareness"]["pending_outbound_total"], 2);

        // 7. Invalid secret and invalid query parameters return clean tool errors.
        let bad_secret = call_err(
            &unbound,
            "query",
            json!({
                "view": "messages",
                "session_id": "alice",
                "session_secret": "wrong-secret",
            }),
        )
        .await;
        assert!(bad_secret.contains("unauthorized"), "got: {bad_secret}");

        let bad_view = call_err(&alice, "query", json!({ "view": "bogus" })).await;
        assert!(bad_view.contains("invalid query view"), "got: {bad_view}");
    }

    #[tokio::test]
    async fn six_tools_serialize_command_envelopes_and_temporary_legacy_aliases_work() {
        let clock = ManualClock::from_millis(2_000_000).unwrap();
        let broker = test_broker(&clock);

        let alice = BrokerMcpHandler::new(broker.clone());
        let bob = BrokerMcpHandler::new(broker.clone());

        // Fresh register has no pending messages -> caller_awareness is omitted.
        let reg_alice = call_ok(
            &alice,
            "register",
            json!({ "session_id": "alice", "vendor": "codex", "workspace": "/repo/app" }),
        )
        .await;
        assert!(reg_alice.get("caller_awareness").is_none());

        let reg_bob = call_ok(
            &bob,
            "register",
            json!({ "session_id": "bob", "vendor": "codex", "workspace": "/repo/app" }),
        )
        .await;
        assert!(reg_bob.get("caller_awareness").is_none());

        // `send` creates a pending outbound message -> caller_awareness is present on send & rendered footer.
        let sent1 = call_ok(
            &alice,
            "send",
            json!({ "to_session": "bob", "thread_id": "t1", "body": "msg-1" }),
        )
        .await;
        let msg1_id = sent1["message"]["id"].as_i64().unwrap();
        assert_eq!(sent1["caller_awareness"]["pending_outbound_total"], 1);
        assert!(
            sent1["rendered"]
                .as_str()
                .unwrap()
                .contains("Unread outbound (1): #1 → bob: t1"),
            "rendered={:?}",
            sent1["rendered"]
        );

        // Second `send` via new name, then `revoke` via new name keeps caller_awareness for msg1.
        let sent2 = call_ok(
            &alice,
            "send",
            json!({ "to_session": "bob", "body": "msg-2-revoke" }),
        )
        .await;
        let msg2_id = sent2["message"]["id"].as_i64().unwrap();
        assert_eq!(sent2["caller_awareness"]["pending_outbound_total"], 2);

        let revoked = call_ok(&alice, "revoke", json!({ "message_id": msg2_id })).await;
        assert_eq!(revoked["message"]["state"], "revoked");
        assert_eq!(revoked["caller_awareness"]["pending_outbound_total"], 1);

        // `wait` on bob drains msg1; bob has 0 pending outbound/inbound after drain -> awareness omitted.
        let waited = call_ok(&bob, "wait", json!({ "timeout_seconds": 0 })).await;
        assert_eq!(waited["messages"].as_array().unwrap().len(), 1);
        assert!(waited.get("caller_awareness").is_none());

        // Bob sends a pending message to alice, then calls `ack` on msg1 -> ack envelope carries awareness.
        call_ok(
            &bob,
            "send",
            json!({ "to_session": "alice", "body": "reply-pending" }),
        )
        .await;
        let acked = call_ok(
            &bob,
            "ack",
            json!({ "message_id": msg1_id, "status": "accepted" }),
        )
        .await;
        assert_eq!(acked["message"]["ack_state"], "accepted");
        assert_eq!(acked["caller_awareness"]["pending_outbound_total"], 1);

        // Retired legacy MCP tool names and unknown tools return METHOD_NOT_FOUND.
        for retired in [
            "list_sessions",
            "send_message",
            "revoke_message",
            "wait_for_message",
            "ack_message",
            "nonexistent",
        ] {
            let err = alice
                .dispatch_tool(retired, json!({}), None, None, CancellationToken::new())
                .await
                .unwrap_err();
            assert_eq!(
                err.code,
                ErrorCode::METHOD_NOT_FOUND,
                "expected METHOD_NOT_FOUND for retired tool {retired}"
            );
        }
    }

    #[tokio::test]
    async fn wait_registers_and_honors_session_cancellation() {
        let clock = ManualClock::from_millis(3_000_000).unwrap();
        let broker = test_broker(&clock);
        let cancellations = McpSessionCancellations::new();
        let handler =
            BrokerMcpHandler::with_session_cancellations(broker.clone(), cancellations.clone());
        let session_name = "listener-0";
        let mcp_id = "mcp-session-0";

        call_ok(
            &handler,
            "register",
            json!({
                "session_id": session_name,
                "vendor": "codex",
                "workspace": "/repo/app",
                "mode": "listen"
            }),
        )
        .await;

        let waiter_handler = handler.clone();
        let waiter_mcp_id = mcp_id.to_owned();
        let task = tokio::spawn(async move {
            waiter_handler
                .dispatch_tool(
                    "wait",
                    json!({ "timeout_seconds": -1 }),
                    Some(waiter_mcp_id),
                    None,
                    CancellationToken::new(),
                )
                .await
                .unwrap()
        });

        // Wait until the parked waiter registers its cancellation token.
        let mut cancelled = 0;
        for _ in 0..50 {
            tokio::task::yield_now().await;
            cancelled = cancellations.cancel_session(mcp_id);
            if cancelled > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            cancelled, 1,
            "wait must register a session cancellation token"
        );

        let result = tokio::time::timeout(Duration::from_millis(200), task)
            .await
            .expect("cancelled waiter must exit promptly")
            .unwrap();
        assert_eq!(tool_error_text(&result), "MCP session closed");
    }

    #[tokio::test]
    async fn register_query_and_send_filter_support_conversation_id_and_metadata() {
        let clock = ManualClock::from_millis(4_000_000).unwrap();
        let broker = test_broker(&clock);

        let alice = BrokerMcpHandler::new(broker.clone());
        let bob = BrokerMcpHandler::new(broker.clone());
        let coord = BrokerMcpHandler::new(broker.clone());

        // 1. Register alice with conversation_id + metadata; verify both appear on session and active_peers.
        let reg_alice = call_ok(
            &alice,
            "register",
            json!({
                "session_id": "alice",
                "vendor": "antigravity",
                "workspace": "/repo/app",
                "conversation_id": "conv-alpha-01",
                "metadata": { "pane": "pane-1", "role": "implementer" }
            }),
        )
        .await;
        let alice_secret = reg_alice["session_secret"].as_str().unwrap().to_owned();
        assert_eq!(reg_alice["session"]["conversation_id"], "conv-alpha-01");
        assert_eq!(
            reg_alice["session"]["metadata"],
            json!({ "pane": "pane-1", "role": "implementer" })
        );
        assert_eq!(
            reg_alice["active_peers"][0]["conversation_id"],
            "conv-alpha-01"
        );
        assert_eq!(
            reg_alice["active_peers"][0]["metadata"],
            json!({ "pane": "pane-1", "role": "implementer" })
        );

        // 2. Register bob WITHOUT conversation_id/metadata; verify both keys are omitted on wire.
        let reg_bob = call_ok(
            &bob,
            "register",
            json!({
                "session_id": "bob",
                "vendor": "codex",
                "workspace": "/repo/app"
            }),
        )
        .await;
        assert!(reg_bob["session"].get("conversation_id").is_none());
        assert!(reg_bob["session"].get("metadata").is_none());
        let bob_peer = reg_bob["active_peers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["session_id"] == "bob")
            .unwrap();
        assert!(bob_peer.get("conversation_id").is_none());
        assert!(bob_peer.get("metadata").is_none());

        // 3. Invalid conversation_id and invalid metadata return clean MCP tool errors.
        let bad_conv = call_err(
            &coord,
            "register",
            json!({
                "session_id": "bad-conv",
                "vendor": "codex",
                "workspace": "/repo/app",
                "conversation_id": "conv\nnewline"
            }),
        )
        .await;
        assert!(bad_conv.contains("control characters"), "got: {bad_conv}");

        let bad_meta = call_err(
            &coord,
            "register",
            json!({
                "session_id": "bad-meta",
                "vendor": "codex",
                "workspace": "/repo/app",
                "metadata": { " ": "blank-key" }
            }),
        )
        .await;
        assert!(bad_meta.contains("metadata"), "got: {bad_meta}");

        // 4. Secret-authenticated reconnect preserves omitted conversation_id and merges metadata.
        let alice_reconnect = BrokerMcpHandler::new(broker.clone());
        let refreshed = call_ok(
            &alice_reconnect,
            "register",
            json!({
                "session_id": "alice",
                "vendor": "antigravity",
                "workspace": "/repo/app",
                "session_secret": alice_secret,
                "metadata": { "transcript": "/logs/conv-alpha-01.jsonl" }
            }),
        )
        .await;
        assert_eq!(refreshed["created"], false);
        assert_eq!(refreshed["session"]["conversation_id"], "conv-alpha-01");
        assert_eq!(
            refreshed["session"]["metadata"],
            json!({
                "pane": "pane-1",
                "role": "implementer",
                "transcript": "/logs/conv-alpha-01.jsonl"
            })
        );

        // 5. `query` sessions view filters by exact and glob `conversation_id` and omits unset keys.
        let matched = call_ok(
            &coord,
            "query",
            json!({ "view": "sessions", "conversation_id": "conv-alpha-*" }),
        )
        .await;
        let items = matched["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["session_id"], "alice");
        assert_eq!(items[0]["conversation_id"], "conv-alpha-01");
        assert_eq!(
            items[0]["metadata"]["transcript"],
            "/logs/conv-alpha-01.jsonl"
        );

        let all_sessions = call_ok(&coord, "query", json!({ "view": "sessions" })).await;
        let bob_row = all_sessions["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["session_id"] == "bob")
            .unwrap();
        assert!(bob_row.get("conversation_id").is_none());
        assert!(bob_row.get("metadata").is_none());

        // 6. `send` `to_filter.conversation_id` routes exclusively to matching peers.
        call_ok(
            &coord,
            "register",
            json!({
                "session_id": "coord",
                "vendor": "claude-code",
                "workspace": "/repo/app",
                "conversation_id": "conv-coord-00"
            }),
        )
        .await;
        let sent = call_ok(
            &coord,
            "send",
            json!({
                "to_filter": { "conversation_id": "conv-alpha-*" },
                "max_recipients": 2,
                "body": "targeted by conversation_id"
            }),
        )
        .await;
        assert_eq!(sent["matched_sessions"], json!(["alice"]));
        assert_eq!(sent["recipients_count"], 1);
    }

    #[tokio::test]
    async fn send_with_wait_reply_binds_authorization_time_epoch_even_if_reclaimed_mid_wait() {
        let clock = ManualClock::from_millis(1_700_000_000_000).unwrap();
        let broker = test_broker(&clock);

        let alice_initial = BrokerMcpHandler::new(broker.clone());
        let alice_reg = call_ok(
            &alice_initial,
            "register",
            json!({
                "session_id": "alice",
                "vendor": "codex",
                "workspace": "/repo/alice",
                "supports_claude_channel": false
            }),
        )
        .await;
        assert_eq!(alice_reg["session"]["session_epoch"], 1);
        let alice_old_secret = alice_reg["session_secret"].as_str().unwrap().to_owned();

        let bob = BrokerMcpHandler::new(broker.clone());
        call_ok(
            &bob,
            "register",
            json!({
                "session_id": "bob",
                "vendor": "codex",
                "workspace": "/repo/bob",
                "supports_claude_channel": false
            }),
        )
        .await;

        // Unbound connection sends as `alice` (epoch 1) and blocks waiting for `bob`'s reply.
        let stale_sender = BrokerMcpHandler::new(broker.clone());
        let sender_task = {
            let handler = stale_sender.clone();
            tokio::spawn(async move {
                call_ok(
                    &handler,
                    "send",
                    json!({
                        "from_session": "alice",
                        "session_secret": alice_old_secret,
                        "to_session": "bob",
                        "body": "ping before reclaim",
                        "wait_reply_seconds": 5
                    }),
                )
                .await
            })
        };

        // Wait until `alice`'s message arrives for `bob` and the reply waiter is parked.
        let bob_wait = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let res = call_ok(&bob, "wait", json!({ "timeout_seconds": 0 })).await;
                if !res["messages"].as_array().unwrap().is_empty() {
                    return res;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("bob must receive ping");
        assert_eq!(bob_wait["messages"].as_array().unwrap().len(), 1);

        // Advance clock past TTL (3600s default): while `stale_sender`'s scoped reply waiter is
        // still active, `has_active_waiter` includes `reply_waiters`, so unauthenticated reclaim
        // must fail closed.
        clock.advance_ms(4_000_000);
        let alice_new = BrokerMcpHandler::new(broker.clone());
        let blocked_reclaim = call_err(
            &alice_new,
            "register",
            json!({
                "session_id": "alice",
                "vendor": "antigravity",
                "workspace": "/repo/alice-new",
                "supports_claude_channel": false
            }),
        )
        .await;
        assert!(
            blocked_reclaim.contains("unauthorized"),
            "active reply waiter must block unauthenticated reclaim, got: {blocked_reclaim}"
        );

        // Authenticated clean exit cancels the parked reply waiter and allows `alice_new` to
        // reclaim `alice` at epoch 2 while `sender_task` finishes and binds its authorization-time
        // epoch 1.
        broker
            .cancel_waiter_and_mark_exited(&crate::core::SessionId::parse("alice").unwrap())
            .await
            .unwrap();
        let reclaimed = call_ok(
            &alice_new,
            "register",
            json!({
                "session_id": "alice",
                "vendor": "antigravity",
                "workspace": "/repo/alice-new",
                "supports_claude_channel": false
            }),
        )
        .await;
        assert_eq!(reclaimed["created"], true);
        assert_eq!(reclaimed["session"]["session_epoch"], 2);

        let _send_resp = tokio::time::timeout(Duration::from_secs(2), sender_task)
            .await
            .expect("parked send must complete after cancellation")
            .unwrap();

        // `stale_sender` must have bound authorization-time epoch 1 (NOT post-reclaim epoch 2),
        // so any subsequent tool call fails closed with UnauthorizedSession.
        assert_eq!(
            stale_sender.current_bound_session(),
            Some((crate::core::SessionId::parse("alice").unwrap(), 1))
        );
        let err = call_err(&stale_sender, "wait", json!({ "timeout_seconds": 0 })).await;
        assert!(
            err.contains("unauthorized"),
            "expected unauthorized error for stale epoch binding, got: {err}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn send_handoff_to_parked_waiter_and_default_min_age_footer_separation() {
        let clock = ManualClock::from_millis(5_000_000).unwrap();
        let broker = test_broker_with_defaults(&clock);

        let alice = BrokerMcpHandler::new(broker.clone());
        let bob = BrokerMcpHandler::new(broker.clone());
        let charlie = BrokerMcpHandler::new(broker.clone());

        call_ok(
            &alice,
            "register",
            json!({ "session_id": "alice", "vendor": "codex", "workspace": "/repo/app" }),
        )
        .await;
        call_ok(
            &bob,
            "register",
            json!({ "session_id": "bob", "vendor": "codex", "workspace": "/repo/app", "mode": "listen" }),
        )
        .await;
        call_ok(
            &charlie,
            "register",
            json!({ "session_id": "charlie", "vendor": "codex", "workspace": "/repo/app", "mode": "on-demand" }),
        )
        .await;

        // 1. Parked MCP `wait` listener (`bob`) drains within the bounded handoff window so
        //    `send` returns `state: "delivered"` and omits `caller_awareness`.
        let bob_waiter_handler = bob.clone();
        let bob_wait_task = tokio::spawn(async move {
            call_ok(
                &bob_waiter_handler,
                "wait",
                json!({ "timeout_seconds": -1 }),
            )
            .await
        });
        let bob_id = crate::core::SessionId::parse("bob").unwrap();
        tokio::time::timeout(Duration::from_secs(1), async {
            while !broker.active_listeners().contains(&bob_id) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("bob wait must register in WakeupHub");

        let started = tokio::time::Instant::now();
        let delivered_send = call_ok(
            &alice,
            "send",
            json!({ "to_session": "bob", "thread_id": "live", "body": "instant mcp handoff" }),
        )
        .await;
        assert!(
            started.elapsed() < crate::broker::SEND_HANDOFF_TIMEOUT,
            "MCP send handoff must settle via Notify well before timeout, elapsed={:?}",
            started.elapsed()
        );
        assert_eq!(delivered_send["message"]["state"], "delivered");
        assert!(delivered_send["message"]["delivered_at"].as_i64().is_some());
        assert_eq!(delivered_send["recipient_status"], "listening");
        assert!(
            delivered_send.get("caller_awareness").is_none(),
            "delivered handoff must omit caller_awareness: {delivered_send:?}"
        );
        assert!(
            !delivered_send["rendered"]
                .as_str()
                .unwrap()
                .contains("Unread outbound"),
            "rendered={:?}",
            delivered_send["rendered"]
        );

        let bob_waited = tokio::time::timeout(Duration::from_secs(1), bob_wait_task)
            .await
            .expect("bob wait must return")
            .unwrap();
        assert_eq!(bob_waited["messages"].as_array().unwrap().len(), 1);

        // 2. Idle peer (`charlie`) returns `state: "pending"` with immediate structured JSON
        //    `caller_awareness.pending_outbound`, while the shipped 30s default suppresses the
        //    human `⏳ Unread outbound` footer until aged >= 30s.
        let idle_send = call_ok(
            &alice,
            "send",
            json!({ "to_session": "charlie", "thread_id": "later", "body": "waiting" }),
        )
        .await;
        assert_eq!(idle_send["message"]["state"], "pending");
        assert_eq!(idle_send["caller_awareness"]["pending_outbound_total"], 1);
        assert_eq!(
            idle_send["caller_awareness"]["pending_outbound"][0]["to_session"],
            "charlie"
        );
        assert_eq!(
            idle_send["caller_awareness"]["pending_outbound"][0]["age_seconds"],
            0
        );
        assert!(
            !idle_send["rendered"]
                .as_str()
                .unwrap()
                .contains("Unread outbound"),
            "0s idle send must suppress rendered footer under default 30s min_age: {:?}",
            idle_send["rendered"]
        );

        clock.advance_secs(30);
        let aged_send = call_ok(
            &alice,
            "send",
            json!({ "to_session": "charlie", "body": "follow up" }),
        )
        .await;
        assert_eq!(aged_send["caller_awareness"]["pending_outbound_total"], 2);
        let aged_rendered = aged_send["rendered"].as_str().unwrap();
        assert!(
            aged_rendered.contains("⏳ Unread outbound (1): #2 → charlie: later (idle, 30s ago"),
            "expected only the 30s-old message in rendered footer, got: {aged_rendered:?}"
        );

        // 3. Closed-loop resolution over MCP: charlie reads both #2 (surfaced in the aged footer)
        //    and #3 (brand new at 0s, NOT surfaced). Alice's next MCP command emits `✅ Read`
        //    strictly for #2 (with accurate elapsed duration) and omits #3, and a subsequent
        //    MCP command emits zero duplicate resolutions.
        clock.advance_secs(12);
        let charlie_waited = call_ok(&charlie, "wait", json!({ "timeout_seconds": 0 })).await;
        assert_eq!(charlie_waited["messages"].as_array().unwrap().len(), 2);

        let alice_resolved = call_ok(
            &alice,
            "send",
            json!({ "to_session": "charlie", "body": "next turn" }),
        )
        .await;
        let resolved = alice_resolved["caller_awareness"]["resolved_outbound"]
            .as_array()
            .expect("expected resolved_outbound array");
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0]["message_id"], 2);
        assert_eq!(resolved[0]["to_session"], "charlie");
        assert_eq!(resolved[0]["thread_id"], "later");
        assert_eq!(resolved[0]["state"], "delivered");
        assert_eq!(resolved[0]["waited_seconds"], 42);
        let resolved_rendered = alice_resolved["rendered"].as_str().unwrap();
        assert!(
            resolved_rendered.contains("✅ Read: #2 → charlie: later (after 42s)"),
            "expected ✅ Read resolution in MCP rendered output, got: {resolved_rendered:?}"
        );

        let alice_second = call_ok(&alice, "query", json!({ "view": "sessions" })).await;
        assert!(
            alice_second["caller_awareness"]
                .get("resolved_outbound")
                .is_none(),
            "subsequent MCP command must omit resolved_outbound: {alice_second:?}"
        );
    }
}
