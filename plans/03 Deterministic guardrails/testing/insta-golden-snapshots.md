---
state: proposed
needs:
  - 02 DRY and crate adoption/goal
touches:
  - Cargo.toml
  - Cargo.lock
  - nix/crane.nix
  - src/config/tests.rs
  - src/core/display/tests.rs
  - src/protocol/mcp.rs
observed-commit: 9c9f6b6
---

# Insta golden snapshots for display and schemas

## Observed state

`dev/flake-module.nix` already ships `pkgs.cargo-nextest` in `devshells.default`, and `nix/crane.nix` plus `dev/checks/rust.nix` already run `agentelegraph-tests = craneBuild.nextest`.
However, display and schema regressions are still guarded only by brittle substring assertions:

- `src/core/display/tests.rs` checks rendered Markdown message cards and Unicode box-drawn terminal tables with verbose line-by-line and `.contains(...)` assertions that miss alignment shifts, stray blank lines, or border regressions.
- `src/config/tests.rs` validates `config/schema.yaml` parity, but has no golden snapshot diffing when config keys or descriptions drift.
- `src/protocol/mcp.rs` enforces the flat Draft 2020-12 MCP tool catalog schema byte budget for Antigravity CLI, but lacks a committed golden snapshot of the serialized tool catalog so reviewers can inspect exact byte-level schema changes in PR diffs.

## Desired state

- `insta` (with `yaml` and `json` features) is declared in `[dev-dependencies]` in `Cargo.toml`, and `nix/crane.nix` `extraFilesets` includes `.snap` snapshot files so `craneBuild.nextest` runs snapshot assertions offline inside `nix flake check`.
- Deterministic `insta` golden snapshots cover:
  - Rendered Markdown cards (inbound message, outbound confirmation, revoke, error, and multi-line code blocks) in `src/core/display/tests.rs`, replacing brittle line-by-line assertions alongside two `proptest` layout invariants.
  - Rendered terminal box tables (empty, ASCII, wide Unicode/CJK, and narrow-width wrapping) in `src/core/display/tests.rs`.
  - Normalized `config/schema.yaml` output in `src/config/tests.rs`.
  - Serialized MCP tool catalog JSON (alongside the `<= 4,500 B` byte-budget and zero-`$defs`/`$ref`/`oneOf`/`anyOf` assertions) in `src/protocol/mcp.rs`.

## Transition

- Add `insta` to `[dev-dependencies]` in `Cargo.toml` and update `Cargo.lock`.
- Update `nix/crane.nix` `extraFilesets` to include snapshot directories so `.snap` files are visible inside `nix flake check`.
- Replace brittle line-by-line assertions in `src/core/display/tests.rs` with `insta` golden snapshots (with deterministic redactions and zero wall-clock timestamps or random IDs) plus two `proptest` layout invariants.
- Add `insta` snapshot tests in `src/config/tests.rs` and `src/protocol/mcp.rs`, and commit the reviewed `.snap` files.
- Run `cargo nextest run --workspace` and `nix flake check` to verify all snapshots pass identically inside and outside the Nix sandbox.
