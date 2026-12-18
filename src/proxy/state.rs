//! Pure state machine, retry policy, and timeout-budget helpers for `agentelegraph mcp-proxy`.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::client::mcp::unwrap_tool_call_result;
use crate::config::ProxyConfig;
use crate::core::IdempotencyKey;

/// Reconnect timeout and exponential backoff bounds for broker recovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProxyRetryPolicy {
    pub reconnect_timeout: Duration,
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
}

impl ProxyRetryPolicy {
    /// Builds a [`ProxyRetryPolicy`] from validated [`ProxyConfig`].
    #[must_use]
    pub const fn from_config(config: &ProxyConfig) -> Self {
        Self {
            reconnect_timeout: Duration::from_secs(config.reconnect_timeout_seconds),
            initial_backoff: Duration::from_millis(config.initial_backoff_ms),
            max_backoff: Duration::from_millis(config.max_backoff_ms),
        }
    }

    /// Computes bounded exponential backoff (`initial_backoff * 2^attempt`, capped at `max_backoff`).
    #[must_use]
    pub fn backoff_for_attempt(&self, attempt: u32) -> Duration {
        let shift = attempt.min(30);
        let factor = 1u32 << shift;
        self.initial_backoff
            .saturating_mul(factor)
            .min(self.max_backoff)
    }
}

/// Safe idempotency retry boundary for an upstream MCP request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolRetryPolicy {
    /// Safe to retry across broker restarts, mid-flight disconnects, and HTTP 404/502/503.
    AlwaysRetry,
    /// Safe to retry ONLY when TCP connect failed before any request bytes were transmitted.
    PreSendOnly,
    /// Never automatically retry.
    Never,
}

/// Classifies the safe retry boundary for an MCP `tools/call` tool name.
#[must_use]
pub fn classify_tool_retry_policy(tool_name: &str) -> ToolRetryPolicy {
    match tool_name {
        "wait_for_message" | "wait" | "register" | "list_sessions" | "query" | "revoke_message"
        | "revoke" => ToolRetryPolicy::AlwaysRetry,
        "send_message" | "send" | "ack_message" | "ack" => ToolRetryPolicy::PreSendOnly,
        _ => ToolRetryPolicy::Never,
    }
}

/// Classifies the safe retry boundary for an MCP `tools/call` invocation, upgrading
/// single-recipient `send_message` / `send` calls carrying a valid `idempotency_key`
/// (and no `to_filter`) to [`ToolRetryPolicy::AlwaysRetry`].
#[must_use]
pub fn classify_tool_call_retry_policy(
    tool_name: &str,
    arguments: Option<&Value>,
) -> ToolRetryPolicy {
    if matches!(tool_name, "send_message" | "send")
        && is_idempotent_single_recipient_send(arguments)
    {
        return ToolRetryPolicy::AlwaysRetry;
    }
    classify_tool_retry_policy(tool_name)
}

fn is_idempotent_single_recipient_send(arguments: Option<&Value>) -> bool {
    let Some(args) = arguments.and_then(Value::as_object) else {
        return false;
    };
    let has_valid_key = args
        .get("idempotency_key")
        .and_then(Value::as_str)
        .is_some_and(|raw| IdempotencyKey::parse(raw).is_ok());
    let has_single_target = args
        .get("to_session")
        .and_then(Value::as_str)
        .is_some_and(|raw| !raw.trim().is_empty());
    let has_filter = args.get("to_filter").is_some_and(|val| !val.is_null());
    has_valid_key && has_single_target && !has_filter
}

/// Classifies the safe retry boundary for any downstream JSON-RPC method.
#[must_use]
pub fn classify_method_retry_policy(method: &str, params: Option<&Value>) -> ToolRetryPolicy {
    match method {
        "tools/call" => params
            .and_then(|p| p.get("name"))
            .and_then(Value::as_str)
            .map_or(ToolRetryPolicy::Never, |name| {
                let arguments = params.and_then(|p| p.get("arguments"));
                classify_tool_call_retry_policy(name, arguments)
            }),
        "initialize" | "tools/list" | "ping" | "resources/list" | "prompts/list" => {
            ToolRetryPolicy::AlwaysRetry
        }
        _ => ToolRetryPolicy::Never,
    }
}

/// Returns `true` when `tool_name` is `wait_for_message` (or future Plan 04 alias `wait`).
#[must_use]
pub fn is_wait_tool(tool_name: &str) -> bool {
    matches!(tool_name, "wait_for_message" | "wait")
}

/// Returns `true` when `tool_name` is `register`.
#[must_use]
pub fn is_register_tool(tool_name: &str) -> bool {
    tool_name == "register"
}

/// Categorized upstream transport/HTTP failure used to decide whether retry or reconnect is safe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpstreamFailure {
    /// TCP connection failed before any request bytes were transmitted (e.g. `ECONNREFUSED`).
    PreConnect { message: String },
    /// Transport dropped or returned EOF after request bytes were transmitted.
    MidFlightDisconnect { message: String },
    /// Upstream returned a non-2xx HTTP status code.
    HttpStatus {
        status_code: u16,
        body_preview: String,
    },
    /// Request timed out waiting for upstream response.
    Timeout { message: String },
    /// Upstream returned a malformed or invalid MCP/JSON-RPC payload.
    Protocol { message: String },
}

impl UpstreamFailure {
    /// Returns `true` when this failure may be retried transparently under `policy`.
    #[must_use]
    pub const fn is_retryable(&self, policy: ToolRetryPolicy) -> bool {
        match policy {
            ToolRetryPolicy::AlwaysRetry => matches!(
                self,
                Self::PreConnect { .. }
                    | Self::MidFlightDisconnect { .. }
                    | Self::HttpStatus {
                        status_code: 404 | 502 | 503,
                        ..
                    }
            ),
            ToolRetryPolicy::PreSendOnly => matches!(self, Self::PreConnect { .. }),
            ToolRetryPolicy::Never => false,
        }
    }

    /// Returns `true` when this failure indicates the broker restarted or lost the MCP session.
    #[must_use]
    pub const fn indicates_restart(&self) -> bool {
        matches!(
            self,
            Self::PreConnect { .. }
                | Self::MidFlightDisconnect { .. }
                | Self::HttpStatus {
                    status_code: 404 | 502 | 503,
                    ..
                }
        )
    }

    /// Formats a concise human-readable error message for downstream JSON-RPC error responses.
    #[must_use]
    pub fn display_message(&self) -> String {
        match self {
            Self::PreConnect { message } => format!("broker unreachable before send: {message}"),
            Self::MidFlightDisconnect { message } => {
                format!("broker disconnected mid-flight: {message}")
            }
            Self::HttpStatus {
                status_code,
                body_preview,
            } => {
                if body_preview.is_empty() {
                    format!("broker returned HTTP {status_code}")
                } else {
                    format!("broker returned HTTP {status_code}: {body_preview}")
                }
            }
            Self::Timeout { message } => format!("broker request timed out: {message}"),
            Self::Protocol { message } => format!("invalid broker MCP response: {message}"),
        }
    }
}

/// Disposition of an upstream `wait_for_message` / `wait` `tools/call` result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitResponseDisposition {
    /// Broker is shutting down/restarting (`broker_restarting: true` with no delivered messages);
    /// suppress from downstream and resume after `/healthz` recovery.
    BrokerRestarting,
    /// Genuine message delivery, normal timeout, explicit cancellation, or domain error;
    /// forward downstream immediately.
    ForwardDownstream,
}

/// Classifies a `tools/call` JSON-RPC `"result"` object for `wait_for_message` / `wait`.
#[must_use]
pub fn classify_wait_tool_result(result: &Value) -> WaitResponseDisposition {
    let Ok(payload) = unwrap_tool_call_result(result) else {
        return WaitResponseDisposition::ForwardDownstream;
    };
    let is_restarting = payload
        .get("broker_restarting")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let has_messages = payload
        .get("messages")
        .and_then(Value::as_array)
        .is_some_and(|msgs| !msgs.is_empty());

    if is_restarting && !has_messages {
        WaitResponseDisposition::BrokerRestarting
    } else {
        WaitResponseDisposition::ForwardDownstream
    }
}

/// Adjusts a `wait_for_message` `timeout_seconds` argument by `elapsed` wall-clock time
/// when resuming after a broker restart.
///
/// - `None` stays `None` (broker default).
/// - Negative values (such as `-1` infinite wait) stay unchanged.
/// - `0` (non-blocking drain) stays `0`.
/// - Positive finite timeouts subtract `elapsed.as_secs()`, clamped to `0` so the resumed
///   call still performs one final atomic drain before timing out.
#[must_use]
pub fn remaining_wait_timeout_seconds(
    original_timeout: Option<i64>,
    elapsed: Duration,
) -> Option<i64> {
    match original_timeout {
        None => None,
        Some(t) if t <= 0 => Some(t),
        Some(t) => {
            let elapsed_secs = i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX);
            Some(t.saturating_sub(elapsed_secs).max(0))
        }
    }
}

/// Downstream MCP `initialize` parameters captured so the proxy can faithfully
/// re-initialize upstream sessions after a broker restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownstreamInitState {
    pub protocol_version: Option<String>,
    pub capabilities: Value,
    pub client_info: Value,
    pub advertises_claude_channel: bool,
}

impl DownstreamInitState {
    /// Captures downstream `initialize` parameters and detects `claude/channel` support.
    #[must_use]
    pub fn from_initialize_params(params: Option<&Value>) -> Self {
        let protocol_version = params
            .and_then(|p| p.get("protocolVersion"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let capabilities = params
            .and_then(|p| p.get("capabilities"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        let client_info = params
            .and_then(|p| p.get("clientInfo"))
            .cloned()
            .unwrap_or_else(|| {
                json!({
                    "name": "agentelegraph-mcp-proxy",
                    "version": crate::VERSION,
                })
            });
        let advertises_claude_channel = capabilities
            .get("experimental")
            .and_then(Value::as_object)
            .and_then(|exp| exp.get("claude/channel"))
            .is_some_and(|v| !v.is_null());

        Self {
            protocol_version,
            capabilities,
            client_info,
            advertises_claude_channel,
        }
    }

    /// Builds upstream `initialize` params preserving downstream capabilities and client info.
    #[must_use]
    pub fn to_initialize_params(&self) -> Value {
        json!({
            "protocolVersion": self
                .protocol_version
                .as_deref()
                .unwrap_or(crate::client::mcp::DEFAULT_PROTOCOL_VERSION),
            "capabilities": self.capabilities,
            "clientInfo": self.client_info,
        })
    }
}

/// Observed broker session identity cached by the proxy for transparent re-binding
/// and re-registration across broker restarts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionIdentity {
    pub session_id: Option<String>,
    pub vendor: Option<String>,
    pub workspace: Option<String>,
    pub description: Option<String>,
    pub mode: Option<String>,
    pub supports_claude_channel: Option<bool>,
    pub session_secret: Option<String>,
}

impl SessionIdentity {
    /// Captures fields from an outgoing `register` tool call.
    pub fn observe_register_request(&mut self, args: &Value) {
        update_opt_string(&mut self.session_id, args.get("session_id"));
        update_opt_string(&mut self.vendor, args.get("vendor"));
        update_opt_string(&mut self.workspace, args.get("workspace"));
        update_opt_string(&mut self.description, args.get("description"));
        update_opt_string(&mut self.mode, args.get("mode"));
        update_opt_string(&mut self.session_secret, args.get("session_secret"));
        if let Some(flag) = args.get("supports_claude_channel").and_then(Value::as_bool) {
            self.supports_claude_channel = Some(flag);
        }
    }

    /// Captures canonical session identity and `session_secret` from a successful `register` result.
    pub fn observe_register_response(&mut self, tool_result: &Value) {
        let Ok(payload) = unwrap_tool_call_result(tool_result) else {
            return;
        };
        if let Some(session) = payload.get("session") {
            update_opt_string(&mut self.session_id, session.get("session_id"));
            update_opt_string(&mut self.vendor, session.get("vendor"));
            update_opt_string(&mut self.workspace, session.get("workspace"));
            update_opt_string(&mut self.description, session.get("description"));
            if let Some(flag) = session
                .get("supports_claude_channel")
                .and_then(Value::as_bool)
            {
                self.supports_claude_channel = Some(flag);
            }
        }
        update_opt_string(&mut self.mode, payload.get("mode"));
        update_opt_string(&mut self.session_secret, payload.get("session_secret"));
    }

    /// Captures fields from an outgoing `wait_for_message` / `wait` tool call.
    pub fn observe_wait_request(&mut self, args: &Value) {
        update_opt_string(&mut self.session_id, args.get("session_id"));
        update_opt_string(&mut self.session_secret, args.get("session_secret"));
        update_opt_string(&mut self.vendor, args.get("vendor"));
        update_opt_string(&mut self.workspace, args.get("workspace"));
        update_opt_string(&mut self.description, args.get("description"));
        update_opt_string(&mut self.mode, args.get("mode"));
    }

    /// Captures `session_secret` returned by an auto-registering `wait_for_message` call.
    pub fn observe_wait_response(&mut self, tool_result: &Value) {
        let Ok(payload) = unwrap_tool_call_result(tool_result) else {
            return;
        };
        update_opt_string(&mut self.session_secret, payload.get("session_secret"));
    }

    /// Captures `from_session` and `session_secret` from `send_message` / `revoke_message`.
    pub fn observe_sender_request(&mut self, args: &Value) {
        update_opt_string(&mut self.session_id, args.get("from_session"));
        update_opt_string(&mut self.session_secret, args.get("session_secret"));
    }

    /// Captures `session_id` and `session_secret` from `ack_message` / `ack`.
    pub fn observe_ack_request(&mut self, args: &Value) {
        update_opt_string(&mut self.session_id, args.get("session_id"));
        update_opt_string(&mut self.session_secret, args.get("session_secret"));
    }

    /// Merges credentials from a local XDG state cache without overwriting live credentials
    /// already observed on the connection.
    pub fn merge_cached_credentials(
        &mut self,
        session_id: Option<&str>,
        session_secret: Option<&str>,
    ) {
        if self.session_id.is_none()
            && let Some(id) = non_empty(session_id)
        {
            self.session_id = Some(id.to_owned());
        }
        if self.session_secret.is_none()
            && let Some(secret) = non_empty(session_secret)
        {
            self.session_secret = Some(secret.to_owned());
        }
    }

    /// Builds `register` tool arguments for re-binding or re-registering after a broker restart.
    ///
    /// Returns `None` when `vendor` and `workspace` have not been observed yet (for example,
    /// a session pre-registered via HTTP before the first MCP `wait_for_message`).
    #[must_use]
    pub fn rebind_register_arguments(&self) -> Option<Value> {
        let vendor = self.vendor.as_deref()?;
        let workspace = self.workspace.as_deref()?;
        let mut map = Map::new();
        if let Some(id) = &self.session_id {
            map.insert("session_id".to_owned(), Value::String(id.clone()));
        }
        map.insert("vendor".to_owned(), Value::String(vendor.to_owned()));
        map.insert("workspace".to_owned(), Value::String(workspace.to_owned()));
        if let Some(desc) = &self.description {
            map.insert("description".to_owned(), Value::String(desc.clone()));
        }
        if let Some(mode) = &self.mode {
            map.insert("mode".to_owned(), Value::String(mode.clone()));
        }
        if let Some(flag) = self.supports_claude_channel {
            map.insert("supports_claude_channel".to_owned(), Value::Bool(flag));
        }
        if let Some(secret) = &self.session_secret {
            map.insert("session_secret".to_owned(), Value::String(secret.clone()));
        }
        Some(Value::Object(map))
    }

    /// Rewrites `wait_for_message` arguments for a post-restart resume:
    /// adjusts finite `timeout_seconds` by `elapsed` and fills missing identity fields
    /// so the resumed call authenticates and re-binds cleanly on a fresh `Mcp-Session-Id`.
    #[must_use]
    pub fn rewrite_wait_arguments(&self, original_args: &Value, elapsed: Duration) -> Value {
        let mut map = original_args.as_object().cloned().unwrap_or_default();
        let orig_timeout = map.get("timeout_seconds").and_then(Value::as_i64);
        if let Some(adjusted) = remaining_wait_timeout_seconds(orig_timeout, elapsed) {
            map.insert("timeout_seconds".to_owned(), json!(adjusted));
        }
        insert_if_missing(&mut map, "session_id", self.session_id.as_deref());
        insert_if_missing(&mut map, "session_secret", self.session_secret.as_deref());
        insert_if_missing(&mut map, "vendor", self.vendor.as_deref());
        insert_if_missing(&mut map, "workspace", self.workspace.as_deref());
        insert_if_missing(&mut map, "description", self.description.as_deref());
        insert_if_missing(&mut map, "mode", self.mode.as_deref());
        Value::Object(map)
    }
}

/// Active downstream JSON-RPC request tracked for `notifications/cancelled` forwarding
/// and clean `stdin` EOF teardown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InFlightRequest {
    pub downstream_id: Value,
    pub upstream_id: u64,
    pub method: String,
    pub tool_name: Option<String>,
}

/// Complete pure state tracked by a single `agentelegraph mcp-proxy` instance.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProxyState {
    pub init: Option<DownstreamInitState>,
    pub upstream_mcp_session_id: Option<String>,
    pub identity: SessionIdentity,
    pub in_flight: BTreeMap<String, InFlightRequest>,
}

impl ProxyState {
    /// Canonical string key for a JSON-RPC request `id` (number, string, or null).
    #[must_use]
    pub fn canonical_request_key(id: &Value) -> String {
        match id {
            Value::Number(n) => format!("n:{n}"),
            Value::String(s) => format!("s:{s}"),
            other @ (Value::Null | Value::Bool(_) | Value::Array(_) | Value::Object(_)) => {
                format!("o:{other}")
            }
        }
    }

    /// Returns `true` when the proxy should maintain a `GET /mcp` SSE relay for
    /// `notifications/claude/channel`.
    #[must_use]
    pub fn should_run_sse(&self) -> bool {
        self.init
            .as_ref()
            .is_some_and(|init| init.advertises_claude_channel)
            || self.identity.supports_claude_channel == Some(true)
    }

    /// Records downstream `initialize` parameters.
    pub fn observe_initialize(&mut self, params: Option<&Value>) {
        self.init = Some(DownstreamInitState::from_initialize_params(params));
    }

    /// Updates cached session identity from an outgoing `tools/call` request.
    pub fn observe_tool_call_request(&mut self, tool_name: &str, args: &Value) {
        if is_register_tool(tool_name) {
            self.identity.observe_register_request(args);
        } else if is_wait_tool(tool_name) {
            self.identity.observe_wait_request(args);
        } else if matches!(
            tool_name,
            "send_message" | "send" | "revoke_message" | "revoke"
        ) {
            self.identity.observe_sender_request(args);
        } else if matches!(tool_name, "ack_message" | "ack") {
            self.identity.observe_ack_request(args);
        }
    }

    /// Updates cached session identity from a completed `tools/call` response.
    pub fn observe_tool_call_response(&mut self, tool_name: &str, tool_result: &Value) {
        if is_register_tool(tool_name) {
            self.identity.observe_register_response(tool_result);
        } else if is_wait_tool(tool_name) {
            self.identity.observe_wait_response(tool_result);
        }
    }

    /// Registers an in-flight request mapped from `downstream_id` to `upstream_id`.
    pub fn track_in_flight(
        &mut self,
        downstream_id: Value,
        upstream_id: u64,
        method: String,
        tool_name: Option<String>,
    ) -> String {
        let key = Self::canonical_request_key(&downstream_id);
        self.in_flight.insert(
            key.clone(),
            InFlightRequest {
                downstream_id,
                upstream_id,
                method,
                tool_name,
            },
        );
        key
    }

    /// Updates the upstream JSON-RPC ID for a tracked request when retried after reconnect.
    pub fn update_upstream_id(&mut self, key: &str, upstream_id: u64) {
        if let Some(entry) = self.in_flight.get_mut(key) {
            entry.upstream_id = upstream_id;
        }
    }

    /// Removes and returns a tracked in-flight request by canonical key.
    pub fn remove_in_flight(&mut self, key: &str) -> Option<InFlightRequest> {
        self.in_flight.remove(key)
    }

    /// Looks up a tracked in-flight request by its downstream JSON-RPC `id`.
    #[must_use]
    pub fn lookup_in_flight(&self, downstream_id: &Value) -> Option<&InFlightRequest> {
        let key = Self::canonical_request_key(downstream_id);
        self.in_flight.get(&key)
    }

    /// Returns all currently tracked upstream JSON-RPC request IDs.
    #[must_use]
    pub fn in_flight_upstream_ids(&self) -> Vec<u64> {
        self.in_flight.values().map(|req| req.upstream_id).collect()
    }
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

fn update_opt_string(slot: &mut Option<String>, value: Option<&Value>) {
    if let Some(s) = value.and_then(Value::as_str).map(str::trim)
        && !s.is_empty()
    {
        *slot = Some(s.to_owned());
    }
}

fn insert_if_missing(map: &mut Map<String, Value>, key: &str, value: Option<&str>) {
    let missing = map
        .get(key)
        .is_none_or(|existing| existing.is_null() || existing.as_str() == Some(""));
    if missing && let Some(v) = non_empty(value) {
        map.insert(key.to_owned(), Value::String(v.to_owned()));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn wrap_tool_json(payload: &Value) -> Value {
        json!({
            "content": [{
                "type": "text",
                "text": serde_json::to_string(payload).unwrap(),
            }],
            "isError": false,
        })
    }

    #[test]
    fn backoff_doubles_exponentially_and_caps_at_max() {
        let policy = ProxyRetryPolicy {
            reconnect_timeout: Duration::from_secs(30),
            initial_backoff: Duration::from_millis(100),
            max_backoff: Duration::from_millis(1000),
        };
        assert_eq!(policy.backoff_for_attempt(0), Duration::from_millis(100));
        assert_eq!(policy.backoff_for_attempt(1), Duration::from_millis(200));
        assert_eq!(policy.backoff_for_attempt(2), Duration::from_millis(400));
        assert_eq!(policy.backoff_for_attempt(3), Duration::from_millis(800));
        assert_eq!(policy.backoff_for_attempt(4), Duration::from_millis(1000));
        assert_eq!(policy.backoff_for_attempt(60), Duration::from_millis(1000));
    }

    #[test]
    fn wait_result_classifier_intercepts_broker_restarting_and_passes_through_everything_else() {
        let restarting = wrap_tool_json(&json!({
            "messages": [],
            "timed_out": false,
            "cancelled": true,
            "broker_restarting": true,
            "echo_rendered": false,
        }));
        assert_eq!(
            classify_wait_tool_result(&restarting),
            WaitResponseDisposition::BrokerRestarting
        );

        // Genuine message delivery must always forward downstream even if broker_restarting were set.
        let delivered = wrap_tool_json(&json!({
            "messages": [{"id": 1, "from_session": "peer", "body": "hi"}],
            "timed_out": false,
            "broker_restarting": true,
            "echo_rendered": true,
        }));
        assert_eq!(
            classify_wait_tool_result(&delivered),
            WaitResponseDisposition::ForwardDownstream
        );

        // Normal timeout forwards downstream.
        let timed_out = wrap_tool_json(&json!({
            "messages": [],
            "timed_out": true,
            "echo_rendered": false,
        }));
        assert_eq!(
            classify_wait_tool_result(&timed_out),
            WaitResponseDisposition::ForwardDownstream
        );

        // Explicit external cancellation (broker_restarting: false) forwards downstream.
        let external_cancel = wrap_tool_json(&json!({
            "messages": [],
            "timed_out": false,
            "cancelled": true,
            "broker_restarting": false,
            "echo_rendered": false,
        }));
        assert_eq!(
            classify_wait_tool_result(&external_cancel),
            WaitResponseDisposition::ForwardDownstream
        );

        // Permanent domain error (isError: true) forwards downstream.
        let unauth_err = json!({
            "content": [{"type": "text", "text": "unauthorized session"}],
            "isError": true,
        });
        assert_eq!(
            classify_wait_tool_result(&unauth_err),
            WaitResponseDisposition::ForwardDownstream
        );
    }

    #[test]
    fn remaining_wait_timeout_subtracts_elapsed_clamps_to_zero_and_preserves_infinite() {
        assert_eq!(
            remaining_wait_timeout_seconds(None, Duration::from_secs(5)),
            None
        );
        assert_eq!(
            remaining_wait_timeout_seconds(Some(-1), Duration::from_secs(120)),
            Some(-1)
        );
        assert_eq!(
            remaining_wait_timeout_seconds(Some(0), Duration::from_secs(3)),
            Some(0)
        );
        assert_eq!(
            remaining_wait_timeout_seconds(Some(30), Duration::from_secs(7)),
            Some(23)
        );
        assert_eq!(
            remaining_wait_timeout_seconds(Some(10), Duration::from_secs(10)),
            Some(0)
        );
        assert_eq!(
            remaining_wait_timeout_seconds(Some(10), Duration::from_secs(25)),
            Some(0)
        );
    }

    #[test]
    fn retry_boundary_blocks_mid_flight_send_message_and_allows_idempotent_tools() {
        let pre_connect = UpstreamFailure::PreConnect {
            message: "connection refused".to_owned(),
        };
        let mid_flight = UpstreamFailure::MidFlightDisconnect {
            message: "unexpected EOF".to_owned(),
        };
        let http_404 = UpstreamFailure::HttpStatus {
            status_code: 404,
            body_preview: "session not found".to_owned(),
        };
        let http_503 = UpstreamFailure::HttpStatus {
            status_code: 503,
            body_preview: "restarting".to_owned(),
        };
        let http_403 = UpstreamFailure::HttpStatus {
            status_code: 403,
            body_preview: "forbidden".to_owned(),
        };

        // send_message / send / ack_message / ack: retry ONLY on PreConnect, never mid-flight or HTTP status.
        for pre_send_tool in ["send_message", "send", "ack_message", "ack"] {
            let policy = classify_tool_retry_policy(pre_send_tool);
            assert_eq!(policy, ToolRetryPolicy::PreSendOnly);
            assert!(pre_connect.is_retryable(policy));
            assert!(!mid_flight.is_retryable(policy));
            assert!(!http_404.is_retryable(policy));
            assert!(!http_503.is_retryable(policy));
            assert!(!http_403.is_retryable(policy));
        }

        // Idempotent / read-only tools: retry on PreConnect, MidFlightDisconnect, 404/502/503,
        // but never on permanent 403.
        for safe_tool in [
            "wait_for_message",
            "wait",
            "register",
            "list_sessions",
            "query",
            "revoke_message",
            "revoke",
        ] {
            let policy = classify_tool_retry_policy(safe_tool);
            assert_eq!(policy, ToolRetryPolicy::AlwaysRetry);
            assert!(pre_connect.is_retryable(policy));
            assert!(mid_flight.is_retryable(policy));
            assert!(http_404.is_retryable(policy));
            assert!(http_503.is_retryable(policy));
            assert!(!http_403.is_retryable(policy));
        }

        // Unknown tools: never retry.
        assert_eq!(
            classify_tool_retry_policy("custom_side_effect"),
            ToolRetryPolicy::Never
        );
        assert!(!pre_connect.is_retryable(ToolRetryPolicy::Never));
    }

    #[test]
    fn method_retry_policy_upgrades_keyed_single_send_only() {
        for send_tool in ["send_message", "send"] {
            // Single-recipient with valid idempotency_key -> AlwaysRetry.
            let keyed = json!({
                "name": send_tool,
                "arguments": {
                    "to_session": "peer",
                    "body": "hello",
                    "idempotency_key": "req-1"
                }
            });
            assert_eq!(
                classify_method_retry_policy("tools/call", Some(&keyed)),
                ToolRetryPolicy::AlwaysRetry
            );

            // Keyless single-recipient -> PreSendOnly.
            let keyless = json!({
                "name": send_tool,
                "arguments": {
                    "to_session": "peer",
                    "body": "hello"
                }
            });
            assert_eq!(
                classify_method_retry_policy("tools/call", Some(&keyless)),
                ToolRetryPolicy::PreSendOnly
            );

            // Blank or oversized idempotency_key -> PreSendOnly.
            let blank_key = json!({
                "name": send_tool,
                "arguments": {
                    "to_session": "peer",
                    "body": "hello",
                    "idempotency_key": "   "
                }
            });
            assert_eq!(
                classify_method_retry_policy("tools/call", Some(&blank_key)),
                ToolRetryPolicy::PreSendOnly
            );
            let long_key = json!({
                "name": send_tool,
                "arguments": {
                    "to_session": "peer",
                    "body": "hello",
                    "idempotency_key": "k".repeat(129)
                }
            });
            assert_eq!(
                classify_method_retry_policy("tools/call", Some(&long_key)),
                ToolRetryPolicy::PreSendOnly
            );

            // to_filter (with or without to_session) -> PreSendOnly even if idempotency_key is set.
            let filtered = json!({
                "name": send_tool,
                "arguments": {
                    "to_filter": { "vendor": ["codex"] },
                    "max_recipients": 2,
                    "body": "hello",
                    "idempotency_key": "req-1"
                }
            });
            assert_eq!(
                classify_method_retry_policy("tools/call", Some(&filtered)),
                ToolRetryPolicy::PreSendOnly
            );
            let ambiguous = json!({
                "name": send_tool,
                "arguments": {
                    "to_session": "peer",
                    "to_filter": { "vendor": ["codex"] },
                    "body": "hello",
                    "idempotency_key": "req-1"
                }
            });
            assert_eq!(
                classify_method_retry_policy("tools/call", Some(&ambiguous)),
                ToolRetryPolicy::PreSendOnly
            );
        }
    }

    #[test]
    fn proxy_state_tracks_identity_claude_channel_and_wait_rewriting() {
        let mut state = ProxyState::default();
        assert!(!state.should_run_sse());

        state.observe_initialize(Some(&json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {
                "experimental": {
                    "claude/channel": {}
                }
            },
            "clientInfo": { "name": "claude-code", "version": "1.0" }
        })));
        assert!(state.should_run_sse());

        state.observe_tool_call_request(
            "register",
            &json!({
                "session_id": "claude-main",
                "vendor": "claude-code",
                "workspace": "/repo",
                "mode": "listen",
                "supports_claude_channel": true,
            }),
        );
        state.observe_tool_call_response(
            "register",
            &wrap_tool_json(&json!({
                "session": {
                    "session_id": "claude-main",
                    "vendor": "claude-code",
                    "workspace": "/repo",
                    "supports_claude_channel": true,
                },
                "session_secret": "sec-abc-123",
                "mode": "listen",
                "created": true,
            })),
        );

        let rebind = state.identity.rebind_register_arguments().unwrap();
        assert_eq!(rebind["session_id"], "claude-main");
        assert_eq!(rebind["vendor"], "claude-code");
        assert_eq!(rebind["workspace"], "/repo");
        assert_eq!(rebind["session_secret"], "sec-abc-123");
        assert_eq!(rebind["supports_claude_channel"], true);

        let rewritten = state
            .identity
            .rewrite_wait_arguments(&json!({ "timeout_seconds": 60 }), Duration::from_secs(12));
        assert_eq!(rewritten["timeout_seconds"], 48);
        assert_eq!(rewritten["session_id"], "claude-main");
        assert_eq!(rewritten["session_secret"], "sec-abc-123");
    }
}
