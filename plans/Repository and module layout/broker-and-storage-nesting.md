---
state: implemented
needs: []
touches:
  - src/broker/
  - src/storage/sqlite/
observed-commit: a92ea30
---

# Nested broker orchestration and SQLite storage

## Observed state

`src/broker/mod.rs` (2,912 lines) is the largest file in the repository and a frequent merge-conflict hotspot, combining `BrokerService` lifecycle, wait/session authentication, session registration, direct/filtered message sending, blocking wait/drain, waiter cancellation, and all broker unit tests in one file.
`src/storage/sqlite.rs` (1,096 lines) combines SQLite connection setup and migrations, session queries, message queries, and SQLite tests in one file.

## Desired state

- `src/broker/` is organized into single-responsibility submodules preserving all public re-exports in `src/broker/mod.rs`:
  - `src/broker/mod.rs`: module declarations and `pub use` re-exports.
  - `src/broker/service.rs`: `BrokerService` struct definition, constructors, health metrics, and shared helpers.
  - `src/broker/auth.rs`: session secret verification and wait authorization checks.
  - `src/broker/register.rs`: session registration and reclamation flow.
  - `src/broker/send.rs`: direct and filtered message dispatch plus wakeup signaling.
  - `src/broker/wait.rs`: blocking wait-for-message and unread drain loop.
  - `src/broker/cancel.rs`: active waiter cancellation handling.
  - `src/broker/hub.rs`: existing in-process `WakeupHub` (unchanged location).
  - `src/broker/tests/`: focused broker unit tests split by concern (`mod.rs` plus feature test modules).
- `src/storage/sqlite.rs` is split into a nested directory module preserving all public re-exports (`SqliteStore`, etc.) in `src/storage/sqlite/mod.rs`:
  - `src/storage/sqlite/mod.rs`: `SqliteStore` struct, open/permissions setup, `BrokerStore` trait wiring, and re-exports.
  - `src/storage/sqlite/migrations.rs`: `schema_migrations` tracking and SQL migration runner.
  - `src/storage/sqlite/sessions.rs`: session registration, lookup, secret verification, listing, and expiry pruning SQL.
  - `src/storage/sqlite/messages.rs`: message insert, atomic FIFO drain, revocation, and count queries.
- All existing imports (`crate::broker::*`, `crate::storage::sqlite::*`) continue to compile without changes in callers or integration tests.

## Transition

- Split `src/broker/mod.rs` into `src/broker/{mod.rs, service.rs, auth.rs, register.rs, send.rs, wait.rs, cancel.rs, tests/}` with `pub use` re-exports in `src/broker/mod.rs` and zero behavioral changes.
- Split `src/storage/sqlite.rs` into `src/storage/sqlite/{mod.rs, migrations.rs, sessions.rs, messages.rs}` with `pub use` re-exports in `src/storage/sqlite/mod.rs` and zero SQL or behavioral changes.
- Verify `cargo test`, `cargo clippy --all-targets -- --deny warnings`, and `nix flake check` pass cleanly.
