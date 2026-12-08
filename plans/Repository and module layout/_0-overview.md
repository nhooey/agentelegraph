---
state: proposed
needs:
  - hooks-and-cli-hook-nesting
  - broker-and-storage-nesting
  - config-and-core-model-nesting
  - launch-and-cli-nesting
  - plugins-and-fixtures-layout
  - nix-module-and-checks-layout
  - mux-e2e-rust-rewrite
observed-commit: a92ea30
---

# Repository and module layout

## Observed state

Several core Rust modules have grown into multi-thousand-line files that bundle unrelated concerns and repeatedly cause git merge conflicts across parallel pull requests (measured on `origin/master`):

| File or directory | Current footprint | Architectural and merge-collision issue |
| --- | --- | --- |
| `src/broker/mod.rs` | 2,912 lines | Combines `BrokerService`, auth, registration, send, wait, cancel, and unit tests in one file (4 recent commits). |
| `src/config/mod.rs` | 1,755 lines | Combines config structs, env parsing, layered merge, provenance, schema generation, validation, and tests (4 recent commits). |
| `src/core/model.rs` | 1,434 lines | Combines ID newtypes, session records, message records, delivery states, and domain errors in one flat file. |
| `src/launch/pty.rs` and `src/launch/mod.rs` | 1,313 + 1,297 lines | Hottest churn spot in the repo (6 recent commits in `src/launch/mod.rs`, 6 in `src/cli/launch.rs`); PTY state machine and OS I/O are interleaved. |
| `src/storage/sqlite.rs` | 1,096 lines | Mixes SQLite open/migrations, session queries, message queries, and tests in one file. |
| `src/hooks/claude.rs`, `src/hooks/antigravity.rs`, `src/cli/hook.rs` | 1,085 + 914 + 277 lines | Each harness packs client/secret helpers, state caching, and every hook event handler into a single file. |
| `plugins/` | 4 flat harness dirs | Mixes client harness plugins directly under `plugins/` with no separation from future broker plugins (`storage`, `multiplexers`). |
| `tests/fixtures/` | 13 flat files | Mixes `launch_*`, `mock_agy_*`, and `fake_cmux`/`test_cmux_*`/`test_live_*` scripts in one directory. |
| `tools/` | 4,075 lines across 18 files (2,825 Bash, 951 Python, 299 `jq`) | Duplicates `BrokerClient`, MCP HTTP calls, mock peers, ANSI stripping, and SQLite/JSON inspection outside Rust and requires a runtime `python3`/`jq` wrapper in `flake.nix`. |
| `nix/` and `flake.nix` | 5 flat `nix/` files + 471-line `flake.nix` | Service modules and check derivations are not separated under `nix/modules/` and `nix/checks/`. |

## Non-goals

- Decomposing `src/core/display.rs` (2,749 lines) is already owned by [Codebase refactoring and skill compliance](../Codebase%20refactoring%20and%20skill%20compliance/remove-hardcoded-display-defaults.md) and is excluded here to avoid duplicate ownership.
- Changing runtime behavior, wire protocols, CLI flags, SQLite schemas, or configuration semantics is out of scope; every leaf in this plan is a strictly behavior-preserving structural reorganization.
- Implementing new broker storage or multiplexer plugins under `plugins/storage/` and `plugins/multiplexers/` belongs to [Plugins](../Plugins/README.md).
- Rewriting `src/bin/check_agy_workarounds/` (already nested into `cli.rs`, `main.rs`, `mock_server.rs`, `probes.rs`, `report.rs`, `runtime.rs`) is unnecessary.
- Replacing tiny ~10–30 line fake-executable `#!/bin/sh` stubs under `tests/fixtures/` with Rust binaries is intentionally out of scope because trivial mock CLI stubs are clearer and faster to maintain as small shell scripts.

## Rabbit holes

- Do not break public crate import paths (`crate::broker::*`, `crate::config::*`, `crate::core::model::*`, `crate::hooks::*`, `crate::launch::*`, `crate::storage::*`) when splitting a file into a directory module; preserve every existing public symbol via `pub use` re-exports in each `mod.rs` so sibling modules and integration tests do not churn unnecessarily.
- Do not move files tracked by `flake.nix` (`extraAssetFilter`, `agent-plugins-nix` plugin paths, `shellcheck` check arguments, `muxE2eApp`, or `nix/modules/*` imports) without updating every corresponding `flake.nix` reference in the same atomic commit and verifying `nix flake check`.
- Do not mix behavioral refactors or feature additions into structural move/split commits; keep diffs pure so `git log --follow` and reviewers can verify zero behavior change cleanly.

## Desired state

- Running `tree` on the repository immediately reveals the full system architecture: pure domain core (`src/core/`), live broker orchestration (`src/broker/`), persistence (`src/storage/`), wire/server/client (`src/protocol/`, `src/server/`, `src/client/`, `src/channels/`), layered config (`src/config/`), per-harness hooks (`src/hooks/`), launch orchestration (`src/launch/`), thin CLI dispatch (`src/cli/`), standalone Rust binaries (`src/bin/check_agy_workarounds/`, `src/bin/mux_e2e/`), clearly separated plugins (`plugins/harnesses/`, `plugins/storage/`, `plugins/multiplexers/`), grouped test fixtures (`tests/fixtures/{launch,mux,agy}/`), and modular Nix definitions (`nix/modules/`, `nix/checks/`).
- The 4,075-line Bash/Python/`jq` `tools/agentelegraph-mux-e2e` driver is replaced by a pure-Rust `src/bin/mux_e2e/` binary reusing `agentelegraph`'s own `BrokerClient`, `serde_json`, `clap`, `tokio`, `rusqlite`, and `crate::util::ansi` while preserving the exact CLI contract and exit codes.
- No production Rust source file in the reorganized domains bundles multiple orthogonal responsibilities, eliminating recurring merge collisions across parallel feature PRs.
- Every reorganized Rust module preserves its public API via `pub use` re-exports in `mod.rs`.
- `flake.nix` source filters, plugin packaging paths, `shellcheck` targets, `mux-integration-test` app, and module evaluation checks stay 100% aligned with the new layout.

### Check

- `cargo test` passes all unit, integration, and property tests with zero regressions.
- `cargo clippy --all-targets -- --deny warnings` passes cleanly with zero new warnings.
- `nix fmt` and `nix flake check` pass all Rust builds, Clippy checks, `shellcheck` checks, `mux-e2e-cli`, `agy-workaround-canary`, `harness-permissions`, and Darwin/Home Manager module evaluations.
- `nix run .#mux-integration-test -- --help` succeeds cleanly.
