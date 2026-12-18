---
state: proposed
needs:
  - 05 Unread timeout alerts/goal
touches:
  - Cargo.toml
  - Cargo.lock
  - tests/formal_models.rs
observed-commit: 9c9f6b6
---

# Embedded stateright protocol model checks

## Observed state

Three concurrency-critical broker protocols rely on unit and integration tests that explore only specific interleavings:

- **Wakeup & wait lifecycle:** concurrent interactions among `WakeupHub`, `wait` / `wait_for_message`, `send` / `send_message`, graceful `broker_restarting` notifications, and `DELETE /mcp` session teardown.
- **Unread timeout alerts:** concurrent sweeper ticks, `send`, `wait` delivery, `revoke`, and broker restarts around `claim_due_unread_alerts` and synthetic alert delivery.
- **MCP session persistence:** `Mcp-Session-Id` persistence in SQLite (`migrations/0005_mcp_sessions.sql`), client reconnect after broker restart, and explicit `DELETE /mcp` teardown.

Subtle race conditions (lost wakeups, deadlocked waiters, duplicate alerts, self-sustaining alert loops, or resurrected deleted MCP sessions) can slip past hand-written async tests.

## Desired state

- `stateright` is added to `[dev-dependencies]` in `Cargo.toml` so formal model checks run natively inside `cargo test` with zero external runtimes.
- `tests/formal_models.rs` implements three compact, exhaustive BFS `stateright::Model` checks:
  - **Wakeup & restart model:** proves zero lost wakeups and zero deadlocks across arbitrary interleavings of `wait` registration, `send` enqueue + notify, `broker_restarting` broadcast, waiter cancellation, and `DELETE /mcp`.
  - **Unread alert and ack-lease model:** proves every pending message triggers at most one unread alert across concurrent sweeper ticks, `wait` drains, `revoke`, and restarts, proves zero synthetic alert notifications can schedule further alerts (no infinite alert loops), and optionally verifies Plan `12`'s `max_delivery_attempts` redelivery cap when ack leases are landed.
  - **MCP session persistence model:** proves `Mcp-Session-Id` restore across broker restarts preserves bound session identity while `DELETE /mcp` permanently invalidates the session and prevents stale resurrection.
- Every model finishes exhaustive exploration in under a few seconds inside `cargo test` and prints a minimal counterexample trace if a future protocol change violates an invariant.

## Transition

- Add `stateright` to `[dev-dependencies]` in `Cargo.toml` and update `Cargo.lock`.
- Create `tests/formal_models.rs` defining the three compact `stateright::Model` state machines and safety/liveness properties (`Property::always`, `Property::eventually`, `Property::sometimes`).
- Verify each model catches a temporarily injected bug (for example, omitting a wakeup notify or skipping `unread_alert_sent_at` claim) with a readable counterexample, then restore the valid model.
- Run `cargo test --test formal_models` and `nix flake check` to confirm fast, deterministic offline execution.
