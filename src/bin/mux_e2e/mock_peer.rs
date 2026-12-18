use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufRead, Write};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use agentelegraph::client::mcp::{McpClientError, McpHttpClient, unwrap_tool_call_result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command as TokioCommand};
use tokio::sync::{Mutex, oneshot};

use crate::cli::{EXIT_FAIL, EXIT_OK, MockPeerArgs, TransportArg};

pub(crate) const EXPECTED_MCP_TOOLS: [&str; 5] = [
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PeerCommand {
    Noop,
    Quit,
    Ping,
    List,
    Wait {
        timeout_arg: String,
        tag: String,
    },
    BgWait {
        timeout_arg: String,
        tag: String,
    },
    Send {
        target: String,
        body: String,
    },
    SendSync {
        target: String,
        wait_reply_seconds: u64,
        body: String,
    },
    Revoke {
        arg: String,
    },
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoopControl {
    Continue,
    Exit,
}

#[derive(Debug, Clone, Deserialize)]
struct JsonRpcResponseDto {
    #[serde(default)]
    id: Option<u64>,
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    error: Option<Value>,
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
struct PeerSessionIdDto {
    #[serde(default)]
    session_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct RegisterToolResultDto {
    #[serde(default)]
    session_secret: Option<String>,
    #[serde(default)]
    created: bool,
    #[serde(default)]
    active_peers: Vec<PeerSessionIdDto>,
}

#[derive(Debug, Clone, Deserialize)]
struct ListSessionsToolResultDto {
    #[serde(default)]
    sessions: Vec<PeerSessionIdDto>,
}

#[derive(Debug, Clone, Deserialize)]
struct MessageMetaDto {
    #[serde(default)]
    id: Option<i64>,
    #[serde(default)]
    state: Option<String>,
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
struct SendMessageToolResultDto {
    #[serde(default)]
    message: Option<MessageMetaDto>,
    #[serde(default)]
    recipient_status: Option<String>,
    #[serde(default)]
    reply_timed_out: bool,
    #[serde(default)]
    reply: Option<InboundMessageDto>,
    #[serde(default)]
    rendered: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct RevokeMessageToolResultDto {
    #[serde(default)]
    message: Option<MessageMetaDto>,
}

#[derive(Debug, Clone, Deserialize)]
struct WaitForMessageToolResultDto {
    #[serde(default)]
    cancelled: bool,
    #[serde(default)]
    broker_restarting: bool,
    #[serde(default)]
    timed_out: bool,
    #[serde(default)]
    messages: Vec<InboundMessageDto>,
    #[serde(default)]
    rendered: Option<String>,
}

#[derive(Debug, Serialize)]
struct RegisterToolArgs<'a> {
    session_id: &'a str,
    vendor: &'a str,
    workspace: &'a str,
    mode: &'a str,
    description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_secret: Option<&'a str>,
}

#[derive(Debug, Serialize)]
struct SendMessageToolArgs<'a> {
    from_session: &'a str,
    session_secret: &'a str,
    to_session: &'a str,
    body: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    wait_reply_seconds: Option<u64>,
}

#[derive(Debug, Serialize)]
struct RevokeMessageToolArgs<'a> {
    from_session: &'a str,
    session_secret: &'a str,
    message_id: i64,
}

#[derive(Debug, Serialize)]
struct WaitForMessageToolArgs<'a> {
    session_id: &'a str,
    session_secret: &'a str,
    timeout_seconds: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MockPeerStateFile {
    session_id: String,
    session_secret: String,
}

#[derive(Clone)]
struct StdioProxyClient {
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    pending: Arc<Mutex<BTreeMap<u64, oneshot::Sender<JsonRpcResponseDto>>>>,
    next_id: Arc<AtomicU64>,
    _child: Arc<Mutex<Child>>,
}

impl StdioProxyClient {
    async fn spawn(broker_bin: &str, mcp_url: &str, client_name: &str) -> Result<Self, String> {
        let proxy_args = agentelegraph::setup::proxy_args_for_broker_url(mcp_url);
        let mut child = TokioCommand::new(broker_bin)
            .args(&proxy_args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|err| format!("spawn {broker_bin} mcp-proxy failed: {err}"))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "mcp-proxy missing stdin pipe".to_owned())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "mcp-proxy missing stdout pipe".to_owned())?;

        let pending: Arc<Mutex<BTreeMap<u64, oneshot::Sender<JsonRpcResponseDto>>>> =
            Arc::new(Mutex::new(BTreeMap::new()));
        let reader_pending = Arc::clone(&pending);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(envelope) = serde_json::from_str::<JsonRpcResponseDto>(trimmed) else {
                    continue;
                };
                if let Some(id) = envelope.id
                    && let Some(tx) = reader_pending.lock().await.remove(&id)
                {
                    let _ = tx.send(envelope);
                }
            }
            reader_pending.lock().await.clear();
        });

        let client = Self {
            stdin: Arc::new(Mutex::new(Some(stdin))),
            pending,
            next_id: Arc::new(AtomicU64::new(1)),
            _child: Arc::new(Mutex::new(child)),
        };

        let _ = client
            .send_request(
                "initialize",
                json!({
                    "protocolVersion": agentelegraph::client::mcp::DEFAULT_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {
                        "name": client_name,
                        "version": agentelegraph::client::mcp::DEFAULT_CLIENT_VERSION,
                    }
                }),
                Some(Duration::from_secs(15)),
            )
            .await?;

        client
            .send_notification("notifications/initialized", None)
            .await?;

        Ok(client)
    }

    async fn write_frame(&self, frame: &Value) -> Result<(), String> {
        let mut line = serde_json::to_string(frame).map_err(|err| err.to_string())?;
        line.push('\n');
        let mut guard = self.stdin.lock().await;
        let Some(stdin) = guard.as_mut() else {
            return Err("mcp-proxy stdin is closed".to_owned());
        };
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|err| format!("write to mcp-proxy stdin: {err}"))?;
        stdin
            .flush()
            .await
            .map_err(|err| format!("flush mcp-proxy stdin: {err}"))
    }

    async fn send_notification(&self, method: &str, params: Option<Value>) -> Result<(), String> {
        let mut payload = Map::new();
        payload.insert("jsonrpc".to_owned(), Value::String("2.0".to_owned()));
        payload.insert("method".to_owned(), Value::String(method.to_owned()));
        if let Some(p) = params {
            payload.insert("params".to_owned(), p);
        }
        self.write_frame(&Value::Object(payload)).await
    }

    async fn send_request(
        &self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);

        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if let Err(err) = self.write_frame(&payload).await {
            self.pending.lock().await.remove(&id);
            return Err(err);
        }

        let envelope = match timeout {
            Some(dur) => match tokio::time::timeout(dur, rx).await {
                Ok(Ok(val)) => val,
                Ok(Err(_)) => return Err("mcp-proxy closed before responding".to_owned()),
                Err(_) => {
                    self.pending.lock().await.remove(&id);
                    return Err(format!("mcp-proxy request `{method}` timed out"));
                }
            },
            None => rx
                .await
                .map_err(|_| "mcp-proxy closed before responding".to_owned())?,
        };

        if let Some(err) = envelope.error
            && !err.is_null()
        {
            return Err(format!("JSON-RPC error: {err}"));
        }
        envelope
            .result
            .ok_or_else(|| "missing result in JSON-RPC response".to_owned())
    }

    async fn list_tools(&self) -> Result<Value, String> {
        self.send_request("tools/list", json!({}), Some(Duration::from_secs(15)))
            .await
    }

    async fn call_tool_with_timeout(
        &self,
        name: &str,
        arguments: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, String> {
        let result = self
            .send_request(
                "tools/call",
                json!({
                    "name": name,
                    "arguments": arguments,
                }),
                timeout,
            )
            .await?;
        unwrap_tool_call_result(&result)
    }

    async fn shutdown(&self) {
        let mut guard = self.stdin.lock().await;
        let _ = guard.take();
        drop(guard);
        let mut child = self._child.lock().await;
        let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
    }
}

#[derive(Clone)]
enum PeerTransport {
    DirectHttp {
        mcp_url: String,
        client_name: String,
        client: Arc<Mutex<McpHttpClient>>,
    },
    StdioProxy(StdioProxyClient),
}

impl PeerTransport {
    async fn connect(args: &MockPeerArgs, client_name: &str) -> Result<Self, String> {
        match args.transport {
            TransportArg::StdioProxy => {
                let broker_bin = args.broker_bin.as_deref().unwrap_or("agentelegraph");
                let proxy = StdioProxyClient::spawn(broker_bin, &args.mcp_url, client_name).await?;
                Ok(Self::StdioProxy(proxy))
            }
            TransportArg::DirectHttp => {
                let (mcp, _) = McpHttpClient::connect_with_timeout(
                    &args.mcp_url,
                    client_name,
                    Duration::from_secs(15),
                )
                .await
                .map_err(|err| err.to_string())?;
                Ok(Self::DirectHttp {
                    mcp_url: args.mcp_url.clone(),
                    client_name: client_name.to_owned(),
                    client: Arc::new(Mutex::new(mcp)),
                })
            }
        }
    }

    async fn list_tools(&self) -> Result<Value, String> {
        match self {
            Self::StdioProxy(proxy) => proxy.list_tools().await,
            Self::DirectHttp { client, .. } => {
                let mut cloned = {
                    let mut guard = client.lock().await;
                    let _ = guard.next_request_id();
                    guard.clone()
                };
                cloned.list_tools().await.map_err(|err| err.to_string())
            }
        }
    }

    async fn call_tool_with_timeout(
        &self,
        name: &str,
        arguments: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, String> {
        match self {
            Self::StdioProxy(proxy) => proxy.call_tool_with_timeout(name, arguments, timeout).await,
            Self::DirectHttp {
                mcp_url,
                client_name,
                client,
            } => {
                let mut cloned = {
                    let mut guard = client.lock().await;
                    let _ = guard.next_request_id();
                    guard.clone()
                };
                match cloned
                    .call_tool_with_timeout(name, arguments.clone(), timeout)
                    .await
                {
                    Ok(val) => Ok(val),
                    Err(
                        McpClientError::Transport { .. }
                        | McpClientError::HttpStatus {
                            status_code: 404, ..
                        },
                    ) => {
                        let (mut fresh, _) = McpHttpClient::connect_with_timeout(
                            mcp_url,
                            client_name,
                            Duration::from_secs(15),
                        )
                        .await
                        .map_err(|err| err.to_string())?;
                        let res = fresh
                            .call_tool_with_timeout(name, arguments, timeout)
                            .await
                            .map_err(|err| err.to_string())?;
                        *client.lock().await = fresh;
                        Ok(res)
                    }
                    Err(err) => Err(err.to_string()),
                }
            }
        }
    }

    async fn call_tool_typed<Req, Resp>(
        &self,
        name: &str,
        arguments: &Req,
        timeout: Option<Duration>,
    ) -> Result<Resp, String>
    where
        Req: Serialize,
        Resp: for<'de> Deserialize<'de>,
    {
        let args_val = serde_json::to_value(arguments)
            .map_err(|err| format!("serialize {name} arguments: {err}"))?;
        let raw = self.call_tool_with_timeout(name, args_val, timeout).await?;
        serde_json::from_value(raw).map_err(|err| format!("decode {name} payload: {err}"))
    }

    async fn shutdown(&self) {
        match self {
            Self::StdioProxy(proxy) => proxy.shutdown().await,
            Self::DirectHttp { .. } => {}
        }
    }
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

fn extract_tools_list(result: Value) -> Result<Vec<McpToolDefinitionDto>, String> {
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
        "bg-wait" => {
            let tokens: Vec<&str> = stripped.split_whitespace().collect();
            let timeout_arg = tokens.get(1).copied().unwrap_or("30").to_owned();
            let tag = tokens.get(2).copied().unwrap_or("").to_owned();
            PeerCommand::BgWait { timeout_arg, tag }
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
        "send-sync" => {
            let mut parts = stripped.splitn(4, char::is_whitespace);
            let _ = parts.next();
            let target = parts.next().map(str::trim);
            let wait_raw = parts.next().map(str::trim);
            let body = parts.next().map(str::trim_start);
            match (target, wait_raw, body) {
                (Some(t), Some(w), Some(b)) if !t.is_empty() && !b.is_empty() => {
                    match w.parse::<u64>() {
                        Ok(wait_reply_seconds) if wait_reply_seconds > 0 => PeerCommand::SendSync {
                            target: t.to_owned(),
                            wait_reply_seconds,
                            body: b.to_owned(),
                        },
                        _ => PeerCommand::Error(format!(
                            "invalid wait_reply_seconds for send-sync: {w}"
                        )),
                    }
                }
                _ => PeerCommand::Error(
                    "usage: send-sync <to_session> <wait_reply_seconds> <body>".to_owned(),
                ),
            }
        }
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

pub(crate) fn format_received_lines_with_prefix(
    prefix: &str,
    messages: &[InboundMessageDto],
) -> Vec<String> {
    messages
        .iter()
        .map(|msg| {
            let id = msg
                .id
                .map_or_else(|| "None".to_owned(), |id| id.to_string());
            let from = msg.from_session.as_deref().unwrap_or("None");
            let body = msg.body.as_deref().unwrap_or("");
            format!("[{prefix}] id={id} from={from} body={body}")
        })
        .collect()
}

fn emit_line(text: &str) {
    let mut stdout = io::stdout().lock();
    let _ = writeln!(stdout, "{text}");
    let _ = stdout.flush();
}

fn emit_wait_payload(prefix: &str, session_id: &str, payload: &WaitForMessageToolResultDto) {
    if payload.cancelled {
        emit_line(&format!("[{prefix}_CANCELLED] session_id={session_id}"));
        return;
    }
    if payload.broker_restarting {
        emit_line(&format!("[{prefix}_RESTARTING] session_id={session_id}"));
        return;
    }
    if payload.timed_out && payload.messages.is_empty() {
        emit_line(&format!("[{prefix}_TIMEOUT] session_id={session_id}"));
        return;
    }
    let recv_prefix = if prefix == "BG_WAIT" {
        "BG_RECV"
    } else {
        "RECV"
    };
    for line in format_received_lines_with_prefix(recv_prefix, &payload.messages) {
        emit_line(&line);
    }
    if let Some(rendered_text) = payload.rendered.as_deref()
        && payload.messages.iter().any(|m| m.body.is_none())
    {
        for line in rendered_text.lines() {
            emit_line(line);
        }
    }
}

struct PeerState {
    transport: PeerTransport,
    session_id: String,
    session_secret: String,
    last_sent_id: Option<i64>,
    bg_tasks: Vec<tokio::task::JoinHandle<()>>,
}

async fn handle_command(mut state: PeerState, cmd: PeerCommand) -> (PeerState, LoopControl) {
    match cmd {
        PeerCommand::Noop => (state, LoopControl::Continue),
        PeerCommand::Quit => {
            for handle in state.bg_tasks.drain(..) {
                handle.abort();
            }
            state.transport.shutdown().await;
            emit_line(&format!("[BYE] {}", state.session_id));
            (state, LoopControl::Exit)
        }
        PeerCommand::Ping => {
            emit_line("[PONG]");
            (state, LoopControl::Continue)
        }
        PeerCommand::Error(msg) => {
            emit_line(&format!("[ERR] {msg}"));
            (state, LoopControl::Continue)
        }
        PeerCommand::List => {
            let res: Result<ListSessionsToolResultDto, String> = state
                .transport
                .call_tool_typed("list_sessions", &json!({}), Some(Duration::from_secs(15)))
                .await;
            match res {
                Ok(payload) => {
                    let mut ids: Vec<String> = payload
                        .sessions
                        .into_iter()
                        .filter_map(|item| item.session_id)
                        .collect();
                    ids.sort();
                    emit_line(&format!(
                        "[SESSIONS] count={} ids={}",
                        ids.len(),
                        ids.join(",")
                    ));
                }
                Err(err) => emit_line(&format!("[ERR] list_sessions failed: {err}")),
            }
            (state, LoopControl::Continue)
        }
        PeerCommand::Send { target, body } => {
            let args = SendMessageToolArgs {
                from_session: &state.session_id,
                session_secret: &state.session_secret,
                to_session: &target,
                body: &body,
                wait_reply_seconds: None,
            };
            let res: Result<SendMessageToolResultDto, String> = state
                .transport
                .call_tool_typed("send_message", &args, Some(Duration::from_secs(15)))
                .await;
            match res {
                Ok(payload) => {
                    let msg_id = payload.message.as_ref().and_then(|m| m.id);
                    let msg_state = payload
                        .message
                        .as_ref()
                        .and_then(|m| m.state.as_deref())
                        .unwrap_or("unknown");
                    let recipient_status = payload.recipient_status.as_deref().unwrap_or("unknown");
                    let id_str = msg_id.map_or_else(|| "None".to_owned(), |id| id.to_string());
                    emit_line(&format!(
                        "[SENT] id={id_str} to={target} state={msg_state} status={recipient_status}"
                    ));
                    state.last_sent_id = msg_id.or(state.last_sent_id);
                }
                Err(err) => emit_line(&format!("[ERR] send_message failed: {err}")),
            }
            (state, LoopControl::Continue)
        }
        PeerCommand::SendSync {
            target,
            wait_reply_seconds,
            body,
        } => {
            let http_timeout = Duration::from_secs(wait_reply_seconds.saturating_add(15));
            let args = SendMessageToolArgs {
                from_session: &state.session_id,
                session_secret: &state.session_secret,
                to_session: &target,
                body: &body,
                wait_reply_seconds: Some(wait_reply_seconds),
            };
            let res: Result<SendMessageToolResultDto, String> = state
                .transport
                .call_tool_typed("send_message", &args, Some(http_timeout))
                .await;
            match res {
                Ok(payload) => {
                    let msg_id = payload.message.as_ref().and_then(|m| m.id);
                    state.last_sent_id = msg_id.or(state.last_sent_id);

                    if payload.reply_timed_out {
                        emit_line(&format!("[SYNC_TIMEOUT] to={target}"));
                        return (state, LoopControl::Continue);
                    }
                    if let Some(reply) = payload.reply {
                        let reply_id = reply
                            .id
                            .map_or_else(|| "None".to_owned(), |id| id.to_string());
                        let reply_from = reply.from_session.as_deref().unwrap_or("None");
                        let reply_body = reply.body.as_deref().unwrap_or("");
                        emit_line(&format!(
                            "[SYNC_REPLY] id={reply_id} from={reply_from} body={reply_body}"
                        ));
                        if reply.body.is_none()
                            && let Some(rendered) = payload.rendered.as_deref()
                        {
                            for line in rendered.lines() {
                                emit_line(line);
                            }
                        }
                    } else {
                        emit_line("[ERR] send-sync returned without reply or timeout");
                    }
                }
                Err(err) => emit_line(&format!("[ERR] send-sync failed: {err}")),
            }
            (state, LoopControl::Continue)
        }
        PeerCommand::Revoke { arg } => {
            let Some(resolved_id) = resolve_revoke_message_id(&arg, state.last_sent_id) else {
                emit_line(&format!("[ERR] invalid message id for revoke: {arg}"));
                return (state, LoopControl::Continue);
            };
            let args = RevokeMessageToolArgs {
                from_session: &state.session_id,
                session_secret: &state.session_secret,
                message_id: resolved_id,
            };
            let res: Result<RevokeMessageToolResultDto, String> = state
                .transport
                .call_tool_typed("revoke_message", &args, Some(Duration::from_secs(15)))
                .await;
            match res {
                Ok(payload) => {
                    let msg_state = payload
                        .message
                        .as_ref()
                        .and_then(|m| m.state.as_deref())
                        .unwrap_or("unknown");
                    emit_line(&format!("[REVOKED] id={resolved_id} state={msg_state}"));
                }
                Err(err) => emit_line(&format!("[ERR] revoke_message failed: {err}")),
            }
            (state, LoopControl::Continue)
        }
        PeerCommand::Wait { timeout_arg, tag } => {
            let Ok(wait_seconds) = timeout_arg.parse::<i64>() else {
                emit_line(&format!("[ERR] invalid wait timeout: {timeout_arg}"));
                return (state, LoopControl::Continue);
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
            let args = WaitForMessageToolArgs {
                session_id: &state.session_id,
                session_secret: &state.session_secret,
                timeout_seconds: wait_seconds,
            };
            let res: Result<WaitForMessageToolResultDto, String> = state
                .transport
                .call_tool_typed("wait_for_message", &args, Some(http_timeout))
                .await;
            match res {
                Ok(payload) => emit_wait_payload("WAIT", &state.session_id, &payload),
                Err(err) => emit_line(&format!("[ERR] wait_for_message failed: {err}")),
            }
            (state, LoopControl::Continue)
        }
        PeerCommand::BgWait { timeout_arg, tag } => {
            let Ok(wait_seconds) = timeout_arg.parse::<i64>() else {
                emit_line(&format!("[ERR] invalid bg-wait timeout: {timeout_arg}"));
                return (state, LoopControl::Continue);
            };
            let tag_suffix = if tag.is_empty() {
                String::new()
            } else {
                format!(" tag={tag}")
            };
            emit_line(&format!(
                "[BG_WAIT_BEGIN] session_id={} timeout={wait_seconds}{tag_suffix}",
                state.session_id
            ));
            let http_timeout = if wait_seconds < 0 {
                Duration::from_secs(3600)
            } else {
                Duration::from_secs(u64::try_from(wait_seconds).unwrap_or(0) + 15)
            };
            let transport = state.transport.clone();
            let session_id = state.session_id.clone();
            let session_secret = state.session_secret.clone();
            let handle = tokio::spawn(async move {
                let args = WaitForMessageToolArgs {
                    session_id: &session_id,
                    session_secret: &session_secret,
                    timeout_seconds: wait_seconds,
                };
                let res: Result<WaitForMessageToolResultDto, String> = transport
                    .call_tool_typed("wait_for_message", &args, Some(http_timeout))
                    .await;
                match res {
                    Ok(payload) => emit_wait_payload("BG_WAIT", &session_id, &payload),
                    Err(err) => emit_line(&format!("[BG_ERR] wait_for_message failed: {err}")),
                }
            });
            state.bg_tasks.push(handle);
            (state, LoopControl::Continue)
        }
    }
}

fn load_state_file(path: &Path) -> Result<MockPeerStateFile, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|err| format!("read mock state {}: {err}", path.display()))?;
    serde_json::from_str(&raw).map_err(|err| format!("parse mock state {}: {err}", path.display()))
}

fn save_state_file(path: &Path, state: &MockPeerStateFile) -> Result<(), String> {
    let serialized = serde_json::to_string_pretty(state).map_err(|err| err.to_string())?;
    std::fs::write(path, format!("{serialized}\n"))
        .map_err(|err| format!("write mock state {}: {err}", path.display()))
}

pub(crate) async fn run_interactive_peer(args: MockPeerArgs) -> u8 {
    if let Ok(pid_path) = std::env::var("AGENTELEGRAPH_E2E_PID_FILE") {
        let trimmed = pid_path.trim();
        if !trimmed.is_empty() {
            let _ = std::fs::write(Path::new(trimmed), format!("{}\n", std::process::id()));
        }
    }

    let (resolved_session_id, cached_secret) = if args.resume {
        let Some(state_path) = args.state_file.as_deref() else {
            emit_line("[FATAL] --resume requires --state-file");
            return EXIT_FAIL;
        };
        match load_state_file(state_path) {
            Ok(saved) => (saved.session_id, Some(saved.session_secret)),
            Err(err) => {
                emit_line(&format!("[FATAL] resume load failed: {err}"));
                return EXIT_FAIL;
            }
        }
    } else {
        match args.session_id.clone() {
            Some(sid) if !sid.trim().is_empty() => (sid, None),
            _ => {
                emit_line("[FATAL] --session-id is required unless --resume is set");
                return EXIT_FAIL;
            }
        }
    };

    emit_line(&format!(
        "[BANNER] agentelegraph-e2e={} role={} session_id={} mcp_url={} transport={}",
        args.run_id,
        args.role,
        resolved_session_id,
        args.mcp_url,
        args.transport.as_str()
    ));

    let client_name = format!("agentelegraph-e2e-{}-{}", args.run_id, args.role);
    let transport = match PeerTransport::connect(&args, &client_name).await {
        Ok(t) => t,
        Err(err) => {
            emit_line(&format!("[FATAL] MCP initialize failed: {err}"));
            return EXIT_FAIL;
        }
    };

    let tools_res = transport.list_tools().await.and_then(extract_tools_list);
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

    let reg_args = RegisterToolArgs {
        session_id: &resolved_session_id,
        vendor: &args.vendor,
        workspace: &args.workspace,
        mode: "listen",
        description: format!("agentelegraph-e2e {} {}", args.run_id, args.role),
        session_secret: cached_secret.as_deref(),
    };
    let reg_payload: RegisterToolResultDto = match transport
        .call_tool_typed("register", &reg_args, Some(Duration::from_secs(15)))
        .await
    {
        Ok(dto) => dto,
        Err(err) => {
            emit_line(&format!("[FATAL] register failed: {err}"));
            return EXIT_FAIL;
        }
    };

    let session_secret = reg_payload.session_secret.unwrap_or_default();
    if session_secret.is_empty() {
        emit_line("[FATAL] register did not return session_secret");
        return EXIT_FAIL;
    }

    if let Some(state_path) = args.state_file.as_deref()
        && let Err(err) = save_state_file(
            state_path,
            &MockPeerStateFile {
                session_id: resolved_session_id.clone(),
                session_secret: session_secret.clone(),
            },
        )
    {
        emit_line(&format!("[FATAL] save state failed: {err}"));
        return EXIT_FAIL;
    }

    let mut peer_ids: Vec<String> = reg_payload
        .active_peers
        .into_iter()
        .filter_map(|p| p.session_id)
        .collect();
    peer_ids.sort();
    let created = reg_payload.created;

    if args.resume {
        emit_line(&format!(
            "[RESUMED] session_id={} created={created} peers={}",
            resolved_session_id,
            peer_ids.join(",")
        ));
    } else {
        emit_line(&format!(
            "[REGISTERED] session_id={} created={created} peers={}",
            resolved_session_id,
            peer_ids.join(",")
        ));
    }
    emit_line(&format!("[READY] {}", resolved_session_id));

    let mut state = PeerState {
        transport,
        session_id: resolved_session_id,
        session_secret,
        last_sent_id: None,
        bg_tasks: Vec::new(),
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
                state.transport.shutdown().await;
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
                state.transport.shutdown().await;
                emit_line("[SIGNAL] shutting down");
                return EXIT_OK;
            }
        };

        let Some(raw_line) = next_line else {
            state.transport.shutdown().await;
            emit_line(&format!("[EOF] {}", state.session_id));
            return EXIT_OK;
        };

        let cmd = parse_peer_command(&raw_line);
        let (next_state, control) = handle_command(state, cmd).await;
        state = next_state;
        match control {
            LoopControl::Continue => {}
            LoopControl::Exit => return EXIT_OK,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn validate_tool_definitions_detects_missing_tools() {
        let complete: Vec<McpToolDefinitionDto> = EXPECTED_MCP_TOOLS
            .iter()
            .map(|name| McpToolDefinitionDto {
                name: (*name).to_owned(),
                description: Some(format!("desc for {name}")),
                input_schema: Some(ToolInputSchemaDto {
                    schema_type: Some("object".to_owned()),
                }),
            })
            .collect();
        let res = validate_tool_definitions(&complete);
        assert!(res.ok);
        assert!(res.missing.is_empty());
        assert!(res.error.is_none());

        let incomplete: Vec<McpToolDefinitionDto> = complete
            .into_iter()
            .filter(|t| t.name != "revoke_message")
            .collect();
        let res2 = validate_tool_definitions(&incomplete);
        assert!(!res2.ok);
        assert_eq!(res2.missing, vec!["revoke_message"]);
        assert!(res2.error.unwrap().contains("revoke_message"));
    }

    #[test]
    fn typed_mcp_dtos_deserialize_expected_broker_payloads() {
        let tools = extract_tools_list(json!({
            "tools": [{
                "name": "register",
                "description": "Register session",
                "inputSchema": { "type": "object" }
            }]
        }))
        .unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "register");

        let reg: RegisterToolResultDto = serde_json::from_value(json!({
            "session_secret": "sec-1",
            "created": true,
            "active_peers": [{ "session_id": "peer-a" }]
        }))
        .unwrap();
        assert_eq!(reg.session_secret.as_deref(), Some("sec-1"));
        assert!(reg.created);
        assert_eq!(reg.active_peers[0].session_id.as_deref(), Some("peer-a"));

        let wait: WaitForMessageToolResultDto = serde_json::from_value(json!({
            "cancelled": false,
            "timed_out": false,
            "messages": [{ "id": 7, "from_session": "peer-a", "body": "PING" }]
        }))
        .unwrap();
        assert_eq!(
            format_received_lines_with_prefix("RECV", &wait.messages),
            vec!["[RECV] id=7 from=peer-a body=PING"]
        );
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
            parse_peer_command("bg-wait 45 park-1"),
            PeerCommand::BgWait {
                timeout_arg: "45".to_owned(),
                tag: "park-1".to_owned()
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
            parse_peer_command("send-sync peer-b 20 SYNC_PING nonce-1"),
            PeerCommand::SendSync {
                target: "peer-b".to_owned(),
                wait_reply_seconds: 20,
                body: "SYNC_PING nonce-1".to_owned()
            }
        );
        assert!(matches!(
            parse_peer_command("send-sync peer-b 0 body"),
            PeerCommand::Error(_)
        ));
        assert!(matches!(
            parse_peer_command("send-sync peer-b abc body"),
            PeerCommand::Error(_)
        ));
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
