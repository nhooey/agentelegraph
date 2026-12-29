---
state: implemented
needs:
  - daemon-wiring-and-nspawn-chaos-bbolt-parity
  - retire-runtime-sqlite-store
---

# Plan 18 integration and SQLite retirement

Wire `TieredStore(BboltStore, ArchiveReader)` as the Go daemon's default storage backend, expose Nix module `storage.archive` options, verify `federation-nspawn-go` `SIGKILL` chaos recovery over `bbolt` + JetStream FileStorage, and retire the ~3,800-line runtime `internal/storage/sqlite/` package.

## Desired state

- The Go daemon instantiates `TieredStore(BboltStore, ArchiveReader)` by default behind `storage.BrokerStore`, runs the background archive sweeper on `storage.archive.sweep_interval`, and exposes `services.agentelegraph.storage.archive.*` options across Nix modules.
- `tests/nspawn/federation_chaos.py` passes all six kernel fault-injection scenarios against `agentelegraph-go` backed by `bbolt` + embedded NATS JetStream FileStorage, including Scenario 5 `SIGKILL` crash durability.
- Runtime `internal/storage/sqlite/` is removed cleanly, leaving `modernc.org/sqlite` confined exclusively to `internal/storage/migrate/` for one-time `broker.sqlite3` upgrades.

### Check

- `go test -race ./...`, `nix flake check`, and `nix build .#legacyPackages.aarch64-linux.tests.federation-nspawn-go --no-link --print-build-logs` pass with zero runtime references to `internal/storage/sqlite/`.

## Scope boundaries

### Non-Goals

- Retiring the Rust `Cargo.toml` / `src/` codebase or flipping `packages.<system>.agentelegraph` (owned by Plan `18`'s `go-cutover-and-rust-retirement-gate` and `flip-default-package-and-retire-rust-toolchain`).

## Leaf split

- `01 Daemon wiring and nspawn chaos bbolt parity.md`: switch Go daemon wiring to `TieredStore(BboltStore, ArchiveReader)`, add Nix `storage.archive` options, verify `federation-nspawn-go` `bbolt` chaos parity, and write `docs/storage-and-archive.md`.
- `02 Retire runtime SQLite store.md`: delete runtime `internal/storage/sqlite/` once `BboltStore` passes all `rapid` differential, dual-binary conformance, and `federation-nspawn-go` checks.
