use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use rmcp::model::{
    CallToolRequestParams, CallToolResult, ContentBlock, ErrorCode, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerInfo, Tool, ToolsCapability,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{ErrorData as McpError, ServerHandler};
use serde::Serialize;

use crate::broker::{BrokerError, BrokerService};
use crate::core::SessionId;
use crate::protocol::mcp::{
    ListSessionsParams, RegisterParams, RevokeMessageParams, SendMessageParams,
    WaitForMessageParams, tool_definitions,
};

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
}

impl BrokerMcpHandler {
    pub fn new(broker: BrokerService) -> Self {
        let tools = tool_definitions(broker.display_format());
        Self {
            broker,
            tools,
            bound_session: Arc::new(Mutex::new(None)),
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
            "Local peer-to-peer MCP messaging broker. Call register first, list_sessions to discover peers, send_message to message a peer, revoke_message to cancel a pending outbound message, and wait_for_message (or Claude Channels notifications) to receive messages."
                .to_owned(),
        );
        info
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl std::future::Future<Output = Result<ListToolsResult, McpError>> + Send + '_ {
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
            let bound = handler.current_bound_session();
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
                            handler.set_bound_session(resp.session.session_id.clone());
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
                    match broker.send_message(params, bound.as_ref()).await {
                        Ok(resp) => {
                            if bound.is_none() {
                                if let Some(ref msg) = resp.message {
                                    handler.set_bound_session(msg.from_session.clone());
                                } else if let Some(ref raw) = requested_from
                                    && let Ok(parsed) = SessionId::parse(raw)
                                {
                                    handler.set_bound_session(parsed);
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
                                handler.set_bound_session(resp.message.from_session.clone());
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
                    match broker
                        .wait_for_message(params, bound.as_ref(), Some(context.peer), context.ct)
                        .await
                    {
                        Ok((session_id, resp)) => {
                            if bound.is_none() {
                                handler.set_bound_session(session_id);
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
