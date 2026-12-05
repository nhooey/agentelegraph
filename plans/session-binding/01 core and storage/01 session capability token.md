---
state: implemented
touches: [src/core/, src/storage/, migrations/]
observed-commit: faee68a
---

# Session capability token

## Observed state

`sessions` in `migrations/0001_initial.sql` stores no per-session capability secret, `src/core/model.rs` has no authorization error variants, and `SqliteStore::open` creates the database directory and file with the process default umask.

## Desired state

- `src/core/model.rs` defines a typed `SessionSecret` value and `DomainError::UnauthorizedSession` / `DomainError::SessionNotBound` variants with no `unwrap`, `expect`, or `panic`.
- A versioned SQLite migration (`migrations/0002_session_secrets.sql`) adds a nullable `session_secret` column to `sessions` idempotently so existing databases upgrade cleanly on startup.
- Registering a new session generates and persists a random capability secret; refreshing an existing session requires matching the stored secret when one is present.
- On Unix, `SqliteStore::open` sets parent directory permissions to owner-only (`0o700`, `u=rwx,go=`) when created and restricts the SQLite database file (and `-wal`/`-shm` sidecars when present) to owner read/write (`0o600`, `u=rw,go=`).

## Transition

- Add `SessionSecret` and typed authorization error variants to `src/core/model.rs` and update `BrokerState` in `src/core/state.rs`.
- Add `migrations/0002_session_secrets.sql` and update `SqliteStore::migrate` to track and apply migrations sequentially by version number.
- Enforce `0o700` / `0o600` Unix permissions in `SqliteStore::open` (`#[cfg(unix)]`).
- Add unit and storage tests covering secret generation, mismatch rejection, migration idempotency, and Unix file modes.
