---
state: proposed
needs:
  - storage-capability-contract
touches:
  - src/storage/mod.rs
  - src/storage/sqlite/
  - src/core/model/
  - src/broker/
observed-commit: 9c9f6b6
---

# Unified async storage boundary and built-in SQLite

## Observed state

`StorageError` in `src/storage/mod.rs` embeds `Sqlite(#[from] rusqlite::Error)` directly, coupling the shared storage error enum to SQLite.
`BrokerStore` defines synchronous `&self` and `&mut self` methods called under `tokio::sync::Mutex` in `BrokerService` (`src/broker/`), and provides no direct `health_metrics` operation.

## Desired state

- `StorageError` decouples persistence failures from `rusqlite::Error` via backend-agnostic variants: `Backend { backend, message, retryable }`, `PluginTimeout { backend, method, timeout_ms }`, `PluginProtocol { backend, message }`, `PluginCrashed { backend, detail }`, `Serialization`, and `Io`.
- `BrokerStore` (or an async `StorageBackend` boundary) supports asynchronous execution so in-process `SqliteStore` operations run on `tokio::task::spawn_blocking` without starving Tokio worker threads and external plugins perform async stdio IPC natively across the full surface (`health_metrics`, `register`, `mark_session_exited`, `verify_session_secret`, `get_session`, `query`, `caller_awareness`, `send_message`, `drain_unread`, `drain_matching_reply`, `revoke_message`, `claim_due_unread_alerts`, `prune_expired`, `mcp_sessions`, and any landed Plan `12` reliability/observability operations).
- `StorageHealthMetrics` (`active_sessions` and `pending_messages`) is computed directly by each backend via `health_metrics(now, ttl_seconds)` (using `SELECT COUNT(*)` in `SqliteStore` and direct queries in external plugins) instead of transferring full session records on `/healthz`.
- `SqliteStore` (`src/storage/sqlite/`) acts as the built-in `"sqlite"` backend with zero subprocess or IPC overhead and preserves `u=rwx,go=` directory and `u=rw,go=` file permissions on Unix.
- `BrokerStore` (`StorageBackend`) serves as the Rust runtime analogue of a Clojure `defprotocol` adapter boundary (and Babashka pod bridge), isolating host concurrency and error wrapping inside the runtime while keeping external stdio plugin behavior identical across host languages.

## Transition

- Update `StorageError` in `src/storage/mod.rs` to replace `Sqlite` with backend-agnostic `Backend`, `PluginTimeout`, `PluginProtocol`, and `PluginCrashed` variants while keeping `From<DomainError>` and `From<serde_json::Error>`.
- Add `StorageHealthMetrics` to `src/core/model/` and `src/storage/mod.rs`, implementing `health_metrics` in `BrokerState`, `InMemoryStore`, and `SqliteStore`.
- Refactor `BrokerStore` and `BrokerService` (`src/broker/`) onto an async `StorageBackend` boundary that executes `SqliteStore` calls via `spawn_blocking` and exposes `health_metrics` directly.
- Convert `rusqlite::Error` inside `src/storage/sqlite/` via a local helper into `StorageError::Backend { backend: "sqlite", ... }` and add unit tests for `health_metrics` and async error propagation.
