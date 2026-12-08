---
state: proposed
needs:
  - broker-store-boundary
  - external-storage-store
  - multiplexer-capability-contract
touches:
  - src/plugins/conformance.rs
  - src/plugins/mod.rs
  - src/storage/conformance.rs
  - tests/plugin_conformance.rs
observed-commit: a92ea30
---

# Shared black-box plugin conformance suite

## Observed state

Persistence tests are split between unit tests inside `src/core/state.rs` (testing `BrokerState` including one `proptest` FIFO check) and SQLite-specific tests inside `src/storage/sqlite.rs`.
Multiplexer tests live inside `src/launch/mux_title.rs` and `tests/fixtures/test_cmux_adapter.sh`.
No backend-agnostic conformance harness runs identical black-box contract, concurrency, persistence, and differential property tests across `InMemoryStore`, `SqliteStore`, external storage plugins, and external multiplexer plugins.

## Desired state

- `src/plugins/conformance.rs` (with storage-domain checks in `src/storage/conformance.rs`) exposes a reusable, deterministic black-box conformance suite parameterized by capability domain (`storage` and `multiplexer`).
- Black-box checks interact with external plugins purely through the host-agnostic stdio JSON-RPC 2.0 wire contract so the suite validates external plugin behavior identically for Rust and Clojure or Babashka hosts.
- **Core protocol checks (all plugins):**
  - `initialize` handshake negotiation, capability advertisement, and rejection of incompatible `protocol_version` or invalid `options`.
  - Clean `stderr`-only logging (zero non-JSON noise on `stdout`) and graceful `shutdown` / EOF exit.
- **Storage capability checks (`InMemoryStore`, `SqliteStore`, and external `storage` plugins):**
  - `health_check` readiness and `health_metrics` parity with `list_sessions` active session and pending message counts.
  - `register` creation vs metadata refresh, preservation of `registered_at` and `session_secret`, `EmptyWorkspace` rejection, blank `description` normalization, `UnauthorizedSession` rejection on hijack attempts, `get_session` lookup accuracy, and `verify_session_secret` true/false checks.
  - `send_message` validation (`EmptyMessageBody`, `UnknownTargetSession`), positive monotonic `MessageId` assignment, `metadata` map round-tripping, and blank `thread_id` normalization.
  - Atomic FIFO `drain_unread` marking messages `delivered` with `delivered_at`, advancing `last_seen_at`, and guaranteeing zero duplicate deliveries across immediate re-drains and concurrent `send_message`/`drain_unread` tasks.
  - `list_sessions` TTL boundary filtering and deterministic ascending `session_id` ordering, plus `prune_expired` removal of stale sessions and orphaned messages while preserving active sessions.
  - `revoke_message` contract checks executed whenever the plugin advertises `capabilities.storage.revoke_message: true`.
  - Persistence and crash recovery across process restart (when configured with a persistent directory) verifying registered sessions, secrets, and pending messages survive both graceful `shutdown` and abrupt `SIGKILL` followed by a fresh plugin instance.
  - A `proptest` differential test driving randomized sequences of `register`, `send_message`, `drain_unread`, `get_session`, `list_sessions`, `verify_session_secret`, and `prune_expired` against the target backend and asserting step-by-step state equivalence with the pure `BrokerState` reference model.
- **Multiplexer capability checks (external and bundled `multiplexer` plugins):**
  - `multiplexer/detect` schema conformance under both matching and non-matching environments (returning `matched: false` cleanly without crashing when mux env vars are absent).
  - `multiplexer/set_title` idempotency, blank-title handling, control-character sanitization, and workspace-scope opt-in safety (`sync_workspace: false` never renames a workspace).
  - Capability-gated checks for `multiplexer/notify` and `multiplexer/status_badge` when advertised in `capabilities.multiplexer`.
  - One-shot lifecycle compliance (exiting `0` cleanly after `stdin` closes within the timeout budget).
- `tests/plugin_conformance.rs` runs the full suite in `cargo test` against `InMemoryStore`, `SqliteStore`, a reference subprocess storage plugin, and the bundled `cmux`/`tmux` multiplexer plugins (under fake fixtures).

## Transition

- Implement `src/plugins/conformance.rs` and `src/storage/conformance.rs` with structured per-check pass/fail/skip reporting, the differential `BrokerState` property harness, concurrency stress tests, persistent reopen/crash-recovery checks, and multiplexer domain checks.
- Export `pub mod conformance;` from `src/plugins/mod.rs` and `src/storage/mod.rs`.
- Create `tests/plugin_conformance.rs` executing the identical suite against `InMemoryStore`, `SqliteStore`, an external storage plugin fixture, and bundled multiplexer plugin fixtures.
