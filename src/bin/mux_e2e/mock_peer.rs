use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufRead, Write};
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::cli::{EXIT_FAIL, EXIT_OK, MockPeerArgs};

pub(crate) const EXPECTED_MCP_TOOLS: [&str; 5] = [
    "list_sessions",
    "register",
    "revoke_message",
    "send_message",
    "wait_for_message",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct McpConnection {
    pub(crate) mcp_url: String,
    pub(crate) session_id: Option<String>,
    pub(crate) next_id: u64,
}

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PeerCommand {
    Noop,
    Quit,
    Ping,
    List,
    Wait { timeout_arg: String, tag: String },
    Send { target: String, body: String },
    Revoke { arg: String },
    Error(String),
}

pub(crate) fn parse_sse_data_lines(raw_text: &str) -> Vec<Value> {
    raw_text
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .filter_map(|item| serde_json::from_str::<Value>(item).ok())
        .collect()
}

pub(crate) fn parse_mcp_response_body(
    raw_text: &str,
    content_type: &str,
) -> Result<Option<Map<String, Value>>, String> {
    let stripped = raw_text.trim();
    if stripped.is_empty() {
        return Ok(None);
    }
    if content_type.contains("text/event-stream")
        || stripped.starts_with("data:")
        || stripped.starts_with(':')
    {
        let events = parse_sse_data_lines(stripped);
        let Some(last) = events.into_iter().last() else {
            let preview: String = stripped.chars().take(200).collect();
            return Err(format!("no JSON-RPC data frame in SSE body: {preview:?}"));
        };
        return match last {
            Value::Object(map) => Ok(Some(map)),
            other @ (Value::Null
            | Value::Bool(_)
            | Value::Number(_)
            | Value::String(_)
            | Value::Array(_)) => Err(format!("expected JSON object in SSE frame, got {other}")),
        };
    }

    match serde_json::from_str::<Value>(stripped) {
        Ok(Value::Object(map)) => Ok(Some(map)),
        _ => {
            let preview: String = stripped.chars().take(200).collect();
            Err(format!(
                "expected JSON object in MCP response, got {preview:?}"
            ))
        }
    }
}

pub(crate) fn validate_tool_definitions(tools: &[Value]) -> ToolValidation {
    let mut by_name: BTreeMap<String, &Map<String, Value>> = BTreeMap::new();
    for tool in tools {
        if let Some(obj) = tool.as_object()
            && let Some(name) = obj.get("name").and_then(Value::as_str)
        {
            by_name.insert(name.to_owned(), obj);
        }
    }

    let present: Vec<String> = by_name.keys().cloned().collect();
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
                .get("inputSchema")
                .and_then(Value::as_object)
                .and_then(|s| s.get("type"))
                .and_then(Value::as_str)
                == Some("object");
            let desc_ok = tool
                .get("description")
                .and_then(Value::as_str)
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

pub(crate) fn unwrap_tool_call_result(rpc_envelope: &Map<String, Value>) -> Result<Value, String> {
    if let Some(err) = rpc_envelope.get("error")
        && !err.is_null()
    {
        return Err(format!("JSON-RPC error: {err}"));
    }
    let Some(result) = rpc_envelope.get("result").and_then(Value::as_object) else {
        return Err(format!(
            "missing result object in JSON-RPC response: {rpc_envelope:?}"
        ));
    };
    let is_error = result.get("isError").and_then(Value::as_bool) == Some(true);
    let text_blocks: Vec<&str> = result
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .collect();
    let joined_text = text_blocks.join("\n");
    if is_error {
        return Err(if joined_text.is_empty() {
            "MCP tool returned isError=true".to_owned()
        } else {
            joined_text
        });
    }
    if let Ok(parsed) = serde_json::from_str::<Value>(&joined_text) {
        Ok(parsed)
    } else {
        Ok(Value::String(joined_text))
    }
}

fn build_http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .map_err(|err| format!("failed to build HTTP client: {err}"))
}

async fn post_jsonrpc(
    client: &reqwest::Client,
    mcp_url: &str,
    payload: &Value,
    session_id: Option<&str>,
    timeout: Duration,
) -> (Option<String>, Result<Option<Map<String, Value>>, String>) {
    let mut req = client
        .post(mcp_url)
        .timeout(timeout)
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .json(payload);
    if let Some(sid) = session_id {
        req = req.header("Mcp-Session-Id", sid);
    }

    let resp = match req.send().await {
        Ok(resp) => resp,
        Err(err) => {
            return (
                session_id.map(str::to_owned),
                Err(format!("connection error to {mcp_url}: {err}")),
            );
        }
    };

    let status = resp.status();
    let returned_sid = resp
        .headers()
        .get("mcp-session-id")
        .and_then(|h| h.to_str().ok())
        .map(str::to_owned)
        .or_else(|| session_id.map(str::to_owned));
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let raw_body = match resp.text().await {
        Ok(text) => text,
        Err(err) => {
            return (
                returned_sid,
                Err(format!("I/O error talking to {mcp_url}: {err}")),
            );
        }
    };

    if !status.is_success() {
        let preview: String = raw_body.chars().take(200).collect();
        return (
            returned_sid,
            Err(format!(
                "HTTP {} from {mcp_url}: {preview}",
                status.as_u16()
            )),
        );
    }

    (
        returned_sid,
        parse_mcp_response_body(&raw_body, &content_type),
    )
}

pub(crate) async fn connect_mcp(
    client: &reqwest::Client,
    mcp_url: &str,
    client_name: &str,
    timeout: Duration,
) -> Result<(McpConnection, Map<String, Value>), String> {
    let init_payload = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {
                "name": client_name,
                "version": "0.1.0"
            }
        }
    });
    let (sid, init_res) = post_jsonrpc(client, mcp_url, &init_payload, None, timeout).await;
    let init_map = init_res?.ok_or_else(|| "empty initialize response".to_owned())?;
    let init_result = init_map
        .get("result")
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(|| format!("invalid initialize response: {init_map:?}"))?;

    let notif_payload = json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    });
    let (sid2, notif_res) =
        post_jsonrpc(client, mcp_url, &notif_payload, sid.as_deref(), timeout).await;
    let _ = notif_res?;

    Ok((
        McpConnection {
            mcp_url: mcp_url.to_owned(),
            session_id: sid2,
            next_id: 2,
        },
        init_result,
    ))
}

pub(crate) async fn list_mcp_tools(
    client: &reqwest::Client,
    conn: McpConnection,
    timeout: Duration,
) -> (McpConnection, Result<Vec<Value>, String>) {
    let payload = json!({
        "jsonrpc": "2.0",
        "id": conn.next_id,
        "method": "tools/list",
        "params": {}
    });
    let next_conn = McpConnection {
        next_id: conn.next_id + 1,
        ..conn
    };
    let (_, resp_res) = post_jsonrpc(
        client,
        &next_conn.mcp_url,
        &payload,
        next_conn.session_id.as_deref(),
        timeout,
    )
    .await;
    let res = match resp_res {
        Ok(Some(map)) => match map
            .get("result")
            .and_then(Value::as_object)
            .and_then(|r| r.get("tools"))
            .and_then(Value::as_array)
        {
            Some(tools) => Ok(tools.clone()),
            None => Err(format!("tools/list missing tools array: {map:?}")),
        },
        Ok(None) => Err("empty response from tools/list".to_owned()),
        Err(err) => Err(err),
    };
    (next_conn, res)
}

pub(crate) async fn call_mcp_tool(
    client: &reqwest::Client,
    conn: McpConnection,
    tool_name: &str,
    arguments: Value,
    timeout: Duration,
) -> (McpConnection, Result<Value, String>) {
    let payload = json!({
        "jsonrpc": "2.0",
        "id": conn.next_id,
        "method": "tools/call",
        "params": {
            "name": tool_name,
            "arguments": arguments
        }
    });
    let next_conn = McpConnection {
        next_id: conn.next_id + 1,
        ..conn
    };
    let (_, resp_res) = post_jsonrpc(
        client,
        &next_conn.mcp_url,
        &payload,
        next_conn.session_id.as_deref(),
        timeout,
    )
    .await;
    let res = match resp_res {
        Ok(Some(map)) => unwrap_tool_call_result(&map),
        Ok(None) => Err("empty response from tools/call".to_owned()),
        Err(err) => Err(err),
    };
    (next_conn, res)
}

pub(crate) async fn probe_mcp_endpoint(mcp_url: &str, timeout: Duration) -> ProbeOutcome {
    let expected_all: Vec<String> = EXPECTED_MCP_TOOLS.iter().map(|s| (*s).to_owned()).collect();
    let client = match build_http_client() {
        Ok(c) => c,
        Err(err) => {
            return ProbeOutcome {
                ok: false,
                server_name: String::new(),
                tools: Vec::new(),
                missing_tools: expected_all,
                error: Some(err),
            };
        }
    };

    let (conn, init_result) =
        match connect_mcp(&client, mcp_url, "agentelegraph-mux-e2e-probe", timeout).await {
            Ok(pair) => pair,
            Err(err) => {
                return ProbeOutcome {
                    ok: false,
                    server_name: String::new(),
                    tools: Vec::new(),
                    missing_tools: expected_all,
                    error: Some(err),
                };
            }
        };

    let server_name = init_result
        .get("serverInfo")
        .and_then(Value::as_object)
        .and_then(|s| s.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();

    let (_, tools_res) = list_mcp_tools(&client, conn, timeout).await;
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

pub(crate) fn parse_peer_command(raw_line: &str) -> PeerCommand {
    let stripped = raw_line.trim();
    if stripped.is_empty() {
        return PeerCommand::Noop;
    }
    let mut iter = stripped.splitn(3, char::is_whitespace);
    let verb = iter.next().unwrap_or("").to_ascii_lowercase();
    let rest1 = iter.next().map(str::trim_start);
    let rest2 = iter.next().map(str::trim_start);

    match verb.as_str() {
        "quit" | "exit" => PeerCommand::Quit,
        "ping" => PeerCommand::Ping,
        "list" => PeerCommand::List,
        "wait" => {
            let tokens: Vec<&str> = stripped.split_whitespace().collect();
            let timeout_arg = tokens.get(1).copied().unwrap_or("15").to_owned();
            let tag = tokens.get(2).copied().unwrap_or("").to_owned();
            PeerCommand::Wait { timeout_arg, tag }
        }
        "send" => match (rest1, rest2) {
            (Some(target), Some(body)) if !target.is_empty() && !body.is_empty() => {
                PeerCommand::Send {
                    target: target.to_owned(),
                    body: body.to_owned(),
                }
            }
            _ => PeerCommand::Error("usage: send <to_session> <body>".to_owned()),
        },
        "revoke" => {
            let tokens: Vec<&str> = stripped.split_whitespace().collect();
            match tokens.get(1) {
                Some(arg) => PeerCommand::Revoke {
                    arg: (*arg).to_owned(),
                },
                None => PeerCommand::Error("usage: revoke <message_id|last>".to_owned()),
            }
        }
        other => PeerCommand::Error(format!("unknown command: {other}")),
    }
}

pub(crate) fn resolve_revoke_message_id(arg: &str, last_sent_id: Option<i64>) -> Option<i64> {
    if arg.eq_ignore_ascii_case("last") {
        return last_sent_id;
    }
    arg.parse::<i64>().ok()
}

pub(crate) fn format_received_lines(messages: &[Value]) -> Vec<String> {
    messages
        .iter()
        .filter_map(Value::as_object)
        .map(|msg| {
            let id = msg
                .get("id")
                .map_or_else(|| "None".to_owned(), Value::to_string);
            let from = msg
                .get("from_session")
                .and_then(Value::as_str)
                .unwrap_or("None");
            let body = msg.get("body").and_then(Value::as_str).unwrap_or("");
            format!("[RECV] id={id} from={from} body={body}")
        })
        .collect()
}

fn emit_line(text: &str) {
    let mut stdout = io::stdout().lock();
    let _ = writeln!(stdout, "{text}");
    let _ = stdout.flush();
}

struct PeerState {
    conn: McpConnection,
    session_id: String,
    session_secret: String,
    last_sent_id: Option<i64>,
}

async fn handle_command(
    client: &reqwest::Client,
    state: PeerState,
    cmd: PeerCommand,
) -> (PeerState, bool) {
    match cmd {
        PeerCommand::Noop => (state, false),
        PeerCommand::Quit => {
            emit_line(&format!("[BYE] {}", state.session_id));
            (state, true)
        }
        PeerCommand::Ping => {
            emit_line("[PONG]");
            (state, false)
        }
        PeerCommand::Error(msg) => {
            emit_line(&format!("[ERR] {msg}"));
            (state, false)
        }
        PeerCommand::List => {
            let (next_conn, res) = call_mcp_tool(
                client,
                state.conn,
                "list_sessions",
                json!({}),
                Duration::from_secs(15),
            )
            .await;
            let next_state = PeerState {
                conn: next_conn,
                ..state
            };
            match res {
                Ok(Value::Object(payload)) => {
                    let mut ids: Vec<String> = payload
                        .get("sessions")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|item| {
                            item.get("session_id")
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                        })
                        .collect();
                    ids.sort();
                    emit_line(&format!(
                        "[SESSIONS] count={} ids={}",
                        ids.len(),
                        ids.join(",")
                    ));
                }
                Ok(_) => emit_line("[ERR] list_sessions failed: unexpected payload"),
                Err(err) => emit_line(&format!("[ERR] list_sessions failed: {err}")),
            }
            (next_state, false)
        }
        PeerCommand::Send { target, body } => {
            let (next_conn, res) = call_mcp_tool(
                client,
                state.conn,
                "send_message",
                json!({
                    "from_session": state.session_id,
                    "to_session": target,
                    "body": body,
                }),
                Duration::from_secs(15),
            )
            .await;
            match res {
                Ok(Value::Object(payload)) => {
                    let msg = payload.get("message").and_then(Value::as_object);
                    let msg_id = msg.and_then(|m| m.get("id")).and_then(Value::as_i64);
                    let msg_state = msg
                        .and_then(|m| m.get("state"))
                        .and_then(Value::as_str)
                        .unwrap_or("unknown");
                    let recipient_status = payload
                        .get("recipient_status")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown");
                    let id_str = msg_id.map_or_else(|| "None".to_owned(), |id| id.to_string());
                    emit_line(&format!(
                        "[SENT] id={id_str} to={target} state={msg_state} status={recipient_status}"
                    ));
                    let next_last = msg_id.or(state.last_sent_id);
                    (
                        PeerState {
                            conn: next_conn,
                            last_sent_id: next_last,
                            ..state
                        },
                        false,
                    )
                }
                Ok(_) => {
                    emit_line("[ERR] send_message failed: unexpected payload");
                    (
                        PeerState {
                            conn: next_conn,
                            ..state
                        },
                        false,
                    )
                }
                Err(err) => {
                    emit_line(&format!("[ERR] send_message failed: {err}"));
                    (
                        PeerState {
                            conn: next_conn,
                            ..state
                        },
                        false,
                    )
                }
            }
        }
        PeerCommand::Revoke { arg } => {
            let Some(resolved_id) = resolve_revoke_message_id(&arg, state.last_sent_id) else {
                emit_line(&format!("[ERR] invalid message id for revoke: {arg}"));
                return (state, false);
            };
            let (next_conn, res) = call_mcp_tool(
                client,
                state.conn,
                "revoke_message",
                json!({
                    "from_session": state.session_id,
                    "message_id": resolved_id,
                }),
                Duration::from_secs(15),
            )
            .await;
            let next_state = PeerState {
                conn: next_conn,
                ..state
            };
            match res {
                Ok(Value::Object(payload)) => {
                    let msg_state = payload
                        .get("message")
                        .and_then(Value::as_object)
                        .and_then(|m| m.get("state"))
                        .and_then(Value::as_str)
                        .unwrap_or("unknown");
                    emit_line(&format!("[REVOKED] id={resolved_id} state={msg_state}"));
                }
                Ok(_) => emit_line("[ERR] revoke_message failed: unexpected payload"),
                Err(err) => emit_line(&format!("[ERR] revoke_message failed: {err}")),
            }
            (next_state, false)
        }
        PeerCommand::Wait { timeout_arg, tag } => {
            let Ok(wait_seconds) = timeout_arg.parse::<i64>() else {
                emit_line(&format!("[ERR] invalid wait timeout: {timeout_arg}"));
                return (state, false);
            };
            let tag_suffix = if tag.is_empty() {
                String::new()
            } else {
                format!(" tag={tag}")
            };
            emit_line(&format!(
                "[WAIT_BEGIN] session_id={} timeout={wait_seconds}{tag_suffix}",
                state.session_id
            ));
            let http_timeout = if wait_seconds < 0 {
                Duration::from_secs(3600)
            } else {
                Duration::from_secs(u64::try_from(wait_seconds).unwrap_or(0) + 15)
            };
            let (next_conn, res) = call_mcp_tool(
                client,
                state.conn,
                "wait_for_message",
                json!({
                    "session_id": state.session_id,
                    "session_secret": state.session_secret,
                    "timeout_seconds": wait_seconds,
                }),
                http_timeout,
            )
            .await;
            let next_state = PeerState {
                conn: next_conn,
                ..state
            };
            match res {
                Ok(Value::Object(payload)) => {
                    if payload.get("cancelled").and_then(Value::as_bool) == Some(true) {
                        emit_line(&format!(
                            "[WAIT_CANCELLED] session_id={}",
                            next_state.session_id
                        ));
                        return (next_state, false);
                    }
                    let messages: Vec<Value> = payload
                        .get("messages")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    if payload.get("timed_out").and_then(Value::as_bool) == Some(true)
                        && messages.is_empty()
                    {
                        emit_line(&format!(
                            "[WAIT_TIMEOUT] session_id={}",
                            next_state.session_id
                        ));
                        return (next_state, false);
                    }
                    let rendered = payload.get("rendered").and_then(Value::as_str);
                    for line in format_received_lines(&messages) {
                        emit_line(&line);
                    }
                    if let Some(rendered_text) = rendered
                        && messages.iter().any(|m| m.get("body").is_none())
                    {
                        for line in rendered_text.lines() {
                            emit_line(line);
                        }
                    }
                }
                Ok(_) => emit_line("[ERR] wait_for_message failed: unexpected payload"),
                Err(err) => emit_line(&format!("[ERR] wait_for_message failed: {err}")),
            }
            (next_state, false)
        }
    }
}

pub(crate) async fn run_interactive_peer(args: MockPeerArgs) -> u8 {
    if let Ok(pid_path) = std::env::var("AGENTELEGRAPH_E2E_PID_FILE") {
        let trimmed = pid_path.trim();
        if !trimmed.is_empty() {
            let _ = std::fs::write(Path::new(trimmed), format!("{}\n", std::process::id()));
        }
    }

    emit_line(&format!(
        "[BANNER] agentelegraph-e2e={} role={} session_id={} mcp_url={}",
        args.run_id, args.role, args.session_id, args.mcp_url
    ));

    let client = match build_http_client() {
        Ok(c) => c,
        Err(err) => {
            emit_line(&format!("[FATAL] HTTP client setup failed: {err}"));
            return EXIT_FAIL;
        }
    };

    let client_name = format!("agentelegraph-e2e-{}-{}", args.run_id, args.role);
    let (conn_init, _) = match connect_mcp(
        &client,
        &args.mcp_url,
        &client_name,
        Duration::from_secs(15),
    )
    .await
    {
        Ok(pair) => pair,
        Err(err) => {
            emit_line(&format!("[FATAL] MCP initialize failed: {err}"));
            return EXIT_FAIL;
        }
    };

    let (conn_listed, tools_res) =
        list_mcp_tools(&client, conn_init, Duration::from_secs(15)).await;
    let tools = match tools_res {
        Ok(t) => t,
        Err(err) => {
            emit_line(&format!("[FATAL] tools/list failed: {err}"));
            return EXIT_FAIL;
        }
    };

    let validation = validate_tool_definitions(&tools);
    if !validation.ok {
        emit_line(&format!(
            "[FATAL] tool schema verification failed: {}",
            validation.error.unwrap_or_default()
        ));
        return EXIT_FAIL;
    }
    emit_line(&format!("[TOOLS] {}", validation.present.join(",")));

    let (conn_registered, reg_res) = call_mcp_tool(
        &client,
        conn_listed,
        "register",
        json!({
            "session_id": args.session_id,
            "vendor": args.vendor,
            "workspace": args.workspace,
            "mode": "listen",
            "description": format!("agentelegraph-e2e {} {}", args.run_id, args.role),
        }),
        Duration::from_secs(15),
    )
    .await;

    let reg_payload = match reg_res {
        Ok(Value::Object(map)) => map,
        Ok(_) => {
            emit_line("[FATAL] register failed: unexpected payload");
            return EXIT_FAIL;
        }
        Err(err) => {
            emit_line(&format!("[FATAL] register failed: {err}"));
            return EXIT_FAIL;
        }
    };

    let session_secret = reg_payload
        .get("session_secret")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if session_secret.is_empty() {
        emit_line("[FATAL] register did not return session_secret");
        return EXIT_FAIL;
    }

    let mut peer_ids: Vec<String> = reg_payload
        .get("active_peers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| {
            p.get("session_id")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    peer_ids.sort();
    let created = reg_payload
        .get("created")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    emit_line(&format!(
        "[REGISTERED] session_id={} created={created} peers={}",
        args.session_id,
        peer_ids.join(",")
    ));
    emit_line(&format!("[READY] {}", args.session_id));

    let mut state = PeerState {
        conn: conn_registered,
        session_id: args.session_id,
        session_secret,
        last_sent_id: None,
    };

    let (line_tx, mut line_rx) = tokio::sync::mpsc::unbounded_channel::<Option<String>>();
    std::thread::spawn(move || {
        let stdin = io::stdin();
        let mut reader = stdin.lock();
        loop {
            let mut buf = String::new();
            match reader.read_line(&mut buf) {
                Ok(0) => {
                    let _ = line_tx.send(None);
                    break;
                }
                Ok(_) => {
                    if line_tx.send(Some(buf)).is_err() {
                        break;
                    }
                }
                Err(_) => {
                    let _ = line_tx.send(None);
                    break;
                }
            }
        }
    });

    #[cfg(unix)]
    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();

    loop {
        {
            let mut stdout = io::stdout().lock();
            let _ = write!(stdout, "agentelegraph-peer> ");
            let _ = stdout.flush();
        }

        let next_line = tokio::select! {
            item = line_rx.recv() => item.flatten(),
            _ = tokio::signal::ctrl_c() => {
                emit_line("[SIGNAL] shutting down");
                return EXIT_OK;
            }
            _ = async {
                #[cfg(unix)]
                if let Some(ref mut s) = sigterm {
                    let _ = s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
                #[cfg(not(unix))]
                std::future::pending::<()>().await;
            } => {
                emit_line("[SIGNAL] shutting down");
                return EXIT_OK;
            }
        };

        let Some(raw_line) = next_line else {
            emit_line(&format!("[EOF] {}", state.session_id));
            return EXIT_OK;
        };

        let cmd = parse_peer_command(&raw_line);
        let (next_state, should_quit) = handle_command(&client, state, cmd).await;
        state = next_state;
        if should_quit {
            return EXIT_OK;
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn parse_mcp_response_body_handles_json_and_sse() {
        let plain = parse_mcp_response_body(r#"{"result":{"ok":true}}"#, "application/json")
            .unwrap()
            .unwrap();
        assert_eq!(plain["result"]["ok"], true);

        let sse = parse_mcp_response_body(
            ": keepalive\n\nevent: message\ndata: {\"result\":{\"tools\":[]}}\n\n",
            "text/event-stream",
        )
        .unwrap()
        .unwrap();
        assert_eq!(sse["result"]["tools"], json!([]));
    }

    #[test]
    fn validate_tool_definitions_detects_missing_tools() {
        let complete: Vec<Value> = EXPECTED_MCP_TOOLS
            .iter()
            .map(|name| {
                json!({
                    "name": name,
                    "description": format!("desc for {name}"),
                    "inputSchema": { "type": "object" }
                })
            })
            .collect();
        let res = validate_tool_definitions(&complete);
        assert!(res.ok);
        assert!(res.missing.is_empty());
        assert!(res.error.is_none());

        let incomplete: Vec<Value> = complete
            .into_iter()
            .filter(|t| t["name"] != "revoke_message")
            .collect();
        let res2 = validate_tool_definitions(&incomplete);
        assert!(!res2.ok);
        assert_eq!(res2.missing, vec!["revoke_message"]);
        assert!(res2.error.unwrap().contains("revoke_message"));
    }

    #[test]
    fn parse_peer_command_and_revoke_resolution() {
        assert_eq!(
            parse_peer_command("wait 30 tag-1"),
            PeerCommand::Wait {
                timeout_arg: "30".to_owned(),
                tag: "tag-1".to_owned()
            }
        );
        assert_eq!(
            parse_peer_command("send peer-b hello world"),
            PeerCommand::Send {
                target: "peer-b".to_owned(),
                body: "hello world".to_owned()
            }
        );
        assert_eq!(
            parse_peer_command("revoke last"),
            PeerCommand::Revoke {
                arg: "last".to_owned()
            }
        );
        assert_eq!(resolve_revoke_message_id("last", Some(42)), Some(42));
        assert_eq!(resolve_revoke_message_id("17", Some(42)), Some(17));
        assert_eq!(resolve_revoke_message_id("not-a-number", Some(42)), None);
    }
}
