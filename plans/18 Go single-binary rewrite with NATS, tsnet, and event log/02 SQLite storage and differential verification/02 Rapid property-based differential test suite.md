---
state: dropped
superseded-by: 19 bbolt storage and tiered archive/rapid-differential-crash-and-compaction-suite
needs:
  - pure-go-sqlite-store-and-0001-0017-migration-parity
touches:
  - internal/storage/differential_test.go
  - internal/storage/differential_ops_test.go
observed-commit: a30e16b
---

# Rapid property-based differential test suite

## Observed state

`tests/integration/store_differential/` uses Rust `proptest 1` to assert lockstep parity between `InMemoryStore` and `SqliteStore` across randomized operation sequences, clock advances, and file-backed restarts, plus a `FaultyExitStore` shrinking test.
No Go property-based differential suite exists.

## Desired state

- `internal/storage/differential_test.go` uses `pgregory.net/rapid` (`v1.3.0`) to execute randomized operation sequences (`Register`, `MarkSessionExited`, `SendMessage`, `SendMessagesBatch`, `DrainUnread`, `DrainMatchingReply`, `AckMessage`, `RevokeMessage`, `Query`, `CallerAwareness`, `MarkOutboundUnreadSurfaced`, `ClaimResolvedOutboundUnreads`, `ClaimAndEnqueueDueAlerts`, `PruneExpired`, `McpSession` save/bind/delete/prune, federated mirror enqueue/ingest/receipt/ack/revoke transitions, `AdvanceClock`, and `Restart`) in lockstep against `InMemoryStore` and `SqliteStore`.
- Differential cases cover in-memory SQLite (`>= 128` cases), file-backed WAL SQLite with `synchronous=normal` and restarts (`>= 48` cases), and file-backed WAL SQLite with `synchronous=full` and restarts (`>= 8` cases).
- A deterministic `faultyExitStore` canary verifies the oracle catches divergences and shrinks failing sequences to `<= 2` operations.

### Check

- `go test -race -v -run TestDifferential ./internal/storage/...` passes all randomized property runs, regression scenarios, and the `faultyExitStore` shrinking check deterministically.

## Transition

1. Define typed operation generators and state-tracking oracle helpers in `internal/storage/differential_ops_test.go` using `pgregory.net/rapid`.
2. Implement lockstep execution and deep result/error comparison in `internal/storage/differential_test.go` across `:memory:`, `normal`+restart, and `full`+restart `SqliteStore` targets.
3. Port key regression sequences from `tests/integration/store_differential/mod.rs` and add the `faultyExitStore` deterministic shrinking canary.
