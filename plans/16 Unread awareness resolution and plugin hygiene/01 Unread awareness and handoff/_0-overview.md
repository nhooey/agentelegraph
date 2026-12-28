---
state: implemented
needs:
  - in-broker-send-handoff-and-min-age-default
  - closed-loop-unread-resolution-tracking
---

# Unread awareness and handoff

Make `send` report accurate immediate delivery for active `wait` listeners, quiet `0s ago` terminal footer noise while keeping agent JSON visibility immediate, and close the loop with a one-time resolution line for every unread outbound warning actually shown to the user.

## Desired state

- `send` performs a bounded (`<= 50 ms`) event-driven handoff when a recipient has an active parked `wait` or scoped `reply_waiter` so immediately-consumed messages return `state: "delivered"` and zero `pending_outbound`.
- Unconsumed sends immediately surface `state: "pending"` and `caller_awareness.pending_outbound` in JSON for the agent while `display.outbound_unread_min_age_seconds: 30` keeps the human terminal free of `0s ago` unread footers.
- Messages actually surfaced as unread (footer or `⏳ ❯` alert) record `unread_surfaced_at` (migration `0016`) and emit one-time `resolved_outbound` entries (`✅ Read` with elapsed wait time or `↩️ Revoked`) in `caller_awareness` upon delivery or revocation, with identical behavior in `SqliteStore` and `InMemoryStore`.

### Check

- Unit, broker, MCP, and `store_differential` tests verify bounded handoff, immediate JSON vs. delayed footer rendering, migration `0016` index usage (`EXPLAIN QUERY PLAN`), and one-time resolution semantics across restarts.
- Existing tests updated for the new `display.outbound_unread_min_age_seconds: 30` default pass alongside explicit `min_age_seconds: 0` coverage.

## Scope boundaries

### Non-Goals

- Active LLM-waking push notifications on read receipts (piggybacked zero-turn `caller_awareness` only by default).
- Antigravity `hooks.json` strict validation (owned by `02 Antigravity plugin strict validation`).

## Leaf split

- `01 In-broker send handoff and min-age default.md`: add `WakeupHub` delivery handoff notification (`<= 50 ms`), reflect immediate consumption in `send` response and `caller_awareness`, and raise shipped default `display.outbound_unread_min_age_seconds` to `30`.
- `02 Closed-loop unread resolution tracking.md`: add SQLite migration `0016` and `BrokerState` tracking for `unread_surfaced_at` / `unread_resolved_notified_at`, extend `CallerAwareness` + display IR with `resolved_outbound`, and verify parity under `store_differential`.
