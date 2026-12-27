---
state: implemented
needs:
  - unified-cli-shell-and-protocol-parity
  - mux-title-transcript-and-launch-hygiene
touches:
  - tests/integration/common/
  - tests/integration.rs
  - tests/integration/e2e_broker/support.rs
  - tests/integration/e2e_broker/delivery.rs
  - tests/integration/e2e_broker/display.rs
  - tests/integration/e2e_broker/cli.rs
  - tests/integration/mcp_proxy.rs
  - tests/integration/launch_cli.rs
  - tests/integration/mux_e2e_driver/support.rs
  - tests/integration/mux_e2e_driver/regressions.rs
  - src/bin/live_agents_test/runner.rs
  - src/bin/live_agents_test/prompts.rs
  - src/bin/mux_e2e/reconcile/peers.rs
observed-commit: d0c971c
---

# Shared integration test harness, CLI and alert E2E coverage, and sleep removal

## Observed state

Integration suites duplicate `SCRUBBED_MUX_ENV_VARS`, `TestServer`, and `RestartableBroker` across four test modules and rely on brittle wall-clock sleeps (`40 ms`–`100 ms`) in `e2e_broker/{delivery,display}.rs`, `mcp_proxy.rs`, and `launch_cli.rs`.
Eight CLI subcommands (`query`, `unread`, `wait`, `revoke`, `cancel-waiter`, `status` health mode, `setup`, `session-title`) plus `messages` uniform-query mode have zero live-broker integration tests, unread-timeout and ack-timeout alerts lack E2E coverage for Claude Channel push, CLI rendering, HTTP/MCP suppression, and restart dedup, `live_agents_test` leaks child processes on early error and omits `ack`/`revoke`/`to_filter`/`wait_reply_seconds`/`require_ack` scenarios, `mux_e2e/reconcile/peers.rs` has an unreachable `if resume` branch, and `mux_e2e_driver/regressions.rs` shells out to an external `sqlite3` CLI instead of linked `rusqlite::Connection::open`.

## Desired state

- `tests/integration/common/` centralizes `SCRUBBED_MUX_ENV_VARS`, `TestServer`, and `RestartableBroker`, and `e2e_broker/{delivery,display}.rs`, `mcp_proxy.rs`, and `launch_cli.rs` use `crate::broker::clock::ManualClock`, `tokio::time::{pause, advance}`, and explicit readiness signals with zero brittle wall-clock sleeps.
- `tests/integration/e2e_broker/cli.rs` exercises live-broker CLI execution across `query`, `unread` (default metadata-only and `--include-body`), `wait`, `revoke`, `cancel-waiter`, `status` (health mode), `setup`, `session-title`, and `messages` uniform-query mode.
- Alert E2E tests in `tests/integration/e2e_broker/delivery.rs` cover unread-timeout and ack-timeout alerts over Claude Channel push, CLI alert rendering, HTTP/MCP suppression (`send-only`/revoked/delivered/expired), and deduplication across broker restart.
- `src/bin/live_agents_test/runner.rs` guarantees child-process cleanup on early errors via RAII drop guards, `prompts.rs` includes scenarios for `ack`, `revoke`, `to_filter`, `wait_reply_seconds`, and `require_ack`, `src/bin/mux_e2e/reconcile/peers.rs` fixes the unreachable `if resume` branch, and `tests/integration/mux_e2e_driver/regressions.rs` queries SQLite directly via `rusqlite::Connection::open`.

### Check

- `cargo test --test integration` passes all consolidated CLI, alert E2E, `mcp_proxy`, `launch_cli`, and `mux_e2e_driver` tests deterministically with zero external `sqlite3` binary dependencies and zero flaky sleeps.
- Unit tests cover `live_agents_test` child-process guard cleanup and `mux_e2e/reconcile/peers.rs` resume branching.

## Transition

1. Create `tests/integration/common/` unifying `SCRUBBED_MUX_ENV_VARS`, `TestServer`, and `RestartableBroker`, and migrate `e2e_broker/support.rs`, `mcp_proxy.rs`, `launch_cli.rs`, and `mux_e2e_driver/support.rs` onto it while replacing fixed wall-clock sleeps with `ManualClock`, `tokio::time::{pause, advance}`, and readiness signals.
2. Add `tests/integration/e2e_broker/cli.rs` covering all eight previously untested CLI subcommands plus `messages` uniform-query mode, and expand `e2e_broker/delivery.rs` with unread-timeout and ack-timeout alert E2E tests across channels, CLI, suppression, and broker restarts.
3. Fix the child-process leak and expand scenario prompts in `src/bin/live_agents_test/{runner,prompts}.rs`, fix the unreachable `if resume` branch in `src/bin/mux_e2e/reconcile/peers.rs`, and replace the `sqlite3` subprocess call in `tests/integration/mux_e2e_driver/regressions.rs` with `rusqlite::Connection::open`.
