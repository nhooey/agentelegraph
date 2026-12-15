---
state: implemented
touches:
  - src/protocol/mcp.rs
  - src/broker/hub.rs
  - src/broker/send.rs
  - src/broker/tests/send.rs
  - src/storage/mod.rs
  - src/storage/sqlite/messages.rs
  - src/core/model/mod.rs
  - src/core/display/mod.rs
observed-commit: dfa6202
---

# One-call synchronous request and reply on send_message

## Observed state

`SendMessageParams` (`src/protocol/mcp.rs`) has no reply-wait parameter, and `BrokerService::send_single_message` (`src/broker/send.rs`) returns immediately after enqueueing the message and waking the recipient.
Asking a peer a question and waiting for its reply therefore consumes two full agent turns (`send_message` followed by `wait_for_message`), and calling `wait_for_message` on a session that already has a parked background listener cancels the parked listener in `WakeupHub::register_waiter` (`src/broker/hub.rs`).
`BrokerStore` (`src/storage/mod.rs`, `src/storage/sqlite/messages.rs`) provides only `drain_unread(to_session, now)`, which atomically marks every pending message for a recipient delivered rather than selectively claiming a reply matching one peer and thread.

## Desired state

- **Compact `wait_reply_seconds` parameter within the five-tool catalog budget:**
  - `SendMessageParams` (`src/protocol/mcp.rs`) adds optional `wait_reply_seconds: Option<u64>` (carrying seamlessly onto Plan `04`'s consolidated `send` tool) while keeping the five-tool MCP catalog strictly flat Draft 2020-12 (zero `$defs`, `$ref`, `oneOf`, or `anyOf`) and within the serialized byte budget (`<= 3,700 B` pre-`04`, `<= 4,500 B` post-`04`).
  - Supplying `wait_reply_seconds` (`> 0`) together with `dry_run: true` or `to_filter` fails immediately with a typed `DomainError` variant before touching storage; `None` or `Some(0)` preserves immediate fire-and-forget send behavior.
  - Requested reply waits clamp to `sessions.max_wait_seconds` (when non-zero) and a bounded synchronous ceiling (`300` seconds) so a misconfigured call never blocks a foreground tool indefinitely.
- **Non-superseding scoped reply waiter and selective atomic drain:**
  - `WakeupHub` (`src/broker/hub.rs`) supports scoped reply waiters (`register_reply_waiter(sender, expected_peer, expected_thread_id)`) in a separate registry from general `wait_for_message` waiters, so a synchronous request/reply never cancels or disturbs an already-parked background `listen` waiter for the same session.
  - `BrokerStore::drain_matching_reply` (implemented identically in `InMemoryStore` and `SqliteStore` using `idx_messages_target_state_id` on `(to_session, delivery_state, id)` with zero schema migrations) atomically claims and returns the earliest `pending` message addressed to `sender` where `from_session == target`, `created_at_ms >= sent_at_ms`, and (when `sent_thread_id` is `Some`) `thread_id == sent_thread_id`.
  - When a target replies via `send_single_message`, `BrokerService` wakes matching scoped reply waiters before notifying the general `WakeupHub` waiter so synchronous callers receive their correlated reply without racing the background listener or stealing unrelated inbox traffic.
- **Additive wire response and rendering:**
  - `SendMessageResponse` (`src/protocol/mcp.rs`) adds optional `reply: Option<WaitMessageItem>` (`skip_serializing_if = "Option::is_none"`) and `reply_timed_out: bool` (`skip_serializing_if = "std::ops::Not::not"`).
  - When a reply arrives before the deadline, the outbound message remains persisted and `SendMessageResponse` returns both the outbound delivery summary and the claimed reply (rendering send confirmation plus reply card when echoing, or `reply.body` with `rendered` omitted when programmatic rendering is active).
  - When the reply deadline elapses, the outbound message remains queued and `SendMessageResponse` returns `reply: None, reply_timed_out: true`.

## Transition

- Add `wait_reply_seconds: Option<u64>` to `SendMessageParams`, `reply` and `reply_timed_out` to `SendMessageResponse`, and typed validation errors in `src/core/model/mod.rs` and `src/protocol/mcp.rs`, verifying `tool_schemas_are_flat_draft_2020_12_without_defs_or_polymorphic_refs` and `serialized_tool_catalog_stays_within_compact_byte_caps`.
- Implement `BrokerStore::drain_matching_reply` in `src/storage/mod.rs` and `src/storage/sqlite/messages.rs` with `InMemoryStore` / `SqliteStore` parity tests.
- Add non-superseding scoped reply waiters and priority wakeup ordering to `WakeupHub` in `src/broker/hub.rs`.
- Wire the bounded reply-wait loop (cancellable via `CancellationToken` and broker shutdown) into `BrokerService::send_single_message` in `src/broker/send.rs`.
- Add unit and integration tests in `src/broker/tests/send.rs` covering correlated reply delivery, thread filtering, unrelated-message isolation, timeout behavior without rolling back the outbound send, coexistence with a parked background `wait_for_message` listener, and validation rejection on `to_filter` / `dry_run`.
