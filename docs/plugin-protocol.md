# Agentelegraph plugin wire protocol (v1)

This document specifies the versioned, host-language-agnostic wire protocol used by `agentelegraph` to communicate with out-of-process plugins over standard I/O.

## Transport and framing

All out-of-process plugins communicate with the host over **newline-delimited JSON-RPC 2.0 (NDJSON)** on `stdin` and `stdout`:

- Each JSON-RPC 2.0 message (request, response, or notification) is serialized as a single compact UTF-8 JSON object terminated by `\n` (`0x0A`).
- Messages MUST NOT contain unescaped literal newline characters.
- `stdout` is reserved exclusively for valid NDJSON JSON-RPC 2.0 frames.
- `stderr` is reserved exclusively for human-readable or structured plugin diagnostics and MUST NOT be parsed as protocol frames.

### Transport rationale

`agentelegraph` uses out-of-process stdio subprocesses rather than in-process dynamic libraries (`dlopen` / Rust `cdylib`) or WebAssembly (`Wasm` / Extism):

- **Memory safety and ABI stability:** `agentelegraph` enforces `#![forbid(unsafe_code)]` and avoids coupling plugins to a specific Rust compiler ABI.
- **Multi-language portability:** plugins can be implemented in Rust, Clojure, Babashka, TypeScript, Go, or POSIX `sh`, and external plugins survive any host rewrite between Rust, Clojure, and Babashka without modification.
- **Local resource access:** plugins retain direct access to local CLIs (`cmux`, `tmux`), Unix domain sockets, and embedded database files (such as LMDB, Datalevin, or Datahike) without custom sandbox escape hatches.
- **Process isolation:** plugin crashes are isolated from the host process and pipe lifetimes bind child processes naturally to their parent.

## Wire conventions

The v1 wire schema is strictly host-language-agnostic and avoids Rust-specific serialization idioms:

- JSON objects use `snake_case` field names.
- Enumerated labels use plain strings (for example, `ClientVendor` labels such as `"claude-code"` or `"antigravity"` and `mode` values `"long-lived"` or `"one-shot"`).
- Timestamps (`TimestampMs`) are integer Unix epoch milliseconds.
- Free-form metadata maps use JSON objects with string keys and string values.
- Opaque plugin configuration (`options`) is passed verbatim as a JSON object without host-side schema validation.

## JSON-RPC 2.0 envelope

Every request carries `"jsonrpc": "2.0"`, a unique `id` (unsigned integer or string), a `method` string, and an optional `params` object:

```json
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocol_version":1,"host_version":"0.1.0","mode":"long-lived","options":{}}}
```

Every response echoes `"jsonrpc": "2.0"` and the request `id`, and contains **either** `result` **or** `error` (never both):

```json
{"jsonrpc":"2.0","id":1,"result":{"protocol_version":1,"name":"example-plugin","version":"0.1.0","capabilities":{}}}
```

```json
{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"unsupported protocol version: expected 1, got 2"}}
```

## Execution modes

The same NDJSON wire protocol serves two execution lifecycles, selected by the host in `initialize.params.mode`:

- **`long-lived`:** the host spawns a supervised child process, runs `initialize`, issues any number of domain RPCs and `health_check` calls over the same stdio pipes, and sends `shutdown` before closing `stdin`.
- **`one-shot`:** the host spawns a short-lived process for CLI or hook paths, sends `initialize` followed by the target domain RPC(s), closes `stdin`, reads the response(s), and expects the plugin to exit cleanly without requiring `shutdown`.

## Shared lifecycle methods

Every plugin MUST implement the shared lifecycle methods below.
Domain-specific methods are namespaced by capability domain (`storage/*`, `multiplexer/*`) so a single plugin executable can advertise multiple capability domains without method-name collisions.

### `initialize`

Opens every plugin session.
The host sends `initialize` as the first request before invoking any domain method.

**Request `params`:**

| Field | Type | Required | Description |
| --- | --- | --- | --- |
| `protocol_version` | integer | yes | Wire protocol version requested by the host (`1` for v1). |
| `host_version` | string | yes | Version string of the `agentelegraph` host. |
| `mode` | `"long-lived"` \| `"one-shot"` | yes | Execution lifecycle mode for this process invocation. |
| `options` | JSON object | no (default `{}`) | Opaque plugin configuration forwarded verbatim from the host's YAML configuration so plugins never require per-setting CLI flags. |

**Response `result`:**

| Field | Type | Required | Description |
| --- | --- | --- | --- |
| `protocol_version` | integer | yes | Wire protocol version accepted by the plugin (`1` for v1). |
| `name` | string | yes | Plugin identifier. |
| `version` | string | yes | Plugin version string. |
| `capabilities` | object | no (default `{}`) | Typed capability map declaring supported domains and optional operations. |

If the plugin does not support the requested `protocol_version`, it MUST respond with error code `-32000` (`ERR_UNSUPPORTED_PROTOCOL_VERSION`).
If the host receives a `protocol_version` that does not match its expected version (`1`), it MUST reject the handshake and treat the session as incompatible.

**Example:**

```json
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocol_version":1,"host_version":"0.1.0","mode":"one-shot","options":{"sync_workspace":false}}}
{"jsonrpc":"2.0","id":1,"result":{"protocol_version":1,"name":"cmux-plugin","version":"0.1.0","capabilities":{"multiplexer":{"detect":true,"set_title":true,"notify":false,"status_badge":false}}}}
```

### `health_check`

Verifies plugin readiness for long-lived supervision and conformance checks.

**Request `params`:** `{}` (or omitted).

**Response `result`:**

| Field | Type | Required | Description |
| --- | --- | --- | --- |
| `status` | `"ok"` \| `"degraded"` | yes | Readiness status of the plugin. |
| `message` | string | no | Optional diagnostic detail, typically set when `status` is `"degraded"`. |

**Example:**

```json
{"jsonrpc":"2.0","id":2,"method":"health_check","params":{}}
{"jsonrpc":"2.0","id":2,"result":{"status":"ok"}}
```

### `shutdown`

Signals graceful flush and exit before `stdin` closes.
Long-lived plugins MUST implement `shutdown` by flushing state, responding with `{ "ok": true }`, and exiting cleanly when `stdin` closes.
One-shot plugins MAY treat `shutdown` as a no-op returning `{ "ok": true }`.

**Request `params`:** `{}` (or omitted).

**Response `result`:**

| Field | Type | Required | Description |
| --- | --- | --- | --- |
| `ok` | boolean | no (default `true`) | Confirms graceful shutdown acknowledgement. |

**Example:**

```json
{"jsonrpc":"2.0","id":3,"method":"shutdown","params":{}}
{"jsonrpc":"2.0","id":3,"result":{"ok":true}}
```

## Capabilities map

The `capabilities` object in `InitializeResult` contains optional domain sections.
Unknown fields within capability sections MUST be ignored by hosts to allow forward-compatible optional flags without bumping `protocol_version`.

### `capabilities.storage`

Present when the plugin implements the `storage/*` capability domain:

| Field | Type | Default | Description |
| --- | --- | --- | --- |
| `revoke_message` | boolean | `false` | Advertises support for `storage/revoke_message`. |

### `capabilities.multiplexer`

Present when the plugin implements the `multiplexer/*` capability domain:

| Field | Type | Default | Description |
| --- | --- | --- | --- |
| `detect` | boolean | `false` | Advertises support for `multiplexer/detect`. |
| `set_title` | boolean | `false` | Advertises support for `multiplexer/set_title`. |
| `notify` | boolean | `false` | Advertises support for `multiplexer/notify`. |
| `status_badge` | boolean | `false` | Advertises support for `multiplexer/status_badge`. |

A single plugin executable MAY advertise both `storage` and `multiplexer` sections simultaneously.

## Error codes and structured `error.data`

Standard JSON-RPC 2.0 error codes and `agentelegraph` plugin error codes:

| Code | Name | Meaning |
| --- | --- | --- |
| `-32700` | `PARSE_ERROR` | Invalid JSON received by the peer. |
| `-32600` | `INVALID_REQUEST` | JSON is not a valid JSON-RPC 2.0 request object. |
| `-32601` | `METHOD_NOT_FOUND` | Requested method is not supported by this plugin. |
| `-32602` | `INVALID_PARAMS` | Method parameters failed schema or type validation. |
| `-32603` | `INTERNAL_ERROR` | Unhandled internal error inside the plugin. |
| `-32000` | `UNSUPPORTED_PROTOCOL_VERSION` | Requested `protocol_version` is not supported. |
| `-32001` | `INVALID_OPTIONS` | Plugin-specific `options` object failed validation during `initialize`. |
| `-32002` | `NOT_INITIALIZED` | Domain method was called before a successful `initialize` handshake. |
| `-32010` | `DOMAIN_ERROR` | Domain validation or state error (`error.data.kind == "domain"`). |
| `-32020` | `STORAGE_ERROR` | Storage backend failure (`error.data.kind == "storage"`). |
| `-32030` | `MULTIPLEXER_ERROR` | Multiplexer backend failure (`error.data.kind == "multiplexer"`). |
| `-32040` | `PLUGIN_ERROR` | General plugin runtime failure (`error.data.kind == "plugin"`). |

When `error.data` is present for structured plugin errors, it carries a `kind` discriminator (`"domain"`, `"storage"`, `"multiplexer"`, or `"plugin"`).

### Structured `error.data` payloads

Every structured plugin error uses `error.data.kind` so hosts can preserve exact error semantics across any plugin implementation language:

- **Domain errors (`kind: "domain"`, code `-32010`):**
  - Carry `"variant"` naming the exact `DomainError` variant plus its structured payload fields (never retryable).
  - Supported variants and payload fields:
    - `EmptyWorkspace`, `EmptyMessageBody`, `MissingRecipientTarget`, `AmbiguousRecipientTarget`, `MissingMaxRecipients`, `SessionNotBound` (no extra fields).
    - `InvalidSessionId`, `InvalidSessionSecret`, `InvalidIdempotencyKey`, `IdempotencyKeyUnsupported`, `InvalidVendor`, `InvalidConversationId`, `InvalidSessionMetadata`, `InvalidAckNote`, `InvalidAckTimeout`, `InvalidMessageMetadata`, `WaitReplyUnsupported` (`reason`: string).
    - `InvalidMessageId`, `InvalidTimestamp` (`value`: integer).
    - `InvalidDeliveryState`, `InvalidAckState`, `InvalidAckStatus`, `InvalidRegisterMode`, `InvalidRecipientStatus` (`value`: string).
    - `NixStoreWorkspace` (`workspace`: string).
    - `MessageBodyTooLarge` (`bytes`: integer, `max_bytes`: integer).
    - `IdempotencyConflict` (`idempotency_key`: string, `existing_message_id`: positive integer).
    - `InvalidAckTransition` (`message_id`: positive integer, `delivery_state`: `"pending"` \| `"delivered"` \| `"revoked"`, `current`: `"unacked"` \| `"accepted"` \| `"started"` \| `"finished"` \| `"failed"`, `requested`: `"accepted"` \| `"started"` \| `"finished"` \| `"failed"`).
    - `UnauthorizedAck` (`message_id`: positive integer, `session_id`: session ID string).
    - `InvalidRecipientBounds` (`min_recipients`: integer, `max_recipients`: integer).
    - `RecipientCountGuardFailed` (`matched_count`: integer, `min_recipients`: integer, `max_recipients`: integer, `matched_sessions`: array of strings).
    - `UnknownTargetSession` (`target`: session ID string).
    - `UnknownMessage` (`message_id`: positive integer).
    - `MessageNotRevocable` (`message_id`: positive integer, `state`: `"pending"` \| `"delivered"` \| `"revoked"`).
    - `UnauthorizedSession`, `ForbiddenMessageBodyScope` (`session_id`: session ID string).
    - `PolicyDenied` (`from_session`: session ID string, `reason`: string).
    - `InvalidQueryTimeBounds` (`field`: string, `after_ms`: integer, `before_ms`: integer).
    - `InvalidQueryAgeBounds` (`min_age_seconds`: integer, `max_age_seconds`: integer).
    - `InvalidQueryLimit` (`limit`: integer, `max_limit`: integer).
    - `InvalidQueryGroupBy` (`view`: string).
    - `InvalidQuerySort` (`sort`: string, `reason`: string).
    - `InvalidQueryFilter` (`field`: string, `reason`: string).
- **Storage errors (`kind: "storage"`, code `-32020`), multiplexer errors (`kind: "multiplexer"`, code `-32030`), and generic plugin errors (`kind: "plugin"`, code `-32040`):**
  - Carry `"retryable"` (boolean), `"message"` (string), and an optional machine-readable `"code"` (string).
  - Set `"retryable": true` for transient I/O, lock-contention, or IPC failures and `"retryable": false` for permanent configuration or caller errors.

**Examples:**

```json
{"jsonrpc":"2.0","id":4,"error":{"code":-32010,"message":"target session \"peer-missing\" is not registered","data":{"kind":"domain","variant":"UnknownTargetSession","target":"peer-missing"}}}
{"jsonrpc":"2.0","id":5,"error":{"code":-32020,"message":"database is locked","data":{"kind":"storage","retryable":true,"message":"database is locked"}}}
{"jsonrpc":"2.0","id":6,"error":{"code":-32030,"message":"cmux binary not found","data":{"kind":"multiplexer","retryable":false,"message":"cmux binary not found"}}}
{"jsonrpc":"2.0","id":7,"error":{"code":-32040,"message":"invalid option: sync_workspace","data":{"kind":"plugin","retryable":false,"message":"invalid option: sync_workspace","code":"INVALID_OPTIONS"}}}
```

## Runtime supervision and lifecycle guarantees

### Environment inheritance and `stderr` forwarding

- Spawned plugins inherit the host environment (including `HOME`, `XDG_DATA_HOME`, `CMUX_SURFACE_ID`, and `TMUX`) overlaid with any plugin-specific `env` entries.
- The host continuously drains child `stderr` asynchronously and logs non-empty lines under tracing target `agentelegraph::plugin` tagged with the plugin alias and capability domain without blocking `stdout` NDJSON parsing.

### Request timeouts and framing corruption recovery

- Every RPC call in `long-lived` mode enforces a per-request `timeout_ms` budget (default `5000` ms, configurable per plugin).
- If a request times out, the child writes non-JSON data to `stdout`, returns a malformed JSON-RPC envelope, or replies with a mismatched response `id`, the host fails the call with a typed error and immediately recycles (kills and reaps) the child process so corrupt framing state is never reused.
- Valid JSON-RPC error responses (`domain`, `storage`, `multiplexer`, `plugin`, or standard JSON-RPC codes) preserve framing integrity and do not recycle the child.

### Crash detection and bounded restart backoff

- Long-lived plugins support `startup: eager` (spawn and run `initialize` immediately) and `startup: lazy` (defer spawn and `initialize` until the first request).
- Unexpected child exit or `stdout` EOF fails the in-flight request with a typed crash error.
- Under `restart_policy: on-failure`, the host restarts the child on subsequent calls after a bounded exponential backoff (`initial_backoff_ms` doubling per consecutive failure, capped at `max_backoff_ms`) and completes a fresh `initialize` handshake with `options` before serving new requests.
- Under `restart_policy: never`, subsequent calls fail immediately without spawning a replacement process.

### Graceful `shutdown` signal ordering

When shutting down a long-lived plugin, the host executes an ordered teardown so no orphaned child process survives host exit:

1. Send a `shutdown` JSON-RPC request and wait up to `shutdown_timeout_ms` for a response.
2. Close child `stdin` so plugins waiting on EOF can flush and exit.
3. Wait up to `shutdown_timeout_ms` for clean process exit.
4. On Unix, send `SIGTERM` and wait up to `shutdown_timeout_ms` for signal-handled exit.
5. Escalate to `SIGKILL` and reap the child process.

### One-shot lifecycle flow

For short-lived CLI commands and hooks (`agentelegraph launch`, `agentelegraph session-title`, `PostToolUse`, `SessionStart`), the host executes the one-shot flow within a tight `timeout_ms` budget (default `1000` ms):

1. Spawn the plugin with inherited environment plus configured `env` and `kill_on_drop(true)`.
2. Write `initialize` (with `mode: "one-shot"` and `options`) followed by the target domain RPC request(s) to `stdin`, flush, and close `stdin` immediately.
3. Read and validate the `initialize` response (including `protocol_version` negotiation) and the target RPC response(s) within `timeout_ms`.
4. Reap the exiting child (escalating to kill and reap on timeout or error) without leaving background processes behind.
