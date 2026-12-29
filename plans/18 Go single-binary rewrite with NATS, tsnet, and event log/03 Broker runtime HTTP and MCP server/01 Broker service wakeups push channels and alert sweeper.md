---
state: implemented
needs:
  - pure-go-sqlite-store-and-0001-0017-migration-parity
  - cloudevents-schema-catalog-and-redaction-invariants
touches:
  - internal/broker/
  - internal/channels/
observed-commit: a30e16b
---

# Broker service wakeups push channels and alert sweeper

## Observed state

`src/broker/` and `src/channels/mod.rs` implement `BrokerService`, `WakeupHub`, `PushChannelRegistry`, `WakeRunner`, `AlertSweeper`, `Clock`, and `StaticIdentities` in Rust over `tokio`.
No Go broker runtime or push-channel registry exists.

## Desired state

- `internal/broker/` implements `BrokerService` with injectable `Clock`, supervised goroutine lifecycle (`context.Context` + `sync.WaitGroup` draining cleanly on shutdown), `StaticIdentities` secret resolution from env/file sources, and unified `notifyLocalArrival` fan-out across `WakeupHub`, `PushChannelRegistry`, and `WakeRunner`.
- `WakeupHub` supports concurrent parked `wait` listeners (`0` drain, `> 0` bounded, `-1` unbounded), correlated `wait_reply_seconds` waits, scoped and `--all` waiter cancellation, and graceful `broker_restarting: true` drain notifications on shutdown.
- `internal/channels/` implements `PushChannelRegistry` with monotonic `registrationID` and owning `mcpSessionID` tracking (preventing TOCTOU eviction of replacement peers), supporting `ClaudeMcpChannel` (`notifications/claude/channel`, advertising experimental `claude/channel`), reserved `AntigravityMcpChannel`, and non-blocking bounded `LocalEventBridge`.
- `WakeRunner` executes operator-configured `wake_command` argv directly (`exec.CommandContext`, never a shell), honoring `wake_cooldown_seconds`, `wake_timeout_seconds`, and `wake_working_dir`, while `AlertSweeper` claims due `unread_timeout_alert` and `ack_expiry_alert` batches atomically and every authoritative state mutation dispatches typed `[]DomainEvent`s to the configured `EventDispatcher`.

### Check

- `go test -race ./internal/broker/... ./internal/channels/...` covers register/takeover/auth, send/idempotency/broadcast/policy, parked wait cancellation and `broker_restarting`, `wait_reply_seconds`, `ack` leases and redelivery, `unread_timeout`/`ack_expiry` sweeps on fake clocks, `wake_command` cooldown/timeout, and TOCTOU-safe push channel replacement.

## Transition

1. Implement `Clock`, `WakeupHub`, `StaticIdentities`, and `WakeRunner` in `internal/broker/` and `PushChannelRegistry` in `internal/channels/`.
2. Wire `BrokerService` operations (`Register`, `Send`, `Wait`, `Revoke`, `Ack`, `Query`, `GetMessage`, `CancelWaiters`, `PruneExpired`) over `BrokerStore`, calling `EventDispatcher` after each committed transition.
3. Port broker and push-channel unit tests mirroring `src/broker/tests/` and `src/channels/mod.rs`.
