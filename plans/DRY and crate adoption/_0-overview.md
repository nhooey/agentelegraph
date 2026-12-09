---
state: proposed
needs:
  - atomic-fs-and-path-helpers
  - chrono-utc-timestamps
  - unify-healthz-into-broker-client
  - shared-mcp-http-client
  - shared-hook-unwrapping-and-secret-cache
  - sqlite-row-mapping-dedup
  - dedup-bin-utilities
observed-commit: 98a6b0c
---

# DRY and crate adoption

## Observed state

Core modules, hook handlers, auxiliary binaries, and integration tests duplicate several low-level building blocks across the workspace:

- Atomic and owner-only file writers are hand-rolled with `AtomicU64` temp-file counters or non-atomic `truncate(true)` writes across `src/hooks/antigravity/state_cache.rs`, `src/hooks/claude/secrets.rs`, `src/hooks/timing.rs`, and `src/bin/mux_e2e/mux_cmux.rs`, even though `tempfile` is already a direct dependency in `Cargo.toml`.
- Howard Hinnant's civil-from-days UTC calendar math is duplicated in `src/core/display/format.rs` and `src/bin/mux_e2e/cli.rs`, even though `chrono` is already compiled in `Cargo.lock` as a transitive dependency of `rmcp`.
- `/healthz` probing is split between a standalone `src/healthz.rs` module (`fetch_healthz`, `probe_healthz`, `HealthzResponse`, `HealthzError`) and `BrokerClient::healthz` / `BrokerClient::wait_for_healthz` in `src/client/mod.rs`.
- Streamable HTTP MCP client logic (`initialize`, `list_tools`, `call_tool`, cancellation notifications, session deletion, and SSE/JSON-RPC response parsing) is duplicated across `src/bin/mux_e2e/mock_peer.rs`, `tests/e2e_broker.rs`, `tests/mux_e2e_driver.rs`, and `tests/upstream_workaround_canaries.rs`.
- Claude and Antigravity hooks duplicate recursive MCP tool-response JSON unwrapping, prompt-submit timing recording, filename sanitization (`claude/secrets.rs` vs. `util::xdg::sanitize_filename_component`), and `RegisterMode` parsing (`normalize_register_mode` vs. `RegisterMode::parse`).
- `src/storage/sqlite/sessions.rs` repeats identical 8-column SQLite row extraction and domain parsing in `list_sessions_sql` and `get_session_sql`.
- Auxiliary binaries (`src/bin/mux_e2e/`, `src/bin/check_agy_workarounds/`, and `src/bin/live_agents_test.rs`) duplicate `Harness::parse`, `util::shell_quote`/`format_shell_command`, `PATH` executable lookup, and ephemeral port allocation.

## Non-goals

- Changing broker wire protocols, MCP tool schemas, HTTP endpoints, CLI flags, or configuration keys is out of scope; those belong to [Uniform query and outbound status](../Uniform%20query%20and%20outbound%20status/_0-overview.md) and [Unread timeout alerts](../Unread%20timeout%20alerts/_0-overview.md).
- Extracting storage or multiplexer plugin boundaries belongs to [Plugin runtime and config](../Plugin%20runtime%20and%20config/_0-overview.md), [Multiplexer plugins](../Multiplexer%20plugins/_0-overview.md), and [Storage plugins](../Storage%20plugins/_0-overview.md).
- Adding net-new third-party runtime crates to `Cargo.lock` is out of scope; this plan reuses already-present crates (`tempfile`, transitive `chrono`) and pure-`std` helpers (see [_1-decisions.md](_1-decisions.md)).
- Rewriting `src/storage/sqlite/sessions.rs` for uniform queries or indexes is out of scope beyond factoring the shared `SessionRecord` row decoder; [Uniform query and outbound status](../Uniform%20query%20and%20outbound%20status/_0-overview.md) owns the query schema and index migration.

## Rabbit holes

> [!WARNING]
> Do not add new runtime crates from crates.io when `std` or an existing crate in `Cargo.lock` already covers the requirement; each new dependency expands Nix `Cargo.lock` churn, compile times, and `#![forbid(unsafe_code)]` audit surface without commensurate benefit.

- Do not enable `rmcp`'s `client` feature to replace the test/mock `McpHttpClient`: tests deliberately exercise raw JSON-RPC payloads, malformed headers, mid-stream cancellation notifications, and SSE edge cases that a high-level SDK hides.
- Do not change XDG directory semantics on macOS (`~/.config`, `~/.cache`, `~/.local/state`) by adopting `dirs` or `etcetera`.
- Do not bundle functional behavior changes (such as altering error messages asserted by CLI tests or changing hook JSON envelopes) into pure deduplication leaves.

## Architecture and domain split

This preparatory plan cleans up shared utilities, client code, hooks, SQLite row decoding, and test/driver binaries ahead of [Uniform query and outbound status](../Uniform%20query%20and%20outbound%20status/_0-overview.md) without acting as a hard blocker:

- **Util:** introduce `src/util/fs.rs` (`tempfile::NamedTempFile::new_in` + `.persist()`), `src/util/path.rs` (`find_on_path`, `is_executable_file`), and direct `chrono` (`default-features = false, features = ["clock", "std"]`) UTC formatting.
- **Client:** fold `src/healthz.rs` into `BrokerClient` (`src/client/mod.rs`) and extract a shared Streamable HTTP `McpHttpClient` in `src/client/mcp.rs`.
- **Hooks:** centralize recursive tool-response unwrapping, prompt-submit timing recording, and `RegisterMode::parse` reuse across Claude and Antigravity hooks.
- **Storage:** factor a shared `decode_session_record` helper in `src/storage/sqlite/sessions.rs`.
- **Bins:** replace duplicated harness parsing, shell quoting, `PATH` resolution, and ephemeral port allocation across `src/bin/` with shared library helpers.

```mermaid
flowchart LR
  fs["Util (atomic fs and path helpers)"]
  chrono["Util (chrono UTC timestamps)"]
  healthz["Client (unify healthz into BrokerClient)"]
  mcp["Client (shared McpHttpClient)"]
  hooks["Hooks (shared unwrapping and secret cache)"]
  sqlite["Storage (SQLite row mapping dedup)"]
  bins["Bins (dedup bin utilities)"]

  fs --> hooks
  fs --> bins
  chrono --> bins
```

See [_1-decisions.md](_1-decisions.md) for the crate-adoption evaluation matrix and the concrete constraints that reject other candidate crates.

## Desired state

- All atomic and owner-only file writes in the workspace go through `crate::util::fs` (`tempfile::NamedTempFile::new_in` + `.persist()`), with zero hand-rolled `AtomicU64` temp-file counters or non-atomic secret-file truncations.
- `chrono` (`default-features = false, features = ["clock", "std"]`) is promoted from a transitive lockfile dependency to a direct dependency in `Cargo.toml`, replacing both hand-rolled Howard Hinnant UTC calendar implementations.
- `src/healthz.rs` is removed and all `/healthz` probing and exit-code constants live on `crate::client::BrokerClient` (`src/client/mod.rs`).
- One shared `crate::client::mcp::McpHttpClient` serves `src/bin/mux_e2e/mock_peer.rs`, `tests/e2e_broker.rs`, `tests/mux_e2e_driver.rs`, and `tests/upstream_workaround_canaries.rs`.
- Claude and Antigravity hooks share recursive tool-response unwrapping, prompt-submit timing recording, `util::xdg::sanitize_filename_component`, and `RegisterMode::parse`.
- `src/storage/sqlite/sessions.rs` decodes `SessionRecord` columns through one shared helper across `list_sessions_sql` and `get_session_sql`.
- Auxiliary binaries in `src/bin/` reuse `Harness::parse`, `util::shell_quote`, `util::format_shell_command`, `util::path::find_on_path`, and a shared ephemeral port helper with zero duplicate implementations.
- Zero net-new runtime crates are added to `Cargo.lock`.

### Check

- `cargo test` passes all unit, integration, CLI, hook, and driver tests with zero regressions.
- `cargo clippy --all-targets --all-features -- -D warnings` passes cleanly under `#![forbid(unsafe_code)]` and `unwrap_used`/`expect_used`/`panic` deny lints.
- `nix flake check` passes formatting, Rust builds, and flake output checks with zero unexpected `Cargo.lock` dependency growth.
