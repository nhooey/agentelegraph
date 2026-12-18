---
id: broker-prefactoring
state: implemented
touches:
  - src/broker/cancel.rs
  - src/broker/clock.rs
  - src/broker/mod.rs
  - src/broker/options.rs
  - src/broker/register.rs
  - src/broker/send.rs
  - src/broker/service.rs
  - src/broker/tests/clock.rs
  - src/broker/tests/mod.rs
  - src/broker/wait.rs
  - src/cli/daemon/serve.rs
  - src/storage/contract_tests.rs
  - src/storage/mod.rs
  - tests/e2e_broker/clock.rs
  - tests/e2e_broker/main.rs
  - tests/e2e_broker/support.rs
observed-commit: 9c9f6b6
---

# Broker clock, options, and store parity harness

## Observed state

`src/broker/service.rs` reads wall-clock time directly from `crate::util::now_unix_ms()` via `now_ms()`, constructs `BrokerService` with positional `sessions_config` and `display_format` arguments plus ad-hoc builder setters, and `tests/e2e_broker/support.rs`'s `TestServer` mirrors those positional arguments without exposing clock or option overrides.
`InMemoryStore` (`src/storage/mod.rs`) and `SqliteStore` (`src/storage/sqlite/tests.rs`) are verified by separate ad-hoc test suites rather than one shared generic contract runner, forcing every feature leaf to duplicate storage parity assertions and rely on wall-clock sleeps for expiry or wait-duration tests.

## Desired state

- `src/broker/` defines a pure `Clock` trait (`fn now_ms(&self) -> Result<TimestampMs, DomainError>`) with a production `SystemClock` (backed by `crate::util::now_unix_ms()`) and a thread-safe `ManualClock` test double supporting deterministic time advancement without wall-clock sleeps.
- `BrokerOptions` consolidates `BrokerService` configuration (`sessions_config`, `display`, `clock`, `timing_dir`, and `antigravity_user_markdown_safe`, extensible for permanent identities, ack-lease settings, and messaging policy) behind `BrokerService::with_options(store, options)` while keeping `BrokerService::new` as a thin convenience constructor.
- `src/cli/daemon/serve.rs` and `tests/e2e_broker/support.rs` (`TestServer::start_with_broker_options` / `TestServer::start_with_clock`) construct brokers via `BrokerOptions` so end-to-end tests exercise real HTTP + MCP + WAL SQLite with custom config and deterministic `ManualClock` ticks.
- `src/storage/contract_tests.rs` (wired under `#[cfg(test)]` in `src/storage/mod.rs`) defines a generic `BrokerStore` contract test runner parameterized over `fn() -> S where S: BrokerStore` that executes identical behavioral assertions against both `InMemoryStore::new()` and `SqliteStore::open(Path::new(":memory:"), ...)`.

## Transition

1. Add `Clock`, `SystemClock`, `ManualClock`, and `BrokerOptions` in `src/broker/service.rs` (re-exported from `src/broker/mod.rs`), replacing direct `now_ms()` calls across `src/broker/register.rs`, `src/broker/send.rs`, `src/broker/service.rs`, and `src/broker/wait.rs` with `self.clock.now_ms()`.
2. Wire `BrokerService::with_options` into `src/cli/daemon/serve.rs` and extend `tests/e2e_broker/support.rs`'s `TestServer` with option and `ManualClock` entrypoints while keeping existing `TestServer::start*` helpers intact.
3. Extract `src/storage/contract_tests.rs` verifying `register`, `verify_session_secret`, `mark_session_exited`, `list_sessions`, `send_message`, `drain_unread`, `drain_matching_reply`, `revoke_message`, and `prune_expired` symmetrically against `InMemoryStore` and in-memory `SqliteStore`.
4. Verify zero regressions with `cargo test` and add unit tests covering `ManualClock` advancement and `TestServer` deterministic clock wiring.
