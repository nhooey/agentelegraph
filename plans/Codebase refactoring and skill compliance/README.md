# Codebase refactoring and skill compliance

This plan defines six atomic pull requests covering vetted library replacements, explicit state machines, deep-module decomposition, and every concrete finding from the active repository skills audit (`design-hygiene`, `rust-error-handling`, `rust-async-review`, `rust-hygiene-functional-style`, `rust-testing-benches`, `nix-flakes`, and `shell-hygiene`).
This work is independent of "Launch UX and startup improvements" and of [Preparatory refactoring before launch UX](../Preparatory%20refactoring%20before%20launch%20UX/README.md).

## Execution order

Five pull requests have no prerequisites and can proceed in parallel, while removing hardcoded display defaults and decomposing `src/core/display.rs` builds sequentially on Unicode width and ANSI consolidation.

- **Wave 1 (parallel):**
  - [unicode-width-and-ansi-consolidation.md](unicode-width-and-ansi-consolidation.md): adopt `unicode-width`, consolidate the three hand-rolled ANSI strippers, and document the deliberate hand-rolled library audit verdicts.
  - [broker-and-core-state-machines.md](broker-and-core-state-machines.md): explicit `WaitAuthPlan`, `ExistingSession`/`RegistrationDecision`, and `DeliveryStatus` ADTs with `proptest` sequence oracles, typed `SendFilteredRequest`, and declarative SQLite migration table.
  - [opencode-and-canary-state-machines.md](opencode-and-canary-state-machines.md): explicit `ListenerState` discriminated union in `plugins/opencode/agentelegraph.ts`, plus `ExitHangStage`/`ExitHangOutcome` ADTs and submodule decomposition in `src/bin/check_agy_workarounds.rs`.
  - [rust-error-and-async-compliance.md](rust-error-and-async-compliance.md): fix swallowed setup errors, typed HTTP cancel errors, async `tokio::fs` and preserved timeout causes in `live_agents_test`, synchronous stdin separation in `src/cli/hook.rs`, and "Design It Twice" audit of SQLite calls under `tokio::sync::Mutex`.
  - [fixtures-shell-and-flake-hygiene.md](fixtures-shell-and-flake-hygiene.md): extract inline shell scripts from `tests/launch_cli.rs`, replace `python3 -c` with GNU `realpath`, clean up `flake.nix` and `skills-devshell/flake.nix`, convert short flags to long flags, split `tools/lib/state.sh`, and replace brittle test sleeps.
- **Wave 2 (sequential after `unicode-width-and-ansi-consolidation`):**
  - [remove-hardcoded-display-defaults.md](remove-hardcoded-display-defaults.md): remove `impl Default for DisplayFormat` duplicating `config/defaults.yaml`, thread `DisplayFormat` from `EffectiveConfig`, split `src/core/display.rs` into focused submodules, and replace multi-argument and imperative builder patterns.

```mermaid
flowchart LR
  unicode["unicode-width-and-ansi-consolidation (unicode-width, ANSI parser)"]
  display["remove-hardcoded-display-defaults (shipped defaults, display submodules)"]
  broker["broker-and-core-state-machines (ADTs, migrations, SendFilteredRequest)"]
  opencode["opencode-and-canary-state-machines (ListenerState, ExitHangStage)"]
  err_async["rust-error-and-async-compliance (thiserror, tokio::fs, SQLite audit)"]
  hygiene["fixtures-shell-and-flake-hygiene (fixtures, shellcheck, flakes, sleeps)"]

  unicode --> display
```

## Verification gates

Every pull request in this plan must satisfy the following gates before merge:

- `cargo test` passes all unit, integration, and `proptest` state-machine suites with zero regressions.
- `cargo clippy --all-targets -- --deny warnings` passes cleanly without adding new `#[allow(...)]` suppressions.
- `nix fmt` and `nix flake check` pass all Rust, shellcheck, formatting, and Nix module checks.
