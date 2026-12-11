---
state: proposed
needs:
  - 04 Uniform query and outbound status/goal
touches:
  - Cargo.toml
  - Cargo.lock
  - crates/agentelegraph-core/Cargo.toml
  - crates/agentelegraph-core/src/lib.rs
  - src/core/
  - src/lib.rs
  - flake.nix
observed-commit: d98b8ae
---

# Extract pure-std core into Cargo workspace crate

## Observed state

`agentelegraph` is a single-crate Cargo package whose `Cargo.toml` combines pure domain models (`src/core/`), HTTP/MCP servers (`axum`, `rmcp`), SQLite persistence (`rusqlite`), HTTP clients (`reqwest`), and async runtime plumbing (`tokio`).
Because every module shares the same `[dependencies]` table, nothing in the compiler stops a change in `src/core/` (such as `Query` ADTs, `BrokerState`, or `SessionSelector`) from accidentally importing `tokio`, `rusqlite`, or `reqwest`.

## Desired state

- The repository uses a Cargo workspace with `[workspace.package]`, `[workspace.dependencies]`, and `[workspace.lints]` (inheriting `unsafe_code = "forbid"` and Clippy deny lints) housing `crates/agentelegraph-core` alongside the root `agentelegraph` crate.
- `crates/agentelegraph-core` owns pure-`std` domain types (`SessionId`, `MessageId`, `SessionRecord`, `MessageRecord`, `DeliveryState`, `RegisterMode`, `Harness`), `Query` ADTs and predicates (`SessionSelector`, `MessageFilter`), `CommandEnvelope` / `CallerAwareness`, and pure state machines (`BrokerState`, display formatting/wrapping helpers).
- `crates/agentelegraph-core/Cargo.toml` has zero I/O or runtime dependencies (`tokio`, `axum`, `rmcp`, `rusqlite`, `reqwest`, `portable-pty`, `rustix`), making accidental I/O coupling a compile-time error.
- `src/lib.rs` re-exports `agentelegraph_core` under `crate::core` (preserving ergonomic internal imports), and `flake.nix` (`craneLib.buildDepsOnly` / `buildPackage` / `nix/checks/rust.nix`) builds and tests the workspace cleanly while keeping `devShells.default` free of `self.packages` and `craneLib.devShell { checks = self.checks.${system}; }`.

## Transition

- Convert `Cargo.toml` to a workspace (root package + `members = ["crates/agentelegraph-core"]`) with shared `[workspace.lints]` and `[workspace.dependencies]`.
- Move pure-`std` domain models, `Query` ADTs, filter/selector logic, and `BrokerState` from `src/core/` into `crates/agentelegraph-core/src/`, re-exporting them from `src/core/mod.rs`.
- Verify `cargo tree -p agentelegraph-core` contains zero `tokio`, `axum`, `rmcp`, `rusqlite`, or `reqwest` crates.
- Update `flake.nix` and `nix/checks/rust.nix` if needed for workspace builds and run `cargo test`, `cargo clippy --workspace --all-targets -- -D warnings`, and `nix flake check`.
