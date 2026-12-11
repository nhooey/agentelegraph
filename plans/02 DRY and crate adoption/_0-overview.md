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
observed-commit: d98b8ae
---

# DRY and crate adoption

## Observed state

Core modules, display helpers, hook handlers, auxiliary binaries, and integration tests duplicate or hand-roll several low-level building blocks across the workspace:

- Atomic and owner-only file writers are hand-rolled with `AtomicU64` temp-file counters or non-atomic `truncate(true)` writes across `src/hooks/antigravity/state_cache.rs`, `src/hooks/claude/secrets.rs`, `src/hooks/timing.rs`, and `src/bin/mux_e2e/mux_cmux.rs`, even though `tempfile` is already a direct dependency in `Cargo.toml`.
- Howard Hinnant's civil-from-days UTC calendar math is duplicated in `src/core/display/format.rs` and `src/bin/mux_e2e/cli.rs`, even though `chrono` is already compiled in `Cargo.lock` as a transitive dependency of `rmcp`.
- POSIX shell quoting (`src/util/mod.rs` and `src/bin/mux_e2e/mux_cmux.rs`), `*`/`?` glob matching (`src/core/filter.rs`), ANSI escape stripping (`src/util/ansi.rs`), XDG base-directory resolution (`src/util/xdg.rs`), duration parsing/formatting (`src/bin/mux_e2e/cli.rs`, `src/core/display/format.rs`), Unicode word wrapping (`src/core/display/wrap.rs`), and Unicode box-drawn session tables (`src/core/display/table.rs`) are hand-rolled even where well-vetted crates (`shlex`, `wildmatch`, `anstyle-parse`, `etcetera`, `humantime`, `textwrap`, `comfy-table`, `which`) match or improve upon `agentelegraph`'s behavior.
- `/healthz` probing is split between a standalone `src/healthz.rs` module (`fetch_healthz`, `probe_healthz`, `HealthzResponse`, `HealthzError`) and `BrokerClient::healthz` / `BrokerClient::wait_for_healthz` in `src/client/mod.rs`.
- Streamable HTTP MCP client logic (`initialize`, `list_tools`, `call_tool`, cancellation notifications, session deletion, and SSE/JSON-RPC response parsing) is duplicated across `src/bin/mux_e2e/mock_peer.rs`, `tests/e2e_broker.rs`, `tests/mux_e2e_driver.rs`, and `tests/upstream_workaround_canaries.rs`.
- Claude and Antigravity hooks duplicate recursive MCP tool-response JSON unwrapping, prompt-submit timing recording, filename sanitization (`claude/secrets.rs` vs. `util::xdg::sanitize_filename_component`), and `RegisterMode` parsing (`normalize_register_mode` vs. `RegisterMode::parse`).
- `src/storage/sqlite/sessions.rs` repeats identical 8-column SQLite row extraction and domain parsing in `list_sessions_sql` and `get_session_sql`.
- Auxiliary binaries (`src/bin/mux_e2e/`, `src/bin/check_agy_workarounds/`, and `src/bin/live_agents_test.rs`) duplicate `Harness::parse`, `util::shell_quote`/`format_shell_command`, `PATH` executable lookup, and ephemeral port allocation.
- Launch PTY orchestration, Antigravity hooks, `src/setup/mod.rs`, and `src/bin/mux_e2e/` still encode lifecycle states with scattered booleans, raw `String` IDs and surface keys, interleaved I/O in planning helpers, six-way `match harness` dispatch (including duplicated `EMBEDDED_*` assets), and large flat modules mixing production code with tests.

## Non-goals

- Changing broker wire protocols, MCP tool schemas, HTTP endpoints, CLI flags, or configuration keys is out of scope; those belong to [Uniform query and outbound status](../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md) and [Unread timeout alerts](../05%20Unread%20timeout%20alerts/_0-overview.md).
- Extracting storage or multiplexer plugin boundaries belongs to [Plugin runtime and config](../06%20Plugin%20runtime%20and%20config/_0-overview.md), [Multiplexer plugins](../07%20Multiplexer%20plugins/_0-overview.md), and [Storage plugins](../08%20Storage%20plugins/_0-overview.md).
- Rewriting `src/storage/sqlite/sessions.rs` for uniform queries or indexes is out of scope beyond factoring the shared `SessionRecord` row decoder; [Uniform query and outbound status](../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md) owns the query schema and index migration.

## Rabbit holes

> [!WARNING]
> Adopt only well-vetted, `#![forbid(unsafe_code)]`-compatible crates whose semantics match or improve upon `agentelegraph`'s requirements; reject crates that break the macOS XDG contract (`dirs`) or hide low-level protocol controls needed by tests (`rmcp/client`).

- Do not enable `rmcp`'s `client` feature to replace the test/mock `McpHttpClient`: tests deliberately exercise raw JSON-RPC payloads, malformed headers, mid-stream cancellation notifications, and SSE edge cases that a high-level SDK hides.
- Do not change XDG directory semantics on macOS (`~/.config`, `~/.cache`, `~/.local/state`) by adopting `dirs`; use `etcetera::base_strategy::Xdg` so macOS and Linux stay identical.
- Do not adopt fallible or syntax-expanding glob crates (`globset`) where arbitrary workspace paths can contain literal `[` or `{`; use `wildmatch` to keep infallible `*`/`?` semantics.

## Architecture and domain split

This preparatory plan cleans up shared utilities, display rendering, client code, hooks, SQLite row decoding, and test/driver binaries ahead of [Uniform query and outbound status](../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md) without acting as a hard blocker:

- **Util:** introduce `src/util/fs.rs` (`tempfile::NamedTempFile::new_in` + `.persist()`), `src/util/path.rs` (`which::which` / `which::which_in`), direct `chrono` (`default-features = false, features = ["clock", "std"]`) UTC formatting, `shlex` + `wildmatch` for shell quoting and `*`/`?` globbing, and `anstyle-parse` + `etcetera` for VT100 ANSI stripping and cross-platform XDG directories.
- **Display:** adopt `humantime` for checkpoint duration parsing and compact duration formatting, and adopt `textwrap` (with `unicode-width`) and `comfy-table` for Unicode-accurate message wrapping and terminal session tables.
- **Client:** fold `src/healthz.rs` into `BrokerClient` (`src/client/mod.rs`) and extract a shared Streamable HTTP `McpHttpClient` in `src/client/mcp.rs`.
- **Hooks:** centralize recursive tool-response unwrapping, prompt-submit timing recording, and `RegisterMode::parse` reuse across Claude and Antigravity hooks.
- **Storage:** factor a shared `decode_session_record` helper in `src/storage/sqlite/sessions.rs`.
- **Bins:** replace duplicated harness parsing, shell quoting, `PATH` resolution, and ephemeral port allocation across `src/bin/` with shared library helpers.
- **Architecture:** replace implicit boolean state and raw string IDs/surface keys with explicit state-machine enums and typed domain wrappers (`CancelPhase::Triggered`, `PostExitDrainCtx`, `SessionStartMode`, `decide_pre_register`, `SurfaceKey`, `ENV_*`, pure `plan_setup`, and typed `mux_e2e` state/DTOs), unify six-way `match harness` dispatch behind an internal `HarnessAdapter` trait, and split large flat modules and inline test blocks into nested directory modules.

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
- `chrono` (`default-features = false, features = ["clock", "std"]`) is a direct dependency in `Cargo.toml` and backs UTC calendar formatting in both `src/core/display/format.rs` and `src/bin/mux_e2e/cli.rs` with zero hand-rolled civil-from-days math.
- `shlex` (promoted from `Cargo.lock`) backs `crate::util::shell_quote` / `format_shell_command` / `format_shell_command_with_env`, and `wildmatch` backs `crate::core::filter::glob_match`.
- `anstyle-parse` (promoted from `Cargo.lock`) backs `crate::util::ansi` (`AnsiStripper`, `strip_ansi_bytes`, `strip_ansi`), and `etcetera::base_strategy::Xdg` backs process-environment XDG directory resolution in `crate::util::xdg`.
- `humantime` backs checkpoint duration parsing in `src/bin/mux_e2e/cli.rs` and compact duration formatting in `src/core/display/format.rs`.
- `textwrap` (with `unicode-width`) and `comfy-table` (`presets::UTF8_FULL`) back Unicode-aware message wrapping in `src/core/display/wrap.rs` and terminal session tables in `src/core/display/table.rs`.
- `src/healthz.rs` does not exist and all `/healthz` probing and exit-code constants live on `crate::client::BrokerClient` (`src/client/mod.rs`).
- One shared `crate::client::mcp::McpHttpClient` serves `src/bin/mux_e2e/mock_peer.rs`, `tests/e2e_broker.rs`, `tests/mux_e2e_driver.rs`, and `tests/upstream_workaround_canaries.rs`.
- Claude and Antigravity hooks share recursive tool-response unwrapping, prompt-submit timing recording, `util::xdg::sanitize_filename_component`, and `RegisterMode::parse`.
- `src/storage/sqlite/sessions.rs` decodes `SessionRecord` columns through one shared helper across `list_sessions_sql` and `get_session_sql`.
- Auxiliary binaries in `src/bin/` reuse `Harness::parse`, `util::shell_quote`, `util::format_shell_command`, `util::path::find_on_path`, and a shared ephemeral port helper with zero duplicate implementations.
- Launch PTY orchestration, Antigravity hooks, canonical `ENV_*` definitions, `src/setup/mod.rs`, and `src/bin/mux_e2e/` express lifecycle states and payloads through explicit enums, pure decision cores, and typed wrappers (`CancelPhase::Triggered`, `PostExitDrainCtx`, `SessionStartMode`, `decide_pre_register`, `ConversationId`/`SessionId`/`SessionSecret`/`SurfaceKey`, pure `plan_setup`, `AckScreenState`/`AckWaitPhase`, `PaneLiveness`/`ProcessStatus`, `LoopControl`, and typed `DesiredSpec`).
- One internal `HarnessAdapter` trait unifies harness-specific behavior across `core/harness.rs`, `launch/`, `setup/`, `hooks/`, `mux_e2e/reconcile.rs` (with zero duplicated `EMBEDDED_*` assets), and `live_agents_test`, and large flat modules plus inline test blocks are split into cohesive nested directory modules and sibling `tests.rs` files.

### Check

- `cargo test` passes all unit, integration, CLI, hook, and driver tests with zero regressions.
- `cargo clippy --all-targets --all-features -- -D warnings` passes cleanly under `#![forbid(unsafe_code)]` and `unwrap_used`/`expect_used`/`panic` deny lints.
- `nix flake check` passes formatting, Rust builds, and flake output checks cleanly with updated `Cargo.toml` and `Cargo.lock`.
