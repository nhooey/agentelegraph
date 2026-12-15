//! Async Streamable HTTP + SSE upstream transport for `agentelegraph mcp-proxy`.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{Map, Value, json};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::client::BrokerClient;
use crate::client::mcp::parse_mcp_response_body;
use crate::core::SessionId;
use crate::hooks::antigravity::default_state_dir as default_antigravity_state_dir;
use crate::hooks::claude::default_secrets_dir as default_claude_secrets_dir;

use super::state::{ProxyRetryPolicy, UpstreamFailure};

const CLEANUP_TIMEOUT: Duration = Duration::from_millis(500);
const HEALTHZ_PROBE_TIMEOUT: Duration = Duration::from_millis(500);

/// Incremental Server-Sent Events (SSE) parser that yields parsed JSON values
/// from `data:` lines across arbitrary chunk boundaries.
#[derive(Debug, Default)]
pub struct SseFrameParser {
    line_buf: Vec<u8>,
    data_lines: Vec<String>,
}

impl SseFrameParser {
    /// Creates a new empty SSE parser.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds raw bytes from an SSE stream and returns all complete JSON events decoded so far.
    pub fn push_chunk(&mut self, chunk: &[u8]) -> Vec<Value> {
        let mut out = Vec::new();
        for &byte in chunk {
            if byte == b'\n' {
                if self.line_buf.last() == Some(&b'\r') {
                    self.line_buf.pop();
                }
                let line = String::from_utf8_lossy(&self.line_buf).into_owned();
                self.line_buf.clear();
                if let Some(event) = self.process_line(&line) {
                    out.push(event);
                }
            } else {
                self.line_buf.push(byte);
            }
        }
        out
    }

    /// Flushes any trailing buffered event at EOF.
    pub fn finish(&mut self) -> Vec<Value> {
        let mut out = Vec::new();
        if !self.line_buf.is_empty() {
            if self.line_buf.last() == Some(&b'\r') {
                self.line_buf.pop();
            }
            let line = String::from_utf8_lossy(&self.line_buf).into_owned();
            self.line_buf.clear();
            if let Some(event) = self.process_line(&line) {
                out.push(event);
            }
        }
        if let Some(event) = self.flush_event() {
            out.push(event);
        }
        out
    }

    fn process_line(&mut self, line: &str) -> Option<Value> {
        if line.is_empty() {
            return self.flush_event();
        }
        if line.starts_with(':') {
            return None;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            let payload = rest.strip_prefix(' ').unwrap_or(rest);
            self.data_lines.push(payload.to_owned());
        }
        None
    }

    fn flush_event(&mut self) -> Option<Value> {
        if self.data_lines.is_empty() {
            return None;
        }
        let joined = self.data_lines.join("\n");
        self.data_lines.clear();
        let trimmed = joined.trim();
        if trimmed.is_empty() {
            return None;
        }
        serde_json::from_str::<Value>(trimmed).ok()
    }
}

/// Result of an upstream Streamable HTTP JSON-RPC `POST /mcp` call.
#[derive(Debug, Clone)]
pub struct UpstreamPostResult {
    pub mcp_session_id: Option<String>,
    pub envelope: Option<Map<String, Value>>,
}

/// Async Streamable HTTP and management endpoint transport for the reconnect proxy.
#[derive(Debug, Clone)]
pub struct UpstreamTransport {
    mcp_url: String,
    http: reqwest::Client,
    broker_client: BrokerClient,
    next_id: Arc<AtomicU64>,
    retry_policy: ProxyRetryPolicy,
}

impl UpstreamTransport {
    /// Builds a new `.no_proxy()` transport targeting `base_url` and `mcp_url`.
    pub fn new(
        base_url: impl Into<String>,
        mcp_url: impl Into<String>,
        retry_policy: ProxyRetryPolicy,
    ) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .map_err(|err| format!("failed to build HTTP client: {err}"))?;
        let broker_client = BrokerClient::from_base_url(base_url, HEALTHZ_PROBE_TIMEOUT)
            .map_err(|err| format!("failed to build broker client: {err}"))?;
        Ok(Self {
            mcp_url: mcp_url.into(),
            http,
            broker_client,
            next_id: Arc::new(AtomicU64::new(1)),
            retry_policy,
        })
    }

    /// Returns the configured retry policy.
    #[must_use]
    pub const fn retry_policy(&self) -> ProxyRetryPolicy {
        self.retry_policy
    }

    /// Allocates a unique upstream JSON-RPC request ID.
    #[must_use]
    pub fn next_request_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Sends a JSON-RPC payload to `POST /mcp`, streaming SSE responses until the
    /// matching JSON-RPC response frame arrives or `cancel` fires.
    pub async fn post_jsonrpc(
        &self,
        mcp_session_id: Option<&str>,
        payload: &Value,
        cancel: &CancellationToken,
    ) -> Result<UpstreamPostResult, UpstreamFailure> {
        let mut req = self
            .http
            .post(&self.mcp_url)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
            .json(payload);
        if let Some(sid) = mcp_session_id {
            req = req.header("Mcp-Session-Id", sid);
        }

        let resp = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                return Err(UpstreamFailure::MidFlightDisconnect {
                    message: "request cancelled".to_owned(),
                });
            }
            res = req.send() => res.map_err(|err| classify_reqwest_error(&err))?,
        };

        let status = resp.status();
        let returned_sid = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|h| h.to_str().ok())
            .map(ToOwned::to_owned);
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|h| h.to_str().ok())
            .unwrap_or("")
            .to_owned();

        if !status.is_success() {
            let body = read_text_cancellable(resp, cancel)
                .await
                .unwrap_or_default();
            return Err(UpstreamFailure::HttpStatus {
                status_code: status.as_u16(),
                body_preview: body.chars().take(200).collect(),
            });
        }

        if content_type.contains("text/event-stream") {
            let envelope = read_sse_response_cancellable(resp, cancel).await?;
            return Ok(UpstreamPostResult {
                mcp_session_id: returned_sid,
                envelope: Some(envelope),
            });
        }

        let raw_body = read_text_cancellable(resp, cancel).await?;
        let envelope = parse_mcp_response_body(&raw_body, &content_type)
            .map_err(|message| UpstreamFailure::Protocol { message })?;
        Ok(UpstreamPostResult {
            mcp_session_id: returned_sid,
            envelope,
        })
    }

    /// Opens a standalone `GET /mcp` SSE stream for server-initiated notifications.
    pub async fn open_sse_stream(
        &self,
        mcp_session_id: &str,
        cancel: &CancellationToken,
    ) -> Result<reqwest::Response, UpstreamFailure> {
        let req = self
            .http
            .get(&self.mcp_url)
            .header("Accept", "text/event-stream")
            .header("Mcp-Session-Id", mcp_session_id);

        let resp = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                return Err(UpstreamFailure::MidFlightDisconnect {
                    message: "SSE stream cancelled".to_owned(),
                });
            }
            res = req.send() => res.map_err(|err| classify_reqwest_error(&err))?,
        };

        let status = resp.status();
        if !status.is_success() {
            let body = read_text_cancellable(resp, cancel)
                .await
                .unwrap_or_default();
            return Err(UpstreamFailure::HttpStatus {
                status_code: status.as_u16(),
                body_preview: body.chars().take(200).collect(),
            });
        }

        Ok(resp)
    }

    /// Polls `GET /healthz` with bounded exponential backoff until healthy, `deadline`, or `cancel`.
    pub async fn wait_for_healthz(
        &self,
        deadline: Instant,
        initial_delay: Option<Duration>,
        cancel: &CancellationToken,
    ) -> Result<(), UpstreamFailure> {
        if let Some(delay) = initial_delay
            && !delay.is_zero()
        {
            let sleep_dur = delay.min(deadline.saturating_duration_since(Instant::now()));
            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    return Err(UpstreamFailure::MidFlightDisconnect {
                        message: "reconnect cancelled".to_owned(),
                    });
                }
                () = tokio::time::sleep(sleep_dur) => {}
            }
        }

        let mut attempt = 0u32;
        loop {
            if cancel.is_cancelled() {
                return Err(UpstreamFailure::MidFlightDisconnect {
                    message: "reconnect cancelled".to_owned(),
                });
            }

            let probe = tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    return Err(UpstreamFailure::MidFlightDisconnect {
                        message: "reconnect cancelled".to_owned(),
                    });
                }
                res = self.broker_client.probe_healthz() => res,
            };

            if probe.is_ok() {
                return Ok(());
            }

            let now = Instant::now();
            if now >= deadline {
                return Err(UpstreamFailure::Timeout {
                    message: format!(
                        "broker did not recover on /healthz within {}s",
                        self.retry_policy.reconnect_timeout.as_secs()
                    ),
                });
            }

            let backoff = self
                .retry_policy
                .backoff_for_attempt(attempt)
                .min(deadline.saturating_duration_since(now));
            attempt = attempt.saturating_add(1);
            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    return Err(UpstreamFailure::MidFlightDisconnect {
                        message: "reconnect cancelled".to_owned(),
                    });
                }
                () = tokio::time::sleep(backoff) => {}
            }
        }
    }

    /// Best-effort `notifications/cancelled` to upstream with a short timeout.
    pub async fn send_cancelled(
        &self,
        mcp_session_id: Option<&str>,
        upstream_id: u64,
        reason: &str,
    ) {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": {
                "requestId": upstream_id,
                "reason": reason,
            }
        });
        let mut req = self
            .http
            .post(&self.mcp_url)
            .timeout(CLEANUP_TIMEOUT)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
            .json(&payload);
        if let Some(sid) = mcp_session_id {
            req = req.header("Mcp-Session-Id", sid);
        }
        let _ = req.send().await;
    }

    /// Best-effort `DELETE /mcp` teardown with a short timeout.
    pub async fn delete_session(&self, mcp_session_id: &str) {
        let _ = self
            .http
            .delete(&self.mcp_url)
            .timeout(CLEANUP_TIMEOUT)
            .header("Mcp-Session-Id", mcp_session_id)
            .send()
            .await;
    }

    /// Best-effort scoped `POST /waiters/cancel` (`clean_exit: true`) with a short timeout.
    pub async fn cancel_waiters_on_exit(&self, session_id: &SessionId) {
        let _ = tokio::time::timeout(
            CLEANUP_TIMEOUT,
            self.broker_client.cancel_waiters_on_exit(session_id),
        )
        .await;
    }
}

/// Maps a [`reqwest::Error`] into [`UpstreamFailure`], distinguishing pre-connect
/// errors (`is_connect()`) from mid-flight disconnects so non-idempotent `send_message`
/// retries remain strictly pre-send only.
pub fn classify_reqwest_error(err: &reqwest::Error) -> UpstreamFailure {
    if err.is_connect() {
        UpstreamFailure::PreConnect {
            message: err.to_string(),
        }
    } else if err.is_timeout() {
        UpstreamFailure::Timeout {
            message: err.to_string(),
        }
    } else {
        UpstreamFailure::MidFlightDisconnect {
            message: err.to_string(),
        }
    }
}

async fn read_text_cancellable(
    resp: reqwest::Response,
    cancel: &CancellationToken,
) -> Result<String, UpstreamFailure> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(UpstreamFailure::MidFlightDisconnect {
            message: "request cancelled".to_owned(),
        }),
        res = resp.text() => res.map_err(|err| classify_reqwest_error(&err)),
    }
}

async fn read_sse_response_cancellable(
    resp: reqwest::Response,
    cancel: &CancellationToken,
) -> Result<Map<String, Value>, UpstreamFailure> {
    let mut stream = resp.bytes_stream();
    let mut parser = SseFrameParser::new();
    let mut last_response: Option<Map<String, Value>> = None;

    loop {
        let next_chunk = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                return Err(UpstreamFailure::MidFlightDisconnect {
                    message: "request cancelled".to_owned(),
                });
            }
            chunk = stream.next() => chunk,
        };

        match next_chunk {
            Some(Ok(bytes)) => {
                for event in parser.push_chunk(&bytes) {
                    if let Value::Object(map) = event
                        && (map.contains_key("result") || map.contains_key("error"))
                    {
                        return Ok(map);
                    }
                }
            }
            Some(Err(err)) => {
                return Err(classify_reqwest_error(&err));
            }
            None => {
                for event in parser.finish() {
                    if let Value::Object(map) = event
                        && (map.contains_key("result") || map.contains_key("error"))
                    {
                        last_response = Some(map);
                    }
                }
                return last_response.ok_or_else(|| UpstreamFailure::MidFlightDisconnect {
                    message: "upstream SSE stream closed before JSON-RPC response".to_owned(),
                });
            }
        }
    }
}

/// Best-effort lookup of a cached `session_secret` for `session_id` from local XDG state
/// directories (`antigravity/*.json` and `secrets/*.json`).
#[must_use]
pub fn lookup_cached_session_secret(session_id: &str) -> Option<String> {
    let target = session_id.trim();
    if target.is_empty() {
        return None;
    }
    if let Some(dir) = default_antigravity_state_dir()
        && let Some(secret) = scan_dir_for_session_secret(&dir, target)
    {
        return Some(secret);
    }
    if let Some(dir) = default_claude_secrets_dir()
        && let Some(secret) = scan_dir_for_session_secret(&dir, target)
    {
        return Some(secret);
    }
    None
}

fn scan_dir_for_session_secret(dir: &Path, target_session_id: &str) -> Option<String> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut best: Option<(i64, String)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(contents) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(parsed) = serde_json::from_str::<Value>(&contents) else {
            continue;
        };
        let Some(sid) = parsed.get("session_id").and_then(Value::as_str) else {
            continue;
        };
        if sid != target_session_id {
            continue;
        }
        let Some(secret) = parsed
            .get("session_secret")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let updated_at = parsed
            .get("updated_at_ms")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if best.as_ref().is_none_or(|(ts, _)| updated_at >= *ts) {
            best = Some((updated_at, secret.to_owned()));
        }
    }
    best.map(|(_, secret)| secret)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn sse_frame_parser_handles_chunk_splits_comments_and_multiline_data() {
        let mut parser = SseFrameParser::new();
        assert!(parser.push_chunk(b": keep-alive\r\n\r\n").is_empty());

        let part1 = b"event: message\ndata: {\"jsonrpc\":\"2.0\",";
        let part2 =
            b"\"method\":\"notifications/claude/channel\",\"params\":{\"content\":\"hi\"}}\n\n";
        assert!(parser.push_chunk(part1).is_empty());
        let events = parser.push_chunk(part2);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["method"], "notifications/claude/channel");
        assert_eq!(events[0]["params"]["content"], "hi");

        // Trailing frame without final blank line is flushed on finish().
        assert!(
            parser
                .push_chunk(b"data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"ok\":true}}")
                .is_empty()
        );
        let trailing = parser.finish();
        assert_eq!(trailing.len(), 1);
        assert_eq!(trailing[0]["result"]["ok"], true);
    }

    #[test]
    fn scan_dir_for_session_secret_picks_latest_matching_entry() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("old.json"),
            r#"{"session_id":"agy-1","session_secret":"sec-old","updated_at_ms":100}"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("new.json"),
            r#"{"session_id":"agy-1","session_secret":"sec-new","updated_at_ms":200}"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("other.json"),
            r#"{"session_id":"agy-2","session_secret":"sec-other","updated_at_ms":300}"#,
        )
        .unwrap();

        assert_eq!(
            scan_dir_for_session_secret(dir.path(), "agy-1").as_deref(),
            Some("sec-new")
        );
        assert_eq!(
            scan_dir_for_session_secret(dir.path(), "agy-2").as_deref(),
            Some("sec-other")
        );
        assert_eq!(scan_dir_for_session_secret(dir.path(), "missing"), None);
    }
}
