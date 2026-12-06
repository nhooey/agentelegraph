---
state: proposed
needs:
  - wire-contract
  - errors-and-supervision
  - broker-store-boundary
touches:
  - src/storage/external.rs
  - src/storage/mod.rs
observed-commit: f78fe5c
---

# Supervised external plugin store

## Observed state

`agentelegraph` has no child-process storage client or process supervisor in `src/storage/`.
`tokio`'s `process` feature is already enabled in `Cargo.toml`, but nothing spawns, handshakes with, times out, or stops an external storage plugin binary.

## Desired state

- `ExternalPluginStore` (`src/storage/external.rs`) implements the unified storage boundary over a supervised child process communicating via `src/storage/protocol.rs` NDJSON JSON-RPC 2.0 on `stdin` and `stdout`.
- In `startup: eager` mode (the default), opening `ExternalPluginStore` spawns the child process, runs the `hello` handshake with `protocol_version`, `broker_version`, and the backend's opaque `options` map, and validates compatibility before the broker binds its HTTP port.
- In `startup: lazy` mode, `ExternalPluginStore` defers spawning and `hello` until the first storage call arrives while still supporting explicit shutdown cleanup.
- Child process `env` inherits standard environment variables (including `HOME` and `XDG_DATA_HOME`) overlaid with `storage.backends.<alias>.env`, and `kill_on_drop(true)` prevents orphan processes on panic.
- A background `stderr` reader task streams plugin log lines into `tracing` under target `agentelegraph::storage_plugin` annotated with the backend alias without blocking `stdout` framing.
- Every RPC call is bounded by `timeout_ms` (returning `StorageError::PluginTimeout` on expiry and recycling a wedged child when protocol synchronization is lost).
- Unexpected child exit fails active in-flight calls with `StorageError::PluginCrashed` and, under `restart_policy: on-failure`, restarts the child with bounded exponential backoff and runs a fresh `hello` handshake with `options`.
- Calling `ExternalPluginStore::shutdown()` sends the JSON-RPC `shutdown` request, closes `stdin`, waits up to a bounded grace timeout for exit, sends `SIGTERM`, and escalates to `SIGKILL` if the process remains alive.
- Wire responses map `kind: "domain"` errors back into exact `DomainError` variants and `kind: "storage"` errors into `StorageError::Backend`.

## Transition

- Create `src/storage/external.rs` implementing `ExternalPluginStore` with a single-writer Tokio actor (or serialized request channel) managing child spawn, `hello` handshake, NDJSON reader/writer tasks, `stderr` tracing forwarder, timeout enforcement, crash restart backoff, and graceful `shutdown`.
- Export `pub mod external;` and wire `ExternalPluginStore` into the unified storage boundary in `src/storage/mod.rs`.
- Add integration tests using a tiny inline test plugin executable verifying `hello` `options` delivery, all `BrokerStore` operations, typed `DomainError` round-tripping, per-request timeout handling, `stderr` forwarding, crash restart recovery, and `SIGTERM` cleanup on drop/shutdown.
