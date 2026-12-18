# Crate adoption and deduplication decisions

This document records the crate-adoption evaluation behind [DRY and crate adoption](_0-overview.md), distinguishing crates worth adopting from candidates rejected for semantic or behavioral mismatches.

## Guiding constraints

- Prefer well-vetted, `#![forbid(unsafe_code)]`-compatible crates over hand-rolled utilities when they match or improve upon `agentelegraph`'s semantics and testability; minor internal or UX behavior changes are acceptable when the crate is equal or better.
- Preserve `#![forbid(unsafe_code)]` in `Cargo.toml` and avoid pulling crates that introduce platform divergence or opaque behavior on macOS and Linux.
- Keep XDG Base Directory paths (`$XDG_CONFIG_HOME`, `$XDG_CACHE_HOME`, `$XDG_STATE_HOME` with `~/.config`, `~/.cache`, `~/.local/state` fallbacks) identical across macOS and Linux.

## Adopted crates

| Crate | Lockfile status | Role in this plan | Rationale |
| --- | --- | --- | --- |
| `tempfile` | Already a direct dependency in `Cargo.toml` | Atomic file writes via `NamedTempFile::new_in` + `.persist()` in `src/util/fs.rs` | Eliminates manual `AtomicU64` temp-file naming, guarantees same-filesystem atomic renames, cleans up on drop/error, and creates owner-only (`0o600`) files on Unix by default. |
| `chrono` (`default-features = false, features = ["clock", "std"]`) | Already transitive in `Cargo.lock` via `rmcp` | UTC timestamp formatting in `src/core/display/format.rs` and `src/bin/mux_e2e/cli.rs` | Replaces two hand-rolled Howard Hinnant civil-from-days implementations with audited calendar arithmetic and explicit formatting. |
| `which` | Net-new direct dependency | `PATH` executable lookup via `which::which` and `which::which_in` in `src/util/path.rs` | Replaces duplicated `PATH` scanning across `mux_e2e` and `workarounds/harness/antigravity` with cross-platform executable resolution while `which::which_in` preserves deterministic `PATH` injection in unit tests. |
| `shlex` | Already transitive in `Cargo.lock` | POSIX shell quoting via `shlex::try_quote` and `shlex::try_join` in `src/util/mod.rs` | Replaces hand-rolled quoting in `src/util/mod.rs` and `src/bin/mux_e2e/mux_tmux.rs` with audited POSIX shell escaping and explicit NUL-byte safety. |
| `wildmatch` | Net-new zero-dep direct dependency | Exact `*`/`?` wildcard matching via `wildmatch::WildMatch` in `src/core/filter.rs` | Matches `SessionFilter`'s documented `*`/`?` contract with infallible pattern construction and zero special-character surprises on workspace paths containing `[` or `{`. |
| `anstyle-parse` | Already transitive in `Cargo.lock` via `clap` | Streaming and slice ANSI escape stripping via `anstyle_parse::Parser` in `src/util/ansi.rs` | Replaces the hand-rolled CSI/OSC byte state machine with a full VT100/ANSI parser covering CSI, OSC, DCS, and charset sequences across arbitrary PTY chunk boundaries. |
| `etcetera` | Net-new direct dependency | Cross-platform XDG Base Directory resolution via `etcetera::base_strategy::Xdg` in `src/util/xdg.rs` | Enforces the XDG Base Directory specification identically on macOS and Linux (`~/.config`, `~/.cache`, `~/.local/state`), replacing hand-rolled process-environment XDG lookups. |
| `textwrap` (with `unicode-width`) | Net-new direct dependency | Unicode-aware word wrapping in `src/core/display/wrap.rs` | Replaces ~230 lines of hand-rolled plain and ANSI word-wrapping and long-word splitting with audited Unicode display-width wrapping while keeping a small SGR-carryover pass for colored cards. |
| `humantime` | Net-new direct dependency | Checkpoint duration parsing in `src/bin/mux_e2e/cli.rs` and compact duration formatting in `src/core/display/format.rs` | Replaces hand-rolled `s`/`m`/`h` checkpoint parsing (gaining standard durations like `1m30s`, `500ms`, `2h`) and replaces hand-rolled duration formatting with `humantime::format_duration` (rounding `>= 1s` to whole seconds for clean compact output). |
| `comfy-table` | Net-new direct dependency | Unicode box-drawn active-session tables (`presets::UTF8_FULL`) in `src/core/display/table.rs` | Replaces manual `┌─┬─┐` width math and fixes byte-length vs. Unicode display-width column alignment while preparing cleanly for additional columns in [Uniform query and outbound status](../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md). |

## Rejected crate candidates

| Candidate | Proposed area | Concrete constraint rejecting it |
| --- | --- | --- |
| `dirs` | XDG base directories (`src/util/xdg.rs`) | Resolves macOS config/cache/state to `~/Library/Application Support` and `~/Library/Caches`, breaking `agentelegraph`'s documented XDG contract; `etcetera::base_strategy::Xdg` is adopted instead. |
| `globset` | Session and workspace glob filtering (`src/core/filter.rs`) | Pattern compilation is fallible on unclosed `[` or `{` and treats character classes and braces as metacharacters, which surprises callers passing literal workspace paths; `wildmatch` is adopted instead to preserve infallible `*`/`?` semantics. |
| `rusqlite_migration` | SQLite schema migrations (`src/storage/sqlite/migrations.rs`) | Migrations are small, linear, embedded SQL files tracked with `PRAGMA user_version` in a single file while [Storage plugins](../08%20Storage%20plugins/_0-overview.md) keeps the built-in SQLite schema minimal. |
| `rmcp` (`client` feature) | Shared MCP HTTP client (`src/client/mcp.rs`) | Integration tests and mock peers need raw JSON-RPC request construction, intentional malformed-payload testing, explicit `notifications/cancelled` frames, `Mcp-Session-Id` header inspection, and raw SSE event verification that a high-level SDK abstracts away. |
| `dialoguer` | Interactive CLI prompts | `agentelegraph` is a non-interactive CLI and daemon designed for scripts and agent harnesses; an interactive TUI prompt library introduces terminal state handling with no current use case. |
| `figment` | Layered YAML/env/CLI config merging (`src/config/`) | `agentelegraph` requires per-leaf provenance tracking, strict schema parity against `config/schema.yaml`, and custom comment-preserving defaults (`config/defaults.yaml`); `figment` does not satisfy the strict schema and provenance contract planned in [Plugin runtime and config](../06%20Plugin%20runtime%20and%20config/_0-overview.md). |

## Internal `HarnessAdapter` trait vs. external harness plugins

Harnesses (`claude-code`, `codex`, `opencode`, `antigravity`) stay an internal Rust `HarnessAdapter` trait in [DRY and crate adoption](_0-overview.md) rather than becoming an external stdio JSON-RPC plugin domain alongside [Plugin runtime and config](../06%20Plugin%20runtime%20and%20config/_0-overview.md), [Multiplexer plugins](../07%20Multiplexer%20plugins/_0-overview.md), and [Storage plugins](../08%20Storage%20plugins/_0-overview.md):

| Option | Concrete constraint |
| --- | --- |
| External stdio JSON-RPC harness plugins (`06`–`08`) | Rejected because hook invocations run on the interactive agent hot path with a `< 50 ms` latency budget where spawning or multiplexing a second external process adds avoidable overhead and failure modes, and Antigravity (`agy`) launch orchestration depends on tight in-process PTY quirks (exit-banner byte scanning, scoped cancel-phase transitions, single-shot prompt injection, and surface-aware resume caching) that do not serialize cleanly across a generic JSON-RPC boundary. |
| Internal `HarnessAdapter` trait (`02`) | Adopted because it eliminates six-way `match harness` duplication and duplicated `EMBEDDED_*` assets across `core`, `launch`, `setup`, `hooks`, `mux_e2e`, and `live_agents_test` at zero runtime IPC cost while preserving full compile-time exhaustiveness and direct PTY access. |
