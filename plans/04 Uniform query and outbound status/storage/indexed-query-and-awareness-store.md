---
state: proposed
needs:
  - query-model-and-predicates
  - command-envelope-and-awareness
touches:
  - migrations/0007_query_indexes.sql
  - src/storage/mod.rs
  - src/storage/sqlite/
  - src/core/state.rs
observed-commit: f9da742
---

# Indexed storage queries and awareness boundary

## Observed state

`migrations/0003_revoked_state.sql` creates only `idx_messages_target_state_id` (`ON messages (to_session, delivery_state, id)`), leaving sender-scoped pending queries (`from_session` + `delivery_state`), state-first scans, and time-interval filters (`created_at_ms`) without supporting indexes, while `migrations/0004_session_mode.sql`, `migrations/0005_mcp_sessions.sql`, and `migrations/0006_session_exited_at.sql` already occupy versions `4`, `5`, and `6`.
`BrokerStore` in `src/storage/mod.rs` exposes only `list_sessions(now, ttl_seconds)` and `drain_unread(session_id, now)`, with no read-only message query, thread aggregation, or caller-awareness lookup, and `SqliteStore` (`src/storage/sqlite/`) runs a correlated subquery per session in `list_sessions`.

## Desired state

- `migrations/0007_query_indexes.sql` defines three composite indexes on `messages` applied idempotently by `SqliteStore::migrate`:
  - `idx_messages_state_from_created ON messages (delivery_state, from_session, created_at_ms)` for sub-millisecond per-command outbound-unread lookups and sender queries.
  - `idx_messages_state_to_created ON messages (delivery_state, to_session, created_at_ms)` for recipient pending counts and inbox peeks.
  - `idx_messages_created_at ON messages (created_at_ms)` for time-bounded message and thread queries.
- `BrokerStore` exposes two composable, strictly read-only (`&self`) methods implemented symmetrically in `InMemoryStore` (`BrokerState` in `src/core/state.rs`) and `SqliteStore` (with zero legacy `list_sessions` method):
  - `query(&self, query: &Query, now: TimestampMs, default_ttl_seconds: u64) -> Result<StorageQueryResult, StorageError>` pushing state, sender/recipient exact filters, time/age bounds, ordering, and `LIMIT` into indexed SQL while never modifying `delivery_state` or `delivered_at_ms`.
  - `caller_awareness(&self, session_id: &SessionId, now: TimestampMs, min_age_seconds: u64, max_items: usize) -> Result<RawCallerAwareness, StorageError>` returning the caller's bounded pending outbound rows (oldest-first or newest-first per config), total pending outbound count, and caller's own `pending_inbound_count` in under `1 ms` with zero full-table scans.
- The `query` and `caller_awareness` boundary aligns directly with `StorageBackend` in [Storage plugins](../../08%20Storage%20plugins/_0-overview.md) so external plugins (Datalevin, Datahike, CozoDB, Dolt, XTDB) implement one composable query primitive instead of separate `list_sessions`, `count_unread`, and `pending_*` RPCs.

## Transition

- Create `migrations/0007_query_indexes.sql` and wire migration version `7` into `SqliteStore::migrate` in `src/storage/sqlite/migrations.rs`.
- Replace `BrokerStore::list_sessions` with `BrokerStore::query` and `BrokerStore::caller_awareness` in `src/storage/mod.rs`, implementing both in `BrokerState` (`src/core/state.rs`), `InMemoryStore`, and `SqliteStore` (`src/storage/sqlite/`).
- Add `EXPLAIN QUERY PLAN` assertions proving zero `SCAN messages` for sender/recipient pending and time-bounded queries, differential parity tests between `InMemoryStore` and `SqliteStore`, non-destructive peek assertions verifying `pending` rows remain `pending`, and a `< 1 ms` latency benchmark over seeded message tables.
