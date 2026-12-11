---
state: proposed
needs:
  - 02 DRY and crate adoption/goal
  - proptest-differential-and-chunk-fuzz
  - insta-snapshots-and-nextest
touches:
  - tests/
  - src/broker/tests/wait.rs
  - src/client/mod.rs
  - src/launch/pty/io.rs
  - src/storage/sqlite/tests.rs
  - nix/checks/rust.nix
  - flake.nix
observed-commit: d98b8ae
---

# Fast consolidated test suite and virtual time

## Observed state

Integration linking, redundant subprocess or in-process scenarios, real-time sleeps, temporary SQLite files, and optimized Nix test builds slow down both local iteration and `nix flake check`:

- `tests/` compiles five separate integration test binaries (`tests/e2e_broker.rs`, `tests/launch_cli.rs`, `tests/mux_e2e_driver.rs`, `tests/preview_cli.rs`, and `tests/upstream_workaround_canaries.rs`), paying the full link cost five times on every edit.
- `tests/e2e_broker.rs` duplicates in-process broker scenarios already covered by `src/broker/tests/`, `tests/launch_cli.rs` spawns subprocesses for pure `--dry-run` matrix checks, and `tests/mux_e2e_driver.rs` spawns subprocesses to verify `clap` argument validation.
- Async tests in `src/broker/tests/wait.rs`, `src/client/mod.rs`, and `src/launch/pty/io.rs` wait on real wall-clock timers instead of paused virtual time.
- Non-reopen tests in `src/storage/sqlite/tests.rs` and `tests/e2e_broker.rs` create temporary SQLite files on disk via `SqliteStore::open` where `SqliteStore::open_in_memory()` suffices.
- `agentelegraph-tests` in `nix/checks/rust.nix` builds tests with release optimization via `craneLib.cargoTest` instead of unoptimized test compilation with `craneLib.cargoNextest`.

## Desired state

- All integration tests compile into a single `tests/integration.rs` binary organized under `tests/integration/` modules, linking one integration binary per edit instead of five.
- Integration tests focus strictly on end-to-end boundaries:
  - `e2e_broker` tests transport, HTTP, SSE, persistence, and restart behavior without duplicating in-process broker unit tests.
  - Pure `--dry-run` matrix checks from `launch_cli` run as in-process unit tests rather than subprocess spawns.
  - `clap` validation checks from `mux_e2e_driver` run via `Cli::try_parse_from` unit tests rather than subprocess spawns.
- Async timer tests in `src/broker/tests/wait.rs`, `src/client/mod.rs` (post-`healthz` fold), and `src/launch/pty/io.rs` use `tokio::time::pause()` and `tokio::time::advance()`, keeping `cargo test --lib` under `0.5 s`.
- Non-reopen SQLite and `e2e_broker` tests use `SqliteStore::open_in_memory()`, reserving temp-file `SqliteStore::open` strictly for persistence, migration, and restart tests.
- `agentelegraph-tests` in `nix/checks/rust.nix` compiles tests unoptimized (`CARGO_PROFILE = ""` or `opt-level = 0`) and executes them through `craneLib.cargoNextest`, while `devShells.default` stays free of `self.packages`.

## Transition

- Consolidate `tests/{e2e_broker,launch_cli,mux_e2e_driver,preview_cli,upstream_workaround_canaries}.rs` into `tests/integration.rs` and `tests/integration/` submodules.
- Prune duplicated in-process broker scenarios from `e2e_broker` while retaining HTTP, SSE, transport, persistence, and restart coverage.
- Move pure `--dry-run` matrix tests out of `launch_cli` into unit tests and move `clap` argument-validation spawns out of `mux_e2e_driver` into `Cli::try_parse_from` unit tests.
- Convert wall-clock sleeps and timeouts in `src/broker/tests/wait.rs`, `src/client/mod.rs`, and `src/launch/pty/io.rs` tests to `tokio::time::pause()` plus `tokio::time::advance()`.
- Switch non-reopen SQLite and `e2e_broker` test helpers from `SqliteStore::open` to `SqliteStore::open_in_memory()`.
- Update `agentelegraph-tests` in `nix/checks/rust.nix` to run `craneLib.cargoNextest` with unoptimized test compilation (`CARGO_PROFILE = ""` or `opt-level = 0`) and confirm `devShells.default` does not depend on `self.packages`.
- Run `cargo test --lib`, `cargo nextest run`, and `nix flake check` to confirm `< 0.5 s` library test runtime and full suite parity.
