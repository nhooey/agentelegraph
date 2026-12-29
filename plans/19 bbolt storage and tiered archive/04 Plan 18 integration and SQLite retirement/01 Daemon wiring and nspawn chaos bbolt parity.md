---
state: implemented
needs:
  - one-time-sqlite-to-bbolt-migration
  - archive-status-run-export-and-purge-cli
touches:
  - internal/server/
  - cmd/agentelegraph/serve.go
  - nix/modules/common-options.nix
  - dev/checks/modules.nix
  - tests/nspawn/federation_chaos.py
  - docs/storage-and-archive.md
observed-commit: 6209446
---

# Daemon wiring and nspawn chaos bbolt parity

## Observed state

Plan `18`'s Nix module options and `tests/nspawn/federation_chaos.py` assume a runtime `SqliteStore` (`broker.sqlite3`) with no `storage.archive` Nix options or `bbolt` crash-recovery verification.

## Desired state

- `nix/modules/common-options.nix` and `dev/checks/modules.nix` expose validated `storage.archive` options (`enabled`, `dir`, `includeInQueries`, `minAge`, `maxAge`, `maxActiveBytes`, `maxActiveMessages`, `targetRatio`, `mode`, `rules`, `sweepInterval`, `compactAfterArchive`) and `storage.autoMigrateSqlite` across Home Manager, `nix-darwin`, and NixOS modules.
- Go daemon startup opens `TieredStore(BboltStore, ArchiveReader)` behind `storage.BrokerStore`, runs the background archive sweeper when `storage.archive.enabled` is `true`, and cleanly coordinates with Plan `18`'s `02/02` (`rapid` differential suite) and `07/02` (`federation-nspawn-go`).
- `tests/nspawn/federation_chaos.py` Scenario 5 (`SIGKILL` crash recovery) verifies full durability across `broker.bbolt` + embedded NATS JetStream FileStorage under `transport = "nats"` without touching Rust's `transport = "http"` `federation-nspawn` test.
- `docs/storage-and-archive.md` documents the `bbolt` active store, one-time `migrate-sqlite` upgrade, `storage.archive` retention policies, transparent `include_archive` querying, and downstream-agnostic `archive export` + `archive purge` workflows.

### Check

- `nix flake check` passes all Home Manager, Darwin, and NixOS module checks for `storage.archive.*`.
- `nix build .#legacyPackages.aarch64-linux.tests.federation-nspawn-go --no-link --print-build-logs` passes all six chaos scenarios backed by `bbolt` while Rust `federation-nspawn` remains green.

## Transition

1. Add `storage.archive` and `storage.autoMigrateSqlite` options to `nix/modules/common-options.nix` and module evaluation tests to `dev/checks/modules.nix`.
2. Switch the Go daemon's default store initialization to `TieredStore(BboltStore, ArchiveReader)` with background archive sweeping and verify `tests/nspawn/federation_chaos.py` Scenario 5 over `broker.bbolt`.
3. Author `docs/storage-and-archive.md` covering migration, retention tuning, transparent archive reads, export, and purge.
