---
state: implemented
needs:
  - bbolt-active-store-and-codec
touches:
  - internal/storage/migrate/
  - cmd/agentelegraph/migrate_sqlite.go
observed-commit: 6209446
---

# One-time SQLite to bbolt migration

## Observed state

Existing Rust `v0.4.0` deployments store broker state in `broker.sqlite3` across migrations `0001`–`0017`.
No importer exists to convert a populated `broker.sqlite3` file into `broker.bbolt`.

## Desired state

- `internal/storage/migrate/` opens a source `broker.sqlite3` database read-only via `modernc.org/sqlite` (`mode=ro&_pragma=busy_timeout(5000)`), validates schema compatibility across migrations `0001`–`0017`, and writes all `sessions`, `session_secrets`, `messages` (including `ack_*`, `unread_*`, `origin_node`, `origin_message_id`, `envelope_id`), `mcp_sessions`, and monotonic `next_message_id` metadata into a `0o600` `broker.bbolt.tmp` file.
- Migration verifies post-write row counts, max `MessageId`, session-secret hashes, and federated `(origin_node, envelope_id)` index parity before `fsync`ing and atomically renaming `broker.bbolt.tmp` to the destination `broker.bbolt` path, leaving the source `broker.sqlite3` untouched.
- `agentelegraph migrate-sqlite [--from <sqlite-path>] [--to <bbolt-path>] [--force]` executes the standalone migration, prints a structured summary of migrated counts, and refuses to overwrite a populated `broker.bbolt` unless `--force` is passed.
- Optional automatic one-shot startup migration runs when `storage.auto_migrate_sqlite` is enabled, `broker.bbolt` is absent, and `broker.sqlite3` exists in the data directory.

### Check

- `go test -race ./internal/storage/migrate/...` converts fixture `broker.sqlite3` databases (covering `0001`–`0017`, active sessions, pending/delivered/revoked messages, `require_ack` leases, `mcp_sessions`, and federated mirrors) into `broker.bbolt` and verifies byte-exact `BrokerStore` query and auth parity after opening the migrated file.
- Interruption test confirms an aborted migration leaves no partial destination `broker.bbolt` and preserves `broker.sqlite3` intact.

## Transition

1. Implement read-only `0001`–`0017` SQLite extraction and atomic `bbolt` target writing with verification in `internal/storage/migrate/sqlite_to_bbolt.go`.
2. Add fixture-based round-trip parity and interruption-safety tests in `internal/storage/migrate/sqlite_to_bbolt_test.go`.
3. Wire `agentelegraph migrate-sqlite` and the guarded startup auto-upgrade helper in `cmd/agentelegraph/migrate_sqlite.go`.
