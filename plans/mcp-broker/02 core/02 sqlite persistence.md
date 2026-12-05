---
state: implemented
needs: [domain-state-machine]
touches: [src/storage/, migrations/]
observed-commit: 8922160
---

# SQLite persistence

## Observed state

No database schema, migration runner, or storage trait exists in the repository.

## Desired state

- An explicit storage trait separates persistence from the core and MCP server, with an in-memory fake for unit tests and a SQLite implementation for runtime use.
- SQLite opens in WAL mode (`journal_mode = WAL`, `foreign_keys = ON`, bounded `busy_timeout`) and applies versioned SQL migrations idempotently on startup.
- The `sessions` table stores session ID, client vendor label, workspace/repo label, description, registration time, last-seen heartbeat, and channel capability metadata.
- The `messages` table stores message ID, sender session ID, target session ID, optional thread/correlation ID, payload, metadata JSON, delivery state, creation timestamp, and delivery timestamp, indexed by `(target_session_id, delivery_state, id)`.
- Enqueueing and delivering messages run inside atomic SQLite transactions so concurrent readers never receive duplicate deliveries and queued messages survive broker restarts.

## Transition

- Define the storage effect trait and in-memory test fake in `src/storage/mod.rs`.
- Write the initial SQL migration in `migrations/0001_initial.sql` for `sessions` and `messages`.
- Implement the `rusqlite` WAL-mode repository in `src/storage/sqlite.rs` behind a dedicated blocking/connection boundary so async tasks never stall the Tokio runtime.
- Add storage tests verifying persistence across reconnects, atomic delivery under concurrency, and TTL pruning.
