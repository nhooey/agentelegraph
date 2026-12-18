---
state: implemented
needs:
  - idempotency-keys
  - permanent-bot-identities
touches:
  - migrations/0008_message_history_indexes.sql
  - nix/harness-permissions.nix
  - src/broker/register.rs
  - src/broker/service.rs
  - src/broker/tests/
  - src/cli/broker/
  - src/cli/mod.rs
  - src/client/mod.rs
  - src/core/mod.rs
  - src/core/model/message.rs
  - src/core/model/mod.rs
  - src/core/state.rs
  - src/protocol/http.rs
  - src/protocol/mcp.rs
  - src/server/http.rs
  - src/storage/contract_tests.rs
  - src/storage/mod.rs
  - src/storage/sqlite/messages.rs
  - src/storage/sqlite/migrations.rs
  - src/storage/sqlite/mod.rs
  - src/storage/sqlite/tests.rs
  - tests/e2e_broker/
---

# Conversation history retrieval across harness switches

## Observed state

Previously `delivered` messages stay persisted in SQLite (`messages`) for audit, but `BrokerStore`, `src/server/http.rs`, `src/protocol/mcp.rs`, and `src/cli/broker/` provide no read-only endpoint or command to query them.
When a bot with a permanent identity switches from Claude Code to Codex mid-conversation, the taking-over harness receives only still-`pending` messages on `wait_for_message` and has no way to pull prior delivered messages from the thread.

## Desired state

- `BrokerStore::list_messages` (read-only `&self`, verified symmetrically across `InMemoryStore` and `SqliteStore` in `src/storage/contract_tests.rs`) executes non-destructive history queries scoped strictly to `caller_session` (`from_session == caller OR to_session == caller`), filtered by optional `peer`, `thread_id`, `since_id`, and `limit` (default `50`, capped at `200`), ordered deterministically by `id ASC` without modifying `delivery_state` or waking listeners.
- Forward SQLite migration `migrations/0008_message_history_indexes.sql` (version `8` in `src/storage/sqlite/migrations.rs`) adds composite indexes `idx_messages_from_id ON messages(from_session, id)`, `idx_messages_to_id ON messages(to_session, id)`, and `idx_messages_created_at ON messages(created_at_ms)` so peer and thread history reads avoid full-table scans (aligned directly with Plan `04`'s index layout).
- `GET /messages` authenticates the calling session via `X-Agentelegraph-Session-Id` and `X-Agentelegraph-Session-Secret` HTTP headers (never query-string secrets), accepts `peer`, `thread_id`, `since_id`, and `limit` query parameters, and returns matching `MessageRecord` rows in JSON.
- `agentelegraph messages [--peer <session>] [--thread <subject>] [--since-id <id>] [--limit <n>] [--from <session>] [--secret <secret>] [--json]` (added to `nix/harness-permissions.nix` and sharing the exact CLI subcommand name Plan `04` uses as its alias for `agentelegraph query messages`) prints formatted message history or JSON using standard CLI credential resolution.
- `RegisterParams` accepts an optional compact `include_recent_messages: Option<usize>` (capped at `50`) populating optional `RegisterResponse.recent_messages` (`skip_serializing_if = "Option::is_none"`) so a bot taking over its permanent identity on another harness recovers recent thread history on Turn 1 while keeping the flat Draft 2020-12 MCP tool catalog at or below `4,500` serialized bytes.
- End-to-end tests in `tests/e2e_broker/` verify the complete vendor-switch history workflow (`"hank"` switching from `claude-code` to `codex`, pulling prior `"agnes"` thread history via `register.include_recent_messages`, `GET /messages`, and `agentelegraph messages`, and proving third-party sessions cannot read another pair's history).

## Transition

1. Define `MessageHistoryQuery` in `src/core/model/message.rs`, implement `BrokerState::list_messages` in `src/core/state.rs`, add `migrations/0008_message_history_indexes.sql` (version `8` in `src/storage/sqlite/migrations.rs`), implement `BrokerStore::list_messages` in `src/storage/mod.rs` and `src/storage/sqlite/messages.rs`, and add `InMemoryStore`/`SqliteStore` parity plus `EXPLAIN QUERY PLAN` index checks in `src/storage/contract_tests.rs` and `src/storage/sqlite/tests.rs`.
2. Add `BrokerService::list_messages` verifying `session_secret` and scoping results strictly to messages involving the authenticated session, and wire optional `include_recent_messages` into `RegisterParams`, `RegisterResponse`, and `BrokerService::register` (`src/protocol/mcp.rs`, `src/broker/register.rs`, updating MCP schema-budget tests to assert `<= 4,500 B`).
3. Expose `GET /messages` (header-authenticated via `X-Agentelegraph-Session-Id` / `X-Agentelegraph-Session-Secret`) in `src/server/http.rs` and `src/protocol/http.rs`, `BrokerClient::list_messages` in `src/client/mod.rs`, `agentelegraph messages` in `src/cli/broker/` and `src/cli/mod.rs`, and allow-list entries in `nix/harness-permissions.nix`.
4. Add unit, authorization-isolation, CLI, and `tests/e2e_broker/` end-to-end integration tests verifying `"hank"` exchanging messages with `"agnes"` on `claude-code`, switching to `codex` under the same permanent identity, recovering prior delivered history via `register.include_recent_messages`, `GET /messages` (filtering by `peer`, `thread_id`, `since_id`, and `limit`), and `agentelegraph messages`, while rejecting unauthenticated (`401`/`403`) and third-party reads.
