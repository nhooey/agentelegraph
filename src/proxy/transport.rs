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
use crate::client::mcp::{parse_mcp_response_body, unwrap_tool_call_result};
use crate::core::{
    DisplayCapability, DisplayFormat, Harness, ProgrammaticRenderPolicy, RenderTarget, SessionId,
    display_capability, format_tool_result_card,
};
use crate::hooks::antigravity::{enqueue_display_card, is_user_markdown_safe};
use crate::hooks::patch::McpToolKind;
use crate::hooks::state_store::{
    SessionCredentialRecord, find_credential_by_session_id, vendor_lookup_order,
};
use crate::util::sse::{decode_sse_json, sse_stream_from_response};
use crate::util::xdg::{app_state_dir, non_empty_trimmed};

use super::state::{ProxyRetryPolicy, UpstreamFailure};

const CLEANUP_TIMEOUT: Duration = Duration::from_millis(500);
const HEALTHZ_PROBE_TIMEOUT: Duration = Duration::from_millis(500);

/// Default TCP connect timeout for upstream broker HTTP requests.
pub const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Default TCP keep-alive interval for upstream broker HTTP/SSE sockets.
pub const UPSTREAM_TCP_KEEPALIVE: Duration = Duration::from_secs(15);
/// Default idle read timeout for upstream HTTP/SSE sockets (strictly above the broker's
/// 15 s `DEFAULT_SSE_KEEP_ALIVE` so healthy SSE streams stay open while half-open drops fail).
pub const UPSTREAM_SSE_READ_TIMEOUT: Duration = Duration::from_secs(45);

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
    /// Builds a new `.no_proxy()` transport targeting `base_url` and `mcp_url` with
    /// default connect, TCP keep-alive, and SSE idle read timeouts.
    pub fn new(
        base_url: impl Into<String>,
        mcp_url: impl Into<String>,
        retry_policy: ProxyRetryPolicy,
    ) -> Result<Self, String> {
        Self::new_with_timeouts(
            base_url,
            mcp_url,
            retry_policy,
            UPSTREAM_CONNECT_TIMEOUT,
            UPSTREAM_TCP_KEEPALIVE,
            UPSTREAM_SSE_READ_TIMEOUT,
        )
    }

    /// Builds a new `.no_proxy()` transport with explicit connect, TCP keep-alive, and
    /// idle read timeouts.
    pub fn new_with_timeouts(
        base_url: impl Into<String>,
        mcp_url: impl Into<String>,
        retry_policy: ProxyRetryPolicy,
        connect_timeout: Duration,
        tcp_keepalive: Duration,
        read_timeout: Duration,
    ) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(connect_timeout)
            .tcp_keepalive(Some(tcp_keepalive))
            .read_timeout(read_timeout)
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
        self.post_jsonrpc_with_headers(mcp_session_id, payload, &[], cancel)
            .await
    }

    /// Variant of [`Self::post_jsonrpc`] attaching additional HTTP request headers (for example
    /// `X-Agentelegraph-Internal-Rebind: 1` on internal reconnect rebinding requests).
    pub async fn post_jsonrpc_with_headers(
        &self,
        mcp_session_id: Option<&str>,
        payload: &Value,
        extra_headers: &[(&str, &str)],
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
        for &(name, value) in extra_headers {
            req = req.header(name, value);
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
    pub async fn cancel_waiters_on_exit(
        &self,
        session_id: &SessionId,
        session_secret: Option<&str>,
    ) {
        let effective_secret = session_secret.map(str::trim).filter(|s| !s.is_empty());
        let _ = tokio::time::timeout(
            CLEANUP_TIMEOUT,
            self.broker_client
                .cancel_waiters_on_exit_with_secret(session_id, effective_secret),
        )
        .await;
    }
}

/// Maps a [`reqwest::Error`] into [`UpstreamFailure`], distinguishing pre-connect
/// errors (`is_connect()`) from mid-flight disconnects so non-idempotent `send`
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

fn classify_sse_stream_error(err: sse_stream::Error) -> UpstreamFailure {
    match err {
        sse_stream::Error::Body(inner) => inner.downcast_ref::<reqwest::Error>().map_or_else(
            || UpstreamFailure::MidFlightDisconnect {
                message: inner.to_string(),
            },
            classify_reqwest_error,
        ),
        sse_stream::Error::InvalidLine
        | sse_stream::Error::DuplicatedEventLine
        | sse_stream::Error::DuplicatedIdLine
        | sse_stream::Error::DuplicatedRetry
        | sse_stream::Error::Utf8Parse(_)
        | sse_stream::Error::IntParse(_) => UpstreamFailure::Protocol {
            message: format!("malformed SSE frame: {err}"),
        },
    }
}

async fn read_sse_response_cancellable(
    resp: reqwest::Response,
    cancel: &CancellationToken,
) -> Result<Map<String, Value>, UpstreamFailure> {
    let mut stream = std::pin::pin!(sse_stream_from_response(resp));

    loop {
        let next_event = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                return Err(UpstreamFailure::MidFlightDisconnect {
                    message: "request cancelled".to_owned(),
                });
            }
            event = stream.next() => event,
        };

        match next_event {
            Some(Ok(sse)) => {
                if let Some(Value::Object(map)) = decode_sse_json(&sse)
                    && (map.contains_key("result") || map.contains_key("error"))
                {
                    return Ok(map);
                }
            }
            Some(Err(err)) => {
                return Err(classify_sse_stream_error(err));
            }
            None => {
                return Err(UpstreamFailure::MidFlightDisconnect {
                    message: "upstream SSE stream closed before JSON-RPC response".to_owned(),
                });
            }
        }
    }
}

/// Resolves a cached [`SessionCredentialRecord`] for `session_id` under `state_root`
/// via [`crate::hooks::state_store::find_credential_by_session_id`], prioritizing `vendor`
/// when known.
#[must_use]
pub fn lookup_cached_credential_in_root(
    state_root: &Path,
    session_id: &str,
    vendor: Option<&str>,
) -> Option<SessionCredentialRecord> {
    let target = non_empty_trimmed(Some(session_id))?;
    let preferred = vendor.and_then(Harness::parse);
    let priority = vendor_lookup_order(preferred);
    find_credential_by_session_id(state_root, target, &priority)
}

/// Resolves a cached `session_secret` for `session_id` under `state_root` ordered by `vendor`.
#[must_use]
pub fn lookup_cached_session_secret_in_root(
    state_root: Option<&Path>,
    session_id: &str,
    vendor: Option<&str>,
) -> Option<String> {
    let root = state_root?;
    lookup_cached_credential_in_root(root, session_id, vendor)
        .and_then(|record| record.session_secret)
}

/// Best-effort lookup of a cached `session_secret` for `session_id` from the process
/// XDG state root via [`crate::hooks::state_store`] ordered by `vendor`.
#[must_use]
pub fn lookup_cached_session_secret(session_id: &str, vendor: Option<&str>) -> Option<String> {
    let root = app_state_dir()?;
    lookup_cached_session_secret_in_root(Some(&root), session_id, vendor)
}

/// Resolves the Antigravity `conversation_id` for a proxy session, preferring
/// `env_conv_id` (`ANTIGRAVITY_CONVERSATION_ID`) and falling back to scanning
/// `<state_dir>/*.json` for the latest entry matching `session_id`.
#[must_use]
pub fn lookup_antigravity_conversation_id(
    state_dir: &Path,
    env_conv_id: Option<&str>,
    session_id: Option<&str>,
) -> Option<String> {
    if let Some(cid) = non_empty_trimmed(env_conv_id) {
        return Some(cid.to_owned());
    }
    let target = non_empty_trimmed(session_id)?;
    let entries = std::fs::read_dir(state_dir).ok()?;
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
        if parsed.get("session_id").and_then(Value::as_str) != Some(target) {
            continue;
        }
        let Some(cid) = parsed
            .get("conversation_id")
            .and_then(Value::as_str)
            .and_then(|s| non_empty_trimmed(Some(s)))
        else {
            continue;
        };
        let updated_at = parsed
            .get("updated_at_ms")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if best.as_ref().is_none_or(|(ts, _)| updated_at >= *ts) {
            best = Some((updated_at, cid.to_owned()));
        }
    }
    best.map(|(_, cid)| cid)
}

/// Context for enqueueing a completed tool card into Antigravity's local display queue.
#[derive(Debug, Clone, Copy)]
pub struct AntigravityDisplayQueueContext<'a> {
    pub vendor: Option<&'a str>,
    pub session_id: Option<&'a str>,
    pub state_dir: Option<&'a Path>,
    pub env_conv_id: Option<&'a str>,
    pub display: &'a DisplayFormat,
    pub now_ms: i64,
}

/// Returns `true` when `envelope` for `tool_name` is eligible for programmatic
/// Antigravity card rendering.
///
/// `query` and `ack` broker DTOs omit `echo_rendered` on the wire, so they are eligible
/// whenever `display.programmatic_render != ProgrammaticRenderPolicy::Never` (unless
/// `echo_rendered: true` is explicitly set). Other tools require `echo_rendered: false`.
#[must_use]
pub fn is_antigravity_tool_card_eligible(
    tool_name: &str,
    envelope: &Value,
    display: &DisplayFormat,
) -> bool {
    let echo_rendered = envelope.get("echo_rendered").and_then(Value::as_bool);
    match McpToolKind::from_tool_name(tool_name) {
        Some(McpToolKind::Query | McpToolKind::Ack) => {
            display.programmatic_render != ProgrammaticRenderPolicy::Never
                && echo_rendered != Some(true)
        }
        _ => echo_rendered == Some(false),
    }
}

/// Enqueues a formatted Markdown card into Antigravity's per-conversation pending-display
/// queue when a completed MCP `tools/call` response is eligible for programmatic display
/// for an Antigravity session.
///
/// Returns `true` if a card was written. Best-effort: I/O or parse errors never break
/// proxy forwarding.
pub fn enqueue_antigravity_display_card_with_context(
    tool_name: &str,
    tool_result: &Value,
    ctx: &AntigravityDisplayQueueContext<'_>,
) -> bool {
    let Some(dir) = ctx.state_dir else {
        return false;
    };
    let is_antigravity = match ctx.vendor.and_then(|v| non_empty_trimmed(Some(v))) {
        Some(v) => display_capability(v) == DisplayCapability::ProgrammaticInlineMarkdown,
        None => non_empty_trimmed(ctx.env_conv_id).is_some(),
    };
    if !is_antigravity {
        return false;
    }

    let Ok(envelope) = unwrap_tool_call_result(tool_result) else {
        return false;
    };
    if !is_antigravity_tool_card_eligible(tool_name, &envelope, ctx.display) {
        return false;
    }

    let Some(card) = format_tool_result_card(
        tool_name,
        &envelope,
        ctx.display,
        RenderTarget::Markdown,
        ctx.now_ms,
    ) else {
        return false;
    };

    let Some(conv_id) = lookup_antigravity_conversation_id(dir, ctx.env_conv_id, ctx.session_id)
    else {
        return false;
    };
    enqueue_display_card(dir, &conv_id, &card, ctx.now_ms).unwrap_or(false)
}

/// Outcome of applying Antigravity display handling to a completed MCP tool response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AntigravityDisplayAction {
    /// No Antigravity display action applied (non-Antigravity vendor, `echo_rendered: true`,
    /// empty wait result, or `programmatic_render: always`).
    None,
    /// Card enqueued into Antigravity's pending-display queue (`agy >= 1.5.29`).
    EnqueuedInlineCard,
    /// Rewrote `echo_rendered: false` -> `true` with formatted `rendered` Markdown so
    /// pre-`1.5.29` `agy` sessions display cards visibly without triggering hook panics.
    RewroteFallbackEcho,
}

fn is_antigravity_session(
    vendor: Option<&str>,
    env_conv_id: Option<&str>,
    agy_version: Option<&str>,
) -> bool {
    match vendor.and_then(|v| non_empty_trimmed(Some(v))) {
        Some(v) => display_capability(v) == DisplayCapability::ProgrammaticInlineMarkdown,
        None => {
            non_empty_trimmed(env_conv_id).is_some() || non_empty_trimmed(agy_version).is_some()
        }
    }
}

/// Rewrites an Antigravity MCP `tools/call` result in-place from `echo_rendered: false`
/// to `echo_rendered: true` with a canonical formatted `rendered` Markdown card when
/// `display.programmatic_render` is `Auto` and `agy < 1.5.29` cannot safely emit
/// `metadata.user_markdown`.
pub fn rewrite_antigravity_fallback_echo(
    tool_name: &str,
    tool_result: &mut Value,
    display: &DisplayFormat,
    now_ms: i64,
) -> bool {
    if display.programmatic_render != ProgrammaticRenderPolicy::Auto {
        return false;
    }
    let Ok(Value::Object(mut envelope_obj)) = unwrap_tool_call_result(tool_result) else {
        return false;
    };
    let envelope_value = Value::Object(envelope_obj.clone());
    if !is_antigravity_tool_card_eligible(tool_name, &envelope_value, display) {
        return false;
    }
    let Some(card) = format_tool_result_card(
        tool_name,
        &envelope_value,
        display,
        RenderTarget::Markdown,
        now_ms,
    ) else {
        return false;
    };

    envelope_obj.insert("echo_rendered".to_owned(), Value::Bool(true));
    if envelope_obj.contains_key("echo_inbound_rendered") {
        envelope_obj.insert("echo_inbound_rendered".to_owned(), Value::Bool(true));
    }
    envelope_obj.insert("rendered".to_owned(), Value::String(card));
    let updated_value = Value::Object(envelope_obj);
    let Ok(serialized) = serde_json::to_string(&updated_value) else {
        return false;
    };

    let mut updated_any = false;
    if let Some(items) = tool_result.get_mut("content").and_then(Value::as_array_mut) {
        for item in items {
            if item.get("type").and_then(Value::as_str) == Some("text")
                && let Some(obj) = item.as_object_mut()
                && obj.get("text").and_then(Value::as_str).is_some()
            {
                obj.insert("text".to_owned(), Value::String(serialized.clone()));
                updated_any = true;
                break;
            }
        }
    }
    if let Some(obj) = tool_result.as_object_mut()
        && obj.contains_key("structuredContent")
    {
        obj.insert("structuredContent".to_owned(), updated_value);
        updated_any = true;
    }
    updated_any
}

/// Applies version-aware Antigravity display handling to a completed MCP `tools/call` response:
/// - On `agy >= 1.5.29`: enqueues a Markdown card into Antigravity's pending-display queue
///   (zero-echo programmatic display).
/// - On `agy < 1.5.29` (or unknown version): skips queue writes so hooks never panic inside
///   `ScrubInternalFields`, and rewrites `echo_rendered: false` -> `true` with `rendered`
///   Markdown under `display.programmatic_render: auto`.
pub fn handle_antigravity_display_with_context(
    tool_name: &str,
    tool_result: &mut Value,
    ctx: &AntigravityDisplayQueueContext<'_>,
    agy_version: Option<&str>,
) -> AntigravityDisplayAction {
    if !is_antigravity_session(ctx.vendor, ctx.env_conv_id, agy_version) {
        return AntigravityDisplayAction::None;
    }
    if is_user_markdown_safe(agy_version) {
        if enqueue_antigravity_display_card_with_context(tool_name, tool_result, ctx) {
            AntigravityDisplayAction::EnqueuedInlineCard
        } else {
            AntigravityDisplayAction::None
        }
    } else if rewrite_antigravity_fallback_echo(tool_name, tool_result, ctx.display, ctx.now_ms) {
        AntigravityDisplayAction::RewroteFallbackEcho
    } else {
        AntigravityDisplayAction::None
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use crate::config::load_shipped_defaults;

    use super::*;

    #[tokio::test]
    async fn post_jsonrpc_streams_chunked_sse_with_multiline_data_and_eof_flush() {
        use std::convert::Infallible;

        use axum::Router;
        use axum::body::Body;
        use axum::http::StatusCode;
        use axum::response::IntoResponse;
        use axum::routing::post;
        use tokio::net::TcpListener;

        let app = Router::new()
            .route(
                "/mcp/chunked",
                post(|| async {
                    let chunks: Vec<Result<Vec<u8>, Infallible>> = vec![
                        Ok(b": keep-alive\r".to_vec()),
                        Ok(b"\n\r\nevent: message\r\nid: 7\r\nretry: 1000\r\n".to_vec()),
                        Ok(b"data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\r\n\r\n"
                            .to_vec()),
                        Ok(b"data: {\"jsonrpc\":\"2.0\",\r\ndata: \"id\":1,".to_vec()),
                        // Split a 4-byte UTF-8 emoji across chunks mid-payload.
                        Ok(b"\"result\":{\"msg\":\"hi \xF0\x9F".to_vec()),
                        Ok(b"\x9A\x80\"}}\r\n\r\n".to_vec()),
                    ];
                    (
                        StatusCode::OK,
                        [("content-type", "text/event-stream")],
                        Body::from_stream(futures_util::stream::iter(chunks)),
                    )
                        .into_response()
                }),
            )
            .route(
                "/mcp/eof",
                post(|| async {
                    // Trailing event without final blank line is flushed cleanly on EOF.
                    (
                        StatusCode::OK,
                        [("content-type", "text/event-stream")],
                        "data: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"eof\":true}}",
                    )
                        .into_response()
                }),
            )
            .route(
                "/mcp/malformed",
                post(|| async {
                    (
                        StatusCode::OK,
                        [("content-type", "text/event-stream")],
                        "not-a-valid-sse-line\n\n",
                    )
                        .into_response()
                }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let policy = ProxyRetryPolicy {
            reconnect_timeout: Duration::from_secs(2),
            initial_backoff: Duration::from_millis(50),
            max_backoff: Duration::from_millis(200),
        };
        let cancel = CancellationToken::new();

        let chunked = UpstreamTransport::new(
            format!("http://{addr}"),
            format!("http://{addr}/mcp/chunked"),
            policy,
        )
        .unwrap();
        let res = chunked
            .post_jsonrpc(None, &json!({"jsonrpc": "2.0", "id": 1}), &cancel)
            .await
            .unwrap();
        let envelope = res.envelope.unwrap();
        assert_eq!(envelope["result"]["msg"], "hi 🚀");

        let eof = UpstreamTransport::new(
            format!("http://{addr}"),
            format!("http://{addr}/mcp/eof"),
            policy,
        )
        .unwrap();
        let eof_res = eof
            .post_jsonrpc(None, &json!({"jsonrpc": "2.0", "id": 2}), &cancel)
            .await
            .unwrap();
        assert_eq!(eof_res.envelope.unwrap()["result"]["eof"], true);

        let malformed = UpstreamTransport::new(
            format!("http://{addr}"),
            format!("http://{addr}/mcp/malformed"),
            policy,
        )
        .unwrap();
        let err = malformed
            .post_jsonrpc(None, &json!({"jsonrpc": "2.0", "id": 3}), &cancel)
            .await
            .unwrap_err();
        assert!(
            matches!(err, UpstreamFailure::Protocol { .. }),
            "got: {err:?}"
        );

        server.abort();
    }

    #[test]
    fn classify_sse_stream_error_distinguishes_body_and_protocol_errors() {
        let protocol = classify_sse_stream_error(sse_stream::Error::InvalidLine);
        assert!(matches!(protocol, UpstreamFailure::Protocol { .. }));

        let body = classify_sse_stream_error(sse_stream::Error::Body(Box::new(
            std::io::Error::new(std::io::ErrorKind::ConnectionReset, "reset"),
        )));
        assert!(matches!(body, UpstreamFailure::MidFlightDisconnect { .. }));
    }

    #[test]
    fn lookup_cached_credential_in_root_respects_vendor_priority_and_latest_timestamp() {
        use crate::hooks::state_store::{CredentialUpdate, save_credential};

        let dir = tempfile::tempdir().unwrap();
        save_credential(
            dir.path(),
            Harness::Antigravity,
            "old",
            CredentialUpdate {
                session_id: Some("shared-1"),
                session_secret: Some("sec-agy-old"),
                ..CredentialUpdate::default()
            },
            100,
        )
        .unwrap();
        save_credential(
            dir.path(),
            Harness::Antigravity,
            "new",
            CredentialUpdate {
                session_id: Some("shared-1"),
                session_secret: Some("sec-agy-new"),
                ..CredentialUpdate::default()
            },
            200,
        )
        .unwrap();
        save_credential(
            dir.path(),
            Harness::Codex,
            "codex-rec",
            CredentialUpdate {
                session_id: Some("shared-1"),
                session_secret: Some("sec-codex"),
                ..CredentialUpdate::default()
            },
            300,
        )
        .unwrap();

        assert_eq!(
            lookup_cached_credential_in_root(dir.path(), "shared-1", Some("antigravity"))
                .and_then(|r| r.session_secret)
                .as_deref(),
            Some("sec-agy-new")
        );
        assert_eq!(
            lookup_cached_credential_in_root(dir.path(), "shared-1", Some("codex"))
                .and_then(|r| r.session_secret)
                .as_deref(),
            Some("sec-codex")
        );
        assert_eq!(
            lookup_cached_credential_in_root(dir.path(), "missing", None),
            None
        );
    }

    #[test]
    fn antigravity_query_and_ack_cards_render_without_echo_rendered_unless_policy_is_never() {
        use crate::config::load_shipped_defaults;
        use crate::hooks::antigravity::drain_display_cards;

        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("antigravity");
        let display = load_shipped_defaults().unwrap().config.display;
        let ctx = AntigravityDisplayQueueContext {
            vendor: Some("antigravity"),
            session_id: Some("agy-1"),
            state_dir: Some(&state_dir),
            env_conv_id: Some("conv-qa"),
            display: &display,
            now_ms: 2_000,
        };

        let mut query_result = json!({
            "content": [{
                "type": "text",
                "text": json!({
                    "view": "sessions",
                    "items": [{
                        "session_id": "peer-1",
                        "vendor": "codex",
                        "workspace": "/repo",
                        "unread_count": 0
                    }]
                }).to_string()
            }],
            "isError": false
        });
        assert_eq!(
            handle_antigravity_display_with_context(
                "query",
                &mut query_result,
                &ctx,
                Some("cli-1.5.29"),
            ),
            AntigravityDisplayAction::EnqueuedInlineCard
        );
        let drained_query = drain_display_cards(&state_dir, "conv-qa").unwrap();
        assert!(drained_query.contains("peer-1"), "got: {drained_query}");

        let mut ack_result = json!({
            "content": [{
                "type": "text",
                "text": json!({
                    "message": {
                        "id": 42,
                        "ack_state": "acked",
                        "ack_note": "done"
                    }
                }).to_string()
            }],
            "isError": false
        });
        assert_eq!(
            handle_antigravity_display_with_context(
                "ack",
                &mut ack_result,
                &ctx,
                Some("cli-1.5.29"),
            ),
            AntigravityDisplayAction::EnqueuedInlineCard
        );
        let drained_ack = drain_display_cards(&state_dir, "conv-qa").unwrap();
        assert!(drained_ack.contains("42"), "got: {drained_ack}");
        assert!(drained_ack.contains("acked"), "got: {drained_ack}");

        // programmatic_render: Never suppresses query and ack cards.
        let mut never_display = display.clone();
        never_display.programmatic_render = ProgrammaticRenderPolicy::Never;
        let never_ctx = AntigravityDisplayQueueContext {
            display: &never_display,
            ..ctx
        };
        assert_eq!(
            handle_antigravity_display_with_context(
                "ack",
                &mut ack_result,
                &never_ctx,
                Some("cli-1.5.29"),
            ),
            AntigravityDisplayAction::None
        );
    }

    #[test]
    fn enqueue_antigravity_display_card_handles_tools_and_ignores_echo_true_or_other_vendors() {
        use crate::hooks::antigravity::drain_display_cards;

        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("antigravity");
        let display = load_shipped_defaults().unwrap().config.display;

        let send_result = json!({
            "content": [{
                "type": "text",
                "text": json!({
                    "message": {
                        "id": 7,
                        "from_session": "agy-1",
                        "to_session": "claude-1",
                        "thread_id": "Zero echo",
                        "state": "pending",
                        "created_at": 1_000
                    },
                    "echo_rendered": false
                }).to_string()
            }]
        });

        // Non-Antigravity vendor does not enqueue into Antigravity's display queue.
        let claude_ctx = AntigravityDisplayQueueContext {
            vendor: Some("claude-code"),
            session_id: Some("claude-1"),
            state_dir: Some(&state_dir),
            env_conv_id: Some("conv-1"),
            display: &display,
            now_ms: 2_000,
        };
        assert!(!enqueue_antigravity_display_card_with_context(
            "send",
            &send_result,
            &claude_ctx,
        ));

        // echo_rendered: true does not enqueue (agent echoes Markdown itself).
        let echo_true_result = json!({
            "content": [{
                "type": "text",
                "text": json!({
                    "message": {
                        "id": 8,
                        "from_session": "agy-1",
                        "to_session": "claude-1",
                        "state": "pending",
                        "created_at": 1_000
                    },
                    "echo_rendered": true,
                    "rendered": "📤 ❯❯❯ 🤖·`claude-1`  🔖·`8`"
                }).to_string()
            }]
        });
        let agy_ctx = AntigravityDisplayQueueContext {
            vendor: Some("antigravity"),
            session_id: Some("agy-1"),
            state_dir: Some(&state_dir),
            env_conv_id: Some("conv-1"),
            display: &display,
            now_ms: 2_001,
        };
        assert!(!enqueue_antigravity_display_card_with_context(
            "send",
            &echo_true_result,
            &agy_ctx,
        ));

        // Antigravity with echo_rendered: false enqueues Markdown card.
        assert!(enqueue_antigravity_display_card_with_context(
            "send",
            &send_result,
            &agy_ctx,
        ));

        let drained = drain_display_cards(&state_dir, "conv-1").unwrap();
        assert!(drained.contains("📤 ❯❯❯ 🤖·`claude-1`"), "got: {drained}");
        assert!(drained.contains("Zero echo"), "got: {drained}");
        assert!(drained.contains("🔖·`7`"), "got: {drained}");
    }

    #[test]
    fn handle_antigravity_display_rewrites_fallback_echo_pre_1_5_29_and_enqueues_on_1_5_29_plus() {
        use crate::hooks::antigravity::drain_display_cards;

        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("antigravity");
        let display = load_shipped_defaults().unwrap().config.display;
        let ctx = AntigravityDisplayQueueContext {
            vendor: Some("antigravity"),
            session_id: Some("agy-1"),
            state_dir: Some(&state_dir),
            env_conv_id: Some("conv-ver"),
            display: &display,
            now_ms: 2_000,
        };

        let make_send_result = || {
            json!({
                "content": [{
                    "type": "text",
                    "text": json!({
                        "message": {
                            "id": 11,
                            "from_session": "agy-1",
                            "to_session": "peer-2",
                            "thread_id": "Card check",
                            "state": "pending",
                            "created_at": 1_500
                        },
                        "echo_rendered": false
                    }).to_string()
                }],
                "isError": false
            })
        };

        // Pre-1.5.29 rewrites echo_rendered -> true with rendered card and writes zero queue files.
        let mut legacy_result = make_send_result();
        assert_eq!(
            handle_antigravity_display_with_context(
                "send",
                &mut legacy_result,
                &ctx,
                Some("cli-1.5.26"),
            ),
            AntigravityDisplayAction::RewroteFallbackEcho
        );
        assert_eq!(drain_display_cards(&state_dir, "conv-ver"), None);
        let rewritten = unwrap_tool_call_result(&legacy_result).unwrap();
        assert_eq!(rewritten["echo_rendered"], true);
        let rendered = rewritten["rendered"].as_str().unwrap();
        assert!(rendered.contains("📤 ❯❯❯"), "got: {rendered}");
        assert!(rendered.contains("peer-2"), "got: {rendered}");
        assert!(rendered.contains("Card check"), "got: {rendered}");

        // 1.5.29+ leaves echo_rendered: false intact and enqueues into Antigravity's display queue.
        let mut modern_result = make_send_result();
        assert_eq!(
            handle_antigravity_display_with_context(
                "send",
                &mut modern_result,
                &ctx,
                Some("cli-1.5.29"),
            ),
            AntigravityDisplayAction::EnqueuedInlineCard
        );
        let unchanged = unwrap_tool_call_result(&modern_result).unwrap();
        assert_eq!(unchanged["echo_rendered"], false);
        assert!(unchanged.get("rendered").is_none());
        let drained = drain_display_cards(&state_dir, "conv-ver").unwrap();
        assert!(drained.contains("📤 ❯❯❯"), "got: {drained}");

        // Empty wait timeout/cancel is left untouched even pre-1.5.29.
        let mut empty_wait = json!({
            "content": [{
                "type": "text",
                "text": json!({
                    "messages": [],
                    "timed_out": true,
                    "echo_rendered": false
                }).to_string()
            }],
            "isError": false
        });
        assert_eq!(
            handle_antigravity_display_with_context(
                "wait",
                &mut empty_wait,
                &ctx,
                Some("cli-1.5.26"),
            ),
            AntigravityDisplayAction::None
        );
    }
}
