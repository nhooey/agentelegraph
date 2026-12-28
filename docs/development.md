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
  The standalone `workarounds/harness/antigravity` canary crate intentionally keeps zero dependency on the root `agentelegraph` crate and reuses the pinned `anstyle-parse` crate directly in `probes/screen.rs` rather than hand-rolling ANSI escape stripping.
- **Internal `HarnessAdapter` boundary:** Coding harnesses (`antigravity`, `claude-code`, `codex`, `opencode`) remain an internal Rust `HarnessAdapter` trait (`src/core/harness/`) rather than external stdio JSON-RPC plugins so interactive hooks stay within a `< 50 ms` latency budget and PTY launch orchestration retains direct in-process byte-stream access.
- **Query execution and store parity:** `SqliteStore` executes queries via `sea-query` (`default-features = false, features = ["backend-sqlite"]`) and `sea-query-rusqlite`, backed by state-prefixed composite indexes in `migrations/0011_query_indexes.sql` (`EXPLAIN QUERY PLAN`-verified to avoid full-table scans), while `BrokerState::query` (`src/core/state/query.rs`) and `InMemoryStore::query` (`src/storage/mod.rs`) implement full query and `caller_awareness` parity verified by `tests/integration/store_differential/`.
  `BrokerStore` and `BrokerService` expose one uniform `query()` and `caller_awareness()` read contract rather than parallel `activity_snapshot`, `list_sessions`, or `list_messages` shims so storage backends and future storage plugins cannot drift.
  Single-pass `QueryView::Threads` aggregation bridges SQLite JSON1 `json_group_array(DISTINCT ...)` through `sea_query::Expr::cust_with_expr` / `Func::cust` while keeping all predicates and column identifiers typed via `sea-query`.
  Query execution stays strictly read-only (`&self`) and non-destructive, never transitioning `pending` messages to `delivered` or triggering `WakeupHub` / `PushChannelRegistry` notifications.
- **Compact six-tool MCP catalog:** `src/protocol/mcp/catalog.rs` exposes six flat Draft 2020-12 MCP tools (`register`, `query`, `send`, `revoke`, `wait`, `ack`) with zero `$defs`, `$ref`, `oneOf`, or `anyOf` keys and a `<= 4,500 B` serialized catalog cap (including quoted-metadata `toolSummary` templates) so Antigravity CLI's 20k-token customization budget does not evict `agentelegraph` tools.
- **Command envelope and bounded awareness piggyback:** Every authenticated broker command returns `CommandEnvelope<T>` (`src/core/query/envelope.rs`) with optional `caller_awareness`, omitting `caller_awareness` and leaving `rendered` untouched when empty, bounding per-command outbound/inbound awareness lookups via `display.outbound_unread_max_items` without full-table scans, and keeping structured `caller_awareness.pending_outbound` JSON immediate while filtering rendered footers via `display.outbound_unread_min_age_seconds` (default `30`).
  When `send` (`src/broker/send.rs`) wakes an active in-process `wait` listener or scoped `reply_waiter`, it enables a per-session `tokio::sync::Notify` delivery handoff on `WakeupHub` (`src/broker/hub.rs`) before waking and awaits delivery under a single shared `SEND_HANDOFF_TIMEOUT` (`50 ms`) deadline across the call so immediately-consumed sends settle to `state: "delivered"` with empty `pending_outbound`, while cancelled, overloaded, or wedged listeners fall back cleanly to `state: "pending"` without stalling `send`.
  Closed-loop unread resolution (`migrations/0016_unread_surfaced_tracking.sql`, indexed via partial index `idx_messages_pending_unread_resolutions` and `EXPLAIN QUERY PLAN`-verified) stamps `unread_surfaced_at_ms` strictly when a pending outbound message is rendered in an `⏳ Unread outbound` footer or enqueued as an `⏳ ❯` unread-timeout alert, then atomically claims one-time piggybacked `caller_awareness.resolved_outbound` entries (`unread_resolved_notified_at_ms`, incurring zero extra LLM turns and never waking idle peers) while keeping read-only `BrokerStore::query` and unauthenticated CLI queries non-mutating.
- **Metadata-only CLI defaults and display escaping:** `agentelegraph unread` defaults to `include_body: false` (unauthenticated, metadata-only) with an explicit `--include-body` opt-in, matching `agentelegraph status`, `agentelegraph activity`, and `agentelegraph query` as fail-safe operator triage commands.
  Core display renderers strip ANSI escapes via `crate::util::ansi::strip_ansi` (`anstyle-parse`) and escape GFM Markdown table-cell and inline-code metacharacters (`|`, `` ` ``, `\n`) via a minimal pure helper in `src/core/display/` rather than adding a Markdown AST dependency.
- **Secret-reference-only Nix configuration:** `nix/modules/common-options.nix` exposes typed `plugins`, `messages`, `policy`, `display`, and `sessions.identities.<name>` (including `wakeCommand`, `wakeCooldownSeconds`, `wakeTimeoutSeconds`, and `wakeWorkingDir`) options serialized into `--system-config` YAML via `pkgs.formats.yaml`, accepting only mutually exclusive `secretEnv` or `secretFile` references so plaintext credentials are never written to world-readable `/nix/store`.
- **Applied-version SQLite migrations and due-alert indexing:** `SqliteStore::migrate` (`src/storage/sqlite/migrations.rs`) tracks applied versions from `schema_migrations` in a `BTreeSet<i64>` inside `TransactionBehavior::Immediate` rather than comparing against `MAX(version)`, allowing migrations from parallel plans to apply idempotently out of order.
  `migrations/0012_unread_timeout_alerts.sql` pairs `unread_alert_at_ms` and `unread_alert_sent_at_ms` with the partial index `idx_messages_due_unread_alerts`, and `migrations/0014_ack_expiry_alerts.sql` pairs `ack_expiry_alert_sent_at_ms` with `idx_messages_due_ack_expiry_alerts` (both `EXPLAIN QUERY PLAN`-verified without full-table scans or temp B-tree sorts) so alert sweeps inspect only due rows.
- **Durable timeout alerts and anti-loop invariants:** `claim_due_unread_alerts` and `claim_due_ack_expiry_alerts` stamp their sent-at columns atomically inside `TransactionBehavior::Immediate` (with parity in `InMemoryStore`) so due alerts fire at most once per pending message or `started` lease period across concurrent ticks and broker restarts.
  Synthetic alerts (`src/broker/alerts.rs`) originate from `BROKER_SYSTEM_SESSION_ID = "_broker"`, carry `agentelegraph.kind = "unread_timeout_alert"` or `"ack_timeout_alert"` metadata with `unread_alert_at: None` (`require_ack: false`, `idempotency_key: None`) to prevent recursive alert loops, and suppress delivery for synthetic messages as well as unregistered, `send-only`, and inactive senders.
- **Bounded session metadata and secret-safe hook filtering:** `migrations/0013_session_metadata.sql` adds `conversation_id`, `metadata_json`, and partial index `idx_sessions_conversation_id` to `sessions`, while `src/core/model/session.rs` enforces control-character-free UTF-8 bounds (`<= 256 B` conversation ID, `<= 16` metadata entries, keys `<= 64 B`, values `<= 512 B`) and `resolve_session_attributes` preserves/merges stored attributes on secret-authenticated reconnects while resetting them on expired-session reclaims.
  Hook and launch injection filters candidate keys through `src/hooks/metadata.rs` (dropping secret-like substrings such as `secret`, `token`, `auth`, and `csrf`) and the explicit pane-ID allowlist in `src/launch/mux_metadata.rs` (`TMUX_PANE`, excluding control sockets), and broker/HTTP logging never emits session metadata values or `session_secret` at `INFO` level.
- **HTTP security middleware and authenticated waiter cancellation:** Router-wide `tower_http::limit::RequestBodyLimitLayer::new` caps request bodies across both Axum routes and `/mcp` (`.fallback_service`, which `axum::extract::DefaultBodyLimit` does not cover), while an outer `axum::middleware::from_fn_with_state` layer enforces fail-closed `Host` and `Origin` validation because `rmcp`'s `origin_is_allowed` fails open when `allowed_origins` is empty.
  `POST /waiters/cancel` requires `session_secret` (in JSON or `X-Agentelegraph-Session-*` headers) for scoped `session_id` cancellation and `clean_exit: true`, and gates `all: true` behind an opt-in operator admin token (`server.admin_token_env` / `server.admin_token_file`, disabled by default).
- **Session ownership epochs and reserved system identity:** `migrations/0015_session_epoch.sql` adds a monotonic `session_epoch` column to `sessions` and `mcp_sessions` (incremented on create, reclaim, and static-identity takeover while deleting superseded `mcp_sessions` rows) so `BrokerMcpHandler.bound_session` prevents stale ownership bypasses across reconnects and broker restarts without duplicating secrets.
  User `register` calls and `sessions.identities` configs cannot claim `BROKER_SYSTEM_SESSION_ID` (`"_broker"`), `send_message` rejects reserved `agentelegraph.*` and trusted envelope metadata keys (`from_session`, `to_session`, `message_id`, `thread_id`, `created_at_ms`), and `build_mcp_channel_notification` writes trusted envelope keys after user metadata while alert classifiers verify `from_session == BROKER_SYSTEM_SESSION_ID`.
- **Single-writer federation storage and envelope deduplication:** `migrations/0017_federation_outbox.sql` relaxes the `messages.to_session` foreign key for remote `session@node` targets while validating local targets explicitly inside storage transactions so remote peers never create synthetic shadow rows in `sessions` (keeping `QueryView::Sessions`, `to_filter`, and `prune_expired` strictly local, with full `InMemoryStore` and `store_differential` parity).
  Federation deduplication keys on `UNIQUE(origin_node, envelope_id)` using `Clock`-timestamped RFC 9562 UUIDv7 (`uuid` `"v7"` feature) rather than `(origin_node, origin_seq)` so recreating a peer's `broker.sqlite3` never collides on reset `AUTOINCREMENT` IDs, while `federation.peers.<node>.url` validates endpoints via direct `url::Url` parsing and peer secrets reuse the shared env/file-only `SecretSource`.
- **Locked hook credential store and shared `PreToolUse` patcher:** Local hook state uses a unified `std::fs::File::lock`-locked credential store (`src/hooks/state_store.rs`) atop `crate::util::fs` atomic `0o600` writes and a shared six-tool `PreToolUse` patcher (`src/hooks/patch.rs`).
- **Antigravity plugin hook schema:** `plugins/antigravity/hooks.json` places its six lifecycle events under a top-level named `"agentelegraph"` group rather than Claude Code's `"hooks"` wrapper so `agy plugin validate --strict plugins/antigravity` passes with zero hook-naming warnings (verified against both schemas in `src/setup/mod.rs`), while keeping the optional `"logo"` field unset in `plugins/antigravity/plugin.json`.
- **Stream-drop cleanup and durable `push-bridge` outbox:** A thin `http_body::Body` drop-tracking middleware on `/mcp` in `src/server/http.rs` cleans up abandoned `wait` streams without forking `rmcp` (whose `LocalSessionWorker` detaches `call_tool` from HTTP drops).
  `push-bridge` persists drained payloads atomically into a local owner-only (`0o600`) retry outbox under `state_dir` before invoking `agentapi send-message`, deleting each entry only after delivery succeeds and replaying leftovers on subsequent polls or restarts with clean `SIGTERM` shutdown.
- **Deterministic test architecture:** Integration tests link as one consolidated `tests/integration.rs` binary, unit tests use `tokio::time::pause()` virtual time and `SqliteStore::open_in_memory()`, `src/storage/contract_tests.rs` and `tests/integration/store_differential/` verify `InMemoryStore`/`SqliteStore` parity alongside chunk-boundary `proptest` suites, and structured display IRs (`DisplayCard` and `SessionsTable` in `src/core/display/ir.rs`, plus `QueryTableIr` in `src/cli/broker/query/table.rs`) separate typed layout assertions from minimal `insta` golden snapshots (including `mcp_tool_catalog.snap` enforcing the flat Draft 2020-12 `<= 4,500 B` MCP catalog cap).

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
