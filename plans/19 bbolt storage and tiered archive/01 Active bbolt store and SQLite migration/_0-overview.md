---
state: implemented
needs:
  - bbolt-active-store-and-codec
  - one-time-sqlite-to-bbolt-migration
  - rapid-differential-crash-and-compaction-suite
---

# Active bbolt store and SQLite migration

Replace Go's runtime SQLite persistence layer with an embedded `go.etcd.io/bbolt` store synchronized with pure in-memory `core.BrokerState`, provide a one-time `broker.sqlite3` (`0001`–`0017`) upgrade path, and verify full behavioral, compaction, and `SIGKILL` crash parity with `pgregory.net/rapid`.

## Desired state

- `internal/storage/bbolt/` implements every method of `storage.BrokerStore` over a `0o600` `bbolt` file inside a `0o700` directory with deterministic serialization, `bbolt.Compact` freelist reclamation, and `(*bbolt.Tx).WriteTo` online snapshot streaming.
- `internal/storage/migrate/` and `agentelegraph migrate-sqlite` atomically convert populated Rust `v0.4.0` `broker.sqlite3` (`0001`–`0017`) files into verified `broker.bbolt` files while leaving the source SQLite file untouched.
- `pgregory.net/rapid` stateful differential tests and subprocess `SIGKILL` tests prove lockstep equivalence between `BboltStore` and `InMemoryStore` across restarts, compactions, and abrupt crashes.

### Check

- `go test -race ./internal/storage/...` passes shared `BrokerStore` contract tests, `broker.sqlite3` migration fixture tests, `rapid` differential suites, `bbolt.Compact` verification, and `SIGKILL` crash-durability tests.

## Scope boundaries

### Non-Goals

- Retention policies, monthly archive partition writing, and background compaction sweeping (owned by `retention-policy-and-archive-engine-goal`).
- Transparent merged archive querying and operator archive CLI commands (owned by `transparent-querying-and-archive-cli-goal`).

## Leaf split

- `01 Bbolt active store and codec.md`: `internal/storage/bbolt/` buckets, deterministic codec, pure `core.BrokerState` write-through synchronization, `Compact`/`WriteTo` helpers, and `BrokerStore` contract tests.
- `02 One-time SQLite to bbolt migration.md`: `internal/storage/migrate/` read-only `0001`–`0017` importer, atomic `broker.bbolt` creation, checksum verification, and `agentelegraph migrate-sqlite` CLI / opt-in first-boot upgrade.
- `03 Rapid differential crash and compaction suite.md`: `pgregory.net/rapid` stateful differential harness across restarts and `bbolt.Compact`, plus subprocess `SIGKILL` durability and `Tx.WriteTo` backup verification.
