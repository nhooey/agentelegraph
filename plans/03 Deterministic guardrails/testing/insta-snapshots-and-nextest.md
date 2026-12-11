---
state: proposed
needs:
  - 02 DRY and crate adoption/goal
touches:
  - Cargo.toml
  - Cargo.lock
  - flake.nix
  - src/core/display/tests.rs
  - src/config/tests.rs
  - src/protocol/mcp.rs
observed-commit: b784864
---

# Insta golden snapshots and cargo-nextest inner loop

## Observed state

Display and schema regressions are currently guarded only by brittle substring assertions:

- `src/core/display/tests.rs` checks rendered Markdown message cards and Unicode box-drawn terminal tables with fragmented `.contains(...)` checks that miss alignment shifts, stray blank lines, or border regressions.
- `src/config/tests.rs` validates `config/schema.yaml` parity, but has no golden snapshot diffing when config keys or descriptions drift.
- `src/protocol/mcp.rs` enforces the `<= 4,500 B` MCP tool catalog schema budget for Antigravity CLI, but lacks a committed golden snapshot of the serialized flat Draft 2020-12 tool catalog so reviewers can see exact byte-level schema changes in PR diffs.
- `flake.nix` `devshells.default` ships `pkgs.cargo` without `pkgs.cargo-nextest`, leaving local multi-binary test runs slower than necessary during tight inner-loop iteration.

## Desired state

- `insta` (with `yaml` and `json` features) is declared in `[dev-dependencies]` in `Cargo.toml` and `flake.nix` `extraAssetFilter` includes `.snap` files so `craneLib.cargoTest` runs snapshot assertions inside `nix flake check`.
- Deterministic `insta` golden snapshots cover:
  - Rendered Markdown cards (inbound message, outbound confirmation, revoke, error, and multi-line code blocks) in `src/core/display/tests.rs`.
  - Rendered terminal box tables (empty, ASCII, wide Unicode/CJK, and narrow-width wrapping) in `src/core/display/tests.rs`.
  - Normalized `config/schema.yaml` output in `src/config/tests.rs`.
  - Serialized MCP tool catalog JSON (alongside the `<= 4,500 B` byte-budget and zero-`$defs`/`$ref`/`oneOf`/`anyOf` assertions) in `src/protocol/mcp.rs`.
- `flake.nix` `devshells.default.packages` includes `pkgs.cargo-nextest` (while keeping `devShells.default` free of `self.packages` and `craneLib.devShell { checks = self.checks.${system}; }`) so developers and agents can run `cargo nextest run` for fast parallel per-test execution and clean failure isolation.

## Transition

- Add `insta` to `[dev-dependencies]` in `Cargo.toml` and update `Cargo.lock`.
- Update `flake.nix` `extraAssetFilter` to retain `.snap` files and add `pkgs.cargo-nextest` to `devshells.default.packages`.
- Add `insta` snapshot tests with deterministic redactions (no wall-clock timestamps or random IDs) in `src/core/display/tests.rs`, `src/config/tests.rs`, and `src/protocol/mcp.rs`, and commit the reviewed `.snap` files.
- Run `cargo test`, `cargo nextest run`, and `nix flake check` to verify all snapshots pass identically inside and outside the Nix sandbox.
