---
state: implemented
needs:
  - query-model-and-predicates
  - command-envelope-and-awareness
touches:
  - Cargo.toml
  - Cargo.lock
  - deny.toml
  - migrations/0011_query_indexes.sql
  - src/storage/mod.rs
  - src/storage/sqlite/
  - src/server/http.rs
  - tests/integration/store_differential/oracle.rs
---

# Indexed storage queries and awareness boundary

## Observed state

`migrations/0003_revoked_state.sql` creates `idx_messages_target_state_id` (`ON messages (to_session, delivery_state, id)`), `migrations/0004_session_mode.sql` through `migrations/0006_session_exited_at.sql` occupy versions `4`–`6`, and [Multi-bot reliability and observability](../../12%20Multi-bot%20reliability%20and%20observability/_0-overview.md) reserves versions `7`–`10` (`0007_idempotency_keys.sql`, `0008_message_history_indexes.sql`, `0009_message_ack_status.sql`, `0010_ack_leases.sql`), leaving sender-scoped and recipient-scoped state-first pending queries (`delivery_state` + `from_session`/`to_session` + `created_at_ms`) without covering composite indexes.
`BrokerStore` in `src/storage/mod.rs` exposes `list_sessions(now, ttl_seconds)` (and Plan `12`'s `list_messages`/`activity_snapshot`), with no unified `query` or `caller_awareness` lookup, and `SqliteStore` runs a correlated subquery per session in `list_sessions`.

## Desired state

- `migrations/0011_query_indexes.sql` (version `11` in `src/storage/sqlite/migrations.rs`, strictly ordered after Plan `12`'s `0007`–`0010`) defines composite indexes on `messages` applied idempotently by `SqliteStore::migrate`:
  - `idx_messages_state_from_created ON messages (delivery_state, from_session, created_at_ms)` for sub-millisecond per-command outbound-unread lookups and sender queries.
  - `idx_messages_state_to_created ON messages (delivery_state, to_session, created_at_ms)` for recipient pending counts and inbox peeks.
  - `CREATE INDEX IF NOT EXISTS idx_messages_created_at ON messages (created_at_ms)` for time-bounded message and thread queries (idempotent with `0008_message_history_indexes.sql`).
- `SqliteStore` is the single query execution engine using `sea-query` (`default-features = false, features = ["backend-sqlite"]`) and `sea-query-rusqlite`, with in-memory SQLite serving fast unit and integration tests instead of duplicating a parallel home-cooked relational filter, sort, and group-by engine in `InMemoryStore` (which returns `Err(StorageError::Unsupported(_))`).
- `BrokerStore` exposes two composable, strictly read-only (`&self`) methods implemented in `SqliteStore` (with legacy `BrokerStore::list_sessions`, `list_messages`, and `activity_snapshot` retained intact until [Uniform broker query execution and piggybacked awareness](../broker/uniform-query-and-piggyback.md) migrates callers):
  - `query(&self, query: &Query, ctx: &StorageQueryContext<'_>) -> Result<QueryResponse, StorageError>` building parameterized SQL via `sea-query` + `sea-query-rusqlite` to push state, sender/recipient filters, time/age bounds, live liveness classification, grouping, ordering, and `LIMIT` into indexed SQLite while never modifying `delivery_state` or `delivered_at_ms`.
  - `caller_awareness(&self, request: &CallerAwarenessRequest<'_>) -> Result<RawCallerAwareness, StorageError>` returning the caller's bounded pending outbound rows (oldest-first or newest-first), total pending outbound count, and caller's own `pending_inbound_count` in under `1 ms` with zero full-table scans.
- The `query` and `caller_awareness` boundary aligns directly with `StorageBackend` in [Storage plugins](../../08%20Storage%20plugins/_0-overview.md) so external plugins (Datalevin, Datahike, CozoDB, Dolt, XTDB) implement one composable query primitive instead of separate `list_sessions`, `count_unread`, and `pending_*` RPCs.

## Transition

- Add `sea-query` (`default-features = false, features = ["backend-sqlite"]`) and `sea-query-rusqlite` (aligning `rusqlite` and `deny.toml`) to `Cargo.toml`.
- Create `migrations/0011_query_indexes.sql` and wire migration version `11` into `SqliteStore::migrate` in `src/storage/sqlite/migrations.rs`.
- Add `BrokerStore::query` and `BrokerStore::caller_awareness` alongside typed context/awareness structs and `StorageError::Unsupported` in `src/storage/mod.rs`, implementing both via `sea-query` + `sea-query-rusqlite` in `SqliteStore` (`src/storage/sqlite/query/`) while retaining legacy `list_sessions` / `list_messages` / `activity_snapshot` until `uniform-query-and-piggyback` switches callers over.
- Add `EXPLAIN QUERY PLAN` assertions proving zero `SCAN messages` for sender/recipient pending, `caller_awareness`, and time-bounded queries, in-memory SQLite coverage across all four query views and filter/sort/group-by combinations, non-destructive peek assertions verifying `pending` rows stay `pending`, and a seeded latency check over 2,000 messages in `src/storage/sqlite/query_tests.rs`.
