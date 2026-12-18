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
  - nix/crane.nix
  - dev/checks/rust.nix
observed-commit: 9c9f6b6
---

# Extract pure-std core into Cargo workspace crate

## Observed state

`Cargo.toml` is already a Cargo workspace (`members = [".", "workarounds/harness/antigravity"]`, `resolver = "3"`, `[workspace.lints]`), yet the root `agentelegraph` crate still combines pure domain models (`src/core/`), HTTP/MCP servers (`axum`, `rmcp`), SQLite persistence (`rusqlite`), HTTP clients (`reqwest`), and async runtime plumbing (`tokio`).
Because every module shares the same `[dependencies]` table, nothing in the compiler stops a change in `src/core/` (such as `Query` ADTs, `BrokerState`, or `SessionSelector`) from accidentally importing `tokio`, `rusqlite`, or `reqwest`.

## Desired state

- The Cargo workspace (`Cargo.toml`) adds `[workspace.package]`, `[workspace.dependencies]`, and member `crates/agentelegraph-core` alongside `.` and `workarounds/harness/antigravity`, sharing `[workspace.lints]` (`unsafe_code = "forbid"` and Clippy deny lints).
- `crates/agentelegraph-core` owns pure-`std` domain types (`SessionId`, `MessageId`, `SessionRecord`, `MessageRecord`, `DeliveryState`, `RegisterMode`, `Harness`), `Query` ADTs and predicates (`SessionSelector`, `MessageFilter`), `CommandEnvelope` / `CallerAwareness`, and pure state machines (`BrokerState`, display formatting/wrapping helpers).
- `crates/agentelegraph-core/Cargo.toml` has zero I/O or runtime dependencies (`tokio`, `axum`, `rmcp`, `rusqlite`, `reqwest`, `portable-pty`, `rustix`), making accidental I/O coupling a compile-time error.
- `src/lib.rs` re-exports `agentelegraph_core` under `crate::core` (preserving ergonomic internal imports), and `nix/crane.nix` plus `dev/checks/rust.nix` build and test the workspace cleanly while keeping `devShells.default` free of `self.packages` and `craneLib.devShell { checks = self.checks.${system}; }`.

## Transition

- Add `crates/agentelegraph-core` to `workspace.members` in `Cargo.toml` alongside `.` and `workarounds/harness/antigravity`, extracting shared `[workspace.package]` and `[workspace.dependencies]` tables.
- Move pure-`std` domain models, `Query` ADTs, filter/selector logic, and `BrokerState` from `src/core/` into `crates/agentelegraph-core/src/`, re-exporting them from `src/core/mod.rs`.
- Verify `cargo tree -p agentelegraph-core` contains zero `tokio`, `axum`, `rmcp`, `rusqlite`, or `reqwest` crates.
- Update `nix/crane.nix` and `dev/checks/rust.nix` if needed for the new workspace member and run `cargo test`, `cargo clippy --workspace --all-targets -- -D warnings`, and `nix flake check`.
