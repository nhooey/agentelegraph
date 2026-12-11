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

When `error.data` is present for structured plugin errors, it carries a `kind` discriminator (`"domain"`, `"storage"`, `"multiplexer"`, or `"plugin"`) along with optional `code`, `retryable`, and `details` fields.
