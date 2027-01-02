---
state: implemented
needs:
  - core-channels-and-storage-dead-code-removal
touches:
  - internal/core/message.go
  - internal/core/state.go
  - internal/core/state_test.go
  - internal/storage/memory.go
  - internal/storage/store.go
  - internal/storage/contract_test.go
  - internal/storage/bbolt/codec.go
  - internal/storage/bbolt/store.go
  - internal/storage/bbolt/store_test.go
  - internal/storage/bbolt/messages.go
  - internal/storage/bbolt/sessions.go
  - internal/storage/bbolt/federation.go
  - internal/storage/bbolt/maintenance.go
  - internal/storage/archive/manifest.go
  - internal/storage/archive/export.go
  - internal/storage/archive/export_test.go
  - internal/storage/tiered/tiered.go
  - internal/storage/tiered/tiered_test.go
observed-commit: d4dd0e8
---

# Storage codec indexing and TieredStore consolidation

## Observed state

`InMemoryStore` (945 LOC) and `BboltStore` (1,200 LOC) duplicate domain state mutations and perform `O(N)` full-state cloning on writes, `bucketFederationIndex` is populated in `bbolt` without being queried for lookups, three parallel 28-field `MessageRecord` JSON codecs (~500 LOC) exist across `core`/`bbolt`/`archive`, and `TieredStore` writes 23 boilerplate pass-through methods wrapping `s.active`.

## Desired state

- `InMemoryStore` and `BboltStore` delegate shared domain mutations to one common engine without `O(N)` full-state cloning on every write while preserving transactional rollback on `bbolt` commit failure.
- `BboltStore` uses `bucketFederationIndex` for `O(1)` `(origin_node, envelope_id)` federation lookups instead of scanning all messages (keeping on-disk `format_version: 1` compatibility intact).
- One canonical versioned `MessageRecord` JSON v1 codec in `internal/core/message.go` replaces the duplicated 28-field DTO encoders/decoders across `internal/storage/bbolt/codec.go` and `internal/storage/archive/manifest.go` (preserving `core` ← `storage` import direction).
- `TieredStore` embeds `storage.BrokerStore` directly, overriding only archive-aware read and terminal-immutability methods and deleting the 23 pass-through wrappers.

### Check

- `go test -race ./internal/storage/... ./internal/broker/... ./internal/natsfed/...` passes the full `pgregory.net/rapid` differential property suite (`bbolt_differential_test.go`), crash-recovery tests, archive round-trip tests, and `TieredStore` contract tests.
- Existing `format_version: 1` `bbolt` fixtures and monthly `.ndjson.zst` archives decode identically before and after codec consolidation.

## Transition

1. Promote the canonical `MessageRecord` JSON v1 DTO and codec helpers in `internal/core/message.go` (keeping `internal/core` free of `internal/storage` imports) and switch `internal/storage/bbolt/codec.go` and `internal/storage/archive/{manifest,writer,export}.go` to use them with byte-for-byte format compatibility.
2. Wire `bucketFederationIndex` lookups in `internal/storage/bbolt/federation.go` (falling back safely if an existing v1 database lacks an index entry and rebuilding on open).
3. Consolidate shared domain mutations between `InMemoryStore` and `BboltStore` with targeted delta updates instead of `O(N)` state cloning on writes.
4. Embed `storage.BrokerStore` inside `TieredStore` (`internal/storage/tiered/tiered.go`), delete the 23 pass-through wrappers, and verify differential property parity.
