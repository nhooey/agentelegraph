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
observed-commit: 3f9764e
---

# Uniform query and outbound status

## Observed state

Read and inspection paths in `agentelegraph` are fragmented and session-only: `src/core/filter.rs` defines `SessionFilter` solely for `list_sessions` and `send_message` targeting, `src/server/http.rs` exposes only `GET /sessions`, `src/cli/mod.rs` exposes only `agentelegraph sessions` (alias `list`), and `src/storage/sqlite.rs` has only `idx_messages_target_state_id` (`(to_session, delivery_state, id)`) with no message or thread query API.
MCP tools (`register`, `list_sessions`, `send_message`, `revoke_message`, `wait_for_message`) return disparate response structs with no shared envelope, so a sender calling `send_message`, `list_sessions`, `register`, `revoke_message`, or `wait_for_message` receives no synchronous visibility into which of its previously sent messages remain `pending`, how old they are, whether each recipient is `listening`, `idle`, or `stale`, or whether new inbound messages arrived mid-turn.

## Non-goals

- Backwards-compatibility shims for removed or renamed endpoints (`GET /sessions`, `list_sessions`, `agentelegraph sessions`) are intentionally excluded so the broker converges on one clean, uniform surface without duplicate maintenance paths.
- Free-text query DSLs or arbitrary SQL pass-through are out of scope; all predicates remain strongly typed algebraic data types in `src/core/query.rs`.
- Asynchronous delayed notifications when a sender is idle belong to [Unread timeout alerts](../Unread%20timeout%20alerts/readme.md); this plan supplies the synchronous pre-timeout awareness layer on every command and exposes remaining alert countdowns when deadlines exist.
- External storage plugin process supervision and wire framing belong to [Storage plugins](../Storage%20plugins/readme.md); this plan aligns the storage query boundary so external plugins implement one composable `query` plus `caller_awareness` contract.

## Rabbit holes

- Do not allow `query` on `pending` messages to mark them `delivered` or trigger `WakeupHub` / `ChannelRegistry` notifications; every query view must be strictly non-destructive and read-only.
- Do not exceed 5 MCP tools or `4,500` serialized bytes across the flat Draft 2020-12 MCP tool catalog (and never emit `$defs`, `$ref`, `oneOf`, or `anyOf`), or Antigravity CLI's 20k-token customization budget will silently evict `agentelegraph` tools.
- Do not let per-command `caller_awareness` queries perform full-table scans on `messages` or clutter `rendered` output when the caller has zero pending outbound and zero pending inbound messages.
- Do not leave stale tool-name matchers in `plugins/antigravity/mcp_config.json`, `plugins/claude/hooks/hooks.json`, `plugins/opencode/agentelegraph.ts`, or `src/hooks/` after renaming MCP tools.

## Desired state

- A single pure-`std` `Query` ADT in `src/core/query.rs` spans `sessions`, `messages`, `threads`, and `summary` views with typed session predicates (`SessionSelector`), message predicates (`MessageFilter`), time intervals and age bounds, sender/recipient live `RecipientStatus` joins, group-by aggregations, sorting, limits, and `include_body` control.
- `send` targeting reuses `SessionSelector` directly alongside atomic `min_recipients`, `max_recipients`, and `dry_run` count guards.
- `migrations/0005_query_indexes.sql` adds composite indexes on `messages` (`(delivery_state, from_session, created_at_ms)`, `(delivery_state, to_session, created_at_ms)`, and `(created_at_ms)`) so both `Query` and per-command `caller_awareness` execute in under `1 ms` without full-table scans, with full `InMemoryStore` and `SqliteStore` parity behind a backend-agnostic `BrokerStore::query` and `BrokerStore::caller_awareness` contract.
- Every authenticated broker command (`register`, `query`, `send`, `revoke`, `wait`) returns a uniform `CommandEnvelope<T>` carrying optional `caller_awareness` (the caller's still-`pending` outbound messages with message ID, recipient, thread, age, live recipient status, and optional unread-alert countdown, plus `pending_inbound_count`) and appends a single compact footer line to `rendered` when non-empty, governed by `config/defaults.yaml` and `config/schema.yaml`.
- One uniform `query` surface replaces fragmented read paths across MCP (`query` replacing `list_sessions` inside a 5-tool `<= 4,500 B` catalog), HTTP (`POST /query` replacing `GET /sessions`), and CLI (`agentelegraph query` plus `messages` and `unread` aliases replacing `agentelegraph sessions` and `list`).
- All harness plugins, hooks, `skills/agentelegraph/SKILL.md`, `README.md`, and integration/E2E tests reflect the breaking consolidation cleanly.

### Check

- `cargo test` passes unit, storage parity, `EXPLAIN QUERY PLAN` index verification, sub-millisecond awareness query timing, MCP schema compactness (`<= 4,500 B`, zero `$defs`/`$ref`/`oneOf`/`anyOf`), HTTP `POST /query`, CLI table/JSON formatting, and hook/plugin tests.
- `agentelegraph config show --defaults` and `agentelegraph config schema` include all `display.outbound_unread_*` and `display.inbound_unread_footer` keys with schema parity tests passing.
- `nix flake check` passes all Rust tests, Clippy lints, formatting checks, and Nix module evaluation checks.
