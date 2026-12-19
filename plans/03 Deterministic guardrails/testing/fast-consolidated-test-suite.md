---
state: implemented
needs:
  - 02 DRY and crate adoption/goal
  - proptest-differential-and-chunk-fuzz
  - insta-golden-snapshots
touches:
  - Cargo.toml
  - nix/crane.nix
  - src/bin/mux_e2e/cli.rs
  - src/broker/tests/
  - src/cli/harness/launch/mod.rs
  - src/client/mod.rs
  - src/hooks/antigravity/client.rs
  - src/launch/mux_title.rs
  - src/launch/pty/tests.rs
  - src/storage/contract_tests.rs
  - src/storage/sqlite/mod.rs
  - src/storage/sqlite/tests.rs
  - src/util/fs.rs
  - tests/
---

# Fast consolidated test suite and virtual time

## Observed state

`dev/checks/rust.nix` already runs `agentelegraph-tests = craneBuild.nextest` via `nix/crane.nix`, and `tests/e2e_broker/`, `tests/mux_e2e_driver/`, and `tests/workarounds/` are organized into focused submodule directories.
However, integration linking, redundant subprocess or in-process scenarios, real-time sleeps, and temporary SQLite files still slow down local iteration and `nix flake check`:

- `tests/` links eight separate integration test binaries (`config_cli`, `e2e_broker`, `launch_cli`, `mcp_proxy`, `mux_e2e_driver`, `preview_cli`, `push_channels`, and `workarounds`), paying the full link cost on every edit.
- `tests/e2e_broker/` duplicates some in-process broker scenarios already covered by `src/broker/tests/`, `tests/launch_cli.rs` spawns subprocesses for pure `--dry-run` matrix checks, and `tests/mux_e2e_driver/cli.rs` spawns subprocesses to verify `clap` argument validation.
- Async tests in `src/broker/tests/wait.rs`, `src/client/mod.rs`, and `src/launch/pty/io.rs` wait on real wall-clock timers instead of paused virtual time.
- Non-reopen tests in `src/storage/sqlite/tests.rs` and `tests/e2e_broker/` create temporary SQLite files on disk via `SqliteStore::open` where an in-memory `SqliteStore::open_in_memory()` helper suffices.

## Desired state

- Integration test binaries under `tests/` consolidate into one `tests/integration.rs` binary organized under `tests/integration/` modules, linking one integration binary per edit instead of eight.
- Integration tests focus strictly on end-to-end boundaries:
  - `e2e_broker` tests transport, HTTP, SSE, multi-bot workflows, persistence, and restart behavior without duplicating in-process broker unit tests.
  - Pure `--dry-run` matrix checks from `launch_cli` run as in-process unit tests rather than subprocess spawns.
  - `clap` validation checks from `mux_e2e_driver` run via `Cli::try_parse_from` unit tests rather than subprocess spawns.
- Async timer tests in `src/broker/tests/wait.rs`, `src/client/mod.rs`, and `src/launch/pty/io.rs` use `tokio::time::pause()` and `tokio::time::advance()`, keeping `cargo test --lib` under `0.5 s`.
- `SqliteStore::open_in_memory()` serves non-reopen SQLite tests in `src/storage/sqlite/tests.rs` and `tests/integration/`, reserving temp-file `SqliteStore::open` strictly for persistence, migration, and restart tests.
- `agentelegraph-tests` in `nix/crane.nix` / `dev/checks/rust.nix` runs unoptimized test builds (`CARGO_PROFILE = ""` or `opt-level = 0`) under `craneBuild.nextest` while `devshells.default` stays free of `self.packages`.

## Transition

- Add `SqliteStore::open_in_memory()` in `src/storage/sqlite/mod.rs` and migrate non-reopen tests in `src/storage/sqlite/tests.rs` and `tests/` onto it.
- Consolidate `tests/` binaries (`config_cli`, `e2e_broker`, `launch_cli`, `mcp_proxy`, `mux_e2e_driver`, `preview_cli`, `push_channels`, `workarounds`) into `tests/integration.rs` and `tests/integration/` submodules.
- Prune duplicated in-process broker scenarios from `e2e_broker` while preserving full HTTP, MCP, SSE, multi-bot workflow, persistence, and restart coverage.
- Move pure `--dry-run` matrix tests out of `launch_cli` into unit tests and move `clap` argument-validation spawns out of `mux_e2e_driver` into `Cli::try_parse_from` unit tests.
- Convert wall-clock sleeps and timeouts in `src/broker/tests/wait.rs`, `src/client/mod.rs`, and `src/launch/pty/io.rs` tests to `tokio::time::pause()` plus `tokio::time::advance()`.
- Ensure `agentelegraph-tests` in `nix/crane.nix` / `dev/checks/rust.nix` compiles tests unoptimized and run `cargo test --lib`, `cargo nextest run --workspace`, and `nix flake check` to confirm `< 0.5 s` library test runtime and full suite parity.
