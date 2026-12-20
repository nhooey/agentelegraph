# Development and testing

## Flake checks and formatting

```bash
nix fmt
nix flake check
```

Enter the default development shell with `nix develop` (or `direnv`), or enter the opt-in analysis shell with `nix develop .#analysis` (includes `ast-grep`, `cargo-audit`, `cargo-bloat`, `cargo-deny`, `cargo-llvm-cov`, `cargo-llvm-lines`, `cargo-machete`, and `tokei`).

## Guardrails and architectural boundaries

- **Static lints and offline dependency hygiene:** `Cargo.toml` enforces `#![forbid(unsafe_code)]` alongside `unwrap_used`, `expect_used`, `panic`, and `wildcard_enum_match_arm` Clippy denies, while `clippy.toml` bans raw `reqwest::Client::new` / `reqwest::get` (use `BrokerClient` or `McpHttpClient` with `.no_proxy()`), `std::thread::sleep` in async code, raw `std::fs::write` (use `crate::util::fs`), and direct `std::time::SystemTime::now` (use `crate::util::now_unix_ms` or `BrokerService`'s injectable `Clock`).
  `nix flake check` runs `cargo-machete` and offline `cargo-deny` (`deny.toml` covering licenses and duplicate crates), intentionally excluding network-dependent `cargo-audit` so sandboxed checks remain deterministic.
- **Crate-adoption invariants:** Cross-platform XDG paths use `etcetera::base_strategy::Xdg` rather than `dirs` so macOS and Linux share identical `~/.config`, `~/.cache`, and `~/.local/state` locations, glob filtering uses `wildmatch` rather than `globset` to preserve infallible `*`/`?` semantics on workspace paths containing `[` or `{`, and test/mock MCP HTTP calls use the raw `McpHttpClient` rather than `rmcp`'s high-level `client` feature to test low-level JSON-RPC, header, and SSE edge cases directly.
- **Internal `HarnessAdapter` boundary:** Coding harnesses (`antigravity`, `claude-code`, `codex`, `opencode`) remain an internal Rust `HarnessAdapter` trait (`src/core/harness/`) rather than external stdio JSON-RPC plugins so interactive hooks stay within a `< 50 ms` latency budget and PTY launch orchestration retains direct in-process byte-stream access.
- **Single-engine SQLite query execution:** `SqliteStore` is the single query execution engine via `sea-query` (`default-features = false, features = ["backend-sqlite"]`) and `sea-query-rusqlite`, backed by state-prefixed composite indexes in `migrations/0011_query_indexes.sql` (`EXPLAIN QUERY PLAN`-verified to avoid full-table scans) and `SqliteStore::open_in_memory()` for fast tests instead of duplicating a relational filter, sort, and group-by engine in `InMemoryStore`.
  Query execution stays strictly read-only (`&self`) and non-destructive, never transitioning `pending` messages to `delivered` or triggering `WakeupHub` / `PushChannelRegistry` notifications.
- **Compact six-tool MCP catalog:** `src/protocol/mcp.rs` exposes six flat Draft 2020-12 MCP tools (`register`, `query`, `send`, `revoke`, `wait`, `ack`) with zero `$defs`, `$ref`, `oneOf`, or `anyOf` keys and a `<= 4,500 B` serialized catalog cap (including quoted-metadata `toolSummary` templates) so Antigravity CLI's 20k-token customization budget does not evict `agentelegraph` tools.
- **Command envelope and bounded awareness piggyback:** Every authenticated broker command returns `CommandEnvelope<T>` (`src/core/query/envelope.rs`) with optional `caller_awareness`, omitting `caller_awareness` and leaving `rendered` untouched when empty, and bounding per-command outbound/inbound awareness lookups via `display.outbound_unread_max_items` and `display.outbound_unread_min_age_seconds` without full-table scans.
- **Deterministic test architecture:** Integration tests link as one consolidated `tests/integration.rs` binary, unit tests use `tokio::time::pause()` virtual time and `SqliteStore::open_in_memory()`, `src/storage/contract_tests.rs` and `tests/integration/store_differential/` verify `InMemoryStore`/`SqliteStore` parity alongside chunk-boundary `proptest` suites, and structured display IRs (`DisplayCard` and `SessionsTable` in `src/core/display/ir.rs`, plus `QueryTableIr` in `src/cli/broker/query.rs`) separate typed layout assertions from minimal `insta` golden snapshots (including `mcp_tool_catalog.snap` enforcing the flat Draft 2020-12 `<= 4,500 B` MCP catalog cap).

## Live four-agent integration test

Run a real end-to-end ring relay across Nix-packaged `claude`, `agy`, `codex`, and `opencode` CLIs against an ephemeral local broker and temporary SQLite database:

```bash
nix run .#integration-test
```

Pass `-- --agents claude,codex --keep-temp` to run a subset or preserve per-agent logs and the SQLite database for inspection.

## Declarative multiplexer integration test driver

Run the declarative `plan` -> `apply` -> `verify` -> `teardown` integration suite in an isolated `tmux` server (`agentelegraph-mux-e2e --help`):

```bash
nix run .#mux-integration-test -- --help
nix run .#mux-integration-test -- run --backend tmux --scenario mock
```

## Upstream `agy` workaround retirement canaries

Verify whether tracked upstream Antigravity CLI (`agy`) bugs still reproduce in the installed `agy` binary against an isolated local mock MCP server (`check-agy-workarounds --help`):

```bash
nix run .#check-agy-workarounds -- --dry-run --json
nix run .#check-agy-workarounds -- --check all
```

Exit code `0` means the upstream bugs still reproduce (keep the workarounds), `1` means one or more bugs are fixed (and prints which workaround files can be removed), and `2` means the probe was inconclusive.
