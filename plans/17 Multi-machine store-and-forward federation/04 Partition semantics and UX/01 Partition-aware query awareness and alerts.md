---
state: implemented
needs:
  - migration-0017-outbox-and-envelope-parity
  - host-scoped-routing-and-destination-policy
touches:
  - src/core/query/mod.rs
  - src/core/query/envelope.rs
  - src/core/state/query.rs
  - src/core/alerts.rs
  - src/core/display/awareness.rs
  - src/core/display/alert.rs
  - src/core/display/card.rs
  - src/storage/sqlite/query/awareness.rs
  - src/storage/sqlite/query/messages.rs
  - src/storage/sqlite/query/threads.rs
  - src/storage/sqlite/query/summary.rs
  - src/broker/query.rs
  - src/broker/alerts.rs
observed-commit: 25a09db
---

# Partition-aware query awareness and alerts

## Observed state

`caller_awareness` (`src/core/state/query.rs`, `src/storage/sqlite/query/awareness.rs`), `QueryView::Messages`/`Threads`/`Summary`, and `claim_due_unread_alerts` (`src/core/alerts.rs`, `src/storage/sqlite/messages.rs`) match only `delivery_state = 'pending'` and classify every unknown `to_session` as `RecipientStatus::Stale`, which would hide `queued_for_peer` messages during partitions or misreport remote peers as locally stale.

## Desired state

- `QueryView::Messages`, `QueryView::Threads` (including `queued_for_peer` counts or state buckets), and `QueryView::Summary` (`counts_by_state`) handle `DeliveryState::QueuedForPeer` identically in `BrokerState` and `SqliteStore`, omitting misleading local `recipient_status` (`None` on remote `session@node` rows rather than false local `stale`).
- `caller_awareness` includes both `queued_for_peer` and `pending` outbound messages with an explicit `delivery_state` / `queued_for_peer` label in `PendingOutboundSummary` and `CallerAwarenessFooter` (rendering for example `#42 → agnes@laptop-2 (queued_for_peer, 2m ago)` instead of `(stale, 2m ago)`).
- Unread-timeout alerts (`notify_if_unread_after_seconds`) claim both `pending` and `queued_for_peer` outbound messages past `unread_alert_at` once, rendering an honest partition-aware body (`still queued_for_peer; peer <node> unreachable or buffered` versus `still pending`) and stopping automatically once reverse delivery confirmation transitions the origin record to `delivered`.
- `ack_deadline_at_ms` remains `None` while a federated message is `queued_for_peer` or `pending` and starts only when confirmed `delivered` to the remote recipient, preventing overnight laptop sleeps from falsely expiring `require_ack` leases.
- `send` confirmation cards for remote targets render `queued_for_peer` cleanly without printing misleading local `"peer is stale"` warnings.

### Check

- Display IR, `src/core/query/tests.rs`, `src/storage/sqlite/query_tests.rs`, and `src/broker/tests/alerts.rs` verify `queued_for_peer` across `query`, `caller_awareness`, rendered footers/cards, partition-aware unread alerts, and deferred `ack_deadline_at_ms`.
- `store_differential` proptest confirms exact `SqliteStore` versus `InMemoryStore` query and awareness parity with mixed local and `queued_for_peer` messages.
- `cargo test` and `cargo clippy --all-targets` pass cleanly.

## Transition

1. Update `PendingOutboundSummary`, `MessageQueryRow`, `BrokerState::query` / `caller_awareness`, and SQLite `sea-query` builders (`awareness.rs`, `messages.rs`, `threads.rs`, `summary.rs`) to project `queued_for_peer` consistently and leave `recipient_status` as `None` for remote `session@node` targets.
2. Update `src/core/display/{awareness,alert,card}.rs` so `queued_for_peer` renders an explicit status label instead of a false local `stale` warning.
3. Update `claim_due_unread_alerts` and `build_unread_timeout_alert_input` (`src/core/alerts.rs`, `src/storage/sqlite/messages.rs`) to claim `queued_for_peer` alongside `pending` with partition-specific wording while ensuring `ack_deadline_at_ms` stays unset until `DeliveryStatus::Delivered`.
