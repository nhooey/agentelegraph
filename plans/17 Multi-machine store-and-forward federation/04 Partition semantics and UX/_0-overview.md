---
state: proposed
needs:
  - partition-aware-query-awareness-and-alerts
  - remote-revoke-tombstones-and-reverse-ack-sync
---

# Partition semantics and UX

Make network partitions, relay buffering, revocations, and cross-node acknowledgments completely transparent and honest across every MCP/HTTP/CLI read surface, awareness footer, timeout sweeper, and reverse outbox flow.

## Desired state

- `query` (`messages`, `threads`, `summary`), `caller_awareness`, display IR, and unread/ack timeout alerts distinguish `queued_for_peer` cleanly from `pending`, `delivered`, and `revoked`, never faking local liveness for remote sessions and never starting `ack_deadline_at_ms` before confirmed remote delivery.
- `revoke` guarantees atomic local cancellation while a message is `queued_for_peer` and enqueues a best-effort remote `revoke` tombstone once handed off (reconciling cleanly if the remote recipient already drained the message).
- Destination `drain_unread` / `ack_message` operations enqueue reverse `delivery_receipt` and `ack` envelopes (`accepted`/`started`/`finished`/`failed`) back to the origin node so origin `caller_awareness`, `get_message`, `query`, and `ack_timeout` stay accurate across partitions, and cross-node `wait_reply_seconds` completes naturally on reply ingest.

### Check

- Broker, query, display-IR, and multi-broker integration tests verify `queued_for_peer` visibility in JSON and Markdown cards/footers, partition-aware unread alerts, deferred `ack_deadline_at_ms`, guaranteed local `revoke`, best-effort remote `revoke` (both pre-drain success and post-drain race reconciliation), reverse `ack` sync across partitions, and cross-node `wait_reply_seconds`.

## Scope boundaries

### Non-Goals

- Cross-node `to_filter` presence gossip or remote session liveness probing (Phase 2 Non-Goal).
- Single-broker Plan 16 closed-loop `✅ Read` resolution migration `0016` (owned by [16 Unread awareness resolution and plugin hygiene](../../16%20Unread%20awareness%20resolution%20and%20plugin%20hygiene/_0-overview.md)).

## Leaf split

- `01 Partition-aware query awareness and alerts.md`: surface `queued_for_peer` across `query`, `caller_awareness`, display IR, and partition-aware unread/ack-timeout alert sweepers.
- `02 Remote revoke tombstones and reverse ack sync.md`: implement guaranteed local versus best-effort remote `revoke` tombstones, reverse `delivery_receipt` and `ack` outbox sync, and cross-node `wait_reply_seconds` tests.
