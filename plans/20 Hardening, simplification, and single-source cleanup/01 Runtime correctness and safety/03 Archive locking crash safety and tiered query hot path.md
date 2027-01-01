---
state: implemented
touches:
  - internal/storage/archive/sweeper.go
  - internal/storage/archive/writer.go
  - internal/storage/archive/manifest.go
  - internal/storage/archive/archive_test.go
  - internal/storage/bbolt/maintenance.go
  - internal/core/retention/evaluator.go
  - internal/core/retention/evaluator_test.go
  - internal/storage/tiered/tiered.go
  - internal/storage/tiered/tiered_test.go
  - internal/broker/send_delivery.go
  - internal/broker/service.go
  - internal/broker/tiered_hotpath_test.go
observed-commit: d4dd0e8
---

# Archive locking crash safety and tiered query hot path

## Observed state

`archive.Sweeper` reads and deletes active messages outside `BrokerService.storeMu` (risking deletion of concurrent post-delivery `ack` or `resolved_outbound` updates), writes colliding `.tmp` paths, trusts stale `.meta.json` manifests after crashes between `.ndjson.zst` and `.meta.json` renames, and compares raw `bbolt` file size (including freelist) against logical payload bytes.
Meanwhile, `TieredStore.ListMessages` decompresses every archive partition under global `BrokerService.storeMu.Lock()`, stalling hot paths such as `wait_reply_seconds` timeouts.

## Desired state

- `archive.Sweeper` synchronizes its selection and deletion phases with `BrokerService` (or verifies unchanged terminal record state atomically inside the delete transaction) so concurrent post-delivery `ack` or `resolved_outbound` updates are never lost.
- `internal/storage/archive/writer.go` and `manifest.go` write temporary files with `os.CreateTemp`, and manifest loading detects size mismatch between `.ndjson.zst` and `CompressedBytes` to rebuild crash-torn manifests automatically.
- `internal/core/retention/evaluator.go` and `archive.Sweeper` evaluate size watermarks against logical active payload bytes rather than raw `bbolt` file size with freelist pages.
- `TieredStore.ListMessagesWithArchive` bypasses archive decompression whenever the query targets strictly non-terminal (`pending`) states (including `wait_reply_seconds` timeouts) and executes archive decompression outside `BrokerService.storeMu.Lock()`.

### Check

- `go test -race ./internal/storage/archive/... ./internal/storage/tiered/... ./internal/core/retention/... ./internal/broker/...` passes tests for concurrent sweep-vs-ack safety, crash-torn `.ndjson.zst`/`.meta.json` recovery, parallel temp-file isolation, freelist-immune watermark math, and zero archive decompression on pending-only queries.

## Transition

1. Switch archive temp writes in `internal/storage/archive/writer.go` and `manifest.go` to `os.CreateTemp` and add `CompressedBytes`-vs-file-size stale-manifest detection and rebuild.
2. Synchronize `Sweeper` with `BrokerService` locking or atomic compare-and-delete verification and align `ActiveStats.TotalBytes` with logical payload bytes in `internal/core/retention/evaluator.go`.
3. Add a pending-only fast path in `internal/storage/tiered/tiered.go` and move archive partition reads outside `BrokerService.storeMu.Lock()` in `internal/broker/service.go` and `internal/broker/send_delivery.go`.
4. Add targeted concurrency, crash-recovery, watermark, and hot-path regression tests.
