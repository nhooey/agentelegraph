---
state: proposed
needs:
  - send-and-schema-budget
touches:
  - migrations/0004_unread_timeout_alerts.sql
  - src/core/model.rs
  - src/core/state.rs
  - src/storage/mod.rs
  - src/storage/sqlite.rs
observed-commit: 9b70a60
---

# Durable alert state and atomic claim

## Observed state

`migrations/0003_revoked_state.sql` defines `messages` with `created_at_ms`, `delivered_at_ms`, and `revoked_at_ms`, and `sessions` does not persist `register_mode` (`RegisterMode` is only returned in `RegisterResponse`).
`BrokerStore` (`src/storage/mod.rs`), `BrokerState` (`src/core/state.rs`), `InMemoryStore`, and `SqliteStore` (`src/storage/sqlite.rs`) have no methods to claim due unread alerts or query a message by ID.

## Desired state

- SQLite migration `migrations/0004_unread_timeout_alerts.sql` applies idempotently in `SqliteStore::migrate` and makes three schema additions:
  - Adds nullable `unread_alert_at_ms INTEGER` and `unread_alert_sent_at_ms INTEGER` columns to `messages`.
  - Creates partial index `idx_messages_due_unread_alerts` on `messages (unread_alert_at_ms, id) WHERE delivery_state = 'pending' AND unread_alert_at_ms IS NOT NULL AND unread_alert_sent_at_ms IS NULL` so due-alert scans stay O(due) regardless of historical message volume.
  - Adds `register_mode TEXT NOT NULL DEFAULT 'listen'` to `sessions` so `send-only` suppression survives broker restarts.
- `SessionRecord` and `RegisterInput` persist `register_mode: RegisterMode` across both `BrokerState`/`InMemoryStore` and `SqliteStore`.
- `BrokerStore` defines `claim_due_unread_alerts(&mut self, now: TimestampMs, limit: usize) -> Result<Vec<MessageRecord>, StorageError>` that atomically transitions eligible rows (`delivery_state = 'pending' AND unread_alert_at_ms IS NOT NULL AND unread_alert_at_ms <= now AND unread_alert_sent_at_ms IS NULL`) by setting `unread_alert_sent_at_ms = now` inside a single write transaction before returning the claimed records.
- `BrokerStore` defines `get_message(&self, message_id: MessageId) -> Result<Option<MessageRecord>, StorageError>` and `list_messages_from(&self, from_session: &SessionId, limit: usize) -> Result<Vec<MessageRecord>, StorageError>` for pull-based status inspection.
- `InMemoryStore` and `SqliteStore` behave identically on send, drain, revoke, claim, and restart-recovery scenarios.

## Transition

- Add `migrations/0004_unread_timeout_alerts.sql` and wire version `4` into `SqliteStore::migrate` in `src/storage/sqlite.rs`.
- Persist `register_mode` on `SessionRecord` and `RegisterInput`, and store `unread_alert_at` and `unread_alert_sent_at` on `MessageRecord` in `src/core/model.rs` and `src/core/state.rs`.
- Add `claim_due_unread_alerts`, `get_message`, and `list_messages_from` to `BrokerStore`, `InMemoryStore`, and `SqliteStore`, using an `Immediate` SQLite transaction so concurrent ticks can never claim the same alert twice.
- Add parity tests verifying that `InMemoryStore` and `SqliteStore` produce identical results across pending, delivered, revoked, double-claim, and SQLite reopen-after-restart cases.
