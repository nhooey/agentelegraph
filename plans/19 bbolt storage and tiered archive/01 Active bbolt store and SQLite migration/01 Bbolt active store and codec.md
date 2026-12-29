---
state: implemented
touches:
  - go.mod
  - go.sum
  - internal/storage/bbolt/
  - internal/storage/contract_test.go
observed-commit: 681c256
---

# Bbolt active store and codec

## Observed state

`internal/storage/` implements `BrokerStore` only with `InMemoryStore` (`internal/storage/memory.go`) and `SqliteStore` (`internal/storage/sqlite/`, ~3,800 non-test lines).
`go.mod` does not depend on `go.etcd.io/bbolt`, and `internal/storage/contract_test.go` does not exercise a `bbolt` backend.

## Desired state

- `go.mod` pins `go.etcd.io/bbolt` `v1.4.4` (`CGO_ENABLED=0` compatible, MIT) and `internal/storage/bbolt/` implements `storage.BrokerStore` completely.
- `bbolt.Open(path, 0o600, opts)` creates parent directories with `0o700`, initializes buckets `meta` (schema `format_version`, monotonic `next_message_id` sequence), `sessions`, `session_secrets`, `messages` (8-byte big-endian `MessageId` keys for ordered cursor scans), `mcp_sessions`, and `federation_index` (`<origin_node>\x00<envelope_id> -> MessageId`), and loads active state into pure `core.BrokerState` on open.
- Every mutating `BrokerStore` operation computes the pure transition on `core.BrokerState`, persists the exact changed keys inside a single atomic `(*bbolt.DB).Update` transaction, and publishes the resulting `core.BrokerState` snapshot only after `Update` commits.
- Read-only `BrokerStore` operations (`ListSessions`, `GetSession`, `VerifySessionSecret`, `ListMessages`, `GetMessage`, `Query`, `CallerAwareness`) serve deterministically from the synchronized `core.BrokerState` snapshot with zero SQL translation.
- `BboltStore` exposes `Compact(txMaxSize int64) error` (rewriting active pages into a `0o600` temp file via `bbolt.Compact`, `fsync`ing, and atomically swapping it into place under an exclusive store lock) and `WriteSnapshot(w io.Writer) (int64, error)` (streaming a consistent online backup via `(*bbolt.DB).View` + `(*bbolt.Tx).WriteTo`).
- `internal/storage/contract_test.go` executes the full shared `BrokerStore` contract suite against `InMemoryStore` and `BboltStore` with identical pass results.

### Check

- `go test -race ./internal/storage/bbolt/... ./internal/storage -run TestContract` passes all `BrokerStore` contract tests, file-permission checks (`0o700`/`0o600`), reopen persistence tests, `Compact` space-reclamation checks, and `WriteSnapshot` restore checks.

## Transition

1. Add `go.etcd.io/bbolt` `v1.4.4` to `go.mod` and define versioned persistence DTOs and deterministic codec helpers in `internal/storage/bbolt/codec.go`.
2. Implement bucket initialization, startup hydration into `core.BrokerState`, and atomic write-through mutations in `internal/storage/bbolt/store.go` covering sessions, messages, alerts, `mcp_sessions`, and federated deduplication primitives.
3. Implement `Compact` and `WriteSnapshot` in `internal/storage/bbolt/maintenance.go` with strict `0o700`/`0o600` permissions and atomic temp-file swap.
4. Register `BboltStore` in `internal/storage/contract_test.go` and verify full parity with `InMemoryStore`.
