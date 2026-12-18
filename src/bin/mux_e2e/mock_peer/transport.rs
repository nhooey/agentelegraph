//! Stdio-proxy and Direct-HTTP MCP transports used by interactive mock peers.

use std::collections::BTreeMap;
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

use crate::cli::{MockPeerArgs, TransportArg};

use super::protocol::JsonRpcResponseDto;

#[derive(Clone)]
pub(super) struct StdioProxyClient {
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
pub(super) enum PeerTransport {
    DirectHttp {
        mcp_url: String,
        client_name: String,
        client: Arc<Mutex<McpHttpClient>>,
    },
    StdioProxy(StdioProxyClient),
}

impl PeerTransport {
    pub(super) async fn connect(args: &MockPeerArgs, client_name: &str) -> Result<Self, String> {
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

    pub(super) async fn list_tools(&self) -> Result<Value, String> {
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

    pub(super) async fn call_tool_with_timeout(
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

    pub(super) async fn call_tool_typed<Req, Resp>(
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

    pub(super) async fn shutdown(&self) {
        match self {
            Self::StdioProxy(proxy) => proxy.shutdown().await,
            Self::DirectHttp { .. } => {}
        }
    }
}
