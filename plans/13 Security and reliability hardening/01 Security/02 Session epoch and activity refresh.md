---
state: implemented
needs:
  - http-middleware-and-cancel-auth
  - atomic-batch-and-wal-hardening
touches:
  - migrations/0015_session_epoch.sql
  - src/storage/sqlite/migrations.rs
  - src/storage/sqlite/sessions.rs
  - src/storage/sqlite/mcp_sessions.rs
  - src/storage/sqlite/messages.rs
  - src/storage/mod.rs
  - src/core/model/session.rs
  - src/core/state.rs
  - src/broker/auth.rs
  - src/broker/register.rs
  - src/broker/wait.rs
  - src/server/mcp.rs
  - tests/integration/e2e_broker/sessions.rs
observed-commit: d0c971c
---

# Session ownership epochs, activity refresh, and static recovery auth

## Observed state

`BrokerMcpHandler.bound_session` (`src/server/mcp.rs`) and the SQLite `mcp_sessions` table (`src/storage/sqlite/mcp_sessions.rs`) store only `Option<SessionId>` without an ownership generation, allowing a stale or superseded connection to read, drain, send as, or extract the rotated `session_secret` of a reclaimed or taken-over session (`src/broker/auth.rs`, `src/broker/register.rs`).
Additionally, `send_message`, `ack_message`, and `revoke_message` never refresh `last_seen_at_ms` so active `send-only`/`on-demand`/Claude-channel sessions expire `Stale`, and `WaitAuthPlan::AuthenticateOrRecover` (`src/broker/wait.rs`) passes hardcoded `session_secret: None`, breaking DB-reset recovery for static identities.

## Desired state

- Migration `0015_session_epoch.sql` adds a monotonic `session_epoch` (`INTEGER NOT NULL DEFAULT 1`) to `sessions` and `mcp_sessions`, and `BrokerState` mirrors identical epoch semantics in memory.
- `session_epoch` increments on fresh session creation, dynamic reclamation, and static-identity takeover (while keeping dormant static-identity seeding from `wake_command` coherent with the identity's first real registration), and reclaim/takeover atomically deletes superseded `mcp_sessions` rows for that `session_id`.
- `BrokerMcpHandler.bound_session` stores `(SessionId, u64)`, and `resolve_authorized_session` plus `register` verify that the bound connection's epoch matches the active session row, failing closed with `UnauthorizedSession` whenever superseded.
- Authenticated `send_message`, `ack_message`, and `revoke_message` advance `last_seen_at_ms = MAX(last_seen_at_ms, now)` and clear `exited_at_ms` for the acting session in both `InMemoryStore` and `SqliteStore`.
- `WaitAuthPlan::AuthenticateOrRecover` forwards `params.session_secret` into recovery `register`, allowing static identities configured in `sessions.identities` to recover seamlessly after a database reset.

### Check

- Integration tests in `tests/integration/e2e_broker/sessions.rs` confirm a prior `Mcp-Session-Id` bound before dynamic expiration/reclamation or static-identity takeover cannot call `wait`, `send`, `query`, or `register` to steal messages or secrets, and that superseded `mcp_sessions` rows are deleted.
- Storage contract and broker tests verify `send`, `ack`, and `revoke` refresh `last_seen_at_ms` past `ttl_seconds` and clear `exited_at_ms`, and that static-identity `wait` recovers cleanly after DB reset when `session_secret` is supplied.
- SQLite migration tests confirm clean upgrade from `0014` to `0015` across out-of-order migration checks.

## Transition

1. Add `migrations/0015_session_epoch.sql` and register it in `src/storage/sqlite/migrations.rs`, extending `SessionRecord`, `BrokerState` (`src/core/state.rs`), `SqliteStore` (`sessions.rs`, `mcp_sessions.rs`), and `BrokerStore` (`src/storage/mod.rs`) with `session_epoch` and superseded-binding cleanup.
2. Update `BrokerMcpHandler.bound_session` (`src/server/mcp.rs`), `src/broker/auth.rs`, and `src/broker/register.rs` to bind `(SessionId, session_epoch)` and reject mismatched epochs across both tool calls and re-registration.
3. Update `send_message`, `ack_message`, and `revoke_message` in `src/core/state.rs` and `src/storage/sqlite/messages.rs` to advance `last_seen_at_ms` and clear `exited_at_ms`, and forward `params.session_secret` in `src/broker/wait.rs`.
4. Add takeover/reclaim exploit, activity-refresh, static-recovery, and `0015` migration tests.
