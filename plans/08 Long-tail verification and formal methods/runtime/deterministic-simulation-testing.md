---
state: proposed
needs:
  - 02 Deterministic guardrails/goal
  - 04 Unread timeout alerts/goal
touches:
  - Cargo.toml
  - Cargo.lock
  - src/broker/service.rs
  - tests/dst_broker.rs
observed-commit: 61fc760
---

# Seeded virtual-clock Deterministic Simulation Testing

## Observed state

`BrokerService` (`src/broker/service.rs`) currently reads wall-clock time via `crate::util::now_unix_ms()`, and integration tests simulate timeouts or expiries either by short real-time sleeps or by manually poking storage rows.
No seeded simulation harness drives `BrokerService` + `InMemoryStore` under a virtual clock (`tokio::time::pause()`) across simulated hours of multi-agent traffic, TTL expiries, unread-alert sweeps, and restarts.

## Desired state

- `BrokerService` accepts an injectable clock seam (defaulting to the wall clock in production and driven by `tokio::time::Instant` / virtual epoch offset in tests) so simulated time advances in lockstep with `tokio::time::pause()` and `tokio::time::advance(...)`.
- `tests/dst_broker.rs` implements a seeded Deterministic Simulation Testing (DST) runner using a deterministic PRNG (`rand` / `SmallRng` or lightweight xorshift in `[dev-dependencies]`) that simulates multi-hour broker operation in `< 1 s`:
  - Multiple concurrent simulated agents registering (`listen`, `on-demand`, `send-only`), sending messages with varied unread-alert timeouts, waiting, revoking, disconnecting, and reconnecting.
  - Periodic TTL pruning sweeps, unread-alert sweeper ticks, and simulated broker restarts (rebuilding `BrokerService` over the retained store state).
- After every simulated step and at simulation end, runtime invariant checks assert:
  - Zero duplicate message deliveries and strict per-recipient FIFO order.
  - Every `delivered` or `revoked` message never fires an unread alert; every alert fires at most once; zero synthetic alerts schedule further alerts.
  - `send-only` and expired sessions never receive alert deliveries.
  - `caller_awareness` counts match ground-truth store state at every step.
- Any failure prints the exact `DST_SEED` value, and re-running with `DST_SEED=<seed> cargo test --test dst_broker` reproduces the identical failure deterministically.

## Transition

- Introduce a lightweight injectable clock trait or closure on `BrokerService` (defaulting to `crate::util::now_unix_ms` in production) so virtual-clock tests control both Tokio timers and broker timestamps together.
- Implement `tests/dst_broker.rs` using `#[tokio::test(start_paused = true)]` and seeded deterministic action scheduling covering multi-hour traffic, TTL expiries, unread-alert sweeps, restarts, and per-step invariant assertions.
- Support `DST_SEED` environment override for single-seed replay and multi-seed sweeps in `cargo test`.
- Run `cargo test --test dst_broker` and verify a multi-hour simulated workload completes in `< 1 s` with deterministic replay.
