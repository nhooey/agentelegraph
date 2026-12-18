---
state: proposed
needs:
  - atomic-fs-and-path-helpers
  - chrono-utc-timestamps
  - adopt-shlex-and-wildmatch
  - adopt-anstyle-parse-and-etcetera
  - adopt-humantime
  - adopt-textwrap-and-comfy-table
  - unify-healthz-into-broker-client
  - shared-mcp-http-client
  - shared-hook-unwrapping-and-secret-cache
  - sqlite-row-mapping-dedup
  - dedup-bin-utilities
  - explicit-state-machines-and-typing
  - harness-adapter-and-nested-modules
observed-commit: 9c9f6b6
---

# DRY and crate adoption

## Observed state

Several foundational items in this plan—`chrono` UTC formatting, unified `/healthz` probing on `BrokerClient`, shared `McpHttpClient`, deduplicated SQLite `RawSessionRow` decoding, plus `src/cli/` nesting, `tests/` splits, dropping the `cmux` backend from `mux_e2e`, and extracting `workarounds/harness/antigravity`—have already landed on `master`, leaving a focused remaining set of low-level hand-rolled helpers and architectural cleanups:

- Atomic and owner-only file writers are still hand-rolled with `AtomicU64` temp-file counters or non-atomic `truncate(true)` writes across `src/hooks/antigravity/state_cache.rs`, `src/hooks/claude/secrets.rs`, and `src/hooks/timing.rs`, even though `tempfile` is already a direct dependency in `Cargo.toml`.
- POSIX shell quoting (`src/util/mod.rs`), `*`/`?` glob matching (`src/core/filter.rs`), ANSI escape stripping (`src/util/ansi.rs`), XDG cache/state directory resolution (`src/util/xdg.rs`, where config-dir resolution already moved to `cli-plugin-config` / `etcetera`), duration parsing/formatting (`src/bin/mux_e2e/cli.rs`, `src/core/display/format.rs`), Unicode word wrapping (`src/core/display/wrap.rs`), and Unicode box-drawn session tables (`src/core/display/table.rs`) are still hand-rolled where vetted crates (`shlex`, `wildmatch`, `anstyle-parse`, `etcetera`, `humantime`, `textwrap`, `comfy-table`, `which`) match or improve upon `agentelegraph`'s behavior.
- Claude and Antigravity hooks still duplicate recursive MCP tool-response JSON unwrapping, prompt-submit timing recording, filename sanitization (`claude/secrets.rs` vs. `util::xdg::sanitize_filename_component`), and `RegisterMode` parsing (`normalize_register_mode` vs. `RegisterMode::parse`).
- Auxiliary binaries (`src/bin/mux_e2e/` and `src/bin/live_agents_test.rs`) still duplicate `Harness::parse`, `PATH` executable lookup, and ephemeral port allocation.
- Launch PTY orchestration, Antigravity hooks, `src/setup/mod.rs`, and `src/bin/mux_e2e/` still encode lifecycle states with scattered booleans, raw `String` IDs and surface keys, interleaved I/O in planning helpers, six-way `match harness` dispatch (including duplicated `EMBEDDED_*` assets), and remaining large flat modules (`workarounds/harness/antigravity/src/canaries/probes.rs`, `src/bin/live_agents_test.rs`, `src/bin/mux_e2e/*`, `src/launch/pty/io.rs`).

## Non-goals

- Changing broker wire protocols, MCP tool schemas, HTTP endpoints, CLI flags, or configuration keys is out of scope; those belong to [Multi-bot reliability and observability](../12%20Multi-bot%20reliability%20and%20observability/_0-overview.md), [Uniform query and outbound status](../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md), and [Unread timeout alerts](../05%20Unread%20timeout%20alerts/_0-overview.md).
- Extracting storage or multiplexer plugin boundaries belongs to [Plugin runtime and config](../06%20Plugin%20runtime%20and%20config/_0-overview.md), [Multiplexer plugins](../07%20Multiplexer%20plugins/_0-overview.md), and [Storage plugins](../08%20Storage%20plugins/_0-overview.md).
- Rewriting `src/storage/sqlite/sessions.rs` for uniform queries or indexes is out of scope beyond the already-landed `decode_session_record` helper; [Uniform query and outbound status](../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md) owns the query schema and index migration.

## Rabbit holes

> [!WARNING]
> Adopt only well-vetted, `#![forbid(unsafe_code)]`-compatible crates whose semantics match or improve upon `agentelegraph`'s requirements; reject crates that break the macOS XDG contract (`dirs`) or hide low-level protocol controls needed by tests (`rmcp/client`).

- Do not enable `rmcp`'s `client` feature to replace the test/mock `McpHttpClient`: tests deliberately exercise raw JSON-RPC payloads, malformed headers, mid-stream cancellation notifications, and SSE edge cases that a high-level SDK hides.
- Do not change XDG directory semantics on macOS (`~/.config`, `~/.cache`, `~/.local/state`) by adopting `dirs`; use `etcetera::base_strategy::Xdg` so macOS and Linux stay identical.
- Do not adopt fallible or syntax-expanding glob crates (`globset`) where arbitrary workspace paths can contain literal `[` or `{`; use `wildmatch` to keep infallible `*`/`?` semantics.
- Do not introduce a circular Cargo workspace dependency from `workarounds/harness/antigravity` back onto the root `agentelegraph` crate.

## Architecture and domain split

This preparatory plan finishes cleaning up shared utilities, display rendering, hooks, auxiliary binaries, and internal harness dispatch without acting as a hard blocker on feature tracks:

- **Util:** introduce `src/util/fs.rs` (`tempfile::NamedTempFile::new_in` + `.persist()`), `src/util/path.rs` (`which::which` / `which::which_in`), direct `chrono` UTC formatting (landed), `shlex` + `wildmatch` for shell quoting and `*`/`?` globbing, and `anstyle-parse` + `etcetera` for VT100 ANSI stripping and XDG cache/state directories.
- **Display:** adopt `humantime` for checkpoint duration parsing and compact duration formatting, and adopt `textwrap` (with `unicode-width`) and `comfy-table` for Unicode-accurate message wrapping and terminal session tables.
- **Client & Storage (landed):** unified `/healthz` on `BrokerClient`, shared `McpHttpClient`, and shared `decode_session_record` in `src/storage/sqlite/sessions.rs`.
- **Hooks:** centralize recursive tool-response unwrapping, prompt-submit timing recording, and `RegisterMode::parse` reuse across Claude and Antigravity hooks.
- **Bins:** replace duplicated harness parsing, `PATH` resolution, and ephemeral port allocation across `src/bin/` with shared library helpers.
- **Architecture:** replace implicit boolean state and raw string IDs/surface keys with explicit state-machine enums and typed domain wrappers (`CancelPhase::Triggered`, `PostExitDrainCtx`, `SessionStartMode`, `decide_pre_register`, `ConversationId`/`SessionId`/`SessionSecret`/`SurfaceKey`, pure `plan_setup`, and typed `mux_e2e` state/DTOs), unify six-way `match harness` dispatch behind an internal `HarnessAdapter` trait, and split remaining large flat modules and inline test blocks into nested directory modules.

```mermaid
flowchart LR
  fs["Util (tempfile fs and which path)"]
  chrono["Util (chrono UTC timestamps)"]
  shlex["Util (shlex and wildmatch)"]
  ansi["Util (anstyle-parse and etcetera)"]
  humantime["Display (humantime durations)"]
  table["Display (textwrap and comfy-table)"]
  healthz["Client (unify healthz into BrokerClient)"]
  mcp["Client (shared McpHttpClient)"]
  hooks["Hooks (shared unwrapping and secret cache)"]
  sqlite["Storage (SQLite row mapping dedup)"]
  bins["Bins (dedup bin utilities)"]
  fsm["Architecture (explicit state machines and typing)"]
  adapter["Architecture (HarnessAdapter and nested modules)"]

  fs --> hooks
  fs --> bins
  fs --> fsm
  mcp --> fsm
  chrono --> humantime
  chrono --> bins
  shlex --> bins
  humantime --> bins
  fsm --> adapter
  bins --> adapter
```

See [_1-decisions.md](_1-decisions.md) for the crate-adoption evaluation matrix, the concrete constraints that reject other candidate crates, and why harnesses remain an internal `HarnessAdapter` trait instead of an external plugin domain.

## Desired state

- All atomic and owner-only file writes in the workspace go through `crate::util::fs` (`tempfile::NamedTempFile::new_in` + `.persist()`), and `PATH` executable lookups go through `crate::util::path` backed by `which` (`which::which` / `which::which_in`).
- `chrono` (`default-features = false, features = ["clock", "std"]`) backs UTC calendar formatting in both `src/core/display/format.rs` and `src/bin/mux_e2e/cli.rs` with zero hand-rolled civil-from-days math.
- `shlex` backs `crate::util::shell_quote` / `format_shell_command` / `format_shell_command_with_env`, and `wildmatch` backs `crate::core::filter::glob_match`.
- `anstyle-parse` backs `crate::util::ansi` (`AnsiStripper`, `strip_ansi_bytes`, `strip_ansi`), and `etcetera::base_strategy::Xdg` backs process-environment XDG cache/state directory resolution in `src/util/xdg.rs`.
- `humantime` backs checkpoint duration parsing in `src/bin/mux_e2e/cli.rs` and compact duration formatting in `src/core/display/format.rs`.
- `textwrap` (with `unicode-width`) and `comfy-table` (`presets::UTF8_FULL`) back Unicode-aware message wrapping in `src/core/display/wrap.rs` and terminal session tables in `src/core/display/table.rs`.
- All `/healthz` probing and exit-code constants live on `crate::client::BrokerClient`, one shared `crate::client::mcp::McpHttpClient` serves test and mock MCP HTTP callers, and `src/storage/sqlite/sessions.rs` decodes `SessionRecord` columns through one shared helper.
- Claude and Antigravity hooks share recursive tool-response unwrapping, prompt-submit timing recording, `util::xdg::sanitize_filename_component`, and `RegisterMode::parse`.
- Auxiliary binaries in `src/bin/` reuse `Harness::parse`, `util::shell_quote`, `util::format_shell_command`, `util::path::find_on_path`, and a shared ephemeral port helper with zero duplicate implementations.
- Launch PTY orchestration, Antigravity hooks, canonical `ENV_*` definitions, `src/setup/mod.rs`, and `src/bin/mux_e2e/` express lifecycle states and payloads through explicit enums, pure decision cores, and typed wrappers (`CancelPhase::Triggered`, `PostExitDrainCtx`, `SessionStartMode`, `decide_pre_register`, `ConversationId`/`SessionId`/`SessionSecret`/`SurfaceKey`, pure `plan_setup`, `AckScreenState`/`AckWaitPhase`, `PaneLiveness`/`ProcessStatus`, `LoopControl`, and typed `DesiredSpec`).
- One internal `HarnessAdapter` trait unifies harness-specific behavior across `core/harness.rs`, `launch/`, `setup/`, `hooks/`, `mux_e2e/reconcile.rs` (with zero duplicated `EMBEDDED_*` assets), and `live_agents_test`, and remaining large flat modules (`workarounds/harness/antigravity/src/canaries/probes.rs`, `src/bin/live_agents_test.rs`, `src/bin/mux_e2e/*`, `src/launch/pty/io.rs`) plus inline test blocks are split into cohesive nested directory modules and sibling `tests.rs` files.

### Check

- `cargo test --workspace` passes all unit, integration, CLI, hook, workaround, and driver tests with zero regressions.
- `cargo clippy --workspace --all-targets -- -D warnings` passes cleanly under `#![forbid(unsafe_code)]` and `unwrap_used`/`expect_used`/`panic` deny lints.
- `nix flake check` passes formatting, Rust builds, nextest checks, and flake output checks cleanly with updated `Cargo.toml` and `Cargo.lock`.
