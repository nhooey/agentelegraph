//! Versioned stdio JSON-RPC 2.0 / NDJSON wire contract for out-of-process plugins.
//!
//! All DTOs in this module are pure, host-language-agnostic `serde` types matching
//! `docs/plugin-protocol.md`.

use std::fmt;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::core::{DeliveryState, DomainError, MessageId, SessionId};

/// JSON-RPC version string required on every envelope.
pub const JSONRPC_VERSION: &str = "2.0";

/// Current plugin wire protocol version.
pub const PROTOCOL_VERSION: u32 = 1;

/// Shared lifecycle method: open a plugin session and negotiate capabilities.
pub const METHOD_INITIALIZE: &str = "initialize";

/// Shared lifecycle method: verify plugin readiness.
pub const METHOD_HEALTH_CHECK: &str = "health_check";

/// Shared lifecycle method: request graceful flush and exit.
pub const METHOD_SHUTDOWN: &str = "shutdown";

/// Namespace prefix for storage capability methods (`storage/*`).
pub const DOMAIN_STORAGE: &str = "storage";

/// Namespace prefix for multiplexer capability methods (`multiplexer/*`).
pub const DOMAIN_MULTIPLEXER: &str = "multiplexer";

/// Standard JSON-RPC 2.0 error code: invalid JSON payload.
pub const ERR_PARSE_ERROR: i64 = -32700;

/// Standard JSON-RPC 2.0 error code: JSON is not a valid request object.
pub const ERR_INVALID_REQUEST: i64 = -32600;

/// Standard JSON-RPC 2.0 error code: method does not exist or is not supported.
pub const ERR_METHOD_NOT_FOUND: i64 = -32601;

/// Standard JSON-RPC 2.0 error code: invalid method parameters.
pub const ERR_INVALID_PARAMS: i64 = -32602;

/// Standard JSON-RPC 2.0 error code: internal JSON-RPC error.
pub const ERR_INTERNAL_ERROR: i64 = -32603;

/// Plugin error code: requested `protocol_version` is not supported.
pub const ERR_UNSUPPORTED_PROTOCOL_VERSION: i64 = -32000;

/// Plugin error code: plugin-specific `options` object failed validation during `initialize`.
pub const ERR_INVALID_OPTIONS: i64 = -32001;

/// Plugin error code: domain method was called before `initialize` succeeded.
pub const ERR_NOT_INITIALIZED: i64 = -32002;

/// Plugin error code: domain validation or state error (`error.data.kind == "domain"`).
pub const ERR_DOMAIN_ERROR: i64 = -32010;

/// Plugin error code: storage backend failure (`error.data.kind == "storage"`).
pub const ERR_STORAGE_ERROR: i64 = -32020;

/// Plugin error code: multiplexer backend failure (`error.data.kind == "multiplexer"`).
pub const ERR_MULTIPLEXER_ERROR: i64 = -32030;

/// Plugin error code: generic plugin runtime failure (`error.data.kind == "plugin"`).
pub const ERR_PLUGIN_ERROR: i64 = -32040;

/// Typed errors raised when encoding, decoding, or validating plugin wire frames.
#[derive(Debug, Error)]
pub enum ProtocolError {
    /// Envelope carried a `jsonrpc` version other than `"2.0"`.
    #[error("invalid jsonrpc version: expected \"{JSONRPC_VERSION}\", got \"{received}\"")]
    InvalidJsonRpcVersion { received: String },

    /// Request or notification carried an empty method name.
    #[error("json-rpc method name must not be empty")]
    EmptyMethod,

    /// Response violated JSON-RPC 2.0 exclusivity between `result` and `error`.
    #[error("malformed json-rpc response: {reason}")]
    MalformedResponse { reason: String },

    /// Handshake negotiated a protocol version incompatible with the caller.
    #[error("unsupported plugin protocol version: expected {expected}, got {received}")]
    ProtocolVersionMismatch { expected: u32, received: u32 },

    /// Input NDJSON line was empty or contained only whitespace.
    #[error("empty ndjson frame")]
    EmptyLine,

    /// JSON serialization or deserialization failed.
    #[error("json serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    /// Peer returned a JSON-RPC 2.0 error object.
    #[error("json-rpc error {0}")]
    Rpc(#[from] RpcError),
}

/// JSON-RPC 2.0 request identifier (unsigned integer or string).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestId {
    Number(u64),
    String(String),
}

impl From<u64> for RequestId {
    fn from(value: u64) -> Self {
        Self::Number(value)
    }
}

impl From<String> for RequestId {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

impl From<&str> for RequestId {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number(n) => write!(f, "{n}"),
            Self::String(s) => f.write_str(s),
        }
    }
}

/// JSON-RPC 2.0 request envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RpcRequest {
    pub jsonrpc: String,
    pub id: RequestId,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<serde_json::Value>,
}

impl RpcRequest {
    /// Constructs a v2.0 JSON-RPC request with optional raw JSON params.
    pub fn new(
        id: impl Into<RequestId>,
        method: impl Into<String>,
        params: Option<serde_json::Value>,
    ) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: id.into(),
            method: method.into(),
            params,
        }
    }

    /// Constructs a v2.0 JSON-RPC request by serializing typed `params`.
    pub fn from_params<T: Serialize>(
        id: impl Into<RequestId>,
        method: impl Into<String>,
        params: &T,
    ) -> Result<Self, ProtocolError> {
        let value = serde_json::to_value(params)?;
        Ok(Self::new(id, method, Some(value)))
    }

    /// Validates that the envelope carries `"jsonrpc": "2.0"` and a non-empty `method`.
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if self.jsonrpc != JSONRPC_VERSION {
            return Err(ProtocolError::InvalidJsonRpcVersion {
                received: self.jsonrpc.clone(),
            });
        }
        if self.method.trim().is_empty() {
            return Err(ProtocolError::EmptyMethod);
        }
        Ok(())
    }
}

/// JSON-RPC 2.0 notification envelope (no `id`, no response expected).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RpcNotification {
    pub jsonrpc: String,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<serde_json::Value>,
}

impl RpcNotification {
    /// Constructs a v2.0 JSON-RPC notification with optional raw JSON params.
    pub fn new(method: impl Into<String>, params: Option<serde_json::Value>) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            method: method.into(),
            params,
        }
    }

    /// Constructs a v2.0 JSON-RPC notification by serializing typed `params`.
    pub fn from_params<T: Serialize>(
        method: impl Into<String>,
        params: &T,
    ) -> Result<Self, ProtocolError> {
        let value = serde_json::to_value(params)?;
        Ok(Self::new(method, Some(value)))
    }

    /// Validates that the envelope carries `"jsonrpc": "2.0"` and a non-empty `method`.
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if self.jsonrpc != JSONRPC_VERSION {
            return Err(ProtocolError::InvalidJsonRpcVersion {
                received: self.jsonrpc.clone(),
            });
        }
        if self.method.trim().is_empty() {
            return Err(ProtocolError::EmptyMethod);
        }
        Ok(())
    }
}

/// Discriminator for structured plugin errors carried in `RpcError::data`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RpcErrorKind {
    Domain,
    Storage,
    Multiplexer,
    Plugin,
}

/// Canonical alias for the structured wire error discriminator (`"domain"`, `"storage"`,
/// `"multiplexer"`, or `"plugin"`).
pub type WireErrorKind = RpcErrorKind;

/// Wire-level representation of [`crate::core::DomainError`] preserving variant name and
/// structured payload fields across process and language boundaries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "variant")]
pub enum WireDomainError {
    InvalidSessionId {
        reason: String,
    },
    InvalidSessionSecret {
        reason: String,
    },
    InvalidMessageId {
        value: i64,
    },
    InvalidTimestamp {
        value: i64,
    },
    InvalidVendor {
        reason: String,
    },
    InvalidDeliveryState {
        value: String,
    },
    InvalidRegisterMode {
        value: String,
    },
    EmptyWorkspace,
    NixStoreWorkspace {
        workspace: String,
    },
    EmptyMessageBody,
    MissingRecipientTarget,
    AmbiguousRecipientTarget,
    MissingMaxRecipients,
    InvalidRecipientBounds {
        min_recipients: usize,
        max_recipients: usize,
    },
    RecipientCountGuardFailed {
        matched_count: usize,
        min_recipients: usize,
        max_recipients: usize,
        matched_sessions: Vec<String>,
    },
    UnknownTargetSession {
        target: String,
    },
    UnknownMessage {
        message_id: i64,
    },
    MessageNotRevocable {
        message_id: i64,
        state: String,
    },
    UnauthorizedSession {
        session_id: String,
    },
    SessionNotBound,
}

impl From<&DomainError> for WireDomainError {
    fn from(error: &DomainError) -> Self {
        match error {
            DomainError::InvalidSessionId { reason } => Self::InvalidSessionId {
                reason: reason.clone(),
            },
            DomainError::InvalidSessionSecret { reason } => Self::InvalidSessionSecret {
                reason: reason.clone(),
            },
            DomainError::InvalidMessageId { value } => Self::InvalidMessageId { value: *value },
            DomainError::InvalidTimestamp { value } => Self::InvalidTimestamp { value: *value },
            DomainError::InvalidVendor { reason } => Self::InvalidVendor {
                reason: reason.clone(),
            },
            DomainError::InvalidDeliveryState { value } => Self::InvalidDeliveryState {
                value: value.clone(),
            },
            DomainError::InvalidRegisterMode { value } => Self::InvalidRegisterMode {
                value: value.clone(),
            },
            DomainError::EmptyWorkspace => Self::EmptyWorkspace,
            DomainError::NixStoreWorkspace { workspace } => Self::NixStoreWorkspace {
                workspace: workspace.clone(),
            },
            DomainError::EmptyMessageBody => Self::EmptyMessageBody,
            DomainError::MissingRecipientTarget => Self::MissingRecipientTarget,
            DomainError::AmbiguousRecipientTarget => Self::AmbiguousRecipientTarget,
            DomainError::MissingMaxRecipients => Self::MissingMaxRecipients,
            DomainError::InvalidRecipientBounds {
                min_recipients,
                max_recipients,
            } => Self::InvalidRecipientBounds {
                min_recipients: *min_recipients,
                max_recipients: *max_recipients,
            },
            DomainError::RecipientCountGuardFailed {
                matched_count,
                min_recipients,
                max_recipients,
                matched_sessions,
            } => Self::RecipientCountGuardFailed {
                matched_count: *matched_count,
                min_recipients: *min_recipients,
                max_recipients: *max_recipients,
                matched_sessions: matched_sessions.clone(),
            },
            DomainError::UnknownTargetSession { target } => Self::UnknownTargetSession {
                target: target.as_str().to_owned(),
            },
            DomainError::UnknownMessage { message_id } => Self::UnknownMessage {
                message_id: message_id.as_i64(),
            },
            DomainError::MessageNotRevocable { message_id, state } => Self::MessageNotRevocable {
                message_id: message_id.as_i64(),
                state: state.as_str().to_owned(),
            },
            DomainError::UnauthorizedSession { session_id } => Self::UnauthorizedSession {
                session_id: session_id.as_str().to_owned(),
            },
            DomainError::SessionNotBound => Self::SessionNotBound,
        }
    }
}

impl From<DomainError> for WireDomainError {
    fn from(error: DomainError) -> Self {
        Self::from(&error)
    }
}

impl TryFrom<WireDomainError> for DomainError {
    type Error = DomainError;

    fn try_from(error: WireDomainError) -> Result<Self, Self::Error> {
        match error {
            WireDomainError::InvalidSessionId { reason } => Ok(Self::InvalidSessionId { reason }),
            WireDomainError::InvalidSessionSecret { reason } => {
                Ok(Self::InvalidSessionSecret { reason })
            }
            WireDomainError::InvalidMessageId { value } => Ok(Self::InvalidMessageId { value }),
            WireDomainError::InvalidTimestamp { value } => Ok(Self::InvalidTimestamp { value }),
            WireDomainError::InvalidVendor { reason } => Ok(Self::InvalidVendor { reason }),
            WireDomainError::InvalidDeliveryState { value } => {
                Ok(Self::InvalidDeliveryState { value })
            }
            WireDomainError::InvalidRegisterMode { value } => {
                Ok(Self::InvalidRegisterMode { value })
            }
            WireDomainError::EmptyWorkspace => Ok(Self::EmptyWorkspace),
            WireDomainError::NixStoreWorkspace { workspace } => {
                Ok(Self::NixStoreWorkspace { workspace })
            }
            WireDomainError::EmptyMessageBody => Ok(Self::EmptyMessageBody),
            WireDomainError::MissingRecipientTarget => Ok(Self::MissingRecipientTarget),
            WireDomainError::AmbiguousRecipientTarget => Ok(Self::AmbiguousRecipientTarget),
            WireDomainError::MissingMaxRecipients => Ok(Self::MissingMaxRecipients),
            WireDomainError::InvalidRecipientBounds {
                min_recipients,
                max_recipients,
            } => Ok(Self::InvalidRecipientBounds {
                min_recipients,
                max_recipients,
            }),
            WireDomainError::RecipientCountGuardFailed {
                matched_count,
                min_recipients,
                max_recipients,
                matched_sessions,
            } => Ok(Self::RecipientCountGuardFailed {
                matched_count,
                min_recipients,
                max_recipients,
                matched_sessions,
            }),
            WireDomainError::UnknownTargetSession { target } => Ok(Self::UnknownTargetSession {
                target: SessionId::parse(&target)?,
            }),
            WireDomainError::UnknownMessage { message_id } => Ok(Self::UnknownMessage {
                message_id: MessageId::new(message_id)?,
            }),
            WireDomainError::MessageNotRevocable { message_id, state } => {
                Ok(Self::MessageNotRevocable {
                    message_id: MessageId::new(message_id)?,
                    state: DeliveryState::parse(&state)?,
                })
            }
            WireDomainError::UnauthorizedSession { session_id } => Ok(Self::UnauthorizedSession {
                session_id: SessionId::parse(&session_id)?,
            }),
            WireDomainError::SessionNotBound => Ok(Self::SessionNotBound),
        }
    }
}

/// Structured payload for `storage`, `multiplexer`, and generic `plugin` wire errors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WirePluginError {
    pub retryable: bool,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

impl WirePluginError {
    /// Constructs a structured non-domain plugin error payload.
    pub fn new(retryable: bool, message: impl Into<String>) -> Self {
        Self {
            retryable,
            message: message.into(),
            code: None,
        }
    }

    /// Attaches an optional machine-readable error code label.
    pub fn with_code(mut self, code: impl Into<String>) -> Self {
        self.code = Some(code.into());
        self
    }
}

/// Typed structured `error.data` payload discriminated by `kind`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WireError {
    Domain {
        #[serde(flatten)]
        error: WireDomainError,
    },
    Storage(WirePluginError),
    Multiplexer(WirePluginError),
    Plugin(WirePluginError),
}

impl WireError {
    /// Builds a `kind: "domain"` wire error from a domain error value.
    pub fn domain(error: impl Into<WireDomainError>) -> Self {
        Self::Domain {
            error: error.into(),
        }
    }

    /// Builds a `kind: "storage"` wire error.
    pub fn storage(retryable: bool, message: impl Into<String>) -> Self {
        Self::Storage(WirePluginError::new(retryable, message))
    }

    /// Builds a `kind: "multiplexer"` wire error.
    pub fn multiplexer(retryable: bool, message: impl Into<String>) -> Self {
        Self::Multiplexer(WirePluginError::new(retryable, message))
    }

    /// Builds a `kind: "plugin"` wire error.
    pub fn plugin(retryable: bool, message: impl Into<String>) -> Self {
        Self::Plugin(WirePluginError::new(retryable, message))
    }

    /// Returns the error category discriminator.
    pub const fn kind(&self) -> WireErrorKind {
        match self {
            Self::Domain { .. } => WireErrorKind::Domain,
            Self::Storage(_) => WireErrorKind::Storage,
            Self::Multiplexer(_) => WireErrorKind::Multiplexer,
            Self::Plugin(_) => WireErrorKind::Plugin,
        }
    }

    /// Returns the canonical JSON-RPC 2.0 error code for this error category.
    pub const fn rpc_code(&self) -> i64 {
        match self {
            Self::Domain { .. } => ERR_DOMAIN_ERROR,
            Self::Storage(_) => ERR_STORAGE_ERROR,
            Self::Multiplexer(_) => ERR_MULTIPLEXER_ERROR,
            Self::Plugin(_) => ERR_PLUGIN_ERROR,
        }
    }

    /// Returns `true` when the error represents a transient failure safe to retry.
    pub const fn is_retryable(&self) -> bool {
        match self {
            Self::Domain { .. } => false,
            Self::Storage(err) | Self::Multiplexer(err) | Self::Plugin(err) => err.retryable,
        }
    }

    /// Encodes this typed wire error into a JSON-RPC 2.0 [`RpcError`].
    pub fn to_rpc_error(&self) -> Result<RpcError, ProtocolError> {
        let message = match self {
            Self::Domain { error } => DomainError::try_from(error.clone())
                .map_or_else(|err| err.to_string(), |err| err.to_string()),
            Self::Storage(err) | Self::Multiplexer(err) | Self::Plugin(err) => err.message.clone(),
        };
        let data = serde_json::to_value(self)?;
        Ok(RpcError::with_data(self.rpc_code(), message, data))
    }

    /// Attempts to decode a structured [`WireError`] from an [`RpcError`]'s `data` field.
    pub fn from_rpc_error(error: &RpcError) -> Result<Option<Self>, ProtocolError> {
        match &error.data {
            Some(value) => Ok(Some(serde_json::from_value(value.clone())?)),
            None => Ok(None),
        }
    }
}

impl From<DomainError> for WireError {
    fn from(error: DomainError) -> Self {
        Self::domain(error)
    }
}

impl From<&DomainError> for WireError {
    fn from(error: &DomainError) -> Self {
        Self::domain(error)
    }
}

/// Structured payload carried in `RpcError::data` for typed error classification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RpcErrorData {
    pub kind: RpcErrorKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retryable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Map<String, serde_json::Value>>,
}

impl RpcErrorData {
    /// Creates structured error metadata for the given [`RpcErrorKind`].
    pub fn new(kind: RpcErrorKind) -> Self {
        Self {
            kind,
            code: None,
            retryable: None,
            details: None,
        }
    }

    /// Attaches a machine-readable error code label.
    pub fn with_code(mut self, code: impl Into<String>) -> Self {
        self.code = Some(code.into());
        self
    }

    /// Marks whether the caller may retry the failed operation.
    pub fn with_retryable(mut self, retryable: bool) -> Self {
        self.retryable = Some(retryable);
        self
    }

    /// Attaches an opaque map of structured error fields.
    pub fn with_details(mut self, details: serde_json::Map<String, serde_json::Value>) -> Self {
        self.details = Some(details);
        self
    }
}

/// JSON-RPC 2.0 error object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)]
#[error("code {code}: {message}")]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

impl RpcError {
    /// Creates a JSON-RPC error without extra `data`.
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    /// Creates a JSON-RPC error with arbitrary JSON `data`.
    pub fn with_data(code: i64, message: impl Into<String>, data: serde_json::Value) -> Self {
        Self {
            code,
            message: message.into(),
            data: Some(data),
        }
    }

    /// Creates a JSON-RPC error carrying a typed [`RpcErrorData`] payload.
    pub fn from_structured(
        code: i64,
        message: impl Into<String>,
        data: &RpcErrorData,
    ) -> Result<Self, ProtocolError> {
        let value = serde_json::to_value(data)?;
        Ok(Self::with_data(code, message, value))
    }

    /// Attempts to decode `self.data` as structured [`RpcErrorData`].
    pub fn structured_data(&self) -> Result<Option<RpcErrorData>, ProtocolError> {
        match &self.data {
            Some(value) => Ok(Some(serde_json::from_value(value.clone())?)),
            None => Ok(None),
        }
    }

    /// Creates a JSON-RPC error from a typed [`WireError`].
    pub fn from_wire_error(error: &WireError) -> Result<Self, ProtocolError> {
        error.to_rpc_error()
    }

    /// Attempts to decode `self.data` as a typed [`WireError`].
    pub fn wire_error(&self) -> Result<Option<WireError>, ProtocolError> {
        WireError::from_rpc_error(self)
    }

    /// Builds a `-32700` parse error.
    pub fn parse_error(message: impl Into<String>) -> Self {
        Self::new(ERR_PARSE_ERROR, message)
    }

    /// Builds a `-32600` invalid request error.
    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(ERR_INVALID_REQUEST, message)
    }

    /// Builds a `-32601` method not found error.
    pub fn method_not_found(method: &str) -> Self {
        Self::new(ERR_METHOD_NOT_FOUND, format!("method not found: {method}"))
    }

    /// Builds a `-32602` invalid params error.
    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(ERR_INVALID_PARAMS, message)
    }

    /// Builds a `-32603` internal error.
    pub fn internal_error(message: impl Into<String>) -> Self {
        Self::new(ERR_INTERNAL_ERROR, message)
    }

    /// Builds a `-32000` unsupported protocol version error.
    pub fn unsupported_protocol_version(expected: u32, received: u32) -> Self {
        Self::new(
            ERR_UNSUPPORTED_PROTOCOL_VERSION,
            format!("unsupported protocol version: expected {expected}, got {received}"),
        )
    }
}

/// JSON-RPC 2.0 response envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RpcResponse {
    pub jsonrpc: String,
    pub id: Option<RequestId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl RpcResponse {
    /// Constructs a successful v2.0 JSON-RPC response with raw JSON `result`.
    pub fn ok(id: impl Into<RequestId>, result: serde_json::Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: Some(id.into()),
            result: Some(result),
            error: None,
        }
    }

    /// Constructs a successful v2.0 JSON-RPC response by serializing typed `result`.
    pub fn ok_typed<T: Serialize>(
        id: impl Into<RequestId>,
        result: &T,
    ) -> Result<Self, ProtocolError> {
        let value = serde_json::to_value(result)?;
        Ok(Self::ok(id, value))
    }

    /// Constructs an error v2.0 JSON-RPC response.
    pub fn err(id: Option<RequestId>, error: RpcError) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id,
            result: None,
            error: Some(error),
        }
    }

    /// Validates that the envelope carries `"jsonrpc": "2.0"` and exactly one of `result` or `error`.
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if self.jsonrpc != JSONRPC_VERSION {
            return Err(ProtocolError::InvalidJsonRpcVersion {
                received: self.jsonrpc.clone(),
            });
        }
        match (&self.result, &self.error) {
            (Some(_), Some(_)) => Err(ProtocolError::MalformedResponse {
                reason: "response contains both result and error".to_owned(),
            }),
            (None, None) => Err(ProtocolError::MalformedResponse {
                reason: "response contains neither result nor error".to_owned(),
            }),
            (Some(_), None) | (None, Some(_)) => Ok(()),
        }
    }

    /// Validates the response and extracts a typed `result` or returns [`ProtocolError::Rpc`].
    pub fn into_result<T: DeserializeOwned>(self) -> Result<T, ProtocolError> {
        self.validate()?;
        if let Some(error) = self.error {
            return Err(ProtocolError::Rpc(error));
        }
        match self.result {
            Some(value) => Ok(serde_json::from_value(value)?),
            None => Err(ProtocolError::MalformedResponse {
                reason: "response missing result".to_owned(),
            }),
        }
    }
}

/// Execution lifecycle mode selected by the host during `initialize`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExecutionMode {
    LongLived,
    OneShot,
}

/// Parameters for the mandatory `initialize` handshake request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitializeParams {
    pub protocol_version: u32,
    pub host_version: String,
    pub mode: ExecutionMode,
    #[serde(default)]
    pub options: serde_json::Map<String, serde_json::Value>,
}

impl InitializeParams {
    /// Constructs v1 `initialize` parameters with the given host version, mode, and opaque options.
    pub fn new(
        host_version: impl Into<String>,
        mode: ExecutionMode,
        options: serde_json::Map<String, serde_json::Value>,
    ) -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            host_version: host_version.into(),
            mode,
            options,
        }
    }
}

/// Optional capability flags advertised by a `storage/*` plugin.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageCapabilities {
    #[serde(default)]
    pub revoke_message: bool,
}

/// Optional capability flags advertised by a `multiplexer/*` plugin.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MultiplexerCapabilities {
    #[serde(default)]
    pub detect: bool,
    #[serde(default)]
    pub set_title: bool,
    #[serde(default)]
    pub notify: bool,
    #[serde(default)]
    pub status_badge: bool,
}

/// Typed capability map declared by a plugin in its `initialize` response.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<StorageCapabilities>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multiplexer: Option<MultiplexerCapabilities>,
}

impl PluginCapabilities {
    /// Returns `true` if the plugin advertises the `storage` capability domain.
    pub fn supports_storage(&self) -> bool {
        self.storage.is_some()
    }

    /// Returns `true` if the plugin advertises the `multiplexer` capability domain.
    pub fn supports_multiplexer(&self) -> bool {
        self.multiplexer.is_some()
    }

    /// Returns `true` if no capability domains are advertised.
    pub fn is_empty(&self) -> bool {
        self.storage.is_none() && self.multiplexer.is_none()
    }
}

/// Result payload returned by a plugin in response to `initialize`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitializeResult {
    pub protocol_version: u32,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub capabilities: PluginCapabilities,
}

impl InitializeResult {
    /// Validates that the plugin negotiated the expected protocol version.
    pub fn validate_protocol_version(&self, expected: u32) -> Result<(), ProtocolError> {
        negotiate_protocol_version(expected, self.protocol_version).map(|_| ())
    }
}

/// Validates that the negotiated protocol version matches the expected version.
pub fn negotiate_protocol_version(expected: u32, received: u32) -> Result<u32, ProtocolError> {
    if received == expected {
        Ok(received)
    } else {
        Err(ProtocolError::ProtocolVersionMismatch { expected, received })
    }
}

/// Parameters for the shared `health_check` lifecycle request.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthCheckParams {}

/// Readiness status reported by `health_check`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthStatus {
    Ok,
    Degraded,
}

/// Result payload returned by `health_check`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthCheckResult {
    pub status: HealthStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl HealthCheckResult {
    /// Builds a healthy `health_check` response.
    pub fn ok() -> Self {
        Self {
            status: HealthStatus::Ok,
            message: None,
        }
    }

    /// Builds a degraded `health_check` response with a diagnostic message.
    pub fn degraded(message: impl Into<String>) -> Self {
        Self {
            status: HealthStatus::Degraded,
            message: Some(message.into()),
        }
    }

    /// Returns `true` when `status` is [`HealthStatus::Ok`].
    pub fn is_ok(&self) -> bool {
        self.status == HealthStatus::Ok
    }
}

/// Parameters for the shared `shutdown` lifecycle request.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShutdownParams {}

fn default_true() -> bool {
    true
}

/// Result payload returned by `shutdown`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShutdownResult {
    #[serde(default = "default_true")]
    pub ok: bool,
}

impl Default for ShutdownResult {
    fn default() -> Self {
        Self { ok: true }
    }
}

/// Extracts the capability domain namespace prefix from a method name (for example,
/// `"storage/register"` returns `Some("storage")`, while `"initialize"` returns `None`).
pub fn method_domain(method: &str) -> Option<&str> {
    let (domain, operation) = method.split_once('/')?;
    if domain.is_empty() || operation.is_empty() {
        None
    } else {
        Some(domain)
    }
}

/// Encodes a JSON-RPC message as a single newline-terminated NDJSON line.
pub fn encode_ndjson_line<T: Serialize>(value: &T) -> Result<String, ProtocolError> {
    let mut line = serde_json::to_string(value)?;
    line.push('\n');
    Ok(line)
}

/// Decodes a single NDJSON line (stripping trailing `\r\n` or `\n`) into a typed JSON-RPC message.
pub fn decode_ndjson_line<T: DeserializeOwned>(line: &str) -> Result<T, ProtocolError> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if trimmed.trim().is_empty() {
        return Err(ProtocolError::EmptyLine);
    }
    Ok(serde_json::from_str(trimmed)?)
}

#[cfg(test)]
mod tests {
    use serde_json::{Map, Value, json};

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn initialize_request_golden_round_trip() -> TestResult {
        let mut options = Map::new();
        options.insert(
            "db_path".to_owned(),
            Value::String("~/.local/share/agentelegraph/datalevin".to_owned()),
        );
        options.insert("sync_workspace".to_owned(), Value::Bool(false));

        let params = InitializeParams::new("0.1.0", ExecutionMode::LongLived, options);
        let req = RpcRequest::from_params(1_u64, METHOD_INITIALIZE, &params)?;
        req.validate()?;

        let encoded = encode_ndjson_line(&req)?;
        assert!(encoded.ends_with('\n'));
        assert_eq!(encoded.matches('\n').count(), 1);

        let golden = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocol_version": 1,
                "host_version": "0.1.0",
                "mode": "long-lived",
                "options": {
                    "db_path": "~/.local/share/agentelegraph/datalevin",
                    "sync_workspace": false
                }
            }
        });
        assert_eq!(serde_json::from_str::<Value>(&encoded)?, golden);

        let decoded: RpcRequest = decode_ndjson_line(&encoded)?;
        assert_eq!(decoded, req);

        let decoded_params: InitializeParams =
            serde_json::from_value(decoded.params.ok_or("missing params")?)?;
        assert_eq!(decoded_params, params);
        Ok(())
    }

    #[test]
    fn initialize_one_shot_and_default_empty_options() -> TestResult {
        let raw = r#"{"protocol_version":1,"host_version":"0.1.0","mode":"one-shot"}"#;
        let params: InitializeParams = serde_json::from_str(raw)?;
        assert_eq!(params.protocol_version, PROTOCOL_VERSION);
        assert_eq!(params.mode, ExecutionMode::OneShot);
        assert!(params.options.is_empty());

        let value = serde_json::to_value(&params)?;
        assert_eq!(value["mode"], "one-shot");
        assert_eq!(value["options"], json!({}));
        Ok(())
    }

    #[test]
    fn capabilities_deserialize_single_and_multi_domain() -> TestResult {
        let storage_only: InitializeResult = serde_json::from_value(json!({
            "protocol_version": 1,
            "name": "datalevin-storage",
            "version": "0.2.0",
            "capabilities": {
                "storage": {
                    "revoke_message": true
                }
            }
        }))?;
        assert!(storage_only.capabilities.supports_storage());
        assert!(!storage_only.capabilities.supports_multiplexer());
        assert!(!storage_only.capabilities.is_empty());
        assert_eq!(
            storage_only.capabilities.storage,
            Some(StorageCapabilities {
                revoke_message: true
            })
        );
        // Omitted multiplexer domain must not appear on the wire.
        let storage_json = serde_json::to_value(&storage_only)?;
        assert!(storage_json["capabilities"].get("multiplexer").is_none());

        let mux_only: InitializeResult = serde_json::from_value(json!({
            "protocol_version": 1,
            "name": "cmux-plugin",
            "version": "0.1.0",
            "capabilities": {
                "multiplexer": {
                    "detect": true,
                    "set_title": true,
                    "notify": false,
                    "status_badge": false
                }
            }
        }))?;
        assert!(!mux_only.capabilities.supports_storage());
        assert!(mux_only.capabilities.supports_multiplexer());
        assert_eq!(
            mux_only.capabilities.multiplexer,
            Some(MultiplexerCapabilities {
                detect: true,
                set_title: true,
                notify: false,
                status_badge: false,
            })
        );

        let multi_domain: InitializeResult = serde_json::from_value(json!({
            "protocol_version": 1,
            "name": "all-in-one-plugin",
            "version": "1.0.0",
            "capabilities": {
                "storage": {
                    "revoke_message": true,
                    "future_storage_flag": true
                },
                "multiplexer": {
                    "detect": true,
                    "set_title": true,
                    "notify": true,
                    "status_badge": true,
                    "future_mux_flag": "ignored"
                }
            }
        }))?;
        assert!(multi_domain.capabilities.supports_storage());
        assert!(multi_domain.capabilities.supports_multiplexer());
        multi_domain.validate_protocol_version(PROTOCOL_VERSION)?;

        let empty_caps: InitializeResult = serde_json::from_value(json!({
            "protocol_version": 1,
            "name": "minimal-plugin",
            "version": "0.0.1"
        }))?;
        assert!(empty_caps.capabilities.is_empty());
        Ok(())
    }

    #[test]
    fn protocol_version_negotiation_and_mismatch() -> TestResult {
        assert_eq!(negotiate_protocol_version(1, 1)?, 1);

        let mismatch = negotiate_protocol_version(1, 2);
        assert!(matches!(
            mismatch,
            Err(ProtocolError::ProtocolVersionMismatch {
                expected: 1,
                received: 2,
            })
        ));

        let result = InitializeResult {
            protocol_version: 99,
            name: "future-plugin".to_owned(),
            version: "9.0.0".to_owned(),
            capabilities: PluginCapabilities::default(),
        };
        assert!(matches!(
            result.validate_protocol_version(PROTOCOL_VERSION),
            Err(ProtocolError::ProtocolVersionMismatch {
                expected: 1,
                received: 99,
            })
        ));

        let err = RpcError::unsupported_protocol_version(1, 2);
        assert_eq!(err.code, ERR_UNSUPPORTED_PROTOCOL_VERSION);
        assert!(err.message.contains("expected 1, got 2"));
        Ok(())
    }

    #[test]
    fn health_check_and_shutdown_round_trip() -> TestResult {
        let hc_req = RpcRequest::from_params("hc-1", METHOD_HEALTH_CHECK, &HealthCheckParams {})?;
        let hc_line = encode_ndjson_line(&hc_req)?;
        let hc_decoded: RpcRequest = decode_ndjson_line(&hc_line)?;
        assert_eq!(hc_decoded.id, RequestId::String("hc-1".to_owned()));
        assert_eq!(hc_decoded.method, METHOD_HEALTH_CHECK);

        let hc_ok_resp = RpcResponse::ok_typed("hc-1", &HealthCheckResult::ok())?;
        let hc_ok_json = serde_json::to_value(&hc_ok_resp)?;
        assert_eq!(
            hc_ok_json,
            json!({
                "jsonrpc": "2.0",
                "id": "hc-1",
                "result": { "status": "ok" }
            })
        );
        let hc_ok: HealthCheckResult = hc_ok_resp.into_result()?;
        assert!(hc_ok.is_ok());
        assert_eq!(hc_ok.message, None);

        let hc_deg_resp =
            RpcResponse::ok_typed(2_u64, &HealthCheckResult::degraded("lmdb lock contention"))?;
        let hc_deg: HealthCheckResult = hc_deg_resp.into_result()?;
        assert!(!hc_deg.is_ok());
        assert_eq!(hc_deg.message.as_deref(), Some("lmdb lock contention"));

        let sd_req = RpcRequest::from_params(3_u64, METHOD_SHUTDOWN, &ShutdownParams {})?;
        sd_req.validate()?;
        let sd_resp = RpcResponse::ok_typed(3_u64, &ShutdownResult::default())?;
        let sd_res: ShutdownResult = sd_resp.into_result()?;
        assert!(sd_res.ok);

        // Empty shutdown result object defaults `ok` to `true`.
        let sd_empty: ShutdownResult = serde_json::from_str("{}")?;
        assert!(sd_empty.ok);
        Ok(())
    }

    #[test]
    fn structured_error_codes_and_data_round_trip() -> TestResult {
        let mut details = Map::new();
        details.insert(
            "target".to_owned(),
            Value::String("missing-peer".to_owned()),
        );
        let data = RpcErrorData::new(RpcErrorKind::Domain)
            .with_code("UnknownTargetSession")
            .with_retryable(false)
            .with_details(details);

        let rpc_err = RpcError::from_structured(
            ERR_DOMAIN_ERROR,
            "unknown target session: missing-peer",
            &data,
        )?;
        let resp = RpcResponse::err(Some(RequestId::Number(7)), rpc_err.clone());
        let line = encode_ndjson_line(&resp)?;
        let decoded: RpcResponse = decode_ndjson_line(&line)?;
        assert_eq!(decoded, resp);

        let extracted = decoded.into_result::<Value>();
        match extracted {
            Err(ProtocolError::Rpc(err)) => {
                assert_eq!(err.code, ERR_DOMAIN_ERROR);
                assert_eq!(err.structured_data()?, Some(data));
            }
            other => return Err(format!("expected ProtocolError::Rpc, got {other:?}").into()),
        }

        // Standard JSON-RPC 2.0 error constructors.
        assert_eq!(RpcError::parse_error("bad json").code, ERR_PARSE_ERROR);
        assert_eq!(
            RpcError::invalid_request("missing method").code,
            ERR_INVALID_REQUEST
        );
        assert_eq!(
            RpcError::method_not_found("storage/unknown").code,
            ERR_METHOD_NOT_FOUND
        );
        assert_eq!(
            RpcError::invalid_params("expected object").code,
            ERR_INVALID_PARAMS
        );
        assert_eq!(
            RpcError::internal_error("unexpected").code,
            ERR_INTERNAL_ERROR
        );
        Ok(())
    }

    #[test]
    fn envelope_validation_rejects_malformed_frames() {
        let bad_req = RpcRequest {
            jsonrpc: "1.0".to_owned(),
            id: RequestId::Number(1),
            method: METHOD_INITIALIZE.to_owned(),
            params: None,
        };
        assert!(matches!(
            bad_req.validate(),
            Err(ProtocolError::InvalidJsonRpcVersion { .. })
        ));

        let empty_method = RpcRequest::new(1_u64, "   ", None);
        assert!(matches!(
            empty_method.validate(),
            Err(ProtocolError::EmptyMethod)
        ));

        let both_fields = RpcResponse {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: Some(RequestId::Number(1)),
            result: Some(json!({})),
            error: Some(RpcError::internal_error("boom")),
        };
        assert!(matches!(
            both_fields.validate(),
            Err(ProtocolError::MalformedResponse { .. })
        ));

        let neither_field = RpcResponse {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: Some(RequestId::Number(1)),
            result: None,
            error: None,
        };
        assert!(matches!(
            neither_field.validate(),
            Err(ProtocolError::MalformedResponse { .. })
        ));

        assert!(matches!(
            decode_ndjson_line::<RpcRequest>("   \r\n"),
            Err(ProtocolError::EmptyLine)
        ));
    }

    #[test]
    fn notification_and_domain_namespace_helpers() -> TestResult {
        let notif = RpcNotification::from_params("plugin/log", &json!({"level": "info"}))?;
        notif.validate()?;
        let line = encode_ndjson_line(&notif)?;
        let decoded: RpcNotification = decode_ndjson_line(&line)?;
        assert_eq!(decoded, notif);

        assert_eq!(method_domain("storage/register"), Some(DOMAIN_STORAGE));
        assert_eq!(
            method_domain("multiplexer/detect"),
            Some(DOMAIN_MULTIPLEXER)
        );
        assert_eq!(method_domain(METHOD_INITIALIZE), None);
        assert_eq!(method_domain("/invalid"), None);
        assert_eq!(method_domain("storage/"), None);
        Ok(())
    }

    #[test]
    fn wire_domain_error_bijection_covers_all_variants() -> TestResult {
        let peer_a = SessionId::parse("peer-a")?;
        let peer_b = SessionId::parse("peer-b")?;
        let msg_id = MessageId::new(42)?;

        let all_variants = vec![
            DomainError::InvalidSessionId {
                reason: "empty".to_owned(),
            },
            DomainError::InvalidSessionSecret {
                reason: "control char".to_owned(),
            },
            DomainError::InvalidMessageId { value: -5 },
            DomainError::InvalidTimestamp { value: -1 },
            DomainError::InvalidVendor {
                reason: "blank".to_owned(),
            },
            DomainError::InvalidDeliveryState {
                value: "bogus".to_owned(),
            },
            DomainError::InvalidRegisterMode {
                value: "bogus".to_owned(),
            },
            DomainError::EmptyWorkspace,
            DomainError::NixStoreWorkspace {
                workspace: "/nix/store/abc-repo".to_owned(),
            },
            DomainError::EmptyMessageBody,
            DomainError::MissingRecipientTarget,
            DomainError::AmbiguousRecipientTarget,
            DomainError::MissingMaxRecipients,
            DomainError::InvalidRecipientBounds {
                min_recipients: 5,
                max_recipients: 2,
            },
            DomainError::RecipientCountGuardFailed {
                matched_count: 3,
                min_recipients: 1,
                max_recipients: 2,
                matched_sessions: vec!["s1".to_owned(), "s2".to_owned(), "s3".to_owned()],
            },
            DomainError::UnknownTargetSession { target: peer_a },
            DomainError::UnknownMessage { message_id: msg_id },
            DomainError::MessageNotRevocable {
                message_id: msg_id,
                state: DeliveryState::Delivered,
            },
            DomainError::UnauthorizedSession { session_id: peer_b },
            DomainError::SessionNotBound,
        ];

        for original in all_variants {
            let wire = WireError::from(&original);
            assert_eq!(wire.kind(), WireErrorKind::Domain);
            assert_eq!(wire.rpc_code(), ERR_DOMAIN_ERROR);
            assert!(!wire.is_retryable());

            let rpc_err = RpcError::from_wire_error(&wire)?;
            assert_eq!(rpc_err.code, ERR_DOMAIN_ERROR);

            let resp = RpcResponse::err(Some(RequestId::Number(1)), rpc_err);
            let line = encode_ndjson_line(&resp)?;
            let decoded_resp: RpcResponse = decode_ndjson_line(&line)?;
            let decoded_rpc = decoded_resp.error.ok_or("missing error")?;
            let decoded_wire = decoded_rpc.wire_error()?.ok_or("missing wire error")?;
            assert_eq!(decoded_wire, wire);

            match decoded_wire {
                WireError::Domain { error } => {
                    let round_tripped = DomainError::try_from(error)?;
                    assert_eq!(round_tripped, original);
                }
                WireError::Storage(_) | WireError::Multiplexer(_) | WireError::Plugin(_) => {
                    return Err("expected WireError::Domain".into());
                }
            }
        }
        Ok(())
    }

    #[test]
    fn wire_plugin_error_categories_round_trip() -> TestResult {
        let cases = vec![
            (
                WireError::storage(true, "database is locked"),
                WireErrorKind::Storage,
                ERR_STORAGE_ERROR,
                true,
            ),
            (
                WireError::multiplexer(false, "cmux binary not found"),
                WireErrorKind::Multiplexer,
                ERR_MULTIPLEXER_ERROR,
                false,
            ),
            (
                WireError::Plugin(
                    WirePluginError::new(false, "invalid option: sync_workspace")
                        .with_code("INVALID_OPTIONS"),
                ),
                WireErrorKind::Plugin,
                ERR_PLUGIN_ERROR,
                false,
            ),
        ];

        for (wire, expected_kind, expected_code, expected_retryable) in cases {
            assert_eq!(wire.kind(), expected_kind);
            assert_eq!(wire.rpc_code(), expected_code);
            assert_eq!(wire.is_retryable(), expected_retryable);

            let rpc_err = wire.to_rpc_error()?;
            assert_eq!(rpc_err.code, expected_code);
            let decoded = rpc_err.wire_error()?.ok_or("missing wire error")?;
            assert_eq!(decoded, wire);
        }

        // Unstructured standard JSON-RPC errors return Ok(None).
        assert_eq!(RpcError::method_not_found("unknown").wire_error()?, None);
        Ok(())
    }
}
