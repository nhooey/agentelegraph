# Crate adoption and deduplication decisions

This document records the crate-adoption evaluation behind [DRY and crate adoption](_0-overview.md), distinguishing crates worth adopting from candidates rejected in favor of `std` or existing internal modules.

## Guiding constraints

- Prefer zero net-new runtime crates in `Cargo.lock` when `std` or an already-present dependency covers the need cleanly.
- Preserve `#![forbid(unsafe_code)]` in `Cargo.toml` and avoid pulling crates that introduce platform divergence or opaque behavior on macOS and Linux.
- Keep XDG Base Directory paths (`$XDG_CONFIG_HOME`, `$XDG_CACHE_HOME`, `$XDG_STATE_HOME` with `~/.config`, `~/.cache`, `~/.local/state` fallbacks) identical across macOS and Linux.

## Adopted crates

| Crate | Lockfile status | Role in this plan | Rationale |
| --- | --- | --- | --- |
| `tempfile` | Already a direct dependency in `Cargo.toml` | Atomic file writes via `NamedTempFile::new_in` + `.persist()` in `src/util/fs.rs` | Eliminates manual `AtomicU64` temp-file naming, guarantees same-filesystem atomic renames, cleans up on drop/error, and creates owner-only (`0o600`) files on Unix by default. |
| `chrono` (`default-features = false, features = ["clock", "std"]`) | Already transitive in `Cargo.lock` via `rmcp` | UTC timestamp formatting in `src/core/display/format.rs` and `src/bin/mux_e2e/cli.rs` | Zero new crates in `Cargo.lock`; replaces two hand-rolled Howard Hinnant civil-from-days implementations with audited calendar arithmetic and explicit formatting. |

## Rejected crate candidates

| Candidate | Proposed area | Concrete constraint rejecting it |
| --- | --- | --- |
| `dirs` / `etcetera` | XDG base directories (`src/util/xdg.rs`) | `dirs` resolves macOS config/cache/state to `~/Library/Application Support` and `~/Library/Caches`, breaking `agentelegraph`'s documented XDG contract; `etcetera` adds a new crate for logic already covered cleanly and hermetically by pure-`std` `src/util/xdg.rs` with injectable lookup tests. |
| `globset` / `wildmatch` | Session and workspace glob filtering (`src/core/filter.rs`) | Current glob matching is a small, bounded, pure-`std` wildcard matcher with zero regex backtracking risk; `globset` pulls `regex-automata`/`aho-corasick`, and `wildmatch` adds a dependency without reducing complexity or unlocking needed syntax. |
| `rusqlite_migration` | SQLite schema migrations (`src/storage/sqlite/migrations.rs`) | Migrations are small, linear, embedded SQL files tracked with `PRAGMA user_version` in a single file; adding a migration framework crate adds boilerplate and indirection while [Storage plugins](../Storage%20plugins/_0-overview.md) keeps the built-in SQLite schema minimal. |
| `rmcp` (`client` feature) | Shared MCP HTTP client (`src/client/mcp.rs`) | Integration tests and mock peers need raw JSON-RPC request construction, intentional malformed-payload testing, explicit `notifications/cancelled` frames, `Mcp-Session-Id` header inspection, and raw SSE event verification that a high-level SDK abstracts away; enabling `rmcp/client` also expands compile time without replacing those test needs. |
| `dialoguer` | Interactive CLI prompts | `agentelegraph` is a non-interactive CLI and daemon designed for scripts and agent harnesses; adding an interactive TUI prompt library introduces terminal state handling and dependencies with no current use case. |
| `figment` | Layered YAML/env/CLI config merging (`src/config/`) | `agentelegraph` requires per-leaf provenance tracking, strict schema parity against `config/schema.yaml`, and custom comment-preserving defaults (`config/defaults.yaml`); `figment` adds heavy macro/provider machinery without satisfying the strict schema and provenance contract planned in [Plugin runtime and config](../Plugin%20runtime%20and%20config/_0-overview.md). |
| `humantime` | Compact duration formatting (`src/core/display/format.rs`) | `format_humantime_ms` uses custom compact rounding rules (`<1000ms` as `420ms`, `<60s` as `4.2s` tenths, `>=60s` as `1m 12s`) that differ from `humantime`'s exact multi-unit output (`1m 12s 340ms`), and the helper is ~20 lines of pure `std`. |
| `anstyle-parse` | ANSI escape stripping (`src/util/ansi.rs`) | `src/util/ansi.rs` is a small, well-tested pure-`std` CSI/OSC stripper; adding `anstyle-parse` introduces a new crate and state-machine trait adapter for negligible line savings. |
| `which` | `PATH` executable lookup (`src/util/path.rs`) | `which` adds a new crate (and transitive `either`/`home`/`rustix` feature surface) for a ~15-line `std::env::split_paths` + Unix `0o111` permission check that needs deterministic injection in tests; a pure-`std` `crate::util::path::find_on_path` keeps zero new dependencies. |
