---
state: proposed
needs:
  - nix-config-serve-and-setup-parity
  - mux-title-transcript-and-launch-hygiene
  - sqlite-decoder-and-query-hardening
  - in-memory-query-and-differential-oracle
  - display-and-awareness-escaping
  - unified-cli-shell-and-protocol-parity
  - test-harness-cli-and-alert-e2e
  - docs-schema-and-canary-parity
observed-commit: d0c971c
---

# Storage, CLI, packaging, and verification

Consolidate duplicated SQLite decoders, CLI response shells, display renderers, and integration test harnesses while resolving all remaining query-engine, protocol-parity, multiplexer/transcript, Nix/setup packaging, documentation, and systematic test-coverage findings from the post-`v0.2.0` audit.

| Before | After |
| --- | --- |
| 14 repeated SQLite `SELECT` blocks, unmaterialized `Threads` double scans, `max_age_seconds` 999 ms drift, and `InMemoryStore::query` returning `Unsupported` with zero differential oracle | Single shared SQLite message projection/decoder, single-pass `Threads` + `DEFERRED` reads, exact `i128` age math, pure `BrokerState::query` retiring legacy shims, and full `store_differential` query fuzzing |
| Nine broker CLI commands duplicate response/error boilerplate, `BrokerClient` strips `caller_awareness`, MCP `query` hides 7 params and ignores `status`, and ANSI/Markdown metacharacters leak | One `emit_broker_response` shell, uniform `CommandEnvelope<T>` client returns, full MCP/HTTP `query` parity within `<= 4,500 B`, escaped Markdown/ANSI/awareness output, and aligned `unread` defaults |
| `serve.rs` ignores `plugins.storage.backend`, `nix/modules/common-options.nix` ships empty `plugins` and omits `sessions.identities` (`wake_command`)/`messages`/`policy`/`display`, and `setup`/`flake.nix` drift | `serve.rs` dispatches from `plugins.storage.backend`, Nix modules expose typed `plugins` + full broker options with standalone eval checks, `setup` and `flake.nix` ship identical assets, and `config/schema.yaml` validates sparse configs |
| Eight CLI subcommands lack live-broker tests, wall-clock sleeps flake, `tmux rename-window` hits the focused window synchronously on Tokio workers, and docs contradict `unread`/`messages` behavior | Shared `tests/integration/common/` harness with `ManualClock`, live-broker CLI and alert E2E tests, async `tmux -t <TMUX_PANE> --`, bounded transcript reads, and automated doc/schema parity checks |

**Scope:** Refactor, consolidation, and verification hardening · Targets `src/core/`, `src/storage/`, `src/protocol/`, `src/client/`, `src/cli/`, `src/launch/`, `src/hooks/`, `src/setup/`, `nix/`, `docs/`, `workarounds/`, and `tests/integration/` · Constraint: zero SQLite migrations, flat MCP catalog `<= 4,500 B`, and clean handoff into Plans `06`–`08`.

## Desired state

- **Unified query and storage core:** one shared SQLite message projection and row decoder replaces 14 duplicated `SELECT` blocks, `QueryView::Threads` and `drain_matching_reply_sql` use indexed single-pass plans inside consistent `TransactionBehavior::Deferred` read transactions, `Query::validate` rejects malformed globs and oversized arrays (`400 Bad Request`) with exact `i128` sub-second age boundaries, `migrate()` rejects newer schema downgrades while preserving `sqlite_sequence` and protecting static identities from `prune_expired`, and pure `BrokerState::query` + `caller_awareness` retire dead `activity_snapshot` / legacy `list_sessions` / `list_messages` shims under full `proptest` `store_differential` fuzzing.
- **Unified CLI, protocol, and display surfaces:** one `emit_broker_response` shell serves all nine broker CLI subcommands, `BrokerClient` preserves `CommandEnvelope<T>` and structured HTTP `body` payloads for CLI `wait`/`send` while filtering `McpHttpClient` SSE frames for `"result"`/`"error"`, MCP and HTTP `query` agree on `status` routing, error codes, and `validate_message_body_scope` within `<= 4,500 B`, `SessionIdentity` and wire DTOs redact `session_secret` in `Debug`, `agentelegraph unread` aligns with documented metadata-only behavior, and display formatters strip ANSI via `crate::util::ansi::strip_ansi`, escape Markdown metacharacters, and bound `caller_awareness` footers.
- **Mux, transcript, config, Nix, and setup parity:** Rust `mux_title.rs` passes `-t <TMUX_PANE> --` / `cmux --` off Tokio worker threads via `tokio::task::spawn_blocking` / `tokio::process::Command`, fresh nested Codex launches scrub `CODEX_THREAD_ID`, Claude/Antigravity transcript reads use bounded seeks/windows, `serve.rs` dispatches `plugins.storage.backend` and logs deprecation/bind warnings, `validate.rs` guards `server.mcp_path`, `nix/modules/common-options.nix` exposes real `plugins` and `sessions.identities` (including `wake_command`) / `messages` / `policy` / `display` options tested standalone in `dev/checks/modules.nix`, and `setup` matches `flake.nix` with Nix-symlink ancestor safety.
- **Deterministic test harnesses and doc parity:** `tests/integration/common/` eliminates duplicated test servers and brittle wall-clock sleeps via `ManualClock` and `tokio::time::{pause, advance}`, live-broker CLI tests cover all untested subcommands, alert E2E tests cover both unread-timeout and ack-timeout sweeps across channels and CLI, `live_agents_test` cleans up child processes across expanded scenarios, `mux_e2e` drops external `sqlite3` CLI shelling for `rusqlite::Connection::open`, canary `screen.rs` reuses `anstyle-parse`, and automated `config_cli` checks validate every doc YAML snippet and sparse user config against `config/schema.yaml`.

### Check

- `cargo test --workspace` passes `store_differential` fuzzing of `query()` and `caller_awareness()`, `EXPLAIN QUERY PLAN` assertions for `Threads` and `drain_matching_reply`, `SQLITE_BUSY` and downgrade-guard tests, display escaping snapshots, MCP catalog byte-budget (`<= 4,500 B`) and parity tests, live-broker CLI tests for all broker subcommands, unread/ack alert E2E tests, and expanded doc/sparse-schema checks.
- `nix flake check` passes standalone `darwinModules.default` and `homeManagerModules.default` evaluations with `services.agentelegraph.plugins` and `sessions.identities` (`wakeCommand`), Clippy lints, and formatting checks.

## Scope boundaries

### Non-Goals

- **Critical `v0.2.1` security, session-epoch, stream-drop, pre-registration, OpenCode, `push-bridge`, and PTY deadlock fixes:** owned by [Security and reliability hardening](../13%20Security%20and%20reliability%20hardening/_0-overview.md).
- **General stdio JSON-RPC 2.0 plugin runtime, external `cmux`/`tmux` plugin extraction, and `ExternalPluginStore`:** owned by [06 Plugin runtime and config](../06%20Plugin%20runtime%20and%20config/_0-overview.md), [07 Multiplexer plugins](../07%20Multiplexer%20plugins/_0-overview.md), and [08 Storage plugins](../08%20Storage%20plugins/_0-overview.md); this plan fixes immediate in-place bugs and retires legacy store shims cleanly ahead of those plans.
- **`crates/agentelegraph-core` extraction, `stateright` model checking, virtual-clock DST, `cargo-mutants`, and LLM skill evals:** owned by [09 Long-tail verification and formal methods](../09%20Long-tail%20verification%20and%20formal%20methods/_0-overview.md).

### Rabbit Holes

> [!WARNING]
> Never embed plaintext `sessions.identities` secrets inside Nix store derivations in `nix/modules/common-options.nix`; expose only `secretEnv` and `secretFile` references alongside `wakeCommand` / `wakeCooldownSeconds` / `wakeTimeoutSeconds` / `wakeWorkingDir`.
> Keep `CompactQuerySchema` flat Draft 2020-12 (`<= 4,500 B`, zero `$defs`/`$ref`/`oneOf`/`anyOf`) when exposing missing `query` parameters.

- Do not leave dead `BrokerStore::activity_snapshot`, `BrokerService::{list_sessions, list_messages, activity}`, or `StorageError::Unsupported` fallback branches behind once `InMemoryStore::query` and `caller_awareness` land.
- Do not introduce SQLite migrations in this plan; migration `0015` is owned by Plan `13`.

## Architecture and domains

Each consolidation replaces duplicated logic with one canonical owner before expanding parity and verification:

| Subsystem | Before | After |
| --- | --- | --- |
| Config and packaging (`01 Config and packaging/`) | Empty Nix `plugins`, omitted `sessions.identities`/`wake_command`, hardcoded `serve.rs`, and drifting `setup`/`flake.nix` | Typed Nix options with standalone eval checks, `plugins.storage.backend` dispatch, sparse schema validation, and unified `setup`/`flake.nix` assets |
| Mux and hooks (`02 Mux and hooks/`) | Blocking unfocused `tmux` calls, nested `CODEX_THREAD_ID` theft, and full-file `.jsonl` reads | Async pane-targeted mux helpers, scrubbed nested Codex launches, bounded transcript reads, and validated shell env names |
| Storage and query (`03 Storage and query/`) | 14 SQLite `SELECT` blocks, 3 row structs, unmaterialized `Threads` CTE, and `InMemoryStore::query` `Unsupported` | One SQLite projection/decoder, indexed single-pass `Threads` + `DEFERRED` txns, and pure `BrokerState::query` + `store_differential` oracle |
| Display, CLI, and protocol (`04 CLI and protocol/`) | Duplicated CLI formatting, stripped `CommandEnvelope`, ANSI/Markdown leaks, and HTTP/MCP `query` drift | Shared `render_target`/`comfy_table`/escaping, unified `emit_broker_response`, and single-source HTTP/MCP `query` validation |
| Verification and docs (`05 Verification and docs/`) | Duplicated test servers, wall-clock sleeps, 8 untested CLI subcommands, and drifting docs | Shared `tests/integration/common/`, `ManualClock` tests, full CLI/alert E2E coverage, and automated doc/schema checks |

```mermaid
flowchart LR
  p13Http["13: http-middleware-and-cancel-auth"]
  p13Hooks["13: pre-reg-and-hook-hardening"]
  p13Send["13: cli-send-reply-and-dry-run"]
  p13Stream["13: stream-drop-and-channel-safety"]

  nixPkg["nix-config-serve-and-setup-parity"]
  muxHook["mux-title-transcript-and-launch-hygiene"]
  sqlDec["sqlite-decoder-and-query-hardening"]
  memOracle["in-memory-query-and-differential-oracle"]
  display["display-and-awareness-escaping"]
  cliProto["unified-cli-shell-and-protocol-parity"]
  testE2e["test-harness-cli-and-alert-e2e"]
  docsPar["docs-schema-and-canary-parity"]

  p13Http --> nixPkg
  p13Hooks --> muxHook
  p13Stream --> sqlDec
  sqlDec --> memOracle
  display --> cliProto
  memOracle --> cliProto
  nixPkg --> cliProto
  p13Send --> cliProto
  cliProto --> testE2e
  muxHook --> testE2e
  cliProto --> docsPar
  nixPkg --> docsPar
```

| Domain | Owns | Leaves |
| --- | --- | --- |
| `01 Config and packaging/` | `serve.rs` backend dispatch, `mcp_path` validation, sparse `config/schema.yaml`, real Nix `plugins` + `sessions.identities` (`wake_command`) options, and `setup`/`flake.nix` parity | [`01 Nix config serve and setup parity`](01%20Config%20and%20packaging/01%20Nix%20config%20serve%20and%20setup%20parity.md) |
| `02 Mux and hooks/` | Async `tmux -t` / `cmux --`, nested Codex `CODEX_THREAD_ID` scrubbing, bounded transcript reads, and `util::shell` env validation | [`01 Mux title transcript and launch hygiene`](02%20Mux%20and%20hooks/01%20Mux%20title%20transcript%20and%20launch%20hygiene.md) |
| `03 Storage and query/` | Shared SQLite message decoder, query-plan/age/migration fixes, pure `BrokerState::query`, legacy-shim retirement, and `store_differential` query oracle | [`01 SQLite decoder and query hardening`](03%20Storage%20and%20query/01%20SQLite%20decoder%20and%20query%20hardening.md), [`02 In-memory query and differential oracle`](03%20Storage%20and%20query/02%20In-memory%20query%20and%20differential%20oracle.md) |
| `04 CLI and protocol/` | ANSI/Markdown/awareness display hardening, shared render-target/`comfy_table`, unified `emit_broker_response`, `BrokerClient` envelopes, and MCP/HTTP `query` parity | [`01 Display and awareness escaping`](04%20CLI%20and%20protocol/01%20Display%20and%20awareness%20escaping.md), [`02 Unified CLI shell and protocol parity`](04%20CLI%20and%20protocol/02%20Unified%20CLI%20shell%20and%20protocol%20parity.md) |
| `05 Verification and docs/` | Shared `tests/integration/common/`, sleep removal, live-broker CLI and alert E2E suites, `live_agents_test`/`mux_e2e` fixes, canary `anstyle-parse`, and doc/schema parity | [`01 Test harness CLI and alert E2E`](05%20Verification%20and%20docs/01%20Test%20harness%20CLI%20and%20alert%20E2E.md), [`02 Docs schema and canary parity`](05%20Verification%20and%20docs/02%20Docs%20schema%20and%20canary%20parity.md) |

- **Settled ADRs, reuse-ladder table, and compromises:** [`_1-decisions.md`](_1-decisions.md)
