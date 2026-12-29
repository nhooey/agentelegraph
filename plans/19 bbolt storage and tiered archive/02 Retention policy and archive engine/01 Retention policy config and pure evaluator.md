---
state: implemented
touches:
  - config/go-extensions.yaml
  - config/go-extensions.schema.yaml
  - internal/config/archive.go
  - internal/config/loader.go
  - internal/config/model.go
  - internal/config/validate.go
  - internal/core/retention/
observed-commit: 6209446
---

# Retention policy config and pure evaluator

## Observed state

`config/go-extensions.yaml` and `config/go-extensions.schema.yaml` define only `event_log` settings with no `storage.archive`, `storage.bbolt_path`, or `storage.auto_migrate_sqlite` keys, `internal/config/loader.go`'s `mergeSchemaDocs` shallow-overwrites `$defs[k]` (which would clobber `$defs.StorageConfig` and its `additionalProperties: false` fields), and `internal/core/` has no retention eligibility or watermark planner.

## Desired state

- `internal/config/loader.go`'s `mergeSchemaDocs` deep-merges `$defs.<Name>.properties` so `config/go-extensions.schema.yaml` extends `$defs.StorageConfig` cleanly without dropping `db_path`, `busy_timeout_ms`, or `synchronous` or weakening `additionalProperties: false`, leaving `config/defaults.yaml` and `config/schema.yaml` untouched for Rust coexistence.
- `config/go-extensions.yaml` and `config/go-extensions.schema.yaml` define `storage.bbolt_path` (`"~/.local/share/agentelegraph/broker.bbolt"`), `storage.auto_migrate_sqlite` (`false` default), and `storage.archive` with shipped defaults (`enabled: true`, `dir: "~/.local/share/agentelegraph/archive"`, `include_in_queries: true`, `min_age: "24h"`, `max_age: "30d"`, `max_active_bytes: 67108864`, `max_active_messages: 50000`, `target_ratio: 0.8`, `mode: "any"`, `sweep_interval: "1h"`, `compact_after_archive: true`, `compact_min_reclaim_ratio: 0.25`, and optional ordered `rules: [{when_age, when_size_bytes, when_count, match_session, match_thread}]`), wired into `internal/config/model.go` and `internal/config/validate.go`.
- `internal/config/archive.go` parses and validates `storage.archive` at startup—supporting day suffixes (`d`, such as `"30d"`) alongside standard Go `time.ParseDuration` units (which stop at `h`)—and rejects `min_age > max_age`, out-of-range `target_ratio` (`<= 0` or `>= 1`), unknown `mode` values (outside `"any"` / `"all"`), invalid durations, or invalid glob patterns in `rules` before the daemon opens storage.
- `internal/core/retention/` provides pure, deterministic eligibility and selection functions:
  - Only terminal messages (`DeliveryStateDelivered` with either `!RequireAck` or terminal `AckState` in `{finished, failed}`, or `DeliveryStateRevoked`) older than `min_age` are eligible; `pending`, `queued_for_peer`, active unacknowledged `require_ack` leases, and active sessions are unconditionally excluded.
  - Time (`max_age`) and active-set watermarks (`max_active_bytes`, `max_active_messages`) combine according to `mode` (`"any"` archives when any condition triggers; `"all"` requires both age and size/count pressure), draining oldest terminal messages (`CreatedAt ASC, ID ASC`) until active bytes and counts fall below `target_ratio` of their watermarks.
  - Optional `rules:` evaluate top-to-bottom in linear time against message metadata (`FromSession`, `ToSession`, `ThreadID`, age, active bytes/count) while still enforcing the `min_age` safety floor and terminal-only invariant.

### Check

- `go test -race ./internal/config/... ./internal/core/retention/...` passes Draft 2020-12 schema validation, fail-fast invalid-config rejection tests, `mode: "any"` vs. `"all"` matrix tests, `target_ratio` watermark-drain ordering tests, and non-terminal safety-invariant tests.

## Transition

1. Update `mergeSchemaDocs` in `internal/config/loader.go` to deep-merge `$defs.<Name>.properties` and add `storage.bbolt_path`, `storage.auto_migrate_sqlite`, and `storage.archive` defaults and Draft 2020-12 schema definitions to `config/go-extensions.yaml` and `config/go-extensions.schema.yaml` (keeping shared `config/defaults.yaml` and `config/schema.yaml` untouched during Rust coexistence).
2. Wire the storage coexistence structs into `internal/config/model.go` and `internal/config/validate.go`, and implement strict day-suffix (`d`) duration, watermark, and glob-rule config validation in `internal/config/archive.go`.
3. Implement pure terminal-eligibility classification, watermark planning, and ordered rule evaluation in `internal/core/retention/` with table-driven unit tests.
