---
state: proposed
needs:
  - send-and-schema-budget
touches:
  - migrations/0008_unread_timeout_alerts.sql
  - src/core/model/
  - src/core/state.rs
  - src/storage/mod.rs
  - src/storage/sqlite/
observed-commit: f9da742
---

# Durable alert state and atomic claim

## Observed state

`migrations/0003_revoked_state.sql` defines `messages` with `created_at_ms`, `delivered_at_ms`, and `revoked_at_ms`, `migrations/0004_session_mode.sql` already persists `sessions.mode` (`listen`, `on-demand`, `send-only`), `migrations/0005_mcp_sessions.sql` adds `mcp_sessions`, `migrations/0006_session_exited_at.sql` adds `sessions.exited_at_ms`, and `migrations/0007_query_indexes.sql` (from [Uniform query and outbound status](../../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md)) adds composite query indexes.
`BrokerStore` (`src/storage/mod.rs`), `BrokerState` (`src/core/state.rs`), `InMemoryStore`, and `SqliteStore` (`src/storage/sqlite/`) have no `unread_alert_at_ms` / `unread_alert_sent_at_ms` columns or atomic `claim_due_unread_alerts` method.

## Desired state

- SQLite migration `migrations/0008_unread_timeout_alerts.sql` applies idempotently in `SqliteStore::migrate` (version `8`) alongside `sessions.mode` from `migrations/0004_session_mode.sql`:
  - Defines nullable `unread_alert_at_ms INTEGER` and `unread_alert_sent_at_ms INTEGER` columns on `messages`.
  - Defines partial index `idx_messages_due_unread_alerts` on `messages (unread_alert_at_ms, id) WHERE delivery_state = 'pending' AND unread_alert_at_ms IS NOT NULL AND unread_alert_sent_at_ms IS NULL` so due-alert scans stay O(due) regardless of historical message volume.
- `BrokerStore` defines `claim_due_unread_alerts(&mut self, now: TimestampMs, limit: usize) -> Result<Vec<MessageRecord>, StorageError>` that atomically transitions eligible rows (`delivery_state = 'pending' AND unread_alert_at_ms IS NOT NULL AND unread_alert_at_ms <= now AND unread_alert_sent_at_ms IS NULL`) by setting `unread_alert_sent_at_ms = now` inside a single `Immediate` write transaction before returning the claimed records.
- `BrokerStore::query` and `BrokerStore::caller_awareness` project `unread_alert_at` and `unread_alert_sent_at` on returned rows so pull-based delivery and alert-deadline inspection works through the uniform query surface with zero duplicate store methods.
- `InMemoryStore` and `SqliteStore` behave identically on send, drain, revoke, query, claim, and restart-recovery scenarios.

## Transition

- Add `migrations/0008_unread_timeout_alerts.sql` and wire version `8` into `SqliteStore::migrate` in `src/storage/sqlite/migrations.rs`.
- Persist and project `unread_alert_at` and `unread_alert_sent_at` on `MessageRecord` across `BrokerState` (`src/core/state.rs`), `InMemoryStore` (`src/storage/mod.rs`), and `SqliteStore` (`src/storage/sqlite/`).
- Add `claim_due_unread_alerts` to `BrokerStore`, `InMemoryStore`, and `SqliteStore`, using an `Immediate` SQLite transaction so concurrent ticks can never claim the same alert twice.
- Add parity tests verifying that `InMemoryStore` and `SqliteStore` produce identical results across pending, delivered, revoked, double-claim, query projection, and SQLite reopen-after-restart cases.
