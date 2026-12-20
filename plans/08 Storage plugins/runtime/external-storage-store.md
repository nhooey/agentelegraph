---
state: proposed
needs:
  - broker-store-boundary
touches:
  - src/storage/external.rs
  - src/storage/mod.rs
observed-commit: 9c9f6b6
---

# Supervised external storage plugin store

## Observed state

`agentelegraph` has no child-process storage client in `src/storage/` adapting the general `SupervisedPluginClient` runtime (`src/plugins/runtime.rs`) to the async `StorageBackend` boundary.

## Desired state

- `ExternalPluginStore` (`src/storage/external.rs`) implements the unified async `StorageBackend` boundary by delegating `storage/*` JSON-RPC calls over `SupervisedPluginClient` (`src/plugins/runtime.rs`).
- On `initialize`, `ExternalPluginStore` verifies that the plugin advertises `capabilities.storage` and records any optional capability flags, rejecting plugins that lack the `storage` capability with a typed protocol error.
- `startup: eager` (the default) spawns and completes `initialize` (including opaque `options` delivery such as `{ "db_path": "~/.local/share/agentelegraph/datalevin" }`) before the broker binds its HTTP port, while `startup: lazy` defers spawn until the first storage call.
- Wire responses map `kind: "domain"` errors back into exact `DomainError` variants and `kind: "storage"` or `kind: "plugin"` errors into `StorageError::Backend`, while supervision timeouts and crashes map to `StorageError::PluginTimeout` and `StorageError::PluginCrashed`.
- `ExternalPluginStore::shutdown()` delegates to `SupervisedPluginClient::shutdown()` so external storage processes flush durable state and exit cleanly before broker termination.

## Transition

- Create `src/storage/external.rs` implementing `ExternalPluginStore` on top of `SupervisedPluginClient` and `src/storage/protocol.rs`.
- Export `pub mod external;` and wire `ExternalPluginStore` into the unified `StorageBackend` boundary in `src/storage/mod.rs`.
- Add integration tests using a lightweight test plugin executable verifying `initialize` `options` delivery, all `storage/*` operations (including `mark_session_exited`, `drain_matching_reply`, `query`, `caller_awareness`, `claim_due_unread_alerts`, `revoke_message`, `mcp_sessions`, and multi-bot reliability/observability operations), typed `DomainError` round-tripping, timeout handling, crash restart recovery, and graceful shutdown.
