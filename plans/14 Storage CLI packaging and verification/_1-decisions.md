# Decisions — Storage, CLI, packaging, and verification

## Reuse and dependency verification

Every non-trivial sub-capability was verified live against the pinned Rust `1.99.1` toolchain (edition 2024), `Cargo.lock`, installed crate sources, local `src/util/` and `src/broker/` modules, and Nixpkgs module primitives:

| Sub-capability | Tier | Pinned library / tool | Verified public API entry point |
| --- | --- | --- | --- |
| Declarative Nix module options and `--system-config` YAML | Tier 1 (Native / built-in) | Nixpkgs / `nix-darwin` / Home Manager (`lib`, `pkgs`) | `lib.mkOption`, `lib.types.submodule`, `lib.getExe`, `pkgs.formats.yaml` |
| ANSI escape stripping in core display renderers | Tier 2 (Local / estate) | `agentelegraph::util::ansi` (`anstyle-parse 1.0.1`) | `crate::util::ansi::strip_ansi` |
| Executable binary lookup in `setup::detect_installed_clients` | Tier 2 (Local / estate) | `agentelegraph::util::path` (`which 8.0.7`) | `crate::util::path::find_on_path`, `crate::util::path::is_executable_file` |
| SSE JSON event parsing for `McpHttpClient` response frame filtering | Tier 2 (Local / estate) | `agentelegraph::util::sse` (`sse-stream 0.2.6`) | `crate::util::sse::parse_sse_json_events` |
| Deterministic virtual clock in integration tests | Tier 2 (Local / estate) | `agentelegraph::broker::clock` | `crate::broker::clock::ManualClock` |
| Layered config merging (`--system-config`, user YAML, env, flags) | Tier 2 (Local / estate) | `cli-plugin-config 0.1.0` | `cli_plugin_config` layering in `src/config/mod.rs` |
| Shared CLI response shell, shared `comfy-table` builder, and shared integration harness | Tier 3 (Shared internal units) | `agentelegraph` | `src/cli/broker/mod.rs` (`emit_broker_response`), `src/core/display/table.rs`, `tests/integration/common/` |
| Consistent multi-`SELECT` SQLite read transactions and direct test DB inspection | Tier 4 (Third-party, direct dep) | `rusqlite 0.38.0` | `rusqlite::Connection::transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)`, `rusqlite::Connection::open` |
| Single-pass `QueryView::Threads` SQL aggregation (`json_group_array(DISTINCT ...)`) | Tier 4 (Third-party, direct dep) | `sea-query 1.0.2` + bundled SQLite (`rusqlite 0.38.0`) | `sea_query::SelectStatement::group_by_columns`, `sea_query::Func::cust`, `sea_query::Expr::cust_with_expr` |
| Terminal table rendering across core display and `live_agents_test` | Tier 4 (Third-party, direct dep) | `comfy-table 7.2.2` | `comfy_table::Table::{new, load_preset, set_header, add_row}` |
| ANSI escape stripping in standalone canary crate (`probes/screen.rs`) | Tier 4 (Third-party, pinned in `Cargo.lock`) | `anstyle-parse 1.0.1` | `anstyle_parse::Parser::advance`, `anstyle_parse::Perform` |
| Offloading `sync_mux_title_from_env` off Tokio runtime workers | Tier 4 (Third-party, direct dep) | `tokio 1.54.1` (`rt-multi-thread`, `process`) | `tokio::task::spawn_blocking`, `tokio::process::Command` |
| Paused async timers replacing wall-clock sleeps in tests | Tier 4 (Third-party, dev-dep) | `tokio 1.54.1` (`test-util`) | `tokio::time::pause`, `tokio::time::advance` |
| Randomized stateful differential oracle for `query()` and `caller_awareness()` | Tier 4 (Third-party, dev-dep) | `proptest 1.12.0` | `proptest::proptest!`, `proptest::strategy::Strategy` |
| Markdown GFM table-cell and inline-code metacharacter escaping (`\|`, `` ` ``, `\n`) | Tier 5 (Minimal pure helper in Tier 3 `src/core/display/`) | Rust `std` (`rustc 1.99.1`) | Pure formatter helper inside `src/core/display/` |

### Explicit compromise disclosures

- **Standalone `anstyle-parse 1.0.1` in `workarounds/harness/antigravity/Cargo.toml`:** `workarounds/harness/antigravity` intentionally has zero dependency on the root `agentelegraph` crate so the canary binary compiles independently; adding already-pinned `anstyle-parse = "1"` reuses the exact Tier 4 parser from `Cargo.lock` with zero lockfile additions while retiring the hand-rolled `strip_ansi` in `probes/screen.rs`.
- **Minimal Tier 5 Markdown cell/code escaping helper:** Live inspection of `Cargo.lock` confirms no Markdown serializer crate is pinned; a small pure escaping helper in `src/core/display/` covering `|`, `` ` ``, and `\n` satisfies GFM table and code-span invariants without pulling a heavyweight Markdown AST dependency into the binary.
- **SQLite `json_group_array(DISTINCT ...)` via `sea_query::Expr::cust_with_expr`:** `sea-query 1.0.2` has no typed SQLite JSON1 `json_group_array` builder, so `Expr::cust_with_expr` / `Func::cust` bridges only the SQLite JSON1 aggregate function while keeping all predicates and column identifiers typed via `sea-query`.

## Aligning `agentelegraph unread` to metadata-only by default

- **Decision:** Default `agentelegraph unread` (`src/cli/mod.rs`) to `include_body: false` (metadata-only, unauthenticated) with an explicit opt-in `--include-body` flag (matching `agentelegraph query` and `README.md` / `docs/multi-bot-workflows.md`).
- **Drivers:** Eliminates the contradiction where documentation promises an unauthenticated metadata-only dashboard command while the binary silently requires session credentials and dumps private message bodies (`P1-26`), and aligns `unread` with `agentelegraph status` and `agentelegraph activity` as safe operator triage commands.

### Alternatives Considered

- **Keep `include_body: true` by default and rewrite documentation to require `--no-body`:** Rejected because operator status dashboards should fail safe toward metadata-only non-disclosure by default, and users wanting full bodies already have `agentelegraph messages` and `agentelegraph unread --include-body`.

## Retiring legacy store and service shims once `InMemoryStore::query` lands

- **Decision:** Delete `BrokerStore::activity_snapshot`, `BrokerService::{list_sessions, list_messages, activity}`, and their unused legacy HTTP/MCP DTOs in the same leaf that implements pure `BrokerState::query` and `caller_awareness`, rather than maintaining parallel query paths.
- **Drivers:** Eliminates every `SqliteStore` versus `InMemoryStore` and `list_sessions` versus `query(view: "sessions")` divergence (`P1-13`), removes the `StorageError::Unsupported` fallback branch inside `BrokerWakeProbe::has_pending_messages`, cuts ~400 lines of duplicate code, and hands Plan `08 Storage plugins` one clean `BrokerStore` contract.

### Alternatives Considered

- **Keep legacy `list_sessions` / `list_messages` / `activity_snapshot` alongside `query()`:** Rejected because dual read paths repeatedly drifted on `exited_at_ms`, TTL-past active listeners, and `ClientVendor` canonicalization, and would force external storage plugins in Plan `08` to implement redundant RPCs.

## Secret-reference-only Nix options for `sessions.identities` and `wake_command`

- **Decision:** Expose `services.agentelegraph.sessions.identities.<name>` in `nix/modules/common-options.nix` with `secretEnv`, `secretFile`, `description`, `roles`, `allowTakeover`, `wakeCommand`, `wakeCooldownSeconds`, `wakeTimeoutSeconds`, and `wakeWorkingDir` (with mutually exclusive `secretEnv` / `secretFile` assertions and zero plaintext `secret` option), alongside typed `plugins`, `messages`, `policy`, and `display` submodules serialized into the generated `--system-config` YAML file via `pkgs.formats.yaml`.
- **Drivers:** Closes both the empty `services.agentelegraph.plugins` bug (`P1-21`) and the missing declarative Nix configuration for permanent identities and per-identity `wake_command` (`P2-12`) without ever writing credentials into world-readable `/nix/store`.

### Alternatives Considered

- **Force Nix users to hand-maintain an unmanaged `--config` YAML file for `sessions.identities` and `wake_command`:** Rejected because `services.agentelegraph` already generates `--system-config` via `pkgs.formats.yaml` and needs declarative Nix packaging parity for multi-bot macOS `launchd` fleets.
