---
state: implemented
needs:
  - session-epoch-and-activity-refresh
touches:
  - src/core/model/ids.rs
  - src/core/model/delivery.rs
  - src/core/model/session.rs
  - src/core/query/mod.rs
  - src/core/query/tests.rs
  - src/broker/register.rs
  - src/broker/send.rs
  - src/broker/query.rs
  - src/broker/service.rs
  - src/channels/mod.rs
  - src/storage/sqlite/query/messages.rs
  - src/storage/sqlite/query_tests.rs
  - src/cli/broker/messages.rs
  - tests/integration/e2e_broker/policy.rs
  - tests/integration/e2e_broker/history.rs
observed-commit: d0c971c
---

# Alert and channel spoofing defense, query redaction, input validation, and since_id pagination

## Observed state

`build_mcp_channel_notification` (`src/channels/mod.rs`) inserts user `message.metadata` after trusted envelope keys (allowing `from_session` spoofing), `send_message` permits arbitrary `agentelegraph.*` metadata keys while `is_unread_timeout_alert`/`is_ack_timeout_alert`/`is_broker_alert` (`src/core/model/delivery.rs`) check only metadata without verifying `from_session == BROKER_SYSTEM_SESSION_ID`, `BROKER_SYSTEM_SESSION_ID` (`"agentelegraph"`) is not reserved during `register`, `QueryView::Messages` (`include_body: false`) leaks `ack_note`, `metadata`, and `idempotency_key` while failing open if `caller_session` is `None` on `include_body: true`, core newtypes derive transparent `Deserialize` accepting negative timestamps and control-character session metadata values, `UnknownTargetSession` discloses unauthorized `active_sessions` under enforced `policy.grants`, and `QueryView::Messages` with `since_id` defaults to `CreatedDesc` / `(created_at_ms, id)` causing skipped pages and full index scans.

## Desired state

- `register` rejects `BROKER_SYSTEM_SESSION_ID` (`"agentelegraph"`), `send_message` rejects reserved metadata keys (`agentelegraph.*`, `from_session`, `to_session`, `message_id`, `thread_id`, `created_at_ms`), `build_mcp_channel_notification` inserts user metadata before trusted envelope keys, and `is_unread_timeout_alert`, `is_ack_timeout_alert`, and `is_broker_alert` require `msg.from_session == BROKER_SYSTEM_SESSION_ID`.
- `build_messages_select` (`src/storage/sqlite/query/messages.rs`) projects `NULL` for `ack_note` and `idempotency_key` and `'{}'` for `metadata` whenever `!include_body`, both `BrokerService::query` and `build_messages_select` fail closed with `DomainError::SessionNotBound` when `include_body && caller_session.is_none()`, and `BrokerWakeProbe::has_pending_messages` (`src/broker/service.rs`) excludes synthetic alerts via `row.from_session != BROKER_SYSTEM_SESSION_ID` without relying on unredacted `metadata`.
- `TimestampMs`, `MessageId`, `SessionId`, `SessionSecret`, and `IdempotencyKey` (`src/core/model/ids.rs`) validate via `#[serde(try_from = ...)]` and `TryFrom`, `validate_session_metadata` (`src/core/model/session.rs`) rejects control characters in values, and `send_single_message` omits or policy-filters `active_sessions` in `UnknownTargetSession` when `policy.is_enforced()`.
- `QuerySort::IdAsc` (`sea_query::Order::Asc` on `m.id`) is added to `src/core/query/mod.rs`, `effective_sort` defaults to `IdAsc` whenever `messages.since_id.is_some()`, incompatible sorts combined with `since_id` fail validation with `400 Bad Request`, and SQLite executes `since_id` pagination via an `O(log N)` primary-key seek.

### Check

- Tests in `src/channels/mod.rs`, `src/storage/sqlite/query_tests.rs`, `tests/integration/e2e_broker/policy.rs`, and `tests/integration/e2e_broker/history.rs` verify reserved `BROKER_SYSTEM_SESSION_ID` rejection, forged `agentelegraph.*`/`from_session` metadata rejection, `include_body: false` redaction of `ack_note`/`metadata`/`idempotency_key`, fail-closed `include_body: true` without caller, negative timestamp and control-char metadata rejection, ACL non-disclosure on `UnknownTargetSession`, and `BrokerWakeProbe` synthetic-alert exclusion with redacted metadata.
- `EXPLAIN QUERY PLAN` and out-of-order-timestamp pagination tests in `src/storage/sqlite/query_tests.rs` confirm `since_id` uses `SEARCH m USING INTEGER PRIMARY KEY (rowid>?)` and returns every row across pages even when `created_at_ms` moves backward.

## Transition

1. Implement validating `#[serde(try_from = ...)]` deserialization on core ID and timestamp newtypes in `src/core/model/ids.rs` and reject control characters in `validate_session_metadata` (`src/core/model/session.rs`).
2. Reserve `BROKER_SYSTEM_SESSION_ID` in `src/broker/register.rs`, reject reserved metadata keys in `src/broker/send.rs`, insert trusted envelope keys last in `src/channels/mod.rs`, require `msg.from_session == BROKER_SYSTEM_SESSION_ID` in `src/core/model/delivery.rs`, and filter/omit `active_sessions` in `UnknownTargetSession` under enforced `policy.grants`.
3. Redact `ack_note`, `metadata`, and `idempotency_key` on `!include_body` and fail closed on `include_body && caller_session.is_none()` in `src/broker/query.rs` and `src/storage/sqlite/query/messages.rs`, updating `BrokerWakeProbe::has_pending_messages` (`src/broker/service.rs`) to rely on reserved `BROKER_SYSTEM_SESSION_ID`.
4. Add `QuerySort::IdAsc` in `src/core/query/mod.rs` and `src/storage/sqlite/query/messages.rs`, wire `src/cli/broker/messages.rs` to use forward `since_id` pagination cleanly, and add security, privacy, and `EXPLAIN QUERY PLAN` tests.
