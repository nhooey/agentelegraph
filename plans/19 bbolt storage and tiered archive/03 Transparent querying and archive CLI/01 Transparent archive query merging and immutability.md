---
state: implemented
needs:
  - partitioned-archive-writer-and-compaction-sweeper
touches:
  - internal/core/errors.go
  - internal/core/query/archive.go
  - internal/storage/tiered/
observed-commit: 6209446
---

# Transparent archive query merging and immutability

## Observed state

`internal/core/query/` evaluates `POST /query` exclusively against active in-memory/SQLite rows with no `include_archive` toggle, and `internal/core/errors.go` has no domain error classifying read-only archived mutations.

## Desired state

- `internal/core/query/archive.go` extends query parameters with an optional `IncludeArchive *bool` flag (overriding `storage.archive.include_in_queries` per request across `POST /query`, `GET /messages/{id}`, `agentelegraph query`, `agentelegraph messages`, and `agentelegraph unread`) while preserving wire compatibility when omitted.
- `internal/storage/tiered/` implements `storage.BrokerStore` by composing `BboltStore` (active set) with `archive.Reader` (monthly `YYYY-MM.ndjson.zst` partitions):
  - Read-only operations (`Query` views `messages`/`threads`/`summary`, `ListMessages`, `GetMessage`, and `register` `include_recent_messages`) merge active `bbolt` records with matching archived records deduplicated by `MessageId`, pruning partitions via `YYYY-MM.meta.json` (`created_after`/`created_before`, `since_id`, `message_id`) and skipping archive I/O completely when `include_archive` resolves to `false` or filters request only live delivery states (`pending`, `queued_for_peer`).
  - Mutating operations enforce terminal immutability: `DrainUnread` and `DrainMatchingReply` (`wait`) consult only active `bbolt`; `RevokeMessage` and `AckMessage` targeting an archived `MessageId` return clean typed domain errors (`ErrCodeMessageNotRevocable` / `ErrCodeArchivedReadOnly`) rather than `ErrCodeUnknownMessage` or panics.
  - Missing archive directories or deleted monthly partition files (`os.ErrNotExist`) produce zero daemon errors, causing `TieredStore` to degrade gracefully to remaining partitions plus the active `bbolt` set.

### Check

- `go test -race ./internal/core/query/... ./internal/storage/tiered/...` verifies merged `messages`/`threads`/`summary` query equivalence against an unarchived reference `InMemoryStore`, confirms unrelated months are never opened during time-bounded queries, verifies `wait`/`revoke`/`ack` immutability semantics, and asserts zero errors when archive files are deleted live between queries.

## Transition

1. Add `ErrCodeArchivedReadOnly` to `internal/core/errors.go` and the optional `IncludeArchive *bool` parameter to `internal/core/query/archive.go`.
2. Implement manifest-pruned `archive.Reader` and `TieredStore` in `internal/storage/tiered/` wrapping `BboltStore` with deduplicated read merging and graceful `os.ErrNotExist` handling.
3. Add merged-query parity, partition-pruning, immutability, and live-deletion resilience tests in `internal/storage/tiered/tiered_test.go`.
