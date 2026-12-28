---
state: implemented
needs:
  - host-scoped-routing-and-destination-policy
  - authenticated-ingest-and-anti-spoofing-endpoint
touches:
  - src/client/mod.rs
  - src/broker/federation_worker.rs
  - src/broker/service.rs
  - src/broker/mod.rs
  - src/server/http.rs
  - src/cli/daemon/serve.rs
  - tests/integration.rs
  - tests/integration/federation.rs
observed-commit: 25a09db
---

# Supervised outbox forwarder and relay mode

## Observed state

`src/client/mod.rs` implements localhost broker management calls only, and `src/cli/daemon/serve.rs` runs only the unread-alert sweeper with no background federation outbox forwarder, per-peer backoff scheduler, or relay-pull worker.

## Desired state

- A typed `FederationClient` (extending `src/client/` over `reqwest::Client` with bounded `connect_timeout`, `request_timeout_ms`, and `.no_proxy()`) posts `FederationEnvelope` payloads to peer `POST /federation/ingest` and drains relay batches via `POST /federation/pull` with `X-Agentelegraph-Node-Id` and `Authorization: Bearer <secret>`.
- A supervised `FederationForwarder` worker spawns under `serve_with_background_tasks` (`CancellationToken` + `JoinSet` + per-peer `tokio::sync::Notify` wakeups) with bounded per-peer concurrency (`max_concurrent_peers`) and jittered exponential backoff (`initial_backoff_ms` .. `max_backoff_ms`) persisted in SQLite `next_attempt_at_ms`.
- Direct peer forwarding attempts the direct peer URL first and falls back to the peer's configured `via` or `default_relay` when direct delivery fails with connectivity/5xx errors; `200 OK` from the destination transitions the origin's local message from `queued_for_peer` → `pending` and marks the outbox row delivered, `202 Accepted` from a relay marks relay custody while keeping the origin message `queued_for_peer` until destination confirmation, and permanent `400`/`403`/`404` rejections stop retrying immediately (`dead_letter`) and record the failure reason cleanly.
- In `federation.mode: relay`, the daemon forwards buffered `federation_outbox` rows to target peers on exponential backoff while simultaneously serving `POST /federation/pull` so waking peers drain buffered envelopes immediately on daemon startup and reconnect intervals without waiting for relay backoff timers.
- Graceful shutdown cancels all in-flight forwarder HTTP tasks and awaits `JoinSet` completion cleanly before closing SQLite.

### Check

- In-process 3-broker integration tests (`laptop-1`, `relay`, `laptop-2`) verify: direct partition buffering and automatic delivery upon peer restart; disjoint laptop uptime (`laptop-2` down → `laptop-1` sends via `relay` → `laptop-1` stops → `laptop-2` starts and drains via `POST /federation/pull`); permanent `403` policy rejection stops retries without infinite loops; and graceful shutdown exits cleanly with zero leaked tasks.
- `cargo test` and `cargo clippy --all-targets` pass cleanly.

## Transition

1. Add `FederationClient` HTTP methods (`ingest`, `pull`, `ack_pull`) in `src/client/mod.rs` (or `src/client/federation.rs`) mapping network timeouts, `200`/`202`, retryable `5xx`/`429`, and permanent `4xx` outcomes into explicit typed results.
2. Implement pure backoff/route-selection policy and the supervised `FederationForwarder` + relay-pull loop in `src/broker/federation_worker.rs`, waking immediately on `enqueue_federated_send` via `Notify` and honoring `CancellationToken`.
3. Wire `FederationForwarder` startup into `src/cli/daemon/serve.rs` via `serve_with_background_tasks` when `federation.mode != disabled`, and add 2-node and 3-node in-process HTTP integration tests.
