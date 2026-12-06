---
state: proposed
needs:
  - wire-contract
touches:
  - docs/storage-plugin-protocol.md
  - src/storage/protocol.rs
observed-commit: f78fe5c
---

# Plugin errors and supervision

## Observed state

`agentelegraph` reports persistence failures only as in-process `StorageError` variants (`Domain`, `Sqlite`, `Serialization`, and `Io`) in `src/storage/mod.rs`.
No wire error encoding, timeout budget, child-process restart contract, or stderr log-forwarding specification exists.

## Desired state

- JSON-RPC 2.0 error responses carry a structured `error.data` discriminator distinguishing `DomainError` from `StorageError` so MCP callers receive exact domain semantics regardless of backend language.
- Domain errors (`kind: "domain"`) preserve variant name and structured payload fields for `EmptyWorkspace`, `EmptyMessageBody`, `UnknownTargetSession` (`target`), `UnauthorizedSession` (`session_id`), and value-validation variants (`InvalidSessionId`, `InvalidSessionSecret`, `InvalidMessageId`, `InvalidTimestamp`, `InvalidVendor`, `InvalidDeliveryState`).
- Storage errors (`kind: "storage"`) carry `retryable` boolean and `message` text so the runtime distinguishes transient backend I/O failures from invalid caller inputs.
- Every in-flight JSON-RPC request has a bounded `timeout_ms` budget (default `5000` ms, configurable per backend) enforced on the broker side.
- Child `stderr` lines are captured continuously and forwarded to `tracing` under target `agentelegraph::storage_plugin` tagged with the backend alias without interfering with `stdout` NDJSON parsing.
- Unexpected child exit or stdout EOF fails any in-flight request with a typed crash error and triggers supervised restart with bounded exponential backoff, completing a fresh `hello` handshake with the backend `options` before accepting subsequent requests.
- Non-JSON output on `stdout` or mismatched response IDs fail with a typed protocol error and recycle the child process rather than leaving corrupt framing state.
- Graceful shutdown sends `shutdown`, closes `stdin`, waits up to a bounded grace interval (`shutdown_timeout_ms`), sends `SIGTERM`, and escalates to `SIGKILL` so no orphaned storage child survives broker exit.

## Transition

- Extend `docs/storage-plugin-protocol.md` with canonical JSON-RPC error codes, structured `error.data` payloads for every `DomainError` and `StorageError` category, timeout semantics, stderr forwarding rules, restart backoff behavior, and shutdown signal ordering.
- Add typed `WireError`, `WireErrorKind`, `WireDomainError`, and `WireStorageError` mappings in `src/storage/protocol.rs` with bijective conversion tests against `crate::core::DomainError`.
