---
state: proposed
needs:
  - query-model-and-predicates
  - command-envelope-and-awareness
  - indexed-query-and-awareness-store
  - uniform-query-and-piggyback
  - mcp-catalog-and-envelope
  - http-query-endpoint
  - uniform-query-cli
  - plugins-hooks-docs-and-tests
observed-commit: 9c9f6b6
---

# Uniform query and outbound status

## Observed state

Write and wait HTTP/CLI paths (`POST /sessions/register`, `POST /messages/send`, `POST /messages/wait`, `POST /messages/revoke`, and `agentelegraph send|wait|revoke`) are already live from [Programmatic and low-turn messaging](../11%20Programmatic%20and%20low-turn%20messaging/_0-overview.md), but read and inspection paths remain fragmented: `src/core/filter.rs` defines `SessionFilter` solely for `list_sessions` and `send_message` targeting, `src/server/http.rs` exposes `GET /sessions` (plus Plan `12`'s `GET /messages` and `GET /activity` once [Multi-bot reliability and observability](../12%20Multi-bot%20reliability%20and%20observability/_0-overview.md) lands), `src/cli/mod.rs` exposes `agentelegraph sessions` (`src/cli/broker/sessions.rs`), and SQLite has no state-prefixed outbound/inbound query indexes (`(delivery_state, from_session, created_at_ms)` / `(delivery_state, to_session, created_at_ms)`).
MCP tools (`register`, `list_sessions`, `send_message`, `revoke_message`, `wait_for_message`, plus Plan `12`'s `ack_message`) return disparate response structs with no shared `CommandEnvelope<T>`, so callers receive no synchronous piggybacked visibility into pending outbound messages, recipient liveness, or newly arrived inbound messages mid-turn.

## Non-goals

- Backwards-compatibility shims for removed or consolidated read endpoints (`GET /sessions`, `list_sessions`, `agentelegraph sessions`) are intentionally excluded so the broker converges on one uniform `query` surface without duplicate maintenance paths, while existing write/wait/ack endpoints (`POST /sessions/register`, `POST /messages/{send,wait,revoke}`, `POST /messages/{id}/status`, `POST /waiters/cancel`) remain intact.
- Free-text query DSLs or arbitrary SQL pass-through are out of scope; all predicates remain strongly typed algebraic data types in `src/core/query/`.
- Duplicating a parallel in-memory relational filter, sort, and group-by engine in `InMemoryStore` or `src/core/query/` is out of scope; `SqliteStore` (using `SqliteStore::open_in_memory()` for fast in-memory tests) is the single query execution engine via `sea-query` (`default-features = false, features = ["backend-sqlite"]`) and `sea-query-rusqlite`.
- Multi-bot idempotency keys, permanent static identities, explicit recipient acknowledgments (`ack_message`), ack lease expiry, and messaging ACLs belong to [Multi-bot reliability and observability](../12%20Multi-bot%20reliability%20and%20observability/_0-overview.md) (occupying SQLite migrations `0007`–`0010`); this plan lands its composite query indexes at `migrations/0011_query_indexes.sql`, absorbs Plan `12`'s read-only `GET /messages` and `GET /activity` into `POST /query` / `agentelegraph query` (retaining `agentelegraph messages`, `unread`, and `activity` shortcuts), and keeps Plan `12`'s compact `ack` tool alongside the five core tools within the `<= 4,500 B` MCP catalog cap.
- Asynchronous delayed notifications when a sender is idle belong to [Unread timeout alerts](../05%20Unread%20timeout%20alerts/_0-overview.md) (migration `0012`); this plan supplies the synchronous pre-timeout awareness layer on every command and exposes remaining alert countdowns when deadlines exist.
- External storage plugin process supervision and wire framing belong to [Storage plugins](../08%20Storage%20plugins/_0-overview.md); this plan aligns the storage query boundary so external plugins implement one composable `query` plus `caller_awareness` contract.

## Rabbit holes

> [!WARNING]
> Do not allow `query` on `pending` messages to mark them `delivered` or trigger `WakeupHub` / `PushChannelRegistry` notifications; every query view must stay strictly non-destructive and read-only.

- Do not exceed `4,500` serialized bytes across the flat Draft 2020-12 MCP tool catalog (`register`, `query`, `send`, `revoke`, `wait`, plus Plan `12`'s compact `ack` when present, with zero `$defs`, `$ref`, `oneOf`, or `anyOf`), or Antigravity CLI's 20k-token customization budget will silently evict `agentelegraph` tools.
- Do not let per-command `caller_awareness` queries perform full-table scans on `messages` or clutter `rendered` output when the caller has zero pending outbound and zero pending inbound messages.
- Do not leave stale tool-name or CLI matchers in `plugins/antigravity/mcp_config.json`, `plugins/claude/hooks/hooks.json`, `plugins/opencode/agentelegraph.ts`, `src/hooks/`, `src/cli/harness/hook/`, `src/proxy/state.rs`, or `nix/harness-permissions.nix` after renaming MCP tools.

## Architecture and domain split

- **Query:** pure-`std` typed `Query` wire/API DTOs (`sessions`, `messages`, `threads`, and `summary` views), pure validation (`Query::validate`), unified `SessionSelector` reused by `SendTarget`, `CommandEnvelope<T>` and `CallerAwareness` domain models, display footer rendering, and shipped configuration defaults.
- **Storage:** composite SQLite indexes in `migrations/0011_query_indexes.sql` (following Plan `12`'s `0007`–`0010`) guaranteeing sub-millisecond indexed reads with zero full-table scans, typed `sea-query` + `sea-query-rusqlite` query execution in `SqliteStore` (using `SqliteStore::open_in_memory()` for fast in-memory tests instead of duplicating a relational engine in `InMemoryStore`), non-destructive peek semantics, and a single `query` plus `caller_awareness` storage boundary aligned with [Storage plugins](../08%20Storage%20plugins/_0-overview.md).
- **Broker:** unified `BrokerService::query` joining in-process `WakeupHub` and `PushChannelRegistry` liveness onto sessions and messages, `send` targeting consolidation, and automatic piggybacked `CallerAwareness` attachment on every authenticated command complementing [Unread timeout alerts](../05%20Unread%20timeout%20alerts/_0-overview.md).
- **Protocol:** breaking consolidation of the MCP tool catalog (`register`, `query`, `send`, `revoke`, `wait`, plus Plan `12`'s compact `ack` within `<= 4,500 B`), plus replacement of `GET /sessions` (and Plan `12`'s `GET /messages` / `GET /activity`) with `POST /query` in HTTP and `BrokerClient`.
- **CLI:** replacement of `agentelegraph sessions` and `list` (`src/cli/broker/sessions.rs`) with `agentelegraph query` (`src/cli/broker/query.rs`, plus `messages`, `unread`, and `activity` shortcuts) supporting full typed filters, aggregations, JSON output, and aligned terminal tables.
- **Migration:** breaking-refactor rollout across `plugins/{antigravity,claude,codex,opencode}/`, Rust hooks (`src/hooks/`, `src/cli/harness/hook/`), `src/proxy/state.rs`, `nix/harness-permissions.nix`, `skills/agentelegraph/SKILL.md`, `README.md`, `docs/`, and `src/bin/mux_e2e/` tests.

Implementing [03 Deterministic guardrails](../03%20Deterministic%20guardrails/_0-overview.md) ahead of this plan provides immediate leverage: `insta` golden snapshots catch unintended MCP catalog (`<= 4,500 B`) or rendered card/table drift, `SqliteStore::open_in_memory()` provides fast deterministic query integration tests without maintaining a duplicate in-memory SQL engine, and `ast-grep` in `devshells.analysis` keeps breaking tool-name renames exact across Rust and TypeScript files.

```mermaid
flowchart LR
  query["Query (ADT, envelope, config)"]
  storage["Storage (0011 indexes and store boundary)"]
  broker["Broker (query join and piggyback)"]
  protocol["Protocol (MCP catalog and POST /query)"]
  cli["CLI (agentelegraph query)"]
  migration["Migration (plugins, hooks, docs, tests)"]

  query --> storage
  storage --> broker
  broker --> protocol
  protocol --> cli
  protocol --> migration
  cli --> migration
```

## Desired state

- A single pure-`std` `Query` ADT in `src/core/query/` spans `sessions`, `messages`, `threads`, and `summary` views with typed session predicates (`SessionSelector`), message predicates (`MessageFilter`, including Plan `12`'s `ack_state` / `ack_expired` fields), time intervals and age bounds, sender/recipient live `RecipientStatus` joins, group-by aggregations, sorting, limits, and `include_body` control.
- `send` targeting reuses `SessionSelector` directly alongside atomic `min_recipients`, `max_recipients`, and `dry_run` count guards.
- `migrations/0011_query_indexes.sql` defines composite indexes on `messages` (`(delivery_state, from_session, created_at_ms)`, `(delivery_state, to_session, created_at_ms)`, and `IF NOT EXISTS (created_at_ms)`) so both `Query` and per-command `caller_awareness` execute in under `1 ms` without full-table scans in `SqliteStore` (using `sea-query` with `default-features = false, features = ["backend-sqlite"]` and `sea-query-rusqlite`, plus `SqliteStore::open_in_memory()` for fast in-memory tests) behind a backend-agnostic `BrokerStore::query` and `BrokerStore::caller_awareness` contract without duplicating a relational query engine in `InMemoryStore`.
- Every authenticated broker command (`register`, `query`, `send`, `revoke`, `wait`, plus `ack`) returns a uniform `CommandEnvelope<T>` carrying optional `caller_awareness` (the caller's still-`pending` outbound messages with message ID, recipient, thread, age, live recipient status, and optional unread-alert countdown, plus `pending_inbound_count`) and appends a single compact footer line to `rendered` when non-empty, governed by `config/defaults.yaml` and `config/schema.yaml`.
- One uniform `query` surface serves read operations across MCP (`query` inside a flat Draft 2020-12 catalog `<= 4,500 B` with quoted-metadata `toolSummary` templates), HTTP (`POST /query`), and CLI (`agentelegraph query` plus `messages`, `unread`, and `activity` shortcuts).
- All harness plugins (`plugins/`), hooks (`src/hooks/`, `src/cli/harness/hook/`), `src/proxy/state.rs`, `nix/harness-permissions.nix`, `skills/agentelegraph/SKILL.md`, `README.md`, `docs/`, and integration/E2E tests reflect the breaking consolidation cleanly.

### Check

- `cargo test --workspace` passes unit, `SqliteStore::open_in_memory()` query coverage, `EXPLAIN QUERY PLAN` index verification, sub-millisecond awareness query timing, MCP schema compactness (`<= 4,500 B`, zero `$defs`/`$ref`/`oneOf`/`anyOf`), HTTP `POST /query`, CLI table/JSON formatting, and hook/plugin tests.
- `agentelegraph config print-default`, `agentelegraph config check`, and `agentelegraph config schema` include all `display.outbound_unread_*` and `display.inbound_unread_footer` keys with schema parity tests passing.
- `nix flake check` passes all Rust tests, Clippy lints, formatting checks, harness-permissions checks, and Nix module evaluation checks.
