---
state: implemented
touches:
  - src/core/alerts.rs
  - src/core/mod.rs
  - src/core/state.rs
  - src/storage/mod.rs
  - src/storage/sqlite/mod.rs
  - src/storage/sqlite/messages.rs
  - src/storage/sqlite/sessions.rs
  - src/broker/alerts.rs
  - src/broker/send.rs
  - src/storage/contract_tests.rs
  - src/storage/sqlite/tests.rs
  - src/broker/tests/alerts.rs
  - src/broker/tests/send.rs
  - src/broker/tests/query.rs
observed-commit: d0c971c
---

# Atomic alert and broadcast batches and SQLite WAL permissions

## Observed state

`process_due_alerts_of_kind` (`src/broker/alerts.rs`, covering both `AlertSweepKind::UnreadTimeout` and `AlertSweepKind::AckExpiry`) stamps due rows in Transaction 1 and then calls `store.send_message` in up to 64 separate transactions outside it, `send_filtered_message` (`src/broker/send.rs`) writes per-recipient messages in separate `BEGIN IMMEDIATE` transactions (causing partial broadcasts on error, duplicate sends on retry, and `N` sequential `fsync`s) while returning `deliveries: Some(Vec::new())` on `dry_run: true`, and `SqliteStore::open` (`src/storage/sqlite/mod.rs`) runs `restrict_db_file_permissions` before `-wal`/`-shm` sidecars exist and leaves pre-existing `0o755` parent directories untouched.

## Desired state

- `BrokerStore` (`src/storage/mod.rs`), `BrokerState` (`src/core/state.rs`), and `SqliteStore` (`src/storage/sqlite/messages.rs`, via `Connection::transaction_with_behavior(TransactionBehavior::Immediate)`) expose single-transaction batch operations for multi-recipient broadcasts (`send_messages_batch`) and atomic alert claiming plus enqueueing across both `UnreadTimeout` and `AckExpiry` sweep kinds.
- A mid-batch storage failure or crash during filtered broadcast or alert sweeping rolls back the entire batch atomically with one `fsync` per batch, emitting zero orphaned alert stamps and zero partial broadcasts before waking recipients outside `self.store.lock()`.
- `send_filtered_message` returns `deliveries: None` when `dry_run` is `true` while populating `matched_sessions` cleanly.
- `SqliteStore::open` tightens already-created database parent directories to `0o700` on Unix via `crate::util::fs::ensure_owner_only_dir` and initializes and restricts the main database plus `-wal` and `-shm` sidecar files to `0o600`, holding those permissions across clean checkpointed reopens.

### Check

- Contract and SQLite tests in `src/storage/contract_tests.rs`, `src/storage/sqlite/tests.rs`, `src/broker/tests/alerts.rs`, and `src/broker/tests/send.rs` verify atomic rollback on injected mid-batch failure for both broadcast sends and unread/ack-expiry alert sweeps, single-transaction commit behavior, and `deliveries: None` on `dry_run: true`.
- Unix permission tests in `src/storage/sqlite/tests.rs` verify `0o700` on a prior `0o755` parent directory and `0o600` on `.db`, `-wal`, and `-shm` both on fresh open and after closing, checkpointing, reopening, and writing again.

## Transition

1. Add single-transaction `send_messages_batch` and atomic alert claim-and-enqueue store methods to `BrokerStore`, `InMemoryStore` (`src/core/state.rs`), and `SqliteStore` (`src/storage/sqlite/messages.rs`) using `Connection::transaction_with_behavior(TransactionBehavior::Immediate)`.
2. Refactor `process_due_alerts_of_kind` (`src/broker/alerts.rs`) and `send_filtered_message` (`src/broker/send.rs`) to commit through the atomic batch methods, drop `self.store.lock()` before waking recipients or pushing channels, and return `deliveries: None` on `dry_run: true`.
3. Update `SqliteStore::open` and `restrict_db_file_permissions` in `src/storage/sqlite/mod.rs` to enforce `0o700` via `crate::util::fs::ensure_owner_only_dir` on existing parent directories and touch/restrict `-wal` and `-shm` sidecars to `0o600` after enabling WAL mode.
4. Add atomicity, rollback, dry-run, and WAL-reopen permission tests across contract, SQLite, and broker test suites.
