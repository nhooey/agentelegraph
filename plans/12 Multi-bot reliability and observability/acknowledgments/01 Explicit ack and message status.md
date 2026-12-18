---
state: implemented
needs:
  - conversation-history-retrieval
touches:
  - migrations/0009_message_ack_status.sql
  - nix/harness-permissions.nix
  - src/bin/mux_e2e/mock_peer/protocol.rs
  - src/broker/
  - src/channels/mod.rs
  - src/cli/broker/
  - src/cli/mod.rs
  - src/client/mod.rs
  - src/core/display/tests.rs
  - src/core/mod.rs
  - src/core/model/delivery.rs
  - src/core/model/message.rs
  - src/core/model/mod.rs
  - src/core/model/tests.rs
  - src/core/state.rs
  - src/core/state/tests.rs
  - src/hooks/claude/post_wait.rs
  - src/protocol/http.rs
  - src/protocol/mcp.rs
  - src/proxy/state.rs
  - src/server/http.rs
  - src/server/mcp.rs
  - src/storage/contract_tests.rs
  - src/storage/mod.rs
  - src/storage/sqlite/messages.rs
  - src/storage/sqlite/migrations.rs
  - src/storage/sqlite/mod.rs
  - src/storage/sqlite/tests.rs
  - tests/e2e_broker/
  - tests/mux_e2e_driver/
  - tests/store_differential/
---

# Explicit recipient acknowledgment and message status

## Observed state

`DeliveryState` (`src/core/model/delivery.rs`) represents only `pending`, `delivered`, and `revoked`, and `wait_for_message` marks messages `delivered` immediately when drained.
Recipients have no way to explicitly report that a request was `accepted`, `started`, `finished`, or hit a problem (`failed`), and senders have no way to inspect a message's progress state by `message_id`.

## Desired state

- Messages carry an orthogonal typed `AckState` (`unacked`, `accepted`, `started`, `finished`, `failed`), nullable `ack_updated_at_ms`, and optional short `ack_note` (`<= 500` UTF-8 bytes) persisted via forward SQLite migration `migrations/0009_message_ack_status.sql` (version `9` in `src/storage/sqlite/migrations.rs`, defaulting rows to `'unacked'`) with full `InMemoryStore`/`SqliteStore` parity in `src/storage/contract_tests.rs`, while keeping `DeliveryState` (`pending`, `delivered`, `revoked`) and default `wait_for_message` auto-drain intact.
- Pure state-transition rules in `src/core/model/delivery.rs` enforce valid recipient progress transitions (`unacked` -> `accepted` | `started` | `finished` | `failed`; `accepted` -> `started` | `finished` | `failed`; `started` -> `finished` | `failed`; terminal `finished` and `failed` reject further transitions with `DomainError::InvalidAckTransition` -> HTTP `409 Conflict`) and forbid acknowledging `revoked` messages or messages not addressed to the calling `to_session` (`DomainError::UnauthorizedAck` -> HTTP `403 Forbidden`).
- Recipients update status mid-turn via a compact MCP `ack_message(message_id, status, note?, session_id?, session_secret?)` tool (serialized through `BindBarrier` in `src/server/mcp.rs`, classified as `ToolRetryPolicy::PreSendOnly` in `src/proxy/state.rs`, and keeping the six-tool flat Draft 2020-12 catalog at or below `4,500` bytes with zero `$defs`, `$ref`, `oneOf`, or `anyOf`), HTTP `POST /messages/{id}/status`, or `agentelegraph ack <message_id> <accepted|started|finished|failed> [--note <text>] [--json]` (registered in `nix/harness-permissions.nix`).
- Senders and recipients inspect a single message's delivery and acknowledgment status via header-authenticated `GET /messages/{id}` (`X-Agentelegraph-Session-Id` / `X-Agentelegraph-Session-Secret`, authorized strictly to `from_session` or `to_session`) and `agentelegraph status --message <message_id> [--json]`.
- End-to-end integration tests under `tests/e2e_broker/` verify `"agnes"` walking `accepted` -> `started` -> `finished` (and a separate `failed` transition with `ack_note`) over both MCP `ack_message` and `agentelegraph ack` while `"hank"` inspects progress via `GET /messages/{id}` and `agentelegraph status --message`, plus negative tests for invalid transitions (`409`), revoked messages (`409`), sender-acking-own-message (`403`), and third-party status inspection (`403`).

## Transition

1. Add `AckState`, `AckStatus`, transition validation, and typed errors (`DomainError::InvalidAckTransition`, `DomainError::UnauthorizedAck`) in `src/core/model/delivery.rs`, `src/core/model/message.rs`, and `src/core/model/mod.rs`, and implement `BrokerState::ack_message` and `BrokerState::get_message` in `src/core/state.rs`.
2. Add `migrations/0009_message_ack_status.sql` (version `9` in `src/storage/sqlite/migrations.rs`) adding `ack_state`, `ack_updated_at_ms`, and `ack_note` columns, implement `BrokerStore::ack_message` and `BrokerStore::get_message` in `InMemoryStore` (`src/storage/mod.rs`) and `SqliteStore` (`src/storage/sqlite/messages.rs`), and add parity tests in `src/storage/contract_tests.rs`.
3. Add `BrokerService::ack_message` and `BrokerService::get_message` enforcing `session_secret`, recipient-only ack authorization, and sender/recipient read scoping, and map `InvalidAckTransition` (`409 Conflict`) and `UnauthorizedAck` (`403 Forbidden`) in `src/server/http.rs`.
4. Expose `ack_message` in `src/protocol/mcp.rs` and `src/server/mcp.rs` (updating `BrokerMcpHandler::get_info`, `tool_schemas_are_flat_draft_2020_12_without_defs_or_polymorphic_refs`, and `serialized_tool_catalog_stays_within_compact_byte_caps` with `total <= 4_500`, plus `src/proxy/state.rs`), HTTP `POST /messages/{id}/status` and `GET /messages/{id}` in `src/server/http.rs` and `src/protocol/http.rs`, `BrokerClient::ack_message` / `BrokerClient::get_message` in `src/client/mod.rs`, `agentelegraph ack` / `agentelegraph status --message` in `src/cli/broker/` and `src/cli/mod.rs`, and `nix/harness-permissions.nix`.
5. Add unit tests for every valid and invalid state transition, authorization checks, schema-budget tests, and end-to-end tests in `tests/e2e_broker/` verifying `"agnes"` walking `accepted` -> `started` -> `finished` and `failed` with `ack_note` via MCP `ack_message` and `agentelegraph ack` while `"hank"` inspects `GET /messages/{id}` and `agentelegraph status --message`.
