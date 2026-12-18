---
state: implemented
needs:
  - explicit-state-machines-and-typing
  - dedup-bin-utilities
touches:
  - Cargo.toml
  - src/core/harness/
  - src/core/state.rs
  - src/core/state/
  - src/launch/
  - src/setup/mod.rs
  - src/hooks/
  - src/bin/mux_e2e/
  - src/bin/live_agents_test/
  - workarounds/harness/antigravity/src/canaries/
---

# Internal HarnessAdapter trait and nested module splits

## Observed state

`src/cli/` (`broker/`, `config/`, `daemon/`, `harness/`), `tests/e2e_broker/`, `tests/mux_e2e_driver/`, and the `workarounds/harness/antigravity/` workspace crate are already organized into focused domain trees, but harness-specific dispatch and several remaining large flat files are still coarse or duplicated:

- Six-way `match harness` dispatch is duplicated across `src/core/harness.rs`, `src/launch/`, `src/setup/mod.rs`, `src/hooks/`, `src/bin/mux_e2e/reconcile.rs` (which also duplicates `EMBEDDED_*` plugin and hook assets), and `src/bin/live_agents_test.rs`.
- Large flat files still mix production logic, cancellation orchestration, canary probes, and inline unit tests across `workarounds/harness/antigravity/src/canaries/probes.rs`, `src/bin/live_agents_test.rs`, `src/bin/mux_e2e/{reconcile,state,verify,mock_peer}.rs`, `src/launch/pty/io.rs`, `src/hooks/antigravity/{pre_register,session_start}.rs`, `src/core/state.rs`, and `src/launch/`.

## Desired state

- An internal `HarnessAdapter` trait unifies harness-specific behavior across `src/core/harness.rs`, `src/launch/`, `src/setup/mod.rs`, `src/hooks/`, `src/bin/mux_e2e/reconcile.rs`, and `src/bin/live_agents_test.rs`, with zero duplicated `EMBEDDED_*` assets in `src/bin/mux_e2e/reconcile.rs`.
- Remaining large flat files are split into cohesive nested directory modules with clear responsibility boundaries:
  - `workarounds/harness/antigravity/src/canaries/probes/{mod,exit_hang,turn1_race,hook_env,updated_input,screen}.rs`
  - `src/bin/live_agents_test/{main,runner,prompts,telemetry,report}.rs`
  - `src/bin/mux_e2e/{reconcile,state,verify,mock_peer}/`
  - `src/launch/pty/cancel.rs` extracted from `src/launch/pty/io.rs`
- Inline test blocks in `pre_register`, `session_start`, `core/state`, `launch`, and `launch/pty` live in dedicated `tests.rs` submodules beside their production code.

## Transition

- Define the internal `HarnessAdapter` trait and per-harness implementations, routing `src/core/harness.rs`, `src/launch/`, `src/setup/mod.rs`, `src/hooks/`, `src/bin/mux_e2e/reconcile.rs`, and `src/bin/live_agents_test.rs` through it while removing duplicated `EMBEDDED_*` asset definitions from `src/bin/mux_e2e/reconcile.rs`.
- Split `workarounds/harness/antigravity/src/canaries/probes.rs` into `workarounds/harness/antigravity/src/canaries/probes/{mod,exit_hang,turn1_race,hook_env,updated_input,screen}.rs`.
- Convert `src/bin/live_agents_test.rs` into `src/bin/live_agents_test/{main,runner,prompts,telemetry,report}.rs`.
- Split `src/bin/mux_e2e/{reconcile,state,verify,mock_peer}.rs` into nested directory modules.
- Extract cancellation orchestration from `src/launch/pty/io.rs` into `src/launch/pty/cancel.rs`.
- Move inline unit test modules for `pre_register`, `session_start`, `core/state`, `launch`, and `launch/pty` into sibling `tests.rs` submodules.
- Run `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, and `nix flake check` to verify module wiring and clean compilation.
