---
state: proposed
needs:
  - active-bbolt-store-and-sqlite-migration-goal
  - retention-policy-and-archive-engine-goal
  - transparent-querying-and-archive-cli-goal
  - plan-18-integration-and-sqlite-retirement-goal
---

# bbolt storage and tiered archive

Replace Go's runtime SQLite store (`internal/storage/sqlite/`) with an embedded `go.etcd.io/bbolt` persistence layer paired with pure in-memory `core.BrokerState` and a tiered archiving system that bounds active storage, merges archived history transparently into read queries, and exports or purges sealed partitions cleanly for external audit pipelines.
Confine `modernc.org/sqlite` strictly to a one-time `broker.sqlite3` (`0001`–`0017`) upgrade path so the daemon sheds ~3,800 lines of SQL query/schema plumbing while keeping zero-friction upgrades from Rust `v0.4.0`.

| Before | After |
| --- | --- |
| `internal/storage/sqlite/` maintains ~3,800 lines of SQL queries, schema migrations, and `modernc.org/sqlite` runtime state in the Go daemon | `internal/storage/bbolt/` persists compiler-checked Go structs in `go.etcd.io/bbolt` (`0o600`), reloads into pure `core.BrokerState` on startup, and confines `modernc.org/sqlite` to a one-time `migrate-sqlite` importer |
| Completed messages accumulate indefinitely inside a single unbounded active database file with no compaction or archival lifecycle | `storage.archive` archives terminal messages (`delivered` without active `ack` lease or `revoked`) by age and active-set watermarks into sealed monthly `zstd` NDJSON partitions and compacts `bbolt` via `bbolt.Compact` |
| Historical message retention requires keeping all old records in the hot store or manually exporting rows before deleting them | Read queries (`POST /query`, `GET /messages/{id}`, `register` recent history, CLI `query`/`messages`/`unread`) transparently merge active `bbolt` state with time-pruned archive partitions, while mutating calls (`wait`/`revoke`/`ack`) enforce terminal immutability |
| Handing off months of broker history to an external audit database and reclaiming local disk space requires custom ad-hoc scripts | `agentelegraph archive {status,run,export,purge}` streams idempotent CloudEvents 1.0 or canonical JSONL records with original UUIDv7 `id` and RFC 3339ns UTC `time` and safely deletes exported partitions while the daemon degrades cleanly to active state |

**Scope:** Storage engine replacement and tiered archival · Targets `nhooey/agentelegraph` (`internal/storage/bbolt/`, `internal/storage/migrate/`, `internal/storage/archive/`, `internal/storage/tiered/`, `internal/core/retention/`, `internal/core/query/`, `config/go-extensions.{yaml,schema.yaml}`, `cmd/agentelegraph/`, `nix/modules/`, `tests/nspawn/`, and `docs/`) · Hard constraints: `CGO_ENABLED=0` single binary, `BrokerStore` interface parity with `InMemoryStore`, `0o700`/`0o600` file permissions, zero external consumer coupling, zero data loss across `SIGKILL` or mid-archive crashes, and graceful degradation when archive files are absent.

## Decisions needed

| Decision | Recommended default | Blocks | Details in `_1-decisions.md` |
| --- | --- | --- | --- |
| `bbolt` value serialization codec | Deterministic stdlib `encoding/json` (`v1` envelope) | `active-bbolt-store-and-sqlite-migration-goal` | [Active store record codec: JSON vs. CBOR or msgpack](_1-decisions.md#active-store-record-codec-json-vs-cbor-or-msgpack) |
| User-defined retention rule expressiveness | Pure declarative rule list (`min_age`, `max_age`, size/count watermarks, `mode: "any" \| "all"`, optional `rules`) validated at config load | `retention-policy-and-archive-engine-goal` | [Retention policy rules: declarative rule list vs. expression engine](_1-decisions.md#retention-policy-rules-declarative-rule-list-vs-expression-engine) |
| Sealed archive partition on-disk format | `zstd`-compressed canonical NDJSON (`archive/YYYY-MM.ndjson.zst`) with companion `YYYY-MM.meta.json` manifest | `retention-policy-and-archive-engine-goal` | [Archive on-disk format: zstd NDJSON vs. read-only bbolt partitions](_1-decisions.md#archive-on-disk-format-zstd-ndjson-vs-read-only-bbolt-partitions) |

## Desired state

- `internal/storage/bbolt/` implements `BrokerStore` over `go.etcd.io/bbolt` (`v1.4.4`, `0o600` database file inside a `0o700` directory) with buckets `meta`, `sessions`, `session_secrets`, `messages`, `mcp_sessions`, and `federation_index`, loading into pure `core.BrokerState` on open and committing every mutation atomically inside `(*bbolt.DB).Update`.
- `internal/storage/migrate/` and `agentelegraph migrate-sqlite` (plus optional first-boot auto-upgrade when `broker.bbolt` is absent) convert populated Rust `v0.4.0` `broker.sqlite3` (`0001`–`0017`) files into verified `broker.bbolt` files atomically without leaving runtime SQLite code in the hot daemon path.
- `pgregory.net/rapid` stateful differential property tests prove lockstep equivalence between `BboltStore` and `InMemoryStore` across all `BrokerStore` operations, process restarts, `SIGKILL` crash recovery, `bbolt.Compact` freelist reclamation, and `(*bbolt.Tx).WriteTo` online snapshots.
- `storage.archive` in `config/go-extensions.{yaml,schema.yaml}` ships practical defaults (`min_age: 24h`, `max_age: 30d`, `max_active_bytes: 64MiB`, `max_active_messages: 50000`, `target_ratio: 0.8`, `mode: "any"`, `include_in_queries: true`), validates every rule at config load, and never archives `pending`, `queued_for_peer`, active unacknowledged `require_ack` leases, or active sessions.
- Two-phase crash-safe archiving seals and `fsync`s monthly partitions before deleting archived IDs from `bbolt` and running `bbolt.Compact`, ensuring zero message loss across abrupt crashes.
- `internal/storage/tiered/` merges active `bbolt` state with time-pruned archive partitions transparently across read-only operations (`POST /query` `messages`/`threads`/`summary`, `GET /messages/{id}`, `register` `include_recent_messages`, and CLI `query`/`messages`/`unread`) when `storage.archive.include_in_queries` or per-request `include_archive` is enabled, enforces terminal immutability on `wait`/`revoke`/`ack`, and degrades cleanly to the active set with zero errors when archive files are deleted from disk.
- `agentelegraph archive status`, `agentelegraph archive run`, `agentelegraph archive export`, and `agentelegraph archive purge` provide downstream-agnostic inspection, manual compaction, idempotent CloudEvents 1.0 / JSONL export (preserving original UUIDv7 `id` and RFC 3339ns UTC `time` with `--include-body`/`--redact-body`), and safe partition deletion.
- Plan `18` integration swaps the Go daemon's default store to `TieredStore(BboltStore, ArchiveReader)`, passes `federation-nspawn-go` chaos recovery with `bbolt` + JetStream FileStorage, and retires runtime `internal/storage/sqlite/`.

### Check

- `go test -race ./...` passes `internal/storage/bbolt/`, `internal/storage/migrate/`, `internal/storage/archive/`, `internal/storage/tiered/`, and `internal/core/retention/` unit, contract, `SIGKILL` crash, and `pgregory.net/rapid` differential suites.
- `nix flake check` passes Go builds (`CGO_ENABLED=0`), schema validation, and Nix module assertions for `services.agentelegraph.storage.archive.*`.
- `nix build .#legacyPackages.aarch64-linux.tests.federation-nspawn-go --no-link --print-build-logs` passes all six chaos scenarios including `SIGKILL` crash recovery over `bbolt` + JetStream FileStorage.
- End-to-end archive lifecycle test archives terminal messages, verifies merged `query` / `GET /messages/{id}` results, verifies `revoke` / `ack` immutability errors, exports deterministic CloudEvents 1.0 NDJSON validated against `schemas/events/v1/`, runs `archive purge --all --yes`, and verifies active queries continue with zero errors.

## Scope boundaries

### Non-Goals

- **External stdio JSON-RPC storage plugins:** Owned by [08 Storage plugins](../08%20Storage%20plugins/_0-overview.md).
- **Embedded NATS JetStream federation, `tsnet`, MCP server, CLI hooks, and Rust cutover gate:** Owned by [18 Go single-binary rewrite with NATS, tsnet, and event log](../18%20Go%20single-binary%20rewrite%20with%20NATS,%20tsnet,%20and%20event%20log/_0-overview.md).
- **External audit database adapters, remote object-storage uploaders (S3/GCS), or consumer-specific ingestion schemas:** The archive store and `archive export` remain strictly local and downstream-agnostic.
- **Archiving live or non-terminal broker state:** Active sessions, `pending` or `queued_for_peer` messages, and unacknowledged `require_ack` leases remain exclusively in the active `bbolt` store.

### Rabbit Holes

> [!WARNING]
> Do not delete archived records from `bbolt` before the destination archive partition and its manifest have been written to a temp file, `fsync`ed, and atomically renamed into place; reversing that order turns a mid-archive crash into permanent message loss.
> Do not assume deleting keys from `bbolt` shrinks the file on disk; `bbolt` keeps freed pages in its internal freelist until `bbolt.Compact` rewrites active pages into a fresh file and atomically swaps it in.
> Do not scan every monthly archive file on every `POST /query` call; prune partitions using `YYYY-MM.meta.json` (`min_created_at`, `max_created_at`, `min_id`, `max_id`) before opening `zstd` streams, and skip archive reads completely when `include_archive` is `false` or when filters request only live states (`pending`, `queued_for_peer`).
> Do not modify shared `config/defaults.yaml` or `config/schema.yaml` while Rust coexistence is active; place `storage.archive` keys in `config/go-extensions.{yaml,schema.yaml}` so Rust's `#[serde(deny_unknown_fields)]` stays green.
> Do not pull a Turing-complete or heavy protobuf-backed expression runtime into the `< 10 ms` CLI/hook binary when a schema-validated declarative rule list covers every practical time, size, count, session, and thread policy.

## Architecture and domains

```mermaid
flowchart LR
  D1["01 Active bbolt store & SQLite migration"] --> D2["02 Retention policy & archive engine"]
  D2 --> D3["03 Transparent querying & archive CLI"]
  D1 --> D4["04 Plan 18 integration & SQLite retirement"]
  D3 --> D4
```

| Domain | Owns | Overview |
| --- | --- | --- |
| 01 Active bbolt store and SQLite migration | `internal/storage/bbolt/` (`BrokerStore` over `bbolt`), `internal/storage/migrate/` (`broker.sqlite3` `0001`–`0017` importer), and `rapid` differential + `SIGKILL` + `Compact` verification | [01 Active bbolt store and SQLite migration](01%20Active%20bbolt%20store%20and%20SQLite%20migration/_0-overview.md) |
| 02 Retention policy and archive engine | `storage.archive` config/schema, pure `internal/core/retention/` eligibility & watermark evaluator, and crash-safe monthly `zstd` NDJSON archive writer + `bbolt.Compact` sweeper | [02 Retention policy and archive engine](02%20Retention%20policy%20and%20archive%20engine/_0-overview.md) |
| 03 Transparent querying and archive CLI | `internal/storage/tiered/` merged read path (`include_archive`, partition pruning, immutability, graceful deletion) and `agentelegraph archive {status,run,export,purge}` | [03 Transparent querying and archive CLI](03%20Transparent%20querying%20and%20archive%20CLI/_0-overview.md) |
| 04 Plan 18 integration and SQLite retirement | Go daemon wiring, Nix module `storage.archive` options, `federation-nspawn-go` `bbolt` chaos parity, docs, and retiring runtime `internal/storage/sqlite/` | [04 Plan 18 integration and SQLite retirement](04%20Plan%2018%20integration%20and%20SQLite%20retirement/_0-overview.md) |

- **Settled ADRs, open design trade-offs, and reuse-ladder verification:** [`_1-decisions.md`](_1-decisions.md)
