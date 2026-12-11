---
state: implemented
needs:
  - single-shot-prompt-and-resume-cancel
touches:
  - src/core/model/session.rs
  - src/core/state.rs
  - src/broker/cancel.rs
  - src/broker/register.rs
  - src/server/http.rs
  - src/server/mcp.rs
  - src/storage/mod.rs
  - src/storage/memory.rs
  - src/storage/sqlite/sessions.rs
  - src/protocol/http.rs
  - src/client/mod.rs
  - src/launch/pty/io.rs
observed-commit: 48307bb
---

# Clean-exit session deregister and reclaim

## Observed state

Relaunching a worker under the same `session_id` shortly after a clean `/exit` fails with `UnauthorizedSession` (`session_secret did not match`) until `sessions.ttl_seconds` (default `3600` seconds) elapses:

- `decide_registration` in `src/core/model/session.rs` allows an unbound caller without the prior `session_secret` to reclaim an existing `session_id` only when `is_session_reclaimable` returns `true` (`RecipientStatus::classify(...) == RecipientStatus::Stale`, requiring `now - last_seen_at > ttl_seconds`).
- When an MCP client closes cleanly via `DELETE /mcp`, `cancel_waiters_on_mcp_delete` (`src/server/http.rs`) cancels in-flight `wait_for_message` tokens and `BrokerMcpSessionStore::delete` deletes the `mcp_sessions` row, but the corresponding row in `sessions` retains its `session_secret` and fresh `last_seen_at`.
- When `agentelegraph launch agy` detects `agy`'s exit banner and calls `POST /waiters/cancel` (`src/server/http.rs` -> `BrokerService::cancel_waiter` in `src/broker/cancel.rs`), only the parked `WakeupHub` waiter is cancelled; the `sessions` row remains live and unreclaimable in SQLite (`src/storage/sqlite/sessions.rs`).

## Desired state

- Clean exit transitions a session into a cleanly exited / reclaimable state immediately while preserving unread messages and blocking live-duplicate hijacking:
  - `DELETE /mcp` resolves the `bound_session_id` associated with the terminating `Mcp-Session-Id` before deleting `mcp_sessions`, cancels its active waiter and channel peer, and marks the session cleanly exited (or expires its reclaim gate) when no other active listener remains for that `session_id`.
  - Scoped exit cancellation (`POST /waiters/cancel` with an explicit `session_id` and clean-exit signal, or an explicit deregister/expire path invoked by `cancel_agy_session_waiters` in `src/launch/pty/io.rs`) cancels the session's parked waiter and marks the session cleanly exited so an immediate relaunch under the same `session_id` can reclaim it with a newly rotated `session_secret`.
- `decide_registration` (`src/core/model/session.rs`) and both `InMemoryStore` (`src/core/state.rs` / `src/storage/memory.rs`) and `SqliteStore` (`src/storage/sqlite/sessions.rs`) enforce the exact authorization invariant:
  - A live session with an active `wait_for_message` listener, live Claude channel subscriber, or un-exited recent heartbeat still rejects an unbound caller with a missing or mismatched `session_secret` (`DomainError::UnauthorizedSession`).
  - A cleanly exited session with `has_active_listener == false` is immediately reclaimable by a fresh `register` call, rotating `session_secret` (invalidating the prior secret) and updating `registered_at`, `last_seen_at`, `vendor`, `workspace`, and `mode` cleanly without losing pending messages already queued for that `session_id`.
- `list_sessions` and `GET /sessions` remain accurate after clean exit (cleanly exited sessions do not linger as active live peers while keeping pending messages deliverable on reclaim).

## Transition

- Choose and implement the minimal clean-exit representation in `src/core/model/session.rs`, `src/core/state.rs`, `src/storage/mod.rs`, `src/storage/memory.rs`, and `src/storage/sqlite/sessions.rs` (either expiring `last_seen_at` below the reclaim cutoff on clean exit or tracking an explicit `exited_at_ms` / reclaimable state while preserving queued `messages` rows).
- Update `DELETE /mcp` handling in `src/server/http.rs` (`BrokerMcpSessionStore::delete` / `cancel_waiters_on_mcp_delete`) to look up the terminating `Mcp-Session-Id`'s `bound_session_id`, unregister any channel peer, cancel its waiter, and mark the session cleanly exited when no other active listener exists.
- Extend the scoped exit-cancel path (`POST /waiters/cancel` in `src/protocol/http.rs`, `src/server/http.rs`, `src/client/mod.rs`, and `cancel_agy_session_waiters_with_state_dir` in `src/launch/pty/io.rs`) so clean PTY `/exit` marks the resolved session cleanly exited (without affecting `CancelTarget::All` or sibling sessions).
- Add unit and integration tests in `src/core/state.rs`, `src/storage/sqlite/tests.rs`, `src/broker/tests/`, and `tests/` verifying:
  - Immediate relaunch under the same `session_id` after `DELETE /mcp` or PTY `/exit` succeeds with a rotated `session_secret`.
  - Unread messages queued before or during relaunch remain intact and deliverable to the reclaimed session.
  - A second live process attempting to hijack an active listening or un-exited session without the matching `session_secret` is still rejected with `UnauthorizedSession`.
- Run `cargo test` and `cargo clippy --all-targets --all-features -- -D warnings`.
