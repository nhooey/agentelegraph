---
state: implemented
needs:
  - explicit-ack-and-message-status
touches:
  - config/defaults.yaml
  - config/schema.yaml
  - migrations/0010_ack_leases.sql
  - src/broker/
  - src/cli/broker/messages.rs
  - src/cli/broker/send.rs
  - src/cli/broker/status.rs
  - src/cli/daemon/serve.rs
  - src/cli/mod.rs
  - src/config/
  - src/core/model/delivery.rs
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
  - tests/config_cli.rs
  - tests/e2e_broker/
  - tests/store_differential/
---

# Ack lease expiry and crash visibility

## Observed state

Even with explicit `ack_message` transitions, if a recipient drains a message via `wait_for_message` and crashes before calling `ack_message(status: "accepted")`, the message remains `delivered` with `ack_state: unacked` indefinitely unless the broker tracks an acknowledgment deadline.

## Desired state

- `config/defaults.yaml`, `config/schema.yaml`, and `MessagesConfig` (`src/config/model.rs`, sharing the `messages:` namespace with Plan `05`) define `messages.default_ack_timeout_seconds` (`>= 1`), `messages.redeliver_on_ack_timeout: bool` (default `false`), and `messages.max_delivery_attempts` (`>= 1`), threaded into `BrokerOptions`.
- `send_message`, `POST /messages/send`, and `agentelegraph send` accept optional `require_ack: bool` (default `false`, preserving zero-friction interactive sessions) and `ack_timeout_seconds: Option<u64>` (falling back to `messages.default_ack_timeout_seconds` when `require_ack: true`), while keeping the six-tool flat Draft 2020-12 MCP catalog at or below `4,500` serialized bytes.
- Forward SQLite migration `migrations/0010_ack_leases.sql` (version `10` in `src/storage/sqlite/migrations.rs`) adds `require_ack`, `ack_timeout_seconds`, `ack_deadline_at_ms`, and `delivery_attempts` columns to `messages`, mirrored across `MessageRecord`, `SendMessageInput`, `InMemoryStore`, and `SqliteStore` with parity verified in `src/storage/contract_tests.rs`.
- Whenever a `require_ack: true` message is drained via `drain_unread` or `drain_matching_reply`, storage atomically records `ack_deadline_at_ms = delivered_at_ms + ack_timeout_seconds * 1000` and increments `delivery_attempts` inside the drain transaction.
- Any `require_ack: true` message whose `ack_state` stays `unacked` past `ack_deadline_at_ms` projects an explicit `ack_expired: true` flag on `GET /messages/{id}`, `GET /messages`, and `GET /activity` computed purely from `now >= ack_deadline_at_ms` against `BrokerService`'s injectable `Clock` with zero background timer drift.
- When `messages.redeliver_on_ack_timeout` is enabled (capped by `messages.max_delivery_attempts`), expired unacked `require_ack` messages with `delivery_attempts < max_delivery_attempts` are atomically re-queued (`DeliveryStatus::requeue_expired` -> `Pending`, clearing `delivered_at_ms` and `ack_deadline_at_ms` while preserving `delivery_attempts`) ahead of draining on the recipient's `wait_for_message`; once `delivery_attempts >= max_delivery_attempts`, redelivery stops and `ack_expired: true` stays surfaced.
- End-to-end integration tests under `tests/e2e_broker/` (using `TestServer` with `ManualClock` for zero-sleep deterministic expiry) simulate `"agnes"` draining a `require_ack: true` request from `"hank"` and dropping/exiting without acknowledging, verifying both default `ack_expired: true` crash visibility and opt-in bounded redelivery up to `max_delivery_attempts`.

## Transition

1. Add `MessagesConfig` (`default_ack_timeout_seconds`, `redeliver_on_ack_timeout`, `max_delivery_attempts`) to `src/config/model.rs`, `config/defaults.yaml`, and `src/config/validate.rs`, regenerate `config/schema.yaml`, and thread `MessagesConfig` through `BrokerOptions` in `src/broker/service.rs` and `src/cli/daemon/serve.rs`.
2. Add `migrations/0010_ack_leases.sql` (version `10` in `src/storage/sqlite/migrations.rs`) and `DeliveryStatus::requeue_expired` in `src/core/model/delivery.rs`, extending `MessageRecord`, `SendMessageInput`, `BrokerState::drain_unread`, `BrokerState::drain_matching_reply`, `InMemoryStore`, and `SqliteStore::drain_unread_sql` / `drain_matching_reply_sql` to set `ack_deadline_at_ms`, increment `delivery_attempts`, compute `ack_expired` purely against `now`, and perform opt-in bounded re-queue before drain.
3. Plumb `require_ack` and `ack_timeout_seconds` through `SendMessageParams` (`src/protocol/mcp.rs`, asserting catalog `<= 4,500 B`), `POST /messages/send` (`src/protocol/http.rs`), `BrokerClient`, and `agentelegraph send --require-ack --ack-timeout-seconds` (`src/cli/mod.rs`, `src/cli/broker/send.rs`).
4. Add config tests in `tests/config_cli.rs`, `src/storage/contract_tests.rs` parity tests, and deterministic `ManualClock` end-to-end crash-simulation tests in `tests/e2e_broker/` verifying `"agnes"` draining and dropping a `require_ack` request without acking -> `ack_expired: true` after `ack_timeout_seconds` on `GET /messages/{id}`, plus opt-in redelivery stopping cleanly at `max_delivery_attempts`.
