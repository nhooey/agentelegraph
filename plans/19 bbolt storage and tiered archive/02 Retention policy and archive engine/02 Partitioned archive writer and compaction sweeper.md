---
state: implemented
needs:
  - bbolt-active-store-and-codec
  - retention-policy-config-and-pure-evaluator
touches:
  - go.mod
  - go.sum
  - internal/storage/archive/writer.go
  - internal/storage/archive/manifest.go
  - internal/storage/archive/sweeper.go
  - internal/storage/archive/archive_test.go
observed-commit: 681c256
---

# Partitioned archive writer and compaction sweeper

## Observed state

`internal/storage/` has no archive partition writer, partition manifest format, or periodic compaction sweeper.

## Desired state

- `internal/storage/archive/writer.go` groups eligible terminal messages by UTC creation month (`YYYY-MM`), encodes each record deterministically with a deterministic UUIDv7 `id` derived from `(CreatedAt, MessageId)` via `eventlog.NewUUIDv7At` (using deterministic entropy so Phase 1 → Phase 2 crash retries and repeated `archive export` runs stay byte-idempotent), RFC 3339ns UTC `time`, full `core.MessageRecord` fields, and `archive_schema_version: 1`, and writes `archive/YYYY-MM.ndjson.zst` via `github.com/klauspost/compress/zstd` (`v1.18.7`) with `0o700` directory and `0o600` file permissions.
- When appending additional messages to an existing month partition, `writer.go` streams existing records plus incoming records deduplicated by `MessageId` (`ID ASC`) into a `0o600` temp file, `fsync`s both the `.ndjson.zst.tmp` file and its companion `YYYY-MM.meta.json.tmp` manifest, and atomically renames both into place.
- `internal/storage/archive/manifest.go` maintains `YYYY-MM.meta.json` containing `month`, `message_count`, `min_id`, `max_id`, `min_created_at_ms`, `max_created_at_ms`, `compressed_bytes`, `uncompressed_bytes`, and `sha256`, and transparently rebuilds a missing manifest by scanning its `.ndjson.zst` file.
- `internal/storage/archive/sweeper.go` executes strict two-phase archival: Phase 1 seals and `fsync`s all affected monthly partitions on disk; Phase 2 deletes only the sealed `MessageId` keys from `BboltStore` inside a single `(*bbolt.DB).Update` transaction (preserving `meta.next_message_id` monotonicity); Phase 3 triggers `BboltStore.Compact` when `compact_after_archive` is enabled and reclaimed ratio meets `compact_min_reclaim_ratio`.
- A crash between Phase 1 and Phase 2 leaves zero lost messages: the subsequent sweep deduplicates already-sealed IDs idempotently and removes them from `bbolt`.

### Check

- `go test -race ./internal/storage/archive/...` verifies `zstd` round-trip integrity, `0o700`/`0o600` permissions, `YYYY-MM.meta.json` reconstruction when deleted, simulated crash-between-Phase-1-and-Phase-2 idempotent recovery, and `bbolt.Compact` file-size reduction after archiving.

## Transition

1. Add `github.com/klauspost/compress` `v1.18.7` and implement `YYYY-MM.meta.json` manifest read/write/rebuild helpers in `internal/storage/archive/manifest.go`.
2. Implement atomic `zstd` NDJSON monthly partition sealing and deduplicated merge-write in `internal/storage/archive/writer.go`.
3. Implement the two-phase archival and `bbolt.Compact` sweeper in `internal/storage/archive/sweeper.go` with injectable clock and fault-injection hooks tested in `internal/storage/archive/archive_test.go`.
