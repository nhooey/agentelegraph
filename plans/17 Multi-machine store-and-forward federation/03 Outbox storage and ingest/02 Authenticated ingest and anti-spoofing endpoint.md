---
state: implemented
needs:
  - node-identity-and-federation-config-schema
  - migration-0017-outbox-and-envelope-parity
  - local-arrival-fan-out-and-store-boundary-seams
touches:
  - src/protocol/http.rs
  - src/broker/federation.rs
  - src/broker/mod.rs
  - src/broker/service.rs
  - src/server/http.rs
  - tests/integration.rs
  - tests/integration/federation.rs
observed-commit: 25a09db
---

# Authenticated ingest and anti-spoofing endpoint

## Observed state

`src/server/http.rs` mounts `/healthz`, `/query`, `/sessions/register`, `/messages/*`, `/waiters/cancel`, and `/mcp`, with no peer-authenticated `/federation/ingest` or `/federation/pull` routes, no per-node bearer auth middleware, and no anti-spoofing validation for remote envelopes.

## Desired state

- When `federation.mode` is `peer` or `relay`, the Axum router mounts `POST /federation/ingest` (and `POST /federation/pull` in `relay` mode) inside the `http_security_middleware` (`Host`/`Origin` allow-list) and `MAX_HTTP_BODY_BYTES` (512 KiB) layers, protected by per-peer node-auth middleware validating `X-Agentelegraph-Node-Id` plus `Authorization: Bearer <secret>` in constant time (`SessionSecret::constant_time_eq`) against that exact peer's resolved secret; when `federation.mode == disabled`, `/federation/*` routes are not mounted (or fail closed with `404`).
- Anti-spoofing guards reject fail-closed (`401`/`403`) before touching storage whenever: the claimed `X-Agentelegraph-Node-Id` is unknown or its secret does not match; `envelope.origin_node != authenticated_peer_node` on a non-relay peer (or outside `relay_for_nodes` on a `trusted_relay: true` peer); `from_session` equals `_broker` (`BROKER_SYSTEM_SESSION_ID`) or contains `@`; or `metadata` contains reserved `agentelegraph.*` or envelope keys (`validate_user_message_metadata`).
- On valid `message` ingest targeting the local `node.id`, the broker evaluates destination-side `policy.grants` authoritatively on `from_session@origin_node` → `to_session`, performs cold-start dormant seeding when `to_session` is a local permanent identity with `wake_command`, inserts idempotently by `(origin_node, envelope_id)` with `from_session = "<sender>@<origin_node>"`, invokes `notify_local_arrival` (waking parked `wait` listeners, scoped `wait_reply_seconds` waiters, `PushChannelRegistry` subscribers, and `wake_command`), and returns `200 OK` `{ accepted: true, deduplicated, remote_message_id }`.
- On valid ingest targeting a downstream peer while running in `federation.mode: relay`, the broker verifies routing eligibility, stores the envelope durably in `federation_outbox` without inserting into local `messages`, wakes the relay's forwarder, and returns `202 Accepted` `{ relayed: true, deduplicated }`.
- `POST /federation/pull` authenticates the calling peer node, drains up to a bounded batch of queued relay envelopes addressed to that exact `authenticated_peer_node` (never another node's envelopes), and supports explicit ack/cursor confirmation so crash-interrupted pulls redeliver safely without loss.

### Check

- HTTP integration tests assert `401`/`403` fail-closed rejection for missing auth, wrong peer secret, cross-peer secret misuse, forged `origin_node`, forged `_broker` sender, forged `agentelegraph.kind` metadata, and destination `policy.grants` denial (verifying zero rows written and zero local session-ID disclosure).
- HTTP integration tests verify duplicate `POST /federation/ingest` replays return `200 OK` with `deduplicated: true` and fire zero duplicate wakeups, while fresh valid ingests wake active `wait` listeners, Claude channels, and `wake_command` identities identically to local sends.
- `cargo test` and `cargo clippy --all-targets` pass cleanly.

## Transition

1. Define typed federation wire DTOs (`FederationEnvelope`, `FederationEnvelopeKind`, `IngestRequest`, `IngestResponse`, `PullRequest`, `PullResponse`) and auth header constants in `src/protocol/http.rs` with redacted `Debug` on secret-bearing structures.
2. Implement pure anti-spoofing and ingest orchestration methods on `BrokerService` (`src/broker/federation.rs` exported from `src/broker/mod.rs`), reusing `evaluate_direct_send`, `validate_user_message_metadata`, dormant identity seeding, and `notify_local_arrival`.
3. Add per-peer authentication middleware and `/federation/ingest` + `/federation/pull` route handlers to `src/server/http.rs` and cover all security and idempotency cases in integration tests.
