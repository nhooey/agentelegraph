//! General out-of-process plugin layer (protocol and runtime).

pub mod protocol;

pub use protocol::{
    DOMAIN_MULTIPLEXER, DOMAIN_STORAGE, ERR_DOMAIN_ERROR, ERR_INTERNAL_ERROR, ERR_INVALID_OPTIONS,
    ERR_INVALID_PARAMS, ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND, ERR_MULTIPLEXER_ERROR,
    ERR_NOT_INITIALIZED, ERR_PARSE_ERROR, ERR_PLUGIN_ERROR, ERR_STORAGE_ERROR,
    ERR_UNSUPPORTED_PROTOCOL_VERSION, ExecutionMode, HealthCheckParams, HealthCheckResult,
    HealthStatus, InitializeParams, InitializeResult, JSONRPC_VERSION, METHOD_HEALTH_CHECK,
    METHOD_INITIALIZE, METHOD_SHUTDOWN, MultiplexerCapabilities, PROTOCOL_VERSION,
    PluginCapabilities, ProtocolError, RequestId, RpcError, RpcErrorData, RpcErrorKind,
    RpcNotification, RpcRequest, RpcResponse, ShutdownParams, ShutdownResult, StorageCapabilities,
    decode_ndjson_line, encode_ndjson_line, method_domain, negotiate_protocol_version,
};
