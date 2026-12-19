---
state: implemented
needs:
  - indexed-query-and-awareness-store
touches:
  - src/broker/
  - src/channels/mod.rs
  - src/server/mcp.rs
  - src/cli/daemon/push_bridge.rs
  - src/hooks/antigravity/
  - src/launch/pty/tests.rs
  - tests/integration/e2e_broker/delivery.rs
  - tests/integration/launch_cli.rs
  - tests/integration/push_channels.rs
---

# Uniform broker query execution and piggybacked awareness

## Observed state

`BrokerService` in `src/broker/` exposes `register`, `list_sessions`, `send_message`, `revoke_message`, and `wait_for_message` (plus Plan `12`'s `ack_message`, `list_messages`, and `activity`) returning distinct response structs without a shared envelope.
`BrokerService::health_metrics` scans all active sessions via `list_sessions`, `list_sessions` filters only `PeerSummary` rows, and no command attaches the caller's pending outbound messages or pending inbound count to its response.

## Desired state

- `BrokerService::query(&self, query: Query, caller_session: Option<&SessionId>) -> Result<CommandEnvelope<QueryResponse>, BrokerError>` is the single broker read entry point:
  - Executes `store.query(...)` without mutating any message state or triggering `WakeupHub` / `PushChannelRegistry`.
  - Joins live in-process liveness (`has_active_listener` from `WakeupHub` + `PushChannelRegistry`) to classify `RecipientStatus` (`listening`, `idle`, `stale`) on every session row and on message `sender_status` / `recipient_status` facets before applying status filters and final `limit`.
  - Computes `threads` and `summary` aggregations consistently over the post-join rows (including Plan `12`'s waiting/ack-expiry projections when present).
- `BrokerService::send` resolves `SendTarget::Filtered` through the exact same `SessionSelector` + live-liveness pipeline and enforces atomic `min_recipients` / `max_recipients` / `dry_run` count guards (and Plan `12` policy rules) before enqueuing any message.
- Every authenticated or connection-bound broker command (`register`, `query`, `send`, `revoke`, `wait`, plus `ack`) returns `CommandEnvelope<T>` populated by a shared `BrokerService::compute_caller_awareness(&self, caller: &SessionId, now: TimestampMs)` helper:
  - Fetches `RawCallerAwareness` via `store.caller_awareness(...)` using configured `outbound_unread_min_age_seconds` and `outbound_unread_max_items`.
  - Enriches each `PendingOutboundSummary` with the recipient's live `RecipientStatus` and optional `unread_alert_in_seconds` when an unread-timeout deadline from [Unread timeout alerts](../../05%20Unread%20timeout%20alerts/_0-overview.md) is set.
  - Appends the compact awareness footer to `rendered` via `append_awareness_footer` when `display.outbound_unread_footer` or `display.inbound_unread_footer` is enabled and awareness is non-empty, omitting `caller_awareness` cleanly when empty.
- Piggybacked awareness acts as the synchronous pre-timeout feedback layer on every active command while [Unread timeout alerts](../../05%20Unread%20timeout%20alerts/_0-overview.md) handles asynchronous wakeup alerts when the sender is idle.

## Transition

- Replace `BrokerService::list_sessions` with `BrokerService::query` and unify `BrokerService::send` targeting onto the shared `SessionSelector` evaluator in `src/broker/`.
- Add `BrokerService::compute_caller_awareness` and wrap `register`, `query`, `send`, `revoke`, `wait`, and `ack` responses in `CommandEnvelope<T>` with automatic footer attachment.
- Update `BrokerService::health_metrics` to use an aggregated `QueryView::Summary` (or lightweight count query) instead of materializing full session lists.
- Add broker integration tests in `src/broker/tests/` verifying piggybacked outbound-unread items (with live `listening`/`idle`/`stale` classification and age), mid-turn `pending_inbound_count` visibility, zero footer noise when empty, non-destructive `query` peeks, and `send` count guards.
