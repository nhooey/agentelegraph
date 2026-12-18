---
state: implemented
needs:
  - broker-prefactoring
touches:
  - migrations/0007_idempotency_keys.sql
  - src/broker/send.rs
  - src/broker/tests/
  - src/channels/mod.rs
  - src/cli/broker/send.rs
  - src/cli/mod.rs
  - src/core/display/tests.rs
  - src/core/filter.rs
  - src/core/mod.rs
  - src/core/model/
  - src/core/state.rs
  - src/hooks/claude/post_wait.rs
  - src/protocol/mcp.rs
  - src/proxy/state.rs
  - src/server/http.rs
  - src/storage/contract_tests.rs
  - src/storage/mod.rs
  - src/storage/sqlite/messages.rs
  - src/storage/sqlite/migrations.rs
  - src/storage/sqlite/mod.rs
  - src/storage/sqlite/tests.rs
  - tests/e2e_broker/
  - tests/mcp_proxy.rs
---

# Idempotency keys on `send_message`

## Observed state

`SendMessageParams` (`src/protocol/mcp.rs`), `SendMessageInput` (`src/core/model/message.rs`), `POST /messages/send` (`src/server/http.rs`), and `agentelegraph send` (`src/cli/broker/send.rs`) carry no sender-supplied idempotency key.
`agentelegraph mcp-proxy` (`src/proxy/state.rs`) classifies `send_message` as `ToolRetryPolicy::PreSendOnly` to prevent duplicate inserts on mid-flight disconnects, so when a sender manually retries a timed-out or interrupted send, `SqliteStore::send_message_sql` (`src/storage/sqlite/messages.rs`) inserts a second row with a fresh `message_id` and wakes the recipient twice.

## Desired state

- `SendMessageInput`, `SendMessageParams`, HTTP `POST /messages/send`, and `agentelegraph send --idempotency-key <key>` accept an optional trimmed non-empty `idempotency_key` (`<= 128` UTF-8 bytes) for single-recipient sends; combining `idempotency_key` with `to_filter` fan-out fails fast with a typed `DomainError` mapped to HTTP `400 Bad Request`.
- Forward SQLite migration `migrations/0007_idempotency_keys.sql` (version `7` in `src/storage/sqlite/migrations.rs`) adds `idempotency_key TEXT` to `messages` with a partial unique index `CREATE UNIQUE INDEX idx_messages_sender_idempotency ON messages(from_session, idempotency_key) WHERE idempotency_key IS NOT NULL`, with symmetric behavior in `InMemoryStore` verified by `src/storage/contract_tests.rs`.
- Re-sending with an identical `(from_session, idempotency_key)` and matching `(to_session, body, normalized thread_id)` returns the original `MessageRecord` / `SentMessageSummary` with `deduplicated: true` inside `SendMessageResponse` without inserting a second row or triggering `WakeupHub` / `PushChannelRegistry` notifications.
- Reusing a stored `(from_session, idempotency_key)` with a different `to_session`, `body`, or normalized `thread_id` returns a typed `DomainError::IdempotencyConflict` mapped to HTTP `409 Conflict` in `message_domain_error_status`.
- `MessageRecord` and `SentMessageSummary` preserve `idempotency_key` (omitted from JSON when `None`), `agentelegraph mcp-proxy` upgrades single-recipient keyed `send_message` calls to `ToolRetryPolicy::AlwaysRetry` while keeping keyless sends at `PreSendOnly`, and the flat Draft 2020-12 MCP tool catalog stays at or below `4,500` serialized bytes.
- End-to-end tests under `tests/e2e_broker/` and `tests/mcp_proxy.rs` verify full HTTP + MCP + WAL SQLite + CLI idempotent retries, payload-conflict `409 Conflict`, `to_filter` `400 Bad Request`, cross-sender isolation, and mid-flight proxy reconnect retries.

## Transition

1. Add a validated `IdempotencyKey` wrapper, `DomainError::IdempotencyConflict`, and `to_filter` + `idempotency_key` validation in `src/core/model/` and `src/core/filter.rs`, extend `SendMessageInput`, `MessageRecord`, and `EnqueueOutcome` (`deduplicated: bool`) in `src/core/state.rs`, and implement atomic check-or-insert matching/conflict logic in `BrokerState::send_message`.
2. Add `migrations/0007_idempotency_keys.sql` and register version `7` in `src/storage/sqlite/migrations.rs`, return `StoredMessage { message, deduplicated }` from `BrokerStore::send_message` in `src/storage/mod.rs`, implement atomic check-or-insert inside `BEGIN IMMEDIATE` in `SqliteStore::send_message_sql`, and add parity coverage to `src/storage/contract_tests.rs`.
3. Skip `WakeupHub::notify`, `WakeupHub::notify_reply_waiters`, and `PushChannelRegistry::push_message` in `BrokerService::send_single_message` (`src/broker/send.rs`) when `deduplicated == true`, map `DomainError::IdempotencyConflict` to HTTP `409 Conflict` in `src/server/http.rs`, and surface `deduplicated: bool` (`skip_serializing_if = "std::ops::Not::not"`) on `SendMessageResponse` plus optional `idempotency_key` on `SentMessageSummary`.
4. Plumb optional `idempotency_key` through `SendMessageParams` (`src/protocol/mcp.rs`, keeping the serialized catalog `<= 4,500 B`), `POST /messages/send` (`src/protocol/http.rs`), `BrokerClient::send_message` (`src/client/mod.rs`), `agentelegraph send --idempotency-key` (`src/cli/mod.rs`, `src/cli/broker/send.rs`), and `classify_method_retry_policy` in `src/proxy/state.rs`.
5. Add unit, `src/storage/contract_tests.rs` parity, CLI, `tests/mcp_proxy.rs` mid-flight reconnect retry, and `tests/e2e_broker/` end-to-end tests verifying first send, reconnect + matching retry (`deduplicated: true`, single SQLite row, zero duplicate recipient wakeup), conflicting payload (`409 Conflict`), cross-sender key isolation, and `to_filter` + `idempotency_key` (`400 Bad Request`).
