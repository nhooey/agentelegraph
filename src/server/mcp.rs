use std::collections::BTreeMap;

use rmcp::model::{
    CallToolRequestParams, CallToolResult, ContentBlock, ErrorCode, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerInfo, Tool, ToolsCapability,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{ErrorData as McpError, ServerHandler};
use serde::Serialize;

use crate::tools::schema::{
    ListSessionsParams, RegisterParams, SendMessageParams, WaitForMessageParams, tool_definitions,
};
use crate::tools::{BrokerService, ToolError};

/// `rmcp::ServerHandler` exposing `agentelegraph`'s four peer-messaging tools
/// and advertising experimental `claude/channel` support.
#[derive(Clone)]
pub struct BrokerMcpHandler {
    broker: BrokerService,
    tools: Vec<Tool>,
}

impl BrokerMcpHandler {
    pub fn new(broker: BrokerService) -> Self {
        Self {
            broker,
            tools: tool_definitions(),
        }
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
            "Local peer-to-peer MCP messaging broker. Call register first, list_sessions to discover peers, send_message to message a peer, and wait_for_message (or Claude Channels notifications) to receive messages."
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
        async move {
            let args = serde_json::Value::Object(request.arguments.unwrap_or_default());
            match request.name.as_ref() {
                "register" => {
                    let params: RegisterParams = match serde_json::from_value(args) {
                        Ok(p) => p,
                        Err(err) => {
                            return Ok(tool_error_result(&format!("invalid arguments: {err}")));
                        }
                    };
                    match broker.register(params, Some(context.peer)).await {
                        Ok(resp) => ok_json_result(&resp),
                        Err(err) => Ok(tool_error_result(&format_tool_error(&err))),
                    }
                }
                "list_sessions" => {
                    let params: ListSessionsParams = match serde_json::from_value(args) {
                        Ok(p) => p,
                        Err(err) => {
                            return Ok(tool_error_result(&format!("invalid arguments: {err}")));
                        }
                    };
                    match broker.list_sessions(params).await {
                        Ok(resp) => ok_json_result(&resp),
                        Err(err) => Ok(tool_error_result(&format_tool_error(&err))),
                    }
                }
                "send_message" => {
                    let params: SendMessageParams = match serde_json::from_value(args) {
                        Ok(p) => p,
                        Err(err) => {
                            return Ok(tool_error_result(&format!("invalid arguments: {err}")));
                        }
                    };
                    match broker.send_message(params).await {
                        Ok(resp) => ok_json_result(&resp),
                        Err(err) => Ok(tool_error_result(&format_tool_error(&err))),
                    }
                }
                "wait_for_message" => {
                    let params: WaitForMessageParams = match serde_json::from_value(args) {
                        Ok(p) => p,
                        Err(err) => {
                            return Ok(tool_error_result(&format!("invalid arguments: {err}")));
                        }
                    };
                    match broker.wait_for_message(params).await {
                        Ok(resp) => ok_json_result(&resp),
                        Err(err) => Ok(tool_error_result(&format_tool_error(&err))),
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

fn format_tool_error(err: &ToolError) -> String {
    err.to_string()
}
