---
state: implemented
needs:
  - in-broker-send-handoff-and-min-age-default
touches:
  - migrations/0016_unread_surfaced_tracking.sql
  - src/core/model/message.rs
  - src/core/query/envelope.rs
  - src/core/state.rs
  - src/core/state/query.rs
  - src/core/display/awareness.rs
  - src/core/display/tests.rs
  - src/storage/mod.rs
  - src/storage/sqlite/migrations.rs
  - src/storage/sqlite/messages.rs
  - src/storage/sqlite/query/awareness.rs
  - src/storage/sqlite/query_tests.rs
  - src/storage/contract_tests.rs
  - src/broker/query.rs
  - src/broker/alerts.rs
  - src/broker/tests/query.rs
  - docs/cli-and-mcp.md
observed-commit: 45ec482
---

# Closed-loop unread resolution tracking

## Observed state

Once an `⏳ Unread outbound` footer or `⏳ ❯` unread-timeout alert is printed to the sender's terminal, subsequent delivery (`delivered`) or cancellation (`revoked`) disappears silently from `caller_awareness`, leaving the displayed unread warning unresolved in the user's scrollback.

## Desired state

- SQLite migration `0016_unread_surfaced_tracking.sql` adds nullable `unread_surfaced_at INTEGER` and `unread_resolved_notified_at INTEGER` columns on `messages` plus a covering partial index for pending resolutions `(from_session, id) WHERE unread_surfaced_at IS NOT NULL AND unread_resolved_notified_at IS NULL AND status IN ('delivered', 'revoked')`, mirrored identically on `MessageRecord` and `BrokerState` (`InMemoryStore`).
- A message's `unread_surfaced_at` is set **strictly** when it is actually rendered to the sender as unread—either when `build_caller_awareness_footer` includes it in a displayed `⏳ Unread outbound` footer or when `process_due_unread_alerts` enqueues an `⏳ ❯` unread-timeout alert—and remains `NULL` for normal deliveries that were never surfaced as unread.
- `CallerAwareness` (`src/core/query/envelope.rs`) includes an optional `resolved_outbound: Vec<ResolvedOutboundSummary>` (omitted when empty) listing surfaced messages from the caller that have since reached `delivered` (with elapsed wait duration `delivered_at - created_at`) or `revoked`, atomically stamping `unread_resolved_notified_at = now` once surfaced so each resolution is emitted exactly once.
- `src/core/display/awareness.rs` renders `resolved_outbound` cleanly in the compact footer (for example `✅ Read: #3023 → github-config: <thread> (after 1m 42s)` or `↩️ Revoked: #3023 → github-config`) alongside any remaining outbound/inbound awareness segments and omits it completely when empty.

### Check

- `EXPLAIN QUERY PLAN` test in `src/storage/sqlite/query_tests.rs` verifies the resolution lookup uses the partial index from migration `0016`.
- `store_differential` proptest in `src/storage/contract_tests.rs` verifies identical `resolved_outbound`, `unread_surfaced_at`, and `unread_resolved_notified_at` behavior across `SqliteStore` and `InMemoryStore`.
- Broker and display tests verify: (a) silently delivered messages never emit `✅ Read`, (b) a message shown in `⏳ Unread outbound` or an `⏳ ❯` alert emits `✅ Read` (with accurate elapsed duration) or `↩️ Revoked` exactly once on the sender's next broker command (including across broker restart), and (c) subsequent commands emit zero duplicate resolution lines.

## Transition

1. Add `migrations/0016_unread_surfaced_tracking.sql`, register it in `src/storage/sqlite/migrations.rs`, and add `unread_surfaced_at` / `unread_resolved_notified_at` fields to `MessageRecord`, `SqliteStore`, and `BrokerState`.
2. Add `ResolvedOutboundSummary` and `resolved_outbound` to `CallerAwareness` (`src/core/query/envelope.rs`) plus `BrokerStore::mark_outbound_unread_surfaced` and atomic resolution claiming in `caller_awareness` (keeping `CommandEnvelope::with_awareness` non-empty when `resolved_outbound` is populated).
3. Wire surfacing marks in `BrokerService::attach_awareness_footer` (only for items actually rendered by `build_caller_awareness_footer`) and in `claim_and_enqueue_due_alerts` (for enqueued `UnreadTimeout` alerts), then render `resolved_outbound` in `src/core/display/awareness.rs`.
4. Add SQLite index, `store_differential`, broker restart, and display IR snapshot/unit tests, and document `resolved_outbound` in `docs/cli-and-mcp.md`.
