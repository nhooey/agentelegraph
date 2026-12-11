---
state: implemented
needs:
  - wire-contract
touches:
  - docs/plugin-protocol.md
  - src/plugins/protocol.rs
  - src/plugins/runtime.rs
  - src/plugins/mod.rs
observed-commit: b784864
---

# Plugin errors, supervision, and execution modes

## Observed state

`agentelegraph` reports persistence failures only as in-process `StorageError` variants (`Domain`, `Sqlite`, `Serialization`, and `Io`) in `src/storage/mod.rs` and ignores multiplexer errors ad hoc in `src/launch/mux_title.rs`.
`tokio`'s `process` feature is enabled in `Cargo.toml`, but no shared child-process plugin runner, wire error taxonomy, timeout budget, restart supervisor, or one-shot invocation helper exists.

## Desired state

- JSON-RPC 2.0 error responses carry a structured `error.data` discriminator (`kind`) distinguishing `domain`, `storage`, `multiplexer`, and `plugin` errors so callers receive exact semantics regardless of plugin language:
  - Domain errors (`kind: "domain"`) preserve variant name and structured payload fields for `EmptyWorkspace`, `EmptyMessageBody`, `UnknownTargetSession` (`target`), `UnauthorizedSession` (`session_id`), and value-validation variants (`InvalidSessionId`, `InvalidSessionSecret`, `InvalidMessageId`, `InvalidTimestamp`, `InvalidVendor`, `InvalidDeliveryState`).
  - Storage, multiplexer, and generic plugin errors (`kind: "storage" | "multiplexer" | "plugin"`) carry a `retryable` boolean and `message` text so the runtime distinguishes transient I/O or IPC failures from permanent caller or configuration errors.
- `src/plugins/runtime.rs` provides a shared, domain-agnostic child-process client supporting two execution modes over the same NDJSON wire contract:
  - **Long-lived supervised client (`SupervisedPluginClient`):**
    - Supports `startup: eager` (spawn and run `initialize` immediately before returning) and `startup: lazy` (defer spawn and `initialize` until the first request).
    - Inherits standard environment variables (including `HOME`, `XDG_DATA_HOME`, `CMUX_SURFACE_ID`, `TMUX`) overlaid with configured `env`, and sets `kill_on_drop(true)`.
    - Streams child `stderr` continuously into `tracing` under target `agentelegraph::plugin` tagged with plugin alias and domain without blocking `stdout` NDJSON parsing.
    - Enforces a per-request `timeout_ms` budget (default `5000` ms, configurable per plugin), returning a typed timeout error and recycling a wedged child when protocol framing is lost.
    - Fails in-flight requests with a typed crash error on unexpected child exit or `stdout` EOF and, under `restart_policy: on-failure`, restarts the child with bounded exponential backoff and completes a fresh `initialize` handshake with `options` before serving subsequent calls.
    - Rejects non-JSON `stdout` output or mismatched response IDs with a typed protocol error and recycles the child process rather than leaving corrupt framing state.
    - Executes graceful `shutdown`: sends `shutdown`, closes `stdin`, waits up to `shutdown_timeout_ms`, sends `SIGTERM`, and escalates to `SIGKILL` so no orphaned child survives host exit.
  - **One-shot client (`OneShotPluginClient`):**
    - Spawns the plugin with inherited environment plus configured `env`, sends `initialize` (`mode: "one-shot"`, `options`) and the target RPC request(s), closes `stdin`, reads the response(s) within `timeout_ms`, and ensures child termination via `kill_on_drop(true)`.
    - Keeps overhead minimal for short-lived CLI commands and hooks (`agentelegraph launch`, `agentelegraph session-title`, `PostToolUse`/`SessionStart`) without leaving resident background processes.

## Transition

- Extend `docs/plugin-protocol.md` with canonical JSON-RPC error codes, structured `error.data` payloads for every error category, timeout semantics, `stderr` forwarding rules, restart backoff behavior, shutdown signal ordering, and the one-shot lifecycle flow.
- Add typed `WireError`, `WireErrorKind`, `WireDomainError`, and `WirePluginError` mappings in `src/plugins/protocol.rs` with bijective conversion tests against `crate::core::DomainError`.
- Implement `SupervisedPluginClient` and `OneShotPluginClient` in `src/plugins/runtime.rs`, exporting them from `src/plugins/mod.rs`.
- Add integration tests using lightweight mock plugin scripts verifying `initialize` `options` delivery, `DomainError` round-tripping, per-request timeout expiry, `stderr` forwarding, corrupt-`stdout` recycling, crash restart recovery, `SIGTERM` cleanup on shutdown, and fast one-shot execution.
