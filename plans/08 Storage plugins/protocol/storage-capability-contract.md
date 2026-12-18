---
state: proposed
needs:
  - 06 Plugin runtime and config/goal
  - 04 Uniform query and outbound status/goal
  - 05 Unread timeout alerts/goal
touches:
  - docs/plugin-protocol.md
  - src/storage/protocol.rs
  - src/storage/mod.rs
observed-commit: 9c9f6b6
---

# Storage capability wire contract

## Observed state

`agentelegraph` defines storage operations solely as an in-process Rust trait `BrokerStore` (`src/storage/mod.rs`) implemented by `InMemoryStore` and `SqliteStore` (`src/storage/sqlite/`), including `mark_session_exited`, `drain_matching_reply`, `revoke_message`, and `mcp_sessions` persistence (`load_mcp_session`, `save_mcp_session`, `bind_mcp_session`, `delete_mcp_session`), with no domain-specific JSON-RPC method schemas for external storage engines.

## Desired state

- A plugin advertising `capabilities.storage` in its `initialize` response implements the v1 `storage/*` operations mirroring the final `BrokerStore` surface (incorporating [Uniform query and outbound status](../../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md), [Unread timeout alerts](../../05%20Unread%20timeout%20alerts/_0-overview.md), and any landed operations from [Peer conversation ID and transcript metadata](../../10%20Peer%20conversation%20ID%20and%20transcript%20metadata/_0-overview.md) and [Multi-bot reliability and observability](../../12%20Multi-bot%20reliability%20and%20observability/_0-overview.md)) and `/healthz` directly:
  - `storage/health_metrics`: takes `now_ms` and `ttl_seconds` and returns `{ active_sessions, pending_messages }`.
  - `storage/register`: takes `RegisterInput` fields (`session_id`, `vendor`, `workspace`, `description`, `mode`, `supports_claude_channel`, `caller_already_bound`, `provided_secret`, `generated_secret`, `now_ms`, plus any optional `conversation_id` / `metadata` / permanent-identity flags) and returns `{ session, session_secret, created }`.
  - `storage/mark_session_exited`: takes `session_id` and `exited_at_ms` and returns `{ updated }`.
  - `storage/verify_session_secret`: takes `session_id` and `session_secret` and returns `{ valid }`.
  - `storage/get_session`: takes `session_id` and returns `{ session }` (`SessionRecord` or `null`).
  - `storage/query`: takes the typed `Query`, `now_ms`, and `default_ttl_seconds` and returns `{ result }` (`StorageQueryResult`) with strictly read-only, non-destructive peek semantics.
  - `storage/caller_awareness`: takes `session_id`, `now_ms`, `min_age_seconds`, and `max_items` and returns `{ pending_outbound, pending_outbound_total, pending_inbound_count }`.
  - `storage/send_message`: takes `SendMessageInput` (`from_session`, `to_session`, `thread_id`, `body`, `metadata`, `unread_alert_at_ms`, `now_ms`, plus any landed Plan `12` idempotency and ack-lease fields) and returns `{ message }` with a positive monotonic `id`.
  - `storage/drain_unread`: takes `session_id` and `now_ms`, atomically transitions all `pending` messages for `session_id` to `delivered`, updates `last_seen_at`, and returns `{ messages }` in ascending `id` order.
  - `storage/drain_matching_reply`: takes `to_session`, `from_session`, optional `thread_id`, `since_ms`, and `now_ms`, atomically transitions the earliest matching pending reply to `delivered`, and returns `{ message }` (`MessageRecord` or `null`).
  - `storage/revoke_message`: takes `from_session`, `message_id`, and `now_ms` to cancel an undelivered `pending` message and returns `{ message }`.
  - `storage/claim_due_unread_alerts`: takes `now_ms` and `limit`, atomically claims eligible due pending alerts by recording `unread_alert_sent_at_ms`, and returns `{ messages }`.
  - `storage/prune_expired`: takes `now_ms` and `ttl_seconds` and returns `{ removed }`.
  - `storage/load_mcp_session`, `storage/save_mcp_session`, `storage/bind_mcp_session`, and `storage/delete_mcp_session`: persist and restore `StoredMcpSession` records (`mcp_session_id`, `initialize_params_json`, `bound_session_id`, `updated_at_ms`) transparently across broker restarts.
  - Any landed Plan `12` `BrokerStore` methods (`storage/list_messages`, `storage/ack_message`, `storage/get_message`, `storage/sweep_expired_ack_leases`, `storage/activity_snapshot`) follow the exact same request/response DTO convention.
- Optional capability flags in `capabilities.storage` allow forward evolution without breaking `protocol_version`.
- `src/storage/protocol.rs` defines strongly typed `serde` request and response DTOs for every `storage/*` method with golden `serde_json` round-trip tests matching `docs/plugin-protocol.md`.

## Transition

- Extend `docs/plugin-protocol.md` with the complete v1 `storage/*` capability specification, capability flags, and full JSON request/response schemas covering `query`, `caller_awareness`, `claim_due_unread_alerts`, `revoke_message`, and `mcp_sessions`.
- Create `src/storage/protocol.rs` with typed `serde` DTOs for every `storage/*` method and export `pub mod protocol;` from `src/storage/mod.rs`.
- Add golden `serde_json` round-trip tests covering every storage request, response, and domain error payload.
