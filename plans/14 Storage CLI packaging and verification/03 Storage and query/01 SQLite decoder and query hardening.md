---
state: proposed
needs:
  - 13 Security and reliability hardening/stream-drop-and-channel-safety
touches:
  - src/storage/sqlite/messages.rs
  - src/storage/sqlite/migrations.rs
  - src/storage/sqlite/sessions.rs
  - src/storage/sqlite/query/awareness.rs
  - src/storage/sqlite/query/messages.rs
  - src/storage/sqlite/query/schema.rs
  - src/storage/sqlite/query/threads.rs
  - src/storage/sqlite/query_tests.rs
  - src/storage/sqlite/tests.rs
  - src/core/query/mod.rs
  - src/core/query/tests.rs
  - src/broker/register.rs
  - src/broker/ack.rs
  - src/broker/send.rs
observed-commit: d0c971c
---

# Single SQLite row decoder, query-plan optimization, age math, and migration safety

## Observed state

`src/storage/sqlite/messages.rs` and `src/storage/sqlite/query/messages.rs` repeat 14 20-column `SELECT` blocks across three near-identical row structs (`RawPendingRow`, `RawFullMessageRow`, `RawMessageQueryRow`), `QueryView::Threads` (`threads.rs`) executes two full `SCAN m` passes with un-deduplicated `GROUP_CONCAT`, `drain_matching_reply_sql` scans historical rows on `idx_messages_to_id` even with redelivery disabled, `caller_awareness_sql` and `activity_snapshot_sql` run multiple `SELECT`s outside a read transaction while `register`/`revoke`/`ack` drop and re-acquire `store.lock()` with an earlier `now`, `max_age_seconds` is off by 999 ms with clamping errors in `age_cutoff_ms`, SQLite `GLOB` diverges on `\0` and unbounded facet/pattern inputs yield HTTP `503`, `migrate()` lacks a newer-schema downgrade guard, `prune_expired` cascades onto static identities, and `drain_*`/`send_message_sql`/`caller_awareness_sql`/`peer == caller` carry avoidable overhead and edge-case mismatches.

## Desired state

- One shared SQLite message column projection and row decoder replaces all repeated 20-column `SELECT` lists and duplicated row structs across `src/storage/sqlite/messages.rs` and `src/storage/sqlite/query/messages.rs`.
- `QueryView::Threads` collapses into a single `sea_query::SelectStatement::group_by_columns` query using `json_group_array(DISTINCT ...)` via `sea_query::Expr::cust_with_expr`, `drain_matching_reply_sql` branches cleanly on redelivery enabled vs. disabled to avoid historical table scans, multi-`SELECT` reads execute inside `Connection::transaction_with_behavior(TransactionBehavior::Deferred)`, and `register`, `revoke_message`, and `ack_message` compute `caller_awareness` under the held `store.lock()` at a single consistent timestamp.
- `apply_message_filter` and `age_cutoff_ms` compute age cutoffs in `i128` using `now - (max * 1000 + 999)` for `max_age_seconds`, `Query::validate` rejects `\0` bytes, oversized glob patterns, and oversized facet arrays with `400 Bad Request`, `QueryView::Messages` with `peer == caller` matches self-addressed messages consistently, `drain_*` skips no-op `UPDATE sessions` on backdated polls, `send_message_sql` avoids premature write locks on idempotency hits where safe, and `caller_awareness_sql` skips outbound counting when `max_items == 0`.
- `migrate()` (`src/storage/sqlite/migrations.rs`) rejects databases at a newer schema version than the binary knows, rebuild migrations preserve `sqlite_sequence` cleanly, and `prune_expired` preserves static identities' message history instead of cascading `ON DELETE CASCADE`.

### Check

- `src/storage/sqlite/query_tests.rs` passes `EXPLAIN QUERY PLAN` assertions for `QueryView::Threads` and `drain_matching_reply`, sub-second `min_age_seconds`/`max_age_seconds` (`500 ms` included by `max_age_seconds: 0`), `TimestampMs(i64::MAX)` boundary checks, `peer`, `ack_state`, `created_after_ms`/`created_before_ms`, `\0` / oversized-array `400` validation, and `peer == caller` parity.
- `src/storage/sqlite/tests.rs` passes out-of-order migration checks, `v10 → v12` schema upgrades, newer-schema downgrade rejection, `SQLITE_BUSY` multi-connection contention, and `prune_expired` static-identity preservation tests.

## Transition

1. Extract the shared SQLite message column projection and single row decoder across `src/storage/sqlite/messages.rs` and `src/storage/sqlite/query/messages.rs`.
2. Fix `i128` `age_cutoff_ms` / `max_age_seconds` (+999 ms), `\0`/length/facet caps in `src/core/query/mod.rs`, `peer == caller` alignment, `Threads` single-pass `GROUP BY` with `json_group_array(DISTINCT ...)`, redelivery-split `drain_matching_reply_sql`, and minor SQLite poll/awareness/idempotency overhead fixes.
3. Wrap multi-`SELECT` read queries in `Connection::transaction_with_behavior(TransactionBehavior::Deferred)`, compute `caller_awareness` inside the held `store.lock()` in `register.rs`, `ack.rs`, and `send.rs`, and add the newer-schema downgrade guard plus safe `prune_expired` handling in `migrations.rs` and `sessions.rs`.
4. Add `EXPLAIN QUERY PLAN`, sub-second age, facet coverage, migration upgrade/downgrade, and `SQLITE_BUSY` contention tests.
