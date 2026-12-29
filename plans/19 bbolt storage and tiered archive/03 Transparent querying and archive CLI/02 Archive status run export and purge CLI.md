---
state: implemented
needs:
  - transparent-archive-query-merging-and-immutability
touches:
  - internal/storage/archive/export.go
  - cmd/agentelegraph/archive.go
observed-commit: 6209446
---

# Archive status run export and purge CLI

## Observed state

`cmd/agentelegraph/` has no `archive` subcommand group for inspecting partition inventory, triggering manual archival and compaction, exporting sealed history for external audit ingestion, or safely purging exported archive files.

## Desired state

- `internal/storage/archive/export.go` streams archived records ordered deterministically by `(CreatedAt ASC, MessageId ASC)` within optional `--after <ts>` / `--before <ts>` bounds in two downstream-agnostic formats:
  - `cloudevents`: CloudEvents 1.0 NDJSON via `internal/eventlog` preserving each record's original UUIDv7 `id`, RFC 3339ns UTC `time`, pinned `dataschema`, and structural secret exclusion, supporting `--include-body` or `--redact-body` (`body_bytes` + `body_sha256` only, default redacted unless opted in).
  - `jsonl`: canonical single-line JSON `MessageRecord` snapshots with optional `--include-body` / `--redact-body`.
- `cmd/agentelegraph/archive.go` exposes four operator subcommands:
  - `agentelegraph archive status [--json]`: reports active `bbolt` file size, active/terminal message counts, archive segment count, per-month date ranges, message counts, and compressed/uncompressed bytes.
  - `agentelegraph archive run [--compact] [--dry-run]`: executes an immediate retention sweep and optional `bbolt.Compact`, reporting archived counts and reclaimed bytes.
  - `agentelegraph archive export [--format cloudevents|jsonl] [--include-body|--redact-body] [--after <ts>] [--before <ts>] [--out <path>]`: streams idempotent records to stdout or a `0o600` file for handoff to any external audit or bitemporal pipeline.
  - `agentelegraph archive purge [--before <ts> | --all] --yes`: safely deletes fully enclosed monthly `.ndjson.zst` and `.meta.json` segments (refusing without `--yes` and refusing partial-month deletion unless `--before` aligns with or exceeds a segment's `max_created_at_ms`), leaving the running daemon operating cleanly against remaining segments and active `bbolt`.

### Check

- `go test -race ./internal/storage/archive/... ./cmd/agentelegraph/...` verifies `archive status --json`, `archive run --dry-run` vs. real run, `archive export --format cloudevents` Draft 2020-12 schema conformance and secret-canary zero leakage, idempotent re-export stability (identical UUIDv7 `id` and `time`), and `archive purge` safety guards (`--yes` required, zero daemon errors after purge).

## Transition

1. Implement streaming `cloudevents` and `jsonl` archive export with body-redaction and time-window filtering in `internal/storage/archive/export.go`.
2. Implement `agentelegraph archive {status,run,export,purge}` subcommands and `--include-archive` query flags in `cmd/agentelegraph/archive.go`.
3. Add end-to-end CLI tests covering archive creation, merged query, CloudEvents export validation, safe purge, and post-purge active-query continuity.
