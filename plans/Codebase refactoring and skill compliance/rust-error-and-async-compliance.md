---
state: implemented
needs: []
touches:
  - src/setup/mod.rs
  - src/protocol/http.rs
  - src/bin/live_agents_test.rs
  - src/cli/hook.rs
  - src/broker/mod.rs
observed-commit: 3f9764e
---

# Rust error handling and async review compliance

## Observed state

The `rust-error-handling` and `rust-async-review` audits identified five concrete defects across setup, HTTP protocol parsing, the live integration test binary, hook CLI dispatch, and broker storage locking:
- `src/setup/mod.rs:116` calls `.ok()` when reading existing `opencode.json`, swallowing permission denied or invalid UTF-8 errors and risking silent overwrite of an unreadable user configuration file.
- `src/protocol/http.rs:137` exposes `pub fn into_target(self) -> Result<CancelTarget, String>`, returning a stringly typed error that discards the underlying `SessionId` parse error.
- `src/bin/live_agents_test.rs:254, 366, 676, 788` performs blocking `std::fs` calls inside `async fn`, discards `tokio::time::error::Elapsed` causes, and suppresses `#[allow(clippy::too_many_arguments)]`.
- `src/cli/hook.rs:14-85` mixes synchronous stdin reading into the async hook entrypoint and silently discards stdin read failures with `.is_ok()`.
- `src/broker/mod.rs:147, 568` executes synchronous `rusqlite` calls while holding a `tokio::sync::Mutex` on runtime worker threads without a documented architectural trade-off or offloading seam.

## Desired state

- `src/setup/mod.rs` distinguishes `std::io::ErrorKind::NotFound` (creating a fresh JSON object) from all other I/O or UTF-8 errors, returning a typed error instead of silently overwriting `opencode.json`.
- `src/protocol/http.rs` replaces `Result<CancelTarget, String>` with a typed `thiserror` error enum preserving the underlying `SessionId` parse error as its `#[source]`.
- `src/bin/live_agents_test.rs` replaces blocking `std::fs` calls inside `async fn` with `tokio::fs`, preserves `tokio::time::error::Elapsed` causes in error chains, and replaces `#[allow(clippy::too_many_arguments)]` with a typed configuration/context struct.
- `src/cli/hook.rs` separates synchronous stdin reading from the single async arm (`AntigravityPreRegister`) and propagates or reports stdin read errors explicitly rather than ignoring them via `.is_ok()`.
- `BrokerService`'s synchronous `rusqlite` calls under `tokio::sync::Mutex` undergo a "Design It Twice" evaluation comparing `tokio::task::spawn_blocking`, a dedicated SQLite actor thread, and documented loopback single-host acceptance, with the chosen seam either implemented or explicitly documented with its invariants in `src/broker/mod.rs`.

## Transition

- Update `src/setup/mod.rs:116` to match `Err(e) if e.kind() == ErrorKind::NotFound => ...` and propagate all other read errors, adding a unit test for permission or malformed-file error propagation.
- Define a `thiserror` error enum in `src/protocol/http.rs` for `into_target` preserving `SessionId` parse errors, and update all callers and unit tests.
- Refactor `src/bin/live_agents_test.rs:254, 366, 676, 788` to use `tokio::fs`, keep `tokio::time::error::Elapsed` in error context, and introduce a typed config/context struct removing `#[allow(clippy::too_many_arguments)]`.
- Split synchronous stdin reading from the async `AntigravityPreRegister` branch in `src/cli/hook.rs:14-85` and report stdin I/O errors explicitly.
- Complete the "Design It Twice" analysis for `BrokerService`'s SQLite locking in `src/broker/mod.rs:147, 568` and implement or document the chosen design.
- Run `cargo test`, `cargo clippy --all-targets -- --deny warnings`, and `nix flake check`.
