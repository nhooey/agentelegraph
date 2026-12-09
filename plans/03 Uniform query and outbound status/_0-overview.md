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
observed-commit: 61fc760
---

# Uniform query and outbound status

## Observed state

Read and inspection paths in `agentelegraph` are fragmented and session-only: `src/core/filter.rs` defines `SessionFilter` solely for `list_sessions` and `send_message` targeting, `src/server/http.rs` exposes only `GET /sessions`, `src/cli/mod.rs` exposes only `agentelegraph sessions` (alias `list`), and `src/storage/sqlite/` has only `idx_messages_target_state_id` (`(to_session, delivery_state, id)`) with no message or thread query API.
MCP tools (`register`, `list_sessions`, `send_message`, `revoke_message`, `wait_for_message`) return disparate response structs with no shared envelope, so a sender calling `send_message`, `list_sessions`, `register`, `revoke_message`, or `wait_for_message` receives no synchronous visibility into which of its previously sent messages remain `pending`, how old they are, whether each recipient is `listening`, `idle`, or `stale`, or whether new inbound messages arrived mid-turn.

## Non-goals

- Backwards-compatibility shims for removed or renamed endpoints (`GET /sessions`, `list_sessions`, `agentelegraph sessions`) are intentionally excluded so the broker converges on one clean, uniform surface without duplicate maintenance paths.
- Free-text query DSLs or arbitrary SQL pass-through are out of scope; all predicates remain strongly typed algebraic data types in `src/core/query.rs`.
- Asynchronous delayed notifications when a sender is idle belong to [Unread timeout alerts](../04%20Unread%20timeout%20alerts/_0-overview.md); this plan supplies the synchronous pre-timeout awareness layer on every command and exposes remaining alert countdowns when deadlines exist.
- External storage plugin process supervision and wire framing belong to [Storage plugins](../07%20Storage%20plugins/_0-overview.md); this plan aligns the storage query boundary so external plugins implement one composable `query` plus `caller_awareness` contract.

## Rabbit holes

> [!WARNING]
> Do not allow `query` on `pending` messages to mark them `delivered` or trigger `WakeupHub` / `ChannelRegistry` notifications; every query view must be strictly non-destructive and read-only.

- Do not exceed 5 MCP tools or `4,500` serialized bytes across the flat Draft 2020-12 MCP tool catalog (and never emit `$defs`, `$ref`, `oneOf`, or `anyOf`), or Antigravity CLI's 20k-token customization budget will silently evict `agentelegraph` tools.
- Do not let per-command `caller_awareness` queries perform full-table scans on `messages` or clutter `rendered` output when the caller has zero pending outbound and zero pending inbound messages.
- Do not leave stale tool-name matchers in `plugins/harnesses/antigravity/mcp_config.json`, `plugins/harnesses/claude/hooks/hooks.json`, `plugins/harnesses/opencode/agentelegraph.ts`, `src/hooks/`, or `src/cli/hook/` after renaming MCP tools.

## Architecture and domain split

- **Query:** pure-`std` typed `Query` ADT (`sessions`, `messages`, `threads`, and `summary` views), unified `SessionSelector` reused by both queries and `send` targeting, `CommandEnvelope<T>` and `CallerAwareness` domain models, display footer rendering, and shipped configuration defaults.
- **Storage:** composite SQLite indexes in `migrations/0006_query_indexes.sql` guaranteeing sub-millisecond indexed reads with zero full-table scans, non-destructive peek semantics, and a single `query` plus `caller_awareness` storage boundary aligned with [Storage plugins](../07%20Storage%20plugins/_0-overview.md).
- **Broker:** unified `BrokerService::query` joining in-process `WakeupHub` and `ChannelRegistry` liveness onto sessions and messages, `send` targeting consolidation, and automatic piggybacked `CallerAwareness` attachment on every authenticated command complementing [Unread timeout alerts](../04%20Unread%20timeout%20alerts/_0-overview.md).
- **Protocol:** breaking consolidation of the MCP tool catalog to five compact flat Draft 2020-12 tools (`register`, `query`, `send`, `revoke`, `wait`) within the Antigravity CLI token budget, plus replacement of `GET /sessions` with `POST /query` in HTTP and `BrokerClient`.
- **CLI:** replacement of `agentelegraph sessions` and `list` with `agentelegraph query` (plus `messages` and `unread` aliases) supporting full typed filters, aggregations, JSON output, and aligned terminal tables.
- **Migration:** breaking-refactor rollout across Antigravity, Claude Code, and OpenCode harness plugins, Rust hooks, `skills/agentelegraph/SKILL.md`, `README.md`, and `src/bin/mux_e2e/` tests.

Implementing [02 Deterministic guardrails](../02%20Deterministic%20guardrails/_0-overview.md) ahead of this plan provides immediate leverage: `insta` golden snapshots catch unintended MCP catalog (`<= 4,500 B`) or rendered card/table drift, the `proptest` differential store harness verifies `InMemoryStore` and `SqliteStore` query parity automatically, and structural search/replace (`ast-grep`) keeps breaking tool-name renames exact across Rust and TypeScript files.

```mermaid
flowchart LR
  query["Query (ADT, envelope, config)"]
  storage["Storage (indexes and store boundary)"]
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

- A single pure-`std` `Query` ADT in `src/core/query.rs` spans `sessions`, `messages`, `threads`, and `summary` views with typed session predicates (`SessionSelector`), message predicates (`MessageFilter`), time intervals and age bounds, sender/recipient live `RecipientStatus` joins, group-by aggregations, sorting, limits, and `include_body` control.
- `send` targeting reuses `SessionSelector` directly alongside atomic `min_recipients`, `max_recipients`, and `dry_run` count guards.
- `migrations/0006_query_indexes.sql` adds composite indexes on `messages` (`(delivery_state, from_session, created_at_ms)`, `(delivery_state, to_session, created_at_ms)`, and `(created_at_ms)`) so both `Query` and per-command `caller_awareness` execute in under `1 ms` without full-table scans, with full `InMemoryStore` and `SqliteStore` parity behind a backend-agnostic `BrokerStore::query` and `BrokerStore::caller_awareness` contract.
- Every authenticated broker command (`register`, `query`, `send`, `revoke`, `wait`) returns a uniform `CommandEnvelope<T>` carrying optional `caller_awareness` (the caller's still-`pending` outbound messages with message ID, recipient, thread, age, live recipient status, and optional unread-alert countdown, plus `pending_inbound_count`) and appends a single compact footer line to `rendered` when non-empty, governed by `config/defaults.yaml` and `config/schema.yaml`.
- One uniform `query` surface replaces fragmented read paths across MCP (`query` replacing `list_sessions` inside a 5-tool `<= 4,500 B` catalog), HTTP (`POST /query` replacing `GET /sessions`), and CLI (`agentelegraph query` plus `messages` and `unread` aliases replacing `agentelegraph sessions` and `list`).
- All harness plugins, hooks, `skills/agentelegraph/SKILL.md`, `README.md`, and integration/E2E tests reflect the breaking consolidation cleanly.

### Check

- `cargo test` passes unit, storage parity, `EXPLAIN QUERY PLAN` index verification, sub-millisecond awareness query timing, MCP schema compactness (`<= 4,500 B`, zero `$defs`/`$ref`/`oneOf`/`anyOf`), HTTP `POST /query`, CLI table/JSON formatting, and hook/plugin tests.
- `agentelegraph config show --defaults` and `agentelegraph config schema` include all `display.outbound_unread_*` and `display.inbound_unread_footer` keys with schema parity tests passing.
- `nix flake check` passes all Rust tests, Clippy lints, formatting checks, and Nix module evaluation checks.
