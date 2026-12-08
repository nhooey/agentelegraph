---
state: implemented
needs: []
touches:
  - tests/launch_cli.rs
  - tests/fixtures
  - tools/agentelegraph-mux-e2e
  - tools/lib/state.sh
  - flake.nix
  - skills-devshell/flake.nix
  - skills-devshell/flake.lock
  - tests/e2e_broker.rs
  - tests/mux_e2e_driver.rs
  - tests/upstream_workaround_canaries.rs
observed-commit: 3f9764e
---

# Test fixtures, shell hygiene, and Nix flake cleanup

## Observed state

Audits against `code-hygiene-no-inline-files`, `shell-hygiene`, `nix-flakes`, and `rust-testing-benches` found concrete drift across test scripts, tooling, and Nix flakes:
- `tests/launch_cli.rs:182, 189, 320` embeds inline `#!/bin/sh` scripts in Rust string literals instead of standalone fixture files linted by `shellcheck`.
- `tools/agentelegraph-mux-e2e:7` spawns `python3 -c` to resolve its own script directory even though GNU `realpath` from `pkgs.coreutils` is already in `runtimeInputs`.
- `skills-devshell/flake.nix:24-28` declares an unused `nix-skills` input; `flake.nix` inputs and outputs are not ordered per `nix-flakes` conventions (`nixpkgs`, `flake-parts`, `systems`, then alphabetical; `self` first in `outputs`); and neither `flake.nix:5` nor `skills-devshell/flake.nix:5` documents the rationale for tracking `nixos-unstable`.
- `tests/fixtures/mock_agy_*.sh` and `flake.nix` use short flags (`-f`, `-m`, `-q`, `-qE`) instead of long flags (`--force`, `--mode=...`, `--quiet`, `--extended-regexp`).
- `tools/lib/state.sh` has grown to 1,474 lines combining state persistence, reconciliation, verification, and teardown.
- `tests/e2e_broker.rs`, `tests/launch_cli.rs`, `tests/mux_e2e_driver.rs`, and `tests/upstream_workaround_canaries.rs` rely on fixed wall-clock sleeps where deterministic polling or notification can replace them.

## Desired state

- Inline shell scripts from `tests/launch_cli.rs:182, 189, 320` live as standalone files under `tests/fixtures/`, included in `flake.nix`'s `extraAssetFilter` and linted by `checks.mux-e2e-shellcheck`.
- `tools/agentelegraph-mux-e2e:7` uses GNU `realpath` instead of inline `python3 -c`.
- `skills-devshell/flake.nix` removes the unused `nix-skills` input (with `skills-devshell/flake.lock` updated via `nix flake lock`), `flake.nix` orders inputs (`nixpkgs`, `flake-parts`, `systems`, alphabetical) and `outputs` (`self` first) per `nix-flakes`, and both `flake.nix` and `skills-devshell/flake.nix` carry concise comments explaining why they track `nixos-unstable`.
- `tests/fixtures/mock_agy_*.sh` and `flake.nix` use long flags (`--force`, `--mode=...`, `--quiet`, `--extended-regexp`) rather than short flags.
- `tools/lib/state.sh` is decomposed into focused `tools/lib/` modules (`state_io.sh`, `reconcile.sh`, `verify.sh`, `teardown.sh`), all covered by `checks.mux-e2e-shellcheck` and `shfmt`.
- Wall-clock sleeps in `tests/e2e_broker.rs`, `tests/launch_cli.rs`, `tests/mux_e2e_driver.rs`, and `tests/upstream_workaround_canaries.rs` are replaced with deterministic readiness polling, channel notifications, or bounded retry loops wherever feasible.

## Transition

- Extract the three inline `#!/bin/sh` scripts in `tests/launch_cli.rs:182, 189, 320` into `tests/fixtures/`, load them from disk in the test, and add them to `checks.mux-e2e-shellcheck` in `flake.nix`.
- Replace `python3 -c` in `tools/agentelegraph-mux-e2e:7` with `dirname "$(realpath "$1")"`.
- Remove `nix-skills` from `skills-devshell/flake.nix:24-28`, update `skills-devshell/flake.lock`, reorder `flake.nix` inputs and outputs per `nix-flakes`, and add `nixos-unstable` rationale comments to `flake.nix:5` and `skills-devshell/flake.nix:5`.
- Replace short flags (`-f`, `-m`, `-q`, `-qE`) with long flags (`--force`, `--mode=...`, `--quiet`, `--extended-regexp`) in `tests/fixtures/mock_agy_*.sh` and `flake.nix`.
- Split `tools/lib/state.sh` into `tools/lib/state_io.sh`, `tools/lib/reconcile.sh`, `tools/lib/verify.sh`, and `tools/lib/teardown.sh`, updating `tools/agentelegraph-mux-e2e` sourcing and `checks.mux-e2e-shellcheck`.
- Replace brittle fixed sleeps in `tests/e2e_broker.rs`, `tests/launch_cli.rs`, `tests/mux_e2e_driver.rs`, and `tests/upstream_workaround_canaries.rs` with deterministic polling or notification helpers.
- Stage all new files and run `nix fmt`, `cargo test`, and `nix flake check`.
