---
state: implemented
needs:
  - transparent-archive-query-merging-and-immutability
  - archive-status-run-export-and-purge-cli
---

# Transparent querying and archive CLI

Merge archived monthly partitions transparently into read-only broker queries with time-range partition pruning, enforce terminal immutability and graceful file-deletion degradation, and ship downstream-agnostic `agentelegraph archive` commands for inspection, manual archiving, idempotent export, and safe purging.

## Desired state

- `internal/storage/tiered/` wraps `BboltStore` and `archive.Reader` behind `storage.BrokerStore`, merging active and archived records seamlessly across `POST /query` (`messages`, `threads`, `summary`), `GET /messages/{id}`, `register` (`include_recent_messages`), and CLI `query`/`messages`/`unread` whenever `storage.archive.include_in_queries` or per-request `include_archive` is enabled.
- Mutating operations (`wait`, `revoke`, `ack`) treat archived records as strictly terminal and immutable, and deleting archive files from disk causes zero daemon errors while reads degrade cleanly to remaining partitions and active `bbolt` state.
- `agentelegraph archive status`, `agentelegraph archive run`, `agentelegraph archive export`, and `agentelegraph archive purge` support full local inspection, manual compaction, idempotent CloudEvents 1.0 / JSONL export for external audit pipelines, and safe post-ingest deletion.

### Check

- `go test -race ./internal/core/query/... ./internal/storage/tiered/... ./internal/storage/archive/... ./cmd/agentelegraph/...` passes merged query parity tests, partition-pruning benchmarks, immutability error tests, archive-deletion resilience tests, and CLI `status`/`run`/`export`/`purge` tests.

## Scope boundaries

### Non-Goals

- External audit database connectors, remote object-storage uploads, or consumer-specific ingestion schemas.
- Go daemon cutover wiring, NixOS `systemd-nspawn` updates, and retiring `internal/storage/sqlite/` (owned by `plan-18-integration-and-sqlite-retirement-goal`).

## Leaf split

- `01 Transparent archive query merging and immutability.md`: `include_archive` query option, `internal/storage/tiered/` merged `BrokerStore`, manifest-driven partition pruning, terminal immutability errors, and graceful degradation on missing files.
- `02 Archive status run export and purge CLI.md`: `internal/storage/archive/export.go` streaming CloudEvents 1.0 / JSONL exporter and `agentelegraph archive {status,run,export,purge}` CLI subcommands.
