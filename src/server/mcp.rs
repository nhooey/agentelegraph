use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use rmcp::model::{
    CallToolRequestParams, CallToolResult, ContentBlock, ErrorCode, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerInfo, Tool, ToolsCapability,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{ErrorData as McpError, ServerHandler};
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::broker::{BrokerError, BrokerService};
use crate::core::SessionId;
use crate::protocol::mcp::{
    ListSessionsParams, RegisterParams, RevokeMessageParams, SendMessageParams,
    WaitForMessageParams, tool_definitions,
};

const MCP_SESSION_ID_HEADER: &str = "mcp-session-id";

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

/// `rmcp::ServerHandler` exposing `agentelegraph`'s five peer-messaging tools
/// and advertising experimental `claude/channel` support.
///
/// One instance is created per Streamable HTTP `Mcp-Session-Id` connection, so
/// `bound_session` binds this HTTP connection to its registered `SessionId`.
#[derive(Clone)]
pub struct BrokerMcpHandler {
    broker: BrokerService,
    tools: Vec<Tool>,
    bound_session: Arc<Mutex<Option<SessionId>>>,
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
        self.set_bound_session(session_id.clone());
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
        let mut experimental = BTreeMap::new();
        experimental.insert("claude/channel".to_owned(), serde_json::Map::new());

        let mut capabilities = ServerCapabilities::default();
        let mut tools_cap = ToolsCapability::default();
        tools_cap.list_changed = Some(false);
        capabilities.tools = Some(tools_cap);
        capabilities.experimental = Some(experimental);

        let mut info = ServerInfo::new(capabilities);
        info.server_info = Implementation::new("agentelegraph", crate::VERSION);
        info.instructions = Some(
            "Local peer MCP broker: register, list_sessions, send_message, revoke_message, wait_for_message (or Claude Channels)."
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
            let bound = match handler.current_bound_session() {
                Some(id) => Some(id),
                None => {
                    if let Some(ref mcp_id) = mcp_session_id
                        && let Ok(Some(stored)) = broker.load_mcp_session(mcp_id).await
                        && let Some(restored) = stored.bound_session_id
                    {
                        handler.set_bound_session(restored.clone());
                        Some(restored)
                    } else {
                        None
                    }
                }
            };
            match request.name.as_ref() {
                "register" => {
                    let params: RegisterParams = match serde_json::from_value(args) {
                        Ok(p) => p,
                        Err(err) => {
                            return Ok(tool_error_result(&format!("invalid arguments: {err}")));
                        }
                    };
                    match broker
                        .register(params, bound.as_ref(), Some(context.peer))
                        .await
                    {
                        Ok(resp) => {
                            handler
                                .persist_bound_session(
                                    mcp_session_id.as_deref(),
                                    resp.session.session_id.clone(),
                                )
                                .await;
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
                    let requested_from = params.from_session.clone();
                    match broker
                        .send_message_with_cancel(params, bound.as_ref(), context.ct)
                        .await
                    {
                        Ok(resp) => {
                            if bound.is_none() {
                                if let Some(ref msg) = resp.message {
                                    handler
                                        .persist_bound_session(
                                            mcp_session_id.as_deref(),
                                            msg.from_session.clone(),
                                        )
                                        .await;
                                } else if let Some(ref raw) = requested_from
                                    && let Ok(parsed) = SessionId::parse(raw)
                                {
                                    handler
                                        .persist_bound_session(mcp_session_id.as_deref(), parsed)
                                        .await;
                                }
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
                    match broker.revoke_message(params, bound.as_ref()).await {
                        Ok(resp) => {
                            if bound.is_none() {
                                handler
                                    .persist_bound_session(
                                        mcp_session_id.as_deref(),
                                        resp.message.from_session.clone(),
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

                    let was_unbound = bound.is_none();
                    let handler_for_bind = handler.clone();
                    let mcp_id_for_bind = mcp_session_id.clone();
                    let wait_fut = broker.wait_for_message_with_on_bind(
                        params,
                        bound.as_ref(),
                        Some(context.peer),
                        context.ct,
                        move |session_id| {
                            if was_unbound {
                                handler_for_bind.set_bound_session(session_id.clone());
                                if let Some(mcp_id) = mcp_id_for_bind.clone() {
                                    let broker_for_bind = handler_for_bind.broker.clone();
                                    let session_id = session_id.clone();
                                    tokio::spawn(async move {
                                        let _ = broker_for_bind
                                            .bind_mcp_session(&mcp_id, &session_id)
                                            .await;
                                    });
                                }
                            }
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
                        Ok((session_id, resp)) => {
                            if was_unbound {
                                handler
                                    .persist_bound_session(mcp_session_id.as_deref(), session_id)
                                    .await;
                            }
                            ok_json_result(&resp)
                        }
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
