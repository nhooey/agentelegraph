---
state: implemented
needs:
  - migration-0017-outbox-and-envelope-parity
  - authenticated-ingest-and-anti-spoofing-endpoint
  - supervised-outbox-forwarder-and-relay-mode
---

# Outbox storage and ingest

Persist outbound federated envelopes atomically alongside local messages in migration `0017`, expose per-peer authenticated idempotent ingest and relay-pull HTTP endpoints with strict anti-spoofing checks, and drive delivery across direct peers and always-on relays via a supervised per-peer forwarder.

## Desired state

- SQLite migration `0017` and `InMemoryStore` support `DeliveryState::QueuedForPeer`, `origin_node` / `origin_message_id` / `envelope_id` correlation with `UNIQUE(origin_node, envelope_id)` deduplication, and the transactional `federation_outbox` queue with full `store_differential` parity.
- `POST /federation/ingest` (and `POST /federation/pull` for relay wakeup drains) authenticate each peer node in constant time, block forged `origin_node`, `_broker`, and `agentelegraph.*` payloads, enforce destination `policy.grants`, deduplicate idempotently, and fire local wakeups via `notify_local_arrival`.
- A supervised per-peer forwarder (`JoinSet` + `CancellationToken` + `tokio::sync::Notify`) flushes queued envelopes with bounded concurrency and exponential backoff, stops retrying permanent `403`/`404` rejections, and supports `federation.mode: relay` custody across disjoint laptop sleep windows.

### Check

- `src/storage/contract_tests.rs` and `tests/integration/store_differential/` verify `SqliteStore` versus `InMemoryStore` parity across restarts for all federation outbox and ingest transitions.
- Multi-broker in-process HTTP integration tests verify direct handoff, partition buffering, `laptop-1 → relay → laptop-2` disjoint sleep handoff, duplicate-replay idempotency, anti-spoofing rejection (`401`/`403`), and clean shutdown cancellation.

## Scope boundaries

### Non-Goals

- Human-facing `caller_awareness`, alert wording, and remote `revoke` / reverse `ack` semantics (owned by `04 Partition semantics and UX`).
- Multi-container Linux `systemd-nspawn` kernel fault injection (owned by `05 Multi-node nspawn testing`).

## Leaf split

- `01 Migration 0017 outbox and envelope parity.md`: SQLite migration `0017`, `DeliveryStatus::QueuedForPeer`, `BrokerState` / `InMemoryStore` / `SqliteStore` outbox & ingest primitives, and `store_differential` parity.
- `02 Authenticated ingest and anti-spoofing endpoint.md`: per-peer HTTP auth middleware, `POST /federation/ingest` and `POST /federation/pull` handlers, anti-spoofing validation, destination policy, and `notify_local_arrival` dispatch.
- `03 Supervised outbox forwarder and relay mode.md`: supervised per-peer retry worker with bounded concurrency, relay-mode store-and-forward custody, and startup/reconnect relay pull drain.
