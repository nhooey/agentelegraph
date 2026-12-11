---
state: proposed
needs:
  - atomic-fs-and-path-helpers
  - chrono-utc-timestamps
  - adopt-shlex-and-wildmatch
  - adopt-humantime
touches:
  - src/util/mod.rs
  - src/bin/mux_e2e/cli.rs
  - src/bin/mux_e2e/state.rs
  - src/bin/mux_e2e/mux_cmux.rs
  - src/bin/mux_e2e/mux_tmux.rs
  - src/bin/mux_e2e/reconcile.rs
  - src/bin/check_agy_workarounds/main.rs
  - src/bin/check_agy_workarounds/runtime.rs
  - src/bin/live_agents_test.rs
observed-commit: b784864
---

# Deduplicate auxiliary binary utilities

## Observed state

Auxiliary binaries under `src/bin/` re-implement utilities that already exist (or belong) in the `agentelegraph` library crate:

- `src/bin/mux_e2e/cli.rs::canonical_live_harness` duplicates `agentelegraph::core::Harness::parse`, `.binary_name()`, and `.canonical_vendor_label()`.
- `src/bin/mux_e2e/mux_cmux.rs::shell_quote_one` and `shell_quote_cmd` duplicate `agentelegraph::util::shell_quote` and `format_shell_command` (also called by `src/bin/mux_e2e/reconcile.rs`).
- `src/bin/mux_e2e/state.rs` (`is_executable_file`, `find_on_path`) and `src/bin/check_agy_workarounds/runtime.rs` (`is_executable`, `binary_on_path`) duplicate executable `PATH` resolution that now lives in `agentelegraph::util::path`.
- Ephemeral localhost TCP port allocation (`TcpListener::bind("127.0.0.1:0")` -> `local_addr()?.port()`) is repeated across `src/bin/live_agents_test.rs::pick_ephemeral_port` and `src/bin/mux_e2e/reconcile.rs`.

## Desired state

- `src/bin/mux_e2e/cli.rs::canonical_live_harness` delegates directly to `agentelegraph::core::Harness::parse(raw).map(|h| (h.binary_name(), h.canonical_vendor_label()))` (or call sites use `Harness` directly).
- `src/bin/mux_e2e/mux_cmux.rs` and `src/bin/mux_e2e/reconcile.rs` call `agentelegraph::util::shell_quote` and `format_shell_command`, with zero local `shell_quote_one` or `shell_quote_cmd` helpers.
- `src/bin/mux_e2e/{state,mux_cmux,mux_tmux,reconcile}.rs` and `src/bin/check_agy_workarounds/{main,runtime}.rs` import `is_executable_file` and `find_on_path` from `agentelegraph::util::path`, with zero duplicate local lookup helpers.
- `agentelegraph::util::pick_ephemeral_loopback_port() -> Result<u16, std::io::Error>` (in `src/util/mod.rs`) serves ephemeral port binding across `src/bin/live_agents_test.rs` and `src/bin/mux_e2e/reconcile.rs`.

## Transition

- Add `pub fn pick_ephemeral_loopback_port() -> Result<u16, std::io::Error>` to `src/util/mod.rs` with a unit test verifying a non-zero port is returned.
- Replace `canonical_live_harness` in `src/bin/mux_e2e/cli.rs` with `agentelegraph::core::Harness::parse`.
- Replace `shell_quote_one` and `shell_quote_cmd` in `src/bin/mux_e2e/mux_cmux.rs` and `src/bin/mux_e2e/reconcile.rs` with `agentelegraph::util::shell_quote` and `format_shell_command`.
- Replace local `is_executable` / `is_executable_file` / `find_on_path` / `binary_on_path` helpers across `src/bin/mux_e2e/` and `src/bin/check_agy_workarounds/` with `agentelegraph::util::path`.
- Replace local `TcpListener::bind("127.0.0.1:0")` port pickers in `src/bin/live_agents_test.rs` and `src/bin/mux_e2e/reconcile.rs` with `agentelegraph::util::pick_ephemeral_loopback_port`.
- Run `cargo test --all-targets` and verify all `mux_e2e`, `check_agy_workarounds`, and `live_agents_test` targets compile and pass tests.
