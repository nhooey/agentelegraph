//! MCP wire DTOs, tool schema validation, and Streamable HTTP endpoint probe.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use agentelegraph::client::mcp::McpHttpClient;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const EXPECTED_MCP_TOOLS: [&str; 6] = [
    "ack_message",
    "list_sessions",
    "register",
    "revoke_message",
    "send_message",
    "wait_for_message",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ProbeOutcome {
    pub(crate) ok: bool,
    pub(crate) server_name: String,
    pub(crate) tools: Vec<String>,
    pub(crate) missing_tools: Vec<String>,
    pub(crate) error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ToolValidation {
    pub(crate) ok: bool,
    pub(crate) present: Vec<String>,
    pub(crate) missing: Vec<String>,
    pub(crate) error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct JsonRpcResponseDto {
    #[serde(default)]
    pub(super) id: Option<u64>,
    #[serde(default)]
    pub(super) result: Option<Value>,
    #[serde(default)]
    pub(super) error: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
struct ServerInfoDto {
    #[serde(default)]
    name: String,
}

#[derive(Debug, Clone, Deserialize)]
struct InitializeResultDto {
    #[serde(default, rename = "serverInfo")]
    server_info: Option<ServerInfoDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ToolInputSchemaDto {
    #[serde(default, rename = "type")]
    pub(crate) schema_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct McpToolDefinitionDto {
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) description: Option<String>,
    #[serde(default, rename = "inputSchema")]
    pub(crate) input_schema: Option<ToolInputSchemaDto>,
}

#[derive(Debug, Clone, Deserialize)]
struct ToolsListResultDto {
    tools: Vec<McpToolDefinitionDto>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct PeerSessionIdDto {
    #[serde(default)]
    pub(super) session_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct RegisterToolResultDto {
    #[serde(default)]
    pub(crate) session_secret: Option<String>,
    #[serde(default)]
    pub(crate) created: bool,
    #[serde(default)]
    pub(super) active_peers: Vec<PeerSessionIdDto>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ListSessionsToolResultDto {
    #[serde(default)]
    pub(super) sessions: Vec<PeerSessionIdDto>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct MessageMetaDto {
    #[serde(default)]
    pub(super) id: Option<i64>,
    #[serde(default)]
    pub(super) state: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct InboundMessageDto {
    #[serde(default)]
    pub(crate) id: Option<i64>,
    #[serde(default)]
    pub(crate) from_session: Option<String>,
    #[serde(default)]
    pub(crate) body: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct SendMessageToolResultDto {
    #[serde(default)]
    pub(super) message: Option<MessageMetaDto>,
    #[serde(default)]
    pub(super) recipient_status: Option<String>,
    #[serde(default)]
    pub(super) reply_timed_out: bool,
    #[serde(default)]
    pub(super) reply: Option<InboundMessageDto>,
    #[serde(default)]
    pub(super) rendered: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct RevokeMessageToolResultDto {
    #[serde(default)]
    pub(super) message: Option<MessageMetaDto>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct WaitForMessageToolResultDto {
    #[serde(default)]
    pub(crate) cancelled: bool,
    #[serde(default)]
    pub(crate) broker_restarting: bool,
    #[serde(default)]
    pub(crate) timed_out: bool,
    #[serde(default)]
    pub(crate) messages: Vec<InboundMessageDto>,
    #[serde(default)]
    pub(crate) rendered: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct RegisterToolArgs<'a> {
    pub(super) session_id: &'a str,
    pub(super) vendor: &'a str,
    pub(super) workspace: &'a str,
    pub(super) mode: &'a str,
    pub(super) description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) session_secret: Option<&'a str>,
}

#[derive(Debug, Serialize)]
pub(super) struct SendMessageToolArgs<'a> {
    pub(super) from_session: &'a str,
    pub(super) session_secret: &'a str,
    pub(super) to_session: &'a str,
    pub(super) body: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) wait_reply_seconds: Option<u64>,
}

#[derive(Debug, Serialize)]
pub(super) struct RevokeMessageToolArgs<'a> {
    pub(super) from_session: &'a str,
    pub(super) session_secret: &'a str,
    pub(super) message_id: i64,
}

#[derive(Debug, Serialize)]
pub(super) struct WaitForMessageToolArgs<'a> {
    pub(super) session_id: &'a str,
    pub(super) session_secret: &'a str,
    pub(super) timeout_seconds: i64,
}

pub(crate) fn validate_tool_definitions(tools: &[McpToolDefinitionDto]) -> ToolValidation {
    let by_name: BTreeMap<&str, &McpToolDefinitionDto> = tools
        .iter()
        .map(|tool| (tool.name.as_str(), tool))
        .collect();

    let present: Vec<String> = by_name.keys().map(|name| (*name).to_owned()).collect();
    let expected_set: BTreeSet<&str> = EXPECTED_MCP_TOOLS.into_iter().collect();
    let missing: Vec<String> = expected_set
        .iter()
        .filter(|name| !by_name.contains_key(**name))
        .map(|name| (*name).to_owned())
        .collect();

    if !missing.is_empty() {
        return ToolValidation {
            ok: false,
            present,
            error: Some(format!(
                "missing expected MCP tools: {}",
                missing.join(", ")
            )),
            missing,
        };
    }

    let invalid_schemas: Vec<&str> = EXPECTED_MCP_TOOLS
        .iter()
        .copied()
        .filter(|name| {
            let Some(tool) = by_name.get(*name) else {
                return true;
            };
            let schema_ok = tool
                .input_schema
                .as_ref()
                .and_then(|s| s.schema_type.as_deref())
                == Some("object");
            let desc_ok = tool
                .description
                .as_deref()
                .is_some_and(|d| !d.trim().is_empty());
            !schema_ok || !desc_ok
        })
        .collect();

    if !invalid_schemas.is_empty() {
        return ToolValidation {
            ok: false,
            present,
            missing: Vec::new(),
            error: Some(format!(
                "tools with invalid schema or empty description: {}",
                invalid_schemas.join(", ")
            )),
        };
    }

    ToolValidation {
        ok: true,
        present,
        missing: Vec::new(),
        error: None,
    }
}

pub(crate) fn extract_tools_list(result: Value) -> Result<Vec<McpToolDefinitionDto>, String> {
    serde_json::from_value::<ToolsListResultDto>(result)
        .map(|dto| dto.tools)
        .map_err(|err| format!("tools/list missing tools array: {err}"))
}

pub(crate) async fn probe_mcp_endpoint(mcp_url: &str, timeout: Duration) -> ProbeOutcome {
    let expected_all: Vec<String> = EXPECTED_MCP_TOOLS.iter().map(|s| (*s).to_owned()).collect();
    let (mut mcp, init_result) =
        match McpHttpClient::connect_with_timeout(mcp_url, "agentelegraph-mux-e2e-probe", timeout)
            .await
        {
            Ok(pair) => pair,
            Err(err) => {
                return ProbeOutcome {
                    ok: false,
                    server_name: String::new(),
                    tools: Vec::new(),
                    missing_tools: expected_all,
                    error: Some(err.to_string()),
                };
            }
        };

    let server_name = serde_json::from_value::<InitializeResultDto>(init_result)
        .ok()
        .and_then(|dto| dto.server_info)
        .map(|info| info.name)
        .unwrap_or_default();

    let tools_res = mcp
        .list_tools()
        .await
        .map_err(|err| err.to_string())
        .and_then(extract_tools_list);
    let tools = match tools_res {
        Ok(t) => t,
        Err(err) => {
            return ProbeOutcome {
                ok: false,
                server_name,
                tools: Vec::new(),
                missing_tools: expected_all,
                error: Some(err),
            };
        }
    };

    let val = validate_tool_definitions(&tools);
    let ok = val.ok && server_name == "agentelegraph";
    let error = if !val.ok {
        val.error
    } else if server_name != "agentelegraph" {
        Some(format!("unexpected serverInfo.name={server_name:?}"))
    } else {
        None
    };

    ProbeOutcome {
        ok,
        server_name,
        tools: val.present,
        missing_tools: val.missing,
        error,
    }
}
