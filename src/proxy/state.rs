//! Pure state machine, retry policy, and timeout-budget helpers for `agentelegraph mcp-proxy`.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::client::mcp::unwrap_tool_call_result;
use crate::config::ProxyConfig;
use crate::core::IdempotencyKey;
use crate::hooks::patch::{
    McpToolKind, PreToolUsePatchContext, apply_tool_input_patch, compute_tool_input_patch,
};
use crate::hooks::state_store::SessionCredentialRecord;

/// Maximum number of reconnect/retry attempts for a single proxy request or SSE recovery episode.
pub const MAX_RECONNECT_ATTEMPTS: u32 = 8;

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
        "wait" | "register" | "query" | "revoke" => ToolRetryPolicy::AlwaysRetry,
        "send" | "ack" => ToolRetryPolicy::PreSendOnly,
        _ => ToolRetryPolicy::Never,
    }
}

/// Classifies the safe retry boundary for an MCP `tools/call` invocation, upgrading
/// single-recipient `send` calls carrying a valid `idempotency_key`
/// (and no `to_filter`) to [`ToolRetryPolicy::AlwaysRetry`].
#[must_use]
pub fn classify_tool_call_retry_policy(
    tool_name: &str,
    arguments: Option<&Value>,
) -> ToolRetryPolicy {
    if tool_name == "send" && is_idempotent_single_recipient_send(arguments) {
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

/// Returns `true` when `tool_name` is `wait`.
#[must_use]
pub fn is_wait_tool(tool_name: &str) -> bool {
    tool_name == "wait"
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
                    | Self::Timeout { .. }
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

    /// Returns `true` when this failure is a permanent HTTP 4xx client error
    /// (anything in `400..500` other than session-not-found `404`, timeout `408`, or rate-limit `429`).
    #[must_use]
    pub const fn is_permanent_client_error(&self) -> bool {
        matches!(
            self,
            Self::HttpStatus { status_code, .. }
                if *status_code >= 400
                    && *status_code < 500
                    && !matches!(*status_code, 404 | 408 | 429)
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

/// Disposition of an upstream `wait` `tools/call` result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitResponseDisposition {
    /// Broker is shutting down/restarting (`broker_restarting: true` with no delivered messages);
    /// suppress from downstream and resume after `/healthz` recovery.
    BrokerRestarting,
    /// Genuine message delivery, normal timeout, explicit cancellation, or domain error;
    /// forward downstream immediately.
    ForwardDownstream,
}

/// Classifies a `tools/call` JSON-RPC `"result"` object for `wait`.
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

/// Adjusts a `wait` `timeout_seconds` argument by `elapsed` wall-clock time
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
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SessionIdentity {
    pub session_id: Option<String>,
    pub vendor: Option<String>,
    pub workspace: Option<String>,
    pub description: Option<String>,
    pub mode: Option<String>,
    pub supports_claude_channel: Option<bool>,
    pub session_secret: Option<String>,
}

impl std::fmt::Debug for SessionIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionIdentity")
            .field("session_id", &self.session_id)
            .field("vendor", &self.vendor)
            .field("workspace", &self.workspace)
            .field("description", &self.description)
            .field("mode", &self.mode)
            .field("supports_claude_channel", &self.supports_claude_channel)
            .field(
                "session_secret",
                &self.session_secret.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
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

    /// Captures fields from an outgoing `wait` tool call.
    pub fn observe_wait_request(&mut self, args: &Value) {
        update_opt_string(&mut self.session_id, args.get("session_id"));
        update_opt_string(&mut self.session_secret, args.get("session_secret"));
        update_opt_string(&mut self.vendor, args.get("vendor"));
        update_opt_string(&mut self.workspace, args.get("workspace"));
        update_opt_string(&mut self.description, args.get("description"));
        update_opt_string(&mut self.mode, args.get("mode"));
    }

    /// Captures `session_secret` returned by an auto-registering `wait` call.
    pub fn observe_wait_response(&mut self, tool_result: &Value) {
        let Ok(payload) = unwrap_tool_call_result(tool_result) else {
            return;
        };
        update_opt_string(&mut self.session_secret, payload.get("session_secret"));
    }

    /// Captures `from_session` and `session_secret` from `send` / `revoke`.
    pub fn observe_sender_request(&mut self, args: &Value) {
        update_opt_string(&mut self.session_id, args.get("from_session"));
        update_opt_string(&mut self.session_secret, args.get("session_secret"));
    }

    /// Captures `session_id` and `session_secret` from `ack`.
    pub fn observe_ack_request(&mut self, args: &Value) {
        update_opt_string(&mut self.session_id, args.get("session_id"));
        update_opt_string(&mut self.session_secret, args.get("session_secret"));
    }

    /// Captures `caller_session` and `session_secret` from `query`.
    pub fn observe_query_request(&mut self, args: &Value) {
        update_opt_string(&mut self.session_id, args.get("caller_session"));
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

    /// Merges a [`SessionCredentialRecord`] from `state_store` without overwriting
    /// live fields already observed on the connection.
    pub fn merge_credential_record(&mut self, record: &SessionCredentialRecord) {
        self.merge_cached_credentials(
            record.session_id.as_deref(),
            record.session_secret.as_deref(),
        );
        if self.vendor.is_none()
            && let Some(vendor) = non_empty(record.vendor.as_deref())
        {
            self.vendor = Some(vendor.to_owned());
        }
        if self.workspace.is_none()
            && let Some(workspace) = non_empty(record.workspace.as_deref())
        {
            self.workspace = Some(workspace.to_owned());
        }
        if self.mode.is_none()
            && let Some(mode) = non_empty(record.mode.as_deref())
        {
            self.mode = Some(mode.to_owned());
        }
    }

    /// Captures session metadata (`vendor`, `workspace`, `description`, `mode`,
    /// `supports_claude_channel`) for `self.session_id` from a `query { view: "sessions" }`
    /// response so HTTP-pre-registered sessions can re-register cleanly after restart.
    pub fn observe_query_session_response(&mut self, tool_result: &Value) {
        let Some(target_sid) = self.session_id.as_deref() else {
            return;
        };
        let Ok(payload) = unwrap_tool_call_result(tool_result) else {
            return;
        };
        let Some(items) = payload.get("items").and_then(Value::as_array) else {
            return;
        };
        let Some(entry) = items
            .iter()
            .find(|item| item.get("session_id").and_then(Value::as_str) == Some(target_sid))
        else {
            return;
        };
        if self.vendor.is_none() {
            update_opt_string(&mut self.vendor, entry.get("vendor"));
        }
        if self.workspace.is_none() {
            update_opt_string(&mut self.workspace, entry.get("workspace"));
        }
        if self.description.is_none() {
            update_opt_string(&mut self.description, entry.get("description"));
        }
        if self.mode.is_none() {
            update_opt_string(&mut self.mode, entry.get("mode"));
        }
        if self.supports_claude_channel.is_none()
            && let Some(flag) = entry
                .get("supports_claude_channel")
                .and_then(Value::as_bool)
        {
            self.supports_claude_channel = Some(flag);
        }
    }

    /// Injects cached caller identity and `session_secret` across all six MCP tools
    /// (`register`, `wait`, `send`, `revoke`, `ack`, `query`), strictly guarded by exact
    /// `session_id` ownership, and deducts `elapsed_for_wait` from finite `wait` timeouts.
    #[must_use]
    pub fn apply_tool_credentials(
        &self,
        tool_name: &str,
        original_args: &Value,
        fallback_record: Option<&SessionCredentialRecord>,
        elapsed_for_wait: Option<Duration>,
    ) -> Value {
        let mut map = original_args.as_object().cloned().unwrap_or_default();
        let Some(tool) = McpToolKind::from_tool_name(tool_name) else {
            return Value::Object(map);
        };

        if tool == McpToolKind::Wait
            && let Some(elapsed) = elapsed_for_wait
        {
            let orig_timeout = map.get("timeout_seconds").and_then(Value::as_i64);
            if let Some(adjusted) = remaining_wait_timeout_seconds(orig_timeout, elapsed) {
                map.insert("timeout_seconds".to_owned(), json!(adjusted));
            }
        }

        let explicit_target = extract_explicit_tool_session(tool_name, original_args);

        let matching_fallback = fallback_record.filter(|rec| {
            let Some(rec_sid) = non_empty(rec.session_id.as_deref()) else {
                return false;
            };
            match (&self.session_id, explicit_target) {
                (Some(bound_sid), _) => bound_sid == rec_sid,
                (None, Some(target)) => target == rec_sid,
                (None, None) => true,
            }
        });

        let effective_session_id = self
            .session_id
            .as_deref()
            .or_else(|| matching_fallback.and_then(|r| r.session_id.as_deref()));

        // Exact session_id ownership guard: never inject credentials or registration defaults
        // when the tool call explicitly targets a different session.
        if let (Some(target), Some(owner)) = (explicit_target, non_empty(effective_session_id))
            && target != owner
        {
            return Value::Object(map);
        }

        let effective_secret = self
            .session_secret
            .as_deref()
            .or_else(|| matching_fallback.and_then(|r| r.session_secret.as_deref()));
        let effective_vendor = self
            .vendor
            .as_deref()
            .or_else(|| matching_fallback.and_then(|r| r.vendor.as_deref()));
        let effective_workspace = self
            .workspace
            .as_deref()
            .or_else(|| matching_fallback.and_then(|r| r.workspace.as_deref()));
        let effective_mode = self
            .mode
            .as_deref()
            .or_else(|| matching_fallback.and_then(|r| r.mode.as_deref()));

        let ctx = PreToolUsePatchContext {
            session_id: effective_session_id,
            session_secret: effective_secret,
            vendor: effective_vendor,
            workspace: effective_workspace,
            mode: effective_mode,
            ..PreToolUsePatchContext::default()
        };

        let patch = compute_tool_input_patch(tool, &map, &ctx);
        let mut patched = apply_tool_input_patch(&map, patch).unwrap_or(map);

        if tool == McpToolKind::Wait && elapsed_for_wait.is_some() {
            insert_if_missing(&mut patched, "description", self.description.as_deref());
        }

        Value::Object(patched)
    }

    /// Builds `register` tool arguments for re-binding or re-registering after a broker restart.
    ///
    /// Returns `None` when `vendor` and `workspace` have not been observed yet (for example,
    /// a session pre-registered via HTTP before the first MCP `wait`).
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
    pub in_flight: BTreeMap<(String, u64), InFlightRequest>,
}

/// Extracts the explicit caller target session named in `args` for `tool_name`, if any.
#[must_use]
pub fn extract_explicit_tool_session<'a>(tool_name: &str, args: &'a Value) -> Option<&'a str> {
    let map = args.as_object()?;
    let tool = McpToolKind::from_tool_name(tool_name)?;
    match tool {
        McpToolKind::Register | McpToolKind::Wait | McpToolKind::Ack => {
            non_empty(map.get("session_id").and_then(Value::as_str))
        }
        McpToolKind::Send | McpToolKind::Revoke => {
            non_empty(map.get("from_session").and_then(Value::as_str))
        }
        McpToolKind::Query => {
            non_empty(map.get("caller_session").and_then(Value::as_str)).or_else(|| {
                non_empty(map.get("session_id").and_then(Value::as_str))
                    .filter(|raw| !raw.contains('*') && !raw.contains('?'))
            })
        }
    }
}

/// Returns `true` when `args` already carries a non-empty `session_secret`.
#[must_use]
pub fn tool_args_have_session_secret(args: &Value) -> bool {
    args.as_object()
        .and_then(|map| map.get("session_secret"))
        .and_then(Value::as_str)
        .is_some_and(|raw| !raw.trim().is_empty())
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
        match tool_name {
            "register" => self.identity.observe_register_request(args),
            "wait" => self.identity.observe_wait_request(args),
            "send" | "revoke" => self.identity.observe_sender_request(args),
            "ack" => self.identity.observe_ack_request(args),
            "query" => self.identity.observe_query_request(args),
            _ => {}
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

    /// Registers an in-flight request mapped from `(downstream_key, instance_id)` to `upstream_id`.
    pub fn track_in_flight(
        &mut self,
        downstream_id: Value,
        upstream_id: u64,
        method: String,
        tool_name: Option<String>,
    ) -> (String, u64) {
        let key = (Self::canonical_request_key(&downstream_id), upstream_id);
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
    pub fn update_upstream_id(&mut self, key: &(String, u64), upstream_id: u64) {
        if let Some(entry) = self.in_flight.get_mut(key) {
            entry.upstream_id = upstream_id;
        }
    }

    /// Removes and returns a tracked in-flight request by its unique `(downstream_key, instance_id)`.
    pub fn remove_in_flight(&mut self, key: &(String, u64)) -> Option<InFlightRequest> {
        self.in_flight.remove(key)
    }

    /// Returns all tracked upstream JSON-RPC IDs matching `downstream_id`.
    #[must_use]
    pub fn lookup_in_flight_upstream_ids(&self, downstream_id: &Value) -> Vec<u64> {
        let target_key = Self::canonical_request_key(downstream_id);
        self.in_flight
            .iter()
            .filter_map(|((key, _), req)| (*key == target_key).then_some(req.upstream_id))
            .collect()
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
    fn retry_boundary_blocks_mid_flight_send_and_allows_idempotent_tools() {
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
        let timeout = UpstreamFailure::Timeout {
            message: "idle read timeout".to_owned(),
        };

        // send / ack: retry ONLY on PreConnect, never mid-flight, timeout, or HTTP status.
        for pre_send_tool in ["send", "ack"] {
            let policy = classify_tool_retry_policy(pre_send_tool);
            assert_eq!(policy, ToolRetryPolicy::PreSendOnly);
            assert!(pre_connect.is_retryable(policy));
            assert!(!mid_flight.is_retryable(policy));
            assert!(!timeout.is_retryable(policy));
            assert!(!http_404.is_retryable(policy));
            assert!(!http_503.is_retryable(policy));
            assert!(!http_403.is_retryable(policy));
        }

        // Idempotent / read-only tools: retry on PreConnect, MidFlightDisconnect, Timeout,
        // and 404/502/503, but never on permanent 403.
        for safe_tool in ["wait", "register", "query", "revoke"] {
            let policy = classify_tool_retry_policy(safe_tool);
            assert_eq!(policy, ToolRetryPolicy::AlwaysRetry);
            assert!(pre_connect.is_retryable(policy));
            assert!(mid_flight.is_retryable(policy));
            assert!(timeout.is_retryable(policy));
            assert!(http_404.is_retryable(policy));
            assert!(http_503.is_retryable(policy));
            assert!(!http_403.is_retryable(policy));
        }

        // Unknown / retired legacy tools: never retry.
        for unknown in ["custom_side_effect", "send_message", "wait_for_message"] {
            assert_eq!(classify_tool_retry_policy(unknown), ToolRetryPolicy::Never);
        }
        assert!(!pre_connect.is_retryable(ToolRetryPolicy::Never));
        assert!(!timeout.is_retryable(ToolRetryPolicy::Never));
    }

    #[test]
    fn method_retry_policy_upgrades_keyed_single_send_only() {
        let send_tool = "send";
        {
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

        let rewritten = state.identity.apply_tool_credentials(
            "wait",
            &json!({ "timeout_seconds": 60 }),
            None,
            Some(Duration::from_secs(12)),
        );
        assert_eq!(rewritten["timeout_seconds"], 48);
        assert_eq!(rewritten["session_id"], "claude-main");
        assert_eq!(rewritten["session_secret"], "sec-abc-123");
    }

    #[test]
    fn permanent_client_error_distinguishes_non_retryable_4xx_from_404_408_429_and_5xx() {
        for permanent in [400, 401, 403, 405, 406, 409, 422] {
            let err = UpstreamFailure::HttpStatus {
                status_code: permanent,
                body_preview: String::new(),
            };
            assert!(
                err.is_permanent_client_error(),
                "expected {permanent} to be permanent"
            );
        }
        for transient in [404, 408, 429, 500, 502, 503] {
            let err = UpstreamFailure::HttpStatus {
                status_code: transient,
                body_preview: String::new(),
            };
            assert!(
                !err.is_permanent_client_error(),
                "expected {transient} NOT to be permanent"
            );
        }
    }

    #[test]
    fn apply_tool_credentials_injects_across_all_six_tools_with_exact_session_id_guard() {
        let cached = SessionCredentialRecord {
            session_id: Some("codex-1".to_owned()),
            session_secret: Some("sec-codex-1".to_owned()),
            vendor: Some("codex".to_owned()),
            workspace: Some("/repo".to_owned()),
            mode: Some("on-demand".to_owned()),
            ..SessionCredentialRecord::default()
        };
        let unbound = SessionIdentity::default();

        // Unbound attempt == 0 with matching explicit target across all six tools.
        let cases = [
            ("register", json!({"session_id": "codex-1"}), "session_id"),
            (
                "wait",
                json!({"session_id": "codex-1", "timeout_seconds": 10}),
                "session_id",
            ),
            (
                "send",
                json!({"from_session": "codex-1", "to_session": "peer", "body": "hi"}),
                "from_session",
            ),
            (
                "revoke",
                json!({"from_session": "codex-1", "message_id": 1}),
                "from_session",
            ),
            (
                "ack",
                json!({"session_id": "codex-1", "message_id": 1, "state": "acked"}),
                "session_id",
            ),
            (
                "query",
                json!({"caller_session": "codex-1", "view": "sessions"}),
                "caller_session",
            ),
        ];
        for (tool, args, id_key) in cases {
            let patched = unbound.apply_tool_credentials(tool, &args, Some(&cached), None);
            assert_eq!(patched[id_key], "codex-1", "tool={tool}");
            assert_eq!(patched["session_secret"], "sec-codex-1", "tool={tool}");
        }

        // Exact session_id guard: mismatched target must NEVER receive cached secret.
        let bound = SessionIdentity {
            session_id: Some("codex-1".to_owned()),
            session_secret: Some("sec-codex-1".to_owned()),
            vendor: Some("codex".to_owned()),
            workspace: Some("/repo".to_owned()),
            ..SessionIdentity::default()
        };
        let mismatched = bound.apply_tool_credentials(
            "send",
            &json!({"from_session": "victim", "to_session": "peer", "body": "spoof"}),
            Some(&cached),
            None,
        );
        assert!(mismatched.get("session_secret").is_none());
        assert_eq!(mismatched["from_session"], "victim");

        // Omitted target on bound proxy injects both id_field and session_secret.
        let omitted =
            bound.apply_tool_credentials("query", &json!({"view": "sessions"}), None, None);
        assert_eq!(omitted["caller_session"], "codex-1");
        assert_eq!(omitted["session_secret"], "sec-codex-1");

        // Manual Debug impl redacts session_secret so no secret bytes appear in logs.
        let dbg = format!("{bound:?}");
        assert!(!dbg.contains("sec-codex-1"), "Debug leaked secret: {dbg}");
        assert!(dbg.contains("<redacted>"), "Debug missing redaction: {dbg}");
    }

    #[test]
    fn in_flight_tracking_prevents_duplicate_downstream_id_collisions() {
        let mut state = ProxyState::default();
        let k1 = state.track_in_flight(
            json!(42),
            100,
            "tools/call".to_owned(),
            Some("wait".to_owned()),
        );
        let k2 = state.track_in_flight(
            json!(42),
            101,
            "tools/call".to_owned(),
            Some("query".to_owned()),
        );
        assert_ne!(k1, k2);
        assert_eq!(
            state.lookup_in_flight_upstream_ids(&json!(42)),
            vec![100, 101]
        );

        let removed = state.remove_in_flight(&k1).unwrap();
        assert_eq!(removed.upstream_id, 100);
        assert_eq!(state.lookup_in_flight_upstream_ids(&json!(42)), vec![101]);
    }
}
