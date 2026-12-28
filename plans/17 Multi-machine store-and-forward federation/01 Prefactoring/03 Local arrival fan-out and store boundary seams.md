---
state: implemented
touches:
  - src/broker/send.rs
  - src/broker/service.rs
  - src/core/state.rs
  - src/storage/sqlite/sessions.rs
  - src/storage/contract_tests.rs
observed-commit: 25a09db
---

# Local arrival fan-out and store boundary seams

## Observed state

`send_single_message` and `send_filtered_message` in `src/broker/send.rs` duplicate the local arrival notification sequence (`WakeupHub` reply-waiter/general wakeup, `PushChannelRegistry::push_message`, `maybe_wake_recipient`, and `RecipientStatus` classification).
In storage, `SqliteStore::prune_expired_sql` (`src/storage/sqlite/sessions.rs`) relies implicitly on SQLite's `to_session REFERENCES sessions(session_id) ON DELETE CASCADE`, whereas `BrokerState::prune_expired` (`src/core/state.rs`) drops every message whose `to_session` is absent from `sessions`, which would prematurely delete remote `session@node` outbound records once the foreign key is relaxed in migration `0017`.

## Desired state

- `BrokerService::notify_local_arrival` encapsulates local waiter wakeup, scoped reply-waiter precedence, `PushChannelRegistry` push, `maybe_wake_recipient`, and `RecipientStatus` classification in one helper shared by `send_single_message`, `send_filtered_message`, and future federation ingest.
- Both `BrokerState::prune_expired` and `SqliteStore::prune_expired_sql` compute the exact set of expired non-protected local `sessions` first and delete only messages whose `to_session` belongs to that pruned local set inside the same transaction, preserving identical single-host behavior without depending on `ON DELETE CASCADE`.

### Check

- Existing broker `send`, `wake`, `push_channel`, `contract_tests`, and `store_differential` suites pass completely unchanged.
- Focused unit tests verify `notify_local_arrival` preserves reply-waiter precedence over general waiters and push channels, and verify `prune_expired` deletes messages for expired local sessions while leaving protected static identities and non-pruned targets untouched.

## Transition

1. Extract `LocalArrivalOutcome` and `BrokerService::notify_local_arrival` in `src/broker/send.rs` (or `src/broker/service.rs`) and replace both duplicated fan-out blocks in `send_single_message` and `send_filtered_message`.
2. Update `BrokerState::prune_expired` (`src/core/state.rs`) and `SqliteStore::prune_expired_sql` (`src/storage/sqlite/sessions.rs`) to collect expired local session IDs explicitly and delete matching `messages` rows in the same transaction before deleting the expired `sessions` rows.
3. Run `cargo test` and `store_differential` to verify bit-for-bit behavioral parity.
