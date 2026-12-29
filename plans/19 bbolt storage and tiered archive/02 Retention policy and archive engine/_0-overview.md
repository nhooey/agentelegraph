---
state: implemented
needs:
  - retention-policy-config-and-pure-evaluator
  - partitioned-archive-writer-and-compaction-sweeper
---

# Retention policy and archive engine

Bound active `bbolt` storage with a flexible, schema-validated retention policy and a crash-safe two-phase archival sweeper that seals eligible terminal messages into monthly compressed partitions before removing them from `bbolt` and reclaiming freelist space.

## Desired state

- `storage.archive` configuration in `config/go-extensions.{yaml,schema.yaml}` ships practical defaults (`min_age: 24h`, `max_age: 30d`, `max_active_bytes: 64MiB`, `max_active_messages: 50000`, `target_ratio: 0.8`, `mode: "any"`, `include_in_queries: true`), supports optional declarative `rules:`, and fails fast on config load for any invalid threshold, duration, or rule syntax.
- Pure `internal/core/retention/` selects only strictly terminal messages (`delivered` with no active unacknowledged `require_ack` lease, or `revoked`), ordering oldest terminal messages first under watermark pressure and never touching `pending`, `queued_for_peer`, active `require_ack` leases, or active sessions.
- `internal/storage/archive/` writes monthly partitions (`archive/YYYY-MM.ndjson.zst` + `archive/YYYY-MM.meta.json`, `0o700`/`0o600`) using a strict two-phase commit (seal + `fsync` + atomic rename first, then delete archived IDs from `bbolt`, then trigger `bbolt.Compact`) so crashes never lose messages.

### Check

- `go test -race ./internal/config/... ./internal/core/retention/... ./internal/storage/archive/...` passes schema validation, pure retention eligibility and watermark ordering tests, two-phase crash-injection recovery tests, `0o700`/`0o600` permission checks, and `bbolt.Compact` reclamation tests.

## Scope boundaries

### Non-Goals

- Merging archive partitions into read queries or implementing `archive export`/`purge` CLI commands (owned by `transparent-querying-and-archive-cli-goal`).
- Deleting runtime `internal/storage/sqlite/` or modifying NixOS `systemd-nspawn` harnesses (owned by `plan-18-integration-and-sqlite-retirement-goal`).

## Leaf split

- `01 Retention policy config and pure evaluator.md`: `storage.archive` schema/defaults in `config/go-extensions.{yaml,schema.yaml}`, config validation, and pure `internal/core/retention/` eligibility and watermark planner.
- `02 Partitioned archive writer and compaction sweeper.md`: crash-safe monthly `zstd` NDJSON partition writer, `YYYY-MM.meta.json` sidecar manifest, two-phase `bbolt` pruning, and background compaction sweeper.
