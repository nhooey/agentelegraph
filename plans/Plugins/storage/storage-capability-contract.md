---
state: proposed
needs:
  - wire-contract
  - errors-and-supervision
touches:
  - docs/plugin-protocol.md
  - src/storage/protocol.rs
  - src/storage/mod.rs
observed-commit: a92ea30
---

# Storage capability wire contract

## Observed state

`agentelegraph` defines storage operations solely as an in-process Rust trait `BrokerStore` (`src/storage/mod.rs`) implemented by `InMemoryStore` and `SqliteStore`, with no domain-specific JSON-RPC method schemas for external storage engines.

## Desired state

- A plugin advertising `capabilities.storage` in its `initialize` response implements the required v1 `storage/*` operations mirroring `BrokerStore` and `/healthz` directly:
  - `storage/health_metrics`: takes `now_ms` and `ttl_seconds` and returns `{ active_sessions, pending_messages }`.
  - `storage/register`: takes `RegisterInput` fields (`session_id`, `vendor`, `workspace`, `description`, `supports_claude_channel`, `caller_already_bound`, `provided_secret`, `generated_secret`, `now_ms`) and returns `{ session, session_secret, created }`.
  - `storage/verify_session_secret`: takes `session_id` and `session_secret` and returns `{ valid }`.
  - `storage/get_session`: takes `session_id` and returns `{ session }` (`SessionRecord` or `null`).
  - `storage/list_sessions`: takes `now_ms` and `ttl_seconds` and returns `{ sessions }` ordered ascending by `session_id` with exact `unread_count`.
  - `storage/send_message`: takes `SendMessageInput` (`from_session`, `to_session`, `thread_id`, `body`, `metadata`, `now_ms`) and returns `{ message }` with a positive monotonic `id`.
  - `storage/drain_unread`: takes `session_id` and `now_ms`, atomically transitions all `pending` messages for `session_id` to `delivered`, updates `last_seen_at`, and returns `{ messages }` in ascending `id` order.
  - `storage/prune_expired`: takes `now_ms` and `ttl_seconds` and returns `{ removed }`.
- Optional capability-gated v1 storage operations allow forward evolution without breaking `protocol_version`:
  - `storage/revoke_message`: advertised via `capabilities.storage.revoke_message: true`, taking `message_id`, `from_session`, and `now_ms` to cancel an undelivered `pending` message and returning `{ revoked }`.
- `src/storage/protocol.rs` defines strongly typed `serde` request and response DTOs for every `storage/*` method with golden `serde_json` round-trip tests matching `docs/plugin-protocol.md`.

## Transition

- Extend `docs/plugin-protocol.md` with the complete `storage/*` capability specification, capability flags, and full JSON request/response schemas.
- Create `src/storage/protocol.rs` with typed `serde` DTOs for `storage/health_metrics`, `storage/register`, `storage/verify_session_secret`, `storage/get_session`, `storage/list_sessions`, `storage/send_message`, `storage/drain_unread`, `storage/prune_expired`, and `storage/revoke_message`, and export `pub mod protocol;` from `src/storage/mod.rs`.
- Add golden `serde_json` round-trip tests covering every storage request, response, and domain error payload.
