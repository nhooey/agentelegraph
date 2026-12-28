---
state: proposed
needs:
  - typed-node-and-peer-addressing-seams
  - local-arrival-fan-out-and-store-boundary-seams
touches:
  - migrations/0017_federation_outbox.sql
  - src/core/model/delivery.rs
  - src/core/model/message.rs
  - src/core/state.rs
  - src/storage/mod.rs
  - src/storage/sqlite/migrations.rs
  - src/storage/sqlite/messages.rs
  - src/storage/sqlite/query/schema.rs
  - src/storage/contract_tests.rs
  - tests/integration/store_differential/mod.rs
  - tests/integration/store_differential/ops.rs
  - tests/integration/store_differential/oracle.rs
observed-commit: 25a09db
---

# Migration 0017 outbox and envelope parity

## Observed state

`migrations/0003_revoked_state.sql` constrains `messages.delivery_state` to `('pending', 'delivered', 'revoked')` and attaches `to_session TEXT NOT NULL REFERENCES sessions(session_id) ON DELETE CASCADE`, while neither `SqliteStore` nor `InMemoryStore` has a `federation_outbox` table or globally unique `(origin_node, envelope_id)` deduplication key.

## Desired state

- Migration `0017` (`migrations/0017_federation_outbox.sql`) rebuilds `messages` (preserving `sqlite_sequence` and every prior column including Plan 16's `0016` columns when present) to drop the `to_session` foreign-key constraint, extend `delivery_state CHECK` to include `'queued_for_peer'`, and add nullable `origin_node`, `origin_message_id`, and `envelope_id` columns backed by a partial unique index `UNIQUE(origin_node, envelope_id) WHERE origin_node IS NOT NULL AND envelope_id IS NOT NULL`.
- Migration `0017` creates `federation_outbox` (`id`, `envelope_kind`, `target_node`, `next_hop_node`, `origin_node`, `origin_message_id`, `envelope_id`, `local_message_id`, `payload_json`, `state`, `attempts`, `next_attempt_at_ms`, `last_error`, `created_at_ms`, `updated_at_ms`) with indexes for per-peer due-batch claiming (`(next_hop_node, state, next_attempt_at_ms, id)`) and relay deduplication (`UNIQUE(origin_node, envelope_id, envelope_kind, target_node)`).
- `DeliveryState::QueuedForPeer` and `DeliveryStatus::QueuedForPeer` enforce valid state transitions (`QueuedForPeer` → `Pending` on destination ingest, `QueuedForPeer` → `Revoked` on guaranteed local revoke, and `Pending` → `Delivered` / `Revoked`), rejecting impossible combinations at construction time.
- `BrokerStore` (`InMemoryStore` and `SqliteStore`) exposes atomic transactional federation primitives: `enqueue_federated_send` (message + outbox in one transaction), `ingest_federated_message` (idempotent insert by `(origin_node, envelope_id)`), `enqueue_relay_envelope` (deduplicated custody without touching local `messages`), `claim_due_outbox_entries`, `mark_outbox_delivered` / `mark_outbox_retry` / `mark_outbox_failed`, and `pull_relay_envelopes`.

### Check

- Migration upgrade tests verify applying `0001` through `0017` on a populated database preserves all existing rows, `sqlite_sequence`, and indexes (`EXPLAIN QUERY PLAN` confirms index scans on outbox claims and `(origin_node, envelope_id)` ingest lookups).
- `src/storage/contract_tests.rs` and `tests/integration/store_differential/` `proptest` suites verify exact lockstep parity between `InMemoryStore` and WAL-mode `SqliteStore` (including on-disk restarts) across federation enqueue, idempotent ingest replay, relay custody, claim/retry/dead-letter transitions, and `prune_expired`.
- `cargo test` and `cargo clippy --all-targets` pass cleanly.

## Transition

1. Coordinate `0017_federation_outbox.sql` column preservation against landed `0016` columns (or sequence `0017` cleanly after `0016` lands on `master`), registering version `17` in `src/storage/sqlite/migrations.rs`.
2. Extend `DeliveryState` / `DeliveryStatus` (`src/core/model/delivery.rs`), `MessageRecord` (`src/core/model/message.rs`), `RawMessageRow` (`src/storage/sqlite/messages.rs`), and `sea-query` `Messages` columns (`src/storage/sqlite/query/schema.rs`).
3. Implement pure federation outbox and idempotent ingest state transitions in `BrokerState` (`src/core/state.rs`), wire `InMemoryStore` and `SqliteStore` implementations, and extend `contract_tests.rs` plus `tests/integration/store_differential/` generators and oracle checks.
