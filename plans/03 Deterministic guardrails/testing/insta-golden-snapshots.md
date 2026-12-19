---
state: implemented
needs:
  - 02 DRY and crate adoption/goal
touches:
  - Cargo.toml
  - Cargo.lock
  - nix/crane.nix
  - src/core/display/card.rs
  - src/core/display/ir.rs
  - src/core/display/mod.rs
  - src/core/display/snapshots/
  - src/core/display/table.rs
  - src/core/display/tests.rs
  - src/core/display/tool_card.rs
  - src/protocol/mcp.rs
  - src/protocol/snapshots/
---

# Insta golden snapshots for display and schemas

## Observed state

`dev/flake-module.nix` already ships `pkgs.cargo-nextest` in `devshells.default`, and `nix/crane.nix` plus `dev/checks/rust.nix` already run `agentelegraph-tests = craneBuild.nextest`.
However, display and protocol schema regressions were still guarded only by brittle substring assertions:

- `src/core/display/` mixed structured view construction with string formatting, so `src/core/display/tests.rs` relied on verbose line-by-line and `.contains(...)` assertions that broke on layout tweaks while missing border or alignment regressions.
- `src/protocol/mcp.rs` enforces the flat Draft 2020-12 MCP tool catalog schema byte budget for Antigravity CLI, but lacked a committed golden snapshot of the serialized tool catalog so reviewers can inspect exact byte-level schema changes in PR diffs.

## Desired state

- `insta` (with `json` feature) is declared in `[dev-dependencies]` in `Cargo.toml`, and `nix/crane.nix` `extraFilesets` includes `.snap` snapshot files so `craneBuild.nextest` runs snapshot assertions offline inside `nix flake check`.
- `src/core/display/` separates pure structured view construction (`DisplayCard`, `SessionsTable`, `DisplayView` in `src/core/display/ir.rs`) from final string projection (`render_markdown`, `render_terminal`, `render_plain`, `render_table`), keeping existing public formatting entrypoints as thin compositions.
- Semantic, content, and edge cases are tested directly against the structured display IR in `src/core/display/tests.rs`, paired with two `proptest` layout invariants and three minimal renderer projection snapshots (Markdown card, terminal box card, and Unicode sessions table).
- `src/protocol/mcp.rs` commits one `insta` JSON golden snapshot of the serialized 6-tool flat Draft 2020-12 MCP tool catalog alongside the `<= 4,500 B` byte-budget and zero-`$defs`/`$ref`/`oneOf`/`anyOf` assertions (`config/schema.yaml` remains guarded directly by its existing committed golden-file parity test).

## Transition

- Add `insta` (`features = ["json"]`) to `[dev-dependencies]` in `Cargo.toml` and update `Cargo.lock`.
- Update `nix/crane.nix` `extraFilesets` to include `.snap` files under `src/` and `tests/` so snapshots are visible inside `nix flake check`.
- Introduce the pure display IR (`src/core/display/ir.rs`) and refactor card, table, and tool-card formatters into `build_*` and `render_*` stages.
- Replace brittle line-by-line assertions in `src/core/display/tests.rs` with IR unit tests, three minimal renderer projection snapshots, and two `proptest` layout invariants.
- Add the `insta` JSON snapshot test in `src/protocol/mcp.rs` and commit all four reviewed `.snap` files.
- Run scoped tests, `cargo clippy`, `cargo fmt`, `nixfmt`, and `plans check` to verify all checks pass cleanly.
