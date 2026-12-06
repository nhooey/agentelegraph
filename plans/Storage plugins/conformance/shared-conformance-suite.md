---
state: proposed
needs:
  - broker-store-boundary
  - external-plugin-store
touches:
  - src/storage/conformance.rs
  - src/storage/mod.rs
  - tests/storage_conformance.rs
observed-commit: f78fe5c
---

# Shared black-box conformance suite

## Observed state

Persistence tests are split between unit tests inside `src/core/state.rs` (testing `BrokerState` including one `proptest` FIFO check) and SQLite-specific tests inside `src/storage/sqlite.rs`.
No backend-agnostic conformance harness runs identical contract, concurrency, persistence, and differential property tests across `InMemoryStore`, `SqliteStore`, and external storage plugins.

## Desired state

- `src/storage/conformance.rs` exposes a reusable, deterministic black-box conformance suite parameterized over any storage backend factory (`InMemoryStore`, `SqliteStore`, and `ExternalPluginStore`).
- Black-box checks interact with external plugins purely through the host-agnostic stdio NDJSON wire contract so the suite validates external plugin behavior identically for Rust and Clojure or Babashka hosts.
- The contract suite verifies every behavioral invariant required by `agentelegraph`:
  - `hello` handshake negotiation and rejection of incompatible protocol versions or invalid backend `options` (for external plugins).
  - `health_check` readiness and `health_metrics` parity with `list_sessions` active session and pending message counts.
  - `register` creation vs metadata refresh, preservation of `registered_at` and `session_secret`, `EmptyWorkspace` rejection, blank `description` normalization, `UnauthorizedSession` rejection on hijack attempts, `get_session` lookup accuracy, and `verify_session_secret` true/false checks.
  - `send_message` validation (`EmptyMessageBody`, `UnknownTargetSession`), positive monotonic `MessageId` assignment, `metadata` map round-tripping, and blank `thread_id` normalization.
  - Atomic FIFO `drain_unread` marking messages `delivered` with `delivered_at`, advancing `last_seen_at`, and guaranteeing zero duplicate deliveries across immediate re-drains and concurrent `send_message`/`drain_unread` tasks.
  - `list_sessions` TTL boundary filtering and deterministic ascending `session_id` ordering, plus `prune_expired` removal of stale sessions and orphaned messages while preserving active sessions.
  - `revoke_message` contract checks executed whenever the backend advertises the `"revoke_message"` capability.
  - Persistence and crash recovery across process restart (when configured with a persistent directory) verifying registered sessions, secrets, and pending messages survive both graceful `shutdown` and abrupt `SIGKILL` followed by a fresh backend instance.
- A `proptest` differential test drives randomized sequences of `register`, `send_message`, `drain_unread`, `get_session`, `list_sessions`, `verify_session_secret`, and `prune_expired` against the target backend and asserts step-by-step state equivalence with the pure `BrokerState` reference model.
- `tests/storage_conformance.rs` runs the full suite in `cargo test` against `InMemoryStore`, `SqliteStore`, and a reference subprocess plugin binary.

## Transition

- Implement `src/storage/conformance.rs` with structured per-check pass/fail reporting, differential `BrokerState` property harness, concurrency stress test, and optional persistent reopen/crash-recovery checks.
- Export `pub mod conformance;` from `src/storage/mod.rs`.
- Create `tests/storage_conformance.rs` (and a lightweight test fixture binary or `agentelegraph` internal test helper) executing the identical suite against `InMemoryStore`, `SqliteStore`, and `ExternalPluginStore`.
