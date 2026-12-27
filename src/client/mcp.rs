//! Reusable Streamable HTTP MCP client for broker tools, tests, and mock peers.
//!
//! Loopback proxies are disabled via `.no_proxy()` so proxy environment variables
//! never stall localhost MCP requests.

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::util::sse::parse_sse_json_events;

/// Default MCP protocol version advertised during `initialize`.
pub const DEFAULT_PROTOCOL_VERSION: &str = "2025-03-26";

/// Default client version string sent in `clientInfo.version`.
pub const DEFAULT_CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Default per-request HTTP timeout for [`McpHttpClient::with_timeout`].
pub const DEFAULT_MCP_TIMEOUT: Duration = Duration::from_secs(15);

/// Errors returned by [`McpHttpClient`].
#[derive(Debug, thiserror::Error)]
pub enum McpClientError {
    #[error("failed to build HTTP client: {message}")]
    ClientBuild { message: String },
    #[error("HTTP transport error talking to {url}: {message}")]
    Transport { url: String, message: String },
    #[error("HTTP {status_code} from {url}: {body_preview}")]
    HttpStatus {
        url: String,
        status_code: u16,
        body_preview: String,
    },
    #[error("invalid MCP response body from {url}: {message}")]
    InvalidResponse { url: String, message: String },
    #[error("JSON-RPC protocol error from {url}: {error}")]
    ProtocolError { url: String, error: Value },
    #[error("MCP tool `{tool}` returned error: {message}")]
    ToolError { tool: String, message: String },
}

/// Parses all JSON values carried by SSE `data:` events in `raw_text`, joining
/// multi-line `data:` fields per the WHATWG SSE specification.
#[must_use]
pub fn parse_sse_data_lines(raw_text: &str) -> Vec<Value> {
    parse_sse_json_events(raw_text)
}

/// Parses an MCP Streamable HTTP response body (either SSE or direct JSON) into
/// a JSON-RPC object envelope. Returns `Ok(None)` for empty bodies (such as
/// `202 Accepted` notification acknowledgements).
pub fn parse_mcp_response_body(
    raw_text: &str,
    content_type: &str,
) -> Result<Option<Map<String, Value>>, String> {
    let stripped = raw_text.trim().trim_start_matches('\u{FEFF}').trim();
    if stripped.is_empty() {
        return Ok(None);
    }

    let is_sse = content_type.contains("text/event-stream")
        || (!stripped.starts_with('{')
            && (stripped.starts_with("data:")
                || stripped.starts_with(':')
                || stripped.starts_with("event:")
                || stripped.starts_with("id:")
                || stripped.starts_with("retry:")));

    if is_sse {
        let events = parse_sse_data_lines(stripped);
        let selected = events
            .iter()
            .rev()
            .find(|event| {
                event
                    .as_object()
                    .is_some_and(|obj| obj.contains_key("result") || obj.contains_key("error"))
            })
            .cloned()
            .or_else(|| events.into_iter().last());
        let Some(frame) = selected else {
            let preview: String = stripped.chars().take(200).collect();
            return Err(format!("no JSON-RPC data frame in SSE body: {preview:?}"));
        };
        return match frame {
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

/// Parses an SSE or direct JSON-RPC response body and returns the full JSON-RPC
/// envelope object as a [`Value`].
pub fn parse_mcp_envelope(raw: &str) -> Result<Value, String> {
    let Some(map) = parse_mcp_response_body(raw, "")? else {
        return Err("empty MCP response body".to_owned());
    };
    Ok(Value::Object(map))
}

/// Parses an SSE or direct JSON-RPC response body and extracts its `"result"`
/// field, returning an error if the envelope contains a JSON-RPC `"error"` or
/// omits `"result"`.
pub fn parse_sse_or_json_rpc_result(raw: &str) -> Result<Value, String> {
    let Some(map) = parse_mcp_response_body(raw, "")? else {
        return Err("empty MCP response body".to_owned());
    };
    if let Some(err) = map.get("error")
        && !err.is_null()
    {
        return Err(format!("JSON-RPC error: {err}"));
    }
    map.get("result")
        .cloned()
        .ok_or_else(|| format!("missing result in JSON-RPC response: {map:?}"))
}

/// Extracts and decodes the text payload from an MCP `tools/call` `"result"`
/// object. Returns `Err` when `isError` is `true`.
pub fn unwrap_tool_call_result(result: &Value) -> Result<Value, String> {
    let Some(result_obj) = result.as_object() else {
        return Err(format!(
            "expected result object in tools/call response, got {result}"
        ));
    };
    let is_error = result_obj.get("isError").and_then(Value::as_bool) == Some(true);
    let text_blocks: Vec<&str> = result_obj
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

/// Fallible Streamable HTTP MCP client supporting `initialize`, `tools/list`,
/// `tools/call`, `notifications/cancelled`, `GET` SSE streams, and `DELETE`
/// session teardown.
#[derive(Debug, Clone)]
pub struct McpHttpClient {
    http: reqwest::Client,
    mcp_url: String,
    session_id: Option<String>,
    next_id: u64,
    timeout: Option<Duration>,
}

impl McpHttpClient {
    /// Creates an uninitialized MCP client targeting `mcp_url` with `.no_proxy()`
    /// and no default per-request timeout.
    pub fn new(mcp_url: impl Into<String>) -> Result<Self, McpClientError> {
        let http = build_http_client()?;
        Ok(Self {
            http,
            mcp_url: mcp_url.into(),
            session_id: None,
            next_id: 1,
            timeout: None,
        })
    }

    /// Creates an uninitialized MCP client targeting `mcp_url` with `.no_proxy()`
    /// and a default per-request timeout.
    pub fn with_timeout(
        mcp_url: impl Into<String>,
        timeout: Duration,
    ) -> Result<Self, McpClientError> {
        let http = build_http_client()?;
        Ok(Self {
            http,
            mcp_url: mcp_url.into(),
            session_id: None,
            next_id: 1,
            timeout: Some(timeout),
        })
    }

    /// Creates a client bound to an already-initialized `Mcp-Session-Id`.
    pub fn from_existing_session(
        mcp_url: impl Into<String>,
        session_id: impl Into<String>,
    ) -> Result<Self, McpClientError> {
        let http = build_http_client()?;
        Ok(Self {
            http,
            mcp_url: mcp_url.into(),
            session_id: Some(session_id.into()),
            next_id: 2,
            timeout: None,
        })
    }

    /// Creates a client and completes the `initialize` + `notifications/initialized`
    /// handshake, returning `(client, initialize_result)`.
    pub async fn connect(
        mcp_url: impl Into<String>,
        client_name: &str,
    ) -> Result<(Self, Value), McpClientError> {
        let mut client = Self::new(mcp_url)?;
        let init_result = client.initialize(client_name).await?;
        Ok((client, init_result))
    }

    /// Creates a client with a default per-request timeout and completes the
    /// `initialize` + `notifications/initialized` handshake.
    pub async fn connect_with_timeout(
        mcp_url: impl Into<String>,
        client_name: &str,
        timeout: Duration,
    ) -> Result<(Self, Value), McpClientError> {
        let mut client = Self::with_timeout(mcp_url, timeout)?;
        let init_result = client.initialize(client_name).await?;
        Ok((client, init_result))
    }

    /// Returns the target MCP endpoint URL.
    pub fn mcp_url(&self) -> &str {
        &self.mcp_url
    }

    /// Updates the target MCP endpoint URL while preserving `Mcp-Session-Id`.
    pub fn set_mcp_url(&mut self, mcp_url: impl Into<String>) {
        self.mcp_url = mcp_url.into();
    }

    /// Returns the current `Mcp-Session-Id` header value, if initialized.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// Returns a reference to the underlying `.no_proxy()` [`reqwest::Client`].
    pub const fn http_client(&self) -> &reqwest::Client {
        &self.http
    }

    /// Allocates and returns the next JSON-RPC request ID.
    pub const fn next_request_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Runs the `initialize` + `notifications/initialized` handshake and stores
    /// the returned `Mcp-Session-Id`.
    pub async fn initialize(&mut self, client_name: &str) -> Result<Value, McpClientError> {
        let id = self.next_request_id();
        let init_payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "initialize",
            "params": {
                "protocolVersion": DEFAULT_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {
                    "name": client_name,
                    "version": DEFAULT_CLIENT_VERSION,
                }
            }
        });
        let init_envelope = self
            .post_jsonrpc(&init_payload, self.timeout)
            .await?
            .ok_or_else(|| McpClientError::InvalidResponse {
                url: self.mcp_url.clone(),
                message: "empty initialize response".to_owned(),
            })?;
        let init_result = extract_jsonrpc_result(&self.mcp_url, &init_envelope)?;

        let notif_payload = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
        });
        let _ = self.post_jsonrpc(&notif_payload, self.timeout).await?;

        Ok(init_result)
    }

    /// Calls `tools/list` and returns the JSON-RPC `"result"` value.
    pub async fn list_tools(&mut self) -> Result<Value, McpClientError> {
        self.list_tools_with_timeout(self.timeout).await
    }

    /// Calls `tools/list` with an explicit per-request timeout override.
    pub async fn list_tools_with_timeout(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<Value, McpClientError> {
        let id = self.next_request_id();
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/list",
            "params": {},
        });
        let envelope = self.post_jsonrpc(&payload, timeout).await?.ok_or_else(|| {
            McpClientError::InvalidResponse {
                url: self.mcp_url.clone(),
                message: "empty response from tools/list".to_owned(),
            }
        })?;
        extract_jsonrpc_result(&self.mcp_url, &envelope)
    }

    /// Calls `tools/call` and returns the raw JSON-RPC `"result"` object
    /// without failing on `isError: true`.
    pub async fn call_tool_raw(
        &mut self,
        name: &str,
        arguments: Value,
    ) -> Result<Value, McpClientError> {
        self.call_tool_raw_with_timeout(name, arguments, self.timeout)
            .await
    }

    /// Calls `tools/call` with an explicit timeout override and returns the raw
    /// JSON-RPC `"result"` object without failing on `isError: true`.
    pub async fn call_tool_raw_with_timeout(
        &mut self,
        name: &str,
        arguments: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, McpClientError> {
        let id = self.next_request_id();
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": name,
                "arguments": arguments,
            }
        });
        let envelope = self.post_jsonrpc(&payload, timeout).await?.ok_or_else(|| {
            McpClientError::InvalidResponse {
                url: self.mcp_url.clone(),
                message: "empty response from tools/call".to_owned(),
            }
        })?;
        extract_jsonrpc_result(&self.mcp_url, &envelope)
    }

    /// Calls `tools/call` and unwraps the tool's text payload (parsing JSON
    /// when valid, or returning `Value::String`), returning
    /// [`McpClientError::ToolError`] when `isError` is `true`.
    pub async fn call_tool(
        &mut self,
        name: &str,
        arguments: Value,
    ) -> Result<Value, McpClientError> {
        self.call_tool_with_timeout(name, arguments, self.timeout)
            .await
    }

    /// Calls `tools/call` with an explicit timeout override and unwraps the
    /// tool's text payload.
    pub async fn call_tool_with_timeout(
        &mut self,
        name: &str,
        arguments: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, McpClientError> {
        let result = self
            .call_tool_raw_with_timeout(name, arguments, timeout)
            .await?;
        unwrap_tool_call_result(&result).map_err(|message| McpClientError::ToolError {
            tool: name.to_owned(),
            message,
        })
    }

    /// Sends a `POST` `tools/call` request with an explicit `request_id` and
    /// returns the raw streaming [`reqwest::Response`] without buffering its
    /// body. Useful for parked `wait_for_message` calls and SSE keep-alive
    /// inspection.
    pub async fn post_tool_call_stream(
        &self,
        request_id: u64,
        name: &str,
        arguments: Value,
    ) -> Result<reqwest::Response, McpClientError> {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": "tools/call",
            "params": {
                "name": name,
                "arguments": arguments,
            }
        });
        let mut req = self
            .http
            .post(&self.mcp_url)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
            .json(&payload);
        if let Some(sid) = &self.session_id {
            req = req.header("Mcp-Session-Id", sid);
        }
        let resp = req.send().await.map_err(|err| McpClientError::Transport {
            url: self.mcp_url.clone(),
            message: err.to_string(),
        })?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(McpClientError::HttpStatus {
                url: self.mcp_url.clone(),
                status_code: status.as_u16(),
                body_preview: body.chars().take(200).collect(),
            });
        }
        Ok(resp)
    }

    /// Sends an MCP `notifications/cancelled` notification for `request_id`.
    pub async fn send_cancelled(
        &self,
        request_id: u64,
        reason: &str,
    ) -> Result<(), McpClientError> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": {
                "requestId": request_id,
                "reason": reason,
            }
        });
        let mut req = self
            .http
            .post(&self.mcp_url)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
            .json(&payload);
        if let Some(timeout) = self.timeout {
            req = req.timeout(timeout);
        }
        if let Some(sid) = &self.session_id {
            req = req.header("Mcp-Session-Id", sid);
        }
        let resp = req.send().await.map_err(|err| McpClientError::Transport {
            url: self.mcp_url.clone(),
            message: err.to_string(),
        })?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(McpClientError::HttpStatus {
                url: self.mcp_url.clone(),
                status_code: status.as_u16(),
                body_preview: body.chars().take(200).collect(),
            });
        }
        Ok(())
    }

    /// Opens a standalone `GET /mcp` SSE stream for this session.
    pub async fn open_sse_stream(&self) -> Result<reqwest::Response, McpClientError> {
        let mut req = self
            .http
            .get(&self.mcp_url)
            .header("Accept", "text/event-stream");
        if let Some(sid) = &self.session_id {
            req = req.header("Mcp-Session-Id", sid);
        }
        let resp = req.send().await.map_err(|err| McpClientError::Transport {
            url: self.mcp_url.clone(),
            message: err.to_string(),
        })?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(McpClientError::HttpStatus {
                url: self.mcp_url.clone(),
                status_code: status.as_u16(),
                body_preview: body.chars().take(200).collect(),
            });
        }
        Ok(resp)
    }

    /// Sends `DELETE /mcp` with the current `Mcp-Session-Id` header.
    pub async fn delete_session(&self) -> Result<reqwest::StatusCode, McpClientError> {
        let mut req = self.http.delete(&self.mcp_url);
        if let Some(timeout) = self.timeout {
            req = req.timeout(timeout);
        }
        if let Some(sid) = &self.session_id {
            req = req.header("Mcp-Session-Id", sid);
        }
        let resp = req.send().await.map_err(|err| McpClientError::Transport {
            url: self.mcp_url.clone(),
            message: err.to_string(),
        })?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(McpClientError::HttpStatus {
                url: self.mcp_url.clone(),
                status_code: status.as_u16(),
                body_preview: body.chars().take(200).collect(),
            });
        }
        Ok(status)
    }

    async fn post_jsonrpc(
        &mut self,
        payload: &Value,
        timeout: Option<Duration>,
    ) -> Result<Option<Map<String, Value>>, McpClientError> {
        let mut req = self
            .http
            .post(&self.mcp_url)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
            .json(payload);
        if let Some(t) = timeout {
            req = req.timeout(t);
        }
        if let Some(sid) = &self.session_id {
            req = req.header("Mcp-Session-Id", sid);
        }

        let resp = req.send().await.map_err(|err| McpClientError::Transport {
            url: self.mcp_url.clone(),
            message: err.to_string(),
        })?;

        let status = resp.status();
        if let Some(sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|h| h.to_str().ok())
        {
            self.session_id = Some(sid.to_owned());
        }
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|h| h.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let raw_body = resp.text().await.map_err(|err| McpClientError::Transport {
            url: self.mcp_url.clone(),
            message: err.to_string(),
        })?;

        if !status.is_success() {
            return Err(McpClientError::HttpStatus {
                url: self.mcp_url.clone(),
                status_code: status.as_u16(),
                body_preview: raw_body.chars().take(200).collect(),
            });
        }

        parse_mcp_response_body(&raw_body, &content_type).map_err(|message| {
            McpClientError::InvalidResponse {
                url: self.mcp_url.clone(),
                message,
            }
        })
    }
}

fn build_http_client() -> Result<reqwest::Client, McpClientError> {
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .map_err(|err| McpClientError::ClientBuild {
            message: err.to_string(),
        })
}

fn extract_jsonrpc_result(
    url: &str,
    envelope: &Map<String, Value>,
) -> Result<Value, McpClientError> {
    if let Some(err) = envelope.get("error")
        && !err.is_null()
    {
        return Err(McpClientError::ProtocolError {
            url: url.to_owned(),
            error: err.clone(),
        });
    }
    envelope
        .get("result")
        .cloned()
        .ok_or_else(|| McpClientError::InvalidResponse {
            url: url.to_owned(),
            message: format!("missing result in JSON-RPC response: {envelope:?}"),
        })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn parse_sse_data_lines_extracts_multiple_events_and_skips_comments_and_blanks() {
        let raw = "\
: keep-alive\n\
\n\
event: message\n\
id: 1\n\
retry: 500\n\
data: \n\
data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"step\":1}}\n\
\n\
data: not-valid-json\n\
\n\
data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"step\":2}}\n";

        let events = parse_sse_data_lines(raw);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["result"]["step"], 1);
        assert_eq!(events[1]["result"]["step"], 2);
    }

    #[test]
    fn parse_sse_data_lines_joins_multiline_data_and_handles_crlf_and_cr() {
        let raw = concat!(
            ": keep-alive\r\n",
            "\r\n",
            "event: message\r\n",
            "id: m-1\r\n",
            "data: {\"jsonrpc\":\"2.0\",\r\n",
            "data: \"id\":1,\r\n",
            "data: \"result\":{\"multiline\":true}}\r\n",
            "\r\n",
            "data: {\"jsonrpc\":\"2.0\",\r",
            "data: \"id\":2,\"result\":{\"cr\":true}}\r\r",
        );

        let events = parse_sse_data_lines(raw);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["result"]["multiline"], true);
        assert_eq!(events[1]["result"]["cr"], true);

        let envelope = parse_mcp_response_body(raw, "text/event-stream")
            .unwrap()
            .unwrap();
        assert_eq!(envelope["id"], 2);
        assert_eq!(envelope["result"]["cr"], true);
    }

    #[test]
    fn parse_mcp_response_body_handles_empty_direct_json_and_multi_event_sse() {
        assert_eq!(parse_mcp_response_body("   \n\t ", "").unwrap(), None);

        let direct = parse_mcp_response_body(
            r#"{"jsonrpc":"2.0","id":1,"result":{"ok":true}}"#,
            "application/json",
        )
        .unwrap()
        .unwrap();
        assert_eq!(direct["result"]["ok"], true);

        let multi_sse = parse_mcp_response_body(
            ": keepalive\n\nevent: message\ndata: {\"result\":{\"n\":1}}\n\ndata: {\"result\":{\"n\":2}}\n\n",
            "text/event-stream",
        )
        .unwrap()
        .unwrap();
        assert_eq!(multi_sse["result"]["n"], 2);

        let sse_without_header =
            parse_mcp_response_body("event: message\ndata: {\"result\":{\"tools\":[]}}\n\n", "")
                .unwrap()
                .unwrap();
        assert_eq!(sse_without_header["result"]["tools"], json!([]));

        // Trailing server notification after a JSON-RPC result or error must not clobber the response.
        let trailing_notif = "\
event: message\n\
data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{\"progress\":50}}\n\
\n\
event: message\n\
data: {\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{\"ok\":true}}\n\
\n\
event: message\n\
data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\",\"params\":{\"level\":\"info\"}}\n\n";
        let selected_result = parse_mcp_response_body(trailing_notif, "text/event-stream")
            .unwrap()
            .unwrap();
        assert_eq!(selected_result["id"], 7);
        assert_eq!(selected_result["result"]["ok"], true);

        let trailing_after_err = "\
data: {\"jsonrpc\":\"2.0\",\"id\":8,\"error\":{\"code\":-32602,\"message\":\"bad args\"}}\n\
\n\
data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/resources/updated\"}\n\n";
        let selected_err = parse_mcp_response_body(trailing_after_err, "text/event-stream")
            .unwrap()
            .unwrap();
        assert_eq!(selected_err["id"], 8);
        assert_eq!(selected_err["error"]["code"], -32602);
    }

    #[test]
    fn parse_mcp_response_body_rejects_malformed_and_non_object_payloads() {
        let err_empty_sse =
            parse_mcp_response_body(": only-keepalive\n\n", "text/event-stream").unwrap_err();
        assert!(err_empty_sse.contains("no JSON-RPC data frame"));

        let err_non_object_sse =
            parse_mcp_response_body("data: [1, 2, 3]\n", "text/event-stream").unwrap_err();
        assert!(err_non_object_sse.contains("expected JSON object in SSE frame"));

        let err_bad_json = parse_mcp_response_body("not-json", "application/json").unwrap_err();
        assert!(err_bad_json.contains("expected JSON object in MCP response"));
    }

    #[test]
    fn parse_sse_or_json_rpc_result_unwraps_result_and_surfaces_protocol_errors() {
        let ok_res = parse_sse_or_json_rpc_result(
            "data: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[\"a\"]}}\n",
        )
        .unwrap();
        assert_eq!(ok_res["tools"], json!(["a"]));

        let direct_res =
            parse_sse_or_json_rpc_result(r#"{"jsonrpc":"2.0","id":3,"result":{"ok":true}}"#)
                .unwrap();
        assert_eq!(direct_res["ok"], true);

        let rpc_err = parse_sse_or_json_rpc_result(
            r#"{"jsonrpc":"2.0","id":4,"error":{"code":-32601,"message":"not found"}}"#,
        )
        .unwrap_err();
        assert!(rpc_err.contains("JSON-RPC error"));

        let missing_res = parse_sse_or_json_rpc_result(r#"{"jsonrpc":"2.0","id":5}"#).unwrap_err();
        assert!(missing_res.contains("missing result"));
    }

    #[test]
    fn unwrap_tool_call_result_decodes_json_text_and_errors() {
        let json_res = unwrap_tool_call_result(&json!({
            "content": [{"type": "text", "text": "{\"created\":true}"}],
            "isError": false
        }))
        .unwrap();
        assert_eq!(json_res["created"], true);

        let plain_res = unwrap_tool_call_result(&json!({
            "content": [{"type": "text", "text": "hello"}],
        }))
        .unwrap();
        assert_eq!(plain_res, Value::String("hello".to_owned()));

        let err_res = unwrap_tool_call_result(&json!({
            "content": [{"type": "text", "text": "unauthorized session"}],
            "isError": true
        }))
        .unwrap_err();
        assert_eq!(err_res, "unauthorized session");

        let empty_err = unwrap_tool_call_result(&json!({
            "content": [],
            "isError": true
        }))
        .unwrap_err();
        assert!(empty_err.contains("isError=true"));
    }
}
