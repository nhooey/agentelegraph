---
state: implemented
needs:
  - rapid-differential-crash-and-compaction-suite
  - daemon-wiring-and-nspawn-chaos-bbolt-parity
touches:
  - internal/storage/sqlite/
  - internal/storage/contract_test.go
observed-commit: 6209446
---

# Retire runtime SQLite store

## Observed state

`internal/storage/sqlite/` holds ~3,800 non-test lines of runtime SQLite store, query-translation, and migration code implementing `BrokerStore` over `modernc.org/sqlite`.

## Desired state

- `internal/storage/sqlite/` is removed from the Go codebase once `BboltStore` and `TieredStore` pass all `BrokerStore` contract tests, `pgregory.net/rapid` differential tests, dual-binary conformance tests, and `federation-nspawn-go` chaos scenarios.
- `modernc.org/sqlite` is imported exclusively by `internal/storage/migrate/` for one-time `broker.sqlite3` (`0001`–`0017`) upgrades and never initialized by the running daemon or `< 10 ms` CLI/hook paths.

### Check

- `go test -race ./...` and `nix flake check` pass with `internal/storage/sqlite/` deleted.
- `go list -f '{{.ImportPath}} {{.Imports}}' ./internal/...` confirms `modernc.org/sqlite` appears only in `internal/storage/migrate`.

## Transition

1. Verify `BboltStore` and `TieredStore` pass all contract, `rapid` differential, dual-binary conformance, and `federation-nspawn-go` checks.
2. Delete `internal/storage/sqlite/` and update `internal/storage/contract_test.go` references.
3. Verify `go test -race ./...`, `golangci-lint run`, and `nix flake check` pass cleanly.
