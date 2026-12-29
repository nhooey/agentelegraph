---
state: implemented
needs:
  - bbolt-active-store-and-codec
touches:
  - internal/storage/bbolt_differential_test.go
  - internal/storage/bbolt_crash_test.go
observed-commit: 6209446
---

# Rapid differential crash and compaction suite

## Observed state

Plan `18`'s `02/02` leaf targets `pgregory.net/rapid` differential testing solely against `SqliteStore`, with no randomized lockstep verification, compaction verification, or subprocess `SIGKILL` crash tests for `BboltStore`.

## Desired state

- `internal/storage/bbolt_differential_test.go` uses `pgregory.net/rapid` (`v1.3.0`) to execute randomized operation sequences (`Register`, `MarkSessionExited`, `SendMessage`, `SendMessagesBatch`, `DrainUnread`, `DrainMatchingReply`, `AckMessage`, `RevokeMessage`, `Query`, `CallerAwareness`, `MarkOutboundUnreadSurfaced`, `ClaimResolvedOutboundUnreads`, `ClaimAndEnqueueDueAlerts`, `PruneExpired`, `McpSession` lifecycle, federated mirror transitions, `AdvanceClock`, `Restart`, `Compact`, and `SnapshotRestore`) in lockstep against `InMemoryStore` and `BboltStore` (`>= 128` randomized cases).
- `bbolt.Compact` operations executed mid-sequence reclaim freelist pages while preserving every active session, message, `mcp_session`, `federation_index` entry, and monotonic `next_message_id` counter.
- `internal/storage/bbolt_crash_test.go` spawns a helper subprocess performing continuous `BboltStore` writes, terminates it abruptly with `SIGKILL`, reopens `broker.bbolt`, and verifies zero corruption and 100% durability of every acknowledged write committed prior to `SIGKILL`.
- A deterministic faulty-store canary confirms the `rapid` oracle catches injected divergences and shrinks failing sequences to `<= 2` operations.

### Check

- `go test -race -v -run 'TestBboltDifferential|TestBboltCrash' ./internal/storage/...` passes all randomized property runs, compaction cycles, `Tx.WriteTo` backup restores, `SIGKILL` crash cycles, and the shrinking canary.

## Transition

1. Build shared `rapid` operation generators and deep result/error comparators in `internal/storage/bbolt_differential_test.go` exercising `InMemoryStore` vs. `BboltStore` across restarts, `Compact`, and `WriteSnapshot`.
2. Add the deterministic faulty-store shrinking canary to prove oracle sensitivity.
3. Implement the subprocess `SIGKILL` crash-durability harness in `internal/storage/bbolt_crash_test.go`.
