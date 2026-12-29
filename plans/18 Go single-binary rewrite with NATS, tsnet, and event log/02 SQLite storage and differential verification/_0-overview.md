---
state: implemented
needs:
  - pure-go-sqlite-store-and-0001-0017-migration-parity
  - 19 bbolt storage and tiered archive/rapid-differential-crash-and-compaction-suite
---

# SQLite storage and differential verification

Implement the `BrokerStore` boundary with an `InMemoryStore` reference implementation and a pure-Go WAL-mode `SqliteStore` (`modernc.org/sqlite` `v1.64.0`) that reads and migrates populated `broker.sqlite3` databases (`0001`–`0017`) verbatim, verified in lockstep by `pgregory.net/rapid` stateful differential property tests.

## Desired state

- `SqliteStore` runs `CGO_ENABLED=0` with WAL mode, `BEGIN IMMEDIATE` transactions (`_txlock=immediate`), serialized writer pooling, configurable `busy_timeout_ms` and `synchronous` (`full`/`normal`), and applies tracked `migrations/0001_initial.sql` through `migrations/0017_federation_outbox.sql` identically to Rust `rusqlite`.
- `InMemoryStore` delegates directly to pure `internal/core.BrokerState`, and every storage operation (`register`, `send`, `send_batch`, `drain_unread`, `drain_matching_reply`, `ack`, `revoke`, `query`, `caller_awareness`, alert claims, `prune_expired`, `mcp_sessions`, and federated message mirror/dedup primitives) passes identical contract tests on both stores.
- Stateful `pgregory.net/rapid` differential tests prove lockstep equivalence between `InMemoryStore` and `SqliteStore` (in-memory, on-disk `normal`, and on-disk `full` with process restarts) and include a synthetic-fault shrinking canary.

### Check

- `go test -race ./internal/storage/...` passes contract tests, Rust-originated `broker.sqlite3` upgrade fixture tests, `EXPLAIN QUERY PLAN` index checks, and `rapid` differential property suites.

## Scope boundaries

### Non-Goals

- Cross-node outbox retry polling or HTTP `/federation/pull` storage sweeps (replaced by embedded NATS JetStream in `embedded-nats-federation-and-tsnet-goal`).
- External JSON-RPC storage plugins (owned by [08 Storage plugins](../../08%20Storage%20plugins/_0-overview.md)).

## Leaf split

- `01 Pure-Go SQLite store and 0001-0017 migration parity.md`: `BrokerStore` interface, `InMemoryStore`, pure-Go `modernc.org/sqlite` implementation over tracked migrations `0001`–`0017`, and storage contract tests.
- `02 Rapid property-based differential test suite.md`: `pgregory.net/rapid` randomized stateful differential harness with on-disk restarts and deterministic shrinking canary.
