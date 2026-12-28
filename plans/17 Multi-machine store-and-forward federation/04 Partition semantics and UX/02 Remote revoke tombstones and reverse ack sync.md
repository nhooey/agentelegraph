---
state: implemented
needs:
  - supervised-outbox-forwarder-and-relay-mode
  - partition-aware-query-awareness-and-alerts
touches:
  - src/core/model/delivery.rs
  - src/core/state.rs
  - src/storage/mod.rs
  - src/storage/sqlite/messages.rs
  - src/broker/send.rs
  - src/broker/wait.rs
  - src/broker/ack.rs
  - src/protocol/mcp/mod.rs
  - tests/integration.rs
  - tests/integration/federation.rs
observed-commit: 25a09db
---

# Remote revoke tombstones and reverse ack sync

## Observed state

`revoke_message` (`src/broker/send.rs`), `drain_unread` (`src/broker/wait.rs`), and `ack_message` (`src/broker/ack.rs`) mutate only the local store and never cancel `federation_outbox` rows, emit remote `revoke` tombstones, or propagate recipient delivery/acknowledgment updates back to an origin broker.

## Desired state

- Revoking an outbound federated message while it is still `queued_for_peer` locally (before handoff to the destination or relay) atomically marks the local message `revoked` and cancels its `federation_outbox` row inside one SQLite transaction so the message is guaranteed never to leave the origin host.
- Revoking an outbound federated message after handoff (relayed or destination-`pending`) enqueues a durable `revoke` tombstone envelope in `federation_outbox` targeting the destination (and relay when relayed) and returns an honest best-effort status (`remote_revoke_queued: true`) rather than claiming guaranteed remote deletion before confirmation.
- Receiving a `revoke` tombstone on the destination atomically transitions the matching `(origin_node, envelope_id)` message from `pending` → `revoked` (confirming revocation back to the origin) or, if the recipient already drained it, leaves the delivered message intact and replies with `{ revoked: false, state: "delivered", delivered_at }` so the origin reconciles honestly to `delivered`.
- Receiving a `revoke` tombstone on a `relay` cancels any still-queued relay `federation_outbox` row for `(origin_node, envelope_id)` atomically and forwards the tombstone onward if the message was already delivered to the destination.
- When a local recipient drains (`wait` / `drain_unread` / `drain_matching_reply`) or acknowledges (`ack_message` with `accepted`, `started`, `finished`, or `failed` plus optional `note`) an ingested remote message carrying `origin_node` and `envelope_id`, the destination atomically enqueues a reverse `delivery_receipt` or `ack` envelope in its `federation_outbox` back to `origin_node`; the origin applies incoming receipts idempotently and monotonically (validating `validate_ack_transition`, advancing `pending` → `delivered`, starting `ack_deadline_at_ms` for `require_ack`, and updating `ack_state`/`ack_note`).
- Cross-node `send(..., wait_reply_seconds)` registers its scoped reply waiter against `from_session = "<peer>@<remote_node>"` and completes immediately when the remote reply arrives via `POST /federation/ingest`.

### Check

- Multi-broker integration tests prove: guaranteed local `revoke` during a partition prevents delivery after reconnect; remote `revoke` tombstone revokes an unread message on `laptop-2` and cancels a buffered message on `relay`; racing `revoke` against `drain_unread` reconciles honestly to `delivered` without losing data; reverse `delivery_receipt` and `ack` (`accepted` → `started` → `finished` / `failed`) survive partitions and relay hops idempotently; and cross-node `wait_reply_seconds` returns the remote reply end to end.
- `store_differential` covers local `queued_for_peer` revoke cancellation and idempotent reverse receipt/ack application.
- `cargo test` and `cargo clippy --all-targets` pass cleanly.

## Transition

1. Update `revoke_message` across `BrokerState`, `SqliteStore`, and `BrokerService` to handle `QueuedForPeer` (atomic local cancel) versus post-handoff (enqueue best-effort `revoke` tombstone) and surface `remote_revoke_queued` cleanly on `RevokeMessageResponse`.
2. Wire reverse `delivery_receipt` and `ack` outbox enqueueing atomically inside destination `drain_unread`, `drain_matching_reply`, and `ack_message` transactions when `origin_node` is present, and implement idempotent origin-side handlers in `/federation/ingest`.
3. Add multi-broker HTTP integration tests covering every revoke race, reverse ack transition across partitions/relay, and cross-node `wait_reply_seconds`.
