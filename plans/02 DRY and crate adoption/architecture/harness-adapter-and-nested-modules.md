---
state: proposed
needs:
  - explicit-state-machines-and-typing
  - dedup-bin-utilities
touches:
  - src/core/harness.rs
  - src/core/state.rs
  - src/launch/
  - src/setup/mod.rs
  - src/hooks/
  - src/bin/mux_e2e/
  - src/bin/check_agy_workarounds/
  - src/bin/live_agents_test.rs
observed-commit: d98b8ae
---

# Internal HarnessAdapter trait and nested module splits

## Observed state

Harness-specific behavior and large flat modules remain duplicated or overly coarse across core, hooks, launch, setup, and auxiliary binaries:

- Six-way `match harness` dispatch is duplicated across `src/core/harness.rs`, `src/launch/`, `src/setup/mod.rs`, `src/hooks/`, `src/bin/mux_e2e/reconcile.rs` (which also duplicates `EMBEDDED_*` plugin and hook assets), and `src/bin/live_agents_test.rs`.
- Large flat files mix production logic, cancellation orchestration, probe suites, and unit tests in single files across `src/bin/check_agy_workarounds/probes.rs`, `src/bin/live_agents_test.rs`, `src/bin/mux_e2e/{reconcile,state,verify,mock_peer}.rs`, `src/launch/pty/io.rs`, `src/hooks/antigravity/{pre_register,session_start}.rs`, `src/core/state.rs`, and `src/launch/`.

## Desired state

- An internal `HarnessAdapter` trait unifies harness-specific behavior across `src/core/harness.rs`, `src/launch/`, `src/setup/mod.rs`, `src/hooks/`, `src/bin/mux_e2e/reconcile.rs`, and `src/bin/live_agents_test.rs`, with zero duplicated `EMBEDDED_*` assets in `src/bin/mux_e2e/reconcile.rs`.
- Large flat files are split into cohesive nested directory modules with clear responsibility boundaries:
  - `src/bin/check_agy_workarounds/probes/{mod,exit_hang,turn1_race,hook_env,updated_input,screen}.rs`
  - `src/bin/live_agents_test/{main,runner,prompts,telemetry,report}.rs`
  - `src/bin/mux_e2e/{reconcile,state,verify,mock_peer}/`
  - `src/launch/pty/cancel.rs` extracted from `src/launch/pty/io.rs`
- Inline test blocks in `pre_register`, `session_start`, `core/state`, `launch`, and `launch/pty` live in dedicated `tests.rs` submodules beside their production code.

## Transition

- Define the internal `HarnessAdapter` trait and per-harness implementations, routing `src/core/harness.rs`, `src/launch/`, `src/setup/mod.rs`, `src/hooks/`, `src/bin/mux_e2e/reconcile.rs`, and `src/bin/live_agents_test.rs` through it while removing duplicated `EMBEDDED_*` asset definitions from `src/bin/mux_e2e/reconcile.rs`.
- Split `src/bin/check_agy_workarounds/probes.rs` into `src/bin/check_agy_workarounds/probes/{mod,exit_hang,turn1_race,hook_env,updated_input,screen}.rs`.
- Convert `src/bin/live_agents_test.rs` into `src/bin/live_agents_test/{main,runner,prompts,telemetry,report}.rs`.
- Split `src/bin/mux_e2e/{reconcile,state,verify,mock_peer}.rs` into nested directory modules.
- Extract cancellation orchestration from `src/launch/pty/io.rs` into `src/launch/pty/cancel.rs`.
- Move inline unit test modules for `pre_register`, `session_start`, `core/state`, `launch`, and `launch/pty` into sibling `tests.rs` submodules.
- Run `cargo test`, `cargo clippy --all-targets --all-features -- -D warnings`, and `nix flake check` to verify module wiring and clean compilation.
