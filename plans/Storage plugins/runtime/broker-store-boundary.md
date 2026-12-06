---
state: proposed
needs:
  - wire-contract
  - errors-and-supervision
touches:
  - src/storage/mod.rs
  - src/storage/sqlite.rs
  - src/core/model.rs
  - src/broker/mod.rs
observed-commit: f78fe5c
---

# Unified storage boundary and built-in SQLite

## Observed state

`StorageError` in `src/storage/mod.rs` embeds `Sqlite(#[from] rusqlite::Error)` directly, coupling the shared storage error enum to SQLite.
`BrokerStore` defines synchronous `&self` and `&mut self` methods (`health_check`, `list_sessions`, `get_session`, `verify_session_secret`, `register`, `send_message`, `drain_unread`, and `prune_expired`) called under `tokio::sync::Mutex` in `BrokerService` (`src/broker/mod.rs`), provides no `health_metrics` or `revoke_message` operation, and `BrokerService::health_metrics` scans all sessions via `list_sessions` on every `/healthz` request.

## Desired state

- `StorageError` decouples persistence failures from `rusqlite::Error` by replacing `StorageError::Sqlite` with backend-agnostic variants: `Backend { backend, message, retryable }`, `PluginTimeout { backend, method, timeout_ms }`, `PluginProtocol { backend, message }`, `PluginCrashed { backend, detail }`, `Serialization`, and `Io`.
- `BrokerStore` (or an async `StorageBackend` boundary) supports asynchronous execution so in-process `SqliteStore` operations run on `tokio::task::spawn_blocking` without starving Tokio worker threads and external plugins perform async stdio IPC natively.
- `StorageHealthMetrics` (`active_sessions` and `pending_messages`) is computed directly by each backend via `health_metrics(now, ttl_seconds)` (using `SELECT COUNT(*)` in `SqliteStore` and direct queries in external plugins) instead of transferring full session records on `/healthz`.
- `BrokerStore` defines `revoke_message(message_id, from_session, now)` returning `Result<bool, StorageError>`, implemented natively by `SqliteStore` and `InMemoryStore` and delegated when `"revoke_message"` is declared in an external plugin's `capabilities` (returning an explicit unsupported backend error otherwise).
- `SqliteStore` acts as the built-in `"sqlite"` backend with zero subprocess or IPC overhead and preserves `u=rwx,go=` directory and `u=rw,go=` file permissions on Unix.
- `BrokerStore` (`StorageBackend`) serves as the Rust runtime analogue of a Clojure `defprotocol` adapter boundary (and Babashka pod bridge), isolating host concurrency and error wrapping inside the runtime while keeping the external stdio plugin behavior identical across host languages.
- `src/storage/mod.rs` exports `pub mod protocol;` from `wire-contract`.

## Transition

- Update `StorageError` in `src/storage/mod.rs` to replace `Sqlite` with backend-agnostic `Backend`, `PluginTimeout`, `PluginProtocol`, and `PluginCrashed` variants while keeping `From<DomainError>` and `From<serde_json::Error>`.
- Add `StorageHealthMetrics` and `RevokeMessageInput` (or capability-checked `revoke_message`) to `src/core/model.rs` and `src/storage/mod.rs`, implementing them in `BrokerState`, `InMemoryStore`, and `SqliteStore`.
- Refactor `BrokerStore` and `BrokerService` (`src/broker/mod.rs`) onto an async boundary (`StorageBackend` enum or boxed async trait) that executes `SqliteStore` calls via `spawn_blocking` and exposes `health_metrics` directly.
- Convert `rusqlite::Error` inside `src/storage/sqlite.rs` via a local helper into `StorageError::Backend { backend: "sqlite", ... }` and add unit tests for `health_metrics` and `revoke_message`.
